//! The distfiles an invocation will produce, decided before any work.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::cargo::PackageMetadata;
use crate::cli::Args;

/// Where the dependencies come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepsPlan {
    /// A vendor tarball at this path.
    Vendor(PathBuf),
    /// Individual crate archives fetched to DISTDIR.
    Crates,
}

/// The source snapshot and the member it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    /// The package directory inside it, when the package is a workspace member.
    pub member_dir: Option<PathBuf>,
}

/// What an invocation writes to DISTDIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub deps: DepsPlan,
    pub snapshot: Option<Snapshot>,
}

impl Plan {
    /// Decide from the flags, the package and where it sits in its workspace.
    pub fn from_args(
        args: &Args,
        pkg: &PackageMetadata,
        distdir: &Path,
        member_dir: Option<&Path>,
    ) -> Result<Self> {
        let p = pkg.gentoo_p()?;
        let want_snapshot = args.snapshot || (!args.no_snapshot && !pkg.is_release());
        let snapshot = want_snapshot.then(|| Snapshot {
            path: distdir.join(format!("{p}.tar.xz")),
            member_dir: member_dir.map(Path::to_path_buf),
        });
        let deps = if args.no_tarball {
            DepsPlan::Crates
        } else {
            DepsPlan::Vendor(args.tarball.as_ref().map_or_else(
                || distdir.join(format!("{p}-crates.tar.xz")),
                |tarball| tarball.clone().into_std_path_buf(),
            ))
        };
        Ok(Self { deps, snapshot })
    }

    /// The distfiles this plan writes.
    pub fn distfiles(&self) -> impl Iterator<Item = &Path> {
        self.snapshot
            .iter()
            .map(|snapshot| snapshot.path.as_path())
            .chain(match &self.deps {
                DepsPlan::Vendor(path) => Some(path.as_path()),
                DepsPlan::Crates => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cargo::Features;

    fn args() -> Args {
        Args {
            path: ".".into(),
            update: None,
            output: None,
            tarball: None,
            no_tarball: false,
            distdir: None,
            license_mapping: None,
            force: false,
            snapshot: false,
            no_snapshot: false,
            warn_unmapped_licenses: false,
        }
    }

    fn pkg(publish: bool) -> PackageMetadata {
        PackageMetadata {
            name: "foo".into(),
            version: "1.0.0".into(),
            license: None,
            description: None,
            homepage: None,
            rust_version: None,
            features: Features::default(),
            publish,
        }
    }

    #[test]
    fn a_release_only_vendors() {
        let plan =
            Plan::from_args(&args(), &pkg(true), Path::new("/d"), Some(Path::new("m"))).unwrap();
        assert_eq!(
            plan.deps,
            DepsPlan::Vendor(PathBuf::from("/d/foo-1.0.0-crates.tar.xz"))
        );
        assert_eq!(plan.snapshot, None);
    }

    #[test]
    fn a_member_snapshot_keeps_its_directory() {
        let mut a = args();
        a.snapshot = true;
        let plan = Plan::from_args(
            &a,
            &pkg(true),
            Path::new("/d"),
            Some(Path::new("crates/foo")),
        )
        .unwrap();
        let snapshot = plan.snapshot.as_ref().unwrap();
        assert_eq!(snapshot.path, PathBuf::from("/d/foo-1.0.0.tar.xz"));
        assert_eq!(
            snapshot.member_dir.as_deref(),
            Some(Path::new("crates/foo"))
        );
        assert_eq!(
            plan.distfiles().collect::<Vec<_>>(),
            [
                Path::new("/d/foo-1.0.0.tar.xz"),
                Path::new("/d/foo-1.0.0-crates.tar.xz")
            ]
        );
    }

    #[test]
    fn no_snapshot_and_no_tarball_are_honoured() {
        let mut a = args();
        a.no_snapshot = true;
        a.no_tarball = true;
        let plan = Plan::from_args(&a, &pkg(false), Path::new("/d"), None).unwrap();
        assert_eq!(plan.snapshot, None);
        assert_eq!(plan.deps, DepsPlan::Crates);
        assert_eq!(plan.distfiles().count(), 0);
    }

    #[test]
    fn an_explicit_tarball_path_wins() {
        let mut a = args();
        a.tarball = Some("/elsewhere/crates.tar.xz".into());
        let plan = Plan::from_args(&a, &pkg(true), Path::new("/d"), None).unwrap();
        assert_eq!(
            plan.deps,
            DepsPlan::Vendor(PathBuf::from("/elsewhere/crates.tar.xz"))
        );
    }
}
