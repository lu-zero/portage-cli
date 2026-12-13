//! [`portage_solver::Solver`] implementation for the PubGrub bridge
//!
//! The bridge already solves natively via
//! [`PortageDependencyProvider::resolve_targets`] (which internally computes the
//! upgrade fixpoint, USE-flag requirements, ceded USE decisions and dropped
//! deps). This shim drives that path and translates its solver-specific result
//! types into the solver-agnostic [`Plan`] — no behaviour change, a boundary
//! conversion only.
//!
//! `MergeRoot` and `DepClass` are now the shared `portage-solver` types
//! (re-exported by this crate), so they need no translation here; only the
//! richer node/edge/requirement types (keyed on `PortagePackage`) are mapped to
//! their plain `Cpn`/[`SelectedPackage`] counterparts.

use portage_solver::{
    CededFlag, DepEdge, DroppedDep, InstalledPackage as SolverInstalled, Plan, SelectedPackage,
    Selection, SelectionFacts, SolveError, Solver, TargetSpec, UseDep, UseFlagRequirement,
    Violation, install_order,
};
use pubgrub::PubGrubError;

use crate::package::PortagePackage;
use crate::version_set::PortageVersionSet;
use crate::{
    DepEdge as PgDepEdge, Error as PgError, InstalledPackage, InstalledPolicy,
    PortageDependencyProvider,
};

impl Solver for PortageDependencyProvider {
    fn add_installed(&mut self, pkg: SolverInstalled) {
        let package = to_portage_package(pkg.cpn, pkg.slot);
        if !pkg.blockers.is_empty() {
            self.add_installed_blockers(&package, &pkg.blockers);
        }
        let pg = InstalledPackage {
            package,
            version: pkg.version,
            policy: map_installed_policy(pkg.policy),
            active_use: pkg.active_use,
            iuse: pkg.iuse,
        };
        PortageDependencyProvider::add_installed(self, pg);
    }

    fn set_with_bdeps(&mut self, on: bool) {
        PortageDependencyProvider::set_kept_build_deps(self, on);
    }

    fn set_prefer_newest_slot(&mut self, on: bool) {
        PortageDependencyProvider::set_prefer_newest_slot(self, on);
    }

    fn set_is_cross_arch(&mut self, on: bool) {
        PortageDependencyProvider::set_is_cross_arch(self, on);
    }

    fn set_walk_satisfied_build_deps(&mut self, on: bool) {
        PortageDependencyProvider::set_walk_satisfied_build_deps(self, on);
    }

    fn set_prefer_update(&mut self, on: bool) {
        PortageDependencyProvider::set_prefer_update(self, on);
    }

    fn set_rebuild_tree(&mut self, on: bool) {
        PortageDependencyProvider::set_rebuild_tree(self, on);
    }

    fn set_nodeps(&mut self, on: bool) {
        PortageDependencyProvider::set_nodeps(self, on);
    }

    fn set_selective_no_update(&mut self, on: bool) {
        PortageDependencyProvider::set_selective_no_update(self, on);
    }

    fn add_root_use_deps(&mut self, target: &TargetSpec, use_deps: Vec<UseDep>, label: String) {
        for (package, versions) in self.to_portage_targets(target) {
            PortageDependencyProvider::add_root_use_deps(
                self,
                package,
                versions,
                use_deps.clone(),
                &label,
            );
        }
    }

    fn set_cross_active(&mut self, active: bool) {
        PortageDependencyProvider::set_cross_active(self, active);
    }

    fn set_root_deps_rdeps(&mut self, active: bool) {
        PortageDependencyProvider::set_root_deps_rdeps(self, active);
    }

    fn add_host_installed(&mut self, pkg: SolverInstalled) {
        PortageDependencyProvider::add_host_installed(
            self,
            to_portage_package(pkg.cpn, pkg.slot),
            pkg.version,
            pkg.active_use,
            pkg.iuse,
        );
    }

    fn resolve_targets(&mut self, targets: &[TargetSpec]) -> Result<Plan, SolveError> {
        self.resolve_targets_and_repairs(targets, &[])
    }

    fn resolve_targets_with_repairs(
        &mut self,
        targets: &[TargetSpec],
        repairs: &[TargetSpec],
    ) -> Result<Plan, SolveError> {
        self.resolve_targets_and_repairs(targets, repairs)
    }
}

impl PortageDependencyProvider {
    fn resolve_targets_and_repairs(
        &mut self,
        targets: &[TargetSpec],
        repairs: &[TargetSpec],
    ) -> Result<Plan, SolveError> {
        let pg_targets: Vec<(PortagePackage, PortageVersionSet)> = targets
            .iter()
            .flat_map(|spec| self.to_portage_targets(spec))
            .collect();
        let pg_repairs: Vec<(PortagePackage, PortageVersionSet)> = repairs
            .iter()
            .flat_map(|spec| self.to_portage_targets(spec))
            .collect();

        // UFCS to disambiguate from the provider method of the same name.
        let solution =
            PortageDependencyProvider::resolve_with_repairs(self, pg_targets, pg_repairs)
                .map_err(map_error)?;

        // Advisory violations: blockers + repo constraints (USE-dep surfacing is
        // the consumer's separate autounmask path, not a violation here).
        let mut violations: Vec<Violation> = self
            .check_blockers(&solution)
            .into_iter()
            .chain(self.check_branch_blockers(&solution))
            .map(map_violation)
            .collect();
        violations.extend(
            self.check_repo_constraints(&solution)
                .into_iter()
                .map(map_violation),
        );

        let entries: Vec<(SelectedPackage, SelectionFacts)> = solution
            .iter()
            .filter_map(|(p, v)| {
                let package = to_selected(p, v)?;
                let facts = SelectionFacts {
                    needs_unmask: self.selection_needs_unmask(p, v),
                    live: self.selection_is_live(p, v),
                    installed_only: self.selection_is_installed_only(p, v),
                };
                Some((package, facts))
            })
            .collect();
        let selected: Vec<SelectedPackage> = entries.iter().map(|(p, _)| p.clone()).collect();
        let graph: Vec<DepEdge> = self
            .dependency_graph(&solution)
            .iter()
            .filter_map(map_dep_edge)
            .collect();
        let ordered = install_order(&selected, &graph);
        Ok(Plan {
            selected: entries
                .into_iter()
                .map(|(package, facts)| Selection { package, facts })
                .collect(),
            graph,
            install_order: ordered.order,
            dropped_deps: self
                .dropped_deps()
                .iter()
                .filter(|d| !d.package.is_virtual())
                .map(|d| {
                    let mut alternatives: Vec<_> = d
                        .alternatives
                        .iter()
                        .filter(|p| !p.is_virtual())
                        .map(|p| *p.cpn())
                        .collect();
                    alternatives.sort_by_key(|c| c.to_string());
                    alternatives.dedup();
                    DroppedDep {
                        cpn: *d.package.cpn(),
                        alternatives,
                    }
                })
                .collect(),
            ceded_flags: self
                .solved_use_decisions()
                .into_iter()
                .map(|c| CededFlag {
                    cpn: c.cpn,
                    flag: c.flag,
                    value: c.value,
                    flipped: c.flipped,
                })
                .collect(),
            use_flag_requirements: self
                .use_flag_requirements()
                .iter()
                .filter(|r| !r.package.is_virtual())
                .map(|r| UseFlagRequirement {
                    cpn: *r.package.cpn(),
                    version: r.version.clone(),
                    upgrade_to: r.upgrade_to.clone(),
                    required_enabled: r.required_enabled.clone(),
                    required_disabled: r.required_disabled.clone(),
                    required_by: r.required_by.clone(),
                })
                .collect(),
            violations,
            slot_operator_bindings: self.slot_operator_bindings(&solution),
            cycle_splits: ordered.cycle_splits,
        })
    }
}

/// A PubGrub package identity from a CPN + optional slot
///
/// Targets/installs fed through the trait are always native (target-root);
/// cross host/sysroot sets are added via the bridge's own concrete methods,
/// not the trait.
fn to_portage_package(
    cpn: portage_atom::Cpn,
    slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
) -> PortagePackage {
    match slot {
        Some(slot) => PortagePackage::slotted(cpn, slot),
        None => PortagePackage::unslotted(cpn),
    }
}

impl PortageDependencyProvider {
    /// Expand a solver [`TargetSpec`] into the PubGrub `(package, version-set)`
    /// targets to feed `resolve_targets`
    ///
    /// A slot-pinned spec maps to that one slotted node; a slotless spec
    /// expands to every real slot node the provider holds for the CPN,
    /// since the solver keys nodes by `(cpn, slot)` and has no slotless
    /// "any slot" node. Consumers that need a single slot pin it in the
    /// `TargetSpec` (keyword/mask-aware selection).
    fn to_portage_targets(&self, spec: &TargetSpec) -> Vec<(PortagePackage, PortageVersionSet)> {
        let vs = match (spec.op, &spec.version) {
            (Some(op), Some(v)) => {
                PortageVersionSet::from_operator_among(op, spec.glob, v.clone(), || {
                    let nodes = self.packages_for_cpn(&spec.cpn);
                    nodes
                        .iter()
                        .flat_map(|p| self.versions_for_pkg(p))
                        .collect::<Vec<_>>()
                })
            }
            _ => PortageVersionSet::any(),
        };
        match spec.slot {
            Some(slot) => vec![(PortagePackage::slotted(spec.cpn, slot), vs)],
            None => {
                let nodes = self.packages_for_cpn(&spec.cpn);
                if nodes.is_empty() {
                    // No node for the CPN: hand the solver an unslotted target so
                    // it reports the absence (NoVersions) rather than silently
                    // dropping the request.
                    vec![(PortagePackage::unslotted(spec.cpn), vs)]
                } else {
                    nodes.into_iter().map(|n| (n, vs.clone())).collect()
                }
            }
        }
    }
}

/// Map a PubGrub solution entry to a [`SelectedPackage`], dropping the
/// solver-internal virtual nodes
///
/// `merge_root` is a shared vocabulary type (no mapping).
///
/// Deliberately does **not** stamp a `BuildClass`: the `cross-<tuple>/`
/// host-vs-target split is declared by `CrossTarget::packages()` in
/// `portage-cli`, above this crate, so a stamp made here could only guess.
/// `PlannedMerge` carries the one authoritative stamp instead.
fn to_selected(pkg: &PortagePackage, ver: &portage_atom::Version) -> Option<SelectedPackage> {
    if pkg.is_virtual() {
        return None;
    }
    Some(SelectedPackage {
        cpn: *pkg.cpn(),
        version: ver.clone(),
        slot: pkg.slot(),
        merge_root: pkg.merge_root(),
    })
}

/// Translate a PubGrub `DepEdge` (keyed on `(PortagePackage, Version)`) into
/// the plain form keyed on [`SelectedPackage`]
///
/// `None` if either endpoint is a virtual node (defensive: graph edges are
/// real-only).
fn map_dep_edge(edge: &PgDepEdge) -> Option<DepEdge> {
    Some(DepEdge {
        from: to_selected(&edge.from.0, &edge.from.1)?,
        to: to_selected(&edge.to.0, &edge.to.1)?,
        class: edge.class,
        via_use_flag: edge.via_use_flag,
    })
}

fn map_installed_policy(policy: portage_solver::InstalledPolicy) -> InstalledPolicy {
    match policy {
        portage_solver::InstalledPolicy::Favor => InstalledPolicy::Favor,
        portage_solver::InstalledPolicy::Lock => InstalledPolicy::Lock,
        portage_solver::InstalledPolicy::Rebuild => InstalledPolicy::Rebuild,
    }
}

/// Map a PubGrub advisory [`PgError`] into the solver-agnostic [`Violation`]
fn map_violation(error: PgError) -> Violation {
    match error {
        PgError::BlockerConflict {
            pkg,
            blocker,
            strength,
        } => Violation::Blocker {
            pkg,
            blocker,
            strength,
        },
        PgError::UseDepConflict(a, b) => Violation::UseDep(a, b),
        PgError::RepoConstraintConflict(a, b) => Violation::Repo(a, b),
    }
}

fn map_error(error: PubGrubError<PortageDependencyProvider>) -> SolveError {
    match error {
        PubGrubError::NoSolution(tree) => SolveError::NoSolution(crate::format_no_solution(tree)),
        other => SolveError::Provider(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InMemoryRepository, PackageDeps};
    use portage_atom::interner::Interned;
    use portage_atom::{Cpn, Cpv, DepEntry};

    fn deps(depend: &str, rdepend: &str) -> PackageDeps {
        PackageDeps {
            depend: (DepEntry::parse(depend).unwrap()).into(),
            rdepend: (DepEntry::parse(rdepend).unwrap()).into(),
            bdepend: (vec![]).into(),
            pdepend: (vec![]).into(),
            idepend: (vec![]).into(),
        }
    }

    // Drive a resolve entirely through the `portage_solver::Solver` trait and
    // confirm the owned `Plan` is correct: both packages selected, the dep
    // before its dependent in install order — proving the boundary translation
    // (TargetSpec → pubgrub, solution → SelectedPackage) round-trips.
    #[test]
    fn solver_trait_round_trips_a_simple_plan() {
        let slot0 = Some(Interned::intern("0"));
        let mut repo = InMemoryRepository::new();
        repo.add_version(
            Cpv::parse("dev-libs/openssl-3.0.0").unwrap(),
            slot0,
            None,
            deps("", ""),
        );
        repo.add_version(
            Cpv::parse("dev-lang/rust-1.75.0").unwrap(),
            slot0,
            None,
            deps(">=dev-libs/openssl-3.0.0", ">=dev-libs/openssl-3.0.0"),
        );
        let mut provider = PortageDependencyProvider::new(repo);

        let target = TargetSpec::any_in(Cpn::parse("dev-lang/rust").unwrap(), None);
        let plan = Solver::resolve_targets(&mut provider, &[target]).unwrap();

        let selected: Vec<&str> = plan
            .selected
            .iter()
            .map(|s| s.package.cpn.package.as_str())
            .collect();
        assert!(selected.contains(&"rust"), "rust selected: {selected:?}");
        assert!(
            selected.contains(&"openssl"),
            "openssl (dep) pulled in: {selected:?}"
        );

        let order: Vec<&str> = plan
            .install_order
            .iter()
            .map(|p| p.cpn.package.as_str())
            .collect();
        let oi = order.iter().position(|n| *n == "openssl");
        let ri = order.iter().position(|n| *n == "rust");
        assert!(
            matches!((oi, ri), (Some(o), Some(r)) if o < r),
            "openssl installs before rust: {order:?}"
        );
    }

    // A blocker inside a `||` branch is reported only when the solver selected
    // that branch: the branch virtual is stripped from the plan, so the gate is
    // read back from the provider's selected virtuals.
    #[test]
    fn solver_trait_reports_blockers_from_the_selected_any_of_branch() {
        let slot0 = Some(Interned::intern("0"));
        let any_of = || {
            DepEntry::AnyOf(vec![
                DepEntry::Atom(portage_atom::Dep::parse("dev-libs/b").unwrap()),
                DepEntry::AllOf(vec![
                    DepEntry::Atom(portage_atom::Dep::parse("dev-libs/d").unwrap()),
                    DepEntry::Atom(portage_atom::Dep::parse("!app-misc/c").unwrap()),
                ]),
            ])
        };
        let repo = |with_b: bool| {
            let mut repo = InMemoryRepository::new();
            if with_b {
                repo.add_version(
                    Cpv::parse("dev-libs/b-1.0").unwrap(),
                    slot0,
                    None,
                    deps("", ""),
                );
            }
            repo.add_version(
                Cpv::parse("dev-libs/d-1.0").unwrap(),
                slot0,
                None,
                deps("", ""),
            );
            repo.add_version(
                Cpv::parse("app-misc/c-1.0").unwrap(),
                slot0,
                None,
                deps("", ""),
            );
            repo.add_version(
                Cpv::parse("app-misc/a-1.0").unwrap(),
                slot0,
                None,
                PackageDeps::new(
                    Vec::<DepEntry>::new(),
                    vec![any_of()],
                    Vec::<DepEntry>::new(),
                    Vec::<DepEntry>::new(),
                    Vec::<DepEntry>::new(),
                ),
            );
            repo
        };
        let targets = [
            TargetSpec::any_in(Cpn::parse("app-misc/a").unwrap(), None),
            TargetSpec::any_in(Cpn::parse("app-misc/c").unwrap(), None),
        ];

        // Both branches available: the first-listed `b` wins, so the `!c`
        // blocker in the other branch is not active.
        let mut provider = PortageDependencyProvider::new(repo(true));
        let plan = Solver::resolve_targets(&mut provider, &targets).unwrap();
        assert!(plan.violations.is_empty(), "{:?}", plan.violations);

        // Only the blocking branch is satisfiable: it is selected and the
        // blocker fires, attributed to the real owner package.
        let mut provider = PortageDependencyProvider::new(repo(false));
        let plan = Solver::resolve_targets(&mut provider, &targets).unwrap();
        assert_eq!(plan.violations.len(), 1, "{:?}", plan.violations);
        match &plan.violations[0] {
            Violation::Blocker { pkg, blocker, .. } => {
                assert_eq!(pkg, "app-misc/a:0-1.0");
                assert_eq!(blocker, "!app-misc/c");
            }
            other => panic!("unexpected violation: {other:?}"),
        }
    }

    // Cross config + resolve driven entirely through the `Solver` trait:
    // `set_cross_active` + `set_root_deps_rdeps` make a target package's
    // build-only `DEPEND` drop from the sysroot plan while its `RDEPEND` stays.
    // Proves the cross knobs are usable via the trait, not just the concrete API.
    #[test]
    fn solver_trait_cross_rdeps_drops_target_depend() {
        let slot0 = Some(Interned::intern("0"));
        let mut repo = InMemoryRepository::new();
        repo.add_version(
            Cpv::parse("dev-build/buildtool-1.0").unwrap(),
            slot0,
            None,
            deps("", ""),
        );
        repo.add_version(
            Cpv::parse("sys-libs/runlib-1.0").unwrap(),
            slot0,
            None,
            deps("", ""),
        );
        // leaf: DEPEND on the build tool, RDEPEND on the runtime lib.
        repo.add_version(
            Cpv::parse("app-misc/leaf-1.0").unwrap(),
            slot0,
            None,
            deps("dev-build/buildtool", "sys-libs/runlib"),
        );
        let mut provider = PortageDependencyProvider::new(repo);
        Solver::set_cross_active(&mut provider, true);
        provider.set_is_cross_arch(true);
        Solver::set_root_deps_rdeps(&mut provider, true);

        let target = TargetSpec::any_in(Cpn::parse("app-misc/leaf").unwrap(), None);
        let plan = Solver::resolve_targets(&mut provider, &[target]).unwrap();

        let selected: Vec<&str> = plan
            .selected
            .iter()
            .map(|s| s.package.cpn.package.as_str())
            .collect();
        assert!(selected.contains(&"leaf"), "leaf resolves: {selected:?}");
        assert!(
            selected.contains(&"runlib"),
            "rdeps keeps RDEPEND: {selected:?}"
        );
        assert!(
            !selected.contains(&"buildtool"),
            "rdeps drops target DEPEND: {selected:?}"
        );
    }
}
