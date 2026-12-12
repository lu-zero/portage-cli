//! Install ordering over the shared plan graph

use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};

use portage_solver::{DepClass, DepEdge, SelectedPackage};

/// Order `selected` so a dependency installs before its dependent.
///
/// PDEPEND/IDEPEND edges are relaxed (Portage merges them after the parent).
/// Strongly connected components are emitted in topological order; members of
/// a cycle are ordered build-before-runtime, dropping RDEPEND edges first.
pub(crate) fn install_order(
    selected: &[SelectedPackage],
    graph: &[DepEdge],
) -> Vec<SelectedPackage> {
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
        let order = install_order(&[a, b, c], &graph);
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
        let order = install_order(&[a.clone(), b.clone()], &graph);
        assert_eq!(order.len(), 2);
        assert!(order.contains(&a) && order.contains(&b));
    }

    #[test]
    fn independent_packages_keep_a_deterministic_order() {
        let (a, b, c) = (node("a"), node("b"), node("c"));
        let one = install_order(&[a.clone(), b.clone(), c.clone()], &[]);
        let two = install_order(&[c, a, b], &[]);
        assert_eq!(one, two);
        assert_eq!(names(&one), ["c", "b", "a"]);
    }
}
