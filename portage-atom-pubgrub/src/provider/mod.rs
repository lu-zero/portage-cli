use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::repository::IUseDefault;
use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Cpv, Dep, Version};
use pubgrub::{Dependencies, SelectedDependencies};

use crate::convert;
use crate::package::{MergeRoot, PortagePackage};
use crate::repository::{PackageRepository, PackageVersions};
use crate::use_config::{UseConfig, UseFlagState};
use crate::version_set::PortageVersionSet;
use version_map::VersionMap;

/// Post-solve USE-requirement analysis
mod post_solve;
/// The PubGrub `DependencyProvider` impl (prioritise / choose_version /
/// get_dependencies)
mod solve;
mod version_map;

/// Whether an installed package should be favored or locked during resolution
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledPolicy {
    /// Prefer the installed version when multiple candidates exist,
    /// but allow upgrades if required by dependencies
    Favor,
    /// The installed version must not change — only that exact version
    /// is acceptable
    Lock,
    /// Present in the VDB for action tags and post-solve checks, but must be
    /// rebuilt from the repository: never favored in version selection and
    /// always expanded with full build-time deps (`emerge --emptytree`)
    Rebuild,
    /// `package.provided`: the system claims this exists, with no real VDB
    /// record behind it. Same version-selection as `Favor`, but — unlike a
    /// genuinely installed package — its own dependencies are never explored
    /// when kept (no CONTENTS/PROVIDES to trust), only when a caller forces
    /// a real build of it (an explicit target, same as `Favor`'s reinstall
    /// path already allows).
    Provided,
}

/// All solver-relevant data for one package version
pub(crate) struct VersionData {
    /// Per-class converted deps with optional gating USE flag
    ///
    /// Index: 0=DEPEND, 1=RDEPEND, 2=BDEPEND, 3=PDEPEND, 4=IDEPEND
    pub(crate) by_class: Vec<Vec<convert::Req>>,
    pub(crate) blockers: Vec<Dep>,
    pub(crate) use_deps: Vec<convert::UseDepConstraint>,
    pub(crate) iuse: Vec<Interned<DefaultInterner>>,
    pub(crate) iuse_defaults: std::collections::HashMap<Interned<DefaultInterner>, IUseDefault>,
    pub(crate) repo: Option<Interned<DefaultInterner>>,
    pub(crate) repo_constraints: Vec<convert::RepoConstraint>,
    pub(crate) slot_operator_deps: Vec<convert::SlotOperatorDep>,
    /// The resolved **desired** USE state for this version: `package.use` and
    /// global USE applied on top of the ebuild's IUSE defaults
    ///
    /// This is the single source of truth for "is flag F on for this
    /// version" during both branch conversion and the post-solve passes.
    pub(crate) desired: UseConfig,
    /// The repository offered this version only in widened (`--autounmask`)
    /// candidate-supply mode: it is outside keyword/mask/license acceptance.
    ///
    /// Also set on a virtual `Choice`/`SlotChoice` *branch* whose targets are
    /// all tagged, so `choose_version`'s tiering demotes it below any branch
    /// satisfiable without an unmask (a first-listed tagged branch would
    /// otherwise win `max()` silently — both branches being satisfiable means
    /// PubGrub never backtracks into the alternative).
    pub(crate) needs_unmask: bool,
    /// Live ebuild (`*9999` shape or `PROPERTIES=live`): never selected
    /// transitively under the widened-autounmask policy — only a root
    /// target may land on one.
    pub(crate) live: bool,
    /// An installed version the repository did not offer (filtered out by
    /// policy, or its ebuild left the tree): selectable so it can stay
    /// installed, never the version to build while an offered one is in range.
    pub(crate) installed_only: bool,
    /// Declared sub-slot, when the version has one
    pub(crate) subslot: Option<Interned<DefaultInterner>>,
    /// An `||` branch whose rank moved because a circular branch was ranked last
    pub(crate) demoted: Option<convert::DemotedBranch>,
}

impl VersionData {
    /// `DEPEND` — build-time (target) deps
    ///
    /// Named accessors over the positional `by_class` layout (0=DEPEND
    /// 1=RDEPEND 2=BDEPEND 3=PDEPEND 4=IDEPEND) so the root-routing in
    /// `solve.rs` reads by name, not magic index.
    pub(crate) fn depend(&self) -> &[convert::Req] {
        &self.by_class[0]
    }
    /// `RDEPEND` — run-time deps
    pub(crate) fn rdepend(&self) -> &[convert::Req] {
        &self.by_class[1]
    }
    /// `BDEPEND` — build-host deps (EAPI 7+)
    pub(crate) fn bdepend(&self) -> &[convert::Req] {
        &self.by_class[2]
    }
    /// `PDEPEND` — post-merge deps
    pub(crate) fn pdepend(&self) -> &[convert::Req] {
        &self.by_class[3]
    }
    /// `IDEPEND` — install-time deps (EAPI 8+)
    pub(crate) fn idepend(&self) -> &[convert::Req] {
        &self.by_class[4]
    }

    /// Every class's deps without the gating flag, as PubGrub sees them
    pub(crate) fn constraints(
        &self,
    ) -> impl Iterator<Item = (&PortagePackage, &PortageVersionSet)> {
        self.by_class.iter().flatten().map(|(p, vs, _)| (p, vs))
    }

    pub(crate) fn dependencies(&self) -> Dependencies<PortagePackage, PortageVersionSet, String> {
        Dependencies::Available(
            self.constraints()
                .map(|(p, vs)| (p.clone(), vs.clone()))
                .collect(),
        )
    }

    /// Build a deps-only version (no blockers/use-deps/etc.), used for synthetic
    /// solver nodes: the root target set and OR-group / USE-decision branches
    fn from_by_class(by_class: Vec<Vec<convert::Req>>) -> Self {
        Self {
            by_class,
            blockers: Vec::new(),
            use_deps: Vec::new(),
            iuse: Vec::new(),
            iuse_defaults: std::collections::HashMap::new(),
            repo: None,
            repo_constraints: Vec::new(),
            slot_operator_deps: Vec::new(),
            desired: UseConfig::new(),
            needs_unmask: false,
            live: false,
            installed_only: false,
            subslot: None,
            demoted: None,
        }
    }
}

pub(crate) struct PackageData {
    pub(crate) versions: VersionMap<VersionData>,
}

/// A package that is already installed, with its version and policy
#[derive(Debug, Clone)]
pub struct InstalledPackage {
    /// The installed package identity
    pub package: PortagePackage,
    /// The installed version
    pub version: Version,
    /// How to treat this package during resolution
    pub policy: InstalledPolicy,
    /// USE flags that were active (enabled) when this package was built
    ///
    /// Used to evaluate USE dep constraints on OR-group branches so the solver
    /// can prefer branches that are already satisfied without a rebuild.
    pub active_use: Vec<Interned<DefaultInterner>>,
    /// IUSE flags declared by this installed package (flag names without `+`/`-` prefix)
    ///
    /// Required because the repository may not carry the exact installed version
    /// any more (e.g. glib-2.84.4-r2 installed while the repo only has r5).  In
    /// that case `PackageData.iuse` has no entry for the installed version, so we
    /// fall back to the VDB-recorded IUSE to avoid false-positive reinstall reports.
    pub iuse: Vec<Interned<DefaultInterner>>,
}

/// A dependency that was dropped because no versions were available
///
/// Dropped deps are always alternatives inside an `||` dep group — a
/// successful resolution means the other branch was chosen instead.
#[derive(Debug, Clone)]
pub struct DroppedDep {
    /// The package that was dropped
    pub package: PortagePackage,
    /// The version range that was requested
    pub version_set: PortageVersionSet,
    /// Sibling branches in the same `||` group that are available (a real
    /// package, or a `SlotChoice`/`Choice` virtual when the sibling branch is
    /// multi-slot or itself a nested group)
    ///
    /// Empty when the dep was not inside a `||`, or when every sibling is
    /// also unavailable — only then is the dropped dep a genuine autounmask
    /// candidate.
    pub alternatives: Vec<PortagePackage>,
}

/// USE flag changes required on a package by the resolved dependency set
///
/// Produced by the post-solve validation pass in
/// [`PortageDependencyProvider::resolve_targets`].
///
/// For **installed** packages the required changes were not yet applied, so the
/// package must be rebuilt — this corresponds to portage's `R` action.
///
/// For **new** packages the required flags should be set when the package is
/// built.  Since our solver does not yet enforce USE dep constraints at build
/// time, these are reported as informational annotations.
#[derive(Debug, Clone)]
pub struct UseFlagRequirement {
    /// The package the requirements apply to
    pub package: PortagePackage,
    /// The currently-installed (or selected) version
    pub version: Version,
    /// If set, the package should be **upgraded** to this version rather than
    /// rebuilt at `version`
    ///
    /// Present when the installed version is superseded by a newer repo
    /// version whose constraints drove the requirement.
    pub upgrade_to: Option<Version>,
    /// USE flags that must be **enabled** — required by at least one constraint
    /// but not yet active (installed: violated now; new: may not be set by config)
    pub required_enabled: Vec<Interned<DefaultInterner>>,
    /// USE flags that must be **disabled** — forbidden by at least one constraint
    /// but currently active
    pub required_disabled: Vec<Interned<DefaultInterner>>,
    /// The package(s) that imposed the USE dep constraints (CPN strings)
    ///
    /// Used to generate `package.use` comments.
    pub required_by: Vec<String>,
    /// Each USE dependency behind `required_enabled` and `required_disabled`
    pub demands: Vec<UseDemand>,
}

/// One USE dependency's demand on a flag of the package it names (PMS 8.3.4)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseDemand {
    /// The flag, on the package the dependency names
    pub flag: Interned<DefaultInterner>,
    /// Whether the flag must be enabled
    pub enable: bool,
    /// The package whose dependency it is
    pub parent: PortagePackage,
    /// That package's version
    pub parent_version: Version,
    /// The USE dependency's form: `[flag]`, `[flag=]`, `[!flag?]`, …
    pub kind: portage_atom::UseDepKind,
}

impl UseDemand {
    /// The value of the parent's own flag under which this demand would ask for the opposite
    ///
    /// `None` for a plain `[flag]` or `[-flag]`, which does not follow the parent.
    pub fn parent_value_to_agree(&self) -> Option<bool> {
        use portage_atom::UseDepKind;
        match self.kind {
            UseDepKind::Enabled | UseDepKind::Disabled => None,
            UseDepKind::Equal => Some(!self.enable),
            UseDepKind::EqualInverse => Some(self.enable),
            UseDepKind::Conditional => Some(false),
            UseDepKind::ConditionalInverse => Some(true),
        }
    }
}

/// A PubGrub `DependencyProvider` backed by a portage package repository
///
/// Pre-computes all dependency information at construction time, then serves
/// it to the PubGrub solver.
pub struct PortageDependencyProvider {
    /// Keyed by the `Target`-flavored identity only — a `Host`-flavored
    /// package's data lives under its alias (see `host_aliases`)
    ///
    /// Private so `package_data()`/`package_data_key()` are the only lookup
    /// path — a raw `.get()` on a possibly-Host-flavored key silently
    /// misses instead of resolving the alias (a recurring bug class, hit
    /// in `graph.rs`, `validate.rs`, and `post_solve.rs` alike).
    packages: HashMap<PortagePackage, PackageData>,
    pub(crate) installed: HashMap<PortagePackage, (Version, InstalledPolicy)>,
    pub(crate) installed_cpns: HashSet<Cpn>,
    pub(crate) installed_use: HashMap<PortagePackage, Vec<Interned<DefaultInterner>>>,
    pub(crate) installed_iuse: HashMap<PortagePackage, Vec<Interned<DefaultInterner>>>,
    /// Blocker atoms declared by installed packages (pre-USE-evaluated), so
    /// [`check_blockers`](Self::check_blockers) can report ones a retained
    /// installed owner points at the plan — the owner is never in the solve
    pub(crate) installed_blockers: HashMap<PortagePackage, Vec<Dep>>,
    /// Packages present on the **build host** (BROOT), used only to satisfy
    /// `BDEPEND` edges — a BDEPEND the host already provides is dropped in
    /// [`get_dependencies`](crate::DependencyProvider::get_dependencies), so
    /// an offset build (`--root <empty>`) doesn't pull host-provided build
    /// tools into the plan
    ///
    /// A flat atom set fed by the caller (policy layer); the solver is
    /// root-agnostic. Always "present" (Lock-equivalent): never re-chosen.
    pub(crate) host_installed: HashMap<PortagePackage, HostEntry>,
    /// Dual-root solver mode: stamp dependency targets with [`MergeRoot`] and
    /// register host-side package instances
    ///
    /// Set for both a genuine foreign-arch cross build *and* a same-arch
    /// offset build (`--root <dir>`) — see [`is_cross_arch`](Self::is_cross_arch)
    /// for the distinction the two need at the `DEPEND`-filtering branch in
    /// `solve.rs`.
    pub(crate) cross_active: bool,
    /// Whether this is a genuine foreign-arch build (`CHOST != CBUILD`), not
    /// just a same-arch offset (`--root <dir>`) — `cross_active` alone
    /// doesn't distinguish them
    ///
    /// Only a genuine cross build keeps `DEPEND` pinned to the target
    /// sysroot unconditionally.
    ///
    /// A same-arch offset build's `DEPEND` is satisfied by whatever machine
    /// compiles, same as `BDEPEND` — the old fallback treated any non-host
    /// sysroot as foreign-arch, so `--root` never dropped it.
    pub(crate) is_cross_arch: bool,
    /// Host `@host` instances alias target package data (no duplicate ingest)
    pub(crate) host_aliases: HashMap<PortagePackage, PortagePackage>,
    pub(crate) dropped_deps: Vec<DroppedDep>,
    /// The `(package, version)` each [`Self::dropped_deps`] entry was dropped
    /// from, index for index
    dropped_parents: Vec<(PortagePackage, Version)>,
    /// USE flag requirements collected by the post-solve validation pass
    ///
    /// Covers both reinstall cases (`R`: installed packages with violated
    /// constraints) and informational cases (`N`/`U`: new packages whose
    /// required flags may not be set by the current global config).
    pub(crate) use_flag_requirements: Vec<UseFlagRequirement>,
    /// Installed packages that a previous solve iteration decided to upgrade to a
    /// newer repo version (`upgrade_to`)
    ///
    /// On the next iteration the solver pins these to the new version so
    /// its full dependency closure is re-solved, instead of leaving the
    /// upgraded version's deps unaccounted for. Cleared at the start of
    /// every [`resolve_targets`](Self::resolve_targets) call.
    pub(crate) upgrade_pins: HashMap<PortagePackage, Version>,
    /// Packages in `upgrade_pins` whose version is mandatory.
    ///
    /// `choose_version` reports no version when the range excludes one of
    /// these, so the conflict can move an earlier decision. A pin that is
    /// absent here stays a preference and falls through.
    pub(crate) hard_pins: HashSet<PortagePackage>,
    /// Explicitly requested target packages (set by `resolve_targets`), with
    /// the version set the caller requested them under
    ///
    /// `choose_version` does not favor the installed version for these: a
    /// named argument selects the best accepted version, as emerge does
    /// (installed-and-best still resolves to the installed version).
    pub(crate) root_targets: std::collections::HashMap<PortagePackage, PortageVersionSet>,
    /// Root targets added only to keep an installed package's dependencies satisfied
    ///
    /// They move to the oldest offered version at or above the installed one, rather than the newest.
    pub(crate) repair_targets: HashSet<PortagePackage>,
    /// Whether a cross build's host-root packages list their DEPEND and BDEPEND
    pub(crate) host_build_deps: bool,
    /// `--emptytree`: do not prefer installed virtual/OR branches; full deep
    /// closure from repository candidates
    pub(crate) rebuild_tree: bool,
    /// `--deep` (and native `--emptytree`): for a `:*` any-slot dep
    /// (`SlotChoice`), bump to the newest slot instead of keeping the installed
    /// slot that already satisfies `>=MIN` — matching `emerge -uD`/`-e`
    ///
    /// `max()` over a `SlotChoice` picks the newest-*version* slot (slots
    /// are ranked by version, see `rank_slots_by_version`). Off by default
    /// so plain `-p`/`-up` stays minimal.
    pub(crate) prefer_newest_slot: bool,
    /// `--update --deep` (not emptytree): do not Favour installed versions for
    /// packages that appear in the solve — pick the newest accepted in-slot
    /// version in range (emerge `-uD` in-slot upgrades)
    ///
    /// Distinct from [`Self::prefer_newest_slot`] (cross-slot `:*` bumps)
    /// and from [`InstalledPolicy::Rebuild`] (emptytree full build-closure
    /// expansion).
    pub(crate) prefer_update: bool,
    /// `--deep` with `-N` or `-U`: build edges BROOT satisfies are still listed, so what lies behind
    /// them is checked for USE changes, as emerge's deep walk does; `prefer_update` implies it
    pub(crate) walk_satisfied_build_deps: bool,
    /// `--with-bdeps` with `--deep`: an installed package kept at its version still lists its
    /// DEPEND and BDEPEND, so their upgrades and missing build tools enter the plan as in emerge
    pub(crate) kept_build_deps: bool,
    /// USE requirements the requested atoms name, checked after the solve as a dependency's are
    pub(crate) root_use_deps: Vec<convert::UseDepConstraint>,
    /// Selective resolution without `--update`: an installed version that
    /// satisfies a root target is kept rather than replaced by the newest
    /// accepted one
    ///
    /// `--noreplace`/`--newuse`/`--changed-use` mean "leave a satisfied
    /// target alone"; `--update` means the opposite, so the caller clears
    /// this when it is set. Off by default, which keeps the plain
    /// `em <atom>` reinstall.
    pub(crate) selective_no_update: bool,

    /// `--root-deps=rdeps` (crossdev cross builds): discard a target package's
    /// `DEPEND` from the target-root graph
    ///
    /// Only `RDEPEND`/`PDEPEND` install into the sysroot; build-time deps
    /// resolve against the build host (`/`), where the cross toolchain
    /// lives. Off by default, and gated to true cross-arch invocations by
    /// the caller (never native offset/same-arch stage builds, which keep
    /// `DEPEND` → target ROOT).
    pub(crate) root_deps_rdeps: bool,
    /// `--nodeps` (emerge `-O`): merge only the explicitly named targets, with no
    /// dependency expansion
    ///
    /// Real packages report no dependencies, so the solve resolves the
    /// requested atoms to versions and nothing else. Used by the staged
    /// toolchain bootstrap to break the glibc-headers→newer-gcc cycle
    /// before a compiler exists. Off by default.
    pub(crate) nodeps: bool,
    /// Preferred version (`0`/`1`) for each `UseDecision` node, i.e. the value
    /// the caller's policy would have given the ceded flag
    ///
    /// `choose_version` biases toward it so a `SolverDecided` flag only
    /// flips when a constraint forces it (greedy keep-configured — see
    /// `docs/required-use-level-c.md`).
    pub(crate) use_decision_prefer: HashMap<PortagePackage, Version>,
    /// Reverse map from a `UseDecision` node to the `(cpn, flag)` it decides,
    /// so the chosen values can be reported back to the caller by name
    pub(crate) use_decision_meta: HashMap<PortagePackage, (Cpn, Interned<DefaultInterner>)>,
    /// The value the solver chose for each `UseDecision` node in the last solve
    /// (`true` = on)
    ///
    /// Captured before virtual nodes are stripped from the result.
    pub(crate) solved_use_decisions: HashMap<PortagePackage, bool>,
    /// Solver-selected version for each virtual node in the last successful solve.
    pub(crate) selected_virtuals: HashMap<PortagePackage, Version>,
    /// Blockers declared inside a virtual branch (`||`, `^^`, ceded USE), with
    /// the virtual version that activates the branch
    ///
    /// The virtual node is stripped from the returned solution, so
    /// [`check_branch_blockers`](Self::check_branch_blockers) evaluates these
    /// against [`Self::selected_virtuals`] instead of the plan.
    pub(crate) branch_blockers: Vec<BranchBlocker>,
}

/// A USE flag the caller ceded to the solver, with the value the solver chose
#[derive(Debug, Clone)]
pub struct CededFlag {
    /// The package the flag belongs to
    pub cpn: Cpn,
    /// The ceded flag
    pub flag: Interned<DefaultInterner>,
    /// The value the solver chose (`true` = enabled)
    pub value: bool,
    /// `true` when the chosen value differs from the caller's preference, i.e
    /// the solver flipped it to satisfy a constraint
    pub flipped: bool,
}

/// A package present on the build host (BROOT)
///
/// Used to satisfy `BDEPEND`/`IDEPEND` edges without building them into
/// the plan. Carries the host instance's active USE and IUSE so a
/// host-satisfied edge can be checked against its atom USE-dependencies: a
/// `[flag]` the host lacks is **not** satisfied — the package must be
/// rebuilt, pulling its re-evaluated USE-conditional closure (PMS
/// §8.3/§8.2.2).
#[derive(Debug, Clone)]
pub(crate) struct HostEntry {
    /// Installed version on BROOT
    pub version: Version,
    /// The host instance's active USE flags (VDB `USE`)
    pub active_use: Vec<Interned<DefaultInterner>>,
    /// The host instance's `IUSE` (VDB `IUSE`), stripped of `+`/`-` defaults
    pub iuse: Vec<Interned<DefaultInterner>>,
}

/// A blocker declared inside a virtual branch
#[derive(Debug, Clone)]
pub(crate) struct BranchBlocker {
    /// The real package declaring it
    pub owner: PortagePackage,
    /// The virtual node whose selected version activates the branch
    pub gate: PortagePackage,
    /// The virtual version that activates the branch
    pub gate_version: Version,
    /// The blocker atom
    pub blocker: Dep,
}

/// Build the whole-repository slot map used by `convert_deps` to resolve
/// unslotted deps against multi-slot packages, from the cheap `slots_for`
/// projection (no dependency conversion) covering every CPN in the
/// repository — not just the resolve's seeded closure — so an unslotted dep
/// on a multi-slot package resolves correctly no matter which package
/// references it
///
/// Expensive to redo per solve: for a real Gentoo tree this filters
/// `slots_for`'s ~32k cached versions through keyword/mask/license
/// acceptance. Callers that rebuild the provider repeatedly against the
/// same repository view (USE-dep co-solve) should call this once and reuse
/// it via
/// [`PortageDependencyProvider::new_for_targets_with_host_build_deps_and_slot_map`].
pub fn build_slot_map<R: PackageRepository>(repo: &R) -> convert::SlotMap {
    let mut cpn_slots: HashMap<Cpn, Vec<Interned<DefaultInterner>>> = HashMap::default();
    for cpn in repo.all_packages() {
        let slots = repo.slots_for(&cpn);
        if !slots.is_empty() {
            cpn_slots.insert(cpn, slots);
        }
    }
    cpn_slots
        .iter()
        .map(|(&cpn, slots)| {
            let slot_packages = slots
                .iter()
                .map(|&s| (s, PortagePackage::slotted(cpn, s)))
                .collect();
            (cpn, slot_packages)
        })
        .collect()
}

impl PortageDependencyProvider {
    /// Build the provider from a repository
    ///
    /// All USE policy is the repository's concern: each version's effective
    /// desired USE is obtained via [`PackageRepository::desired_use`] (which
    /// folds global USE, `package.use`, and IUSE defaults).  The solver never
    /// resolves policy itself.  See `docs/use-and-solver-boundary.md`.
    pub fn new<R: PackageRepository>(repo: R) -> Self {
        let seeds = repo.all_packages();
        let slot_map = build_slot_map(&repo);
        Self::new_with_seeds(repo, seeds, false, &slot_map)
    }

    /// Like [`new`](Self::new), but converts only the packages *reachable*
    /// from `seeds` (typically the resolve targets plus the installed set)
    ///
    /// References are followed transitively, so after ingestion a missing
    /// referenced package is genuinely absent — dropped-dependency filtering
    /// stays sound. Converts a few hundred packages instead of the whole tree.
    pub fn new_for_targets<R: PackageRepository>(repo: R, seeds: Vec<Cpn>) -> Self {
        let slot_map = build_slot_map(&repo);
        Self::new_with_seeds(repo, seeds, false, &slot_map)
    }

    /// Like [`new_for_targets`](Self::new_for_targets), but with explicit
    /// control over whether BDEPEND are included in the resolution
    pub fn new_for_targets_with_host_build_deps<R: PackageRepository>(
        repo: R,
        seeds: Vec<Cpn>,
        host_build_deps: bool,
    ) -> Self {
        let slot_map = build_slot_map(&repo);
        Self::new_with_seeds(repo, seeds, host_build_deps, &slot_map)
    }

    /// Like [`new_for_targets_with_host_build_deps`](Self::new_for_targets_with_host_build_deps),
    /// but takes an already-computed slot map (see [`build_slot_map`])
    /// instead of recomputing it internally
    ///
    /// For callers that rebuild the provider repeatedly against the same
    /// repository view — e.g. the USE-dep co-solve fixpoint, which reruns
    /// the whole solve up to ~8× per invocation — recomputing `slots_for`
    /// every rebuild is the single largest redundant cost (a real Gentoo
    /// tree has ~20k CPNs / ~32k cached versions to re-filter). Building the
    /// slot map once and reusing it here removes that cost after the first.
    pub fn new_for_targets_with_host_build_deps_and_slot_map<R: PackageRepository>(
        repo: R,
        seeds: Vec<Cpn>,
        host_build_deps: bool,
        slot_map: &convert::SlotMap,
    ) -> Self {
        Self::new_with_seeds(repo, seeds, host_build_deps, slot_map)
    }

    fn new_with_seeds<R: PackageRepository>(
        repo: R,
        seeds: Vec<Cpn>,
        host_build_deps: bool,
        slot_map: &convert::SlotMap,
    ) -> Self {
        let mut packages = HashMap::default();
        let mut use_decision_prefer: HashMap<PortagePackage, Version> = HashMap::default();
        let mut use_decision_meta: HashMap<PortagePackage, (Cpn, Interned<DefaultInterner>)> =
            HashMap::default();

        // Second pass: register versions and convert deps for the closure of
        // `seeds` — every package referenced by a converted dependency (or a
        // virtual choice branch) is queued in turn.
        let mut branch_blockers = Vec::new();
        let mut queue: std::collections::VecDeque<Cpn> = seeds.into_iter().collect();
        let mut seen: HashSet<Cpn> = queue.iter().copied().collect();
        let known_cache: std::cell::RefCell<HashMap<Cpn, Vec<convert::KnownVersion>>> =
            Default::default();
        let known_versions = |c: &Cpn| -> Vec<convert::KnownVersion> {
            let known = |version: Version, meta: &PackageVersions| convert::KnownVersion {
                version,
                slot: meta.slot.map(|slot| portage_atom::Slot {
                    slot,
                    subslot: meta.subslot,
                }),
            };
            let mut cache = known_cache.borrow_mut();
            let versions = cache.entry(*c).or_insert_with(|| {
                let installed = repo
                    .installed_for(c)
                    .iter()
                    .map(|i| known(i.version.clone(), &i.meta));
                repo.versions_for(c)
                    .into_iter()
                    .map(|(cpv, meta)| known(cpv.version, &meta))
                    .chain(installed)
                    .collect()
            });
            versions.clone()
        };
        while let Some(cpn) = queue.pop_front() {
            let versions_data = repo.versions_for(&cpn);
            let installed = repo.installed_for(&cpn);
            // Loop-invariant per CPN (not per version) — hoisted out of the
            // version loop below, which previously re-formatted the same
            // string for every accepted version of this package.
            let cpn_str = format!("{}/{}", cpn.category, cpn.package);
            // An installed version the repository does not offer is built from
            // what was recorded at install time.
            let installed_only: Vec<_> = installed
                .iter()
                .filter(|i| !versions_data.iter().any(|(c, _)| c.version == i.version))
                .map(|i| (Cpv::new(cpn, i.version.clone()), i.meta.clone(), Some(i)))
                .collect();
            let offered = versions_data
                .into_iter()
                .map(|(cpv, meta)| (cpv, meta, None));

            for (cpv, meta, recorded) in offered.chain(installed_only) {
                let pkg = match &meta.slot {
                    Some(slot) => PortagePackage::slotted(cpn, *slot),
                    None => {
                        if let Some([(_, sole_pkg)]) = slot_map.get(&cpn).map(|v| v.as_slice()) {
                            sole_pkg.clone()
                        } else {
                            PortagePackage::unslotted(cpn)
                        }
                    }
                };

                let dep_classes: [&[portage_atom::DepEntry]; 5] = [
                    &meta.deps.depend,
                    &meta.deps.rdepend,
                    &meta.deps.bdepend,
                    &meta.deps.pdepend,
                    &meta.deps.idepend,
                ];

                // The resolved desired USE for this version (caller's policy:
                // package.use + global USE folded over IUSE defaults).  This is
                // the single authoritative set every later reader consults.
                let cpv_use_cfg = match recorded {
                    Some(i) => i.built_use.clone(),
                    None => repo.desired_use(&cpv),
                };

                // Record the preferred value of every ceded (`SolverDecided`)
                // flag so `choose_version` can bias its `UseDecision` node toward
                // the caller's configured value (greedy keep-configured).
                for flag in cpv_use_cfg.solver_decided_flags() {
                    if let UseFlagState::SolverDecided { prefer } = cpv_use_cfg.get(flag) {
                        let node = convert::use_decision_package(&cpn_str, &flag);
                        let ver = Version::new(&[u64::from(prefer)]);
                        use_decision_prefer.insert(node.clone(), ver);
                        use_decision_meta.insert(node, (cpn, flag));
                    }
                }

                // Index order matches `dep_classes`: DEPEND (0) and BDEPEND (2)
                // are the build-time classes.
                let mut class_idx = 0usize;
                // A kept installed version is reduced with the USE it was
                // built with. Today's desired USE still feeds the post-solve
                // `-N`/`-U` and USE-dep checks.
                let dep_use_cfg = installed
                    .iter()
                    .find(|i| i.kept && i.version == cpv.version)
                    .map_or(&cpv_use_cfg, |i| &i.built_use);

                let class_results: [convert::ConversionResult; 5] = dep_classes.map(|entries| {
                    let buildtime = matches!(class_idx, 0 | 2);
                    class_idx += 1;
                    convert::convert_deps_class(
                        entries,
                        &cpn_str,
                        dep_use_cfg,
                        slot_map,
                        &known_versions,
                        meta.empty_any_of_matches,
                        buildtime,
                    )
                });

                let mut all_blockers = Vec::new();
                let mut all_use_deps = Vec::new();
                let mut all_repo_constraints = Vec::new();
                let mut all_virtual_choices = Vec::new();
                let mut all_slot_operator_deps = Vec::new();
                let mut by_class: Vec<Vec<convert::Req>> = Vec::with_capacity(5);

                for result in class_results {
                    all_blockers.extend(result.blockers);
                    all_use_deps.extend(result.use_deps);
                    all_repo_constraints.extend(result.repo_constraints);
                    all_virtual_choices.extend(result.virtual_choices);
                    all_slot_operator_deps.extend(result.slot_operator_deps);
                    by_class.push(result.requirements);
                }

                // Level-C: encode REQUIRED_USE over the package's UseDecision
                // nodes (only ceded flags produce constraints; with everything
                // fixed this is inert). The pull/force/choice requirements ride
                // in the DEPEND class (index 0); they reference virtual nodes,
                // which are stripped from the install order.
                if let Some(ru) = &meta.required_use {
                    let enc = convert::encode_required_use(&cpn_str, ru, dep_use_cfg);
                    by_class[0].extend(enc.requirements);
                    all_virtual_choices.extend(enc.virtual_choices);
                }

                // Queue every real package this version references (direct
                // requirements and virtual-choice branches) for ingestion.
                for class in &by_class {
                    for (target, _, _) in class {
                        if !target.is_virtual() {
                            let c = *target.cpn();
                            if seen.insert(c) {
                                queue.push_back(c);
                            }
                        }
                    }
                }
                for vc in &all_virtual_choices {
                    for (_, deps) in &vc.versions {
                        for (target, _, _) in deps {
                            if !target.is_virtual() {
                                let c = *target.cpn();
                                if seen.insert(c) {
                                    queue.push_back(c);
                                }
                            }
                        }
                    }
                }

                let mut version_data = VersionData::from_by_class(by_class);
                version_data.blockers = all_blockers;
                version_data.use_deps = all_use_deps;
                version_data.iuse = meta.iuse;
                version_data.iuse_defaults = meta.iuse_defaults;
                version_data.repo = meta.repo;
                version_data.repo_constraints = all_repo_constraints;
                version_data.slot_operator_deps = all_slot_operator_deps;
                version_data.desired = cpv_use_cfg;
                version_data.needs_unmask = meta.needs_unmask;
                version_data.live = meta.live;
                version_data.installed_only = recorded.is_some();
                version_data.subslot = meta.subslot;

                register_virtual_choices(
                    &mut packages,
                    all_virtual_choices,
                    &pkg,
                    &mut branch_blockers,
                );

                let entry = packages.entry(pkg).or_insert_with(|| PackageData {
                    versions: VersionMap::new(),
                });
                entry.versions.insert(cpv.version.clone(), version_data);
            }
        }

        // Post-process: remove dependencies on packages not present in the
        // repository.  Without this filtering, PubGrub will encounter
        // `NoVersions` for any missing package and immediately declare the
        // problem unsolvable.
        let known: HashSet<PortagePackage> = packages.keys().cloned().collect();
        let needs_filtering = packages.values().any(|data| {
            data.versions
                .values()
                .any(|vd| vd.constraints().any(|(pkg, _)| !known.contains(pkg)))
        });

        // Build alternatives before filtering so a missing branch still sees its
        // siblings. Complete repositories do not need this materialization.
        let mut or_alternatives: HashMap<PortagePackage, Vec<PortagePackage>> = HashMap::default();
        if needs_filtering {
            for (pkg, data) in packages.iter() {
                if !matches!(pkg, PortagePackage::Choice { .. }) {
                    continue;
                }
                let branch_deps: Vec<PortagePackage> = data
                    .versions
                    .values()
                    .flat_map(|vd| vd.constraints().map(|(dep, _)| dep.clone()))
                    .collect();
                for i in 0..branch_deps.len() {
                    let others: Vec<_> = branch_deps
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, d)| d.clone())
                        .collect();
                    or_alternatives
                        .entry(branch_deps[i].clone())
                        .or_default()
                        .extend(others);
                }
            }
        }

        let mut dropped_deps = Vec::new();
        let mut dropped_parents = Vec::new();
        if needs_filtering {
            for (parent, data) in packages.iter_mut() {
                let mut broken_branches: HashSet<Version> = HashSet::default();
                for (parent_ver, vd) in data.versions.iter_mut() {
                    for class in &mut vd.by_class {
                        for (pkg, vs, _) in class.extract_if(.., |(pkg, _, _)| !known.contains(pkg))
                        {
                            broken_branches.insert(parent_ver.clone());
                            let alternatives = or_alternatives
                                .get(&pkg)
                                .map(|alts| {
                                    alts.iter().filter(|a| known.contains(a)).cloned().collect()
                                })
                                .unwrap_or_default();
                            dropped_parents.push((parent.clone(), parent_ver.clone()));
                            dropped_deps.push(DroppedDep {
                                package: pkg,
                                version_set: vs,
                                alternatives,
                            });
                        }
                    }
                }
                // A `||` branch that lost a dependency can't be satisfied, so it must not win the
                // group as an empty branch. Keep it only when no intact branch is left.
                if matches!(parent, PortagePackage::Choice { .. })
                    && data.versions.keys().any(|v| !broken_branches.contains(v))
                {
                    data.versions.retain(|v| !broken_branches.contains(v));
                }
            }
        }

        // Tagging only exists under widened candidate supply; strict-mode
        // builds (the default) skip the propagation walk entirely.
        let saw_tagged_or_live = packages
            .values()
            .any(|d| d.versions.values().any(|vd| vd.needs_unmask || vd.live));
        if saw_tagged_or_live {
            propagate_needs_unmask(&mut packages);
        }

        Self {
            packages,
            installed: HashMap::default(),
            installed_cpns: HashSet::default(),
            installed_use: HashMap::default(),
            installed_blockers: HashMap::default(),
            installed_iuse: HashMap::default(),
            host_installed: HashMap::default(),
            cross_active: false,
            is_cross_arch: false,
            host_aliases: HashMap::default(),
            dropped_deps,
            dropped_parents,
            use_flag_requirements: Vec::new(),
            upgrade_pins: HashMap::default(),
            hard_pins: HashSet::default(),
            root_targets: std::collections::HashMap::default(),
            repair_targets: HashSet::default(),
            host_build_deps,
            rebuild_tree: false,
            prefer_newest_slot: false,
            prefer_update: false,
            walk_satisfied_build_deps: false,
            kept_build_deps: false,
            root_use_deps: Vec::new(),
            selective_no_update: false,
            root_deps_rdeps: false,
            nodeps: false,
            use_decision_prefer,
            use_decision_meta,
            solved_use_decisions: HashMap::default(),
            selected_virtuals: HashMap::default(),
            branch_blockers,
        }
    }

    /// Record an installed package's pre-evaluated blocker atoms for
    /// [`check_blockers`](Self::check_blockers)' reciprocal pass
    ///
    /// No-op when empty.
    pub fn add_installed_blockers(&mut self, package: &PortagePackage, blockers: &[Dep]) {
        if !blockers.is_empty() {
            self.installed_blockers
                .insert(package.clone(), blockers.to_vec());
        }
    }

    /// Register an installed package
    ///
    /// **Favored** packages are preferred during version selection but may be
    /// upgraded if a dependency requires it. **Locked** packages are pinned to
    /// their exact installed version.
    ///
    /// An installed version the repository does not offer (e.g. a revbump
    /// superseded it) normally comes from
    /// [`PackageRepository::installed_for`] with its recorded deps. Without
    /// that it is registered here with empty dependencies so PubGrub can still
    /// select it instead of falling back to the newest repository version.
    ///
    /// Under `Favor` (non-update) `choose_version` keeps this installed version
    /// when it satisfies the constraint, matching emerge (a revbump is not
    /// pulled without `--update`).
    pub fn add_installed(&mut self, installed: InstalledPackage) {
        self.installed_cpns.insert(*installed.package.cpn());

        // Ensure the installed version exists in self.packages so PubGrub can
        // use it even when it has been removed from the repository tree.
        let key = installed.version.clone();
        if let Some(pkg_data) = self.packages.get_mut(&installed.package)
            && !pkg_data.versions.contains_key(&key)
        {
            let mut vd = VersionData::from_by_class(vec![vec![], vec![], vec![], vec![], vec![]]);
            vd.installed_only = true;
            pkg_data.versions.insert(key, vd);
        }

        if !installed.active_use.is_empty() {
            self.installed_use
                .insert(installed.package.clone(), installed.active_use);
        }
        if !installed.iuse.is_empty() {
            self.installed_iuse
                .insert(installed.package.clone(), installed.iuse);
        }
        self.installed
            .insert(installed.package, (installed.version, installed.policy));
    }

    /// Record a package as present on the build host (BROOT), so host-routed
    /// `BDEPEND` and `IDEPEND` edges can be satisfied without building it into
    /// the plan
    ///
    /// Always "present" — there is no policy to re-choose it; this only
    /// feeds the host-satisfaction check in `get_dependencies`.
    ///
    /// `active_use` / `iuse` are the host instance's VDB USE / IUSE, used to
    /// check an edge's atom USE-deps: a `[flag]` the host lacks is unsatisfied
    /// and the edge is kept (rebuilt). Pass empty vecs when USE-dep awareness
    /// is irrelevant (e.g. tests of plain version-satisfaction).
    pub fn add_host_installed(
        &mut self,
        package: PortagePackage,
        version: Version,
        active_use: Vec<Interned<DefaultInterner>>,
        iuse: Vec<Interned<DefaultInterner>>,
    ) {
        self.host_installed.insert(
            package.at_merge_root(MergeRoot::Host),
            HostEntry {
                version,
                active_use,
                iuse,
            },
        );
    }

    /// Enable dual-root `(package, merge_root)` solver nodes for crossdev
    pub fn set_cross_active(&mut self, active: bool) {
        self.cross_active = active;
        if active {
            self.ensure_host_instances();
        }
    }

    /// Mark this as a genuine foreign-arch build (`CHOST != CBUILD`), not
    /// just a same-arch offset (`--root <dir>`) — see the `is_cross_arch` field
    /// documentation for why `solve.rs` needs this distinct from
    /// `cross_active`
    pub fn set_is_cross_arch(&mut self, is_cross_arch: bool) {
        self.is_cross_arch = is_cross_arch;
    }

    /// `--emptytree`: rebuild the full deep closure; skip installed-branch
    /// heuristics and never favor target VDB versions during selection
    pub fn set_rebuild_tree(&mut self, active: bool) {
        self.rebuild_tree = active;
    }

    /// `--update --deep` / native `--emptytree`: bump `:*` any-slot deps (`SlotChoice`)
    /// to the newest slot rather than keeping a satisfying installed slot
    pub fn set_prefer_newest_slot(&mut self, active: bool) {
        self.prefer_newest_slot = active;
    }

    /// `--update --deep`: prefer newest in-slot versions for every package in
    /// the solve (disable the Favor early-return for non-root packages)
    pub fn set_prefer_update(&mut self, active: bool) {
        self.prefer_update = active;
    }

    /// `--deep` with `-N` or `-U`: list build edges BROOT already satisfies, so the packages
    /// behind them are checked too (`--update --deep` does already)
    pub fn set_walk_satisfied_build_deps(&mut self, active: bool) {
        self.walk_satisfied_build_deps = active;
    }

    /// `--with-bdeps` with `--deep`: an installed package kept at its version still lists its
    /// DEPEND and BDEPEND, so their upgrades and missing build tools enter the plan
    pub fn set_kept_build_deps(&mut self, active: bool) {
        self.kept_build_deps = active;
    }

    /// Require the USE flags a requested atom names (`sys-libs/zlib[minizip]`) of the version the
    /// solve picks for it; a violation is a required USE change, as a dependency's is, credited
    /// to `label` in [`UseFlagRequirement::required_by`]
    pub fn add_root_use_deps(
        &mut self,
        package: PortagePackage,
        versions: PortageVersionSet,
        use_deps: Vec<portage_atom::UseDep>,
        label: &str,
    ) {
        self.root_use_deps.push(convert::UseDepConstraint {
            target: (package, versions),
            use_deps,
            parent_cpn_str: Interned::intern(label),
        });
    }

    /// Selective resolution without `--update`: keep an installed version that
    /// already satisfies a root target instead of pulling the newest accepted
    /// one
    pub fn set_selective_no_update(&mut self, active: bool) {
        self.selective_no_update = active;
    }

    /// Policy registered for an installed package, if any (`-N`/`-U` mark USE
    /// drift as [`InstalledPolicy::Rebuild`])
    pub fn installed_policy(&self, package: &PortagePackage) -> Option<InstalledPolicy> {
        self.installed.get(package).map(|(_, p)| *p)
    }

    /// `--root-deps=rdeps`: drop a target package's `DEPEND` from the sysroot
    /// graph (crossdev cross-build semantics). The caller gates this to genuine
    /// cross-arch builds; same-arch offset/stage builds leave it off
    pub fn set_root_deps_rdeps(&mut self, active: bool) {
        self.root_deps_rdeps = active;
    }

    /// `--nodeps` (emerge `-O`): merge only the named targets, no dependency
    /// expansion. A real package then reports no dependencies, so the solve
    /// resolves the requested atoms to versions and nothing else
    pub fn set_nodeps(&mut self, active: bool) {
        self.nodeps = active;
    }

    fn ensure_host_instances(&mut self) {
        let targets: Vec<PortagePackage> = self
            .packages
            .keys()
            .filter(|p| !p.is_virtual() && p.merge_root() == MergeRoot::Target)
            .cloned()
            .collect();
        for pkg in targets {
            let host = pkg.at_merge_root(MergeRoot::Host);
            self.host_aliases.entry(host).or_insert(pkg);
        }
    }

    pub(crate) fn package_data_key<'a>(
        &'a self,
        package: &'a PortagePackage,
    ) -> &'a PortagePackage {
        self.host_aliases.get(package).unwrap_or(package)
    }

    pub(crate) fn package_data(&self, package: &PortagePackage) -> Option<&PackageData> {
        self.packages.get(self.package_data_key(package))
    }

    /// Whether the repository offers `version` of `package`, so the solve used its ebuild's deps
    ///
    /// `false` for an installed version known only from its installed record, and for unknown pairs.
    pub fn offers(&self, package: &PortagePackage, version: &Version) -> bool {
        self.package_data(package)
            .is_some_and(|d| d.versions.get(version).is_some_and(|vd| !vd.installed_only))
    }

    /// Whether the solved `version` of `package` came from widened
    /// candidate supply (outside keyword/mask/license acceptance)
    ///
    /// `false` for anything a strict solve could have selected, and for
    /// unknown package/version pairs.
    pub fn selection_needs_unmask(&self, package: &PortagePackage, version: &Version) -> bool {
        self.package_data(package)
            .is_some_and(|d| d.versions.get(version).is_some_and(|vd| vd.needs_unmask))
    }

    /// The installed versions `package` names: its own slot, or every slot
    /// when it carries none
    pub fn installed_versions<'a>(
        &'a self,
        package: &'a PortagePackage,
    ) -> impl Iterator<Item = &'a Version> {
        self.installed
            .iter()
            .filter(move |(pkg, _)| {
                pkg.cpn() == package.cpn()
                    && (package.slot().is_none() || pkg.slot() == package.slot())
            })
            .map(|(_, (version, _))| version)
    }

    /// The dependencies dropped from versions `solution` selected, leaving
    /// out an `||` branch that had an available sibling
    pub fn dropped_deps_of<'a>(
        &'a self,
        solution: &'a pubgrub::SelectedDependencies<PortagePackage, Version>,
    ) -> impl Iterator<Item = &'a DroppedDep> {
        self.dropped_deps
            .iter()
            .zip(&self.dropped_parents)
            .filter(|(dep, (parent, ver))| {
                dep.alternatives.is_empty() && solution.get(parent) == Some(ver)
            })
            .map(|(dep, _)| dep)
    }

    /// Whether the solved `version` of `package` is an installed version the
    /// repository did not offer, kept because it is already there
    ///
    /// `false` for unknown package/version pairs.
    pub fn selection_is_installed_only(&self, package: &PortagePackage, version: &Version) -> bool {
        self.package_data(package)
            .is_some_and(|d| d.versions.get(version).is_some_and(|vd| vd.installed_only))
    }

    /// Whether the solved `version` of `package` is a live ebuild
    /// (`*9999` shape or `PROPERTIES=live`)
    ///
    /// `false` for unknown package/version pairs.
    pub fn selection_is_live(&self, package: &PortagePackage, version: &Version) -> bool {
        self.package_data(package)
            .is_some_and(|d| d.versions.get(version).is_some_and(|vd| vd.live))
    }

    /// Set whether a cross build's host-root packages list their DEPEND and BDEPEND
    ///
    /// Packages being built always list their build deps; installed ones kept at their version
    /// follow [`Self::set_kept_build_deps`].
    pub fn set_host_build_deps(&mut self, on: bool) {
        self.host_build_deps = on;
    }

    /// Returns the list of dependencies that were dropped during construction
    /// because their target package was not present in the repository
    ///
    /// Each entry is the `(package, version_set)` that could not be resolved.
    /// Callers should inspect this list to detect typos or genuinely missing
    /// packages rather than silently accepting an incomplete solution.
    pub fn dropped_deps(&self) -> &[DroppedDep] {
        &self.dropped_deps
    }

    /// Return all real (non-virtual, non-synthetic) packages in the provider
    /// whose CPN matches `cpn`
    ///
    /// For packages with a single slot this returns one entry; for multi-slot
    /// packages (e.g. `dev-lang/python:3.11`, `dev-lang/python:3.12`) it
    /// returns one entry per slot.  Returns an empty vec if the CPN is not
    /// present in the repository.
    pub fn packages_for_cpn(&self, cpn: &portage_atom::Cpn) -> Vec<PortagePackage> {
        self.packages
            .keys()
            .filter(|p| !p.is_virtual() && p.cpn() == cpn)
            .cloned()
            .collect()
    }

    /// Return all versions registered for a given package, sorted ascending
    pub fn versions_for_pkg(&self, pkg: &PortagePackage) -> Vec<Version> {
        self.package_data(pkg)
            .map(|d| d.versions.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Return the merged dependency requirements for a specific package version,
    /// or `None` if the package/version is not registered
    pub fn deps_for(
        &self,
        pkg: &PortagePackage,
        ver: &Version,
    ) -> Option<Vec<(PortagePackage, PortageVersionSet)>> {
        let data = self.package_data(pkg)?;
        let vd = data.versions.get(ver)?;
        Some(
            vd.constraints()
                .map(|(p, vs)| (p.clone(), vs.clone()))
                .collect(),
        )
    }

    /// Resolve a set of target packages using PubGrub
    ///
    /// Creates an `__internal__/root` node whose dependencies are the given
    /// `targets`, runs the solver, then strips all `__internal__/` bookkeeping
    /// nodes (root + any USE-flag decision nodes) before returning.
    /// Callers only receive real Gentoo packages.  See `package.rs` for the
    /// full description of the `__internal__/` convention.
    ///
    /// Each target is a `(PortagePackage, PortageVersionSet)` pair, e.g. the
    /// package `dev-libs/openssl` with the version set `>=3.0`.
    #[allow(clippy::result_large_err)]
    pub fn resolve_targets(
        &mut self,
        targets: Vec<(PortagePackage, PortageVersionSet)>,
    ) -> std::result::Result<
        SelectedDependencies<PortagePackage, Version>,
        pubgrub::PubGrubError<Self>,
    > {
        self.resolve_with_repairs(targets, Vec::new())
    }

    /// [`Self::resolve_targets`], plus installed packages the solve must keep satisfied
    ///
    /// Each repair target moves to the newest offered version keeping its installed sub-slot, else the
    /// oldest at or above its installed one (else, and under `prefer_update`, the newest), and is never
    /// reported as held back.
    #[allow(clippy::result_large_err)]
    pub fn resolve_with_repairs(
        &mut self,
        mut targets: Vec<(PortagePackage, PortageVersionSet)>,
        repairs: Vec<(PortagePackage, PortageVersionSet)>,
    ) -> std::result::Result<
        SelectedDependencies<PortagePackage, Version>,
        pubgrub::PubGrubError<Self>,
    > {
        let root = PortagePackage::synthetic_root();
        let root_ver =
            Version::parse("0").expect("version string \"0\" should always parse successfully");

        self.repair_targets = repairs.iter().map(|(p, _)| p.clone()).collect();
        targets.extend(repairs);
        self.root_targets = targets.iter().cloned().collect();

        let targets_with_flag: Vec<(
            PortagePackage,
            PortageVersionSet,
            Option<Interned<DefaultInterner>>,
        )> = targets.into_iter().map(|(p, vs)| (p, vs, None)).collect();
        let vd =
            VersionData::from_by_class(vec![targets_with_flag, vec![], vec![], vec![], vec![]]);
        let entry = self
            .packages
            .entry(root.clone())
            .or_insert_with(|| PackageData {
                versions: VersionMap::new(),
            });
        entry.versions.insert(root_ver.clone(), vd);

        // Re-solve so a pin sees its new dependency closure. Each pass adds
        // one pin: a USE-dep upgrade, or one root target below the newest
        // version its atom accepts. The held-back pin is mandatory, so an
        // earlier decision can move. A pin the solve cannot keep is dropped
        // and the last sound solution stays. The bound is how many pins are tried.
        self.upgrade_pins.clear();
        self.hard_pins.clear();
        const MAX_RESOLVE_ITERS: usize = 4;
        let mut solution = pubgrub::resolve(self, root.clone(), root_ver.clone())?;
        // Post-solve: collect USE flag requirements for all packages. Must run
        // before filtering virtuals because per-branch constraints live in
        // Choice/SlotChoice nodes.
        self.use_flag_requirements = self.compute_use_flag_requirements(&solution);
        let mut rejected: HashSet<(PortagePackage, Version)> = HashSet::default();

        for _ in 1..MAX_RESOLVE_ITERS {
            let Some((pkg, ver, hard)) = self.next_resolve_pin(&solution, &rejected) else {
                break;
            };
            let previous = self.upgrade_pins.insert(pkg.clone(), ver.clone());
            let was_hard = self.hard_pins.contains(&pkg);
            if hard {
                self.hard_pins.insert(pkg.clone());
            }
            let accepted = pubgrub::resolve(self, root.clone(), root_ver.clone())
                .ok()
                .filter(|next| !hard || next.get(&pkg) == Some(&ver));
            if let Some(next) = accepted {
                solution = next;
                self.use_flag_requirements = self.compute_use_flag_requirements(&solution);
            } else {
                match previous {
                    Some(old) => {
                        self.upgrade_pins.insert(pkg.clone(), old);
                    }
                    None => {
                        self.upgrade_pins.remove(&pkg);
                    }
                }
                if !was_hard {
                    self.hard_pins.remove(&pkg);
                }
                rejected.insert((pkg, ver));
            }
        }

        let in_graph = self.in_graph_choice_pins(&root, &solution);
        if !in_graph.is_empty() {
            self.upgrade_pins.extend(in_graph.iter().cloned());
            if let Ok(next) = pubgrub::resolve(self, root.clone(), root_ver.clone()) {
                solution = next;
                self.use_flag_requirements = self.compute_use_flag_requirements(&solution);
            } else {
                for (pkg, _) in &in_graph {
                    self.upgrade_pins.remove(pkg);
                }
            }
        }

        self.selected_virtuals = solution
            .iter()
            .filter(|(package, _)| package.is_virtual())
            .map(|(package, version)| (package.clone(), version.clone()))
            .collect();
        self.packages.remove(&root);

        // Capture the solver's choice for every ceded flag before the virtual
        // UseDecision nodes are stripped from the returned solution.
        self.solved_use_decisions = solution
            .iter()
            .filter(|(p, _)| matches!(p, PortagePackage::UseDecision { .. }))
            .map(|(p, v)| (p.clone(), *v == Version::new(&[1])))
            .collect();

        Ok(solution
            .into_iter()
            .filter(|(p, _)| !p.is_virtual())
            .collect())
    }

    /// The next pin the re-solve loop should try, if any remain.
    fn next_resolve_pin(
        &self,
        solution: &SelectedDependencies<PortagePackage, Version>,
        rejected: &HashSet<(PortagePackage, Version)>,
    ) -> Option<(PortagePackage, Version, bool)> {
        let mut candidates: Vec<(PortagePackage, Version, bool)> = self
            .use_flag_requirements
            .iter()
            .filter_map(|r| {
                r.upgrade_to
                    .clone()
                    .map(|ver| (r.package.clone(), ver, false))
            })
            .collect();
        for held in self.check_held_back_targets(solution) {
            candidates.push((held.package, held.newest, true));
        }
        candidates.into_iter().find(|(pkg, ver, _)| {
            self.upgrade_pins.get(pkg) != Some(ver)
                && !rejected.contains(&(pkg.clone(), ver.clone()))
        })
    }

    /// The flags the caller ceded to the solver, with the values it chose
    ///
    /// Empty unless the caller emitted `SolverDecided` flags (Level-C). Lets the
    /// caller fold the chosen values back into its effective-USE display and
    /// report any the solver flipped. See `docs/required-use-level-c.md`.
    pub fn solved_use_decisions(&self) -> Vec<CededFlag> {
        let mut out: Vec<CededFlag> = self
            .solved_use_decisions
            .iter()
            .filter_map(|(node, &value)| {
                let (cpn, flag) = self.use_decision_meta.get(node)?;
                let preferred = self
                    .use_decision_prefer
                    .get(node)
                    .map(|v| *v == Version::new(&[1]));
                Some(CededFlag {
                    cpn: *cpn,
                    flag: *flag,
                    value,
                    flipped: preferred != Some(value),
                })
            })
            .collect();
        out.sort_by(|a, b| {
            a.cpn
                .cmp(&b.cpn)
                .then_with(|| a.flag.as_str().cmp(b.flag.as_str()))
        });
        out
    }

    /// Returns true if the deps of `vd` transitively reach any installed CPN,
    /// descending up to `depth` levels through `__internal__/*` virtual packages
    pub(crate) fn deps_reach_installed(&self, vd: &VersionData, depth: u8) -> bool {
        for (dep_pkg, _) in vd.constraints() {
            if dep_pkg.is_virtual() {
                if depth > 0
                    && let Some(dep_data) = self.packages.get(dep_pkg)
                {
                    for dep_vd in dep_data.versions.values() {
                        if self.deps_reach_installed(dep_vd, depth - 1) {
                            return true;
                        }
                    }
                }
            } else if self.installed_cpns.contains(dep_pkg.cpn()) {
                return true;
            }
        }
        false
    }

    /// Whether every package a branch reaches is installed in the slot it would pick: emerge's
    /// `all_installed_slots`
    ///
    /// A nested `Choice`/`SlotChoice` contributes its preferred (highest) branch, i.e. the
    /// first-listed alternative or the newest slot. Other virtuals (`UseDecision`, whose
    /// `REQUIRED_USE` nodes reference each other) are not followed. `depth` bounds the walk.
    fn branch_needs_no_new_slot(&self, vd: &VersionData, depth: u8) -> bool {
        vd.constraints().all(|(p, _)| match p {
            PortagePackage::Choice { .. } | PortagePackage::SlotChoice { .. } => depth
                .checked_sub(1)
                .zip(
                    self.package_data(p)
                        .and_then(|d| d.versions.values().next_back()),
                )
                .is_some_and(|(depth, preferred)| self.branch_needs_no_new_slot(preferred, depth)),
            _ if p.is_virtual() => true,
            _ => self.installed.contains_key(p),
        })
    }

    /// Recursion budget for [`Self::branch_needs_no_new_slot`]; real provider trees are a handful
    /// of levels deep.
    const BRANCH_DEPTH_LIMIT: u8 = 16;

    /// For an all-branches-installed `||` Choice, the first-listed branch that needs no new slot
    ///
    /// emerge's `dep_zapdeps` keeps the ebuild's order and only promotes such a branch; it never
    /// compares versions of different packages. `None` keeps the default first-listed pick.
    pub(crate) fn first_branch_needing_no_new_slot<'a>(
        &self,
        candidates: &[(&'a Version, &'a VersionData)],
    ) -> Option<&'a Version> {
        let mut ordered = candidates.to_vec();
        if ordered.iter().any(|(_, vd)| vd.demoted.is_some()) {
            ordered.sort_by_key(|(_, vd)| self.demoted_preference(vd));
        }
        ordered
            .iter()
            .rev()
            .find(|(_, vd)| self.branch_needs_no_new_slot(vd, Self::BRANCH_DEPTH_LIMIT))
            .map(|(v, _)| *v)
    }

    /// Soft pins moving each `||` with no installed branch to its first-listed branch already in the plan
    ///
    /// emerge's `dep_zapdeps` promotes such a branch. A branch counts only when the solution still reaches
    /// all of it with the contested groups' edges cut, so what those groups pulled in does not.
    fn in_graph_choice_pins(
        &self,
        root: &PortagePackage,
        solution: &SelectedDependencies<PortagePackage, Version>,
    ) -> Vec<(PortagePackage, Version)> {
        let in_solution = |vd: &VersionData| {
            vd.constraints()
                .all(|(p, vs)| solution.get(p).is_some_and(|v| vs.contains(v)))
        };
        let contested: Vec<_> = solution
            .iter()
            .filter(|(p, _)| matches!(p, PortagePackage::Choice { .. }))
            .filter_map(|(choice, chosen)| {
                let mut branches: Vec<_> = self.packages.get(choice)?.versions.iter().collect();
                let installed_branch = branches.iter().any(|(_, vd)| {
                    vd.constraints()
                        .any(|(p, _)| self.installed.contains_key(p))
                });
                let rival = branches
                    .iter()
                    .any(|(v, vd)| *v != chosen && in_solution(vd));
                if installed_branch || !rival {
                    return None;
                }
                if branches.iter().any(|(_, vd)| vd.demoted.is_some()) {
                    branches.sort_by_key(|(_, vd)| self.demoted_preference(vd));
                }
                Some((choice, chosen, branches))
            })
            .collect();
        if contested.is_empty() {
            return Vec::new();
        }

        let nodes: Vec<(&PortagePackage, &Version)> = solution.iter().collect();
        let index: HashMap<&PortagePackage, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, (p, _))| (*p, i))
            .collect();
        let Some(&start) = index.get(root) else {
            return Vec::new();
        };
        let edges: Vec<Vec<usize>> = nodes
            .iter()
            .map(|(p, v)| match self.compute_dependencies(p, v) {
                Dependencies::Available(deps) => deps
                    .iter()
                    .filter(|(t, vs)| solution.get(t).is_some_and(|v| vs.contains(v)))
                    .filter_map(|(t, _)| index.get(t).copied())
                    .collect(),
                Dependencies::Unavailable(_) => Vec::new(),
            })
            .collect();

        // Cut every contested group at once: two groups listing the same branch must not prop each other up.
        let mut reached = vec![false; nodes.len()];
        for (choice, _, _) in &contested {
            reached[index[choice]] = true;
        }
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            if !std::mem::replace(&mut reached[i], true) {
                stack.extend(&edges[i]);
            }
        }
        for (choice, _, _) in &contested {
            reached[index[choice]] = false;
        }

        let in_graph = |vd: &VersionData| {
            !vd.demoted.is_some_and(|b| b.circular)
                && in_solution(vd)
                && vd
                    .constraints()
                    .all(|(p, _)| index.get(p).is_some_and(|&i| reached[i]))
        };
        let mut pins = Vec::new();
        for (choice, chosen, branches) in contested {
            if let Some((best, _)) = branches.iter().rev().find(|(_, vd)| in_graph(vd))
                && *best != chosen
            {
                pins.push((choice.clone(), (*best).clone()));
            }
        }
        pins
    }

    /// Sort key putting a demoted group back in the ebuild's order, except that a circular branch
    /// stays last unless an installed version satisfies it (emerge's circular-dep exemption)
    fn demoted_preference(&self, vd: &VersionData) -> (bool, u64) {
        let Some(branch) = vd.demoted else {
            return (false, 0);
        };
        let installed_satisfies = || {
            vd.constraints()
                .all(|(p, vs)| self.installed.get(p).is_some_and(|(v, _)| vs.contains(v)))
        };
        (
            !branch.circular || installed_satisfies(),
            branch.listed_rank,
        )
    }
}

/// Evaluate a single USE dep given the dep's effective state and the parent's
/// flag state (for Conditional/Equal kinds)
///
/// Returns `Some(requires_enabled)` when the constraint fires and is violated,
/// `None` when it is satisfied or the condition does not apply.
fn register_virtual_choices(
    packages: &mut HashMap<PortagePackage, PackageData>,
    choices: Vec<convert::VirtualChoice>,
    owner: &PortagePackage,
    branch_blockers: &mut Vec<BranchBlocker>,
) {
    for vc in choices {
        let gate = vc.package.clone();
        let entry = packages.entry(vc.package).or_insert_with(|| PackageData {
            versions: VersionMap::new(),
        });
        for (ver, deps) in vc.versions {
            // Merge, don't overwrite: a UseDecision node can be produced by both
            // the conditional-dep path and the REQUIRED_USE encoder for the same
            // (cpn, flag). Selecting a version must enforce *all* of its deps.
            match entry.versions.get_mut(&ver) {
                Some(existing) => {
                    existing.by_class[0].extend(deps);
                }
                None => {
                    let vd = VersionData::from_by_class(vec![deps, vec![], vec![], vec![], vec![]]);
                    entry.versions.insert(ver, vd);
                }
            }
        }
        // Attach per-branch USE dep constraints so choose_version() can evaluate
        // which OR-group branch is already satisfied without rebuilds.
        for (ver, udeps) in vc.branch_use_deps {
            if !udeps.is_empty()
                && let Some(vd) = entry.versions.get_mut(&ver)
            {
                vd.use_deps = udeps;
            }
        }
        // Keep per-branch blockers keyed by the virtual version that activates
        // them: the virtual node itself never reaches the plan.
        for (ver, blockers) in vc.branch_blockers {
            for blocker in blockers {
                branch_blockers.push(BranchBlocker {
                    owner: owner.clone(),
                    gate: gate.clone(),
                    gate_version: ver.clone(),
                    blocker,
                });
            }
        }
        for (ver, branch) in vc.demoted_branches {
            if let Some(vd) = entry.versions.get_mut(&ver) {
                vd.demoted = Some(branch);
            }
        }
    }
}

/// Mark a virtual `Choice`/`SlotChoice` branch as needing an unmask when
/// every way of satisfying it does
///
/// A branch is tagged when any of its constraint targets has no untagged
/// candidate in range (a real package whose accepted set is empty there, or a
/// nested virtual that is itself fully tagged). Iterated to a fixpoint so the
/// tag propagates outward through nested `||`-over-slot-choice shapes. Without
/// this, a first-listed branch satisfiable only via masked versions wins
/// `choose_version`'s `max()` silently — both branches are satisfiable, so
/// PubGrub never backtracks into the untagged one.
type VirtualBranch = (
    PortagePackage,
    Version,
    Vec<(PortagePackage, PortageVersionSet)>,
);

fn propagate_needs_unmask(packages: &mut HashMap<PortagePackage, PackageData>) {
    let mut branches: Vec<VirtualBranch> = Vec::new();
    for (pkg, data) in packages.iter() {
        if !matches!(
            pkg,
            PortagePackage::Choice { .. } | PortagePackage::SlotChoice { .. }
        ) {
            continue;
        }
        for (ver, vd) in data.versions.iter() {
            let targets: Vec<_> = vd
                .constraints()
                .map(|(p, vs)| (p.clone(), vs.clone()))
                .collect();
            // The allow-none branch (no deps) always stays untagged.
            if !targets.is_empty() {
                branches.push((pkg.clone(), ver.clone(), targets));
            }
        }
    }

    loop {
        let mut changed = false;
        for (node, ver, targets) in &branches {
            let tagged = targets.iter().any(|(tpkg, tvs)| {
                packages.get(tpkg).is_none_or(|d| {
                    !d.versions
                        .iter()
                        .any(|(v, vd)| tvs.contains(v) && !vd.needs_unmask)
                })
            });
            if let Some(data) = packages.get_mut(node)
                && let Some(vd) = data.versions.get_mut(ver)
                && vd.needs_unmask != tagged
            {
                vd.needs_unmask = tagged;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests;
