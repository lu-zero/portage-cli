//! Ebuild generation and `--update` rewriting of the generated parts.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Datelike;
use minijinja::{Environment, context};

use crate::cargo::{Crate, PackageMetadata};

const TEMPLATE: &str = include_str!("../templates/ebuild.j2");

const SOURCE_SNAPSHOT_MARKER: &str = "# Source snapshot\nSRC_URI=\"";
const CRATE_TARBALL_MARKER: &str = "# Crate tarball\nSRC_URI+=\"";
const WORKSPACE_MEMBER_MARKER: &str = "# Workspace member\nS=\"";
const CRATE_LICENSES_MARKER: &str = "# Dependent crate licenses\nLICENSE+=\"";
const CARGO_FEATURES_MARKER: &str = "# Cargo features\nIUSE+=\"";
const GIT_CRATES_START: &str = "declare -A GIT_CRATES=(";
const CRATES_MARKER: &str = "\nCRATES=\"";
/// The `src_unpack` the template writes when the tarball carries git sources.
const GENERATED_SRC_UNPACK: &str = "src_unpack() {\n\tcargo_src_unpack\n\t# Vendored git sources\n\tcat \"${ECARGO_HOME}/sources.toml\" >> \"${ECARGO_HOME}/config.toml\" || die\n}\n";
const GENERATED_CONFIGURE_ARGS: [&str; 2] = ["--no-default-features", "--frozen"];

/// Where the dependencies come from.
pub enum Deps<'a> {
    /// A vendor tarball, possibly carrying `cargo_home/sources.toml`.
    Tarball { name: &'a str, extra_sources: bool },
    /// `CRATES`/`GIT_CRATES`, with the archives fetched to `distdir`.
    Crates {
        crates: &'a [Crate],
        distdir: &'a Path,
    },
}

/// Everything the generated parts of an ebuild are computed from.
pub struct Input<'a> {
    pub pkg: &'a PackageMetadata,
    pub deps: Deps<'a>,
    pub source_tarball: Option<&'a str>,
    /// Package directory inside the snapshot, for `S`.
    pub member_dir: Option<&'a str>,
    pub mapping_path: &'a Path,
    /// `(crate, SPDX license)` of every dependency.
    pub crate_licenses: &'a [(String, String)],
    /// What to do with a license the mapping does not know.
    pub unmapped: crate::license::Unmapped,
}

/// The generated values, shared by [`render_ebuild`] and [`update_ebuild`].
struct Generated {
    crates: String,
    git_crates: String,
    pkg_license: String,
    crate_licenses: String,
    iuse_plus: String,
    myfeatures: String,
    configure_args: String,
}

impl Generated {
    fn new(input: &Input<'_>) -> Result<Self> {
        let (crates, git_crates) = match &input.deps {
            Deps::Tarball { .. } => (String::new(), String::new()),
            Deps::Crates { crates, distdir } => {
                (crates_var(crates), git_crates_var(crates, distdir))
            }
        };
        let needs_mapping = input.pkg.license.is_some() || !input.crate_licenses.is_empty();
        let mapping = if needs_mapping {
            crate::license::load_mapping(input.mapping_path)?
        } else {
            HashMap::new()
        };
        let pkg_license = match &input.pkg.license {
            Some(lic) => {
                let value = crate::license::spdx_to_ebuild(lic, &mapping, input.unmapped)
                    .with_context(|| format!("license of {}", input.pkg.name))?;
                crate::license::format_license_var(&value, "LICENSE=\"")
            }
            None => String::new(),
        };
        let features = &input.pkg.features;
        let mut myfeatures: Vec<String> = features
            .iuse
            .keys()
            .map(|f| format!("\t\t$(usev {f})"))
            .collect();
        if features.no_default {
            myfeatures.extend(features.always.iter().map(|f| format!("\t\t{f}")));
        }
        Ok(Self {
            crates,
            git_crates,
            pkg_license,
            crate_licenses: crate_licenses_var(input.crate_licenses, &mapping, input.unmapped)?,
            iuse_plus: features
                .iuse
                .iter()
                .map(|(f, default)| format!(" {}{f}", if *default { "+" } else { "" }))
                .collect(),
            myfeatures: myfeatures.join("\n"),
            configure_args: configure_args(features.no_default, &input.deps),
        })
    }
}

/// Git sources in a vendor tarball need `--frozen`, or `cargo install` re-resolves them.
fn configure_args(no_default: bool, deps: &Deps<'_>) -> String {
    let frozen = matches!(
        deps,
        Deps::Tarball {
            extra_sources: true,
            ..
        }
    );
    let flags = [(no_default, "--no-default-features"), (frozen, "--frozen")];
    flags
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, f)| format!(" {f}"))
        .collect()
}

fn crates_var(crates: &[Crate]) -> String {
    let mut entries: Vec<String> = crates.iter().filter_map(Crate::crate_entry).collect();
    if entries.is_empty() {
        return "\n".to_string();
    }
    entries.sort();
    format!("\n\t{}\n", entries.join("\n\t"))
}

/// `declare -A GIT_CRATES=(...)`, with each subdir read from the fetched archive.
fn git_crates_var(crates: &[Crate], distdir: &Path) -> String {
    let mut entries = Vec::new();
    for c in crates {
        let Crate::Git(g) = c else { continue };
        let subdir = crate::cargo::package_directory_in_archive(c, distdir).unwrap_or_else(|| {
            let repo = g.repository.rsplit('/').next().unwrap_or(&g.name);
            format!("{repo}-{}", g.commit)
        });
        if let Some(val) = c.git_crate_entry(&subdir) {
            entries.push(format!("\t[{}]='{}'", g.name, val.replace('\'', "'\\''")));
        }
    }
    if entries.is_empty() {
        return String::new();
    }
    entries.sort();
    format!("\n\n{GIT_CRATES_START}\n{}\n)", entries.join("\n"))
}

fn crate_licenses_var(
    licenses: &[(String, String)],
    mapping: &HashMap<String, String>,
    unmapped: crate::license::Unmapped,
) -> Result<String> {
    let mut gentoo = BTreeSet::new();
    for (krate, spdx) in licenses {
        let value = crate::license::spdx_to_ebuild(spdx, mapping, unmapped)
            .with_context(|| format!("license of dependency {krate}"))?;
        gentoo.insert(value);
    }
    if gentoo.is_empty() {
        return Ok(String::new());
    }
    let combined = gentoo.into_iter().collect::<Vec<_>>().join(" ");
    let minimal = portage_metadata::LicenseExpr::parse(&combined)?
        .minimize()
        .to_string();
    let s = crate::license::format_license_var(&minimal, "LICENSE+=\" ");
    Ok(if s.starts_with('\n') {
        s
    } else {
        format!(" {s}")
    })
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bash_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
}

fn url_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => out.push(b as char),
            b'-' | b'_' | b'.' | b'~' | b'/' | b':' | b'@' | b'#' | b'?' | b'=' | b'&' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// PMS requires a non-empty `DESCRIPTION`; fall back to one built from the name.
fn pkg_description(pkg: &PackageMetadata) -> String {
    match pkg.description.as_deref().map(str::trim) {
        Some(d) if !d.is_empty() => d.to_string(),
        _ => format!("{} Rust crate", pkg.name),
    }
}

/// A new ebuild.
pub fn render_ebuild(input: &Input<'_>) -> Result<String> {
    let g = Generated::new(input)?;
    let mut env = Environment::new();
    env.set_trim_blocks(true);
    env.set_keep_trailing_newline(true);
    env.add_template("ebuild", TEMPLATE)?;
    let (crate_tarball, extra_sources) = match input.deps {
        Deps::Tarball {
            name,
            extra_sources,
        } => (name, extra_sources),
        Deps::Crates { .. } => ("", false),
    };
    let out = env.get_template("ebuild")?.render(context! {
        year => chrono::Utc::now().year(),
        prog_version => env!("CARGO_PKG_VERSION"),
        crates => g.crates,
        git_crates => g.git_crates,
        description => bash_escape(&collapse_ws(&pkg_description(input.pkg))),
        homepage => input.pkg.homepage.as_deref().filter(|s| !s.is_empty()).map(url_escape),
        rust_min_ver => input.pkg.rust_version.as_deref().unwrap_or(""),
        crate_tarball => crate_tarball,
        extra_sources => extra_sources,
        source_tarball => input.source_tarball.unwrap_or(""),
        s_dir => input.member_dir.unwrap_or(""),
        pkg_license => g.pkg_license,
        crate_licenses => g.crate_licenses,
        iuse_plus => g.iuse_plus,
        myfeatures => g.myfeatures,
        configure_args => g.configure_args,
    })?;
    Ok(out)
}

/// Replace `marker` and its quoted value up to the closing `"`.
fn replace_quoted(hay: &mut String, marker: &str, value: &str) -> Result<()> {
    let start = hay
        .find(marker)
        .with_context(|| format!("missing generated marker {marker:?}"))?;
    let after = start + marker.len();
    let rel = hay[after..]
        .find('"')
        .with_context(|| format!("unclosed quote after {marker:?}"))?;
    hay.replace_range(start..after + rel + 1, &format!("{marker}{value}\""));
    Ok(())
}

/// A `RUST_MIN_VER=` line: its range, its value and where the value sits in it.
struct RustMinVerLine {
    line: std::ops::Range<usize>,
    value: String,
    value_range: std::ops::Range<usize>,
}

/// The first top-level `RUST_MIN_VER=` line. An indented or unreadable one is
/// an error, not a guess.
fn rust_min_ver_line(hay: &str) -> Result<Option<RustMinVerLine>> {
    const PREFIX: &str = "RUST_MIN_VER=";
    let mut offset = 0;
    for line in hay.split_inclusive('\n') {
        let text = line.trim_end_matches('\n');
        if text.trim_start().starts_with(PREFIX) {
            if text.starts_with(char::is_whitespace) {
                bail!("RUST_MIN_VER= is indented; move it to the top level and re-run");
            }
            let rest = &text[PREFIX.len()..];
            let (value, span) = match rest.as_bytes().first() {
                Some(&quote @ (b'"' | b'\'')) => {
                    let close = rest[1..]
                        .find(quote as char)
                        .context("unclosed quote in RUST_MIN_VER=")?
                        + 2;
                    (&rest[1..close - 1], 0..close)
                }
                _ => {
                    let len = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    (&rest[..len], 0..len)
                }
            };
            portage_atom::Version::parse(value).with_context(|| {
                format!("cannot read RUST_MIN_VER={value:?}; update it by hand")
            })?;
            let value_start = offset + PREFIX.len();
            return Ok(Some(RustMinVerLine {
                line: offset..offset + line.len(),
                value: value.to_string(),
                value_range: value_start + span.start..value_start + span.end,
            }));
        }
        offset += line.len();
    }
    Ok(None)
}

/// The byte offset of the top-level `inherit` line that names `cargo`.
fn cargo_inherit_line(hay: &str) -> Option<usize> {
    let mut offset = 0;
    for line in hay.split_inclusive('\n') {
        let text = line.trim_end_matches('\n');
        let mut words = text.split_whitespace();
        if !text.starts_with(char::is_whitespace)
            && words.next() == Some("inherit")
            && words.any(|word| word == "cargo")
        {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Put `RUST_MIN_VER=` before `inherit cargo`, since the eclasses read it there.
/// A maintainer's higher floor, and any trailing comment, is kept.
fn replace_rust_min_ver(hay: &mut String, version: Option<&str>) -> Result<()> {
    let Some(version) = version else {
        return Ok(());
    };
    let Some(found) = rust_min_ver_line(hay)? else {
        let at = cargo_inherit_line(hay)
            .context("no `inherit cargo` line to put RUST_MIN_VER= before")?;
        hay.insert_str(at, &format!("RUST_MIN_VER=\"{version}\"\n"));
        return Ok(());
    };
    let existing = &found.value;
    let mut line = hay[found.line.clone()].to_string();
    if !line.ends_with('\n') {
        line.push('\n');
    }
    let higher = matches!(
        (portage_atom::Version::parse(existing), portage_atom::Version::parse(version)),
        (Ok(e), Ok(v)) if e > v
    );
    if higher {
        tracing::warn!("keeping RUST_MIN_VER={existing}, above the package's {version}");
    } else {
        let rel =
            found.value_range.start - found.line.start..found.value_range.end - found.line.start;
        line.replace_range(rel, &format!("\"{version}\""));
    }
    hay.replace_range(found.line, "");
    let at =
        cargo_inherit_line(hay).context("no `inherit cargo` line to put RUST_MIN_VER= before")?;
    hay.insert_str(at, &line);
    Ok(())
}

/// Byte offset of the start of the first line after `from` that is `line` once trimmed.
fn find_line(hay: &str, from: usize, line: &str) -> Option<usize> {
    let mut pos = from;
    for l in hay[from..].split_inclusive('\n') {
        if l.trim() == line {
            return Some(pos);
        }
        pos += l.len();
    }
    None
}

/// Rewrite the `local myfeatures=(...)` body.
fn replace_myfeatures(hay: &mut String, myfeatures: &str) -> Result<()> {
    const START: &str = "local myfeatures=(\n";
    let open = hay.find(START).context("missing `local myfeatures=(`")? + START.len();
    let close = find_line(hay, open, ")").context("unclosed `local myfeatures=(`")?;
    let body = if myfeatures.is_empty() {
        String::new()
    } else {
        format!("{myfeatures}\n")
    };
    hay.replace_range(open..close, &body);
    Ok(())
}

/// Rewrite the `cargo_src_configure` call carrying only generated flags; false if none.
fn replace_configure_call(hay: &mut String, args: &str) -> bool {
    let mut pos = 0;
    for line in hay.split_inclusive('\n') {
        let mut words = line.split_whitespace();
        if words.next() == Some("cargo_src_configure")
            && words.all(|w| GENERATED_CONFIGURE_ARGS.contains(&w))
        {
            let indent = line.len() - line.trim_start().len();
            let end = pos + line.trim_end().len();
            hay.replace_range(pos + indent..end, &format!("cargo_src_configure{args}"));
            return true;
        }
        pos += line.len();
    }
    false
}

/// How an existing ebuild gets its dependencies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExistingDeps {
    Tarball,
    Crates,
    Ambiguous,
}

fn existing_deps(hay: &str) -> ExistingDeps {
    match (
        hay.contains(CRATE_TARBALL_MARKER),
        hay.contains(CRATES_MARKER),
    ) {
        (true, false) => ExistingDeps::Tarball,
        (false, true) => ExistingDeps::Crates,
        _ => ExistingDeps::Ambiguous,
    }
}

/// Remove `range` and one newline on each side when it sits on its own lines.
fn remove_block(hay: &mut String, range: std::ops::Range<usize>) {
    let mut range = range;
    if hay[..range.start].ends_with('\n') {
        range.start -= 1;
    }
    if hay[range.end..].starts_with('\n') {
        range.end += 1;
    }
    hay.replace_range(range, "");
}

/// Rewrite the generated parts of `existing`; maintainer `IUSE=`/`LICENSE=` stay.
pub fn update_ebuild(existing: &str, input: &Input<'_>) -> Result<String> {
    let g = Generated::new(input)?;
    let mut out = existing.to_string();

    match input.source_tarball {
        Some(src) => replace_quoted(&mut out, SOURCE_SNAPSHOT_MARKER, src)?,
        None if out.contains(SOURCE_SNAPSHOT_MARKER) => {
            tracing::warn!(
                "the crate is a release now; the source snapshot SRC_URI was left as is"
            );
        }
        None => {}
    }

    match input.member_dir {
        Some(dir) => replace_quoted(
            &mut out,
            WORKSPACE_MEMBER_MARKER,
            &format!("${{WORKDIR}}/${{P}}/{dir}"),
        )?,
        // Without a snapshot this run, a member_dir is absent because it was
        // not wanted, not because the package stopped being a member.
        None if input.source_tarball.is_some() => {
            if let Some(start) = out.find(WORKSPACE_MEMBER_MARKER) {
                let after = start + WORKSPACE_MEMBER_MARKER.len();
                let close = after + out[after..].find('"').context("unclosed S=")? + 1;
                remove_block(&mut out, start..close);
            }
        }
        None => {}
    }
    replace_rust_min_ver(&mut out, input.pkg.rust_version.as_deref())?;

    let existing = existing_deps(&out);
    if existing == ExistingDeps::Ambiguous && out.contains(CRATE_TARBALL_MARKER) {
        bail!("the ebuild has both CRATES= and a crate tarball SRC_URI; remove one and re-run");
    }
    match input.deps {
        Deps::Tarball {
            name,
            extra_sources,
        } => {
            if existing == ExistingDeps::Crates {
                bail!(
                    "the ebuild uses CRATES= but this run produces a vendor tarball; \
                     regenerate the ebuild or pass --no-tarball"
                );
            }
            replace_quoted(&mut out, CRATE_TARBALL_MARKER, &format!(" {name}"))?;
            match (extra_sources, out.find(GENERATED_SRC_UNPACK)) {
                (false, Some(start)) => {
                    remove_block(&mut out, start..start + GENERATED_SRC_UNPACK.len())
                }
                (false, None) if out.contains("sources.toml") => tracing::warn!(
                    "src_unpack mentions sources.toml but is not the generated one; left as is"
                ),
                (true, None) if !out.contains("sources.toml") => bail!(
                    "the vendor tarball now carries git sources; add a src_unpack that appends \
                     ${{ECARGO_HOME}}/sources.toml to ${{ECARGO_HOME}}/config.toml"
                ),
                _ => {}
            }
        }
        Deps::Crates { .. } => {
            if existing == ExistingDeps::Tarball {
                bail!(
                    "the ebuild uses a vendor tarball but this run produces CRATES=; \
                     regenerate the ebuild or drop --no-tarball"
                );
            }
            update_crates(&mut out, &g)?;
        }
    }

    if out.contains(CRATE_LICENSES_MARKER) {
        replace_quoted(&mut out, CRATE_LICENSES_MARKER, &g.crate_licenses)?;
    } else if !g.crate_licenses.is_empty() {
        let lic = out.find("\nLICENSE=\"").context("missing LICENSE=")? + "\nLICENSE=\"".len();
        let end = lic + out[lic..].find('"').context("unclosed LICENSE=")? + 1;
        out.insert_str(
            end,
            &format!("\n{CRATE_LICENSES_MARKER}{}\"", g.crate_licenses),
        );
    }

    if !g.iuse_plus.is_empty() || out.contains(CARGO_FEATURES_MARKER) {
        replace_quoted(&mut out, CARGO_FEATURES_MARKER, &g.iuse_plus)?;
        replace_myfeatures(&mut out, &g.myfeatures)?;
    }
    if !replace_configure_call(&mut out, &g.configure_args) && !g.configure_args.is_empty() {
        bail!(
            "no `cargo_src_configure` call to pass{} to",
            g.configure_args
        );
    }

    Ok(out)
}

fn update_crates(out: &mut String, g: &Generated) -> Result<()> {
    let crates = out.find("\nCRATES=\"").context("CRATES= not found")?;
    if out
        .find("\ninherit ")
        .is_some_and(|inherit| inherit < crates)
    {
        bail!("CRATES= must come before `inherit cargo`, move it up and re-run");
    }
    replace_quoted(out, "\nCRATES=\"", &g.crates)?;
    match out.find(GIT_CRATES_START) {
        Some(start) => {
            let close = find_line(out, start, ")").context("unclosed GIT_CRATES")?;
            let end = close + out[close..].find(')').unwrap_or(0) + 1;
            if g.git_crates.is_empty() {
                let start = out[..start].trim_end_matches('\n').len();
                out.replace_range(start..end, "");
            } else {
                out.replace_range(start..end, g.git_crates.trim_start());
            }
        }
        None if !g.git_crates.is_empty() => {
            let start = out.find("\nCRATES=\"").unwrap_or(0) + "\nCRATES=\"".len();
            let end = start + out[start..].find('"').unwrap_or(0) + 1;
            out.insert_str(end, &g.git_crates);
        }
        None => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cargo::{Features, FileCrate};
    use std::collections::BTreeMap;

    fn pkg(description: Option<&str>) -> PackageMetadata {
        PackageMetadata {
            name: "foo".to_string(),
            version: "1.0.0".to_string(),
            license: None,
            description: description.map(str::to_string),
            homepage: None,
            rust_version: None,
            features: Features::default(),
            publish: true,
        }
    }

    fn pkg_with_features() -> PackageMetadata {
        let mut p = pkg(Some("does a thing"));
        p.features = Features {
            iuse: BTreeMap::from([("serde".into(), true), ("json".into(), false)]),
            always: vec!["dep/std".into()],
            no_default: true,
        };
        p
    }

    fn input<'a>(pkg: &'a PackageMetadata, deps: Deps<'a>) -> Input<'a> {
        Input {
            pkg,
            deps,
            source_tarball: None,
            member_dir: None,
            mapping_path: Path::new("/nonexistent"),
            crate_licenses: &[],
            unmapped: crate::license::Unmapped::Error,
        }
    }

    fn no_crates() -> Deps<'static> {
        Deps::Crates {
            crates: &[],
            distdir: Path::new("/nonexistent"),
        }
    }

    #[test]
    fn pkg_description_falls_back_when_missing() {
        assert_eq!(pkg_description(&pkg(None)), "foo Rust crate");
        assert_eq!(pkg_description(&pkg(Some("  "))), "foo Rust crate");
        assert_eq!(pkg_description(&pkg(Some("does a thing"))), "does a thing");
    }

    #[test]
    fn crates_precede_inherit_and_keep_snapshot_src_uri() {
        let crates = [Crate::File(FileCrate {
            name: "dep".into(),
            version: "1.0.0".into(),
            checksum: String::new(),
        })];
        let p = pkg(None);
        let mut i = input(
            &p,
            Deps::Crates {
                crates: &crates,
                distdir: Path::new("/nonexistent"),
            },
        );
        i.source_tarball = Some("foo-1.0.0.tar.xz");
        let out = render_ebuild(&i).unwrap();
        let crates_at = out.find("CRATES=\"\n\tdep@1.0.0\n\"").expect(&out);
        assert!(crates_at < out.find("inherit cargo").unwrap(), "{out}");
        assert!(
            out.contains("SRC_URI=\"foo-1.0.0.tar.xz\"\nSRC_URI+=\" ${CARGO_CRATE_URIS}\""),
            "{out}"
        );
    }

    #[test]
    fn renders_rust_min_ver_from_rust_version() {
        let mut p = pkg(None);
        p.rust_version = Some("1.95".into());
        let out = render_ebuild(&input(&p, no_crates())).unwrap();
        let ver = out.find("RUST_MIN_VER=\"1.95\"").expect(&out);
        assert!(ver < out.find("inherit cargo").unwrap(), "{out}");
        let out = render_ebuild(&input(&pkg(None), no_crates())).unwrap();
        assert!(!out.contains("RUST_MIN_VER"), "{out}");
    }

    #[test]
    fn render_tarball_workspace_member() {
        let p = pkg_with_features();
        let mut i = input(
            &p,
            Deps::Tarball {
                name: "foo-1.0.0-crates.tar.xz",
                extra_sources: true,
            },
        );
        i.source_tarball = Some("foo-1.0.0.tar.xz");
        i.member_dir = Some("crates/foo");
        let out = render_ebuild(&i).unwrap();
        assert!(
            out.contains("# Crate tarball\nSRC_URI+=\" foo-1.0.0-crates.tar.xz\""),
            "{out}"
        );
        assert!(out.contains("S=\"${WORKDIR}/${P}/crates/foo\""), "{out}");
        assert!(
            out.contains("sources.toml\" >> \"${ECARGO_HOME}/config.toml\""),
            "{out}"
        );
        assert!(out.contains("\t\tdep/std\n"), "{out}");
        assert!(
            out.contains("cargo_src_configure --no-default-features --frozen\n"),
            "{out}"
        );
        assert!(!out.contains("CRATES="), "{out}");
        assert!(!out.contains("HOMEPAGE="), "{out}");
    }

    #[test]
    fn update_rewrites_myfeatures_body_and_keeps_maintainer_iuse() {
        let existing = "EAPI=8\n\nCRATES=\"\n\"\n\ninherit cargo\n\nIUSE=\"debug\"\n# Cargo features\nIUSE+=\" old\"\n\n\
                        src_configure() {\n\tlocal myfeatures=(\n\t\t$(usev old)\n\t)\n\tcargo_src_configure\n}\n";
        let p = pkg_with_features();
        let out = update_ebuild(existing, &input(&p, no_crates())).unwrap();
        let expected = "IUSE=\"debug\"\n# Cargo features\nIUSE+=\" json +serde\"\n\nsrc_configure() {\n\
                        \tlocal myfeatures=(\n\t\t$(usev json)\n\t\t$(usev serde)\n\t\tdep/std\n\t)\n\
                        \tcargo_src_configure --no-default-features\n}\n";
        assert!(out.ends_with(expected), "{out}");
        let again = update_ebuild(&out, &input(&p, no_crates())).unwrap();
        assert_eq!(again, out);
    }

    #[test]
    fn update_moves_and_rewrites_rust_min_ver() {
        let mut p = pkg(None);
        p.rust_version = Some("1.90".into());
        // Unquoted, after inherit: moved before it and normalized.
        let existing =
            "EAPI=8\n\nCRATES=\"\n\"\n\ninherit cargo\n\nKEYWORDS=\"~amd64\"\nRUST_MIN_VER=1.80\n";
        let out = update_ebuild(existing, &input(&p, no_crates())).unwrap();
        assert!(
            out.contains("RUST_MIN_VER=\"1.90\"\ninherit cargo"),
            "{out}"
        );
        assert_eq!(out.matches("RUST_MIN_VER=").count(), 1, "{out}");
        // Missing: inserted before inherit, not after KEYWORDS.
        let existing = "EAPI=8\n\nCRATES=\"\n\"\n\ninherit cargo\n\nKEYWORDS=\"~amd64\"\n";
        let out = update_ebuild(existing, &input(&p, no_crates())).unwrap();
        assert!(
            out.contains("RUST_MIN_VER=\"1.90\"\ninherit cargo"),
            "{out}"
        );
        // A higher maintainer floor is kept.
        let existing = "EAPI=8\n\nCRATES=\"\n\"\n\nRUST_MIN_VER=\"1.99\"\ninherit cargo\n";
        let out = update_ebuild(existing, &input(&p, no_crates())).unwrap();
        assert!(out.contains("RUST_MIN_VER=\"1.99\""), "{out}");
    }

    #[test]
    fn update_rust_min_ver_keeps_comments_and_refuses_odd_lines() {
        let mut p = pkg(None);
        p.rust_version = Some("1.90".into());
        // A higher floor with a trailing comment is kept verbatim.
        let existing =
            "EAPI=8\n\nCRATES=\"\n\"\n\nRUST_MIN_VER=\"1.99\" # needed by a dep\ninherit cargo\n";
        let out = update_ebuild(existing, &input(&p, no_crates())).unwrap();
        assert!(
            out.contains("RUST_MIN_VER=\"1.99\" # needed by a dep"),
            "{out}"
        );
        // An indented assignment cannot be moved without breaking the block.
        let existing = "EAPI=8\n\nCRATES=\"\n\"\n\nif true; then\n\tRUST_MIN_VER=\"1.80\"\nfi\ninherit cargo\n";
        let err = update_ebuild(existing, &input(&p, no_crates())).unwrap_err();
        assert!(err.to_string().contains("indented"), "{err}");
        // A value that is not a version is not guessed at.
        let existing = "EAPI=8\n\nCRATES=\"\n\"\n\nRUST_MIN_VER=nightly\ninherit cargo\n";
        let err = update_ebuild(existing, &input(&p, no_crates())).unwrap_err();
        assert!(err.to_string().contains("update it by hand"), "{err}");
        // An indented inherit of another eclass does not capture the insert.
        let existing =
            "EAPI=8\n\nCRATES=\"\n\"\n\nif use foo; then\n\tinherit git-r3\nfi\ninherit cargo\n";
        let out = update_ebuild(existing, &input(&p, no_crates())).unwrap();
        assert!(
            out.contains("RUST_MIN_VER=\"1.90\"\ninherit cargo"),
            "{out}"
        );
    }

    fn tarball_ebuild(extra_unpack: bool, member: bool, snapshot: bool) -> String {
        let mut s = String::from("EAPI=8\n\n");
        if snapshot {
            s.push_str("# Source snapshot\nSRC_URI=\" foo-1.0.0.tar.xz\"\n");
        }
        s.push_str("\n# Crate tarball\nSRC_URI+=\" foo-1.0.0-crates.tar.xz\"\n");
        if member {
            s.push_str("\n# Workspace member\nS=\"${WORKDIR}/${P}/crates/foo\"\n");
        }
        s.push_str("\ninherit cargo\n\nKEYWORDS=\"~amd64\"\n");
        if extra_unpack {
            s.push('\n');
            s.push_str(GENERATED_SRC_UNPACK);
        }
        s
    }

    #[test]
    fn update_drops_the_generated_src_unpack_without_git_sources() {
        let p = pkg(None);
        let i = input(
            &p,
            Deps::Tarball {
                name: "foo-1.0.0-crates.tar.xz",
                extra_sources: false,
            },
        );
        let out = update_ebuild(&tarball_ebuild(true, false, false), &i).unwrap();
        assert!(!out.contains("src_unpack"), "{out}");
        assert_eq!(update_ebuild(&out, &i).unwrap(), out);
    }

    #[test]
    fn update_keeps_a_src_unpack_it_did_not_generate() {
        let p = pkg(None);
        let i = input(
            &p,
            Deps::Tarball {
                name: "foo-1.0.0-crates.tar.xz",
                extra_sources: false,
            },
        );
        let mut existing = tarball_ebuild(false, false, false);
        existing.push_str(
            "\nsrc_unpack() {\n\tcargo_src_unpack\n\tcat \"${ECARGO_HOME}/sources.toml\"\n}\n",
        );
        let out = update_ebuild(&existing, &i).unwrap();
        assert!(out.contains("src_unpack"), "{out}");
    }

    #[test]
    fn update_rejects_a_deps_mode_switch() {
        let p = pkg(None);
        let tarball = input(
            &p,
            Deps::Tarball {
                name: "foo-1.0.0-crates.tar.xz",
                extra_sources: false,
            },
        );
        let crates = "EAPI=8\n\nCRATES=\"\n\"\n\ninherit cargo\n";
        let err = update_ebuild(crates, &tarball).unwrap_err();
        assert!(err.to_string().contains("vendor tarball"), "{err}");
        let err = update_ebuild(
            &tarball_ebuild(false, false, false),
            &input(&p, no_crates()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("CRATES="), "{err}");
    }

    #[test]
    fn update_reconciles_the_workspace_member() {
        let p = pkg(None);
        let deps = || Deps::Tarball {
            name: "foo-1.0.0-crates.tar.xz",
            extra_sources: false,
        };
        // No snapshot this run: S= stays beside the snapshot SRC_URI it belongs to.
        let out = update_ebuild(&tarball_ebuild(false, true, true), &input(&p, deps())).unwrap();
        assert!(out.contains("Workspace member"), "{out}");
        let mut i = input(&p, deps());
        i.source_tarball = Some("foo-1.0.0.tar.xz");
        let out = update_ebuild(&tarball_ebuild(false, true, true), &i).unwrap();
        assert!(!out.contains("Workspace member"), "{out}");
        i.member_dir = Some("crates/foo");
        let out = update_ebuild(&tarball_ebuild(false, true, true), &i).unwrap();
        assert!(out.contains("S=\"${WORKDIR}/${P}/crates/foo\""), "{out}");
    }

    #[test]
    fn update_rejects_crates_after_inherit() {
        let existing = "EAPI=8\n\ninherit cargo\n\nCRATES=\"\n\"\n";
        let err = update_ebuild(existing, &input(&pkg(None), no_crates())).unwrap_err();
        assert!(err.to_string().contains("before `inherit cargo`"), "{err}");
    }

    #[test]
    fn update_without_feature_marker_errors() {
        let existing = "\nCRATES=\"\n\"\nIUSE=\"debug\"\n";
        let err = update_ebuild(existing, &input(&pkg_with_features(), no_crates())).unwrap_err();
        assert!(err.to_string().contains("Cargo features"), "{err}");
    }
}
