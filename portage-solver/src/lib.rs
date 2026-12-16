//! Solver-agnostic vocabulary and [`Solver`] trait for Portage dependency
//! resolution.
//!
//! `portage-solver` is the vocabulary layer [`portage-atom-pubgrub`] resolves
//! through. It defines:
//!
//! - **Facts vocabulary** — [`PackageRepository`], [`VersionFacts`],
//!   [`PackageDeps`], [`DepClass`], [`RequiredUse`]: what a consumer feeds a
//!   solver.
//! - **USE policy vocabulary** — [`UseConfig`], [`UseFlagState`],
//!   [`IUseDefault`], [`resolve_effective_use`]: the per-package resolved
//!   policy the consumer computes and the solver consumes (the solver never
//!   resolves policy).
//! - **Solution/plan vocabulary** — [`SelectedPackage`], [`DepEdge`],
//!   [`InstalledPackage`], [`TargetSpec`], [`Violation`]: what a solver
//!   produces, in plain Portage terms (`Cpn`, `Version`, slot) rather than
//!   solver-internal IDs.
//! - **The [`Solver`] trait** — the post-construction surface
//!   [`portage-atom-pubgrub`] implements, so a plan can be produced — and
//!   cross-checked — through one interface.
//!
//! This crate depends only on [`portage_atom`] (and `thiserror`); it knows
//! nothing of pubgrub or resolvo. [`portage-atom-resolvo`] implements
//! [`Solver`] on the same vocabulary, cross-checked against
//! [`portage-atom-pubgrub`] by a differential suite.
//!
//! [`portage-atom-pubgrub`]: https://crates.io/crates/portage-atom-pubgrub
//! [`portage-atom-resolvo`]: https://crates.io/crates/portage-atom-resolvo
#![warn(missing_docs)]

mod facts;
mod order;
mod required_use;
mod solution;
mod solver;
mod use_config;

pub use facts::{
    DepClass, IUseDefault, InstalledVersion, PackageDeps, PackageRepository, VersionFacts,
    WithInstalled, rank_slots_by_version,
};
pub use order::{
    CycleSplit, InstallOrderResult, SplitBuild, SplitCandidate, SplitOrder, install_order,
};
pub use required_use::RequiredUse;
pub use solution::{
    BlockerHit, BlockerVictim, CededFlag, DepEdge, DroppedDep, HeldBackTarget, InstalledPackage,
    InstalledPolicy, MergeRoot, Plan, SelectedPackage, Selection, SelectionFacts,
    SlotOperatorBinding, SolveError, TargetSpec, UseDemand, UseFlagRequirement, Violation,
    version_range,
};
pub use solver::Solver;
pub use use_config::{
    Glob, ProfileUseNode, UseConfig, UseFlagState, UseLayer, atom_matches_cpv,
    resolve_effective_use,
};

// Re-export the shared atom vocabulary so consumers can `use portage_solver::`
// for everything they need without a second crate import.
pub use portage_atom::interner;
pub use portage_atom::interner::{DefaultInterner, Interned};
pub use portage_atom::{Cpn, Cpv, Dep, DepEntry, Operator, UseDep, Version};
