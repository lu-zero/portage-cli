//! `-c`/`--depclean`: remove installed packages nothing in `@world`'s
//! (`@selected ∪ @system`) installed-dependency closure still needs —
//! matching real portage's `_emerge/actions.py::_calc_depclean`, read
//! rather than guessed from behavior.
//!
//! The real algorithm: seed a "required" set from `@world`, walk every
//! requirement's *installed* `RDEPEND`/`PDEPEND`/`IDEPEND` (`DEPEND`/`BDEPEND`
//! excluded by default — build-time-only, the classic thing depclean
//! clears out) transitively over what's actually installed, and anything
//! installed but never reached is removal-eligible. When atoms are given
//! on the command line, every *other* installed package is folded into
//! the required set unconditionally, narrowing what depclean will even
//! consider (`_calc_depclean`'s `args_set`/`protected_set` handling).
//!
//! A package's deps are its current ebuild's when the repository it came from still has that
//! version (emerge's default `--dynamic-deps`). Without target atoms, a kept package's runtime
//! dependency that nothing installed satisfies stops depclean before it removes anything.
//!
//! An atom keeps one installed package: the highest match, among those whose ebuild is still offered
//! and accepted when there are some (`_select_pkg_from_installed`). USE deps are checked against
//! the recorded `USE`. A `||` group is decided after the rest of the walk and keeps one fully
//! installed branch: one already kept, else one with a newer version of a shared package, else the
//! leftmost (`dep_zapdeps`). No `-P`/`--prune`.
//!
//! Unless `--deselect=n`, target atoms are not kept by their own world entries.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::{Context, Result, bail};

use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Cpv, Dep, DepEntry, SlotDep, SlotOperator, UseDep, UseDepKind, Version};
use portage_metadata::CacheEntry;
use portage_resolve::repo::RawRepoData;
use portage_vdb::InstalledPackage;

use crate::cli;
use crate::emerge::parse_atoms_strict;
use crate::vdb::open_cli_vdb;

/// An installed package's dependencies, reduced with its recorded `USE`
struct InstalledDeps {
    /// `RDEPEND`, `PDEPEND` and `IDEPEND`: the classes Portage treats as hard
    runtime: Vec<DepEntry>,
    /// `DEPEND` and `BDEPEND`
    build: Vec<DepEntry>,
    /// The recorded `USE`, for the `flag?`/`flag=` USE deps of these atoms
    use_flags: UseSet,
}

type UseSet = HashSet<Interned<DefaultInterner>>;

impl InstalledDeps {
    /// From `live`, the ebuild of this version in the repository it came from (emerge's default
    /// `--dynamic-deps`), keeping the recorded built `:=` atoms; from the record without one.
    fn of(pkg: &InstalledPackage, live: Option<&CacheEntry>) -> Self {
        let recorded = |class: portage_vdb::Result<Option<Vec<DepEntry>>>| {
            class.ok().flatten().unwrap_or_default()
        };
        let mut classes = [
            recorded(pkg.rdepend()),
            recorded(pkg.pdepend()),
            recorded(pkg.idepend()),
            recorded(pkg.depend()),
            recorded(pkg.bdepend()),
        ];
        if let Some(meta) = live.map(|c| &c.metadata) {
            let lists = [
                &meta.rdepend,
                &meta.pdepend,
                &meta.idepend,
                &meta.depend,
                &meta.bdepend,
            ];
            let parsed: Vec<Vec<DepEntry>> = lists.iter().map(|l| l.list().to_vec()).collect();
            if !lists.iter().any(|l| l.parse_failed()) {
                for (class, mut current) in classes.iter_mut().zip(parsed) {
                    built_slot_operator_atoms(class, &mut current);
                    *class = current;
                }
            }
        }
        let use_flags: UseSet = pkg
            .use_flags()
            .unwrap_or_default()
            .iter()
            .map(|f| Interned::intern(f))
            .collect();
        let [r, p, i, d, b] = classes;
        Self {
            runtime: DepEntry::evaluate_use(&[r, p, i].concat(), &use_flags),
            build: DepEntry::evaluate_use(&[d, b].concat(), &use_flags),
            use_flags,
        }
    }

    /// The atoms the walk follows: runtime, and build-time under `with_bdeps`
    fn atoms(&self, with_bdeps: bool) -> Vec<Dep> {
        let mut atoms = Vec::new();
        collect_atoms(&self.runtime, &mut atoms);
        if with_bdeps {
            collect_atoms(&self.build, &mut atoms);
        }
        atoms
    }
}

/// Append to `out` the atoms of `recorded` that carry a built sub-slot (`:0/1=`)
fn built_slot_operator_atoms(recorded: &[DepEntry], out: &mut Vec<DepEntry>) {
    for e in recorded {
        match e {
            DepEntry::Atom(dep)
                if matches!(
                    &dep.slot_dep,
                    Some(SlotDep::Slot {
                        slot: Some(_),
                        op: Some(SlotOperator::Equal)
                    })
                ) =>
            {
                out.push(e.clone());
            }
            DepEntry::AllOf(c) | DepEntry::AnyOf(c) => built_slot_operator_atoms(c, out),
            DepEntry::UseConditional { children, .. } => built_slot_operator_atoms(children, out),
            _ => {}
        }
    }
}

/// The repository's ebuild of `pkg`'s exact version from the repository it was installed from
fn live_entry<'a>(raw: &'a RawRepoData, pkg: &InstalledPackage) -> Option<&'a CacheEntry> {
    let repo = pkg.repository().ok()??;
    pkg.eapi().ok()?;
    raw.versions
        .get(&pkg.cpv().cpn)?
        .iter()
        .find(|(cpv, _, from)| cpv == pkg.cpv() && *from == repo)
        .map(|(_, cache, _)| cache)
}

/// [`InstalledDeps`] for every installed package; `raw` is `None` to read the records only
fn installed_deps(
    installed: &[InstalledPackage],
    raw: Option<&RawRepoData>,
) -> HashMap<Cpv, InstalledDeps> {
    installed
        .iter()
        .map(|p| {
            let live = raw.and_then(|raw| live_entry(raw, p));
            (p.cpv().clone(), InstalledDeps::of(p, live))
        })
        .collect()
}

/// The installed packages whose exact ebuild, from the repository they came from, `policy` accepts
fn with_visible_ebuild(
    installed: &[InstalledPackage],
    raw: &RawRepoData,
    policy: &portage_resolve::repo::ResolvePolicy,
) -> HashSet<Cpv> {
    installed
        .iter()
        .filter(|p| {
            let Some(repo) = p.repository().ok().flatten() else {
                return false;
            };
            live_entry(raw, p).is_some_and(|cache| {
                portage_resolve::repo::version_accepted_for(policy, p.cpv(), cache, repo)
            })
        })
        .map(|p| p.cpv().clone())
        .collect()
}

/// Flatten a (already USE-evaluated) `DepEntry` tree into concrete atoms, dropping blockers
///
/// A `||` group walks every branch (see module doc: an accepted over-keep simplification,
/// not resolver-accurate choice).
fn collect_atoms(entries: &[DepEntry], out: &mut Vec<Dep>) {
    for e in entries {
        match e {
            DepEntry::Atom(dep) if dep.blocker.is_none() => out.push(dep.clone()),
            DepEntry::Atom(_) => {}
            DepEntry::AllOf(c)
            | DepEntry::AnyOf(c)
            | DepEntry::ExactlyOneOf(c)
            | DepEntry::AtMostOneOf(c) => collect_atoms(c, out),
            DepEntry::UseConditional { .. } => {} // evaluate_use already stripped these
        }
    }
}

/// The atoms of `entries` nothing installed satisfies
///
/// A `||` group is unmet only when no branch is fully met; it then reports its first branch's.
fn unmet(
    entries: &[DepEntry],
    parent: &UseSet,
    installed: &[InstalledPackage],
    out: &mut Vec<Dep>,
) {
    for e in entries {
        match e {
            DepEntry::Atom(dep)
                if dep.blocker.is_none()
                    && matching(dep, Some(parent), installed).next().is_none() =>
            {
                out.push(dep.clone());
            }
            DepEntry::AllOf(c) => unmet(c, parent, installed, out),
            DepEntry::AnyOf(c) => {
                let mut first = None;
                for branch in c {
                    let mut missing = Vec::new();
                    unmet(
                        std::slice::from_ref(branch),
                        parent,
                        installed,
                        &mut missing,
                    );
                    if missing.is_empty() {
                        first = None;
                        break;
                    }
                    first.get_or_insert(missing);
                }
                out.extend(first.unwrap_or_default());
            }
            _ => {}
        }
    }
}

/// Every installed package `dep` matches, USE deps included
///
/// `parent` is the USE of the package whose dependency `dep` is; its `flag?`/`flag=` forms are
/// read against it. Without one (a set or command-line atom) those forms count as met.
fn matching<'i>(
    dep: &Dep,
    parent: Option<&UseSet>,
    installed: &'i [InstalledPackage],
) -> impl Iterator<Item = &'i InstalledPackage> {
    installed.iter().filter(move |p| {
        dep.matches_cpv(p.cpv(), p.slot().ok().as_ref()) && use_deps_met(dep, parent, p)
    })
}

/// Whether `pkg`'s recorded `USE` meets `dep`'s USE deps
fn use_deps_met(dep: &Dep, parent: Option<&UseSet>, pkg: &InstalledPackage) -> bool {
    let Some(use_deps) = dep.use_deps.as_deref().filter(|u| !u.is_empty()) else {
        return true;
    };
    let enabled: Vec<Interned<DefaultInterner>> = pkg
        .use_flags()
        .unwrap_or_default()
        .iter()
        .map(|f| Interned::intern(f))
        .collect();
    let iuse: Vec<Interned<DefaultInterner>> = pkg
        .iuse()
        .unwrap_or_default()
        .iter()
        .map(Interned::from)
        .collect();
    use_deps.iter().all(|ud| {
        let kind = match (ud.kind, parent.map(|p| p.contains(&ud.flag))) {
            (UseDepKind::Enabled | UseDepKind::Disabled, _) => ud.kind,
            (_, None) => return true,
            (UseDepKind::Conditional, Some(true)) | (UseDepKind::Equal, Some(true)) => {
                UseDepKind::Enabled
            }
            (UseDepKind::EqualInverse, Some(false)) => UseDepKind::Enabled,
            (UseDepKind::ConditionalInverse, Some(false)) | (UseDepKind::Equal, Some(false)) => {
                UseDepKind::Disabled
            }
            (UseDepKind::EqualInverse, Some(true)) => UseDepKind::Disabled,
            (UseDepKind::Conditional, Some(false))
            | (UseDepKind::ConditionalInverse, Some(true)) => {
                return true;
            }
        };
        portage_resolve::use_dep_satisfied(&UseDep { kind, ..*ud }, &enabled, &iuse)
    })
}

/// What depclean found: the packages to remove and the hard dependencies left unmet
struct Clean {
    remove: Vec<InstalledPackage>,
    /// `(atom, the kept package that needs it)`, sorted
    unresolved: Vec<(Dep, Cpv)>,
}

/// Everything reachable from `world_atoms` (+ `exclude_atoms`), walking the *installed*
/// dependency graph only
///
/// When `target_atoms` is non-empty, every installed package not matching one of them is
/// folded into the reachable set first (real portage's `args_set`/`protected_set`: narrows
/// candidates without treating anything else as fair game). Returns the packages installed
/// but never reached, and each kept package's runtime atoms nothing installed satisfies.
fn compute_cleanlist(
    installed: &[InstalledPackage],
    deps: &HashMap<Cpv, InstalledDeps>,
    preferred: &HashSet<Cpv>,
    world_atoms: &[Dep],
    exclude_atoms: &[Dep],
    target_atoms: &[Dep],
    with_bdeps: bool,
) -> Clean {
    let mut walk = Walk {
        installed,
        preferred,
        kept: HashSet::new(),
        queue: VecDeque::new(),
        disjunctions: VecDeque::new(),
    };
    for dep in world_atoms {
        walk.keep_best(dep, None);
    }
    // `--exclude` protects every match, not one.
    for pkg in exclude_atoms
        .iter()
        .flat_map(|d| matching(d, None, installed))
    {
        walk.keep(pkg);
    }
    if !target_atoms.is_empty() {
        for pkg in installed {
            let is_target = target_atoms
                .iter()
                .any(|d| d.matches_cpv(pkg.cpv(), pkg.slot().ok().as_ref()));
            if !is_target {
                walk.keep(pkg);
            }
        }
    }

    let mut unresolved = Vec::new();
    loop {
        while let Some(cpv) = walk.queue.pop_front() {
            let Some(pkg_deps) = deps.get(&cpv) else {
                continue;
            };
            let parent = Some(&pkg_deps.use_flags);
            walk.visit(&pkg_deps.runtime, parent);
            if with_bdeps {
                walk.visit(&pkg_deps.build, parent);
            }
            let mut missing = Vec::new();
            unmet(
                &pkg_deps.runtime,
                &pkg_deps.use_flags,
                installed,
                &mut missing,
            );
            unresolved.extend(missing.into_iter().map(|dep| (dep, cpv.clone())));
        }
        let Some((choices, parent)) = walk.disjunctions.pop_front() else {
            break;
        };
        if let Some(branch) = walk.choose(&choices, parent) {
            walk.visit(std::slice::from_ref(branch), parent);
        }
    }
    unresolved.sort_by_cached_key(|(dep, cpv)| (cpv.to_string(), dep.to_string()));
    unresolved.dedup();
    let kept = walk.kept;

    let remove = installed
        .iter()
        .filter(|p| !kept.contains(p.cpv()))
        .cloned()
        .collect();
    Clean { remove, unresolved }
}

/// The required-set walk: what is kept, what is still to visit, and the `||` groups left for last
struct Walk<'a> {
    installed: &'a [InstalledPackage],
    /// Installed versions whose ebuild the repository still offers and accepts
    preferred: &'a HashSet<Cpv>,
    kept: HashSet<Cpv>,
    queue: VecDeque<Cpv>,
    /// Decided once everything else is walked, as Portage's `_dep_disjunctive_stack` is
    disjunctions: VecDeque<(Vec<DepEntry>, Option<&'a UseSet>)>,
}

impl<'a> Walk<'a> {
    fn keep(&mut self, pkg: &InstalledPackage) {
        if self.kept.insert(pkg.cpv().clone()) {
            self.queue.push_back(pkg.cpv().clone());
        }
    }

    fn keep_best(&mut self, dep: &Dep, parent: Option<&UseSet>) {
        if let Some(pkg) = self.best_match(dep, parent) {
            self.keep(pkg);
        }
    }

    /// The installed package `dep` keeps, as Portage's `_select_pkg_from_installed` picks it: the
    /// highest match, among those with a visible ebuild of the same version when there are some
    fn best_match(&self, dep: &Dep, parent: Option<&UseSet>) -> Option<&'a InstalledPackage> {
        let matches: Vec<&InstalledPackage> = matching(dep, parent, self.installed).collect();
        let visible = matches.iter().any(|p| self.preferred.contains(p.cpv()));
        matches
            .into_iter()
            .filter(|p| !visible || self.preferred.contains(p.cpv()))
            .max_by(|a, b| a.cpv().version.cmp(&b.cpv().version))
    }

    fn visit(&mut self, entries: &[DepEntry], parent: Option<&'a UseSet>) {
        for e in entries {
            match e {
                DepEntry::Atom(dep) if dep.blocker.is_none() => self.keep_best(dep, parent),
                DepEntry::AllOf(c) => self.visit(c, parent),
                DepEntry::AnyOf(c) => self.disjunctions.push_back((c.clone(), parent)),
                _ => {}
            }
        }
    }

    /// The `||` branch to keep: one fully installed, preferring a branch already kept, then one
    /// holding a newer version of a package another branch also names, then the leftmost
    fn choose<'c>(&self, choices: &'c [DepEntry], parent: Option<&UseSet>) -> Option<&'c DepEntry> {
        let mut best: Option<(&DepEntry, Choice)> = None;
        for branch in choices {
            let Some(choice) = self.choice(branch, parent) else {
                continue;
            };
            best = match best {
                Some((_, ref current)) if !choice.beats(current) => best,
                _ => Some((branch, choice)),
            };
        }
        best.map(|(branch, _)| branch)
    }

    /// `None` when something in `branch` is not installed
    fn choice(&self, branch: &DepEntry, parent: Option<&UseSet>) -> Option<Choice> {
        let mut atoms = Vec::new();
        collect_atoms(std::slice::from_ref(branch), &mut atoms);
        let mut versions = HashMap::new();
        let mut kept = true;
        for dep in &atoms {
            let pkg = self.best_match(dep, parent)?;
            kept &= self.kept.contains(pkg.cpv());
            let version = versions
                .entry(pkg.cpv().cpn)
                .or_insert_with(|| pkg.cpv().version.clone());
            if pkg.cpv().version > *version {
                *version = pkg.cpv().version.clone();
            }
        }
        Some(Choice { kept, versions })
    }
}

/// A fully installed `||` branch, as [`Walk::choose`] compares them
struct Choice {
    kept: bool,
    versions: HashMap<Cpn, Version>,
}

impl Choice {
    /// Whether this later branch goes before `earlier`, after Portage's `dep_zapdeps` promotion
    fn beats(&self, earlier: &Choice) -> bool {
        let (mut newer, mut older) = (false, false);
        for (cpn, version) in &self.versions {
            match earlier.versions.get(cpn).map(|v| version.cmp(v)) {
                Some(std::cmp::Ordering::Greater) => newer = true,
                Some(std::cmp::Ordering::Less) => older = true,
                _ => {}
            }
        }
        (newer && !older) || (self.kept && !earlier.kept && (newer || !older))
    }
}

/// Safe removal order within `cleanlist`: a dependent (something in
/// `cleanlist` that depends on another `cleanlist` member) is ordered
/// before the dependency it needs, via a Kahn's-algorithm topological sort.
///
/// Any leftover from a genuine dependency cycle within `cleanlist` (rare) is
/// appended in original order — safe either way, since preserve-libs still
/// protects any file still physically needed regardless of order.
fn removal_order(
    cleanlist: &[InstalledPackage],
    deps: &HashMap<Cpv, InstalledDeps>,
    with_bdeps: bool,
) -> Vec<InstalledPackage> {
    let by_cpv: HashMap<Cpv, InstalledPackage> = cleanlist
        .iter()
        .map(|p| (p.cpv().clone(), p.clone()))
        .collect();
    let mut out_edges: HashMap<Cpv, Vec<Cpv>> = HashMap::new();
    let mut in_degree: HashMap<Cpv, usize> =
        cleanlist.iter().map(|p| (p.cpv().clone(), 0)).collect();

    for pkg in cleanlist {
        let mut targets = HashSet::new();
        let atoms = deps
            .get(pkg.cpv())
            .map(|d| d.atoms(with_bdeps))
            .unwrap_or_default();
        for dep in atoms {
            for other in cleanlist {
                if other.cpv() != pkg.cpv()
                    && dep.matches_cpv(other.cpv(), other.slot().ok().as_ref())
                {
                    targets.insert(other.cpv().clone());
                }
            }
        }
        for t in &targets {
            *in_degree.entry(t.clone()).or_insert(0) += 1;
        }
        out_edges.insert(pkg.cpv().clone(), targets.into_iter().collect());
    }

    let mut queue: VecDeque<Cpv> = in_degree
        .iter()
        .filter(|&(_, d)| *d == 0)
        .map(|(c, _)| c.clone())
        .collect();
    let mut order: Vec<Cpv> = Vec::with_capacity(cleanlist.len());
    while let Some(cpv) = queue.pop_front() {
        if let Some(targets) = out_edges.get(&cpv) {
            for t in targets {
                if let Some(d) = in_degree.get_mut(t) {
                    *d -= 1;
                    if *d == 0 {
                        queue.push_back(t.clone());
                    }
                }
            }
        }
        order.push(cpv);
    }
    let ordered: HashSet<Cpv> = order.iter().cloned().collect();
    for pkg in cleanlist {
        if !ordered.contains(pkg.cpv()) {
            order.push(pkg.cpv().clone());
        }
    }

    order
        .into_iter()
        .filter_map(|cpv| by_cpv.get(&cpv).cloned())
        .collect()
}

/// `-c`/`--depclean` / `em depclean [atoms]`: mirrors `emerge.rs::unmerge_atoms`'s
/// own structure (root/shell setup, `-p`/`--ask` gating, preserve-libs
/// reporting) but computes its own removal list instead of taking it from
/// the command line directly. Takes the target atom list and merge flags
/// explicitly — both `em -c` (`EmergeArgs`'s own fields) and `em depclean
/// <atoms>` (its own, identically-shaped fields) forward through here.
pub async fn run_with_targets(
    cli: &cli::Cli,
    raw_targets: &[String],
    merge_flags: &cli::MergeFlags,
) -> Result<()> {
    let vdb = open_cli_vdb(cli)?;
    let roots = cli.roots();
    let root = roots.merge_root().to_owned();

    // `@world` (`@selected ∪ @system`) — the seed of the required-set walk
    // above; `@system` is part of it on purpose here, unlike the display-only
    // `@selected` read in `query::depgraph`.
    let world_atoms = crate::maint::world::resolve_set(roots.config(), &root, "world")
        .context("depclean: cannot read @world")?;
    if world_atoms.is_empty() {
        bail!("@world is empty — refusing to depclean (see `man emerge`'s --depclean safety note)");
    }
    // Strict parse: a typo on the command line must not degrade a targeted
    // depclean into a full-system clean (empty target_atoms ⇒ unrestricted).
    let exclude_atoms = parse_atoms_strict(&merge_flags.exclude)?;
    let target_atoms = parse_atoms_strict(raw_targets)?;
    if !raw_targets.is_empty() && target_atoms.is_empty() {
        // Unreachable with strict parse (non-empty raw always yields non-empty
        // or Err), kept as a belt-and-braces guard against future refactors.
        bail!("depclean: no valid target atoms");
    }
    // Targets are not kept by their own world entries: emerge's default `--deselect=y`.
    let seeds = if target_atoms.is_empty() || !cli.mode().clean_world() {
        world_atoms
    } else {
        let mut seeds = crate::maint::world::resolve_set(roots.config(), &root, "system")
            .context("depclean: cannot read @system")?;
        seeds.extend(
            crate::maint::world::resolve_set(roots.config(), &root, "selected-sets")
                .context("depclean: cannot read the world_sets file")?,
        );
        seeds
    };
    let with_bdeps = merge_flags.depclean_bdeps();

    let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();
    let repo_path = cli.repo_path();
    let repo = crate::repo_open::open(&repo_path)
        .with_context(|| format!("depclean: cannot open the repository at {repo_path}"))?;
    let set = crate::repo_open::repo_set_from_conf(repo, &roots, cli.repo_flag().is_none());
    let (raw, env) = tokio::join!(
        portage_resolve::repo::load_repos(&set),
        portage_resolve::use_env::build_use_env(
            set.main(),
            roots.config(),
            roots.config_overlay(),
            None,
            None,
        ),
    );
    let (resolved, _) = portage_resolve::repo::ResolvedPolicy::from_use_env(env?, &cli.arch());
    let deps = installed_deps(&installed, Some(&raw));
    let preferred = with_visible_ebuild(&installed, &raw, &resolved.as_policy());
    let clean = compute_cleanlist(
        &installed,
        &deps,
        &preferred,
        &seeds,
        &exclude_atoms,
        &target_atoms,
        with_bdeps,
    );
    // Portage's rule: with no target atoms, an unmet hard dependency of a kept package stops it.
    if target_atoms.is_empty() && !clean.unresolved.is_empty() {
        let mut msg =
            String::from("depclean: kept packages need dependencies that are not installed:");
        for (dep, parent) in &clean.unresolved {
            msg.push_str(&format!("\n  {dep}, needed by {parent}"));
        }
        msg.push_str("\nNothing was removed. Update first: em -uDN @world");
        bail!(msg);
    }
    let cleanlist = removal_order(&clean.remove, &deps, with_bdeps);

    if cleanlist.is_empty() {
        println!(">>> Nothing to depclean.");
        return Ok(());
    }

    println!("\n>>> These are the packages that would be removed:\n");
    for pkg in &cleanlist {
        println!(" {pkg}");
    }
    println!("\n>>> {} package(s) would be removed.", cleanlist.len());

    let exclude: HashSet<Cpv> = cleanlist.iter().map(|p| p.cpv().clone()).collect();

    crate::emerge::run_unmerge_batch(
        cli,
        &cli.roots(),
        &vdb,
        &cleanlist,
        &exclude,
        "depclean",
        "Depcleaning",
    )
    .await
}

/// Whether `dep` named a removed package and now matches nothing installed
pub(crate) fn orphaned(dep: &Dep, removed: &HashSet<Cpn>, remaining: &[InstalledPackage]) -> bool {
    removed.contains(&dep.cpn) && matching(dep, None, remaining).next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use portage_vdb::Vdb;

    // Write one fake installed package into `vdb_root/<cat>/<pf>/`:
    // `SLOT`, `USE`, `RDEPEND`, `PDEPEND` — everything `InstalledDeps`/
    // `compute_cleanlist` reads. Mirrors `preserve_libs::tests`'
    // `write_fake_package` technique.
    fn write_fake_package(
        vdb_root: &std::path::Path,
        cat: &str,
        pf: &str,
        rdepend: &str,
        pdepend: &str,
    ) {
        let dir = vdb_root.join(cat).join(pf);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SLOT"), "0").unwrap();
        std::fs::write(dir.join("USE"), "").unwrap();
        std::fs::write(dir.join("RDEPEND"), rdepend).unwrap();
        std::fs::write(dir.join("PDEPEND"), pdepend).unwrap();
    }

    /// What depclean would remove, reading the recorded deps only
    fn removal_candidates(
        installed: &[InstalledPackage],
        world: &[Dep],
        exclude: &[Dep],
        target: &[Dep],
        with_bdeps: bool,
    ) -> Vec<InstalledPackage> {
        let deps = installed_deps(installed, None);
        compute_cleanlist(
            installed,
            &deps,
            &HashSet::new(),
            world,
            exclude,
            target,
            with_bdeps,
        )
        .remove
    }

    fn open_vdb(dir: &std::path::Path) -> Vdb {
        let root = camino::Utf8PathBuf::try_from(dir.to_owned()).unwrap();
        Vdb::open(root.join("var/db/pkg")).unwrap()
    }

    #[test]
    fn keeps_world_reachable_chain_removes_true_orphan() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");

        write_fake_package(&vdb_root, "app-misc", "topapp-1.0", "dev-libs/needed", "");
        write_fake_package(&vdb_root, "dev-libs", "needed-1.0", "", "");
        write_fake_package(&vdb_root, "dev-libs", "orphan-1.0", "", "");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();
        let world = vec![Dep::parse("app-misc/topapp").unwrap()];

        let cleanlist = removal_candidates(&installed, &world, &[], &[], false);

        assert_eq!(cleanlist.len(), 1);
        assert_eq!(cleanlist[0].cpv().cpn.to_string(), "dev-libs/orphan");
    }

    #[test]
    fn idepend_keeps_its_target_like_rdepend() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(&vdb_root, "sys-libs", "glibc-2.43", "", "");
        std::fs::write(
            vdb_root.join("sys-libs/glibc-2.43/IDEPEND"),
            "sys-apps/locale-gen",
        )
        .unwrap();
        write_fake_package(&vdb_root, "sys-apps", "locale-gen-3.10", "", "");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();
        let world = vec![Dep::parse("sys-libs/glibc").unwrap()];
        let cleanlist = removal_candidates(&installed, &world, &[], &[], false);
        assert!(
            cleanlist.is_empty(),
            "IDEPEND target removed: {cleanlist:?}"
        );
    }

    #[test]
    fn explicit_target_args_protect_everything_else() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");

        write_fake_package(&vdb_root, "app-misc", "topapp-1.0", "dev-libs/needed", "");
        write_fake_package(&vdb_root, "dev-libs", "needed-1.0", "", "");
        write_fake_package(&vdb_root, "dev-libs", "orphan-1.0", "", "");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();

        // Empty world: only `dev-libs/needed` is named as a target. Since
        // `topapp` and `orphan` aren't targets, both get folded into the
        // protected set unconditionally — and `topapp`'s own RDEPEND then
        // re-discovers `dev-libs/needed`, so nothing is actually removed.
        let target = vec![Dep::parse("dev-libs/needed").unwrap()];
        let cleanlist = removal_candidates(&installed, &[], &[], &target, false);
        assert!(cleanlist.is_empty());

        // Targeting the real orphan instead: nothing protects it.
        let target = vec![Dep::parse("dev-libs/orphan").unwrap()];
        let cleanlist = removal_candidates(&installed, &[], &[], &target, false);
        assert_eq!(cleanlist.len(), 1);
        assert_eq!(cleanlist[0].cpv().cpn.to_string(), "dev-libs/orphan");
    }

    #[test]
    fn exclude_atoms_are_protected_like_world() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(&vdb_root, "dev-libs", "orphan-1.0", "", "");
        let vdb = open_vdb(tmp.path());
        let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();

        let exclude = vec![Dep::parse("dev-libs/orphan").unwrap()];
        let cleanlist = removal_candidates(&installed, &[], &exclude, &[], false);
        assert!(cleanlist.is_empty());
    }

    #[test]
    fn parse_atoms_strict_rejects_invalid_tokens() {
        // Guard the critical safety property: invalid CLI atoms must not be
        // silently dropped (which would empty target_atoms and open full-system
        // depclean). parse_atoms_strict is what `run` uses.
        use crate::emerge::parse_atoms_strict;
        let bad = vec!["not a valid atom!!!".to_string()];
        assert!(parse_atoms_strict(&bad).is_err());
        let mixed = vec!["dev-libs/foo".to_string(), ">=broken".to_string()];
        assert!(parse_atoms_strict(&mixed).is_err());
        let good = vec!["dev-libs/foo".to_string(), ">=sys-apps/bar-1".to_string()];
        let parsed = parse_atoms_strict(&good).unwrap();
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn removal_order_puts_dependents_before_dependencies() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        // a -> b -> c (a depends on b, b depends on c), all orphaned.
        write_fake_package(&vdb_root, "dev-libs", "a-1.0", "dev-libs/b", "");
        write_fake_package(&vdb_root, "dev-libs", "b-1.0", "dev-libs/c", "");
        write_fake_package(&vdb_root, "dev-libs", "c-1.0", "", "");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();
        let ordered = removal_order(&installed, &installed_deps(&installed, None), false);
        let names: Vec<String> = ordered.iter().map(|p| p.cpv().cpn.to_string()).collect();

        let pos_a = names.iter().position(|n| n == "dev-libs/a").unwrap();
        let pos_b = names.iter().position(|n| n == "dev-libs/b").unwrap();
        let pos_c = names.iter().position(|n| n == "dev-libs/c").unwrap();
        assert!(pos_a < pos_b, "a (dependent) should be removed before b");
        assert!(pos_b < pos_c, "b (dependent) should be removed before c");
    }

    #[test]
    fn an_unmet_hard_dependency_of_a_kept_package_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(
            &vdb_root,
            "app-misc",
            "kept-1",
            "app-misc/gone || ( app-misc/absent app-misc/here ) || ( app-misc/no app-misc/nope )",
            "",
        );
        std::fs::write(vdb_root.join("app-misc/kept-1/BDEPEND"), "app-misc/tool").unwrap();
        write_fake_package(&vdb_root, "app-misc", "here-1", "", "");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<InstalledPackage> = vdb.packages().into_iter().collect();
        let deps = installed_deps(&installed, None);
        let world = vec![Dep::parse("app-misc/kept").unwrap()];
        let clean = compute_cleanlist(&installed, &deps, &HashSet::new(), &world, &[], &[], true);
        let unresolved: Vec<String> = clean
            .unresolved
            .iter()
            .map(|(d, _)| d.to_string())
            .collect();
        // A met `||` is fine, an unmet one names its first branch; build-time deps never count.
        assert_eq!(unresolved, ["app-misc/gone", "app-misc/no"]);
    }

    #[test]
    fn the_ebuilds_current_deps_replace_the_record_keeping_built_slot_operators() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(
            &vdb_root,
            "acct-user",
            "sshd-0-r3",
            "acct-group/sshd dev-libs/lib:0/1=",
            "",
        );
        let vdb = open_vdb(tmp.path());
        let pkg = vdb.packages().into_iter().next().unwrap();
        let live = CacheEntry::parse(
            "EAPI=8\nSLOT=0\nDESCRIPTION=d\nRDEPEND=acct-group/sshd acct-user/root dev-libs/lib:=\n",
        )
        .unwrap();

        let atoms = |deps: InstalledDeps| -> Vec<String> {
            deps.atoms(false).iter().map(ToString::to_string).collect()
        };
        assert_eq!(
            atoms(InstalledDeps::of(&pkg, None)),
            ["acct-group/sshd", "dev-libs/lib:0/1="]
        );
        assert_eq!(
            atoms(InstalledDeps::of(&pkg, Some(&live))),
            [
                "acct-group/sshd",
                "acct-user/root",
                "dev-libs/lib:=",
                "dev-libs/lib:0/1="
            ]
        );
    }

    fn write_field(vdb_root: &std::path::Path, cat: &str, pf: &str, field: &str, value: &str) {
        std::fs::write(vdb_root.join(cat).join(pf).join(field), value).unwrap();
    }

    fn removed(installed: &[InstalledPackage], world: &[&str], preferred: &[&str]) -> Vec<String> {
        let deps = installed_deps(installed, None);
        let world: Vec<Dep> = world.iter().map(|a| Dep::parse(a).unwrap()).collect();
        let preferred: HashSet<Cpv> = preferred.iter().map(|c| Cpv::parse(c).unwrap()).collect();
        let mut names: Vec<String> =
            compute_cleanlist(installed, &deps, &preferred, &world, &[], &[], false)
                .remove
                .iter()
                .map(|p| p.cpv().to_string())
                .collect();
        names.sort();
        names
    }

    #[test]
    fn an_atom_keeps_one_installed_match_preferring_a_visible_ebuild() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(&vdb_root, "app-misc", "k-1", "", "");
        write_fake_package(&vdb_root, "app-misc", "k-2", "", "");
        write_field(&vdb_root, "app-misc", "k-2", "SLOT", "2");
        let installed: Vec<InstalledPackage> =
            open_vdb(tmp.path()).packages().into_iter().collect();

        assert_eq!(removed(&installed, &["app-misc/k"], &[]), ["app-misc/k-1"]);
        assert_eq!(
            removed(&installed, &["app-misc/k"], &["app-misc/k-1"]),
            ["app-misc/k-2"]
        );
        assert!(removed(&installed, &["app-misc/k:0", "app-misc/k:2"], &[]).is_empty());
    }

    #[test]
    fn an_any_of_keeps_one_installed_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(
            &vdb_root,
            "app-misc",
            "p-1",
            "|| ( app-misc/b[x] app-misc/a app-misc/c )",
            "",
        );
        write_fake_package(&vdb_root, "app-misc", "a-1", "", "");
        write_fake_package(&vdb_root, "app-misc", "b-1", "", "");
        write_field(&vdb_root, "app-misc", "b-1", "IUSE", "x");
        write_fake_package(&vdb_root, "app-misc", "c-1", "", "");
        let installed: Vec<InstalledPackage> =
            open_vdb(tmp.path()).packages().into_iter().collect();

        // b lacks USE=x, so the first branch that holds is a.
        assert_eq!(
            removed(&installed, &["app-misc/p"], &[]),
            ["app-misc/b-1", "app-misc/c-1"]
        );
        // A branch already kept wins over an earlier one.
        assert_eq!(
            removed(&installed, &["app-misc/p", "app-misc/c"], &[]),
            ["app-misc/a-1", "app-misc/b-1"]
        );
    }

    #[test]
    fn a_target_named_in_world_is_removed_and_its_entries_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_fake_package(&vdb_root, "app-misc", "k-1", "", "");
        write_fake_package(&vdb_root, "app-misc", "k-2", "", "");
        write_field(&vdb_root, "app-misc", "k-2", "SLOT", "2");
        write_fake_package(&vdb_root, "app-misc", "p-1", "app-misc/k:2", "");
        let installed: Vec<InstalledPackage> =
            open_vdb(tmp.path()).packages().into_iter().collect();
        let deps = installed_deps(&installed, None);
        let target = [Dep::parse("app-misc/k").unwrap()];

        // No seeds: the world entries `app-misc/k:0` and `app-misc/k:2` do not keep a target.
        let clean = compute_cleanlist(&installed, &deps, &HashSet::new(), &[], &[], &target, false);
        let names: Vec<String> = clean.remove.iter().map(|p| p.cpv().to_string()).collect();
        assert_eq!(names, ["app-misc/k-1"]);

        let remaining: Vec<InstalledPackage> = installed
            .iter()
            .filter(|p| p.cpv().to_string() != "app-misc/k-1")
            .cloned()
            .collect();
        let removed: HashSet<Cpn> = clean.remove.iter().map(|p| p.cpv().cpn).collect();
        let world = |a| orphaned(&Dep::parse(a).unwrap(), &removed, &remaining);
        assert!(world("app-misc/k:0"));
        assert!(!world("app-misc/k:2"));
        assert!(!world("app-misc/k"));
        assert!(!world("app-misc/p"));
    }
}
