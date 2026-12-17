//! The `cargo eb` command line.

use camino::Utf8PathBuf;

/// Write a Gentoo ebuild and a `cargo.eclass` vendor tarball for a Rust crate.
#[derive(Debug, winnow_args::Args)]
#[arg(
    name = "cargo-eb",
    version,
    about = "Gentoo ebuild + cargo.eclass vendor tarball from a Cargo package"
)]
pub struct Args {
    /// Package directory (Cargo.lock or Cargo.toml)
    #[arg(positional, from_str, default = ".", value_name = "PATH", hint = "dir")]
    pub path: Utf8PathBuf,

    /// Rewrite generated bits of an existing ebuild
    #[arg(long, from_str, value_name = "FILE", hint = "file")]
    pub update: Option<Utf8PathBuf>,

    /// Write a new ebuild here (default ${P}.ebuild)
    #[arg(short, long, from_str, value_name = "FILE", hint = "file")]
    pub output: Option<Utf8PathBuf>,

    /// Vendor tarball path (default DISTDIR/${P}-crates.tar.xz)
    #[arg(long, from_str, value_name = "FILE", hint = "file")]
    pub tarball: Option<Utf8PathBuf>,

    /// Emit CRATES=/GIT_CRATES= instead of a vendor tarball
    #[arg(long, conflicts("tarball"))]
    pub no_tarball: bool,

    /// DISTDIR (make.conf, then /var/cache/distfiles)
    #[arg(short = 'd', long, from_str, value_name = "DIR", hint = "dir")]
    pub distdir: Option<Utf8PathBuf>,

    /// SPDX → Gentoo mapping (default: main repo license-mapping.conf)
    #[arg(short = 'l', long, from_str, value_name = "FILE", hint = "file")]
    pub license_mapping: Option<Utf8PathBuf>,

    /// Overwrite existing ebuild/tarballs (also warns on unmapped licenses)
    #[arg(short, long)]
    pub force: bool,

    /// Pack a source snapshot DISTDIR/${P}.tar.xz (default when the crate is not a release)
    #[arg(long)]
    pub snapshot: bool,

    /// Do not pack a source snapshot, even for unpublished/pre-release crates
    #[arg(long, conflicts("snapshot"))]
    pub no_snapshot: bool,

    /// Warn instead of failing when a license has no Gentoo mapping
    #[arg(short, long)]
    pub warn_unmapped_licenses: bool,
}
