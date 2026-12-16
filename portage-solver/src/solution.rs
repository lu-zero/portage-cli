//! Solver-agnostic solution and plan vocabulary
//!
//! These are the types a [`crate::Solver`] implementation produces after a
//! resolve, expressed in plain Portage terms (`Cpn`, `Version`, slot) rather
//! than a solver's internal IDs. Consumers iterate these without knowing which
//! algorithm produced them.

use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Dep, Operator, UseDepKind, Version};
use thiserror::Error;
use version_ranges::Ranges;

/// The PMS version range for one dependency operator
///
/// See [PMS 8.3.1](https://projects.gentoo.org/pms/9/pms.html#version_specs).
pub fn version_range(op: Operator, glob: bool, version: Version) -> Ranges<Version> {
    match op {
        Operator::GreaterOrEqual => Ranges::higher_than(version),
        Operator::Greater => Ranges::strictly_higher_than(version),
        Operator::LessOrEqual => Ranges::lower_than(version),
        Operator::Less => Ranges::strictly_lower_than(version),
        Operator::Equal if glob => {
            let (lower, upper) = version.glob_bounds();
            match upper {
                Some(upper) => Ranges::between(lower, upper),
                None => Ranges::higher_than(lower),
            }
        }
        Operator::Equal => Ranges::singleton(version),
        Operator::Approximate => {
            let (base, bumped) = version.approximate_bounds();
            Ranges::between(base, bumped)
        }
    }
}

/// Where a real package instance is merged — host `BROOT`, the shared
/// toolchain sysroot, or target `ROOT`
///
/// Under cross-compilation the same CPV can appear twice (native host tool +
/// cross target runtime). Native builds are always [`MergeRoot::Target`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord, Default)]
pub enum MergeRoot {
    /// Native build merged to the build host (`BROOT`, `/`)
    Host,
    /// Cross build merged to the shared toolchain sysroot (`ESYSROOT`) when
    /// it is a genuinely separate destination from `ROOT` — the board-root
    /// topology (`--target T --root R`). PMS table 8.2: `DEPEND` is
    /// satisfied against `SYSROOT`, so a target package's build-time
    /// provider must exist *there*, not only in `ROOT`.
    ///
    /// Never produced by a solver [`crate::Solver`] implementation directly
    /// — always a post-solve stamp (`portage_resolve`'s `root_closure`
    /// module), the same way that module stamps `Host` build entries after
    /// the fact rather than the solver aliasing every package to a third
    /// node.
    Base,
    /// Cross (or native target) build merged to `ROOT` / `EROOT`
    #[default]
    Target,
}

/// A resolved package in a plan: identity + selected version
///
/// This is the solver-agnostic counterpart of pubgrub's
/// `(PortagePackage, Version)` solution entry, with the virtual
/// (`UseDecision`/`Choice`/`SlotChoice`) nodes stripped — only real packages
/// appear.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SelectedPackage {
    /// Category/package name
    pub cpn: Cpn,
    /// Selected version
    pub version: Version,
    /// Bound slot, if the package is slotted
    pub slot: Option<Interned<DefaultInterner>>,
    /// Merge destination
    pub merge_root: MergeRoot,
}

impl SelectedPackage {
    /// Create a target-root selected package
    pub fn new(cpn: Cpn, version: Version, slot: Option<Interned<DefaultInterner>>) -> Self {
        Self {
            cpn,
            version,
            slot,
            merge_root: MergeRoot::Target,
        }
    }
}

impl std::fmt::Display for SelectedPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `@sysroot`, not `@base`: PMS's own name for this root, matching
        // `@host`'s style — `base` is an internal `Roots` field name only.
        let root_suffix = match self.merge_root {
            MergeRoot::Target => "",
            MergeRoot::Host => "@host",
            MergeRoot::Base => "@sysroot",
        };
        match self.slot {
            Some(slot) => write!(f, "{}-{}:{}{root_suffix}", self.cpn, self.version, slot),
            None => write!(f, "{}-{}{root_suffix}", self.cpn, self.version),
        }
    }
}

/// Acceptance facts for one selected package
///
/// All-false for a version the solver accepted strictly.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct SelectionFacts {
    /// Selected from widened supply (outside keyword/mask/license acceptance)
    pub needs_unmask: bool,
    /// Live ebuild (`*9999` shape, or `PROPERTIES=live`)
    pub live: bool,
    /// Installed version the repository does not offer, kept because it is
    /// already installed
    pub installed_only: bool,
}

/// A selected package with the facts behind its selection
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Selection {
    /// The resolved package
    pub package: SelectedPackage,
    /// Why the solver accepted this version
    pub facts: SelectionFacts,
}

/// A labeled dependency edge in the plan graph
///
/// Solver-agnostic counterpart of pubgrub's `DepEdge`, keyed on
/// [`SelectedPackage`] rather than solver-internal package IDs.
#[derive(Clone, Debug)]
pub struct DepEdge {
    /// The package that declares the dependency
    pub from: SelectedPackage,
    /// The package that is depended upon
    pub to: SelectedPackage,
    /// Which dependency class this edge belongs to
    pub class: crate::DepClass,
    /// The USE flag in `from` that gates this dep, if it was inside
    /// `flag? ( dep )`.
    pub via_use_flag: Option<Interned<DefaultInterner>>,
}

/// Policy for how the solver treats an installed package
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstalledPolicy {
    /// Solver prefers this version but may choose a different one
    Favor,
    /// Solver MUST keep this exact version; solve fails if impossible
    Lock,
    /// Treat as a rebuild source (native `--emptytree`): the installed version
    /// is not favoured, the full deep closure is expanded.
    Rebuild,
}

/// A package currently installed on the system, fed to the solver before
/// resolve so it can prefer (or pin) installed versions and compute action
/// tags / rebuilds.
#[derive(Clone, Debug)]
pub struct InstalledPackage {
    /// Category/package name
    pub cpn: Cpn,
    /// Installed version
    pub version: Version,
    /// Bound slot, if slotted
    pub slot: Option<Interned<DefaultInterner>>,
    /// How the solver treats this installed package
    pub policy: InstalledPolicy,
    /// Active USE flags on the installed instance
    pub active_use: Vec<Interned<DefaultInterner>>,
    /// IUSE flags declared by the installed instance
    pub iuse: Vec<Interned<DefaultInterner>>,
    /// Blocker atoms (`!foo`/`!!foo`) this installed instance declares, so the
    /// solver can report a conflict if the plan would co-install a blocked
    /// package. Empty for most packages.
    pub blockers: Vec<crate::Dep>,
}

/// A resolve target, in already-resolved form (the consumer's slot/version
/// pinning, e.g. keyword/mask-aware best-slot selection, is done before this).
///
/// Each [`crate::Solver::resolve_targets`] call solves all targets in one joint
/// solve over a synthetic root.
#[derive(Clone, Debug)]
pub struct TargetSpec {
    /// Category/package name
    pub cpn: Cpn,
    /// Bound slot the target pins, if any
    pub slot: Option<Interned<DefaultInterner>>,
    /// Versions the target admits, already narrowed by the caller's
    /// slot/sub-slot/IUSE-aware selection
    pub version_set: Ranges<Version>,
}

impl TargetSpec {
    /// Any version of `cpn` (optionally in `slot`)
    pub fn any_in(cpn: Cpn, slot: Option<Interned<DefaultInterner>>) -> Self {
        Self::in_range(cpn, slot, Ranges::full())
    }

    /// Only the versions of `cpn` in `version_set` (optionally in `slot`)
    pub fn in_range(
        cpn: Cpn,
        slot: Option<Interned<DefaultInterner>>,
        version_set: Ranges<Version>,
    ) -> Self {
        Self {
            cpn,
            slot,
            version_set,
        }
    }
}

/// A dependency the solver had to drop because no candidate satisfied it in the
/// reachable closure (e.g. an atom referencing a package absent from the
/// repository). Reported for diagnostics; the plan is still produced.
#[derive(Clone, Debug)]
pub struct DroppedDep {
    /// CPN of the dropped dependency
    pub cpn: Cpn,
    /// Slot the dropped dependency pinned, if any
    pub slot: Option<Interned<DefaultInterner>>,
    /// Versions the dropped dependency admitted
    pub version_set: Ranges<Version>,
    /// Available sibling branches of the same `||` group
    ///
    /// Empty when the dep was not inside a `||`, or when no sibling is
    /// available: only then is it a genuine autounmask candidate.
    pub alternatives: Vec<Cpn>,
}

/// One `:=` / `:SLOT=` slot-operator dependency the plan bound
///
/// After resolution, maps each slot-operator dependency to the slot chosen by
/// the solver, for rebuild tracking. See
/// [PMS 8.3.3](https://projects.gentoo.org/pms/9/pms.html#slot_deps).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotOperatorBinding {
    /// The package that declared the slot-operator dependency
    pub parent: SelectedPackage,
    /// The CPN of the target dependency
    pub target_cpn: Cpn,
    /// The slot the solver assigned to the target
    pub slot: Option<Interned<DefaultInterner>>,
    /// The slot declared in the atom, if any (`:0=` -> `Some("0")`, `:=` -> `None`)
    pub declared_slot: Option<Interned<DefaultInterner>>,
    /// The operator string (`"="` for `:=` / `:0=`)
    pub operator: &'static str,
}

/// A USE flag the solver was ceded (Level-C `REQUIRED_USE`) and the value it
/// picked, for display as autounmask-style output.
#[derive(Clone, Debug)]
pub struct CededFlag {
    /// Package whose flag was ceded
    pub cpn: Cpn,
    /// The ceded flag
    pub flag: Interned<DefaultInterner>,
    /// Value the solver chose
    pub value: bool,
    /// `true` if this differs from the caller's configured value
    pub flipped: bool,
}

/// A per-target USE-flag requirement the solve derived (the "needed" set),
/// surfaced as autounmask `package.use` suggestions.
#[derive(Clone, Debug)]
pub struct UseFlagRequirement {
    /// Package whose flags are constrained
    pub cpn: Cpn,
    /// Slot of the constrained version
    pub slot: Option<Interned<DefaultInterner>>,
    /// Version the constraint applies to
    pub version: Version,
    /// If the post-solve fixpoint upgraded the version, the upgraded target
    pub upgrade_to: Option<Version>,
    /// Flags that must be enabled
    pub required_enabled: Vec<Interned<DefaultInterner>>,
    /// Flags that must be disabled
    pub required_disabled: Vec<Interned<DefaultInterner>>,
    /// CPNs of the packages driving this requirement
    pub required_by: Vec<String>,
    /// Each package dependency's USE demand behind `required_enabled` and `required_disabled`
    ///
    /// Demands of the requested atoms themselves are credited in `required_by` only.
    pub demands: Vec<UseDemand>,
}

/// One USE dependency's demand on a flag of the package it names (PMS 8.3.4)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UseDemand {
    /// The flag, on the package the dependency names
    pub flag: Interned<DefaultInterner>,
    /// Whether the flag must be enabled
    pub enable: bool,
    /// The package whose dependency it is
    pub parent: SelectedPackage,
    /// The USE dependency's form: `[flag]`, `[flag=]`, `[!flag?]`, …
    pub kind: UseDepKind,
}

/// One package satisfied by a blocker's atom after the plan
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockerVictim {
    /// The package satisfying the blocker atom
    pub package: SelectedPackage,
    /// `true`: an installed package the plan retains (a removal candidate);
    /// `false`: a solution member (a hard conflict regardless of strength)
    pub retained_installed: bool,
}

/// One blocker atom satisfied by at least one package present after the plan
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockerHit {
    /// The package declaring the blocker
    pub owner: SelectedPackage,
    /// `true` when the owner is a retained installed package, not a solution
    /// member
    pub owner_installed: bool,
    /// The blocker atom; its `blocker` field carries the weak/strong strength
    pub atom: Dep,
    /// Every package the atom matched, post-plan
    pub victims: Vec<BlockerVictim>,
}

impl std::fmt::Display for BlockerHit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} blocks {}", self.owner, self.atom)
    }
}

/// A root target held back below its newest visible version
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldBackTarget {
    /// The held-back root target
    pub package: SelectedPackage,
    /// The version the solver actually selected
    pub selected: Version,
    /// The newest version visible to the solver, regardless of constraints
    pub newest: Version,
    /// Best effort: the edge on `newest` the solution violates
    pub blocked_by: Option<(SelectedPackage, Version)>,
}

impl std::fmt::Display for HeldBackTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} held back at {} (newest {})",
            self.package, self.selected, self.newest
        )
    }
}

/// A post-solve advisory violation (reported after the plan, as portage does)
#[derive(Clone, Debug, Error)]
pub enum Violation {
    /// A blocker (`!foo` / `!!foo`) conflict
    #[error("blocker conflict: {0}")]
    Blocker(BlockerHit),
    /// A USE-dep constraint (`[flag]` etc.) was violated
    #[error("USE-dep conflict: {0}: {1}")]
    UseDep(String, String),
    /// A `::repo` constraint was violated
    #[error("repo constraint conflict: {0}: {1}")]
    Repo(String, String),
    /// A root target stayed below its newest visible version
    #[error("target held back: {0}")]
    HeldBack(HeldBackTarget),
}

/// The full result of a resolve: the plan plus the solver's advisory output,
/// in solver-agnostic vocabulary. Returned owned by
/// [`crate::Solver::resolve_targets`] so a consumer reads one value without the
/// solver having to cache per-accessor state.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// Selected real packages (virtual/decision nodes stripped) with their
    /// acceptance facts, in no guaranteed order.
    pub selected: Vec<Selection>,
    /// The labelled dependency graph (edges with both endpoints selected)
    pub graph: Vec<DepEdge>,
    /// The selected packages in topological install order: a dependency is
    /// merged before the package that needs it. Cycles are broken on soft
    /// (RDEPEND) edges, falling back to a deterministic tie-break on genuine
    /// build-time cycles.
    pub install_order: Vec<SelectedPackage>,
    /// Dependencies the solver had to drop (no satisfying candidate in the
    /// reachable closure). Reported for diagnostics.
    pub dropped_deps: Vec<DroppedDep>,
    /// USE flags the solver was ceded (Level-C `REQUIRED_USE`) and the values
    /// it picked. Empty when nothing was ceded.
    pub ceded_flags: Vec<CededFlag>,
    /// Per-target USE-flag requirements the solve derived (the "needed" set),
    /// surfaced as autounmask `package.use` suggestions.
    pub use_flag_requirements: Vec<UseFlagRequirement>,
    /// Post-solve advisory violations (blockers, USE-deps, `::repo`), reported
    /// after the plan as portage does. Empty when the solution is clean.
    pub violations: Vec<Violation>,
    /// Slot-operator (`:=` / `:0=`) dependencies the plan bound, for rebuild
    /// reporting. A binding is not a conflict: it records that the consumer
    /// must be rebuilt against the target's new slot.
    pub slot_operator_bindings: Vec<SlotOperatorBinding>,
    /// Cycles the install order breaks across a build-time edge, with the USE
    /// flags that would split them. Empty when the order has no such cycle.
    pub cycle_splits: Vec<crate::CycleSplit>,
}

/// Error returned by [`crate::Solver::resolve_targets`]
#[derive(Debug, Error)]
pub enum SolveError {
    /// The target set has no satisfying solution. The string carries a
    /// solver-specific human-readable derivation/report.
    #[error("no solution: {0}")]
    NoSolution(String),
    /// The provider could not satisfy the request for another reason
    #[error("{0}")]
    Provider(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_root_default_is_target() {
        assert_eq!(MergeRoot::default(), MergeRoot::Target);
    }
}
