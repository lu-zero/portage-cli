//! One solve-and-plan round of [`super::depgraph`].

mod plan;
mod solve;

use gentoo_core::UseToken;
use std::collections::HashSet;
use std::sync::Arc;

use portage_atom::{Cpn, Cpv, Dep, Version};
use portage_atom_pubgrub::{
    BlockerHit, CededFlag, DepEdge, DroppedDep, Error as PgError, HeldBackTarget, MergeRoot,
    PortageDependencyProvider, PortagePackage, PortageVersionSet, SlotMap, UseFlagRequirement,
};
use portage_resolve::{conflicts, installed, repo, root_aware};

use super::ResolveMetrics;
use super::provider_cache::{ProviderCache, ProviderKey};

/// Inputs shared by every solve round of one [`super::depgraph`] call.
///
/// One bool per resolve flag, so a round reads the same names the caller bound.
#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub(super) struct RoundCtx<'a> {
    pub(super) data: &'a repo::RepoData,
    pub(super) accept_keywords: &'a repo::AcceptKeywords,
    pub(super) package_mask: &'a repo::PolicyMaskList,
    pub(super) package_unmask: &'a repo::PolicyMaskList,
    pub(super) accept_licenses: &'a repo::AcceptLicenses,
    pub(super) accept_properties: &'a repo::AcceptProperties,
    pub(super) accept_restrict: &'a repo::AcceptRestrict,
    pub(super) defaults: &'a portage_atom_pubgrub::UseLayer,
    pub(super) conf: &'a portage_atom_pubgrub::UseLayer,
    pub(super) env_use: &'a portage_atom_pubgrub::UseLayer,
    pub(super) profile_package_use: &'a [portage_atom_pubgrub::ProfileUseNode],
    pub(super) force_mask: &'a portage_resolve::force_mask::ForceMask,
    pub(super) policy_facts: &'a repo::PolicyFactsCache,
    pub(super) solver_installed_cpvs: &'a HashSet<Cpv>,
    pub(super) rebuilding_installed_cpvs: &'a HashSet<Cpv>,
    pub(super) slot_map: &'a SlotMap,
    pub(super) widened_slot_map: &'a Option<SlotMap>,
    pub(super) target_policy: &'a repo::ResolvePolicy<'a>,
    pub(super) package_use: &'a Vec<(Dep, Vec<UseToken>)>,
    pub(super) target_installed: &'a [installed::VdbEntry],
    pub(super) installed_blockers: &'a [Vec<Dep>],
    pub(super) host_installed: &'a [installed::HostInstalledEntry],
    pub(super) provided: &'a [Cpv],
    pub(super) provided_avail: &'a [(Cpv, Option<String>)],
    pub(super) root_pkgs: &'a [PortagePackage],
    pub(super) root_cpns: &'a HashSet<Cpn>,
    pub(super) root_use_deps: &'a [super::RootUseDeps],
    pub(super) exclude_atoms: &'a [Dep],
    pub(super) resume_completed: &'a HashSet<(MergeRoot, Cpv)>,
    pub(super) pending_rebuilds: &'a HashSet<PortagePackage>,
    pub(super) cross: &'a root_aware::CrossContext,
    pub(super) roots: &'a portage_resolve::Roots,
    pub(super) broot_snapshot: &'a installed::BrootSnapshot,
    pub(super) vdb_snapshots: &'a Arc<installed::VdbSnapshotCache>,
    pub(super) host_installed_cpvs: &'a HashSet<Cpv>,
    pub(super) base_installed_cpvs: &'a HashSet<Cpv>,
    pub(super) target_installed_cpvs: &'a HashSet<Cpv>,
    pub(super) provided_cpvs: &'a HashSet<Cpv>,
    pub(super) emptytree_native: bool,
    pub(super) solve_with_bdeps: bool,
    pub(super) empty: bool,
    pub(super) selective: bool,
    pub(super) update: bool,
    pub(super) deep: bool,
    pub(super) nodeps: bool,
    pub(super) resolver: crate::cli::Resolver,
    pub(super) root_deps_rdeps: bool,
    pub(super) onlydeps: bool,
    pub(super) autosolve_use: bool,
    pub(super) cycle_split: bool,
    pub(super) host_config_stage: bool,
    pub(super) autounmask_widen: bool,
    pub(super) use_reinstall_mode: Option<portage_resolve::use_reinstall::UseReinstallMode>,
    pub(super) providers: &'a ProviderCache,
}

/// A round's settled solve, in the backend's own terms.
pub(super) enum Settled {
    /// PubGrub's provider and the solution it produced
    Pubgrub {
        provider: Box<PortageDependencyProvider>,
        solution: Solution,
    },
    /// The resolvo bridge's owned plan
    #[cfg(feature = "resolvo")]
    Resolvo(portage_solver::Plan),
}

/// A PubGrub solution: selected packages and their versions
pub(super) type Solution = pubgrub::SelectedDependencies<PortagePackage, Version>;

impl Settled {
    /// The selected real packages and versions.
    pub(super) fn selected(&self) -> Vec<(PortagePackage, Version)> {
        match self {
            Self::Pubgrub { solution, .. } => solution
                .iter()
                .map(|(pkg, ver)| (pkg.clone(), ver.clone()))
                .collect(),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan
                .selected
                .iter()
                .map(|s| (to_pg(&s.package), s.package.version.clone()))
                .collect(),
        }
    }

    /// USE-flag requirements in PubGrub's concrete shape.
    pub(super) fn use_flag_requirements(&self) -> Vec<UseFlagRequirement> {
        match self {
            Self::Pubgrub { provider, .. } => provider.use_flag_requirements().to_vec(),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan.use_flag_requirements.iter().map(to_pg_req).collect(),
        }
    }

    /// Every dropped dependency, before the `||`-sibling filter.
    pub(super) fn dropped_deps(&self) -> Vec<DroppedDep> {
        match self {
            Self::Pubgrub { provider, .. } => provider.dropped_deps().to_vec(),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan.dropped_deps.iter().map(to_pg_dropped).collect(),
        }
    }

    /// Dropped dependencies of selected versions, `||`-sibling filter applied.
    pub(super) fn dropped_deps_of(&self) -> Vec<DroppedDep> {
        match self {
            Self::Pubgrub { provider, solution } => {
                provider.dropped_deps_of(solution).cloned().collect()
            }
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan.dropped_deps.iter().map(to_pg_dropped).collect(),
        }
    }

    /// Structured blocker hits in PubGrub's concrete shape.
    pub(super) fn blockers(&self) -> Vec<BlockerHit> {
        match self {
            Self::Pubgrub { provider, solution } => provider.check_blockers_detailed(solution),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan
                .violations
                .iter()
                .filter_map(|v| match v {
                    portage_solver::Violation::Blocker(hit) => Some(to_pg_blocker(hit)),
                    _ => None,
                })
                .collect(),
        }
    }

    /// `::repo` constraint violations; resolvo models repo as hard, so it has none to report.
    pub(super) fn repo_violations(&self) -> Vec<PgError> {
        match self {
            Self::Pubgrub { provider, solution } => provider.check_repo_constraints(solution),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(_) => Vec::new(),
        }
    }

    /// Held-back root targets in PubGrub's concrete shape.
    pub(super) fn held_back(&self) -> Vec<HeldBackTarget> {
        match self {
            Self::Pubgrub { provider, solution } => provider.check_held_back_targets(solution),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan
                .violations
                .iter()
                .filter_map(|v| match v {
                    portage_solver::Violation::HeldBack(h) => Some(HeldBackTarget {
                        package: to_pg(&h.package),
                        selected: h.selected.clone(),
                        newest: h.newest.clone(),
                        blocked_by: h
                            .blocked_by
                            .as_ref()
                            .map(|(pkg, ver)| (to_pg(pkg), ver.clone())),
                    }),
                    _ => None,
                })
                .collect(),
        }
    }

    /// Whether `pkg-ver` is an installed-only selection.
    pub(super) fn selection_is_installed_only(&self, pkg: &PortagePackage, ver: &Version) -> bool {
        match self {
            Self::Pubgrub { provider, .. } => provider.selection_is_installed_only(pkg, ver),
            #[cfg(feature = "resolvo")]
            Self::Resolvo(plan) => plan
                .selected
                .iter()
                .find(|s| to_pg(&s.package) == *pkg && s.package.version == *ver)
                .is_some_and(|s| s.facts.installed_only),
        }
    }
}

/// A shared selected package as PubGrub's concrete package node.
#[cfg(feature = "resolvo")]
fn to_pg(pkg: &portage_solver::SelectedPackage) -> PortagePackage {
    match pkg.slot {
        Some(slot) => PortagePackage::slotted_at(pkg.cpn, slot, pkg.merge_root),
        None => PortagePackage::unslotted_at(pkg.cpn, pkg.merge_root),
    }
}

/// A shared USE-flag requirement in PubGrub's concrete shape.
#[cfg(feature = "resolvo")]
fn to_pg_req(r: &portage_solver::UseFlagRequirement) -> UseFlagRequirement {
    UseFlagRequirement {
        package: match r.slot {
            Some(slot) => PortagePackage::slotted(r.cpn, slot),
            None => PortagePackage::unslotted(r.cpn),
        },
        version: r.version.clone(),
        upgrade_to: r.upgrade_to.clone(),
        required_enabled: r.required_enabled.clone(),
        required_disabled: r.required_disabled.clone(),
        required_by: r.required_by.clone(),
        demands: r
            .demands
            .iter()
            .map(|d| portage_atom_pubgrub::UseDemand {
                flag: d.flag,
                enable: d.enable,
                parent: to_pg(&d.parent),
                parent_version: d.parent.version.clone(),
                kind: d.kind,
            })
            .collect(),
    }
}

/// A shared dependency edge as PubGrub's concrete edge.
#[cfg(feature = "resolvo")]
fn to_pg_edge(edge: &portage_solver::DepEdge) -> DepEdge {
    DepEdge {
        from: (to_pg(&edge.from), edge.from.version.clone()),
        to: (to_pg(&edge.to), edge.to.version.clone()),
        class: edge.class,
        via_use_flag: edge.via_use_flag,
    }
}

/// A shared cycle split as PubGrub's concrete cycle split.
#[cfg(feature = "resolvo")]
fn to_pg_cycle_split(split: &portage_solver::CycleSplit) -> portage_atom_pubgrub::CycleSplit {
    portage_atom_pubgrub::CycleSplit {
        broken: to_pg_edge(&split.broken),
        candidates: split
            .candidates
            .iter()
            .map(|c| portage_atom_pubgrub::SplitCandidate {
                package: (to_pg(&c.package), c.package.version.clone()),
                flag: c.flag,
                build_time: c.build_time,
            })
            .collect(),
    }
}

/// A shared dropped dep as PubGrub's concrete dropped dep.
#[cfg(feature = "resolvo")]
fn to_pg_dropped(dep: &portage_solver::DroppedDep) -> DroppedDep {
    DroppedDep {
        package: match dep.slot {
            Some(slot) => PortagePackage::slotted(dep.cpn, slot),
            None => PortagePackage::unslotted(dep.cpn),
        },
        version_set: PortageVersionSet::from(dep.version_set.clone()),
        alternatives: dep
            .alternatives
            .iter()
            .map(|cpn| PortagePackage::unslotted(*cpn))
            .collect(),
    }
}

/// A shared blocker hit as PubGrub's concrete blocker hit.
#[cfg(feature = "resolvo")]
fn to_pg_blocker(hit: &portage_solver::BlockerHit) -> BlockerHit {
    BlockerHit {
        owner: to_pg(&hit.owner),
        owner_version: hit.owner.version.clone(),
        owner_installed: hit.owner_installed,
        atom: hit.atom.clone(),
        victims: hit
            .victims
            .iter()
            .map(|v| portage_atom_pubgrub::BlockerVictim {
                package: to_pg(&v.package),
                version: v.package.version.clone(),
                retained_installed: v.retained_installed,
            })
            .collect(),
    }
}

/// One solve round's settled solve and filtered install order.
///
/// The `--complete-graph` repair loop re-runs this and keeps the last good
/// attempt. Nothing is printed until the caller settles on a round.
pub(super) struct RoundOutcome {
    pub(super) settled: Settled,
    /// Key of the cached PubGrub provider; `None` on the resolvo path, which keeps none
    pub(super) provider_key: Option<ProviderKey>,
    pub(super) order: Vec<(PortagePackage, Version)>,
    pub(super) edges: Vec<DepEdge>,
    // `--jobs N` blocker-only edges from `root_closure`'s synthetic
    // entries — kept separate from `edges` (which also feeds
    // `--tree`/`--json` display) since these aren't real PMS dependency
    // relationships, only scheduler ordering.
    pub(super) closure_blockers: Vec<(PortagePackage, PortagePackage)>,
    pub(super) package_use: Vec<(Dep, Vec<UseToken>)>,
    pub(super) applied_reqs: Vec<UseFlagRequirement>,
    pub(super) matched_flags: Vec<super::package_use::MatchedFlag>,
    pub(super) use_conflicts: Vec<super::package_use::UseConflict>,
    pub(super) ceded: Vec<CededFlag>,
    pub(super) autounmask_candidates: Vec<repo::AutounmaskCandidate>,
    /// Phase-2 widened selections (chosen versions outside acceptance);
    /// merged after the dropped-dep post-filter, which would otherwise
    /// discard them by construction.
    pub(super) widened_autounmask_candidates: Vec<repo::AutounmaskCandidate>,
    pub(super) slot_op_cpns: HashSet<Cpn>,
    pub(super) dep_conflicts: Vec<conflicts::Conflict>,
    // Target-routed merge plan entries, kept alongside `dep_conflicts` for
    // the blocker classifier (`conflicts::classify_blockers`), which needs
    // the same "what's proposed" view to simulate an auto-unmerge.
    pub(super) proposed: Vec<conflicts::ProposedPkg>,
    pub(super) exclude_omitted: usize,
    pub(super) resume_omitted: usize,
    /// The packages `order` lists twice: first built with their flags off, then again with them on
    pub(super) split_builds: Vec<portage_atom_pubgrub::SplitBuild>,
    pub(super) round_metrics: ResolveMetrics,
}

impl RoundCtx<'_> {
    /// A repository view under this round's policy and `package_use`
    fn adapter<'b>(
        &'b self,
        package_use: &'b [(Dep, Vec<UseToken>)],
        autosolve_use: bool,
        widened: bool,
    ) -> repo::Adapter<'b> {
        repo::Adapter {
            data: self.data,
            accept_keywords: self.accept_keywords,
            package_mask: self.package_mask,
            package_unmask: self.package_unmask,
            accept_licenses: self.accept_licenses,
            accept_properties: self.accept_properties,
            accept_restrict: self.accept_restrict,
            defaults: self.defaults,
            conf: self.conf,
            env_use: self.env_use,
            package_use,
            profile_package_use: self.profile_package_use,
            force_mask: self.force_mask,
            facts: Some(self.policy_facts.generation_for(package_use)),
            installed_cpvs: self.solver_installed_cpvs,
            rebuilding_cpvs: self.rebuilding_installed_cpvs,
            autosolve_use,
            autounmask_widen: widened,
        }
    }
}

/// Solve `targets`, plus the installed packages in `repairs` the plan must keep satisfied,
/// and return this round's merge plan
pub(super) fn solve_round(
    ctx: &RoundCtx<'_>,
    targets: Vec<(PortagePackage, PortageVersionSet)>,
    repairs: &[(PortagePackage, PortageVersionSet)],
) -> anyhow::Result<RoundOutcome> {
    match ctx.resolver {
        crate::cli::Resolver::Pubgrub => {
            let solved = ctx.solve(&targets, repairs)?;
            Ok(ctx.shape_plan(&targets, repairs, solved))
        }
        #[cfg(feature = "resolvo")]
        crate::cli::Resolver::Resolvo => {
            let solved = ctx.solve_resolvo(&targets, repairs)?;
            Ok(ctx.shape_plan_resolvo(&targets, repairs, solved))
        }
        #[cfg(not(feature = "resolvo"))]
        crate::cli::Resolver::Resolvo => {
            anyhow::bail!("--resolver=resolvo requires the `resolvo` Cargo feature")
        }
    }
}
