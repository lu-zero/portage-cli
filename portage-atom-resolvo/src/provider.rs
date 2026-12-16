//! Bridge between portage-atom and resolvo's [`DependencyProvider`] trait
//!
//! [`PortageDependencyProvider`] pre-populates a [`PortagePool`] from a
//! [`PackageRepository`] and implements both [`Interner`] and
//! [`DependencyProvider`] so that [`resolvo::Solver`] can resolve
//! Portage-style dependencies.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{
    Blocker, Cpn, Cpv, Dep, DepEntry, DepList, Operator, SlotDep, SlotOperator, UseDefault, UseDep,
    UseDepKind, Version,
};
use portage_solver::{
    BlockerHit, BlockerVictim, CededFlag, DepClass, DroppedDep, HeldBackTarget, InstalledPackage,
    InstalledPolicy, InstalledVersion, MergeRoot, PackageDeps, PackageRepository, Plan,
    RequiredUse, SelectedPackage, Selection, SelectionFacts, SlotOperatorBinding, SolveError,
    Solver as SolverTrait, TargetSpec, UseConfig, UseDemand, UseFlagRequirement, UseFlagState,
    VersionFacts, Violation,
};
use resolvo::{
    Candidates, Condition, ConditionId, ConditionalRequirement, DenseIndex, Dependencies,
    HintDependenciesAvailable, KnownDependencies, NameId, Requirement, SolvableId, SolverCache,
    StringId, VersionSetId, VersionSetUnionId,
};
use version_ranges::Ranges;

use crate::pool::{
    Candidate, DepEdge, InstalledEntry, InstalledSet, PackageName, PortagePool, VersionConstraint,
};
use crate::version_match::version_matches;

/// Category of the bridge's synthetic solvables, kept out of real plans.
pub(crate) const INTERNAL_CATEGORY: &str = "__internal__";

/// The decision node for one ceded `(cpn, flag)` pair
///
/// A single internal name holds an off (version 0) and an on (version 1)
/// solvable, so resolvo's one-solvable-per-name rule is the mutual exclusion.
/// The preferred solvable is handed to the solver as `Candidates::favored`.
struct FlagDecision {
    /// Version-0 solvable (flag off)
    off: SolvableId,
    /// Version-1 solvable (flag on)
    on: SolvableId,
    /// Version set matching only the off solvable
    off_vs: VersionSetId,
    /// Version set matching only the on solvable
    on_vs: VersionSetId,
    /// Condition true when the flag is off
    off_condition: ConditionId,
    /// Condition true when the flag is on
    on_condition: ConditionId,
    /// Any-version set on the decision name, injected into every solvable that
    /// references the flag so the solver must pick a value
    choice: VersionSetId,
    /// Bias toward the caller's configured value
    prefer: bool,
}

/// One installed instance as `||` branch ranking sees it
struct InstalledInstance {
    active_use: Vec<Interned<DefaultInterner>>,
    iuse: Vec<Interned<DefaultInterner>>,
}

/// Mutable state threaded through dependency tree conversion
struct ConvertContext<'a> {
    pool: &'a mut PortagePool,
    slots: &'a mut HashMap<(Cpn, MergeRoot), Vec<NameId>>,
    rebuild_triggers: &'a mut HashSet<VersionSetId>,
    flag_decisions: &'a HashMap<(Cpn, Interned<DefaultInterner>), FlagDecision>,
    /// The package whose dependency tree is being converted
    cpn: Cpn,
    /// Merge root the current dependency class resolves against
    dep_root: MergeRoot,
    use_config: &'a UseConfig,
    /// Flags whose decision node this solvable references, in encounter order
    encountered_flags: Vec<Interned<DefaultInterner>>,
    candidates: &'a mut HashMap<NameId, Vec<SolvableId>>,
    dep_map: &'a mut HashMap<SolvableId, KnownDependencies>,
    xof_counter: &'a mut usize,
    /// Unions built over a CPN's slots, reordered at resolve time
    slot_unions: &'a mut Vec<VersionSetUnionId>,
    /// Dependencies whose package has no candidate at all
    dropped_deps: &'a mut Vec<DroppedDep>,
    /// Parent solvable of each dropped dep, in the same order
    dropped_parents: &'a mut Vec<SolvableId>,
    /// The solvable whose dependency tree is being converted
    parent_sid: SolvableId,
    /// Blockers met so far, with the branch gates that must hold for them
    gated_blockers: Vec<GatedBlocker>,
    /// Version sets of the branches enclosing the current position
    gates: Vec<VersionSetId>,
    /// Depth inside `|| ( )`, whose selected alternative is not recorded
    opaque_branch: usize,
    /// Host (BROOT) packages that satisfy an edge without being built
    host_installed: &'a [InstalledPackage],
    /// Whether the current class's edges are host-filtered
    host_filter: bool,
    /// Installed instances by `(cpn, slot)`, for `||` branch ranking
    installed: &'a HashMap<(Cpn, Option<Interned<DefaultInterner>>), Vec<InstalledInstance>>,
}

/// A guard literal in a `REQUIRED_USE` context
///
/// `active` is the condition that makes the guard true; the version sets name
/// its active and inactive values so a clause can be escaped when the body is
/// unsatisfiable.
struct GuardLit {
    active_solvable: SolvableId,
    inactive_vs: VersionSetId,
}

/// One `REQUIRED_USE` operand after partial evaluation against the USE policy
enum RuOperand {
    /// A flag fixed by policy; the payload respects the operand's `!`
    Fixed(bool),
    /// A ceded flag: the version sets that satisfy and falsify the operand,
    /// and whether `sat` is the caller's preferred value
    Free {
        sat: VersionSetId,
        unsat: VersionSetId,
        preferred: bool,
    },
}

/// One target's accumulated USE demands in the post-solve pass
#[derive(Clone, Default)]
struct UseAcc {
    version: Option<Version>,
    slot: Option<Interned<DefaultInterner>>,
    enable: BTreeSet<Interned<DefaultInterner>>,
    disable: BTreeSet<Interned<DefaultInterner>>,
    requirers: BTreeSet<String>,
    demands: Vec<UseDemand>,
}

impl UseAcc {
    /// Record that `requirer` needs `flag` at `need` on this target; returns whether the flag sets grew
    fn record(&mut self, flag: Interned<DefaultInterner>, need: bool, requirer: &str) -> bool {
        self.requirers.insert(requirer.to_string());
        if need {
            self.enable.insert(flag)
        } else {
            self.disable.insert(flag)
        }
    }
}

/// Accumulated USE demands, keyed by the target package
///
/// Each pass reads the flag state of the previous one, so what a pass records does not depend
/// on the order it visits the parents in.
#[derive(Default)]
struct UseAccumulator {
    by_target: HashMap<Cpn, UseAcc>,
    grown: bool,
}

impl UseAccumulator {
    /// The entry for `target`, stamped with its version and slot on first use
    fn entry(&mut self, target: &Candidate) -> &mut UseAcc {
        let entry = self.by_target.entry(target.cpv.cpn).or_default();
        if entry.version.is_none() {
            entry.version = Some(target.cpv.version.clone());
            entry.slot = target.slot;
        }
        entry
    }
}

/// A root atom's USE deps, interned for the current solve
struct RootUseDep {
    requirement: ConditionalRequirement,
    use_deps: Vec<UseDep>,
    label: String,
}

/// Whether a `[flag]` USE-dep is violated, and the value the target needs
///
/// `Some(true)` means the target must enable the flag, `Some(false)` that it
/// must disable it, `None` that the constraint already holds.
fn eval_violated_use_dep(
    kind: UseDepKind,
    target_enabled: bool,
    parent_enabled: bool,
) -> Option<bool> {
    match kind {
        UseDepKind::Enabled => (!target_enabled).then_some(true),
        UseDepKind::Disabled => target_enabled.then_some(false),
        UseDepKind::Conditional => (parent_enabled && !target_enabled).then_some(true),
        UseDepKind::ConditionalInverse => (!parent_enabled && target_enabled).then_some(false),
        UseDepKind::Equal => (target_enabled != parent_enabled).then_some(parent_enabled),
        UseDepKind::EqualInverse => (target_enabled == parent_enabled).then_some(!parent_enabled),
    }
}

/// The group constructors `REQUIRED_USE` shares
#[derive(Clone, Copy)]
enum RuGroup {
    Any,
    Exactly,
    AtMost,
}

/// Dependency provider bridging portage-atom types to the resolvo solver
///
/// Construction eagerly walks every package in the repository, interns all
/// solvables and dependency trees into the pool, and pre-computes
/// [`KnownDependencies`] for each solvable. The resulting provider is
/// read-only and suitable for passing to [`resolvo::Solver::new`].
pub struct PortageDependencyProvider {
    pub(crate) pool: PortagePool,
    /// Pre-computed candidates per name
    candidates: HashMap<NameId, Vec<SolvableId>>,
    /// Pre-computed dependencies per solvable
    dependencies: HashMap<SolvableId, KnownDependencies>,
    /// Map from unversioned CPN to all slotted NameIds known for that CPN
    cpn_slots: HashMap<(Cpn, MergeRoot), Vec<NameId>>,
    /// Version sets that carry a `:=` slot operator (rebuild trigger)
    /// When the dependency's slot or sub-slot changes, the dependent
    /// package must be rebuilt.
    rebuild_triggers: HashSet<VersionSetId>,
    /// Decision nodes for ceded USE flags, one per `(cpn, flag)`
    flag_decisions: HashMap<(Cpn, Interned<DefaultInterner>), FlagDecision>,
    /// Reverse index from a decision node's name to its `(cpn, flag)` key
    decision_names: HashMap<NameId, (Cpn, Interned<DefaultInterner>)>,
    /// SolvableId to favor per NameId (installed, soft preference)
    favored: HashMap<NameId, SolvableId>,
    /// SolvableId to lock per NameId (installed, hard constraint)
    locked: HashMap<NameId, SolvableId>,
    /// Whether to prefer newest versions over installed ones (`--update` semantics)
    prefer_update: bool,
    /// `--nodeps`: real packages report no dependencies
    nodeps: bool,
    /// Keep an installed root target that already satisfies its atom
    selective_no_update: bool,
    /// Names named by the current target set; they are never favored
    target_names: HashSet<NameId>,
    /// Repair targets: installed packages the plan must keep satisfied
    repair_names: HashSet<NameId>,
    /// Installed version and sub-slot per name, for repair target ordering
    installed_at: HashMap<NameId, (Version, Option<Interned<DefaultInterner>>)>,
    /// Root atoms' USE deps as the caller registered them
    root_use_specs: Vec<(TargetSpec, Vec<UseDep>, String)>,
    /// The same, interned for the current solve
    root_use_deps: Vec<RootUseDep>,
    /// `||` branch solvables a re-solve tries first, because the plan already holds them
    preferred_branches: HashSet<SolvableId>,
    /// Installed packages registered by the caller, materialized on demand
    installed_entries: Vec<InstalledEntry>,
    /// Installed versions the repository carried at construction, keyed by CPV
    ///
    /// Supplies the recorded metadata and built USE a caller would otherwise
    /// duplicate when it also registers the package through [`SolverTrait`].
    repo_installed: HashMap<(Cpn, Version), InstalledVersion>,
    /// Solvables representing an installed package (for the same-version tie-break)
    installed_solvables: HashSet<SolvableId>,
    /// Installed solvables for a version the repository does not offer
    installed_only_solvables: HashSet<SolvableId>,
    /// Installed instances by `(cpn, slot)`, for `||` branch ranking
    installed_instances: HashMap<(Cpn, Option<Interned<DefaultInterner>>), Vec<InstalledInstance>>,
    /// The knob state the installed solvables were materialized under, plus the
    /// number of entries; equal means [`Self::materialize_installed`] is a no-op.
    materialized: Option<(InstalledKnobs, usize)>,
    /// Whether a cross build's host-root packages list their build deps
    host_build_deps: bool,
    /// Whether a kept installed package also lists DEPEND/BDEPEND
    kept_build_deps: bool,
    /// Expand every installed package as a rebuild (`--emptytree`)
    rebuild_tree: bool,
    /// Prefer the newest slot over a favored installed one for `:*` deps
    prefer_newest_slot: bool,
    /// Dual-root mode: key nodes by `(package, MergeRoot)`
    cross_active: bool,
    /// Genuine foreign-arch cross build (`CHOST != CBUILD`), not a same-arch offset
    is_cross_arch: bool,
    /// A deep update lists build edges the host already satisfies
    walk_satisfied_build_deps: bool,
    /// Cross `--root-deps=rdeps`: drop a target package's `DEPEND`
    root_deps_rdeps: bool,
    /// Host-root (BROOT) packages registered by the caller
    host_installed: Vec<InstalledPackage>,
    /// Target repository solvables, reconverted when the cross mode changes
    real_solvables: Vec<SolvableId>,
    /// Host-root mirrors of the repository solvables
    host_solvables: Vec<SolvableId>,
    /// Host-root names already mirrored
    host_mirrored: HashSet<NameId>,
    /// The mode the dependency trees were last converted under
    conversion: Option<ConversionMode>,
    /// Unions over a CPN's slots, reordered once the installed set is known
    slot_unions: Vec<VersionSetUnionId>,
    /// Next synthetic group id, shared with late dependency conversion
    xof_counter: usize,
    /// Dependencies dropped because their package has no candidate at all,
    /// with the available sibling branches of their `||` group
    dropped_deps: Vec<DroppedDep>,
    /// The solvable each dropped dep was declared by, in the same order
    dropped_parents: Vec<SolvableId>,
    /// Blockers per owning solvable, each with its branch gates
    branch_blockers: HashMap<SolvableId, Vec<GatedBlocker>>,
}

/// Where an installed solvable sits: its name and the slot facts of its version.
struct InstalledLocation {
    name_id: NameId,
    slot: Option<Interned<DefaultInterner>>,
    subslot: Option<Interned<DefaultInterner>>,
    repo: Option<Interned<DefaultInterner>>,
}

/// Inputs that change how a solvable's dependency tree is routed.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ConversionMode {
    cross: bool,
    cross_arch: bool,
    rdeps: bool,
    host_build_deps: bool,
    prefer_update: bool,
    walk_satisfied_build_deps: bool,
    rebuild_tree: bool,
    hosts: usize,
    installed: usize,
}

/// Knobs that change the dependency set of a kept installed solvable.
#[derive(Clone, Copy, PartialEq, Eq)]
struct InstalledKnobs {
    kept_build_deps: bool,
    rebuild_tree: bool,
}

impl PortageDependencyProvider {
    /// Build a provider from a repository
    ///
    /// Each candidate's USE conditionals are evaluated from its own
    /// [`PackageRepository::desired_use`]. Flags the caller ceded to the
    /// solver get `__internal__/USE_<flag>` solvables and resolvo conditions
    /// so the SAT solver can decide them.
    pub fn new(repo: &dyn PackageRepository) -> Self {
        Self::with_installed(repo, &InstalledSet::default())
    }

    /// Build a provider from a repository, a [`UseConfig`], and an
    /// [`InstalledSet`] describing packages already installed on the system.
    ///
    /// Installed packages found in the repository are matched by CPV and
    /// marked as [`InstalledPolicy::Favor`] or [`InstalledPolicy::Lock`].
    /// Installed packages *not* in the repository are injected as extra
    /// solvables so the solver can reference them.
    pub fn with_installed(repo: &dyn PackageRepository, installed: &InstalledSet) -> Self {
        Self::with_installed_seeded(repo, installed, repo.all_packages())
    }

    /// Build a provider over only the packages reachable from `seeds`.
    ///
    /// The closure is a superset for any USE outcome: a dependency atom is
    /// followed on both sides of its USE conditional and into every `||`
    /// branch. Every CPN the repository reports as installed is seeded too,
    /// so installed matching stays eager. [`Self::new`] and
    /// [`Self::with_installed`] seed the whole tree.
    pub fn with_installed_seeded(
        repo: &dyn PackageRepository,
        installed: &InstalledSet,
        seeds: Vec<Cpn>,
    ) -> Self {
        let mut pool = PortagePool::new();
        let mut candidates: HashMap<NameId, Vec<SolvableId>> = HashMap::new();
        let dep_map: HashMap<SolvableId, KnownDependencies> = HashMap::new();
        let mut cpn_slots: HashMap<(Cpn, MergeRoot), Vec<NameId>> = HashMap::new();
        let mut real_solvables: Vec<SolvableId> = Vec::new();
        let rebuild_triggers: HashSet<VersionSetId> = HashSet::new();
        // Phase 1: intern all real solvables.

        // (cpn, flag) -> whether any ceding version prefers the flag on.
        let mut solver_flags: HashMap<(Cpn, Interned<DefaultInterner>), bool> = HashMap::new();
        let mut repo_installed: HashMap<(Cpn, Version), InstalledVersion> = HashMap::new();
        let mut queue: VecDeque<Cpn> = seeds.into_iter().collect();
        let mut seen: HashSet<Cpn> = queue.iter().copied().collect();
        // Installed packages stay eager: their CPNs join the closure even
        // when nothing reachable references them.
        for cpn in repo.all_packages() {
            if !repo.installed_for(&cpn).is_empty() && seen.insert(cpn) {
                queue.push_back(cpn);
            }
        }
        for entry in &installed.entries {
            let cpn = entry.package.cpn;
            if seen.insert(cpn) {
                queue.push_back(cpn);
            }
            if let Some(facts) = &entry.facts {
                enqueue_dep_cpns(
                    &facts.deps,
                    &installed_package_use(&entry.package),
                    &mut seen,
                    &mut queue,
                );
            }
        }
        while let Some(cpn) = queue.pop_front() {
            let installed_versions = repo.installed_for(&cpn);
            let versions_data = repo.versions_for(&cpn);
            for installed in installed_versions {
                repo_installed.insert((cpn, installed.version.clone()), installed.clone());
                // A twin of an unoffered version converts with its built USE
                // even when rebuilt; only an offered, non-kept one reads desired.
                let offered = versions_data
                    .iter()
                    .any(|(cpv, _)| cpv.version == installed.version);
                let use_cfg = if installed.kept || !offered {
                    installed.built_use.clone()
                } else {
                    repo.desired_use(&Cpv::new(cpn, installed.version.clone()))
                };
                enqueue_dep_cpns(&installed.meta.deps, &use_cfg, &mut seen, &mut queue);
            }
            for (cpv, facts) in versions_data {
                let desired_use = repo.desired_use(&cpv);
                for flag in desired_use.solver_decided_flags() {
                    let prefer = matches!(
                        desired_use.get(flag),
                        UseFlagState::SolverDecided { prefer: true }
                    );
                    *solver_flags.entry((cpv.cpn, flag)).or_insert(false) |= prefer;
                }
                let pkg_name = PackageName {
                    cpn: cpv.cpn,
                    slot: facts.slot,
                };
                let name_id = pool.intern_name(pkg_name);

                // Track all slotted NameIds per CPN.
                let slot_list = cpn_slots.entry((cpv.cpn, MergeRoot::Target)).or_default();
                if !slot_list.contains(&name_id) {
                    slot_list.push(name_id);
                }

                let pkg_deps = facts.deps.clone();
                let sid = pool.intern_solvable(
                    name_id,
                    Candidate {
                        cpv: cpv.clone(),
                        slot: facts.slot,
                        subslot: facts.subslot,
                        repo: facts.repo,
                        dependencies: facts.deps,
                        desired_use: desired_use.clone(),
                        required_use: facts.required_use,
                        needs_unmask: facts.needs_unmask,
                        live: facts.live,
                        installed_only: false,
                    },
                );
                candidates.entry(name_id).or_default().push(sid);
                real_solvables.push(sid);
                enqueue_dep_cpns(&pkg_deps, &desired_use, &mut seen, &mut queue);
                // The kept twin of this version converts the same deps with its
                // built USE, so its closure is needed alongside the desired one.
                if let Some(kept) = installed_versions
                    .iter()
                    .find(|i| i.kept && i.version == cpv.version)
                {
                    enqueue_dep_cpns(&pkg_deps, &kept.built_use, &mut seen, &mut queue);
                }
            }
        }

        // The slot list is the repository's version-ranked order, not the
        // order packages happened to be interned in.
        for ((cpn, root), names) in &mut cpn_slots {
            if *root != MergeRoot::Target {
                continue;
            }
            let mut ordered: Vec<NameId> = repo
                .slots_for(cpn)
                .iter()
                .map(|slot| {
                    pool.intern_name(PackageName {
                        cpn: *cpn,
                        slot: Some(*slot),
                    })
                })
                .collect();
            for name in names.iter() {
                if !ordered.contains(name) {
                    ordered.push(*name);
                }
            }
            *names = ordered;
        }

        // Phase 1.5: one decision node per ceded `(cpn, flag)`.
        //
        // USE is package policy, so the node is scoped to the package: two
        // packages ceding the same flag get independent decisions.
        let mut flag_decisions: HashMap<(Cpn, Interned<DefaultInterner>), FlagDecision> =
            HashMap::new();
        let mut decision_names: HashMap<NameId, (Cpn, Interned<DefaultInterner>)> = HashMap::new();

        // Sorted: resolution must not depend on HashMap iteration order.
        let mut solver_flags: Vec<((Cpn, Interned<DefaultInterner>), bool)> =
            solver_flags.into_iter().collect();
        solver_flags.sort_by(|a, b| {
            a.0.0
                .to_string()
                .cmp(&b.0.0.to_string())
                .then_with(|| a.0.1.as_str().cmp(b.0.1.as_str()))
        });

        for ((cpn, flag), prefer) in solver_flags {
            let decision_cpn = Cpn::new(
                INTERNAL_CATEGORY,
                format!("USE_{}_{}", cpn.to_string().replace('/', "_"), flag),
            );
            let name_id = pool.intern_name(PackageName {
                cpn: decision_cpn,
                slot: None,
            });

            let mut sids = Vec::with_capacity(2);
            for version in ["0", "1"] {
                let sid = pool.intern_solvable(
                    name_id,
                    Candidate {
                        cpv: Cpv {
                            cpn: decision_cpn,
                            version: Version::parse(version).expect("0 and 1 are versions"),
                        },
                        slot: None,
                        subslot: None,
                        repo: None,
                        dependencies: PackageDeps::default(),
                        desired_use: UseConfig::default(),
                        required_use: None,
                        needs_unmask: false,
                        live: false,
                        installed_only: false,
                    },
                );
                candidates.entry(name_id).or_default().push(sid);
                sids.push(sid);
            }
            let (off, on) = (sids[0], sids[1]);

            let mut version_set = |version: &str| {
                pool.intern_version_set(
                    name_id,
                    VersionConstraint {
                        cpn: decision_cpn,
                        operator: Operator::Equal,
                        version: Version::parse(version).expect("0 and 1 are versions"),
                        glob: false,
                        slot: None,
                        subslot: None,
                        repo: None,
                        use_constraints: vec![],
                        version_set: None,
                    },
                )
            };
            let off_vs = version_set("0");
            let on_vs = version_set("1");
            // One version set over both solvables, not a union of the two: only
            // then does the solver sort the candidates and honour `favored`.
            let choice_vs = pool.intern_version_set(
                name_id,
                VersionConstraint {
                    cpn: decision_cpn,
                    operator: Operator::GreaterOrEqual,
                    version: Version::parse("0").expect("0 is a version"),
                    glob: false,
                    slot: None,
                    subslot: None,
                    repo: None,
                    use_constraints: vec![],
                    version_set: None,
                },
            );
            let off_condition = pool.intern_condition(Condition::Requirement(off_vs));
            let on_condition = pool.intern_condition(Condition::Requirement(on_vs));

            decision_names.insert(name_id, (cpn, flag));
            flag_decisions.insert(
                (cpn, flag),
                FlagDecision {
                    off,
                    on,
                    off_vs,
                    on_vs,
                    off_condition,
                    on_condition,
                    choice: choice_vs,
                    prefer,
                },
            );
        }

        Self {
            pool,
            candidates,
            dependencies: dep_map,
            cpn_slots,
            rebuild_triggers,
            flag_decisions,
            decision_names,
            favored: HashMap::new(),
            locked: HashMap::new(),
            prefer_update: false,
            target_names: HashSet::new(),
            repair_names: HashSet::new(),
            installed_at: HashMap::new(),
            root_use_specs: Vec::new(),
            root_use_deps: Vec::new(),
            preferred_branches: HashSet::new(),
            installed_entries: installed.entries.clone(),
            repo_installed,
            installed_solvables: HashSet::new(),
            installed_only_solvables: HashSet::new(),
            installed_instances: HashMap::new(),
            materialized: None,
            host_build_deps: false,
            kept_build_deps: false,
            nodeps: false,
            selective_no_update: false,
            rebuild_tree: false,
            prefer_newest_slot: false,
            cross_active: false,
            is_cross_arch: false,
            walk_satisfied_build_deps: false,
            root_deps_rdeps: false,
            host_installed: Vec::new(),
            real_solvables,
            host_solvables: Vec::new(),
            host_mirrored: HashSet::new(),
            conversion: None,
            slot_unions: Vec::new(),
            xof_counter: 0,
            dropped_deps: Vec::new(),
            dropped_parents: Vec::new(),
            branch_blockers: HashMap::new(),
        }
    }

    /// Convert one solvable's dependency tree into requirements.
    fn convert_solvable(&mut self, sid: SolvableId, pkg_deps: PackageDeps) {
        let mut requirements = Vec::new();
        let candidate = self.pool.resolve_solvable(sid);
        let desired_use = candidate.desired_use.clone();
        let required_use = candidate.required_use.clone();
        let cpn = candidate.cpv.cpn;
        let owner = self.pool.name_root(self.pool.solvable_name(sid));
        let kept = self.installed_solvables.contains(&sid);
        let (cross, cross_arch, rdeps) =
            (self.cross_active, self.is_cross_arch, self.root_deps_rdeps);
        let (host_build_deps, rebuild_tree, prefer_update, walk_satisfied_build_deps) = (
            self.host_build_deps,
            self.rebuild_tree,
            self.prefer_update,
            self.walk_satisfied_build_deps,
        );
        let host_installed = self.host_installed.as_slice();

        let mut ctx = ConvertContext {
            pool: &mut self.pool,
            slots: &mut self.cpn_slots,
            rebuild_triggers: &mut self.rebuild_triggers,
            flag_decisions: &self.flag_decisions,
            cpn,
            dep_root: MergeRoot::Target,
            use_config: &desired_use,
            encountered_flags: Vec::new(),
            candidates: &mut self.candidates,
            dep_map: &mut self.dependencies,
            xof_counter: &mut self.xof_counter,
            slot_unions: &mut self.slot_unions,
            dropped_deps: &mut self.dropped_deps,
            dropped_parents: &mut self.dropped_parents,
            parent_sid: sid,
            gated_blockers: Vec::new(),
            gates: Vec::new(),
            opaque_branch: 0,
            host_installed,
            host_filter: false,
            installed: &self.installed_instances,
        };
        for (class, entries) in pkg_deps.iter_classes() {
            let Some(route) = route_root(
                cross,
                cross_arch,
                rdeps,
                owner,
                class,
                kept,
                host_build_deps,
            ) else {
                continue;
            };
            ctx.dep_root = route.root;
            ctx.host_filter = match route.host_filter {
                HostFilter::None => false,
                HostFilter::Always => !rebuild_tree,
                HostFilter::UnlessDeep => {
                    !rebuild_tree && !prefer_update && !walk_satisfied_build_deps
                }
            };
            Self::convert_deps(entries, &mut ctx, &mut requirements);
        }
        if let Some(ru) = &required_use {
            Self::convert_required_use(ru, &mut ctx, &mut requirements);
        }

        // Inject choice requirements for each solver-decided flag
        // referenced by this solvable's dependency tree.
        for flag in &ctx.encountered_flags {
            if let Some(fd) = ctx.flag_decisions.get(&(ctx.cpn, *flag)) {
                requirements.push(ConditionalRequirement {
                    condition: None,
                    requirement: Requirement::Single(fd.choice),
                });
            }
        }

        ctx.dep_map.insert(
            sid,
            KnownDependencies {
                requirements,
                constrains: Vec::new(),
            },
        );
        self.branch_blockers
            .insert(sid, std::mem::take(&mut ctx.gated_blockers));
    }

    /// Encode one version's `REQUIRED_USE` over the decision nodes.
    ///
    /// Fixed flags are partially evaluated; ceded flags are constrained. A
    /// group operand that is not a bare flag is left unencoded (as in pubgrub),
    /// so the caller's Level-A check still reports it.
    fn convert_required_use(
        expr: &RequiredUse,
        ctx: &mut ConvertContext<'_>,
        requirements: &mut Vec<ConditionalRequirement>,
    ) {
        let mut guards = Vec::new();
        Self::ru_clause(expr, ctx, &mut guards, requirements);
    }

    /// One `REQUIRED_USE` clause, with `guards` the enclosing ceded
    /// conditionals' active literals.
    fn ru_clause(
        expr: &RequiredUse,
        ctx: &mut ConvertContext<'_>,
        guards: &mut Vec<GuardLit>,
        out: &mut Vec<ConditionalRequirement>,
    ) {
        match expr {
            RequiredUse::All(children) => {
                for child in children {
                    Self::ru_clause(child, ctx, guards, out);
                }
            }
            RequiredUse::Flag { name, negated } => match Self::ru_operand(ctx, *name, *negated) {
                RuOperand::Free { sat, .. } => {
                    Self::ru_require(ctx, guards, Requirement::Single(sat), out);
                }
                RuOperand::Fixed(true) => {}
                RuOperand::Fixed(false) => Self::ru_escape(ctx, guards, out),
            },
            RequiredUse::AnyOf(children) => {
                Self::ru_group(children, RuGroup::Any, ctx, guards, out);
            }
            RequiredUse::ExactlyOne(children) => {
                Self::ru_group(children, RuGroup::Exactly, ctx, guards, out);
            }
            RequiredUse::AtMostOne(children) => {
                Self::ru_group(children, RuGroup::AtMost, ctx, guards, out);
            }
            RequiredUse::UseConditional {
                flag,
                negated,
                entries,
            } => {
                let ceded = matches!(
                    ctx.use_config.get(*flag),
                    UseFlagState::SolverDecided { .. }
                );
                let ids = ctx.flag_decisions.get(&(ctx.cpn, *flag)).map(|fd| {
                    if *negated {
                        (fd.off, fd.on_vs)
                    } else {
                        (fd.on, fd.off_vs)
                    }
                });
                match ids {
                    Some((active_solvable, inactive_vs)) if ceded => {
                        if !ctx.encountered_flags.contains(flag) {
                            ctx.encountered_flags.push(*flag);
                        }
                        guards.push(GuardLit {
                            active_solvable,
                            inactive_vs,
                        });
                        for entry in entries {
                            Self::ru_clause(entry, ctx, guards, out);
                        }
                        guards.pop();
                    }
                    _ => {
                        let on = matches!(ctx.use_config.get(*flag), UseFlagState::Enabled);
                        if on != *negated {
                            for entry in entries {
                                Self::ru_clause(entry, ctx, guards, out);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Classify a bare-flag operand against this package's USE policy.
    fn ru_operand(
        ctx: &mut ConvertContext<'_>,
        name: Interned<DefaultInterner>,
        negated: bool,
    ) -> RuOperand {
        if matches!(ctx.use_config.get(name), UseFlagState::SolverDecided { .. }) {
            let ids = ctx.flag_decisions.get(&(ctx.cpn, name)).map(|fd| {
                let (sat, unsat) = if negated {
                    (fd.off_vs, fd.on_vs)
                } else {
                    (fd.on_vs, fd.off_vs)
                };
                let preferred = if negated { !fd.prefer } else { fd.prefer };
                (sat, unsat, preferred)
            });
            if let Some((sat, unsat, preferred)) = ids {
                if !ctx.encountered_flags.contains(&name) {
                    ctx.encountered_flags.push(name);
                }
                return RuOperand::Free {
                    sat,
                    unsat,
                    preferred,
                };
            }
        }
        let on = matches!(ctx.use_config.get(name), UseFlagState::Enabled);
        RuOperand::Fixed(on != negated)
    }

    /// Require `requirement` when every guard is active.
    ///
    /// The clause is attached to the last guard's active solvable, so that
    /// guard is decided before the body: the solver tries to satisfy the body
    /// rather than flip a guard. This is the orientation pubgrub's encoder uses.
    fn ru_require(
        ctx: &mut ConvertContext<'_>,
        guards: &[GuardLit],
        requirement: Requirement,
        out: &mut Vec<ConditionalRequirement>,
    ) {
        let Some(last) = guards.last() else {
            out.push(ConditionalRequirement {
                condition: None,
                requirement,
            });
            return;
        };
        let mut sets: Vec<VersionSetId> = guards[..guards.len() - 1]
            .iter()
            .map(|g| g.inactive_vs)
            .collect();
        match requirement {
            Requirement::Single(vs) => sets.push(vs),
            Requirement::Union(union) => sets.extend(ctx.pool.resolve_version_set_union(union)),
        }
        let requirement = if sets.len() == 1 {
            Requirement::Single(sets[0])
        } else {
            Requirement::Union(ctx.pool.intern_version_set_union(sets))
        };
        let deps = ctx
            .dep_map
            .entry(last.active_solvable)
            .or_insert_with(|| KnownDependencies {
                requirements: Vec::new(),
                constrains: Vec::new(),
            });
        deps.requirements.push(ConditionalRequirement {
            condition: None,
            requirement,
        });
    }

    /// Force some guard inactive: the body is unsatisfiable when all are active.
    ///
    /// At top level nothing is emitted: a fixed flag we cannot change is the
    /// caller's Level-A check.
    fn ru_escape(
        ctx: &mut ConvertContext<'_>,
        guards: &[GuardLit],
        out: &mut Vec<ConditionalRequirement>,
    ) {
        if guards.is_empty() {
            return;
        }
        let sets: Vec<VersionSetId> = guards.iter().map(|g| g.inactive_vs).collect();
        let requirement = if sets.len() == 1 {
            Requirement::Single(sets[0])
        } else {
            Requirement::Union(ctx.pool.intern_version_set_union(sets))
        };
        out.push(ConditionalRequirement {
            condition: None,
            requirement,
        });
    }

    /// Encode a `||` / `^^` / `??` group of bare flags.
    fn ru_group(
        children: &[RequiredUse],
        kind: RuGroup,
        ctx: &mut ConvertContext<'_>,
        guards: &[GuardLit],
        out: &mut Vec<ConditionalRequirement>,
    ) {
        let Some(ops) = children
            .iter()
            .map(|c| match c {
                RequiredUse::Flag { name, negated } => Some(Self::ru_operand(ctx, *name, *negated)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let fixed_sat = ops
            .iter()
            .filter(|o| matches!(o, RuOperand::Fixed(true)))
            .count();
        let free: Vec<&RuOperand> = ops
            .iter()
            .filter(|o| matches!(o, RuOperand::Free { .. }))
            .collect();

        match kind {
            RuGroup::Any => {
                if fixed_sat >= 1 {
                    return;
                }
                if free.is_empty() {
                    Self::ru_escape(ctx, guards, out);
                } else {
                    Self::ru_at_least_one(ctx, &free, guards, out);
                }
            }
            RuGroup::AtMost => {
                if fixed_sat >= 2 {
                    Self::ru_escape(ctx, guards, out);
                } else if fixed_sat == 1 {
                    Self::ru_force_off(ctx, &free, guards, out);
                } else {
                    Self::ru_at_most_pairs(ctx, &free, guards, out);
                }
            }
            RuGroup::Exactly => {
                if fixed_sat >= 2 {
                    Self::ru_escape(ctx, guards, out);
                } else if fixed_sat == 1 {
                    Self::ru_force_off(ctx, &free, guards, out);
                } else if free.is_empty() {
                    Self::ru_escape(ctx, guards, out);
                } else {
                    Self::ru_at_least_one(ctx, &free, guards, out);
                    Self::ru_at_most_pairs(ctx, &free, guards, out);
                }
            }
        }
    }

    /// At least one ceded operand holds; preferred values are tried first.
    fn ru_at_least_one(
        ctx: &mut ConvertContext<'_>,
        free: &[&RuOperand],
        guards: &[GuardLit],
        out: &mut Vec<ConditionalRequirement>,
    ) {
        let mut lits: Vec<(VersionSetId, bool)> = free
            .iter()
            .filter_map(|o| match o {
                RuOperand::Free { sat, preferred, .. } => Some((*sat, *preferred)),
                RuOperand::Fixed(_) => None,
            })
            .collect();
        // Stable: preference-satisfied literals first, so the solver can meet
        // the clause without flipping a configured flag.
        lits.sort_by_key(|(_, preferred)| !preferred);
        let sets: Vec<VersionSetId> = lits.into_iter().map(|(vs, _)| vs).collect();
        let requirement = if sets.len() == 1 {
            Requirement::Single(sets[0])
        } else {
            Requirement::Union(ctx.pool.intern_version_set_union(sets))
        };
        Self::ru_require(ctx, guards, requirement, out);
    }

    /// At most one ceded operand holds, as a pairwise exclusion per pair.
    fn ru_at_most_pairs(
        ctx: &mut ConvertContext<'_>,
        free: &[&RuOperand],
        guards: &[GuardLit],
        out: &mut Vec<ConditionalRequirement>,
    ) {
        for (i, a) in free.iter().enumerate() {
            for b in free.iter().skip(i + 1) {
                if let (RuOperand::Free { unsat: a, .. }, RuOperand::Free { unsat: b, .. }) = (a, b)
                {
                    // The solver meets a union on its first literal, so list the
                    // later operand first: the first-listed flag keeps its value.
                    let union = ctx.pool.intern_version_set_union(vec![*b, *a]);
                    Self::ru_require(ctx, guards, Requirement::Union(union), out);
                }
            }
        }
    }

    /// Force every ceded operand off (a fixed operand already holds).
    fn ru_force_off(
        ctx: &mut ConvertContext<'_>,
        free: &[&RuOperand],
        guards: &[GuardLit],
        out: &mut Vec<ConditionalRequirement>,
    ) {
        for operand in free {
            if let RuOperand::Free { unsat, .. } = operand {
                Self::ru_require(ctx, guards, Requirement::Single(*unsat), out);
            }
        }
    }

    /// Recursively convert a slice of [`DepEntry`]s into resolvo requirements.
    fn convert_deps(
        entries: &[DepEntry],
        ctx: &mut ConvertContext<'_>,
        requirements: &mut Vec<ConditionalRequirement>,
    ) {
        for entry in entries {
            match entry {
                DepEntry::Atom(dep) => {
                    if ctx.host_filter
                        && dep.blocker.is_none()
                        && host_satisfied(dep, ctx.use_config, ctx.host_installed)
                    {
                        continue;
                    }
                    Self::convert_atom(dep, ctx, requirements);
                }
                DepEntry::UseConditional {
                    flag,
                    negate,
                    children,
                } => {
                    let state = ctx.use_config.get(*flag);
                    if matches!(state, UseFlagState::SolverDecided { .. })
                        && let Some(fd) = ctx.flag_decisions.get(&(ctx.cpn, *flag))
                    {
                        // Solver-decided flag — attach the appropriate condition.
                        if !ctx.encountered_flags.contains(flag) {
                            ctx.encountered_flags.push(*flag);
                        }
                        let cond_id = if *negate {
                            fd.off_condition
                        } else {
                            fd.on_condition
                        };
                        let mut cond_reqs = Vec::new();
                        ctx.gates.push(if *negate { fd.off_vs } else { fd.on_vs });
                        let host_filter = std::mem::replace(&mut ctx.host_filter, false);
                        Self::convert_deps(children, ctx, &mut cond_reqs);
                        ctx.host_filter = host_filter;
                        ctx.gates.pop();
                        for mut req in cond_reqs {
                            req.condition = Some(cond_id);
                            requirements.push(req);
                        }
                    } else {
                        // Eager evaluation (enabled/disabled).
                        let flag_active = matches!(state, UseFlagState::Enabled);
                        let include = if *negate { !flag_active } else { flag_active };
                        if include {
                            let host_filter = std::mem::replace(&mut ctx.host_filter, false);
                            Self::convert_deps(children, ctx, requirements);
                            ctx.host_filter = host_filter;
                        }
                    }
                }
                DepEntry::AnyOf(alternatives) => {
                    Self::convert_any_of(alternatives, ctx, requirements);
                }
                // `^^`/`??` are only valid in REQUIRED_USE (PMS 8.1); in a
                // dependency spec fall back to the plain `||` reading.
                DepEntry::ExactlyOneOf(alternatives) | DepEntry::AtMostOneOf(alternatives) => {
                    Self::convert_any_of(alternatives, ctx, requirements);
                }
                DepEntry::AllOf(children) => {
                    Self::convert_deps(children, ctx, requirements);
                }
            }
        }
    }

    /// Convert a single dependency atom into requirements
    ///
    /// When a dep specifies a slot, the requirement targets a single slotted
    /// [`NameId`]. When no slot is specified, the requirement becomes a union
    /// over all known slotted names for that CPN, so the solver can pick any
    /// slot.
    fn convert_atom(
        dep: &Dep,
        ctx: &mut ConvertContext<'_>,
        requirements: &mut Vec<ConditionalRequirement>,
    ) {
        // Blockers never constrain the solve: they are advisory and reported
        // post-solve by `blocker_violations`, as pubgrub does.
        if dep.blocker.is_some() {
            if ctx.opaque_branch == 0 {
                ctx.gated_blockers.push(GatedBlocker {
                    blocker: dep.clone(),
                    gates: ctx.gates.clone(),
                });
            }
            return;
        }
        let (slot, subslot) = extract_slot(dep);
        let repo = dep.repo;
        let use_constraints = resolve_use_deps(dep, ctx.use_config);
        let is_rebuild_trigger = has_slot_equal_op(dep);
        let (op, version) = dep_op_version(dep);

        // Helper: record a version set as a rebuild trigger (`:=`).
        let mut mark_trigger = |vs_id: VersionSetId| {
            if is_rebuild_trigger {
                ctx.rebuild_triggers.insert(vs_id);
            }
        };

        if let Some(ref slot_val) = slot {
            // Slotted dep — targets a single NameId.
            let pkg_name = PackageName {
                cpn: dep.cpn,
                slot: Some(*slot_val),
            };
            let name_id = ctx.pool.intern_name_at(pkg_name, ctx.dep_root);
            if ctx.candidates.get(&name_id).is_none_or(Vec::is_empty) {
                ctx.dropped_deps.push(DroppedDep {
                    cpn: dep.cpn,
                    slot: Some(*slot_val),
                    version_set: portage_solver::version_range(op, dep.glob, version.clone()),
                    alternatives: Vec::new(),
                });
                ctx.dropped_parents.push(ctx.parent_sid);
                // Inside `||` the unsatisfiable requirement stays, so an intact sibling still wins.
                if ctx.opaque_branch == 0 {
                    return;
                }
            }
            let constraint = VersionConstraint {
                cpn: dep.cpn,
                operator: op,
                version,
                glob: dep.glob,
                slot: Some(*slot_val),
                subslot,
                repo,
                use_constraints,
                version_set: None,
            };
            let vs_id = ctx.pool.intern_version_set(name_id, constraint);
            mark_trigger(vs_id);
            requirements.push(ConditionalRequirement {
                condition: None,
                requirement: Requirement::Single(vs_id),
            });
        } else {
            // Unslotted dep — union over all known slots at the target root.
            let slot_names = ctx.slots.get(&(dep.cpn, ctx.dep_root));

            match slot_names {
                Some(names) if names.len() == 1 => {
                    let name_id = names[0];
                    let constraint = VersionConstraint {
                        cpn: dep.cpn,
                        operator: op,
                        version,
                        glob: dep.glob,
                        slot: None,
                        subslot: None,
                        repo,
                        use_constraints,
                        version_set: None,
                    };
                    let vs_id = ctx.pool.intern_version_set(name_id, constraint);
                    mark_trigger(vs_id);
                    requirements.push(ConditionalRequirement {
                        condition: None,
                        requirement: Requirement::Single(vs_id),
                    });
                }
                Some(names) => {
                    let vs_ids: Vec<VersionSetId> = names
                        .iter()
                        .map(|&name_id| {
                            let constraint = VersionConstraint {
                                cpn: dep.cpn,
                                operator: op,
                                version: version.clone(),
                                glob: dep.glob,
                                slot: None,
                                subslot: None,
                                repo,
                                use_constraints: use_constraints.clone(),
                                version_set: None,
                            };
                            ctx.pool.intern_version_set(name_id, constraint)
                        })
                        .collect();

                    for &vs_id in &vs_ids {
                        mark_trigger(vs_id);
                    }

                    if vs_ids.len() == 1 {
                        requirements.push(ConditionalRequirement {
                            condition: None,
                            requirement: Requirement::Single(vs_ids[0]),
                        });
                    } else {
                        let union_id = ctx.pool.intern_version_set_union(vs_ids);
                        ctx.slot_unions.push(union_id);
                        requirements.push(ConditionalRequirement {
                            condition: None,
                            requirement: Requirement::Union(union_id),
                        });
                    }
                }
                None => {
                    // Package not in the repository: record the dropped dep
                    // and keep solving, as pubgrub does.
                    ctx.dropped_deps.push(DroppedDep {
                        cpn: dep.cpn,
                        slot: None,
                        version_set: portage_solver::version_range(op, dep.glob, version),
                        alternatives: Vec::new(),
                    });
                    ctx.dropped_parents.push(ctx.parent_sid);
                }
            }
        }
    }

    /// Convert an `|| ( ... )` group into a choice package
    ///
    /// One version per alternative, so the solver picks a branch (and can
    /// backtrack off it) rather than merely satisfying a disjunction.
    fn convert_any_of(
        alternatives: &[DepEntry],
        ctx: &mut ConvertContext<'_>,
        requirements: &mut Vec<ConditionalRequirement>,
    ) {
        // A branch the host already satisfies makes the whole group satisfied.
        if ctx.host_filter
            && alternatives
                .iter()
                .any(|alt| entry_host_satisfied(alt, ctx.use_config, ctx.host_installed))
        {
            return;
        }
        let host_filter = std::mem::replace(&mut ctx.host_filter, false);
        let mut branches: Vec<Vec<ConditionalRequirement>> = Vec::new();
        let mut branch_cpns: Vec<Cpn> = Vec::new();
        let dropped_before = ctx.dropped_deps.len();

        for alt in alternatives {
            let mut branch = Vec::new();
            ctx.opaque_branch += 1;
            match alt {
                DepEntry::Atom(dep) => Self::convert_atom(dep, ctx, &mut branch),
                DepEntry::UseConditional {
                    flag,
                    negate,
                    children,
                } => {
                    let state = ctx.use_config.get(*flag);
                    if matches!(state, UseFlagState::SolverDecided { .. })
                        && let Some(fd) = ctx.flag_decisions.get(&(ctx.cpn, *flag))
                    {
                        // The decision belongs to the branch: it must be
                        // assigned when the branch is chosen, and the body
                        // applies only under the matching value.
                        if !ctx.encountered_flags.contains(flag) {
                            ctx.encountered_flags.push(*flag);
                        }
                        let cond_id = if *negate {
                            fd.off_condition
                        } else {
                            fd.on_condition
                        };
                        let choice = fd.choice;
                        let mut body = Vec::new();
                        Self::convert_deps(children, ctx, &mut body);
                        for req in &mut body {
                            req.condition = Some(cond_id);
                        }
                        branch.push(ConditionalRequirement {
                            condition: None,
                            requirement: Requirement::Single(choice),
                        });
                        branch.extend(body);
                    } else {
                        let flag_active = matches!(state, UseFlagState::Enabled);
                        let include = if *negate { !flag_active } else { flag_active };
                        if include {
                            Self::convert_deps(children, ctx, &mut branch);
                        }
                    }
                }
                DepEntry::AnyOf(nested)
                | DepEntry::ExactlyOneOf(nested)
                | DepEntry::AtMostOneOf(nested) => Self::convert_any_of(nested, ctx, &mut branch),
                DepEntry::AllOf(children) => Self::convert_deps(children, ctx, &mut branch),
            }
            ctx.opaque_branch -= 1;
            for req in &branch {
                Self::requirement_cpns(ctx.pool, req, &mut branch_cpns);
            }
            branches.push(branch);
        }

        // Every dep dropped inside this group sees the other branches as
        // alternatives; nested groups already appended their own siblings.
        for entry in &mut ctx.dropped_deps[dropped_before..] {
            entry
                .alternatives
                .extend(branch_cpns.iter().copied().filter(|cpn| *cpn != entry.cpn));
            entry.alternatives.sort_by_key(|cpn| cpn.to_string());
            entry.alternatives.dedup();
        }

        if !branches.is_empty() {
            let n = branches.len();
            let order = Self::branch_order(ctx, &branches);
            let mut rank_of = vec![0usize; n];
            for (rank, &branch) in order.iter().enumerate() {
                rank_of[branch] = rank;
            }
            let group_cpn = Cpn::new(INTERNAL_CATEGORY, format!("anyof_{}", *ctx.xof_counter));
            *ctx.xof_counter += 1;
            let name_id = ctx.pool.intern_name(PackageName {
                cpn: group_cpn,
                slot: None,
            });
            for (branch, &rank) in branches.into_iter().zip(&rank_of) {
                let meta = Candidate {
                    cpv: Cpv {
                        cpn: group_cpn,
                        version: Version::parse(&(n - rank).to_string())
                            .expect("a branch count is a version"),
                    },
                    slot: None,
                    subslot: None,
                    repo: None,
                    dependencies: PackageDeps::default(),
                    desired_use: UseConfig::default(),
                    required_use: None,
                    needs_unmask: false,
                    live: false,
                    installed_only: false,
                };
                let sid = ctx.pool.intern_solvable(name_id, meta);
                ctx.candidates.entry(name_id).or_default().push(sid);
                ctx.dep_map.insert(
                    sid,
                    KnownDependencies {
                        requirements: branch,
                        constrains: Vec::new(),
                    },
                );
            }
            let any_vs = ctx.pool.intern_version_set(
                name_id,
                VersionConstraint {
                    cpn: group_cpn,
                    operator: Operator::GreaterOrEqual,
                    version: Version::parse("0").expect("0 is a version"),
                    glob: false,
                    slot: None,
                    subslot: None,
                    repo: None,
                    use_constraints: vec![],
                    version_set: None,
                },
            );
            requirements.push(ConditionalRequirement {
                condition: None,
                requirement: Requirement::Single(any_vs),
            });
        }
        ctx.host_filter = host_filter;
    }

    /// Append the CPNs a requirement names
    fn requirement_cpns(pool: &PortagePool, req: &ConditionalRequirement, out: &mut Vec<Cpn>) {
        let mut push = |vs: VersionSetId| {
            let cpn = pool.resolve_version_set(vs).cpn;
            if !out.contains(&cpn) {
                out.push(cpn);
            }
        };
        match req.requirement {
            Requirement::Single(vs) => push(vs),
            Requirement::Union(union) => {
                for &vs in pool.resolve_version_set_union(union) {
                    push(vs);
                }
            }
        }
    }

    /// Whether an alternative is met by an installed package
    fn requirement_installed(ctx: &ConvertContext<'_>, req: &ConditionalRequirement) -> bool {
        if req.condition.is_some() {
            return false;
        }
        let installed = |vs: VersionSetId| {
            let constraint = ctx.pool.resolve_version_set(vs);
            let slot = ctx.pool.resolve_name(ctx.pool.version_set_name(vs)).slot;
            ctx.installed.contains_key(&(constraint.cpn, slot))
        };
        match req.requirement {
            Requirement::Single(vs) => installed(vs),
            Requirement::Union(union) => ctx
                .pool
                .resolve_version_set_union(union)
                .iter()
                .copied()
                .any(installed),
        }
    }

    /// Whether the installed instance at `vs` satisfies its atom USE deps
    fn version_set_use_satisfied(ctx: &ConvertContext<'_>, vs: VersionSetId) -> bool {
        let constraint = ctx.pool.resolve_version_set(vs);
        let slot = ctx.pool.resolve_name(ctx.pool.version_set_name(vs)).slot;
        let Some(instances) = ctx.installed.get(&(constraint.cpn, slot)) else {
            return false;
        };
        constraint.use_constraints.iter().all(|&(flag, want)| {
            instances.iter().any(|instance| {
                let enabled = instance.iuse.contains(&flag) && instance.active_use.contains(&flag);
                enabled == want
            })
        })
    }

    /// Whether an alternative's installed branch satisfies every USE dep
    fn branch_use_satisfied(ctx: &ConvertContext<'_>, branch: &[ConditionalRequirement]) -> bool {
        branch.iter().all(|req| match req.requirement {
            Requirement::Single(vs) => Self::version_set_use_satisfied(ctx, vs),
            Requirement::Union(union) => ctx
                .pool
                .resolve_version_set_union(union)
                .iter()
                .any(|&vs| Self::version_set_use_satisfied(ctx, vs)),
        })
    }

    /// Rank an `||` group's alternatives, emerge's `dep_zapdeps` rule
    ///
    /// An installed branch wins over one merely already in the plan; when
    /// every branch is installed the first needing no new slot wins. With
    /// nothing installed, an intact branch comes before one emptied by an
    /// unknown package.
    fn branch_order(
        ctx: &ConvertContext<'_>,
        branches: &[Vec<ConditionalRequirement>],
    ) -> Vec<usize> {
        let n = branches.len();
        let installed: Vec<bool> = branches
            .iter()
            .map(|b| b.iter().any(|r| Self::requirement_installed(ctx, r)))
            .collect();
        let count = installed.iter().filter(|&&x| x).count();
        let use_satisfied: Vec<bool> = branches
            .iter()
            .zip(&installed)
            .map(|(b, &inst)| inst && Self::branch_use_satisfied(ctx, b))
            .collect();
        let use_count = use_satisfied.iter().filter(|&&x| x).count();
        let preferred = if count == 0 {
            branches.iter().position(|b| !b.is_empty()).unwrap_or(0)
        } else if use_count > 0 && use_count < n {
            // Prefer the first installed branch whose USE deps already hold.
            use_satisfied.iter().position(|&x| x).unwrap_or(0)
        } else if count < n {
            installed.iter().position(|&x| x).unwrap_or(0)
        } else {
            branches
                .iter()
                .position(|b| {
                    b.iter()
                        .all(|r| r.condition.is_some() || Self::requirement_installed(ctx, r))
                })
                .unwrap_or(0)
        };
        let mut order: Vec<usize> = (0..n).collect();
        order.remove(preferred);
        order.insert(0, preferred);
        order
    }

    /// Intern a root requirement for use in [`resolvo::Problem`]
    ///
    /// Call this for every top-level package the user wants installed,
    /// then pass the resulting [`ConditionalRequirement`]s to
    /// [`resolvo::Problem::requirements`].
    pub fn intern_requirement(&mut self, dep: &Dep) -> ConditionalRequirement {
        self.prepare();
        let (slot, subslot) = extract_slot(dep);
        let (op, version) = dep_op_version(dep);
        let use_constraints = resolve_use_deps(dep, &UseConfig::default());
        self.intern_requirement_parts(
            dep.cpn,
            slot,
            subslot,
            op,
            version,
            dep.glob,
            dep.repo,
            use_constraints,
            None,
        )
    }

    /// Intern a [`TargetSpec`] as a root requirement, without going through an atom.
    pub fn intern_target(&mut self, spec: &TargetSpec) -> ConditionalRequirement {
        self.intern_requirement_parts(
            spec.cpn,
            spec.slot,
            None,
            Operator::GreaterOrEqual,
            Version::parse("0").expect("0 is a valid version"),
            false,
            None,
            Vec::new(),
            Some(spec.version_set.clone()),
        )
    }

    /// The version-set requirement for `cpn`, however the caller wrote it.
    #[allow(clippy::too_many_arguments)]
    fn intern_requirement_parts(
        &mut self,
        cpn: Cpn,
        slot: Option<Interned<DefaultInterner>>,
        subslot: Option<Interned<DefaultInterner>>,
        op: Operator,
        version: Version,
        glob: bool,
        repo: Option<Interned<DefaultInterner>>,
        use_constraints: Vec<(Interned<DefaultInterner>, bool)>,
        version_set: Option<Ranges<Version>>,
    ) -> ConditionalRequirement {
        if let Some(slot_val) = slot {
            // Slotted — single NameId.
            let name_id = self.pool.intern_name(PackageName {
                cpn,
                slot: Some(slot_val),
            });
            let constraint = VersionConstraint {
                cpn,
                operator: op,
                version,
                glob,
                slot: Some(slot_val),
                subslot,
                repo,
                use_constraints,
                version_set: version_set.clone(),
            };
            let vs_id = self.pool.intern_version_set(name_id, constraint);
            return ConditionalRequirement {
                condition: None,
                requirement: Requirement::Single(vs_id),
            };
        }
        // Unslotted — union over all known slots.
        let slot_names = self.cpn_slots.get(&(cpn, MergeRoot::Target)).cloned();
        match slot_names {
            Some(names) if names.len() == 1 => {
                let constraint = VersionConstraint {
                    cpn,
                    operator: op,
                    version,
                    glob,
                    slot: None,
                    subslot: None,
                    repo,
                    use_constraints,
                    version_set: version_set.clone(),
                };
                let vs_id = self.pool.intern_version_set(names[0], constraint);
                ConditionalRequirement {
                    condition: None,
                    requirement: Requirement::Single(vs_id),
                }
            }
            Some(names) => {
                let vs_ids: Vec<VersionSetId> = names
                    .iter()
                    .map(|&name_id| {
                        let constraint = VersionConstraint {
                            cpn,
                            operator: op,
                            version: version.clone(),
                            glob,
                            slot: None,
                            subslot: None,
                            repo,
                            use_constraints: use_constraints.clone(),
                            version_set: version_set.clone(),
                        };
                        self.pool.intern_version_set(name_id, constraint)
                    })
                    .collect();
                let union_id = self.pool.intern_version_set_union(vs_ids);
                self.slot_unions.push(union_id);
                ConditionalRequirement {
                    condition: None,
                    requirement: Requirement::Union(union_id),
                }
            }
            None => {
                let name_id = self.pool.intern_name(PackageName { cpn, slot: None });
                let constraint = VersionConstraint {
                    cpn,
                    operator: op,
                    version,
                    glob,
                    slot: None,
                    subslot: None,
                    repo,
                    use_constraints,
                    version_set: version_set.clone(),
                };
                let vs_id = self.pool.intern_version_set(name_id, constraint);
                ConditionalRequirement {
                    condition: None,
                    requirement: Requirement::Single(vs_id),
                }
            }
        }
    }

    /// Access the underlying pool (for inspecting solution results)
    pub fn pool(&self) -> &PortagePool {
        &self.pool
    }

    /// Whether `cpn` was materialized from the repository (test introspection)
    #[cfg(test)]
    pub(crate) fn is_materialized(&self, cpn: Cpn) -> bool {
        self.cpn_slots
            .get(&(cpn, MergeRoot::Target))
            .is_some_and(|names| names.iter().any(|name| self.candidates.contains_key(name)))
    }

    /// Debug: return display names for all NameIds that have no candidates
    pub fn debug_empty_candidates(&self) -> Vec<String> {
        let mut empty = Vec::new();
        for (name_id, solvables) in &self.candidates {
            if solvables.is_empty() {
                let pkg_name = self.pool.resolve_name(*name_id);
                empty.push(format!("{}", pkg_name));
            }
        }
        empty.sort();
        empty
    }

    /// The CPV of a solved [`SolvableId`]
    pub fn package_cpv(&self, solvable: SolvableId) -> &Cpv {
        &self.pool.resolve_solvable(solvable).cpv
    }

    /// Check whether a version-set carries a `:=` slot operator,
    /// meaning the dependent package must be rebuilt when the
    /// dependency's slot or sub-slot changes.
    pub fn is_rebuild_trigger(&self, vs_id: VersionSetId) -> bool {
        self.rebuild_triggers.contains(&vs_id)
    }

    /// Slot-operator (`:=` / `:SLOT=`) bindings for the selected packages: the
    /// declaring package and the slot the plan gave the target.
    pub fn slot_operator_bindings(&self, solution: &[SolvableId]) -> Vec<SlotOperatorBinding> {
        let mut out = Vec::new();
        let by_cpn = self.by_cpn(solution);
        for &sid in solution {
            let Some(deps) = self.dependencies.get(&sid) else {
                continue;
            };
            let meta = self.pool.resolve_solvable(sid);
            let parent = SelectedPackage {
                cpn: meta.cpv.cpn,
                version: meta.cpv.version.clone(),
                slot: meta.slot,
                merge_root: self.pool.name_root(self.pool.solvable_name(sid)),
            };
            for req in &deps.requirements {
                let vs_ids: Vec<VersionSetId> = match req.requirement {
                    Requirement::Single(vs) => vec![vs],
                    Requirement::Union(union) => {
                        self.pool.resolve_version_set_union(union).to_vec()
                    }
                };
                for vs in vs_ids {
                    if !self.rebuild_triggers.contains(&vs) {
                        continue;
                    }
                    let name = self.pool.version_set_name(vs);
                    let constraint = self.pool.resolve_version_set(vs);
                    let bound = by_cpn
                        .get(&constraint.cpn)
                        .into_iter()
                        .flatten()
                        .find(|&&sol| {
                            self.pool.solvable_name(sol) == name && {
                                let m = self.pool.resolve_solvable(sol);
                                Self::constraint_version_matches(&m.cpv.version, constraint)
                                    && slot_matches(m, constraint)
                            }
                        });
                    let Some(&target) = bound else {
                        continue;
                    };
                    out.push(SlotOperatorBinding {
                        parent: parent.clone(),
                        target_cpn: constraint.cpn,
                        slot: self.pool.resolve_solvable(target).slot,
                        declared_slot: constraint.slot,
                        operator: "=",
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            (
                a.parent.cpn.to_string(),
                a.parent.version.to_string(),
                a.target_cpn.to_string(),
            )
                .cmp(&(
                    b.parent.cpn.to_string(),
                    b.parent.version.to_string(),
                    b.target_cpn.to_string(),
                ))
        });
        out.dedup();
        out
    }

    /// Post-solve blocker check: a blocker declared by a selected package or
    /// by a retained installed one against any package present after the plan.
    ///
    /// Weak blockers exclude the declaring package instance itself; strong ones
    /// do not. A blocker inside a USE conditional or a `^^`/`??` branch is
    /// checked only when the solution selected that branch; `||` branches are
    /// not recorded, so their blockers stay unreported.
    pub fn blocker_violations(&self, solution: &[SolvableId]) -> Vec<Violation> {
        let selected: HashSet<(Cpn, Option<Interned<DefaultInterner>>, MergeRoot)> = solution
            .iter()
            .map(|&sid| {
                let meta = self.pool.resolve_solvable(sid);
                (
                    meta.cpv.cpn,
                    meta.slot,
                    self.pool.name_root(self.pool.solvable_name(sid)),
                )
            })
            .collect();
        let retained: Vec<&InstalledEntry> = self
            .installed_entries
            .iter()
            .filter(|entry| {
                !selected.contains(&(entry.package.cpn, entry.package.slot, MergeRoot::Target))
            })
            .collect();

        let mut present: Vec<Present<'_>> = Vec::with_capacity(solution.len() + retained.len());
        for &sid in solution {
            let meta = self.pool.resolve_solvable(sid);
            present.push(Present {
                cpn: meta.cpv.cpn,
                version: &meta.cpv.version,
                slot: meta.slot,
                merge_root: self.pool.name_root(self.pool.solvable_name(sid)),
                desired_use: Some(&meta.desired_use),
                active_use: &[],
                retained_installed: false,
            });
        }
        for entry in &retained {
            present.push(Present {
                cpn: entry.package.cpn,
                version: &entry.package.version,
                slot: entry.package.slot,
                merge_root: MergeRoot::Target,
                desired_use: None,
                active_use: &entry.package.active_use,
                retained_installed: true,
            });
        }

        let mut violations = Vec::new();
        for &sid in solution {
            let meta = self.pool.resolve_solvable(sid);
            let owner = Owner {
                cpn: meta.cpv.cpn,
                version: &meta.cpv.version,
                slot: meta.slot,
                merge_root: self.pool.name_root(self.pool.solvable_name(sid)),
                installed: false,
            };
            for blocker in self.active_blockers(sid) {
                push_blocker(&mut violations, &owner, blocker, &present);
            }
        }
        for entry in &retained {
            let owner = Owner {
                cpn: entry.package.cpn,
                version: &entry.package.version,
                slot: entry.package.slot,
                merge_root: MergeRoot::Target,
                installed: true,
            };
            for blocker in &entry.package.blockers {
                push_blocker(&mut violations, &owner, blocker, &present);
            }
        }
        violations
    }

    /// Ungated blockers of `owner`.
    ///
    /// Branch-gated ones (inside a USE / `||` / `^^` branch) stay out of the
    /// shared report, matching pubgrub's `check_blockers_detailed`; the
    /// concrete providers still report them separately.
    fn active_blockers(&self, owner: SolvableId) -> Vec<&Dep> {
        let Some(gated) = self.branch_blockers.get(&owner) else {
            return Vec::new();
        };
        gated
            .iter()
            .filter(|gb| gb.gates.is_empty())
            .map(|gb| &gb.blocker)
            .collect()
    }

    /// The resolvo condition that holds when `flag` is enabled for `cpn`, if
    /// that flag has a decision node.
    pub fn flag_condition(&self, cpn: Cpn, flag: Interned<DefaultInterner>) -> Option<ConditionId> {
        self.flag_decisions
            .get(&(cpn, flag))
            .map(|fd| fd.on_condition)
    }

    /// The resolvo condition that holds when `flag` is disabled for `cpn`, if
    /// that flag has a decision node.
    pub fn flag_off_condition(
        &self,
        cpn: Cpn,
        flag: Interned<DefaultInterner>,
    ) -> Option<ConditionId> {
        self.flag_decisions
            .get(&(cpn, flag))
            .map(|fd| fd.off_condition)
    }

    /// `solution` grouped by package name, each group in solution order
    fn by_cpn(&self, solution: &[SolvableId]) -> HashMap<Cpn, Vec<SolvableId>> {
        let mut groups: HashMap<Cpn, Vec<SolvableId>> = HashMap::new();
        for &sid in solution {
            groups
                .entry(self.pool.resolve_solvable(sid).cpv.cpn)
                .or_default()
                .push(sid);
        }
        groups
    }

    /// Build a labeled dependency graph from a solver solution
    ///
    /// For each solvable in `solution`, walks its structured dependency
    /// tree and emits a [`DepEdge`] for every non-blocker atom that
    /// matches another solvable in the solution. USE-conditional groups
    /// are evaluated against the provider's [`UseConfig`].
    pub fn dependency_graph(&self, solution: &[SolvableId]) -> Vec<DepEdge> {
        let mut edges = Vec::new();
        let by_cpn = self.by_cpn(solution);

        for &from in solution {
            let meta = self.pool.resolve_solvable(from);
            for (class, entries) in meta.dependencies.iter_classes() {
                self.collect_dep_edges(from, class, entries, &by_cpn, None, &mut edges);
            }
        }

        edges
    }

    /// Recursively walk dep entries and emit edges
    fn collect_dep_edges(
        &self,
        from: SolvableId,
        class: DepClass,
        entries: &[DepEntry],
        solution: &HashMap<Cpn, Vec<SolvableId>>,
        via: Option<Interned<DefaultInterner>>,
        edges: &mut Vec<DepEdge>,
    ) {
        for entry in entries {
            match entry {
                DepEntry::Atom(dep) => {
                    // Skip blockers — they don't create install-order edges.
                    if dep.blocker.is_some() {
                        continue;
                    }
                    for &to in solution.get(&dep.cpn).into_iter().flatten() {
                        if to == from {
                            continue;
                        }
                        let to_meta = self.pool.resolve_solvable(to);
                        if dep_matches_solvable(
                            dep,
                            to_meta,
                            &self.pool.resolve_solvable(from).desired_use,
                        ) {
                            edges.push(DepEdge {
                                from,
                                to,
                                class,
                                via_use_flag: via,
                            });
                        }
                    }
                }
                DepEntry::UseConditional {
                    flag,
                    negate,
                    children,
                } => {
                    let from_use = &self.pool.resolve_solvable(from).desired_use;
                    let flag_active = matches!(
                        from_use.get(*flag),
                        UseFlagState::Enabled | UseFlagState::SolverDecided { .. }
                    );
                    // Only `flag? ( … )` goes away with the flag off, so `!flag?` keeps the outer label.
                    if *negate && !flag_active {
                        self.collect_dep_edges(from, class, children, solution, via, edges);
                    } else if !*negate && flag_active {
                        let via = via.or(Some(*flag));
                        self.collect_dep_edges(from, class, children, solution, via, edges);
                    }
                }
                DepEntry::AnyOf(alternatives)
                | DepEntry::ExactlyOneOf(alternatives)
                | DepEntry::AtMostOneOf(alternatives)
                | DepEntry::AllOf(alternatives) => {
                    self.collect_dep_edges(from, class, alternatives, solution, via, edges);
                }
            }
        }
    }
}

impl PortageDependencyProvider {
    /// Set whether a cross build's host-root packages list their DEPEND and BDEPEND
    pub fn set_host_build_deps(&mut self, on: bool) {
        self.host_build_deps = on;
    }

    /// Record an installed package. Its solvables are built at the next solve
    /// because the build-dep knobs/`set_rebuild_tree` may still change the dep set.
    fn record_installed(&mut self, package: InstalledPackage) {
        self.installed_entries.push(InstalledEntry {
            package,
            facts: None,
        });
    }

    /// The repository solvable for an exact CPV, if the repository offers it.
    fn repo_solvable(&self, cpv: &Cpv) -> Option<(NameId, SolvableId)> {
        self.cpn_slots
            .get(&(cpv.cpn, MergeRoot::Target))?
            .iter()
            .flat_map(|name| {
                self.candidates
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(move |sid| (*name, *sid))
            })
            .find(|(_, sid)| self.pool.resolve_solvable(*sid).cpv == *cpv)
    }

    /// Materialize the installed solvables for the current knobs.
    ///
    /// Rebuilds from scratch when the knobs or the recorded entries changed, so
    /// a second resolve with the same state interns nothing new.
    fn materialize_installed(&mut self) {
        let knobs = InstalledKnobs {
            kept_build_deps: self.kept_build_deps,
            rebuild_tree: self.rebuild_tree,
        };
        if self.materialized == Some((knobs, self.installed_entries.len())) {
            return;
        }
        self.installed_only_solvables.clear();
        for sid in std::mem::take(&mut self.installed_solvables) {
            let name = self.pool.solvable_name(sid);
            if let Some(list) = self.candidates.get_mut(&name) {
                list.retain(|&s| s != sid);
            }
        }
        self.favored.clear();
        self.locked.clear();
        self.installed_instances.clear();
        for entry in &self.installed_entries {
            let package = &entry.package;
            let slot = package.slot.filter(|s| !s.is_empty());
            self.installed_instances
                .entry((package.cpn, slot))
                .or_default()
                .push(InstalledInstance {
                    active_use: package.active_use.clone(),
                    iuse: package.iuse.clone(),
                });
        }
        let entries = self.installed_entries.clone();
        for entry in &entries {
            self.materialize_entry(entry);
        }
        self.materialized = Some((knobs, self.installed_entries.len()));
        self.conversion = None;
    }

    /// Create the host-root nodes and convert every dependency tree under the
    /// current cross mode.
    /// Materialize the installed solvables, then convert every dependency tree once for the current knobs
    ///
    /// Installed solvables come first: their names must be visible when the repository's trees are converted.
    fn prepare(&mut self) {
        self.materialize_installed();
        self.refresh_cross();
        self.order_slot_unions();
    }

    fn refresh_cross(&mut self) {
        if self.cross_active {
            self.mirror_host_names();
        }
        self.convert_all();
    }

    /// Mirror each target repository solvable as a host-root solvable
    ///
    /// Cross builds can need the same package at both roots, and resolvo keeps
    /// one solvable per name in a solution, so the merge destination is part of
    /// the name. Installed twins are VDB entries (target) and are not mirrored.
    fn mirror_host_names(&mut self) {
        let names: Vec<(NameId, PackageName)> = (0..self.pool.names.len())
            .filter(|&i| self.pool.name_roots[i] == MergeRoot::Target)
            .map(|i| (NameId::from_index(i), self.pool.names[i].clone()))
            .collect();
        for (target_name, pkg_name) in names {
            if self.host_mirrored.contains(&target_name)
                || pkg_name.cpn.category == INTERNAL_CATEGORY
            {
                continue;
            }
            let sids: Vec<SolvableId> = self
                .candidates
                .get(&target_name)
                .into_iter()
                .flatten()
                .copied()
                .filter(|sid| !self.installed_solvables.contains(sid))
                .collect();
            if sids.is_empty() {
                continue;
            }
            self.host_mirrored.insert(target_name);
            let host_name = self.pool.intern_name_at(pkg_name.clone(), MergeRoot::Host);
            let slot_list = self
                .cpn_slots
                .entry((pkg_name.cpn, MergeRoot::Host))
                .or_default();
            if !slot_list.contains(&host_name) {
                slot_list.push(host_name);
            }
            for sid in sids {
                let meta = self.pool.resolve_solvable(sid).clone();
                let host_sid = self.pool.intern_solvable(host_name, meta);
                self.candidates.entry(host_name).or_default().push(host_sid);
                self.host_solvables.push(host_sid);
            }
        }
    }

    /// Reconvert every reachable solvable when the cross mode changed
    fn convert_all(&mut self) {
        let mode = ConversionMode {
            cross: self.cross_active,
            cross_arch: self.is_cross_arch,
            rdeps: self.cross_active && self.root_deps_rdeps,
            host_build_deps: self.host_build_deps,
            prefer_update: self.prefer_update,
            walk_satisfied_build_deps: self.walk_satisfied_build_deps,
            rebuild_tree: self.rebuild_tree,
            hosts: self.host_installed.len(),
            installed: self.installed_entries.len(),
        };
        if self.conversion == Some(mode) {
            return;
        }
        self.slot_unions.clear();
        self.dropped_deps.clear();
        self.dropped_parents.clear();
        let mut solvables = self.real_solvables.clone();
        solvables.extend(self.host_solvables.iter().copied());
        solvables.extend(self.installed_solvables.iter().copied());
        for sid in solvables {
            let deps = self.pool.resolve_solvable(sid).dependencies.clone();
            self.convert_solvable(sid, deps);
        }
        self.conversion = Some(mode);
    }

    /// Build the installed solvable for one recorded package, if the model
    /// keeps one.
    fn materialize_entry(&mut self, entry: &InstalledEntry) {
        let package = &entry.package;
        let cpv = Cpv {
            cpn: package.cpn,
            version: package.version.clone(),
        };
        let repo_offered = self.repo_solvable(&cpv);
        let rebuild = self.rebuild_tree || matches!(package.policy, InstalledPolicy::Rebuild);
        // What the caller recorded for this instance, else what the repository
        // carried for it at construction.
        let facts: Option<VersionFacts> = entry.facts.clone().or_else(|| {
            self.repo_installed
                .get(&(package.cpn, package.version.clone()))
                .map(|installed| installed.meta.clone())
        });

        if rebuild {
            // The repository solvable carries the full closure; an offered
            // version needs no installed twin.
            if repo_offered.is_none() {
                let deps = facts.as_ref().map(|f| f.deps.clone()).unwrap_or_default();
                let sid = self.intern_installed(entry, deps, None, true);
                self.installed_only_solvables.insert(sid);
            }
            return;
        }

        let (name_id, deps, slot, subslot, repo_name) = match repo_offered {
            Some((name_id, sid)) => {
                let meta = self.pool.resolve_solvable(sid);
                (
                    name_id,
                    meta.dependencies.clone(),
                    meta.slot,
                    meta.subslot,
                    meta.repo,
                )
            }
            None => (
                self.pool.intern_name(PackageName {
                    cpn: package.cpn,
                    slot: package.slot,
                }),
                facts.as_ref().map(|f| f.deps.clone()).unwrap_or_default(),
                package.slot,
                facts.as_ref().and_then(|f| f.subslot),
                facts.as_ref().and_then(|f| f.repo),
            ),
        };
        let kept = kept_deps(&deps, self.kept_build_deps);
        let unoffered = repo_offered.is_none();
        let sid = self.intern_installed(
            entry,
            kept,
            Some(InstalledLocation {
                name_id,
                slot,
                subslot,
                repo: repo_name,
            }),
            unoffered,
        );
        if unoffered {
            self.installed_only_solvables.insert(sid);
        }
        match package.policy {
            InstalledPolicy::Favor => {
                self.favored.insert(name_id, sid);
            }
            InstalledPolicy::Lock => {
                self.locked.insert(name_id, sid);
            }
            InstalledPolicy::Rebuild => {}
        }
    }

    /// Intern an installed solvable for `entry` with `deps`, convert its
    /// dependency tree, and register it as an installed candidate.
    fn intern_installed(
        &mut self,
        entry: &InstalledEntry,
        deps: PackageDeps,
        location: Option<InstalledLocation>,
        installed_only: bool,
    ) -> SolvableId {
        let package = &entry.package;
        let location = location.unwrap_or_else(|| InstalledLocation {
            name_id: self.pool.intern_name(PackageName {
                cpn: package.cpn,
                slot: package.slot,
            }),
            slot: package.slot,
            subslot: None,
            repo: None,
        });
        let name_id = location.name_id;
        let slot_list = self
            .cpn_slots
            .entry((package.cpn, MergeRoot::Target))
            .or_default();
        if !slot_list.contains(&name_id) {
            slot_list.push(name_id);
        }
        // The repository's built USE when it carried this instance; else the
        // recorded active flags with every declared IUSE flag turned off.
        let desired_use = match self
            .repo_installed
            .get(&(package.cpn, package.version.clone()))
        {
            Some(installed) => installed.built_use.clone(),
            None => installed_package_use(package),
        };
        let sid = self.pool.intern_solvable(
            name_id,
            Candidate {
                cpv: Cpv {
                    cpn: package.cpn,
                    version: package.version.clone(),
                },
                slot: location.slot,
                subslot: location.subslot,
                repo: location.repo,
                dependencies: deps.clone(),
                desired_use,
                required_use: None,
                needs_unmask: false,
                live: false,
                installed_only,
            },
        );
        self.installed_at
            .entry(name_id)
            .or_insert_with(|| (package.version.clone(), location.subslot));
        self.candidates.entry(name_id).or_default().push(sid);
        self.installed_solvables.insert(sid);
        sid
    }

    /// Pubgrub's widened-supply tier: untagged candidates beat `needs_unmask`
    /// ones; when every candidate is tagged, live ebuilds are dropped unless
    /// the name is a root target and not a repair target.
    fn acceptance_tier(&self, name: NameId, matching: Vec<SolvableId>) -> Vec<SolvableId> {
        let untagged: Vec<SolvableId> = matching
            .iter()
            .copied()
            .filter(|sid| !self.pool.resolve_solvable(*sid).needs_unmask)
            .collect();
        if !untagged.is_empty() {
            return if untagged.len() == matching.len() {
                matching
            } else {
                untagged
            };
        }
        let allow_live = self.target_names.contains(&name) && !self.repair_names.contains(&name);
        let release_only: Vec<SolvableId> = matching
            .iter()
            .copied()
            .filter(|sid| !self.pool.resolve_solvable(*sid).live)
            .collect();
        if allow_live && release_only.is_empty() {
            matching
        } else {
            release_only
        }
    }

    /// Pubgrub's repair branch: the newest same-sub-slot version at or above
    /// the installed one, else the oldest at or above it, else the newest.
    /// `prefer_update` keeps the default newest-first order.
    fn repair_pick(&self, name: NameId, matching: Vec<SolvableId>) -> Vec<SolvableId> {
        if self.prefer_update || !self.repair_names.contains(&name) {
            return matching;
        }
        let Some((installed, installed_subslot)) = self.installed_at.get(&name) else {
            return matching;
        };
        let version = |sid: &SolvableId| &self.pool.resolve_solvable(*sid).cpv.version;
        let newest_same_subslot = (*installed_subslot).and_then(|sub| {
            matching
                .iter()
                .filter(|sid| {
                    let candidate = self.pool.resolve_solvable(**sid);
                    candidate.cpv.version >= *installed && candidate.subslot == Some(sub)
                })
                .max_by(|a, b| version(a).cmp(version(b)))
        });
        let oldest_at_least = matching
            .iter()
            .filter(|sid| version(sid) >= installed)
            .min_by(|a, b| version(a).cmp(version(b)));
        let newest = matching.iter().max_by(|a, b| version(a).cmp(version(b)));
        newest_same_subslot
            .or(oldest_at_least)
            .or(newest)
            .copied()
            .into_iter()
            .collect()
    }

    /// Newest first; at the same version the installed solvable wins so a
    /// kept package keeps its runtime-only dependency set.
    fn sort_solvables(&self, solvables: &mut [SolvableId]) {
        solvables.sort_by(|a, b| {
            let va = &self.pool.resolve_solvable(*a).cpv.version;
            let vb = &self.pool.resolve_solvable(*b).cpv.version;
            let pa = self.preferred_branches.contains(a);
            let pb = self.preferred_branches.contains(b);
            pb.cmp(&pa).then_with(|| vb.cmp(va)).then_with(|| {
                let ia = self.installed_solvables.contains(a);
                let ib = self.installed_solvables.contains(b);
                ib.cmp(&ia)
            })
        });
    }

    /// Order each recorded slot union newest slot first.
    ///
    /// `slots_for` is ascending, so reversing puts the newest slot first. A
    /// favored or locked slot moves back to the front unless the caller asked
    /// for the newest slot, matching pubgrub's installed-branch preference.
    fn order_slot_unions(&mut self) {
        for union in self.slot_unions.clone() {
            let mut sets = self.pool.resolve_version_set_union(union).to_vec();
            let Some(first) = sets.first().copied() else {
                continue;
            };
            let cpn = self.pool.resolve_version_set(first).cpn;
            let root = self.pool.name_root(self.pool.version_set_name(first));
            let names = self
                .cpn_slots
                .get(&(cpn, root))
                .cloned()
                .unwrap_or_default();
            // cpn_slots is ascending, so rank then reverse is newest first;
            // starting from the rank keeps a repeated call idempotent.
            sets.sort_by_key(|vs| {
                let name = self.pool.version_set_name(*vs);
                names.iter().position(|n| *n == name).unwrap_or(usize::MAX)
            });
            sets.reverse();
            if !self.prefer_newest_slot {
                sets.sort_by_key(|vs| {
                    let name = self.pool.version_set_name(*vs);
                    !(self.favored.contains_key(&name) || self.locked.contains_key(&name))
                });
            }
            self.pool.set_version_set_union(union, sets);
        }
    }

    /// The plan entry for a solved solvable, unless it is a synthetic one.
    fn selected(&self, sid: SolvableId) -> Option<SelectedPackage> {
        let meta = self.pool.resolve_solvable(sid);
        if meta.cpv.cpn.category == INTERNAL_CATEGORY {
            return None;
        }
        Some(SelectedPackage {
            cpn: meta.cpv.cpn,
            version: meta.cpv.version.clone(),
            slot: meta.slot,
            merge_root: self.pool.name_root(self.pool.solvable_name(sid)),
        })
    }

    /// A plan entry with its acceptance facts, unless `sid` is synthetic.
    fn selection(&self, sid: SolvableId) -> Option<Selection> {
        let package = self.selected(sid)?;
        let meta = self.pool.resolve_solvable(sid);
        Some(Selection {
            package,
            facts: SelectionFacts {
                needs_unmask: meta.needs_unmask,
                live: meta.live,
                installed_only: meta.installed_only,
            },
        })
    }

    /// Effective state of `flag` on `sid`: accumulated demands win over the
    /// solved decision, which wins over the static policy. `None` means the
    /// flag is outside IUSE and policy, so a USE-dep's own default applies.
    fn flag_enabled(
        &self,
        sid: SolvableId,
        flag: Interned<DefaultInterner>,
        ceded: &HashMap<(Cpn, Interned<DefaultInterner>), bool>,
        prev: &HashMap<Cpn, UseAcc>,
    ) -> Option<bool> {
        let meta = self.pool.resolve_solvable(sid);
        if let Some(entry) = prev.get(&meta.cpv.cpn) {
            if entry.enable.contains(&flag) {
                return Some(true);
            }
            if entry.disable.contains(&flag) {
                return Some(false);
            }
        }
        if let Some(&value) = ceded.get(&(meta.cpv.cpn, flag)) {
            return Some(value);
        }
        meta.desired_use
            .get_opt(flag)
            .map(|state| matches!(state, UseFlagState::Enabled))
    }

    /// Accumulate the `[flag]` USE-dep violations of one selected solvable.
    ///
    /// Flags are read from `prev`, the previous pass: a flag demanded there re-opens the
    /// conditional branches gated on it in this one.
    fn accumulate_use_deps(
        &self,
        parent: SolvableId,
        selected: &HashMap<Cpn, Vec<SolvableId>>,
        ceded: &HashMap<(Cpn, Interned<DefaultInterner>), bool>,
        prev: &HashMap<Cpn, UseAcc>,
        acc: &mut UseAccumulator,
    ) {
        let parent_meta = self.pool.resolve_solvable(parent);
        let parent_str = parent_meta.cpv.cpn.to_string();
        let parent_pkg = self.selected(parent);
        let mut entries: Vec<&DepEntry> = parent_meta
            .dependencies
            .iter_classes()
            .flat_map(|(_, list)| list.iter())
            .collect();
        while let Some(entry) = entries.pop() {
            match entry {
                DepEntry::Atom(dep) => {
                    // A blocker's USE deps narrow what it blocks; they demand nothing.
                    let Some(use_deps) = dep.use_deps.as_ref().filter(|_| dep.blocker.is_none())
                    else {
                        continue;
                    };
                    for &target in selected.get(&dep.cpn).into_iter().flatten() {
                        let target_meta = self.pool.resolve_solvable(target);
                        if !atom_targets(dep, target_meta) {
                            continue;
                        }
                        for ud in use_deps {
                            let parent_on = self
                                .flag_enabled(parent, ud.flag, ceded, prev)
                                .unwrap_or(false);
                            let target_on = self
                                .flag_enabled(target, ud.flag, ceded, prev)
                                .unwrap_or(matches!(ud.default, Some(UseDefault::Enabled)));
                            let Some(need) = eval_violated_use_dep(ud.kind, target_on, parent_on)
                            else {
                                continue;
                            };
                            let entry = acc.entry(target_meta);
                            let grown = entry.record(ud.flag, need, &parent_str);
                            if let Some(parent) = &parent_pkg {
                                let demand = UseDemand {
                                    flag: ud.flag,
                                    enable: need,
                                    parent: parent.clone(),
                                    kind: ud.kind,
                                };
                                if !entry.demands.contains(&demand) {
                                    entry.demands.push(demand);
                                }
                            }
                            acc.grown |= grown;
                        }
                    }
                }
                DepEntry::UseConditional {
                    flag,
                    negate,
                    children,
                } => {
                    let on = self
                        .flag_enabled(parent, *flag, ceded, prev)
                        .unwrap_or(false);
                    if on != *negate {
                        entries.extend(children.iter());
                    }
                }
                // Only the branch the plan takes demands anything: none when one already holds,
                // else the first whose packages are all selected.
                DepEntry::AnyOf(children) => {
                    let fits = |use_holds| {
                        children
                            .iter()
                            .find(|c| self.branch_fits(parent, c, selected, ceded, prev, use_holds))
                    };
                    if fits(true).is_none() {
                        entries.extend(fits(false));
                    }
                }
                DepEntry::ExactlyOneOf(children)
                | DepEntry::AtMostOneOf(children)
                | DepEntry::AllOf(children) => entries.extend(children.iter()),
            }
        }
    }

    /// Whether every package `entry` needs is selected and, with `use_holds`, its USE deps hold
    fn branch_fits(
        &self,
        parent: SolvableId,
        entry: &DepEntry,
        selected: &HashMap<Cpn, Vec<SolvableId>>,
        ceded: &HashMap<(Cpn, Interned<DefaultInterner>), bool>,
        prev: &HashMap<Cpn, UseAcc>,
        use_holds: bool,
    ) -> bool {
        let fits = |e: &DepEntry| self.branch_fits(parent, e, selected, ceded, prev, use_holds);
        match entry {
            DepEntry::Atom(dep) if dep.blocker.is_some() => true,
            DepEntry::Atom(dep) => selected.get(&dep.cpn).into_iter().flatten().any(|&target| {
                atom_targets(dep, self.pool.resolve_solvable(target))
                    && (!use_holds
                        || dep.use_deps.iter().flatten().all(|ud| {
                            let parent_on = self
                                .flag_enabled(parent, ud.flag, ceded, prev)
                                .unwrap_or(false);
                            let target_on = self
                                .flag_enabled(target, ud.flag, ceded, prev)
                                .unwrap_or(matches!(ud.default, Some(UseDefault::Enabled)));
                            eval_violated_use_dep(ud.kind, target_on, parent_on).is_none()
                        }))
            }),
            DepEntry::UseConditional {
                flag,
                negate,
                children,
            } => {
                let on = self
                    .flag_enabled(parent, *flag, ceded, prev)
                    .unwrap_or(false);
                on == *negate || children.iter().all(fits)
            }
            DepEntry::AnyOf(children) => children.iter().any(fits),
            DepEntry::ExactlyOneOf(children)
            | DepEntry::AtMostOneOf(children)
            | DepEntry::AllOf(children) => children.iter().all(fits),
        }
    }

    /// Selected solvables satisfying a root requirement.
    fn root_use_targets(
        &self,
        requirement: &ConditionalRequirement,
        selected: &[SolvableId],
    ) -> Vec<SolvableId> {
        let sets: Vec<VersionSetId> = match &requirement.requirement {
            Requirement::Single(vs) => vec![*vs],
            Requirement::Union(union) => self.pool.resolve_version_set_union(*union).to_vec(),
        };
        selected
            .iter()
            .copied()
            .filter(|sid| sets.iter().any(|vs| self.solvable_matches(*sid, *vs)))
            .collect()
    }

    /// Accumulate a root atom's USE deps: the root has no flags, so a
    /// conditional parent flag is treated as disabled.
    fn accumulate_root_use_deps(
        &self,
        target: SolvableId,
        use_deps: &[UseDep],
        label: &str,
        ceded: &HashMap<(Cpn, Interned<DefaultInterner>), bool>,
        prev: &HashMap<Cpn, UseAcc>,
        acc: &mut UseAccumulator,
    ) {
        let target_meta = self.pool.resolve_solvable(target);
        for ud in use_deps {
            let target_on = self
                .flag_enabled(target, ud.flag, ceded, prev)
                .unwrap_or(matches!(ud.default, Some(UseDefault::Enabled)));
            let Some(need) = eval_violated_use_dep(ud.kind, target_on, false) else {
                continue;
            };
            acc.grown |= acc.entry(target_meta).record(ud.flag, need, label);
        }
    }

    /// The autounmask-style USE requirements implied by the solved set's
    /// `[flag]` USE-deps, iterated to a fixpoint.
    fn compute_use_flag_requirements(
        &self,
        selected: &[SolvableId],
        ceded: &HashMap<(Cpn, Interned<DefaultInterner>), bool>,
    ) -> Vec<UseFlagRequirement> {
        let mut acc = UseAccumulator::default();
        let mut upgrade_to: HashMap<Cpn, Version> = HashMap::new();
        let by_cpn = self.by_cpn(selected);
        loop {
            acc.grown = false;
            let prev = acc.by_target.clone();
            for &parent in selected {
                self.accumulate_use_deps(parent, &by_cpn, ceded, &prev, &mut acc);
            }
            for root in &self.root_use_deps {
                for target in self.root_use_targets(&root.requirement, selected) {
                    self.accumulate_root_use_deps(
                        target,
                        &root.use_deps,
                        &root.label,
                        ceded,
                        &prev,
                        &mut acc,
                    );
                }
            }
            // An installed target with a violation is upgraded rather than
            // rebuilt; the newer version's own USE deps expand in the next pass.
            let upgrades: Vec<(Cpn, Version, SolvableId)> = acc
                .by_target
                .iter()
                .filter(|(cpn, entry)| {
                    !upgrade_to.contains_key(cpn)
                        && entry.version.as_ref().is_some_and(|version| {
                            self.installed_entries
                                .iter()
                                .any(|e| e.package.cpn == **cpn && e.package.version == *version)
                        })
                })
                .filter_map(|(cpn, entry)| {
                    let version = entry.version.clone()?;
                    let newer = self.newer_repo_version(*cpn, &version)?;
                    let sid = self.solvable_for_cpv(*cpn, &newer)?;
                    Some((*cpn, newer, sid))
                })
                .collect();
            for (cpn, version, sid) in upgrades {
                upgrade_to.insert(cpn, version);
                self.accumulate_use_deps(sid, &by_cpn, ceded, &prev, &mut acc);
            }
            if !acc.grown {
                break;
            }
        }
        let mut reqs: Vec<UseFlagRequirement> = acc
            .by_target
            .into_iter()
            .filter_map(|(cpn, entry)| {
                Some(UseFlagRequirement {
                    cpn,
                    slot: entry.slot,
                    version: entry.version?,
                    upgrade_to: upgrade_to.remove(&cpn),
                    required_enabled: entry.enable.into_iter().collect(),
                    required_disabled: entry.disable.into_iter().collect(),
                    required_by: entry.requirers.into_iter().collect(),
                    demands: entry.demands,
                })
            })
            .collect();
        reqs.sort_by(|a, b| {
            a.cpn
                .to_string()
                .cmp(&b.cpn.to_string())
                .then_with(|| a.version.cmp(&b.version))
        });
        reqs
    }

    /// The repository solvable for an exact CPV, if it is offered.
    fn solvable_for_cpv(&self, cpn: Cpn, version: &Version) -> Option<SolvableId> {
        self.cpn_slots
            .get(&(cpn, MergeRoot::Target))?
            .iter()
            .find_map(|name| {
                self.candidates
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .find(|sid| {
                        let meta = self.pool.resolve_solvable(*sid);
                        meta.cpv.cpn == cpn && meta.cpv.version == *version
                    })
            })
    }

    /// The newest repository version of `cpn` newer than `installed`.
    fn newer_repo_version(&self, cpn: Cpn, installed: &Version) -> Option<Version> {
        self.cpn_slots
            .get(&(cpn, MergeRoot::Target))?
            .iter()
            .flat_map(|name| self.candidates.get(name).into_iter().flatten())
            .filter(|sid| {
                !self.installed_solvables.contains(sid)
                    && !self.installed_only_solvables.contains(sid)
            })
            .map(|sid| self.pool.resolve_solvable(*sid).cpv.version.clone())
            .filter(|version| version > installed)
            .max()
    }

    /// Root targets that landed below their newest visible version.
    ///
    /// Mirrors pubgrub's `check_held_back_targets`: repair targets, and an
    /// installed target kept by a selective resolve or a lock, are not held
    /// back; `blocked_by` is best effort.
    fn held_back_targets(
        &self,
        requirements: &[ConditionalRequirement],
        solution: &[SolvableId],
    ) -> Vec<HeldBackTarget> {
        let mut out = Vec::new();
        for requirement in requirements {
            let sets: Vec<VersionSetId> = match &requirement.requirement {
                Requirement::Single(vs) => vec![*vs],
                Requirement::Union(union) => self.pool.resolve_version_set_union(*union).to_vec(),
            };
            for vs in sets {
                let name = self.pool.version_set_name(vs);
                if self.repair_names.contains(&name) {
                    continue;
                }
                let Some(&selected_sid) = solution.iter().find(|&&sid| {
                    self.pool.solvable_name(sid) == name && self.solvable_matches(sid, vs)
                }) else {
                    continue;
                };
                let selected_version = &self.pool.resolve_solvable(selected_sid).cpv.version;
                let newest = self
                    .candidates
                    .get(&name)
                    .into_iter()
                    .flatten()
                    .filter(|&&sid| {
                        let candidate = self.pool.resolve_solvable(sid);
                        !candidate.installed_only
                            && !candidate.needs_unmask
                            && self.solvable_matches(sid, vs)
                    })
                    .max_by(|a, b| {
                        self.pool
                            .resolve_solvable(**a)
                            .cpv
                            .version
                            .cmp(&self.pool.resolve_solvable(**b).cpv.version)
                    })
                    .map(|&sid| (self.pool.resolve_solvable(sid).cpv.version.clone(), sid));
                let Some((newest_version, newest_sid)) = newest else {
                    continue;
                };
                if newest_version <= *selected_version {
                    continue;
                }
                if self.installed_at.get(&name).is_some_and(|(installed, _)| {
                    installed == selected_version
                        && (self.selective_no_update || self.locked.contains_key(&name))
                }) {
                    continue;
                }
                let Some(package) = self.selected(selected_sid) else {
                    continue;
                };
                out.push(HeldBackTarget {
                    package,
                    selected: selected_version.clone(),
                    newest: newest_version,
                    blocked_by: self.blocked_by(newest_sid, solution),
                });
            }
        }
        out
    }

    /// Best effort: a dependency of `newest` whose solved version its
    /// version set rejects.
    fn blocked_by(
        &self,
        newest: SolvableId,
        solution: &[SolvableId],
    ) -> Option<(SelectedPackage, Version)> {
        for requirement in &self.dependencies.get(&newest)?.requirements {
            let sets: Vec<VersionSetId> = match &requirement.requirement {
                Requirement::Single(vs) => vec![*vs],
                Requirement::Union(union) => self.pool.resolve_version_set_union(*union).to_vec(),
            };
            let Some(&first) = sets.first() else {
                continue;
            };
            let name = self.pool.version_set_name(first);
            let Some(&dep_sid) = solution
                .iter()
                .find(|&&sid| self.pool.solvable_name(sid) == name)
            else {
                continue;
            };
            if sets.iter().all(|vs| !self.solvable_matches(dep_sid, *vs)) {
                let package = self.selected(dep_sid)?;
                return Some((
                    package,
                    self.pool.resolve_solvable(dep_sid).cpv.version.clone(),
                ));
            }
        }
        None
    }

    /// Dropped deps of versions the solution selected, leaving out an `||`
    /// branch that had an available sibling (pubgrub's `dropped_deps_of`).
    fn dropped_deps_of(&self, solution: &[SolvableId]) -> Vec<DroppedDep> {
        let chosen: HashSet<SolvableId> = solution.iter().copied().collect();
        self.dropped_deps
            .iter()
            .zip(&self.dropped_parents)
            .filter(|(dep, parent)| dep.alternatives.is_empty() && chosen.contains(parent))
            .map(|(dep, _)| dep.clone())
            .collect()
    }

    fn solve_requirements(
        &self,
        requirements: &[ConditionalRequirement],
    ) -> Result<Vec<SolvableId>, SolveError> {
        let problem = resolvo::Problem::new().requirements(requirements.to_vec());
        let mut solver = resolvo::Solver::new(self);
        match solver.solve(problem) {
            Ok(solution) => Ok(solution),
            Err(resolvo::UnsolvableOrCancelled::Unsolvable(conflict)) => Err(
                SolveError::NoSolution(conflict.display_user_friendly(&solver).to_string()),
            ),
            Err(resolvo::UnsolvableOrCancelled::Cancelled(_)) => {
                Err(SolveError::Provider("the solve was cancelled".into()))
            }
        }
    }

    /// Whether `version` satisfies the version part of `constraint`
    fn constraint_version_matches(version: &Version, constraint: &VersionConstraint) -> bool {
        match &constraint.version_set {
            Some(set) => set.contains(version),
            None => version_matches(
                version,
                &constraint.operator,
                constraint.glob,
                &constraint.version,
            ),
        }
    }

    /// Whether `sid` lies in the version and slot range of `vs`
    fn solvable_matches(&self, sid: SolvableId, vs: VersionSetId) -> bool {
        let constraint = self.pool.resolve_version_set(vs);
        let meta = self.pool.resolve_solvable(sid);
        Self::constraint_version_matches(&meta.cpv.version, constraint)
            && slot_matches(meta, constraint)
    }

    /// Per `||` group with no installed branch, its first-ranked branch the plan already holds
    ///
    /// emerge's `dep_zapdeps` promotes such a branch. A branch counts only when the solution still
    /// reaches all of it with the contested groups cut, and never when it names the group's owner.
    fn in_graph_branches(&self, solution: &[SolvableId]) -> Vec<SolvableId> {
        let by_name: HashMap<NameId, SolvableId> = solution
            .iter()
            .map(|&sid| (self.pool.solvable_name(sid), sid))
            .collect();
        let target = |req: &ConditionalRequirement| -> Option<SolvableId> {
            let hit = |vs: VersionSetId| {
                by_name
                    .get(&self.pool.version_set_name(vs))
                    .copied()
                    .filter(|&sid| self.solvable_matches(sid, vs))
            };
            match req.requirement {
                Requirement::Single(vs) => hit(vs),
                Requirement::Union(union) => self
                    .pool
                    .resolve_version_set_union(union)
                    .iter()
                    .find_map(|&vs| hit(vs)),
            }
        };
        let requirements = |sid: SolvableId| {
            self.dependencies
                .get(&sid)
                .into_iter()
                .flat_map(|deps| &deps.requirements)
                .filter(|req| req.condition.is_none())
        };
        // Only a branch of plain packages can be judged: one emptied by an unknown package is satisfied
        // by nothing, and a ceded-flag branch's body hangs on the decision.
        let plain = |b: SolvableId| {
            self.dependencies.get(&b).is_some_and(|deps| {
                !deps.requirements.is_empty()
                    && deps.requirements.iter().all(|req| req.condition.is_none())
            })
        };
        let is_group = |sid: SolvableId| {
            let cpn = self.pool.resolve_name(self.pool.solvable_name(sid)).cpn;
            cpn.category.as_str() == INTERNAL_CATEGORY && cpn.package.as_str().starts_with("anyof_")
        };
        let names_installed = |req: &ConditionalRequirement| {
            let installed = |vs: &VersionSetId| {
                let name = self.pool.version_set_name(*vs);
                self.favored.contains_key(&name) || self.locked.contains_key(&name)
            };
            match req.requirement {
                Requirement::Single(vs) => installed(&vs),
                Requirement::Union(union) => self
                    .pool
                    .resolve_version_set_union(union)
                    .iter()
                    .any(installed),
            }
        };

        let contested: Vec<(SolvableId, Vec<SolvableId>)> = solution
            .iter()
            .copied()
            .filter(|&sid| is_group(sid))
            .filter_map(|chosen| {
                let mut branches = self
                    .candidates
                    .get(&self.pool.solvable_name(chosen))?
                    .clone();
                let installed_branch = branches
                    .iter()
                    .any(|&b| requirements(b).any(&names_installed));
                let held =
                    |b: SolvableId| plain(b) && requirements(b).all(|req| target(req).is_some());
                let rival = branches.iter().any(|&b| b != chosen && held(b));
                if installed_branch || !rival {
                    return None;
                }
                self.sort_solvables(&mut branches);
                Some((chosen, branches))
            })
            .collect();
        if contested.is_empty() {
            return Vec::new();
        }

        let mut edges: HashMap<SolvableId, Vec<SolvableId>> = HashMap::new();
        let mut parent: HashMap<SolvableId, SolvableId> = HashMap::new();
        for &sid in solution {
            for req in requirements(sid) {
                if let Some(to) = target(req) {
                    edges.entry(sid).or_default().push(to);
                    parent.entry(to).or_insert(sid);
                }
            }
        }
        // Cut every contested group at once: two groups listing the same branch must not prop each other up.
        let mut reached: HashSet<SolvableId> = contested.iter().map(|(g, _)| *g).collect();
        let mut stack: Vec<SolvableId> = solution
            .iter()
            .copied()
            .filter(|sid| self.target_names.contains(&self.pool.solvable_name(*sid)))
            .collect();
        while let Some(sid) = stack.pop() {
            if reached.insert(sid) {
                stack.extend(edges.get(&sid).into_iter().flatten());
            }
        }
        for (group, _) in &contested {
            reached.remove(group);
        }

        let mut preferred = Vec::new();
        for (group, branches) in contested {
            let mut owner = parent.get(&group).copied();
            while let Some(sid) = owner.filter(|&sid| is_group(sid)) {
                owner = parent.get(&sid).copied();
            }
            let in_graph = |b: SolvableId| {
                plain(b)
                    && requirements(b).all(|req| {
                        target(req).is_some_and(|t| reached.contains(&t) && Some(t) != owner)
                    })
            };
            if let Some(&best) = branches.iter().find(|&&b| in_graph(b))
                && best != group
            {
                preferred.push(best);
            }
        }
        preferred
    }

    /// The shared edge for an internal one, dropping synthetic endpoints.
    fn shared_edge(&self, edge: DepEdge) -> Option<portage_solver::DepEdge> {
        Some(portage_solver::DepEdge {
            from: self.selected(edge.from)?,
            to: self.selected(edge.to)?,
            class: edge.class,
            via_use_flag: edge.via_use_flag,
        })
    }
}

impl SolverTrait for PortageDependencyProvider {
    fn add_installed(&mut self, pkg: InstalledPackage) {
        self.record_installed(pkg);
    }

    fn set_with_bdeps(&mut self, on: bool) {
        self.kept_build_deps = on;
    }

    fn set_prefer_newest_slot(&mut self, on: bool) {
        self.prefer_newest_slot = on;
    }

    fn set_prefer_update(&mut self, on: bool) {
        self.prefer_update = on;
    }

    fn set_rebuild_tree(&mut self, on: bool) {
        self.rebuild_tree = on;
    }

    fn set_nodeps(&mut self, on: bool) {
        self.nodeps = on;
    }

    fn set_selective_no_update(&mut self, on: bool) {
        self.selective_no_update = on;
    }

    fn add_root_use_deps(&mut self, target: &TargetSpec, use_deps: Vec<UseDep>, label: String) {
        self.root_use_specs.push((target.clone(), use_deps, label));
    }

    fn set_cross_active(&mut self, active: bool) {
        self.cross_active = active;
    }

    fn set_is_cross_arch(&mut self, on: bool) {
        self.is_cross_arch = on;
    }

    fn set_walk_satisfied_build_deps(&mut self, on: bool) {
        self.walk_satisfied_build_deps = on;
    }

    fn set_root_deps_rdeps(&mut self, active: bool) {
        self.root_deps_rdeps = active;
    }

    fn add_host_installed(&mut self, pkg: InstalledPackage) {
        self.host_installed.push(pkg);
    }

    fn resolve_targets(&mut self, targets: &[TargetSpec]) -> Result<Plan, SolveError> {
        self.resolve_with(targets, &[])
    }

    fn resolve_targets_with_repairs(
        &mut self,
        targets: &[TargetSpec],
        repairs: &[TargetSpec],
    ) -> Result<Plan, SolveError> {
        self.resolve_with(targets, repairs)
    }
}

impl PortageDependencyProvider {
    /// Solve `targets` plus `repairs` in one joint solve.
    fn resolve_with(
        &mut self,
        targets: &[TargetSpec],
        repairs: &[TargetSpec],
    ) -> Result<Plan, SolveError> {
        self.prepare();
        let requirements: Vec<ConditionalRequirement> = targets
            .iter()
            .map(|target| self.intern_target(target))
            .collect();
        let repair_requirements: Vec<ConditionalRequirement> = repairs
            .iter()
            .map(|target| self.intern_target(target))
            .collect();
        let root_specs = self.root_use_specs.clone();
        self.root_use_deps = root_specs
            .into_iter()
            .map(|(spec, use_deps, label)| RootUseDep {
                requirement: self.intern_target(&spec),
                use_deps,
                label,
            })
            .collect();
        let names = |pool: &PortagePool, reqs: &[ConditionalRequirement]| -> HashSet<NameId> {
            reqs.iter()
                .flat_map(|req| match &req.requirement {
                    Requirement::Single(vs) => vec![*vs],
                    Requirement::Union(union) => pool.resolve_version_set_union(*union).to_vec(),
                })
                .map(|vs| pool.version_set_name(vs))
                .collect()
        };
        self.repair_names = names(&self.pool, &repair_requirements);
        self.target_names = names(&self.pool, &requirements);
        self.target_names.extend(self.repair_names.iter().copied());
        let mut all = requirements;
        all.extend(repair_requirements);
        self.preferred_branches.clear();
        let mut solution = self.solve_requirements(&all)?;
        let in_graph = self.in_graph_branches(&solution);
        if !in_graph.is_empty() {
            self.preferred_branches.extend(in_graph);
            match self.solve_requirements(&all) {
                Ok(next) => solution = next,
                Err(_) => self.preferred_branches.clear(),
            }
        }
        let selections: Vec<Selection> = solution
            .iter()
            .filter_map(|&sid| self.selection(sid))
            .collect();
        let selected: Vec<SelectedPackage> = selections
            .iter()
            .map(|selection| selection.package.clone())
            .collect();
        debug_assert!(
            {
                let mut seen = HashSet::new();
                selected
                    .iter()
                    .all(|p| seen.insert((p.cpn, p.slot, p.merge_root)))
            },
            "one solvable per name means no two selected packages share (cpn, slot, root)"
        );
        let graph: Vec<portage_solver::DepEdge> = self
            .dependency_graph(&solution)
            .into_iter()
            .filter_map(|edge| self.shared_edge(edge))
            .collect();
        let ordered = portage_solver::install_order(&selected, &graph);
        let chosen: HashSet<SolvableId> = solution.iter().copied().collect();
        let decided: HashMap<(Cpn, Interned<DefaultInterner>), bool> = self
            .flag_decisions
            .iter()
            .filter_map(|(&key, decision)| {
                if chosen.contains(&decision.on) {
                    Some((key, true))
                } else if chosen.contains(&decision.off) {
                    Some((key, false))
                } else {
                    None
                }
            })
            .collect();
        let mut ceded_flags: Vec<CededFlag> = decided
            .iter()
            .map(|(&(cpn, flag), &value)| CededFlag {
                cpn,
                flag,
                value,
                flipped: value != self.flag_decisions[&(cpn, flag)].prefer,
            })
            .collect();
        ceded_flags.sort_by(|a, b| {
            a.cpn
                .to_string()
                .cmp(&b.cpn.to_string())
                .then_with(|| a.flag.as_str().cmp(b.flag.as_str()))
        });
        let real_selected: Vec<SolvableId> = solution
            .iter()
            .copied()
            .filter(|&sid| self.selected(sid).is_some())
            .collect();
        let use_flag_requirements = self.compute_use_flag_requirements(&real_selected, &decided);
        let mut violations = self.blocker_violations(&solution);
        violations.extend(
            self.held_back_targets(&all, &solution)
                .into_iter()
                .map(Violation::HeldBack),
        );
        Ok(Plan {
            selected: selections,
            graph,
            install_order: ordered.order,
            violations,
            dropped_deps: self.dropped_deps_of(&solution),
            ceded_flags,
            use_flag_requirements,
            slot_operator_bindings: self.slot_operator_bindings(&real_selected),
            cycle_splits: ordered.cycle_splits,
        })
    }
}

impl resolvo::Interner for &PortageDependencyProvider {
    type NameId = NameId;
    type SolvableId = SolvableId;

    fn display_solvable(&self, solvable: SolvableId) -> impl fmt::Display + '_ {
        PortageDependencyProvider::display_solvable(self, solvable)
    }

    fn display_name(&self, name: NameId) -> impl fmt::Display + '_ {
        PortageDependencyProvider::display_name(self, name)
    }

    fn display_version_set(&self, version_set: VersionSetId) -> impl fmt::Display + '_ {
        PortageDependencyProvider::display_version_set(self, version_set)
    }

    fn display_string(&self, string_id: StringId) -> impl fmt::Display + '_ {
        PortageDependencyProvider::display_string(self, string_id)
    }

    fn version_set_name(&self, version_set: VersionSetId) -> NameId {
        PortageDependencyProvider::version_set_name(self, version_set)
    }

    fn solvable_name(&self, solvable: SolvableId) -> NameId {
        PortageDependencyProvider::solvable_name(self, solvable)
    }

    fn version_sets_in_union(
        &self,
        version_set_union: VersionSetUnionId,
    ) -> impl Iterator<Item = VersionSetId> {
        PortageDependencyProvider::version_sets_in_union(self, version_set_union)
    }

    fn resolve_condition(&self, condition: ConditionId) -> Condition {
        PortageDependencyProvider::resolve_condition(self, condition)
    }
}

impl resolvo::DependencyProvider for &PortageDependencyProvider {
    async fn get_candidates(&self, name: NameId) -> Option<Candidates> {
        PortageDependencyProvider::get_candidates(self, name).await
    }

    async fn sort_candidates(&self, _solver: &SolverCache<Self>, solvables: &mut [SolvableId]) {
        self.sort_solvables(solvables);
    }

    async fn filter_candidates(
        &self,
        candidates: &[SolvableId],
        version_set: VersionSetId,
        inverse: bool,
    ) -> Vec<SolvableId> {
        PortageDependencyProvider::filter_candidates(self, candidates, version_set, inverse).await
    }

    async fn get_dependencies(&self, solvable: SolvableId) -> Dependencies {
        PortageDependencyProvider::get_dependencies(self, solvable).await
    }
}

// --- Display wrappers ---

struct DisplaySolvable<'a>(&'a PortageDependencyProvider, SolvableId);

impl fmt::Display for DisplaySolvable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let meta = self.0.pool.resolve_solvable(self.1);
        if let Some(group) = any_of_text(
            self.0,
            self.0.pool.solvable_name(self.1),
            self.0.pool.resolve_name(self.0.pool.solvable_name(self.1)),
        ) {
            let branch = self
                .0
                .dependencies
                .get(&self.1)
                .map(|deps| {
                    deps.requirements
                        .iter()
                        .map(|req| requirement_text(self.0, &req.requirement))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            return if branch.is_empty() {
                write!(f, "{group}")
            } else {
                write!(f, "{branch}")
            };
        }
        write!(f, "{}", meta.cpv)?;
        if let Some(slot) = &meta.slot {
            write!(f, ":{}", slot)?;
        }
        Ok(())
    }
}

struct DisplayName<'a>(&'a PortageDependencyProvider, NameId);

impl fmt::Display for DisplayName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pkg_name = self.0.pool.resolve_name(self.1);
        if let Some(text) = any_of_text(self.0, self.1, pkg_name) {
            return write!(f, "{text}");
        }
        write!(f, "{}", pkg_name)?;

        // When a slotted name has no candidates but other slots of the same
        // CPN do, append a hint so the user knows the package exists in a
        // different slot.
        if pkg_name.slot.is_some() {
            let has_candidates = self
                .0
                .candidates
                .get(&self.1)
                .is_some_and(|c| !c.is_empty());

            if !has_candidates
                && let Some(slot_names) = self
                    .0
                    .cpn_slots
                    .get(&(pkg_name.cpn, self.0.pool.name_root(self.1)))
            {
                let available: Vec<_> = slot_names
                    .iter()
                    .filter(|&&nid| nid != self.1)
                    .filter(|&&nid| self.0.candidates.get(&nid).is_some_and(|c| !c.is_empty()))
                    .filter_map(|&nid| self.0.pool.resolve_name(nid).slot.as_deref())
                    .collect();

                if !available.is_empty() {
                    write!(
                        f,
                        " (available slots: {})",
                        available
                            .iter()
                            .map(|s| format!(":{s}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )?;
                }
            }
        }

        Ok(())
    }
}

/// Human text for an internal `||` group name: its branches' atoms.
fn any_of_text(
    provider: &PortageDependencyProvider,
    name: NameId,
    pkg_name: &PackageName,
) -> Option<String> {
    if pkg_name.cpn.category != INTERNAL_CATEGORY || !pkg_name.cpn.package.starts_with("anyof_") {
        return None;
    }
    let mut branches = Vec::new();
    for &sid in provider.candidates.get(&name)? {
        let Some(deps) = provider.dependencies.get(&sid) else {
            continue;
        };
        let parts: Vec<String> = deps
            .requirements
            .iter()
            .map(|req| requirement_text(provider, &req.requirement))
            .collect();
        if !parts.is_empty() {
            branches.push(parts.join(" "));
        }
    }
    (!branches.is_empty()).then(|| format!("any of ({})", branches.join(" | ")))
}

/// Readable text for one requirement's version sets.
fn requirement_text(provider: &PortageDependencyProvider, requirement: &Requirement) -> String {
    match requirement {
        Requirement::Single(vs) => version_set_text(&provider.pool, *vs),
        Requirement::Union(union) => provider
            .pool
            .resolve_version_set_union(*union)
            .iter()
            .map(|vs| version_set_text(&provider.pool, *vs))
            .collect::<Vec<_>>()
            .join(" | "),
    }
}

/// A version constraint as an atom; an unconstrained `>=cpn-0` is just the CPN.
fn version_set_text(pool: &PortagePool, vs: VersionSetId) -> String {
    let constraint = pool.resolve_version_set(vs);
    let unconstrained = match &constraint.version_set {
        Some(set) => *set == Ranges::full(),
        None => {
            constraint.operator == Operator::GreaterOrEqual
                && !constraint.glob
                && constraint.version.to_string() == "0"
        }
    } && constraint.slot.is_none()
        && constraint.subslot.is_none()
        && constraint.repo.is_none()
        && constraint.use_constraints.is_empty();
    if unconstrained {
        constraint.cpn.to_string()
    } else {
        constraint.to_string()
    }
}

struct DisplayVersionSet<'a>(&'a PortageDependencyProvider, VersionSetId);

impl fmt::Display for DisplayVersionSet<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.0.pool.version_set_name(self.1);
        if let Some(text) = any_of_text(self.0, name, self.0.pool.resolve_name(name)) {
            return write!(f, "{text}");
        }
        write!(f, "{}", self.0.pool.resolve_version_set(self.1))
    }
}

struct DisplayString<'a>(&'a PortagePool, StringId);

impl fmt::Display for DisplayString<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.resolve_string(self.1))
    }
}

// --- Interner ---

impl resolvo::Interner for PortageDependencyProvider {
    type NameId = NameId;
    type SolvableId = SolvableId;

    fn display_solvable(&self, solvable: SolvableId) -> impl fmt::Display + '_ {
        DisplaySolvable(self, solvable)
    }

    fn display_name(&self, name: NameId) -> impl fmt::Display + '_ {
        DisplayName(self, name)
    }

    fn display_version_set(&self, version_set: VersionSetId) -> impl fmt::Display + '_ {
        DisplayVersionSet(self, version_set)
    }

    fn display_string(&self, string_id: StringId) -> impl fmt::Display + '_ {
        DisplayString(&self.pool, string_id)
    }

    fn version_set_name(&self, version_set: VersionSetId) -> NameId {
        self.pool.version_set_name(version_set)
    }

    fn solvable_name(&self, solvable: SolvableId) -> NameId {
        self.pool.solvable_name(solvable)
    }

    fn version_sets_in_union(
        &self,
        version_set_union: VersionSetUnionId,
    ) -> impl Iterator<Item = VersionSetId> {
        self.pool
            .resolve_version_set_union(version_set_union)
            .iter()
            .copied()
    }

    fn resolve_condition(&self, condition: resolvo::ConditionId) -> Condition {
        self.pool.resolve_condition(condition).clone()
    }
}

// --- DependencyProvider ---

impl resolvo::DependencyProvider for PortageDependencyProvider {
    async fn get_candidates(&self, name: NameId) -> Option<Candidates> {
        let solvables = self.candidates.get(&name)?;
        // A version the repository no longer offers only exists to stay
        // installed; when something is picked to build, the offered version
        // wins even if it is older (pubgrub's `replaceable` rule).
        let mut list = solvables.clone();
        let falls_through =
            self.prefer_update || self.rebuild_tree || self.target_names.contains(&name);
        if falls_through && !self.locked.contains_key(&name) {
            let has_offered = list
                .iter()
                .any(|sid| !self.installed_only_solvables.contains(sid));
            if has_offered {
                list.retain(|sid| !self.installed_only_solvables.contains(sid));
            }
        }
        // A decision node's favored solvable is the caller's preferred USE
        // value; it is not an installed-package preference, so the
        // prefer_update/target gates do not apply to it.
        let favored = match self.decision_names.get(&name) {
            Some(key) => self
                .flag_decisions
                .get(key)
                .map(|d| if d.prefer { d.on } else { d.off }),
            None => (!self.prefer_update
                && (!self.target_names.contains(&name) || self.selective_no_update))
                .then(|| self.favored.get(&name))
                .flatten()
                .copied(),
        };
        Some(Candidates {
            candidates: list,
            favored,
            locked: self.locked.get(&name).copied(),
            hint_dependencies_available: HintDependenciesAvailable::All,
            ..Default::default()
        })
    }

    async fn sort_candidates(&self, _solver: &SolverCache<Self>, solvables: &mut [SolvableId]) {
        self.sort_solvables(solvables);
    }

    async fn filter_candidates(
        &self,
        candidates: &[SolvableId],
        version_set: VersionSetId,
        inverse: bool,
    ) -> Vec<SolvableId> {
        let matching: Vec<SolvableId> = candidates
            .iter()
            .copied()
            .filter(|&sid| self.solvable_matches(sid, version_set) != inverse)
            .collect();
        if inverse {
            return matching;
        }
        let name = self.pool.version_set_name(version_set);
        let matching = self.acceptance_tier(name, matching);
        self.repair_pick(name, matching)
    }

    async fn get_dependencies(&self, solvable: SolvableId) -> Dependencies {
        if self.nodeps {
            return Dependencies::Known(KnownDependencies {
                requirements: Vec::new(),
                constrains: Vec::new(),
            });
        }
        match self.dependencies.get(&solvable) {
            Some(deps) => Dependencies::Known(deps.clone()),
            None => Dependencies::Known(KnownDependencies {
                requirements: Vec::new(),
                constrains: Vec::new(),
            }),
        }
    }
}

// --- helpers ---

/// Where a dependency class resolves, and whether host satisfaction filters it
#[derive(Clone, Copy)]
struct Route {
    root: MergeRoot,
    host_filter: HostFilter,
}

/// How a class's edges are filtered against the packages present on the host
#[derive(Clone, Copy)]
enum HostFilter {
    /// Not filtered
    None,
    /// Filtered unless a deep update keeps satisfied build edges
    UnlessDeep,
    /// Always filtered
    Always,
}

/// Which merge root a dependency class of `owner` resolves against
///
/// Mirrors pubgrub's `compute_dependencies`: a genuine foreign-arch cross build
/// routes runtime classes to the target sysroot and build classes to the host,
/// while a host owner only fans out to the host under `--with-bdeps`. Without it
/// (a same-arch offset cross, or a native solve) the broot-filtered path applies:
/// runtime deps stay on the target and build deps are dropped when the host
/// already satisfies them.
fn route_root(
    cross: bool,
    cross_arch: bool,
    rdeps: bool,
    owner: MergeRoot,
    class: DepClass,
    kept: bool,
    host_build_deps: bool,
) -> Option<Route> {
    if cross && cross_arch && owner == MergeRoot::Target {
        return match class {
            DepClass::Depend => (!rdeps).then_some(Route {
                root: MergeRoot::Target,
                host_filter: HostFilter::None,
            }),
            DepClass::Rdepend | DepClass::Pdepend => Some(Route {
                root: MergeRoot::Target,
                host_filter: HostFilter::None,
            }),
            DepClass::Bdepend if kept => None,
            DepClass::Bdepend | DepClass::Idepend => Some(Route {
                root: MergeRoot::Host,
                host_filter: HostFilter::Always,
            }),
        };
    }
    if cross && owner == MergeRoot::Host && host_build_deps {
        return Some(Route {
            root: MergeRoot::Host,
            host_filter: match class {
                DepClass::Bdepend | DepClass::Idepend => HostFilter::Always,
                _ => HostFilter::None,
            },
        });
    }
    match class {
        DepClass::Rdepend | DepClass::Pdepend => Some(Route {
            root: MergeRoot::Target,
            host_filter: HostFilter::None,
        }),
        DepClass::Depend | DepClass::Bdepend => Some(Route {
            root: MergeRoot::Target,
            host_filter: HostFilter::UnlessDeep,
        }),
        DepClass::Idepend => Some(Route {
            root: MergeRoot::Target,
            host_filter: if kept {
                HostFilter::None
            } else {
                HostFilter::UnlessDeep
            },
        }),
    }
}

/// Whether the host already satisfies `dep`, so its edge can be dropped
///
/// The host instance must be present at the dep's slot, accept the version
/// range, and satisfy every atom USE-dependency (PMS 8.3).
fn host_satisfied(dep: &Dep, parent_use: &UseConfig, host_installed: &[InstalledPackage]) -> bool {
    let (slot, _) = extract_slot(dep);
    let (op, version) = dep_op_version(dep);
    host_installed.iter().any(|entry| {
        entry.cpn == dep.cpn
            && slot.is_none_or(|s| entry.slot == Some(s))
            && version_matches(&entry.version, &op, dep.glob, &version)
            && dep
                .use_deps
                .as_deref()
                .unwrap_or_default()
                .iter()
                .all(|ud| {
                    let target_enabled = if entry.iuse.contains(&ud.flag) {
                        entry.active_use.contains(&ud.flag)
                    } else {
                        // Outside the host's IUSE only the atom's (+)/(-) default applies.
                        matches!(ud.default, Some(UseDefault::Enabled))
                    };
                    let parent_enabled = matches!(parent_use.get(ud.flag), UseFlagState::Enabled);
                    eval_violated_use_dep(ud.kind, target_enabled, parent_enabled).is_none()
                })
    })
}

/// Whether the host already satisfies a whole dependency entry
///
/// A USE conditional is a solver decision, never "already on the host"; a
/// `||` group is satisfied when any branch is, as pubgrub's choice virtual.
fn entry_host_satisfied(
    entry: &DepEntry,
    parent_use: &UseConfig,
    host_installed: &[InstalledPackage],
) -> bool {
    match entry {
        DepEntry::Atom(dep) => {
            dep.blocker.is_none() && host_satisfied(dep, parent_use, host_installed)
        }
        DepEntry::AllOf(children) => children
            .iter()
            .all(|child| entry_host_satisfied(child, parent_use, host_installed)),
        DepEntry::AnyOf(children) => children
            .iter()
            .any(|child| entry_host_satisfied(child, parent_use, host_installed)),
        DepEntry::UseConditional { .. } | DepEntry::ExactlyOneOf(_) | DepEntry::AtMostOneOf(_) => {
            false
        }
    }
}

/// The dependency classes a kept installed package still lists
///
/// Runtime classes always; DEPEND/BDEPEND only under `--with-bdeps`, matching
/// pubgrub's `kept_build_deps` (which `prefer_update` also opens, a knob with
/// its own meaning in pubgrub's `--deep` handling).
fn kept_deps(deps: &PackageDeps, with_bdeps: bool) -> PackageDeps {
    PackageDeps {
        depend: if with_bdeps {
            deps.depend.clone()
        } else {
            DepList::default()
        },
        rdepend: deps.rdepend.clone(),
        bdepend: if with_bdeps {
            deps.bdepend.clone()
        } else {
            DepList::default()
        },
        pdepend: deps.pdepend.clone(),
        idepend: deps.idepend.clone(),
    }
}

/// Extract the slot and sub-slot from a [`Dep`]'s slot dependency
///
/// Returns `(slot, subslot)`. `:*` and `:=` return `(None, None)`,
/// which makes `slot_matches` accept all candidates regardless of
/// their slot. A `:SLOT/SUB=` binding pins the slot only: the sub-slot is
/// what the parent was built against, so a change to it means a rebuild
/// rather than a different candidate.
fn extract_slot(
    dep: &Dep,
) -> (
    Option<Interned<DefaultInterner>>,
    Option<Interned<DefaultInterner>>,
) {
    match &dep.slot_dep {
        Some(SlotDep::Slot {
            slot: Some(s),
            op: Some(SlotOperator::Equal),
        }) => (Some(s.slot), None),
        Some(SlotDep::Slot {
            slot: Some(s),
            op: _,
        }) => (Some(s.slot), s.subslot),
        Some(SlotDep::Operator(SlotOperator::Star)) => (None, None),
        Some(SlotDep::Operator(SlotOperator::Equal)) => (None, None),
        _ => (None, None),
    }
}

/// Check whether a dep carries a `:=` slot operator (rebuild trigger)
///
/// This matches both bare `:=` and named-slot `:SLOT=` forms.
fn has_slot_equal_op(dep: &Dep) -> bool {
    matches!(
        &dep.slot_dep,
        Some(SlotDep::Operator(SlotOperator::Equal))
            | Some(SlotDep::Slot {
                op: Some(SlotOperator::Equal),
                ..
            })
    )
}

/// Extract operator and bare version from a dep (defaults to `>=0` for unversioned)
fn dep_op_version(dep: &Dep) -> (Operator, Version) {
    match &dep.version {
        Some(v) => {
            let op = dep.op.unwrap_or(Operator::Equal);
            (op, v.clone())
        }
        None => (Operator::GreaterOrEqual, Version::parse("0").unwrap()),
    }
}

/// Check whether a candidate's slot, sub-slot, and repository match the constraint
///
/// USE-dep constraints are **not** enforced here — they require profile
/// context (enabled/disabled flags) that isn't available at solve time.
/// USE deps should be validated post-solve, matching the pubgrub provider.
fn slot_matches(meta: &Candidate, constraint: &VersionConstraint) -> bool {
    if let Some(required_slot) = constraint.slot
        && meta.slot != Some(required_slot)
    {
        return false;
    }
    if let Some(required_subslot) = constraint.subslot
        && meta.subslot.or(meta.slot) != Some(required_subslot)
    {
        return false;
    }
    if let Some(required_repo) = constraint.repo
        && meta.repo != Some(required_repo)
    {
        return false;
    }
    true
}

/// A blocker met in a dependency tree, with the branches that must be
/// selected for it to apply.
struct GatedBlocker {
    blocker: Dep,
    /// Version sets of the enclosing USE / `^^` / `??` branches
    gates: Vec<VersionSetId>,
}

/// A package present after the plan, as a blocker can match it.
struct Present<'a> {
    cpn: Cpn,
    version: &'a Version,
    slot: Option<Interned<DefaultInterner>>,
    merge_root: MergeRoot,
    desired_use: Option<&'a UseConfig>,
    active_use: &'a [Interned<DefaultInterner>],
    /// An installed package the plan retains rather than a solution member
    retained_installed: bool,
}

impl Present<'_> {
    /// Whether `flag` is enabled here: the solved policy for a selected
    /// package, the VDB's recorded set for a retained installed one.
    fn flag_enabled(&self, flag: Interned<DefaultInterner>) -> bool {
        match self.desired_use {
            Some(use_config) => matches!(use_config.get(flag), UseFlagState::Enabled),
            None => self.active_use.contains(&flag),
        }
    }
}

/// The package declaring a blocker.
struct Owner<'a> {
    cpn: Cpn,
    version: &'a Version,
    slot: Option<Interned<DefaultInterner>>,
    merge_root: MergeRoot,
    installed: bool,
}

/// Whether `blocker` matches a package present after the plan.
///
/// PMS 8.3.2 compares the package identity, the version, the slot and
/// `[flag]`/`[-flag]` USE deps; a sub-slot or repo pin on a blocker is ignored,
/// as in pubgrub.
fn blocker_matches(blocker: &Dep, present: &Present<'_>) -> bool {
    if blocker.cpn != present.cpn {
        return false;
    }
    let (op, version) = dep_op_version(blocker);
    if !version_matches(present.version, &op, blocker.glob, &version) {
        return false;
    }
    if let Some(SlotDep::Slot {
        slot: Some(slot), ..
    }) = &blocker.slot_dep
        && present.slot != Some(slot.slot)
    {
        return false;
    }
    match &blocker.use_deps {
        None => true,
        Some(use_deps) => use_deps.iter().all(|ud| {
            let enabled = present.flag_enabled(ud.flag);
            match ud.kind {
                UseDepKind::Enabled => enabled,
                UseDepKind::Disabled => !enabled,
                _ => true,
            }
        }),
    }
}

/// Record one blocker hit with its victim identities.
fn push_blocker(
    violations: &mut Vec<Violation>,
    owner: &Owner<'_>,
    blocker: &Dep,
    present: &[Present<'_>],
) {
    let strong = blocker.blocker == Some(Blocker::Strong);
    let victims: Vec<BlockerVictim> = present
        .iter()
        .filter(|candidate| {
            let is_self = !strong
                && candidate.cpn == owner.cpn
                && candidate.version == owner.version
                && candidate.slot == owner.slot;
            !is_self && blocker_matches(blocker, candidate)
        })
        .map(|candidate| BlockerVictim {
            package: SelectedPackage {
                cpn: candidate.cpn,
                version: candidate.version.clone(),
                slot: candidate.slot,
                merge_root: candidate.merge_root,
            },
            retained_installed: candidate.retained_installed,
        })
        .collect();
    if victims.is_empty() {
        return;
    }
    violations.push(Violation::Blocker(BlockerHit {
        owner: SelectedPackage {
            cpn: owner.cpn,
            version: owner.version.clone(),
            slot: owner.slot,
            merge_root: owner.merge_root,
        },
        owner_installed: owner.installed,
        atom: blocker.clone(),
        victims,
    }));
}

/// Check whether a dependency atom matches a concrete package version
///
/// This is the post-solve counterpart of `filter_candidates`: it tests
/// CPN, version operator, slot, sub-slot, repository, and USE dep
/// constraints against a [`Candidate`].
/// Match a dep atom's package identity against a candidate, ignoring USE deps
/// (the post-solve pass evaluates those itself).
fn atom_targets(dep: &Dep, meta: &Candidate) -> bool {
    if dep.cpn != meta.cpv.cpn {
        return false;
    }
    let (op, constraint_version) = dep_op_version(dep);
    if !version_matches(&meta.cpv.version, &op, dep.glob, &constraint_version) {
        return false;
    }
    let (slot, subslot) = extract_slot(dep);
    if let Some(required_slot) = slot
        && meta.slot != Some(required_slot)
    {
        return false;
    }
    if let Some(required_subslot) = subslot
        && meta.subslot != Some(required_subslot)
    {
        return false;
    }
    if let Some(required_repo) = dep.repo
        && meta.repo != Some(required_repo)
    {
        return false;
    }
    true
}

fn dep_matches_solvable(dep: &Dep, meta: &Candidate, parent_use: &UseConfig) -> bool {
    // CPN must match.
    if dep.cpn != meta.cpv.cpn {
        return false;
    }

    // Version constraint (if any).
    let (op, constraint_version) = dep_op_version(dep);
    if !version_matches(&meta.cpv.version, &op, dep.glob, &constraint_version) {
        return false;
    }

    // Slot / sub-slot from the dep atom.
    let (slot, subslot) = extract_slot(dep);
    if let Some(required_slot) = slot
        && meta.slot != Some(required_slot)
    {
        return false;
    }
    if let Some(required_subslot) = subslot
        && meta.subslot != Some(required_subslot)
    {
        return false;
    }

    // Repository constraint.
    if let Some(required_repo) = dep.repo
        && meta.repo != Some(required_repo)
    {
        return false;
    }

    // USE dep constraints.
    let use_constraints = resolve_use_deps(dep, parent_use);
    for (flag, must_be_enabled) in &use_constraints {
        let is_enabled = matches!(meta.desired_use.get(*flag), UseFlagState::Enabled);
        if is_enabled != *must_be_enabled {
            return false;
        }
    }

    true
}

fn resolve_use_deps(dep: &Dep, use_config: &UseConfig) -> Vec<(Interned<DefaultInterner>, bool)> {
    let Some(use_deps) = &dep.use_deps else {
        return Vec::new();
    };
    let mut constraints = Vec::new();
    for ud in use_deps {
        let parent_flag_on = matches!(use_config.get(ud.flag), UseFlagState::Enabled);
        match ud.kind {
            UseDepKind::Enabled => constraints.push((ud.flag, true)),
            UseDepKind::Disabled => constraints.push((ud.flag, false)),
            UseDepKind::Conditional => {
                if parent_flag_on {
                    constraints.push((ud.flag, true));
                }
            }
            UseDepKind::ConditionalInverse => {
                if !parent_flag_on {
                    constraints.push((ud.flag, true));
                }
            }
            UseDepKind::Equal => {
                constraints.push((ud.flag, parent_flag_on));
            }
            UseDepKind::EqualInverse => {
                constraints.push((ud.flag, !parent_flag_on));
            }
        }
    }
    #[allow(clippy::unnecessary_sort_by)]
    constraints.sort_by(|a, b| a.0.cmp(&b.0));
    constraints
}

/// The USE an installed solvable converts under when the repository carries no
/// built USE for it: its active flags on, every other declared flag off.
fn installed_package_use(package: &InstalledPackage) -> UseConfig {
    let mut use_cfg = UseConfig::new();
    for flag in &package.active_use {
        use_cfg.enable(*flag);
    }
    for flag in &package.iuse {
        if !package.active_use.contains(flag) {
            use_cfg.disable(*flag);
        }
    }
    use_cfg
}

/// Queue every package `deps` names under `use_cfg`: a fixed USE flag follows
/// only its taken side, a solver-decided one both, and every `||` branch.
fn enqueue_dep_cpns(
    deps: &PackageDeps,
    use_cfg: &UseConfig,
    seen: &mut HashSet<Cpn>,
    queue: &mut VecDeque<Cpn>,
) {
    for (_, entries) in deps.iter_classes() {
        for entry in entries {
            enqueue_entry_cpns(entry, use_cfg, seen, queue);
        }
    }
}

fn enqueue_entry_cpns(
    entry: &DepEntry,
    use_cfg: &UseConfig,
    seen: &mut HashSet<Cpn>,
    queue: &mut VecDeque<Cpn>,
) {
    match entry {
        // A blocker is a post-solve check, so its target is not a candidate.
        DepEntry::Atom(dep) => {
            if dep.blocker.is_none() && seen.insert(dep.cpn) {
                queue.push_back(dep.cpn);
            }
        }
        DepEntry::UseConditional {
            flag,
            negate,
            children,
        } => {
            let taken = match use_cfg.get(*flag) {
                UseFlagState::SolverDecided { .. } => true,
                UseFlagState::Enabled => !negate,
                UseFlagState::Disabled => *negate,
            };
            if taken {
                for child in children {
                    enqueue_entry_cpns(child, use_cfg, seen, queue);
                }
            }
        }
        DepEntry::AllOf(children)
        | DepEntry::AnyOf(children)
        | DepEntry::ExactlyOneOf(children)
        | DepEntry::AtMostOneOf(children) => {
            for child in children {
                enqueue_entry_cpns(child, use_cfg, seen, queue);
            }
        }
    }
}
