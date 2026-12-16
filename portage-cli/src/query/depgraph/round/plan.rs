//! The plan half of a round: from a solution to the filtered, trimmed and ordered merge list

use gentoo_core::UseToken;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use portage_atom::interner::Interned;
use portage_atom::{Cpn, Cpv, Dep, Version};
use portage_atom_pubgrub::{
    CededFlag, CycleSplit, DepEdge, GraphStats, InstallOrderResult, InstalledPolicy, MergeRoot,
    PortagePackage, PortageVersionSet, SplitBuild, SplitCandidate, SplitOrder,
};
use portage_resolve::{bdepend_trim, cycle_split, depend_trim, repo, root_closure, subslot};

use super::solve::Solved;
use super::{RoundCtx, RoundOutcome, Settled};
#[cfg(feature = "resolvo")]
use crate::query::depgraph::unmask_candidates_for;
use crate::query::depgraph::{
    ResolveMetrics, apply_order_filters, best_rebuild_version, installed_as_solved,
    target_conflicts, widened_autounmask_candidates,
};

type Order = Vec<(PortagePackage, Version)>;
type Targets = [(PortagePackage, PortageVersionSet)];

impl RoundCtx<'_> {
    /// Turn a round's solve into its merge plan
    pub(super) fn shape_plan(
        &self,
        targets: &Targets,
        repairs: &Targets,
        solved: Solved,
    ) -> RoundOutcome {
        let Solved {
            key,
            provider,
            solution,
            package_use,
            applied_reqs,
            matched_flags,
            use_conflicts,
            widened,
        } = solved;
        let mut metrics = ResolveMetrics::default();

        let ceded = provider.solved_use_decisions();
        let selected: Vec<(PortagePackage, Version)> = solution
            .iter()
            .map(|(pkg, ver)| (pkg.clone(), ver.clone()))
            .collect();
        let package_use = fold_ceded_use(package_use, &ceded, &selected);
        let adapter = self.adapter(&package_use, false, false);
        let policy = adapter.policy();

        let autounmask_candidates =
            repo::find_autounmask_candidates(self.data, provider.dropped_deps(), &policy);
        let widened_candidates = widened_autounmask_candidates(
            widened,
            &solution,
            &provider,
            self.data,
            &policy,
            &autounmask_candidates,
        );
        let reinstalls: Vec<super::super::Reinstall> = provider
            .reinstall_deps()
            .iter()
            .map(|r| (r.package.clone(), r.version.clone(), r.upgrade_to.clone()))
            .collect();
        let (reinstall_cpns, upgrades) = rebuild_sets(&reinstalls);

        let install_order_start = Instant::now();
        let mut ordered = provider.install_order_with_stats(&solution);
        let split = if self.cycle_split {
            let splittable = Splittable {
                order: &ordered.order,
                split: |builds: &[SplitBuild]| ordered.split(builds),
            };
            self.split_cycle(&splittable, ordered.cycle_splits(), &policy, &ceded)
        } else {
            None
        };
        if let Some((split, _)) = &split {
            ordered.order = split.order.clone();
        }
        let InstallOrderResult {
            order: graph_order,
            edges,
            stats,
        } = ordered;
        // Every selected real package, `virtual/*` included: the trims need the RDEPEND of
        // packages the display then drops as already installed.
        let full_order: Order = graph_order
            .into_iter()
            .filter(|(pkg, _)| !pkg.is_virtual())
            .collect();
        metrics.record("install_order", install_order_start.elapsed());
        metrics.record("dependency_graph", stats.graph_build_time);

        let order = self.needing_merge(
            &full_order,
            |pkg| {
                provider
                    .installed_policy(pkg)
                    .is_some_and(|p| matches!(p, InstalledPolicy::Rebuild))
            },
            &reinstall_cpns,
            &upgrades,
        );
        let (order, exclude_omitted, resume_omitted) = apply_order_filters(
            order,
            &reinstalls,
            self.exclude_atoms,
            self.resume_completed,
            self.host_config_stage && self.cross.is_cross_arch(),
        );
        let solve_cpns: HashSet<Cpn> = self
            .root_cpns
            .iter()
            .copied()
            .chain(targets.iter().chain(repairs).map(|(pkg, _)| *pkg.cpn()))
            .collect();
        let trim_ctx = bdepend_trim::TrimCtx {
            broot_snapshot: self.broot_snapshot,
            data: self.data,
            policy,
            root_cpns: &solve_cpns,
            reinstall_cpns: &reinstall_cpns,
        };
        let order = self.trim(order, &full_order, &trim_ctx, &mut metrics);

        // Solver-internal nodes leave the edges; `virtual/*` packages are real and keep theirs.
        let edges: Vec<DepEdge> = edges
            .into_iter()
            .filter(|e| !e.from.0.is_virtual() && !e.to.0.is_virtual())
            .collect();
        record_graph_stats(&mut metrics, &stats, edges.len());

        let mut order = self.targets_last(order, &edges);
        if self.onlydeps {
            order.retain(|(pkg, _)| !self.root_cpns.contains(pkg.cpn()));
        }
        let slot_op_cpns = self.slot_operator_rebuilds(&mut order);
        let (order, closure_blockers) = self.root_closures(order, &adapter);
        let split_builds: Vec<SplitBuild> = split.map_or_else(Vec::new, |(_, accepted)| {
            accepted
                .into_iter()
                .filter(|b| survived(&order, b))
                .collect()
        });

        // Decided before anything is printed, so the repair loop can run another round.
        let (proposed, dep_conflicts) = target_conflicts(
            &order,
            &installed_as_solved(
                self.target_installed,
                |pkg, ver| provider.offers(pkg, ver),
                self.data,
            ),
            self.data,
        );

        RoundOutcome {
            settled: Settled::Pubgrub {
                provider: Box::new(provider),
                solution,
            },
            provider_key: Some(key),
            order,
            edges,
            closure_blockers,
            package_use,
            applied_reqs,
            matched_flags,
            use_conflicts,
            ceded,
            autounmask_candidates,
            widened_autounmask_candidates: widened_candidates,
            slot_op_cpns,
            dep_conflicts,
            proposed,
            exclude_omitted,
            resume_omitted,
            split_builds,
            round_metrics: metrics,
        }
    }

    /// Split candidates of `cycles`, best first, while each one opens another cycle no order satisfies
    fn split_cycle<F: Fn(&[SplitBuild]) -> Option<SplitOrder>>(
        &self,
        splittable: &Splittable<'_, F>,
        mut cycles: Vec<CycleSplit>,
        policy: &repo::ResolvePolicy<'_>,
        ceded: &[CededFlag],
    ) -> Option<(SplitOrder, Vec<SplitBuild>)> {
        const MAX_CYCLE_SPLITS: usize = 8;
        let mut accepted: Vec<SplitBuild> = Vec::new();
        let mut split = None;
        while accepted.len() < MAX_CYCLE_SPLITS {
            let mut tried: Vec<&SplitCandidate> = Vec::new();
            let next = cycles
                .iter()
                .flat_map(|s| &s.candidates)
                .find_map(|candidate| {
                    let split_already = accepted.iter().any(|a| {
                        a.package == candidate.package && a.flags.contains(&candidate.flag)
                    });
                    // A pending rebuild's flags-off build is what is installed: the cycle is already open.
                    let built_already = self.pending_rebuilds.contains(&candidate.package.0);
                    if tried.contains(&candidate) || split_already || built_already {
                        return None;
                    }
                    tried.push(candidate);
                    let (pkg, ver) = &candidate.package;
                    match self.try_split(
                        splittable,
                        policy,
                        ceded,
                        &accepted,
                        candidate,
                        cycles.len(),
                    ) {
                        Ok((with, split)) => {
                            let build = with.iter().find(|b| b.package == candidate.package)?;
                            let flags: Vec<String> =
                                build.flags.iter().map(|f| format!("-{f}")).collect();
                            tracing::info!(
                                "splitting {pkg}-{ver}: built with {} first",
                                flags.join(" ")
                            );
                            Some((with, split))
                        }
                        Err(why) => {
                            tracing::info!(
                                "not splitting {pkg}-{ver} on {}: {why}",
                                candidate.flag
                            );
                            None
                        }
                    }
                });
            let Some((with, next)) = next else {
                break;
            };
            accepted = with;
            cycles = next.remaining.clone();
            split = Some(next);
        }
        if !cycles.is_empty() {
            tracing::info!("{} dependency cycle edge(s) left unsplit", cycles.len());
        }
        split.map(|split| (split, accepted))
    }

    /// The order split on `accepted` plus `candidate`, if that passes and the cycle count drops below `cycles`
    ///
    /// A candidate on an already split package adds its flags to that package's first build.
    fn try_split<F: Fn(&[SplitBuild]) -> Option<SplitOrder>>(
        &self,
        splittable: &Splittable<'_, F>,
        policy: &repo::ResolvePolicy<'_>,
        ceded: &[CededFlag],
        accepted: &[SplitBuild],
        candidate: &SplitCandidate,
        cycles: usize,
    ) -> Result<(Vec<SplitBuild>, SplitOrder), String> {
        let build = cycle_split::check(self.data, splittable.order, policy, ceded, candidate)
            .map_err(|r| format!("{r:?}"))?;
        let mut with = accepted.to_vec();
        match with.iter_mut().find(|b| b.package == build.package) {
            Some(same) => {
                for f in build.flags {
                    if !same.flags.contains(&f) {
                        same.flags.push(f);
                    }
                }
            }
            None => with.push(build),
        }
        let split = (splittable.split)(&with).ok_or("no flag-gated edge")?;
        if split.remaining.len() >= cycles {
            return Err("the cycle stays".to_string());
        }
        // Re-ordering moves every rebuild, so each earlier split is checked again.
        for (build, &rebuild) in with.iter().zip(&split.rebuilds) {
            cycle_split::check_order(self.data, &split, rebuild, build)
                .map_err(|r| format!("{r:?}"))?;
        }
        Ok((with, split))
    }

    /// The selected packages that need merging, at their upgrade version when one was recorded
    ///
    /// Already installed means installed on that package's own merge root. Same-version USE
    /// rebuilds stay, and so do root targets (emerge reinstalls them as `[R]`) unless selective.
    fn needing_merge(
        &self,
        full_order: &[(PortagePackage, Version)],
        is_rebuild: impl Fn(&PortagePackage) -> bool,
        reinstall_cpns: &HashSet<Cpn>,
        upgrades: &HashMap<Cpn, Version>,
    ) -> Order {
        full_order
            .iter()
            .filter(|(pkg, ver)| {
                let cpv = Cpv::new(*pkg.cpn(), ver.clone());
                let already_installed = match pkg.merge_root() {
                    MergeRoot::Host => self.host_installed_cpvs.contains(&cpv),
                    MergeRoot::Base => self.base_installed_cpvs.contains(&cpv),
                    MergeRoot::Target => {
                        self.target_installed_cpvs.contains(&cpv)
                            || self.provided_cpvs.contains(&cpv)
                    }
                };
                let use_rebuild = is_rebuild(pkg);
                // A target matches by slot: a sibling slot pulled in as a dep is not re-listed.
                let root_target = !self.selective
                    && self
                        .root_pkgs
                        .iter()
                        .any(|r| r.cpn() == pkg.cpn() && r.slot() == pkg.slot());
                !already_installed
                    || reinstall_cpns.contains(pkg.cpn())
                    || use_rebuild
                    || root_target
                    || self.emptytree_native
            })
            .map(|(pkg, ver)| {
                let ver = upgrades
                    .get(pkg.cpn())
                    .cloned()
                    .unwrap_or_else(|| ver.clone());
                (pkg.clone(), ver)
            })
            .collect()
    }

    /// Drop DEPEND the build sysroot already satisfies, and BDEPEND the build host does
    fn trim(
        &self,
        mut order: Order,
        full_order: &[(PortagePackage, Version)],
        trim_ctx: &bdepend_trim::TrimCtx<'_>,
        metrics: &mut ResolveMetrics,
    ) -> Order {
        if self.host_config_stage {
            // With no distinct build sysroot (`--root`, where SYSROOT is ROOT) this trims nothing.
            let before = order.len();
            let start = Instant::now();
            order = depend_trim::trim_sysroot_satisfied_depend_with_cache(
                order,
                self.roots
                    .build_sysroot()
                    .or(Some(self.cross.target.as_path())),
                self.cross.target.as_path(),
                trim_ctx,
                self.vdb_snapshots,
            );
            metrics.depend_trimmed += before.saturating_sub(order.len());
            metrics.record("depend_trim", start.elapsed());
        }
        // A deep `-u`/`-N`/`-U` walks build tools on purpose, and `--emptytree` lists the whole closure.
        let walks_build_deps = self.deep && (self.update || self.use_reinstall_mode.is_some());
        if !self.emptytree_native && !walks_build_deps {
            let before = order.len();
            let start = Instant::now();
            order = bdepend_trim::trim_within_run_bdepend(order, full_order, true, trim_ctx);
            metrics.bdepend_trimmed += before.saturating_sub(order.len());
            metrics.record("bdepend_trim", start.elapsed());
        }
        order
    }

    /// Move root targets nothing else depends on to the end, as emerge lists them
    fn targets_last(&self, order: Order, edges: &[DepEdge]) -> Order {
        let depended_upon: HashSet<Cpn> = edges.iter().map(|e| *e.to.0.cpn()).collect();
        let (targets, mut rest): (Order, Order) = order.into_iter().partition(|(pkg, _)| {
            self.root_cpns.contains(pkg.cpn()) && !depended_upon.contains(pkg.cpn())
        });
        rest.extend(targets);
        rest
    }

    /// Pull in installed `:=` consumers whose recorded subslot a planned package invalidates
    ///
    /// Each lands right after its trigger, as emerge's `__auto_slot_operator_replace_installed__`
    /// set. Returns both ends, which display the forced-rebuild marker.
    fn slot_operator_rebuilds(&self, order: &mut Order) -> HashSet<Cpn> {
        let mut marked = HashSet::new();
        if self.empty {
            return marked;
        }
        let mut planned_slots: HashMap<Cpn, Vec<(Version, portage_atom::Slot)>> = HashMap::new();
        for (pkg, ver) in order.iter() {
            if let Some(cache) = repo::find_cache(self.data, pkg, ver) {
                planned_slots
                    .entry(*pkg.cpn())
                    .or_default()
                    .push((ver.clone(), cache.metadata.slot));
            }
        }
        let in_plan: HashSet<Cpn> = order.iter().map(|(pkg, _)| *pkg.cpn()).collect();
        for rb in subslot::find_rebuilds(self.target_installed, &planned_slots, &in_plan) {
            let pos = order
                .iter()
                .rposition(|(pkg, _)| rb.triggers.contains(pkg.cpn()))
                .map_or(order.len(), |i| i + 1);
            let pkg = match rb.slot.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => PortagePackage::slotted(rb.cpn, Interned::intern(s)),
                None => PortagePackage::unslotted(rb.cpn),
            };
            let ver = best_rebuild_version(self.data, self.target_policy, &rb, &planned_slots);
            order.insert(pos, (pkg, ver));
            marked.insert(rb.cpn);
            marked.extend(rb.triggers.iter().copied());
        }
        marked
    }

    /// Add the build edges the host lacks (to BROOT) and the toolchain sysroot's DEPEND providers
    ///
    /// Returns the order and the scheduling-only blockers between the added entries.
    fn root_closures(
        &self,
        order: Order,
        adapter: &repo::Adapter<'_>,
    ) -> (Order, Vec<(PortagePackage, PortagePackage)>) {
        let host_plan =
            root_closure::host_with_snapshot(&order, adapter, self.cross, self.broot_snapshot);
        let base_plan = root_closure::base_with_cache(
            &host_plan.order,
            adapter,
            self.roots,
            self.vdb_snapshots,
        );
        let mut blockers = host_plan.blockers;
        blockers.extend(base_plan.blockers);
        (base_plan.order, blockers)
    }
}

#[cfg(feature = "resolvo")]
impl RoundCtx<'_> {
    /// Turn a resolvo plan into the same merge plan a PubGrub round produces.
    pub(super) fn shape_plan_resolvo(
        &self,
        targets: &Targets,
        repairs: &Targets,
        solved: super::solve::SolvedResolvo,
    ) -> RoundOutcome {
        let mut metrics = ResolveMetrics::default();
        let reinstalls: Vec<super::super::Reinstall> = self
            .resolvo_reinstalls(&solved, &solved.use_rebuilds)
            .into_iter()
            .map(|(pkg, r, _)| (pkg, r.version.clone(), r.upgrade_to.clone()))
            .collect();
        let super::solve::SolvedResolvo {
            plan,
            package_use,
            applied_reqs,
            matched_flags,
            use_conflicts,
            use_rebuilds,
            widened: _,
        } = solved;
        let selected: Vec<(PortagePackage, Version)> = plan
            .selected
            .iter()
            .map(|s| (super::to_pg(&s.package), s.package.version.clone()))
            .collect();
        let ceded: Vec<CededFlag> = plan
            .ceded_flags
            .iter()
            .map(|c| CededFlag {
                cpn: c.cpn,
                flag: c.flag,
                value: c.value,
                flipped: c.flipped,
            })
            .collect();
        let package_use = fold_ceded_use(package_use, &ceded, &selected);
        let adapter = self.adapter(&package_use, false, false);
        let policy = adapter.policy();

        let dropped: Vec<portage_atom_pubgrub::DroppedDep> =
            plan.dropped_deps.iter().map(super::to_pg_dropped).collect();
        let autounmask_candidates = repo::find_autounmask_candidates(self.data, &dropped, &policy);
        let widened_candidates = unmask_candidates_for(
            plan.selected
                .iter()
                .filter(|s| s.facts.needs_unmask)
                .map(|s| {
                    (
                        super::to_pg(&s.package),
                        s.package.version.clone(),
                        s.facts.live,
                    )
                })
                .collect(),
            self.data,
            &policy,
            &autounmask_candidates,
        );

        let (reinstall_cpns, upgrades) = rebuild_sets(&reinstalls);

        let policies: HashMap<
            (
                Cpn,
                Option<Interned<portage_atom::interner::DefaultInterner>>,
            ),
            bool,
        > = self
            .target_installed
            .iter()
            .map(|e| {
                let slot = e.slot.filter(|s| !s.is_empty());
                let pkg = match slot {
                    Some(s) => PortagePackage::slotted(e.cpn, s),
                    None => PortagePackage::unslotted(e.cpn),
                };
                let rebuild =
                    self.emptytree_native || self.rebuilt_for_use(e, &pkg, &policy, &use_rebuilds);
                ((e.cpn, slot), rebuild)
            })
            .collect();

        let install_order_start = Instant::now();
        let mut full_order: Order = plan
            .install_order
            .iter()
            .map(|p| (super::to_pg(p), p.version.clone()))
            .collect();
        let edges: Vec<DepEdge> = plan.graph.iter().map(super::to_pg_edge).collect();
        let split = if self.cycle_split {
            let splittable = Splittable {
                order: &full_order,
                split: |builds: &[SplitBuild]| {
                    split_resolvo(&plan.install_order, &plan.graph, &edges, builds)
                },
            };
            let cycles = plan
                .cycle_splits
                .iter()
                .map(super::to_pg_cycle_split)
                .collect();
            self.split_cycle(&splittable, cycles, &policy, &ceded)
        } else {
            None
        };
        if let Some((split, _)) = &split {
            full_order = split.order.clone();
        }
        metrics.record("install_order", install_order_start.elapsed());

        let order = self.needing_merge(
            &full_order,
            |pkg| {
                policies
                    .get(&(*pkg.cpn(), pkg.slot()))
                    .copied()
                    .unwrap_or(false)
            },
            &reinstall_cpns,
            &upgrades,
        );
        let (order, exclude_omitted, resume_omitted) = apply_order_filters(
            order,
            &reinstalls,
            self.exclude_atoms,
            self.resume_completed,
            self.host_config_stage && self.cross.is_cross_arch(),
        );
        let solve_cpns: HashSet<Cpn> = self
            .root_cpns
            .iter()
            .copied()
            .chain(targets.iter().chain(repairs).map(|(pkg, _)| *pkg.cpn()))
            .collect();
        let trim_ctx = bdepend_trim::TrimCtx {
            broot_snapshot: self.broot_snapshot,
            data: self.data,
            policy,
            root_cpns: &solve_cpns,
            reinstall_cpns: &reinstall_cpns,
        };
        let order = self.trim(order, &full_order, &trim_ctx, &mut metrics);
        let mut order = self.targets_last(order, &edges);
        if self.onlydeps {
            order.retain(|(pkg, _)| !self.root_cpns.contains(pkg.cpn()));
        }
        let slot_op_cpns = self.slot_operator_rebuilds(&mut order);
        let (order, closure_blockers) = self.root_closures(order, &adapter);
        let split_builds: Vec<SplitBuild> = split.map_or_else(Vec::new, |(_, accepted)| {
            accepted
                .into_iter()
                .filter(|b| survived(&order, b))
                .collect()
        });
        let (proposed, dep_conflicts) = target_conflicts(
            &order,
            &installed_as_solved(
                self.target_installed,
                |pkg, ver| repo::find_cache(self.data, pkg, ver).is_some(),
                self.data,
            ),
            self.data,
        );

        RoundOutcome {
            settled: super::Settled::Resolvo(plan),
            provider_key: None,
            order,
            edges,
            closure_blockers,
            package_use,
            applied_reqs,
            matched_flags,
            use_conflicts,
            ceded,
            autounmask_candidates,
            widened_autounmask_candidates: widened_candidates,
            slot_op_cpns,
            dep_conflicts,
            proposed,
            exclude_omitted,
            resume_omitted,
            split_builds,
            round_metrics: metrics,
        }
    }
}

/// An install order and how to re-order it with a set of builds split, as [`InstallOrderResult::split`] does
struct Splittable<'a, F> {
    order: &'a [(PortagePackage, Version)],
    split: F,
}

/// `order` re-ordered by the shared install order without `builds`' flag-gated edges, plus a rebuild per build
///
/// `edges` is `graph` converted. Each rebuild goes right after the last package its dropped edges need,
/// as [`InstallOrderResult::split`] places it; `None` when a build has no edge carrying one of its flags.
#[cfg(feature = "resolvo")]
fn split_resolvo(
    order: &[portage_solver::SelectedPackage],
    graph: &[portage_solver::DepEdge],
    edges: &[DepEdge],
    builds: &[SplitBuild],
) -> Option<SplitOrder> {
    use portage_atom_pubgrub::DepClass;

    let gated = |e: &DepEdge| builds.iter().any(|b| b.gates(e));
    let kept: Vec<portage_solver::DepEdge> = graph
        .iter()
        .zip(edges)
        .filter(|(_, e)| !gated(e))
        .map(|(g, _)| g.clone())
        .collect();
    let reordered = portage_solver::install_order(order, &kept);
    let mut split: Order = reordered
        .order
        .iter()
        .map(|p| (super::to_pg(p), p.version.clone()))
        .collect();
    let position = |node: &(PortagePackage, Version)| split.iter().position(|n| n == node);
    let mut inserts: Vec<(usize, usize)> = Vec::with_capacity(builds.len());
    for (i, build) in builds.iter().enumerate() {
        let last_dep = edges
            .iter()
            .filter(|e| build.gates(e))
            .filter(|e| {
                matches!(
                    e.class,
                    DepClass::Depend | DepClass::Bdepend | DepClass::Rdepend
                )
            })
            .filter_map(|e| position(&e.to))
            .max()?;
        inserts.push((last_dep.max(position(&build.package)?) + 1, i));
    }
    // From the back, so earlier insert points stay valid.
    inserts.sort_unstable();
    for &(at, i) in inserts.iter().rev() {
        split.insert(at, builds[i].package.clone());
    }
    let mut rebuilds = vec![0; builds.len()];
    for (shift, &(at, i)) in inserts.iter().enumerate() {
        rebuilds[i] = at + shift;
    }
    Some(SplitOrder {
        order: split,
        rebuilds,
        remaining: reordered
            .cycle_splits
            .iter()
            .map(super::to_pg_cycle_split)
            .collect(),
    })
}

/// Whether both builds of `build`'s package are still in the trimmed `order`
fn survived(order: &Order, build: &SplitBuild) -> bool {
    order.iter().filter(|n| **n == build.package).count() == 2
}

/// `package.use` plus the values the solver chose for ceded `REQUIRED_USE` flags
fn fold_ceded_use(
    package_use: Vec<(Dep, Vec<UseToken>)>,
    ceded: &[CededFlag],
    solution: &[(PortagePackage, Version)],
) -> Vec<(Dep, Vec<UseToken>)> {
    if ceded.is_empty() {
        return package_use;
    }
    let mut by_cpn: HashMap<Cpn, Vec<&CededFlag>> = HashMap::new();
    for c in ceded {
        by_cpn.entry(c.cpn).or_default().push(c);
    }
    let mut combined = package_use;
    for (pkg, ver) in solution {
        if pkg.is_virtual() {
            continue;
        }
        let Some(flags) = by_cpn.get(pkg.cpn()) else {
            continue;
        };
        let atom = format!("={}/{}-{}", pkg.cpn().category, pkg.cpn().package, ver);
        let Ok(dep) = Dep::parse(&atom) else { continue };
        let overrides = flags
            .iter()
            .map(|c| UseToken::Flag {
                flag: c.flag,
                enable: c.value,
            })
            .collect();
        combined.push((dep, overrides));
    }
    combined
}

/// Packages rebuilt at their installed version for a USE change, and the newer version a forced
/// rebuild takes instead when the tree has one
fn rebuild_sets(reinstalls: &[super::super::Reinstall]) -> (HashSet<Cpn>, HashMap<Cpn, Version>) {
    let reinstall = reinstalls.iter().map(|(pkg, _, _)| *pkg.cpn()).collect();
    let upgrades = reinstalls
        .iter()
        .filter_map(|(pkg, _, upgrade_to)| upgrade_to.as_ref().map(|v| (*pkg.cpn(), v.clone())))
        .collect();
    (reinstall, upgrades)
}

fn record_graph_stats(metrics: &mut ResolveMetrics, stats: &GraphStats, edges: usize) {
    metrics.graph_builds += stats.graph_builds;
    metrics.graph_nodes += stats.graph_nodes;
    metrics.virtual_expansions += stats.virtual_expansions;
    metrics.graph_edges += edges;
    metrics.scc_count += stats.scc_count;
    metrics.largest_scc = metrics.largest_scc.max(stats.largest_scc);
    metrics.repair_reachability_calls += stats.repair_reachability_calls;
    metrics.repair_reachability_nodes += stats.repair_reachability_nodes;
}
