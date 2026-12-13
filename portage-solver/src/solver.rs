//! The solver abstraction the Portage solver bridges implement
//!
//! [`Solver`] covers the post-construction surface a consumer needs: feed in
//! installed packages and knobs, then run [`Solver::resolve_targets`], which
//! returns the owned [`Plan`] (selected packages, labelled graph, install order)
//! together with the solver's advisory output (dropped deps, ceded USE
//! decisions, violations).
//!
//! Construction is intentionally **not** part of the trait: the bridge takes
//! its own `PackageRepository` adapter and options via a concrete `new`, so the
//! consumer constructs the concrete type and then talks to it through
//! `Box<dyn Solver>` (or the concrete type). Knobs only some backends support
//! (cross-compilation host/sysroot sets) stay bridge-specific extension methods
//! on the concrete type; the trait models the common native path.

use crate::{InstalledPackage, Plan, SolveError, TargetSpec, UseDep};

/// A Portage dependency solver
///
/// Implemented by `portage-atom-pubgrub`, the bridge `em` resolves through,
/// and by `portage-atom-resolvo`, which a differential suite cross-checks
/// against it.
///
/// # Lifecycle
///
/// 1. Construct the concrete bridge (its own `new`), passing the
///    [`crate::PackageRepository`] adapter and any bridge-specific options.
/// 2. Register installed packages via [`Solver::add_installed`] and set knobs.
/// 3. Call [`Solver::resolve_targets`] with the resolve targets — a single
///    joint solve over a synthetic root — and read the returned [`Plan`].
pub trait Solver {
    /// Register an installed package (called before `resolve_targets`)
    fn add_installed(&mut self, pkg: InstalledPackage);

    /// Whether installed packages kept at their version also list their build
    /// deps, so their upgrades and missing build tools enter the plan
    /// (`--with-bdeps` with `--deep`). Default no-op.
    fn set_with_bdeps(&mut self, _on: bool) {}

    /// Whether `:*` deps should bump to the newest slot (`--deep` / native
    /// `--emptytree`). Default no-op.
    fn set_prefer_newest_slot(&mut self, _on: bool) {}

    /// Whether a cross build is a genuine foreign-arch build (`CHOST !=
    /// CBUILD`) rather than a same-arch offset build (`--root`). Default no-op.
    fn set_is_cross_arch(&mut self, _on: bool) {}

    /// Whether a deep update lists build edges the build host already
    /// satisfies, so the packages behind them are checked too. Default no-op.
    fn set_walk_satisfied_build_deps(&mut self, _on: bool) {}

    /// Prefer newest accepted in-slot versions for packages in the solve
    /// (emerge `-uD`: typically `update && deep`, not emptytree). When off,
    /// installed packages that satisfy a constraint stay installed (`Favor`).
    /// Default no-op.
    fn set_prefer_update(&mut self, _on: bool) {}

    /// Whether to expand the full deep closure (native `--emptytree`)
    /// Default no-op.
    fn set_rebuild_tree(&mut self, _on: bool) {}

    /// `--nodeps` (`-O`): resolve the named targets only, no dependency
    /// expansion. Default no-op.
    fn set_nodeps(&mut self, _on: bool) {}

    /// Selective resolve without `--update`: keep an installed version that
    /// already satisfies a root target instead of the newest accepted one.
    /// Default no-op.
    fn set_selective_no_update(&mut self, _on: bool) {}

    /// Require the USE flags the requested atom names (`sys-libs/zlib[minizip]`)
    /// of `target`; a violation is a USE-flag requirement credited to `label`,
    /// not a solve failure. Default no-op.
    fn add_root_use_deps(&mut self, _target: &TargetSpec, _use_deps: Vec<UseDep>, _label: String) {}

    /// Enable dual-root cross planning (crossdev `{target}-emerge`): the solver
    /// keys nodes by `(package, merge_root)` so build-host deps (`BDEPEND`/
    /// `IDEPEND`) route to `BROOT` while runtime deps install into the target
    /// sysroot. Default no-op — a native-only backend ignores it and produces a
    /// single-root (host) plan, which is the correct native result.
    fn set_cross_active(&mut self, _active: bool) {}

    /// crossdev `--root-deps=rdeps`: discard a target package's `DEPEND` from the
    /// sysroot graph (build deps resolve against the host toolchain, not the
    /// target ROOT). Only meaningful under [`set_cross_active`](Self::set_cross_active). Default no-op.
    fn set_root_deps_rdeps(&mut self, _active: bool) {}

    /// Register a package present on the build host (`BROOT`, `/`) so a
    /// host-satisfied `BDEPEND`/`IDEPEND` edge is not rebuilt into the plan.
    /// Only meaningful under [`set_cross_active`](Self::set_cross_active). Default no-op.
    /// ([`InstalledPackage::policy`] is ignored for host/sysroot registrations.)
    fn add_host_installed(&mut self, _pkg: InstalledPackage) {}

    /// Run the resolve. All targets are solved together in one joint solve over
    /// a synthetic root, returning the owned [`Plan`] (selected packages,
    /// labelled graph, install order) and the advisory output (dropped deps,
    /// ceded USE decisions, USE-flag requirements, violations). On error the
    /// solver state is unchanged.
    fn resolve_targets(&mut self, targets: &[TargetSpec]) -> Result<Plan, SolveError>;

    /// Solve `targets`, plus `repairs`: installed packages the plan must keep satisfied.
    ///
    /// A repair moves to the newest offered version keeping its installed sub-slot, else the
    /// oldest at or above the installed one (else, and under prefer-update, the newest), and is
    /// never reported as held back. The default keeps repairs satisfied as plain targets.
    fn resolve_targets_with_repairs(
        &mut self,
        targets: &[TargetSpec],
        repairs: &[TargetSpec],
    ) -> Result<Plan, SolveError> {
        let mut all = targets.to_vec();
        all.extend_from_slice(repairs);
        self.resolve_targets(&all)
    }
}
