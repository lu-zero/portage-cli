//! Install ordering over a plan's dependency edges
//!
//! The order is computed in two passes. Pass 1 condenses the hard (DEPEND/
//! BDEPEND) and soft (RDEPEND) graph into strongly connected components and
//! walks it, unwinding each cycle by dropping soft edges first. Pass 2 restores
//! inverted edges that remain acyclic, keeping pass 1's order as the tie-break.
//! PDEPEND and IDEPEND are "merge after me", not "must exist before me", so
//! they never constrain the order.

use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};

use portage_atom::interner::{DefaultInterner, Interned};

use crate::{DepClass, DepEdge, SelectedPackage};

/// The result of ordering a plan.
#[derive(Debug, Clone)]
pub struct InstallOrderResult {
    /// The dependency-respecting install order.
    pub order: Vec<SelectedPackage>,
    /// The edges the order was computed from.
    pub edges: Vec<DepEdge>,
    /// The cycles the order breaks across a build-time edge.
    pub cycle_splits: Vec<CycleSplit>,
}

/// An edge the install order places backwards inside a cycle that has a
/// build-time edge
///
/// No order satisfies such a cycle; building one package with a USE flag off
/// first can open it.
#[derive(Debug, Clone)]
pub struct CycleSplit {
    /// The backwards edge: `broken.to` merges after `broken.from`
    pub broken: DepEdge,
    /// Flags whose removal cuts every path that closes the cycle, best first;
    /// empty when none does
    pub candidates: Vec<SplitCandidate>,
}

/// A package whose USE flag, turned off, opens a [`CycleSplit`]'s cycle
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitCandidate {
    /// The package that would be built twice, flag off and then flag on
    pub package: SelectedPackage,
    /// The USE flag gating its dependencies on the cycle
    pub flag: Interned<DefaultInterner>,
    /// Whether a DEPEND or BDEPEND edge on the cycle goes away with the flag
    pub build_time: bool,
}

/// A package built twice to break a cycle: first with `flags` off, then again with them on
#[derive(Debug, Clone)]
pub struct SplitBuild {
    /// The package built twice
    pub package: SelectedPackage,
    /// The flags off in the first build
    pub flags: Vec<Interned<DefaultInterner>>,
}

impl SplitBuild {
    /// Whether `edge` is one of the package's own, gated by one of the flags
    pub fn gates(&self, edge: &DepEdge) -> bool {
        edge.from == self.package && edge.via_use_flag.is_some_and(|f| self.flags.contains(&f))
    }
}

/// An install order with packages built twice, flags off and then on; see [`InstallOrderResult::split`]
#[derive(Debug, Clone)]
pub struct SplitOrder {
    /// The order, listing each split package at its flag-off position and again at its rebuild
    pub order: Vec<SelectedPackage>,
    /// Where each build's flags-on rebuild sits in `order`, in the order of the builds
    pub rebuilds: Vec<usize>,
    /// The cycles the order still breaks with the flags off
    pub remaining: Vec<CycleSplit>,
}

impl InstallOrderResult {
    /// This order again with each build's flag-gated edges dropped, and a flags-on rebuild inserted per build
    ///
    /// Each rebuild goes right after the last package its dropped edges need. `None` when a build has no
    /// edge carrying one of its flags.
    pub fn split(&self, builds: &[SplitBuild]) -> Option<SplitOrder> {
        let gated = |e: &DepEdge| builds.iter().any(|b| b.gates(e));
        let (dropped, kept): (Vec<&DepEdge>, Vec<&DepEdge>) =
            self.edges.iter().partition(|e| gated(e));
        let kept: Vec<DepEdge> = kept.into_iter().cloned().collect();
        let reordered = install_order(&self.order, &kept);
        let position = |node: &SelectedPackage| reordered.order.iter().position(|n| n == node);
        let mut inserts: Vec<(usize, usize)> = Vec::with_capacity(builds.len());
        for (i, build) in builds.iter().enumerate() {
            let last_dep = dropped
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
        let mut order = reordered.order;
        // From the back, so earlier insert points stay valid; a later build goes after an earlier one at the same point.
        inserts.sort_unstable();
        for &(at, i) in inserts.iter().rev() {
            order.insert(at, builds[i].package.clone());
        }
        let mut rebuilds = vec![0; builds.len()];
        for (shift, &(at, i)) in inserts.iter().enumerate() {
            rebuilds[i] = at + shift;
        }
        Some(SplitOrder {
            order,
            rebuilds,
            remaining: reordered.cycle_splits,
        })
    }
}

/// Order `selected` so a dependency installs before its dependent.
pub fn install_order(selected: &[SelectedPackage], graph: &[DepEdge]) -> InstallOrderResult {
    let order = order_graph(selected, graph);
    let order = repair_soft_inversions(order, graph);
    let mut result = InstallOrderResult {
        order,
        edges: graph.to_vec(),
        cycle_splits: Vec::new(),
    };
    result.cycle_splits = cycle_splits(&result);
    result
}

/// Pass 1: Tarjan SCC over hard+soft edges, then a Kahn walk of the
/// condensation with a max-heap on the component key.
fn order_graph(selected: &[SelectedPackage], graph: &[DepEdge]) -> Vec<SelectedPackage> {
    // Sorted by identity so every tie-break in the walk is reproducible.
    let mut nodes = selected.to_vec();
    nodes.sort_by(|a, b| {
        a.cpn
            .cmp(&b.cpn)
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.slot.cmp(&b.slot))
            .then_with(|| a.merge_root.cmp(&b.merge_root))
    });
    let index: HashMap<&SelectedPackage, usize> =
        nodes.iter().enumerate().map(|(i, pkg)| (pkg, i)).collect();

    // Adjacency is dependency -> dependent: `to` must be merged before `from`.
    let mut all = vec![Vec::new(); nodes.len()];
    let mut hard = vec![Vec::new(); nodes.len()];
    for edge in graph {
        if matches!(edge.class, DepClass::Pdepend | DepClass::Idepend) {
            continue;
        }
        let (Some(&from), Some(&to)) = (index.get(&edge.from), index.get(&edge.to)) else {
            continue;
        };
        all[to].push(from);
        if matches!(edge.class, DepClass::Depend | DepClass::Bdepend) {
            hard[to].push(from);
        }
    }
    for succ in all.iter_mut().chain(hard.iter_mut()) {
        succ.sort_unstable();
        succ.dedup();
    }

    let comp = tarjan_scc(&all);
    let count = comp.iter().max().map_or(0, |max| max + 1);
    let mut members = vec![Vec::new(); count];
    for (node, &component) in comp.iter().enumerate() {
        members[component].push(node);
    }

    let mut succ: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); count];
    let mut indeg = vec![0usize; count];
    for node in 0..nodes.len() {
        for &next in &all[node] {
            let (from, to) = (comp[node], comp[next]);
            if from != to && succ[from].insert(to) {
                indeg[to] += 1;
            }
        }
    }

    // Max-heap on the largest member index, like the reference graph walk.
    let key = |component: usize| members[component].iter().copied().max().unwrap_or(0);
    let mut ready: BinaryHeap<(usize, usize)> = (0..count)
        .filter(|&component| indeg[component] == 0)
        .map(|component| (key(component), component))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some((_, component)) = ready.pop() {
        if members[component].len() == 1 {
            order.push(members[component][0]);
        } else {
            order.extend(order_cycle(&members[component], &hard, &all));
        }
        for &next in &succ[component] {
            indeg[next] -= 1;
            if indeg[next] == 0 {
                ready.push((key(next), next));
            }
        }
    }
    order.into_iter().map(|node| nodes[node].clone()).collect()
}

/// Order the members of one hard+soft component, dropping soft edges first.
fn order_cycle(members: &[usize], hard: &[Vec<usize>], all: &[Vec<usize>]) -> Vec<usize> {
    let set: HashSet<usize> = members.iter().copied().collect();
    let mut indeg_all: HashMap<usize, usize> = members.iter().map(|&m| (m, 0)).collect();
    let mut indeg_hard = indeg_all.clone();
    for &node in members {
        for &next in &all[node] {
            if set.contains(&next) {
                *indeg_all.get_mut(&next).expect("member is in the set") += 1;
            }
        }
        for &next in &hard[node] {
            if set.contains(&next) {
                *indeg_hard.get_mut(&next).expect("member is in the set") += 1;
            }
        }
    }

    // Hard sub-components are the genuinely irreducible build cycles.
    let local: HashMap<usize, usize> = members.iter().enumerate().map(|(i, &m)| (m, i)).collect();
    let mut sub_hard = vec![Vec::new(); members.len()];
    for &node in members {
        for &next in &hard[node] {
            if let Some(&local_next) = local.get(&next) {
                sub_hard[local[&node]].push(local_next);
            }
        }
    }
    let group_of_local = tarjan_scc(&sub_hard);
    let group_of = |node: usize| group_of_local[local[&node]];

    // A hard predecessor from outside the node's own hard cycle is never
    // dropped while an eligible member remains.
    let mut cross: HashMap<usize, usize> = members.iter().map(|&m| (m, 0)).collect();
    for &node in members {
        for &next in &hard[node] {
            if set.contains(&next) && group_of(node) != group_of(next) {
                *cross.get_mut(&next).expect("member is in the set") += 1;
            }
        }
    }

    let mut remaining = set.clone();
    let mut order = Vec::with_capacity(members.len());
    while !remaining.is_empty() {
        let pick = *remaining
            .iter()
            .min_by(|&&a, &&b| {
                let rank = |node: usize| {
                    (
                        cross[&node] > 0,
                        indeg_hard[&node],
                        indeg_all[&node] > indeg_hard[&node],
                        indeg_all[&node],
                    )
                };
                rank(a).cmp(&rank(b)).then_with(|| b.cmp(&a))
            })
            .expect("remaining is not empty");
        remaining.remove(&pick);
        order.push(pick);
        for &next in &all[pick] {
            if let Some(deg) = indeg_all.get_mut(&next) {
                *deg = deg.saturating_sub(1);
            }
        }
        for &next in &hard[pick] {
            if let Some(deg) = indeg_hard.get_mut(&next) {
                *deg = deg.saturating_sub(1);
            }
            if set.contains(&next)
                && group_of(pick) != group_of(next)
                && let Some(deg) = cross.get_mut(&next)
            {
                *deg = deg.saturating_sub(1);
            }
        }
    }
    order
}

/// Pass 2: restore inverted hard and soft edges that remain acyclic, keeping
/// pass 1's orientation for every edge it already got right.
fn repair_soft_inversions(order: Vec<SelectedPackage>, graph: &[DepEdge]) -> Vec<SelectedPackage> {
    let n = order.len();
    if n <= 1 {
        return order;
    }

    let pos: HashMap<&SelectedPackage, usize> = order
        .iter()
        .enumerate()
        .map(|(i, package)| (package, i))
        .collect();
    let mut reach_marks = vec![0u32; n];
    let mut reach_epoch = 0u32;

    // `before_succ[u]` = nodes that must come *after* u (u before them).
    let mut before_succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];

    let force_add = |u: usize, v: usize, succ: &mut [Vec<usize>], indeg: &mut [usize]| {
        if u == v || succ[u].contains(&v) {
            return;
        }
        succ[u].push(v);
        indeg[v] += 1;
    };

    let mut try_add = |u: usize, v: usize, succ: &mut [Vec<usize>], indeg: &mut [usize]| -> bool {
        if u == v {
            return false;
        }
        if succ[u].contains(&v) {
            return true;
        }
        // Adding u→v (u before v) cycles if v can already reach u.
        if reaches(v, u, succ, &mut reach_marks, &mut reach_epoch) {
            return false;
        }
        succ[u].push(v);
        indeg[v] += 1;
        true
    };

    // (dep_idx, consumer_idx) = dep must come before consumer.
    let mut hard: Vec<(usize, usize)> = Vec::new();
    let mut soft: Vec<(usize, usize)> = Vec::new();
    let mut bdepend_targets: HashSet<usize> = HashSet::new();
    for edge in graph {
        let (Some(&from_i), Some(&to_i)) = (pos.get(&edge.from), pos.get(&edge.to)) else {
            continue;
        };
        match edge.class {
            DepClass::Depend | DepClass::Bdepend => hard.push((to_i, from_i)),
            DepClass::Rdepend => soft.push((to_i, from_i)),
            _ => {}
        }
        if edge.class == DepClass::Bdepend {
            bdepend_targets.insert(to_i);
        }
    }
    drop(pos);
    hard.sort_unstable();
    hard.dedup();
    soft.sort_unstable();
    soft.dedup();

    let (hard_fwd, mut hard_inv): (Vec<_>, Vec<_>) = hard
        .into_iter()
        .filter(|(dep, consumer)| dep != consumer)
        .partition(|(dep, consumer)| dep < consumer);
    let (soft_fwd, mut soft_inv): (Vec<_>, Vec<_>) = soft
        .into_iter()
        .filter(|(dep, consumer)| dep != consumer)
        .partition(|(dep, consumer)| dep < consumer);

    // Lock every edge pass 1 already oriented correctly (a subgraph of a total order).
    for (dep, consumer) in hard_fwd.into_iter().chain(soft_fwd) {
        force_add(dep, consumer, &mut before_succ, &mut indeg);
    }

    hard_inv.sort_by_key(|(dep, consumer)| (*consumer, *dep));
    for (dep, consumer) in hard_inv {
        let _ = try_add(dep, consumer, &mut before_succ, &mut indeg);
    }

    // A build tool's own RDEPEND first: it is invoked by a sibling before
    // its interpreter/runtime would otherwise exist.
    soft_inv.sort_by_key(|(dep, consumer)| (!bdepend_targets.contains(consumer), *consumer, *dep));
    for (dep, consumer) in soft_inv {
        let _ = try_add(dep, consumer, &mut before_succ, &mut indeg);
    }

    // Kahn with min-heap on pass-1 index so unconstrained pairs keep pass-1 order.
    let mut ready: BinaryHeap<std::cmp::Reverse<usize>> = (0..n)
        .filter(|&i| indeg[i] == 0)
        .map(std::cmp::Reverse)
        .collect();
    let mut out = Vec::with_capacity(n);
    let mut seen = 0usize;
    while let Some(std::cmp::Reverse(i)) = ready.pop() {
        out.push(order[i].clone());
        seen += 1;
        for &v in &before_succ[i] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                ready.push(std::cmp::Reverse(v));
            }
        }
    }
    // The constraint graph is a DAG by construction; if something still
    // stalls, fall back to pass 1 rather than drop packages.
    if seen != n { order } else { out }
}

/// Whether `start` can reach `target` following `succ` edges.
fn reaches(
    start: usize,
    target: usize,
    succ: &[Vec<usize>],
    marks: &mut [u32],
    epoch: &mut u32,
) -> bool {
    if start == target {
        return true;
    }
    *epoch = epoch.wrapping_add(1);
    if *epoch == 0 {
        marks.fill(0);
        *epoch = 1;
    }
    let generation = *epoch;
    let mut stack = vec![start];
    marks[start] = generation;
    while let Some(u) = stack.pop() {
        for &v in &succ[u] {
            if v == target {
                return true;
            }
            if marks[v] != generation {
                marks[v] = generation;
                stack.push(v);
            }
        }
    }
    false
}

/// Nodes reachable from `start` following `next`.
fn reachable<I: Iterator<Item = usize>>(
    start: usize,
    n: usize,
    next: impl Fn(usize) -> I,
) -> Vec<bool> {
    let mut seen = vec![false; n];
    seen[start] = true;
    let mut stack = vec![start];
    while let Some(u) = stack.pop() {
        for v in next(u) {
            if !seen[v] {
                seen[v] = true;
                stack.push(v);
            }
        }
    }
    seen
}

/// The cycles the order breaks across a build-time edge, each with its split
/// candidates
///
/// A cycle of RDEPEND edges only is left out: dropping a runtime edge is how
/// such a cycle is ordered. Splits come in install order: by the dependency's
/// position, then the dependent's. Candidates rank build-time edges first,
/// then by package key, then by flag.
fn cycle_splits(result: &InstallOrderResult) -> Vec<CycleSplit> {
    let pos: HashMap<&SelectedPackage, usize> = result
        .order
        .iter()
        .enumerate()
        .map(|(i, package)| (package, i))
        .collect();
    let n = result.order.len();
    // `adj[u]` holds `(v, edge)`: u must merge before v.
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut ends: Vec<Option<(usize, usize)>> = vec![None; result.edges.len()];
    for (e, edge) in result.edges.iter().enumerate() {
        if !matches!(
            edge.class,
            DepClass::Depend | DepClass::Bdepend | DepClass::Rdepend
        ) {
            continue;
        }
        let (Some(&u), Some(&v)) = (pos.get(&edge.to), pos.get(&edge.from)) else {
            continue;
        };
        if u == v {
            continue;
        }
        adj[u].push((v, e));
        radj[v].push(u);
        ends[e] = Some((u, v));
    }
    let is_hard = |e: usize| matches!(result.edges[e].class, DepClass::Depend | DepClass::Bdepend);
    // A cycle never leaves its strongly connected component, so every search below stays inside one.
    let succ: Vec<Vec<usize>> = adj
        .iter()
        .map(|a| a.iter().map(|&(v, _)| v).collect())
        .collect();
    let comp = tarjan_scc(&succ);
    let mut comp_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (e, end) in ends.iter().enumerate() {
        if let Some((u, v)) = *end
            && comp[u] == comp[v]
        {
            comp_edges[comp[u]].push(e);
        }
    }

    // `edges` arrives in plan order, so visit broken edges by install
    // position (class and flag only break exact position ties).
    let mut broken: Vec<(usize, usize, usize)> = ends
        .iter()
        .enumerate()
        .filter_map(|(e, end)| {
            let (dep, consumer) = (*end)?;
            (dep > consumer).then_some((dep, consumer, e))
        })
        .collect();
    broken.sort_by_cached_key(|&(dep, consumer, e)| {
        let class = match result.edges[e].class {
            DepClass::Depend => 0u8,
            DepClass::Bdepend => 1,
            DepClass::Rdepend => 2,
            DepClass::Pdepend => 3,
            DepClass::Idepend => 4,
        };
        (
            dep,
            consumer,
            class,
            result.edges[e].via_use_flag.map(|f| f.to_string()),
        )
    });

    let mut splits = Vec::new();
    for &(dep, consumer, broken) in &broken {
        let c = comp[dep];
        if comp[consumer] != c {
            continue;
        }
        let inside = |w: &usize| comp[*w] == c;
        let from_consumer = reachable(consumer, n, |u| {
            adj[u].iter().map(|&(v, _)| v).filter(inside)
        });
        let to_dep = reachable(dep, n, |v| radj[v].iter().copied().filter(inside));
        // Every edge on some path consumer ⇝ dep, plus the broken edge that
        // closes it.
        let on_cycle: Vec<usize> = comp_edges[c]
            .iter()
            .copied()
            .filter(|&e| ends[e].is_some_and(|(u, v)| from_consumer[u] && to_dep[v]))
            .collect();
        if !on_cycle.iter().any(|&e| is_hard(e)) {
            continue;
        }

        let mut groups: Vec<(usize, Interned<DefaultInterner>)> = on_cycle
            .iter()
            .filter_map(|&e| Some((ends[e]?.1, result.edges[e].via_use_flag?)))
            .collect();
        groups.sort_unstable_by(|a, b| (a.0, a.1.as_str()).cmp(&(b.0, b.1.as_str())));
        groups.dedup();
        // A flag only opens the cycle if its package sits on every consumer ⇝ dep path.
        let idom = dominators(
            consumer,
            n,
            |u| adj[u].iter().map(|&(v, _)| v).filter(inside),
            |v| radj[v].iter().copied().filter(inside),
        );
        let mut on_every_path = vec![false; n];
        let mut x = dep;
        on_every_path[x] = true;
        while x != consumer {
            x = idom[x];
            on_every_path[x] = true;
        }
        let mut candidates: Vec<SplitCandidate> = groups
            .into_iter()
            .filter(|&(node, _)| on_every_path[node])
            .filter_map(|(node, flag)| {
                let dropped = |e: usize| {
                    ends[e].is_some_and(|(_, v)| v == node)
                        && result.edges[e].via_use_flag == Some(flag)
                };
                let still_closed = !dropped(broken)
                    && reachable(consumer, n, |u| {
                        adj[u]
                            .iter()
                            .filter(|&&(_, e)| !dropped(e))
                            .map(|&(v, _)| v)
                            .filter(inside)
                    })[dep];
                (!still_closed).then(|| SplitCandidate {
                    package: result.order[node].clone(),
                    flag,
                    build_time: on_cycle.iter().any(|&e| dropped(e) && is_hard(e)),
                })
            })
            .collect();
        candidates.sort_by_cached_key(|c| {
            let key = format!("{}-{}", c.package.cpn, c.package.version);
            (!c.build_time, key, c.flag.as_str().to_owned())
        });
        splits.push(CycleSplit {
            broken: result.edges[broken].clone(),
            candidates,
        });
    }
    splits
}

/// Immediate dominator of every node reachable from `root` (`root` for itself, `usize::MAX` when unreachable)
///
/// Cooper, Harvey and Kennedy's iterative algorithm over reverse postorder.
fn dominators<I, J>(
    root: usize,
    n: usize,
    succ: impl Fn(usize) -> I,
    pred: impl Fn(usize) -> J,
) -> Vec<usize>
where
    I: Iterator<Item = usize>,
    J: Iterator<Item = usize>,
{
    let mut post = vec![usize::MAX; n];
    let mut order = Vec::new();
    let mut visited = vec![false; n];
    visited[root] = true;
    let mut stack = vec![(root, succ(root))];
    while let Some((node, children)) = stack.last_mut() {
        let node = *node;
        match children.find(|&c| !visited[c]) {
            Some(child) => {
                visited[child] = true;
                stack.push((child, succ(child)));
            }
            None => {
                post[node] = order.len();
                order.push(node);
                stack.pop();
            }
        }
    }
    let mut idom = vec![usize::MAX; n];
    idom[root] = root;
    let intersect = |idom: &[usize], mut a: usize, mut b: usize| {
        while a != b {
            while post[a] < post[b] {
                a = idom[a];
            }
            while post[b] < post[a] {
                b = idom[b];
            }
        }
        a
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &node in order.iter().rev().filter(|&&v| v != root) {
            let mut next = usize::MAX;
            for p in pred(node).filter(|&p| idom[p] != usize::MAX) {
                next = if next == usize::MAX {
                    p
                } else {
                    intersect(&idom, p, next)
                };
            }
            if next != usize::MAX && idom[node] != next {
                idom[node] = next;
                changed = true;
            }
        }
    }
    idom
}

/// Component id of every node; `succ[node]` lists nodes that come after it.
fn tarjan_scc(succ: &[Vec<usize>]) -> Vec<usize> {
    let n = succ.len();
    let mut index = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut comp = vec![usize::MAX; n];
    let mut next_index = 0usize;
    let mut next_comp = 0usize;

    for start in 0..n {
        if index[start] != usize::MAX {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some(&mut (node, ref mut child)) = call.last_mut() {
            if *child == 0 {
                index[node] = next_index;
                lowlink[node] = next_index;
                next_index += 1;
                stack.push(node);
                on_stack[node] = true;
            }
            if *child < succ[node].len() {
                let next = succ[node][*child];
                *child += 1;
                if index[next] == usize::MAX {
                    call.push((next, 0));
                } else if on_stack[next] {
                    lowlink[node] = lowlink[node].min(index[next]);
                }
            } else {
                if lowlink[node] == index[node] {
                    loop {
                        let member = stack.pop().expect("the stack holds this component");
                        on_stack[member] = false;
                        comp[member] = next_comp;
                        if member == node {
                            break;
                        }
                    }
                    next_comp += 1;
                }
                call.pop();
                if let Some(&(parent, _)) = call.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[node]);
                }
            }
        }
    }
    comp
}

#[cfg(test)]
mod tests {
    use super::*;
    use portage_atom::{Cpn, Version};

    fn node(name: &str) -> SelectedPackage {
        SelectedPackage::new(
            Cpn::new("app-misc", name),
            Version::parse("1.0").unwrap(),
            None,
        )
    }

    fn edge(from: &SelectedPackage, to: &SelectedPackage, class: DepClass) -> DepEdge {
        DepEdge {
            from: from.clone(),
            to: to.clone(),
            class,
            via_use_flag: None,
        }
    }

    fn names(order: &[SelectedPackage]) -> Vec<&str> {
        order.iter().map(|p| p.cpn.package.as_str()).collect()
    }

    #[test]
    fn hard_edge_survives_a_soft_cycle() {
        // a <-> b on RDEPEND plus b DEPENDs c: the hard c -> b edge is never dropped.
        let (a, b, c) = (node("a"), node("b"), node("c"));
        let graph = vec![
            edge(&a, &b, DepClass::Rdepend),
            edge(&b, &a, DepClass::Rdepend),
            edge(&b, &c, DepClass::Depend),
            edge(&c, &b, DepClass::Rdepend),
        ];
        let order = install_order(&[a, b, c], &graph).order;
        let n = names(&order);
        assert_eq!(n.len(), 3);
        let pos = |name: &str| n.iter().position(|x| *x == name).unwrap();
        assert!(pos("c") < pos("b"), "hard edge inverted: {n:?}");
    }

    #[test]
    fn pdepend_edges_do_not_constrain_the_order() {
        let (a, b) = (node("a"), node("b"));
        let graph = vec![
            edge(&a, &b, DepClass::Pdepend),
            edge(&b, &a, DepClass::Pdepend),
        ];
        let order = install_order(&[a.clone(), b.clone()], &graph).order;
        assert_eq!(order.len(), 2);
        assert!(order.contains(&a) && order.contains(&b));
    }

    #[test]
    fn independent_packages_keep_a_deterministic_order() {
        let (a, b, c) = (node("a"), node("b"), node("c"));
        let one = install_order(&[a.clone(), b.clone(), c.clone()], &[]).order;
        let two = install_order(&[c, a, b], &[]).order;
        assert_eq!(one, two);
        assert_eq!(names(&one), ["c", "b", "a"]);
    }

    fn flagged(
        from: &SelectedPackage,
        to: &SelectedPackage,
        class: DepClass,
        flag: &str,
    ) -> DepEdge {
        DepEdge {
            via_use_flag: Some(Interned::intern(flag)),
            ..edge(from, to, class)
        }
    }

    #[test]
    fn a_split_puts_the_rebuild_after_the_dependency_its_flag_gates() {
        // a needs b to build with nls on, and b needs a at runtime: build a without nls, then b, then a again.
        let (a, b) = (node("a"), node("b"));
        let graph = vec![
            flagged(&a, &b, DepClass::Depend, "nls"),
            edge(&b, &a, DepClass::Rdepend),
        ];
        let result = install_order(&[b.clone(), a.clone()], &graph);
        let build = SplitBuild {
            package: a.clone(),
            flags: vec![Interned::intern("nls")],
        };
        let split = result.split(&[build]).expect("a has an nls-gated edge");
        assert_eq!(names(&split.order), ["a", "b", "a"]);
        assert_eq!(split.rebuilds, [2]);
        assert!(split.remaining.is_empty(), "{:?}", split.remaining);
    }

    #[test]
    fn a_split_whose_flags_gate_no_edge_is_refused() {
        let (a, b) = (node("a"), node("b"));
        let graph = vec![
            flagged(&a, &b, DepClass::Depend, "nls"),
            edge(&b, &a, DepClass::Rdepend),
        ];
        let result = install_order(&[a.clone(), b.clone()], &graph);
        let build = SplitBuild {
            package: a,
            flags: vec![Interned::intern("xattr")],
        };
        assert!(result.split(&[build]).is_none());
    }

    #[test]
    fn two_splits_at_one_point_keep_the_builds_in_order() {
        // c needs both a and b, each built twice: both rebuilds land after c, in the order of the builds.
        let (a, b, c) = (node("a"), node("b"), node("c"));
        let graph = vec![
            flagged(&a, &c, DepClass::Depend, "nls"),
            edge(&c, &a, DepClass::Rdepend),
            flagged(&b, &c, DepClass::Depend, "nls"),
            edge(&c, &b, DepClass::Rdepend),
        ];
        let result = install_order(&[a.clone(), b.clone(), c.clone()], &graph);
        let build = |p: &SelectedPackage| SplitBuild {
            package: p.clone(),
            flags: vec![Interned::intern("nls")],
        };
        let split = result
            .split(&[build(&a), build(&b)])
            .expect("both have nls-gated edges");
        assert_eq!(names(&split.order), ["b", "a", "c", "a", "b"]);
        assert_eq!(split.rebuilds, [3, 4]);
    }

    #[test]
    fn cycle_splits_order_does_not_depend_on_edge_order() {
        let (a, b, c, d) = (node("a"), node("b"), node("c"), node("d"));
        let cycle1 = vec![
            flagged(&a, &b, DepClass::Depend, "nls"),
            edge(&b, &a, DepClass::Rdepend),
        ];
        let cycle2 = vec![
            flagged(&c, &d, DepClass::Depend, "xattr"),
            edge(&d, &c, DepClass::Rdepend),
        ];
        let result = |edges: Vec<DepEdge>| InstallOrderResult {
            order: vec![a.clone(), b.clone(), c.clone(), d.clone()],
            edges,
            cycle_splits: Vec::new(),
        };

        let forward = cycle_splits(&result(cycle1.iter().chain(&cycle2).cloned().collect()));
        let backward = cycle_splits(&result(cycle2.iter().chain(&cycle1).cloned().collect()));

        assert_eq!(forward.len(), 2);
        assert_eq!(forward[0].broken.from.cpn.package.as_str(), "a");
        assert_eq!(format!("{forward:?}"), format!("{backward:?}"));
    }

    #[test]
    fn a_flag_on_one_of_two_paths_does_not_split_the_cycle() {
        let (c, p, q, d) = (node("c"), node("p"), node("q"), node("d"));
        let gated = DepEdge {
            via_use_flag: Some(Interned::intern("y")),
            ..edge(&p, &c, DepClass::Depend)
        };
        let mut edges = vec![
            edge(&c, &d, DepClass::Depend),
            gated,
            edge(&d, &p, DepClass::Rdepend),
        ];
        let result = |edges: Vec<DepEdge>| InstallOrderResult {
            order: vec![c.clone(), p.clone(), q.clone(), d.clone()],
            edges,
            cycle_splits: Vec::new(),
        };

        let one_path = cycle_splits(&result(edges.clone()));
        assert_eq!(one_path.len(), 1);
        assert_eq!(one_path[0].candidates.len(), 1, "{one_path:?}");
        assert_eq!(one_path[0].candidates[0].package, p);

        edges.push(edge(&q, &c, DepClass::Rdepend));
        edges.push(edge(&d, &q, DepClass::Rdepend));
        let two_paths = cycle_splits(&result(edges));
        assert_eq!(two_paths.len(), 1);
        assert!(two_paths[0].candidates.is_empty(), "{two_paths:?}");
    }
}
