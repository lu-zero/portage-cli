use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use winnow_args::Args as _;

use cargo_eb::cli::Args;
use cargo_eb::ebuild::{self, Deps, Input};
use cargo_eb::{archive, cargo as cargomod, fetch, vendor};

/// The arguments after the program name, without the `eb` Cargo passes when run as `cargo eb`
fn args() -> impl Iterator<Item = std::ffi::OsString> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|a| a == "eb") {
        args.next();
    }
    args
}

fn resolve_distdir(cli_distdir: Option<Utf8PathBuf>) -> PathBuf {
    cli_distdir
        .map(Utf8PathBuf::into_std_path_buf)
        .or_else(|| std::env::var_os("DISTDIR").map(PathBuf::from))
        .or_else(|| {
            portage_repo::MakeConf::load_default()
                .ok()
                .and_then(|mc| mc.get("DISTDIR").map(PathBuf::from))
        })
        .unwrap_or_else(|| PathBuf::from("/var/cache/distfiles"))
}

fn resolve_license_mapping_path(cli_path: Option<Utf8PathBuf>) -> PathBuf {
    cli_path
        .map(Utf8PathBuf::into_std_path_buf)
        .or_else(|| {
            portage_repo::ReposConf::load().ok().and_then(|rc| {
                rc.main_repo()
                    .and_then(|r| r.location.as_path())
                    .map(|p| p.join("metadata/license-mapping.conf"))
            })
        })
        .unwrap_or_else(|| PathBuf::from("/var/db/repos/gentoo/metadata/license-mapping.conf"))
}

fn refuse_existing(path: &Path, force: bool) -> Result<()> {
    if !force && path.exists() {
        anyhow::bail!("{} exists already, pass -f to overwrite it", path.display());
    }
    Ok(())
}

/// The path to write through: an existing file resolves its symlinks, a new one
/// resolves its parent.
fn resolve_output(out: &Path) -> Result<PathBuf> {
    if let Ok(resolved) = std::fs::canonicalize(out) {
        return Ok(resolved);
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = out
        .file_name()
        .with_context(|| format!("{} has no file name", out.display()))?;
    Ok(std::fs::canonicalize(parent)
        .with_context(|| format!("resolving {}", parent.display()))?
        .join(name))
}

fn file_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("{} has no UTF-8 file name", path.display()))
}

/// Keep `(crate, license)` pairs with an SPDX license, warning about the rest.
fn spdx_licenses(licenses: Vec<(String, Option<String>)>) -> Vec<(String, String)> {
    licenses
        .into_iter()
        .filter_map(|(krate, lic)| {
            if lic.is_none() {
                tracing::warn!(
                    "{krate} only has license-file; review it and add it to LICENSE by hand"
                );
            }
            Some((krate, lic?))
        })
        .collect()
}

/// An output file written aside, persisted only once everything it depends on
/// has been produced.
struct Staged {
    tmp: tempfile::NamedTempFile,
    dest: PathBuf,
}

impl Staged {
    fn new(dest: PathBuf) -> Result<Self> {
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let tmp = tempfile::Builder::new()
            .prefix(".cargo-eb-")
            .tempfile_in(dir)
            .with_context(|| format!("creating a temporary file in {}", dir.display()))?;
        Ok(Self { tmp, dest })
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    fn commit(self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&self.dest)
            .map(|meta| meta.permissions().mode() & 0o7777)
            .unwrap_or(0o644);
        self.tmp
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("setting permissions on {}", self.dest.display()))?;
        self.tmp
            .persist(&self.dest)
            .map_err(|err| err.error)
            .with_context(|| format!("writing {}", self.dest.display()))?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .without_time()
        .with_target(false)
        .init();
    let cli = match Args::parse_from(args()) {
        Ok(cli) => cli,
        Err(error) => std::process::exit(winnow_args::report(&error, &Args::program())),
    };
    let dir = cli.path.as_std_path();
    let prepared =
        cargomod::prepare_package(dir).with_context(|| format!("preparing {}", dir.display()))?;
    let pkg = &prepared.package;
    let p = pkg.gentoo_p()?;
    let distdir = resolve_distdir(cli.distdir);
    let mapping_path = resolve_license_mapping_path(cli.license_mapping);

    let fresh = cli.update.is_none();
    let outfile = match (cli.output, &cli.update) {
        (Some(out), _) => {
            refuse_existing(out.as_std_path(), cli.force)?;
            out.into_std_path_buf()
        }
        (None, Some(update)) => update.clone().into_std_path_buf(),
        (None, None) => {
            let out = PathBuf::from(format!("{p}.ebuild"));
            refuse_existing(&out, cli.force)?;
            out
        }
    };

    let want_snapshot = cli.snapshot || (!cli.no_snapshot && !pkg.is_release());
    let snapshot_path = want_snapshot.then(|| distdir.join(format!("{p}.tar.xz")));
    let tarball_path = (!cli.no_tarball).then(|| {
        cli.tarball
            .map(Utf8PathBuf::into_std_path_buf)
            .unwrap_or_else(|| distdir.join(format!("{p}-crates.tar.xz")))
    });
    if fresh {
        for path in [&snapshot_path, &tarball_path].into_iter().flatten() {
            refuse_existing(path, cli.force)?;
        }
    }

    let mut staged: Vec<Staged> = Vec::new();
    let crates;
    let (deps, crate_licenses) = match &tarball_path {
        Some(path) => {
            let tarball = Staged::new(path.clone())?;
            let vendored =
                vendor::vendor_to_tarball(&prepared, tarball.path()).context("vendoring crates")?;
            staged.push(tarball);
            let deps = Deps::Tarball {
                name: file_name(path)?,
                extra_sources: vendored.extra_sources,
            };
            (deps, spdx_licenses(vendored.licenses))
        }
        None => {
            std::fs::create_dir_all(&distdir)
                .with_context(|| format!("creating DISTDIR {}", distdir.display()))?;
            let distdir_utf8 = camino::Utf8Path::from_path(&distdir)
                .with_context(|| format!("DISTDIR {} is not valid UTF-8", distdir.display()))?;
            crates = cargomod::crates_from_lockfile(&prepared.lock)
                .with_context(|| format!("parsing {}", prepared.lock.display()))?;
            fetch::fetch_crates(&crates, distdir_utf8)
                .await
                .context("fetching crates")?;
            fetch::verify_crates(&crates, &distdir).context("verifying crates")?;
            let licenses = crates
                .iter()
                .map(|c| {
                    let name = format!("{}-{}", c.name(), c.version());
                    (name, cargomod::license_from_crate(c, &distdir))
                })
                .collect();
            let deps = Deps::Crates {
                crates: &crates,
                distdir: &distdir,
            };
            (deps, spdx_licenses(licenses))
        }
    };

    if let Some(path) = &snapshot_path {
        let snapshot = Staged::new(path.clone())?;
        archive::pack_source_tarball(&prepared.source_root, &p, snapshot.path())
            .context("packing source snapshot")?;
        staged.push(snapshot);
    }
    let member_dir = match prepared.member_dir.as_deref().filter(|_| want_snapshot) {
        Some(d) => Some(
            d.to_str()
                .with_context(|| format!("{} is not valid UTF-8", d.display()))?,
        ),
        None => None,
    };

    let input = Input {
        pkg,
        deps,
        source_tarball: snapshot_path.as_deref().map(file_name).transpose()?,
        member_dir,
        mapping_path: &mapping_path,
        crate_licenses: &crate_licenses,
        unmapped: if cli.warn_unmapped_licenses || cli.force {
            cargo_eb::license::Unmapped::Warn
        } else {
            cargo_eb::license::Unmapped::Error
        },
    };
    let ebuild_str = match &cli.update {
        Some(existing) => {
            let text =
                std::fs::read_to_string(existing).with_context(|| format!("reading {existing}"))?;
            ebuild::update_ebuild(&text, &input)?
        }
        None => ebuild::render_ebuild(&input)?,
    };

    let ebuild_out = Staged::new(resolve_output(&outfile)?)?;
    std::fs::write(ebuild_out.path(), &ebuild_str)
        .with_context(|| format!("writing {}", outfile.display()))?;
    for distfile in staged {
        distfile.commit()?;
    }
    ebuild_out.commit()?;
    println!("{}", outfile.display());
    Ok(())
}
