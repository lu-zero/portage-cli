//! Differential scenarios: the same problem through both solver backends.
//!
//! Each scenario is built into one test repository shared by both backends and
//! then driven only through [`portage_solver::Solver`], comparing the selected set
//! and checking each plan's install order against its own graph (exactly where
//! the order is total, by SCC constraints where it has cycles).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use portage_atom::{Cpn, Cpv, DepEntry, Operator, Version};
use portage_atom_pubgrub::{
    InMemoryRepository, InstalledVersion, PortageDependencyProvider as PgProvider, WithInstalled,
};
use portage_atom_resolvo::{
    PackageDeps, PortageDependencyProvider as ResProvider, UseConfig, VersionFacts,
};
use portage_solver::{
    DepClass, IUseDefault, InstalledPackage, InstalledPolicy, Plan, RequiredUse, SelectedPackage,
    SolveError, Solver, TargetSpec, Violation,
};
use version_ranges::Ranges;

/// One package version in a scenario.
struct Pkg {
    cpv: Cpv,
    slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    subslot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    iuse: Vec<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    deps: PackageDeps,
    required_use: Option<RequiredUse>,
    needs_unmask: bool,
    live: bool,
    repo: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    iuse_defaults: HashMap<
        portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>,
        IUseDefault,
    >,
}

fn pkg(cpv: &str, slot: &str) -> Pkg {
    Pkg {
        cpv: Cpv::parse(cpv).unwrap(),
        slot: Some(portage_atom::interner::Interned::intern(slot)),
        subslot: None,
        iuse: vec![],
        deps: PackageDeps::default(),
        required_use: None,
        needs_unmask: false,
        live: false,
        repo: None,
        iuse_defaults: HashMap::new(),
    }
}

impl Pkg {
    fn deps(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.depend = deps.into();
        self
    }

    fn rdepend(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.rdepend = deps.into();
        self
    }

    fn bdepend(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.bdepend = deps.into();
        self
    }

    fn idepend(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.idepend = deps.into();
        self
    }

    fn pdepend(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.pdepend = deps.into();
        self
    }

    fn subslot(mut self, subslot: &str) -> Self {
        self.subslot = Some(portage_atom::interner::Interned::intern(subslot));
        self
    }

    fn iuse(mut self, flags: &[&str]) -> Self {
        self.iuse = flags.iter().map(|f| (*f).into()).collect();
        self
    }

    fn required_use(mut self, ru: RequiredUse) -> Self {
        self.required_use = Some(ru);
        self
    }

    fn iuse_default(mut self, flag: &str, default: IUseDefault) -> Self {
        self.iuse_defaults.insert(flag.into(), default);
        self
    }

    /// Outside the caller's keyword/mask/license acceptance.
    fn needs_unmask(mut self) -> Self {
        self.needs_unmask = true;
        self
    }

    fn live(mut self) -> Self {
        self.live = true;
        self
    }

    fn repo(mut self, repo: &str) -> Self {
        self.repo = Some(repo.into());
        self
    }
}

/// A problem run through both backends.
struct Scenario {
    name: &'static str,
    packages: Vec<Pkg>,
    installed: Vec<InstalledPackage>,
    use_config: UseConfig,
    prefer_update: Option<bool>,
    prefer_newest_slot: Option<bool>,
    rebuild_tree: Option<bool>,
    nodeps: Option<bool>,
    selective_no_update: Option<bool>,
    targets: Vec<TargetSpec>,
    repairs: Vec<TargetSpec>,
    root_use_deps: Vec<(TargetSpec, Vec<portage_atom::UseDep>, String)>,
    divergence: Option<&'static str>,
    blocker_violations: Option<usize>,
    cross: Option<bool>,
    is_cross_arch: Option<bool>,
    walk_satisfied_build_deps: Option<bool>,
    root_deps_rdeps: Option<bool>,
    with_bdeps: Option<bool>,
    host_build_deps: Option<bool>,
    host_installed: Vec<InstalledPackage>,
    compare_roots: bool,
    compare_facts: bool,
    order_check: OrderCheck,
}

/// How install_order is checked once both plans resolved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderCheck {
    /// Every non-relaxed dependency installs before its dependent.
    Topological,
    /// The topological order is total, so both backends must agree exactly.
    Exact,
}

impl Scenario {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            packages: vec![],
            installed: vec![],
            use_config: UseConfig::new(),
            prefer_update: None,
            prefer_newest_slot: None,
            rebuild_tree: None,
            nodeps: None,
            selective_no_update: None,
            targets: vec![],
            repairs: vec![],
            root_use_deps: vec![],
            divergence: None,
            blocker_violations: None,
            cross: None,
            is_cross_arch: None,
            walk_satisfied_build_deps: None,
            root_deps_rdeps: None,
            with_bdeps: None,
            host_build_deps: None,
            host_installed: vec![],
            compare_roots: false,
            compare_facts: false,
            order_check: OrderCheck::Topological,
        }
    }

    fn package(mut self, pkg: Pkg) -> Self {
        self.packages.push(pkg);
        self
    }

    fn installed(mut self, cpv: &str, slot: &str, policy: InstalledPolicy) -> Self {
        let cpv = Cpv::parse(cpv).unwrap();
        self.installed.push(InstalledPackage {
            cpn: cpv.cpn,
            version: cpv.version,
            slot: Some(portage_atom::interner::Interned::intern(slot)),
            policy,
            active_use: vec![],
            iuse: vec![],
            blockers: vec![],
        });
        self
    }

    fn installed_full(mut self, package: InstalledPackage) -> Self {
        self.installed.push(package);
        self
    }

    fn use_flag(mut self, flag: &str, on: bool) -> Self {
        if on {
            self.use_config.enable(flag.into());
        } else {
            self.use_config.disable(flag.into());
        }
        self
    }

    fn cede(mut self, flag: &str, prefer: bool) -> Self {
        self.use_config.solver_decide(flag.into(), prefer);
        self
    }

    fn prefer_update(mut self, on: bool) -> Self {
        self.prefer_update = Some(on);
        self
    }

    fn prefer_newest_slot(mut self, on: bool) -> Self {
        self.prefer_newest_slot = Some(on);
        self
    }

    fn rebuild_tree(mut self, on: bool) -> Self {
        self.rebuild_tree = Some(on);
        self
    }

    fn nodeps(mut self, on: bool) -> Self {
        self.nodeps = Some(on);
        self
    }

    fn selective_no_update(mut self, on: bool) -> Self {
        self.selective_no_update = Some(on);
        self
    }

    fn target(mut self, target: TargetSpec) -> Self {
        self.targets.push(target);
        self
    }

    fn repair(mut self, target: TargetSpec) -> Self {
        self.repairs.push(target);
        self
    }

    /// USE deps the requested atom names, credited to `label`.
    fn root_use(
        mut self,
        target: TargetSpec,
        use_deps: Vec<portage_atom::UseDep>,
        label: &str,
    ) -> Self {
        self.root_use_deps
            .push((target, use_deps, label.to_string()));
        self
    }

    fn expect_divergence(mut self, reason: &'static str) -> Self {
        self.divergence = Some(reason);
        self
    }

    /// Both plans must report exactly `count` blocker violations.
    fn expect_blocker_violations(mut self, count: usize) -> Self {
        self.blocker_violations = Some(count);
        self
    }

    fn cross(mut self, on: bool) -> Self {
        self.cross = Some(on);
        self
    }

    fn cross_arch(mut self, on: bool) -> Self {
        self.is_cross_arch = Some(on);
        self
    }

    fn walk_satisfied_build_deps(mut self, on: bool) -> Self {
        self.walk_satisfied_build_deps = Some(on);
        self
    }

    fn root_deps_rdeps(mut self, on: bool) -> Self {
        self.root_deps_rdeps = Some(on);
        self
    }

    fn with_bdeps(mut self, on: bool) -> Self {
        self.with_bdeps = Some(on);
        self
    }

    /// The cross host-root knob (`PortageDependencyProvider::set_host_build_deps`).
    /// Not on the shared trait: the trait's `set_with_bdeps` is the kept-build-deps
    /// knob em's `--with-bdeps` drives.
    fn host_build_deps(mut self, on: bool) -> Self {
        self.host_build_deps = Some(on);
        self
    }

    /// Register a package present on the build host (BROOT).
    fn host_installed(mut self, cpv: &str, slot: &str) -> Self {
        let cpv = Cpv::parse(cpv).unwrap();
        self.host_installed.push(InstalledPackage {
            cpn: cpv.cpn,
            version: cpv.version,
            slot: Some(portage_atom::interner::Interned::intern(slot)),
            policy: InstalledPolicy::Favor,
            active_use: vec![],
            iuse: vec![],
            blockers: vec![],
        });
        self
    }

    /// Register a host package with its VDB USE and IUSE.
    fn host_installed_use(
        mut self,
        cpv: &str,
        slot: &str,
        active_use: &[&str],
        iuse: &[&str],
    ) -> Self {
        let cpv = Cpv::parse(cpv).unwrap();
        self.host_installed.push(InstalledPackage {
            cpn: cpv.cpn,
            version: cpv.version,
            slot: Some(portage_atom::interner::Interned::intern(slot)),
            policy: InstalledPolicy::Favor,
            active_use: active_use.iter().map(|f| (*f).into()).collect(),
            iuse: iuse.iter().map(|f| (*f).into()).collect(),
            blockers: vec![],
        });
        self
    }

    /// Compare merge roots as well as package identities.
    fn compare_roots(mut self) -> Self {
        self.compare_roots = true;
        self
    }

    /// Compare each selection's acceptance facts as well.
    fn compare_selection_facts(mut self) -> Self {
        self.compare_facts = true;
        self
    }

    fn order_check(mut self, check: OrderCheck) -> Self {
        self.order_check = check;
        self
    }

    /// The one repository both backends read: the scenario's versions plus
    /// the installed view. Pubgrub's fixture folds IUSE defaults into the
    /// desired USE, so the caller's policy is resolved in one place.
    fn repository(&self) -> WithInstalled<InMemoryRepository> {
        let mut repo = InMemoryRepository::new();
        repo.set_use_config(self.use_config.clone());
        for pkg in &self.packages {
            repo.add_package_versions(
                pkg.cpv.clone(),
                VersionFacts {
                    slot: pkg.slot,
                    subslot: pkg.subslot,
                    repo: pkg.repo,
                    iuse: pkg.iuse.clone(),
                    iuse_defaults: pkg.iuse_defaults.clone(),
                    deps: pkg.deps.clone(),
                    required_use: pkg.required_use.clone(),
                    empty_any_of_matches: true,
                    needs_unmask: pkg.needs_unmask,
                    live: pkg.live,
                },
            );
        }
        WithInstalled {
            inner: repo,
            installed: self.installed_versions(),
        }
    }

    fn pubgrub(&self) -> Result<Plan, SolveError> {
        let mut provider = PgProvider::new(self.repository());
        if let Some(on) = self.host_build_deps {
            provider.set_host_build_deps(on);
        }
        self.configure(&mut provider)
    }

    /// The scenario's installed entries as the repository view reads them.
    ///
    /// Mirrors how `em` fills `WithInstalled`: built USE from the installed
    /// instance, kept unless the package is being rebuilt.
    fn installed_versions(&self) -> HashMap<Cpn, Vec<InstalledVersion>> {
        let rebuild_tree = self.rebuild_tree.unwrap_or(false);
        let mut installed: HashMap<Cpn, Vec<InstalledVersion>> = HashMap::new();
        for package in &self.installed {
            let mut built_use = UseConfig::new();
            for flag in &package.active_use {
                built_use.enable(*flag);
            }
            installed
                .entry(package.cpn)
                .or_default()
                .push(InstalledVersion {
                    version: package.version.clone(),
                    built_use,
                    kept: package.policy != InstalledPolicy::Rebuild && !rebuild_tree,
                    meta: self.installed_meta(package),
                });
        }
        installed
    }

    /// Metadata recorded for an installed entry: the scenario's facts for that
    /// version when it offers them, otherwise the entry's own slot and IUSE with
    /// empty dependencies.
    fn installed_meta(&self, package: &InstalledPackage) -> VersionFacts {
        let facts = self
            .packages
            .iter()
            .find(|p| p.cpv.cpn == package.cpn && p.cpv.version == package.version);
        match facts {
            Some(pkg) => VersionFacts {
                slot: pkg.slot,
                subslot: pkg.subslot,
                repo: pkg.repo,
                iuse: pkg.iuse.clone(),
                iuse_defaults: pkg.iuse_defaults.clone(),
                deps: pkg.deps.clone(),
                required_use: pkg.required_use.clone(),
                empty_any_of_matches: true,
                needs_unmask: pkg.needs_unmask,
                live: pkg.live,
            },
            None => VersionFacts {
                slot: package.slot,
                subslot: None,
                repo: None,
                iuse: package.iuse.clone(),
                iuse_defaults: HashMap::new(),
                deps: PackageDeps::default(),
                required_use: None,
                empty_any_of_matches: true,
                ..VersionFacts::default()
            },
        }
    }

    fn resolvo(&self) -> Result<Plan, SolveError> {
        let repo = self.repository();
        let mut provider = ResProvider::new(&repo);
        if let Some(on) = self.host_build_deps {
            provider.set_host_build_deps(on);
        }
        self.configure(&mut provider)
    }

    fn configure<P: Solver>(&self, provider: &mut P) -> Result<Plan, SolveError> {
        for pkg in &self.installed {
            provider.add_installed(pkg.clone());
        }
        if let Some(on) = self.prefer_update {
            provider.set_prefer_update(on);
        }
        if let Some(on) = self.prefer_newest_slot {
            provider.set_prefer_newest_slot(on);
        }
        if let Some(on) = self.rebuild_tree {
            provider.set_rebuild_tree(on);
        }
        if let Some(on) = self.nodeps {
            provider.set_nodeps(on);
        }
        if let Some(on) = self.selective_no_update {
            provider.set_selective_no_update(on);
        }
        if let Some(on) = self.with_bdeps {
            provider.set_with_bdeps(on);
        }
        if let Some(on) = self.cross {
            provider.set_cross_active(on);
        }
        if let Some(on) = self.root_deps_rdeps {
            provider.set_root_deps_rdeps(on);
        }
        if let Some(on) = self.is_cross_arch {
            provider.set_is_cross_arch(on);
        } else if self.cross == Some(true) {
            // Every cross scenario so far is a genuine foreign-arch build.
            provider.set_is_cross_arch(true);
        }
        if let Some(on) = self.walk_satisfied_build_deps {
            provider.set_walk_satisfied_build_deps(on);
        }
        for pkg in &self.host_installed {
            provider.add_host_installed(pkg.clone());
        }
        for (target, use_deps, label) in &self.root_use_deps {
            provider.add_root_use_deps(target, use_deps.clone(), label.clone());
        }
        if self.repairs.is_empty() {
            provider.resolve_targets(&self.targets)
        } else {
            provider.resolve_targets_with_repairs(&self.targets, &self.repairs)
        }
    }

    fn run(&self) {
        let pubgrub = self.pubgrub();
        let resolvo = self.resolvo();
        let side_by_side = || {
            format!(
                "scenario {:?} diverged\n  pubgrub: {pubgrub:?}\n  resolvo: {resolvo:?}",
                self.name
            )
        };
        match (&pubgrub, &resolvo) {
            (Ok(a), Ok(b)) => {
                let with_root = |plan: &Plan| -> BTreeSet<_> { keys_with_root(plan) };
                let without_root = |plan: &Plan| -> BTreeSet<_> {
                    keys(plan)
                        .into_iter()
                        .map(|(cpn, slot, version)| {
                            (cpn, slot, version, portage_solver::MergeRoot::Target)
                        })
                        .collect()
                };
                let (ka, kb) = if self.compare_roots {
                    (with_root(a), with_root(b))
                } else {
                    (without_root(a), without_root(b))
                };
                if let Some(reason) = self.divergence {
                    assert_ne!(ka, kb, "{reason}: {}", side_by_side());
                } else {
                    assert_eq!(ka, kb, "{}", side_by_side());
                }
                assert_order(a, "pubgrub", self.order_check);
                assert_order(b, "resolvo", self.order_check);
                // One shared ordering over equal edge sets admits exactly one
                // sequence, so any configured check tightens to an exact one
                // when the plans agree on their graph.
                if self.order_check == OrderCheck::Exact || edge_keys(a) == edge_keys(b) {
                    let (oa, ob) = (order_keys(a), order_keys(b));
                    assert_eq!(oa, ob, "install order diverged\n{}", side_by_side());
                }
                if self.compare_facts {
                    let facts =
                        |plan: &Plan| -> BTreeMap<OrderKey, portage_solver::SelectionFacts> {
                            plan.selected
                                .iter()
                                .map(|s| (order_key(&s.package), s.facts))
                                .collect()
                        };
                    assert_eq!(facts(a), facts(b), "{}", side_by_side());
                }
                if let Some(count) = self.blocker_violations {
                    let (ba, bb) = (blocker_violations(a), blocker_violations(b));
                    assert_eq!(
                        ba.len(),
                        count,
                        "pubgrub violations: {ba:?}\n{}",
                        side_by_side()
                    );
                    assert_eq!(
                        bb.len(),
                        count,
                        "resolvo violations: {bb:?}\n{}",
                        side_by_side()
                    );
                    assert_eq!(ba, bb, "{}", side_by_side());
                }
            }
            (Err(_), Err(_)) => {
                assert!(self.divergence.is_none(), "{}", side_by_side());
            }
            _ => {
                if self.divergence.is_none() {
                    panic!("{}", side_by_side());
                }
            }
        }
    }
}

fn key(pkg: &SelectedPackage) -> (String, String, String) {
    (
        pkg.cpn.to_string(),
        pkg.slot.map(|s| s.to_string()).unwrap_or_default(),
        pkg.version.to_string(),
    )
}

fn keys(plan: &Plan) -> BTreeSet<(String, String, String)> {
    plan.selected.iter().map(|s| key(&s.package)).collect()
}

fn keys_with_root(plan: &Plan) -> BTreeSet<OrderKey> {
    plan.selected
        .iter()
        .map(|s| {
            let (cpn, slot, version) = key(&s.package);
            (cpn, slot, version, s.package.merge_root)
        })
        .collect()
}

/// The plan's blocker violations as
/// `(owner, atom, owner_installed, sorted victims)`, sorted.
type BlockerKey = (String, String, bool, Vec<(String, bool)>);

fn blocker_violations(plan: &Plan) -> Vec<BlockerKey> {
    let mut out: Vec<_> = plan
        .violations
        .iter()
        .filter_map(|v| match v {
            Violation::Blocker(hit) => {
                let mut victims: Vec<(String, bool)> = hit
                    .victims
                    .iter()
                    .map(|victim| (victim.package.to_string(), victim.retained_installed))
                    .collect();
                victims.sort();
                Some((
                    hit.owner.to_string(),
                    hit.atom.to_string(),
                    hit.owner_installed,
                    victims,
                ))
            }
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// A held-back target flattened for comparison.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct HeldBackKey {
    package: String,
    selected: String,
    newest: String,
    blocked_by: Option<(String, String)>,
}

/// The plan's held-back targets, sorted.
fn held_back(plan: &Plan) -> Vec<HeldBackKey> {
    let mut out: Vec<_> = plan
        .violations
        .iter()
        .filter_map(|v| match v {
            Violation::HeldBack(hit) => Some(HeldBackKey {
                package: hit.package.to_string(),
                selected: hit.selected.to_string(),
                newest: hit.newest.to_string(),
                blocked_by: hit
                    .blocked_by
                    .as_ref()
                    .map(|(pkg, ver)| (pkg.to_string(), ver.to_string())),
            }),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

type OrderKey = (String, String, String, portage_solver::MergeRoot);

fn order_key(pkg: &SelectedPackage) -> OrderKey {
    let (cpn, slot, version) = key(pkg);
    (cpn, slot, version, pkg.merge_root)
}

fn order_keys(plan: &Plan) -> Vec<OrderKey> {
    plan.install_order.iter().map(order_key).collect()
}

/// The plan's labelled edges as identity triples, sorted.
fn edge_keys(plan: &Plan) -> Vec<(OrderKey, OrderKey, String)> {
    let mut edges: Vec<_> = plan
        .graph
        .iter()
        .map(|e| (order_key(&e.from), order_key(&e.to), e.class.to_string()))
        .collect();
    edges.sort();
    edges
}

/// A dependency edge imposes no order when Portage merges it after the parent.
fn relaxed(class: DepClass) -> bool {
    matches!(class, DepClass::Pdepend | DepClass::Idepend)
}

fn assert_order(plan: &Plan, backend: &str, check: OrderCheck) {
    // Every selected package appears exactly once in the order.
    let mut selected: Vec<_> = plan
        .selected
        .iter()
        .map(|s| order_key(&s.package))
        .collect();
    let mut ordered = order_keys(plan);
    selected.sort();
    ordered.sort();
    assert_eq!(
        ordered, selected,
        "{backend}: install_order must list the plan exactly once"
    );

    if check == OrderCheck::Exact {
        return;
    }
    let position: HashMap<_, _> = plan
        .install_order
        .iter()
        .enumerate()
        .map(|(i, p)| (order_key(p), i))
        .collect();

    for edge in &plan.graph {
        if relaxed(edge.class) {
            continue;
        }
        let (from, to) = (order_key(&edge.from), order_key(&edge.to));
        assert!(
            position[&to] < position[&from],
            "{backend}: {} must install before {} ({:?})",
            edge.to,
            edge.from,
            edge.class
        );
    }
}

fn cpn(name: &str) -> Cpn {
    let (category, package) = name.split_once('/').expect("category/package");
    Cpn::new(category, package)
}

fn any(name: &str) -> TargetSpec {
    TargetSpec::any_in(cpn(name), None)
}

fn any_slot(name: &str, slot: &str) -> TargetSpec {
    TargetSpec::any_in(cpn(name), Some(slot.into()))
}

fn target(name: &str, op: Operator, version: &str) -> TargetSpec {
    let set = portage_atom_pubgrub::PortageVersionSet::from_operator(
        op,
        false,
        Version::parse(version).unwrap(),
    );
    TargetSpec::in_range(cpn(name), None, set.as_ranges().clone())
}

fn dep(atom: &str) -> DepEntry {
    DepEntry::Atom(portage_atom::Dep::parse(atom).unwrap())
}

#[test]
fn differential_simple_chain() {
    Scenario::new("simple chain")
        .package(pkg("dev-libs/openssl-3.0.0", "0"))
        .package(pkg("dev-lang/rust-1.75.0", "0").deps(vec![dep(">=dev-libs/openssl-3.0.0")]))
        .target(any("dev-lang/rust"))
        .run();
}

#[test]
fn differential_three_deep_chain() {
    Scenario::new("three-deep chain")
        .package(pkg("dev-libs/c-1.0", "0"))
        .package(pkg("dev-libs/b-1.0", "0").deps(vec![dep("dev-libs/c")]))
        .package(pkg("dev-libs/a-1.0", "0").deps(vec![dep("dev-libs/b")]))
        .target(any("dev-libs/a"))
        .run();
}

#[test]
fn differential_version_operators() {
    for (op, version) in [
        (Operator::GreaterOrEqual, "2.0"),
        (Operator::Less, "2.0"),
        (Operator::Approximate, "1.2"),
        (Operator::Equal, "1.2.3"),
    ] {
        Scenario::new("version operator")
            .package(pkg("dev-libs/x-1.2.3", "0"))
            .package(pkg("dev-libs/x-2.0.0", "0"))
            .package(pkg("dev-libs/x-1.3.0", "0"))
            .package(
                pkg("app-misc/foo-1.0", "0").deps(vec![DepEntry::Atom(portage_atom::Dep {
                    cpn: cpn("dev-libs/x"),
                    op: Some(op),
                    version: Some(Version::parse(version).unwrap()),
                    ..portage_atom::Dep::parse("dev-libs/x").unwrap()
                })]),
            )
            .target(any("app-misc/foo"))
            .run();
    }
}

#[test]
fn differential_explicit_equal_target() {
    Scenario::new("explicit = target")
        .package(pkg("dev-lang/rust-1.75.0", "0"))
        .package(pkg("dev-lang/rust-1.76.0", "0"))
        .target(target("dev-lang/rust", Operator::Equal, "1.75.0"))
        .run();
}

#[test]
fn differential_target_version_range() {
    let v = |s: &str| Version::parse(s).unwrap();
    Scenario::new("target narrowed to a range")
        .package(pkg("dev-lang/rust-1.74.0", "0"))
        .package(pkg("dev-lang/rust-1.75.0", "0"))
        .package(pkg("dev-lang/rust-1.76.0", "0"))
        .target(TargetSpec::in_range(
            cpn("dev-lang/rust"),
            None,
            Ranges::between(v("1.75.0"), v("1.76.0")),
        ))
        .run();
}

#[test]
fn differential_two_slots_coexisting() {
    Scenario::new("two slots")
        .package(pkg("dev-lang/python-3.11.9", "3.11"))
        .package(pkg("dev-lang/python-3.12.4", "3.12"))
        .package(pkg("app-misc/old-1.0", "0").deps(vec![dep("dev-lang/python:3.11")]))
        .package(pkg("app-misc/new-1.0", "0").deps(vec![dep("dev-lang/python:3.12")]))
        .target(any("app-misc/old"))
        .target(any("app-misc/new"))
        .run();
}

#[test]
fn differential_unslotted_dep_picks_a_slot() {
    Scenario::new("unslotted dep, several slots")
        .package(pkg("dev-lang/python-3.11.9", "3.11"))
        .package(pkg("dev-lang/python-3.12.4", "3.12"))
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![dep("dev-lang/python")]))
        .target(any("app-misc/foo"))
        .run();
}

#[test]
fn differential_prefer_newest_slot() {
    for (knob, expected) in [(false, "3.11.9"), (true, "3.12.4")] {
        let scenario = Scenario::new("prefer newest slot")
            .package(pkg("dev-lang/python-3.11.9", "3.11"))
            .package(pkg("dev-lang/python-3.12.4", "3.12"))
            .package(pkg("app-misc/foo-1.0", "0").deps(vec![dep("dev-lang/python")]))
            .installed("dev-lang/python-3.11.9", "3.11", InstalledPolicy::Favor)
            .prefer_newest_slot(knob)
            .target(any("app-misc/foo"));
        scenario.run();
        let plan = scenario.resolvo().unwrap();
        let python = plan
            .selected
            .iter()
            .find(|s| s.package.cpn.package == "python")
            .expect("python is selected");
        assert_eq!(python.package.version.to_string(), expected, "knob={knob}");
    }
}

#[test]
fn differential_any_of() {
    Scenario::new("|| with one available")
        .package(pkg("dev-libs/b-1.0", "0"))
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![DepEntry::AnyOf(vec![
            dep("dev-libs/a"),
            dep("dev-libs/b"),
        ])]))
        .target(any("app-misc/foo"))
        .run();
    Scenario::new("|| with both available")
        .package(pkg("dev-libs/a-1.0", "0"))
        .package(pkg("dev-libs/b-1.0", "0"))
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![DepEntry::AnyOf(vec![
            dep("dev-libs/a"),
            dep("dev-libs/b"),
        ])]))
        .target(any("app-misc/foo"))
        .run();
}

#[test]
fn differential_any_of_prefers_a_branch_already_in_the_plan() {
    // adwaita-icon-theme and its -legacy split both list || ( gtk:4 librsvg:2 ) while gtk+:3 already
    // pulls librsvg: both groups take librsvg, neither holding the other on gtk:4.
    let any_of = || DepEntry::AnyOf(vec![dep("dev-libs/a"), dep("dev-libs/b")]);
    let scenario = Scenario::new("|| with a branch already in the plan")
        .package(pkg("dev-libs/a-1.0", "0"))
        .package(pkg("dev-libs/b-1.0", "0"))
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![dep("dev-libs/b"), any_of(), any_of()]))
        .target(any("app-misc/foo"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    assert!(
        !plan
            .selected
            .iter()
            .any(|s| s.package.cpn.to_string() == "dev-libs/a")
    );
}

#[test]
fn differential_use_conditional() {
    for on in [true, false] {
        Scenario::new("USE conditional")
            .package(pkg("dev-libs/openssl-3.0.0", "0"))
            .package(pkg("app-misc/foo-1.0", "0").iuse(&["ssl"]).deps(vec![
                DepEntry::UseConditional {
                    flag: "ssl".into(),
                    negate: false,
                    children: vec![dep("dev-libs/openssl")],
                },
            ]))
            .use_flag("ssl", on)
            .target(any("app-misc/foo"))
            .run();
    }
}

#[test]
fn differential_installed_favor() {
    for prefer_update in [false, true] {
        Scenario::new("installed Favor")
            .package(pkg("dev-lang/rust-1.75.0", "0"))
            .package(pkg("dev-lang/rust-1.76.0", "0"))
            .package(pkg("app-misc/foo-1.0", "0").deps(vec![dep("dev-lang/rust")]))
            .installed("dev-lang/rust-1.75.0", "0", InstalledPolicy::Favor)
            .prefer_update(prefer_update)
            .target(any("app-misc/foo"))
            .run();
    }
    Scenario::new("explicit target with Favor installed")
        .package(pkg("dev-lang/rust-1.75.0", "0"))
        .package(pkg("dev-lang/rust-1.76.0", "0"))
        .installed("dev-lang/rust-1.75.0", "0", InstalledPolicy::Favor)
        .target(any("dev-lang/rust"))
        .run();
}

#[test]
fn differential_installed_lock() {
    Scenario::new("Lock keeps the installed version")
        .package(pkg("dev-lang/rust-1.75.0", "0"))
        .package(pkg("dev-lang/rust-1.76.0", "0"))
        .installed("dev-lang/rust-1.75.0", "0", InstalledPolicy::Lock)
        .target(any("dev-lang/rust"))
        .run();
    Scenario::new("Lock against an unsatisfiable constraint")
        .package(pkg("dev-lang/rust-1.75.0", "0"))
        .installed("dev-lang/rust-1.75.0", "0", InstalledPolicy::Lock)
        .target(target("dev-lang/rust", Operator::GreaterOrEqual, "2.0"))
        .run();
}

#[test]
fn differential_blockers() {
    Scenario::new("weak blocker between two targets")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0"))
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(1)
        .run();
    Scenario::new("strong blocker between two targets")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!!app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0"))
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(1)
        .run();
    Scenario::new("blocker with no victim")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0"))
        .target(any("app-misc/a"))
        .expect_blocker_violations(0)
        .run();
    Scenario::new("version-constrained blocker not matched")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!<app-misc/b-2")]))
        .package(pkg("app-misc/b-2.0", "0"))
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(0)
        .run();
    Scenario::new("version-constrained blocker matched")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!<app-misc/b-3")]))
        .package(pkg("app-misc/b-2.0", "0"))
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(1)
        .run();
    Scenario::new("weak blocker excludes its own owner")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!app-misc/a")]))
        .target(any("app-misc/a"))
        .expect_blocker_violations(0)
        .run();
    Scenario::new("strong blocker hits its own owner")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!!app-misc/a")]))
        .target(any("app-misc/a"))
        .expect_blocker_violations(1)
        .run();
    Scenario::new("blocker against a retained installed package")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0"))
        .installed("app-misc/b-1.0", "0", InstalledPolicy::Favor)
        .target(any("app-misc/a"))
        .expect_blocker_violations(1)
        .run();
    Scenario::new("installed package's blocker against the plan")
        .package(pkg("app-misc/a-1.0", "0"))
        .installed_full(InstalledPackage {
            cpn: cpn("app-misc/b"),
            version: Version::parse("1.0").unwrap(),
            slot: Some(portage_atom::interner::Interned::intern("0")),
            policy: InstalledPolicy::Favor,
            active_use: vec![],
            iuse: vec![],
            blockers: vec![portage_atom::Dep::parse("!app-misc/a").unwrap()],
        })
        .target(any("app-misc/a"))
        .expect_blocker_violations(1)
        .run();
    Scenario::new("installed owner kept in the plan is not checked")
        .package(pkg("app-misc/a-1.0", "0"))
        .package(pkg("app-misc/b-1.0", "0"))
        .installed_full(InstalledPackage {
            cpn: cpn("app-misc/b"),
            version: Version::parse("1.0").unwrap(),
            slot: Some(portage_atom::interner::Interned::intern("0")),
            policy: InstalledPolicy::Favor,
            active_use: vec![],
            iuse: vec![],
            blockers: vec![portage_atom::Dep::parse("!app-misc/a").unwrap()],
        })
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(0)
        .run();
}

#[test]
fn differential_blockers_in_fixed_use_branches() {
    for (on, expected) in [(true, 1), (false, 0)] {
        Scenario::new("blocker under a fixed USE conditional")
            .package(pkg("app-misc/a-1.0", "0").iuse(&["ssl"]).rdepend(vec![
                DepEntry::UseConditional {
                    flag: "ssl".into(),
                    negate: false,
                    children: vec![dep("!app-misc/b")],
                },
            ]))
            .package(pkg("app-misc/b-1.0", "0"))
            .use_flag("ssl", on)
            .target(any("app-misc/a"))
            .target(any("app-misc/b"))
            .expect_blocker_violations(expected)
            .run();
    }
}

#[test]
fn differential_blockers_in_ceded_use_branch() {
    // Ceded with prefer off, but REQUIRED_USE forces it on: the decision is
    // read back from the plan (c is pulled only when ssl is on). The blocker
    // sits in a USE branch, so the shared report leaves it out.
    Scenario::new("blocker under a ceded flag the solver turns on")
        .package(
            pkg("app-misc/a-1.0", "0")
                .iuse(&["ssl"])
                .required_use(ru_flag("ssl", false))
                .rdepend(vec![DepEntry::UseConditional {
                    flag: "ssl".into(),
                    negate: false,
                    children: vec![dep("!app-misc/b"), dep("app-misc/c")],
                }]),
        )
        .package(pkg("app-misc/b-1.0", "0"))
        .package(pkg("app-misc/c-1.0", "0"))
        .cede("ssl", false)
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(0)
        .run();

    Scenario::new("blocker under a ceded flag left off")
        .package(pkg("app-misc/a-1.0", "0").iuse(&["ssl"]).rdepend(vec![
            DepEntry::UseConditional {
                flag: "ssl".into(),
                negate: false,
                children: vec![dep("!app-misc/b"), dep("app-misc/c")],
            },
        ]))
        .package(pkg("app-misc/b-1.0", "0"))
        .package(pkg("app-misc/c-1.0", "0"))
        .cede("ssl", false)
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_blocker_violations(0)
        .run();
}

#[test]
fn differential_slot_operator_bindings() {
    for atom in ["dev-libs/lib:=", "dev-libs/lib:0="] {
        let scenario = Scenario::new("slot-operator binding is reported")
            .package(pkg("dev-libs/lib-1.0", "0"))
            .package(pkg("app-misc/app-1.0", "0").deps(vec![dep(atom)]))
            .target(any("app-misc/app"));
        scenario.run();
        let pubgrub = scenario.pubgrub().unwrap();
        let resolvo = scenario.resolvo().unwrap();
        assert_eq!(
            pubgrub.slot_operator_bindings, resolvo.slot_operator_bindings,
            "{atom}"
        );
        let bindings = &pubgrub.slot_operator_bindings;
        assert_eq!(bindings.len(), 1, "{atom}: {bindings:?}");
        assert_eq!(bindings[0].parent.cpn.package.as_str(), "app");
        assert_eq!(bindings[0].target_cpn.package.as_str(), "lib");
        assert_eq!(bindings[0].slot.map(|s| s.to_string()), Some("0".into()));
        assert_eq!(bindings[0].operator, "=");
        let declared = bindings[0].declared_slot.map(|s| s.to_string());
        let expected = atom.contains(":0=").then(|| "0".to_string());
        assert_eq!(declared, expected, "{atom}");
    }
}

#[test]
fn differential_subslot_pins() {
    Scenario::new("explicit subslot pin selects its subslot")
        .package(pkg("dev-util/hip-7.2.0", "0").subslot("7.2"))
        .package(pkg("dev-util/hip-10.1.0", "0").subslot("10.1"))
        .package(pkg("dev-libs/rccl-7.2.0", "0").rdepend(vec![dep("dev-util/hip:0/7.2")]))
        .target(any("dev-libs/rccl"))
        .run();
    Scenario::new("a := binding pins the slot, not the subslot")
        .package(pkg("dev-util/hip-7.2.0", "0").subslot("7.2"))
        .package(pkg("dev-util/hip-10.1.0", "0").subslot("10.1"))
        .package(pkg("dev-libs/rccl-7.2.0", "0").rdepend(vec![dep("dev-util/hip:0/7.2=")]))
        .target(any("dev-libs/rccl"))
        .run();
}

#[test]
fn differential_implicit_subslot_defaults_to_slot() {
    // SLOT="0" with no sub-slot: PMS 7.2 makes the sub-slot the slot, so a
    // `:0/0` pin matches (virtual/libelf -> elfutils).
    Scenario::new("an implicit subslot matches the slot")
        .package(pkg("dev-libs/elfutils-0.193", "0"))
        .package(pkg("virtual/libelf-3-r1", "0").rdepend(vec![dep("dev-libs/elfutils:0/0")]))
        .target(any("virtual/libelf"))
        .run();
    // A declared sub-slot is still compared as declared, not as the slot.
    let scenario = Scenario::new("an explicit subslot is not the slot")
        .package(pkg("dev-libs/elfutils-0.193", "0"))
        .package(pkg("dev-libs/elfutils-0.194", "0").subslot("1.2"))
        .package(pkg("virtual/libelf-3-r1", "0").rdepend(vec![dep("dev-libs/elfutils:0/1.2")]))
        .target(any("virtual/libelf"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let elfutils = plan
        .selected
        .iter()
        .find(|s| s.package.cpn.package == "elfutils")
        .expect("elfutils is selected");
    assert_eq!(elfutils.package.version.to_string(), "0.194");
}

#[test]
fn differential_conditional_branch_inside_any_of() {
    // || ( a cond? ( || ( b c ) ) ): once a is chosen the conditional branch
    // must not require b (virtual/service-manager pulled runit next to openrc).
    let scenario = Scenario::new("|| with a conditional nested ||")
        .package(pkg("app-misc/a-1.0", "0"))
        .package(pkg("app-misc/b-1.0", "0"))
        .package(pkg("app-misc/c-1.0", "0"))
        .package(
            pkg("app-misc/foo-1.0", "0")
                .iuse(&["cond"])
                .deps(vec![DepEntry::AnyOf(vec![
                    dep("app-misc/a"),
                    DepEntry::UseConditional {
                        flag: "cond".into(),
                        negate: false,
                        children: vec![DepEntry::AnyOf(vec![dep("app-misc/b"), dep("app-misc/c")])],
                    },
                ])]),
        )
        .cede("cond", true)
        .target(any("app-misc/foo"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let selected: BTreeSet<String> = plan
        .selected
        .iter()
        .map(|s| s.package.cpn.to_string())
        .collect();
    assert!(!selected.contains("app-misc/b"), "{selected:?}");
    assert!(!selected.contains("app-misc/c"), "{selected:?}");

    // || ( a fixed? ( || ( b c ) ) ) with the flag fixed on: the nested ||
    // is a branch of the outer union, not a second requirement.
    let scenario = Scenario::new("|| with a fixed conditional nested ||")
        .package(pkg("app-misc/a-1.0", "0"))
        .package(pkg("app-misc/b-1.0", "0"))
        .package(pkg("app-misc/c-1.0", "0"))
        .package(
            pkg("app-misc/foo-1.0", "0")
                .iuse(&["cond"])
                .deps(vec![DepEntry::AnyOf(vec![
                    dep("app-misc/a"),
                    DepEntry::UseConditional {
                        flag: "cond".into(),
                        negate: false,
                        children: vec![DepEntry::AnyOf(vec![dep("app-misc/b"), dep("app-misc/c")])],
                    },
                ])]),
        )
        .use_flag("cond", true)
        .target(any("app-misc/a"))
        .target(any("app-misc/foo"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let selected: BTreeSet<String> = plan
        .selected
        .iter()
        .map(|s| s.package.cpn.to_string())
        .collect();
    assert!(!selected.contains("app-misc/b"), "{selected:?}");
    assert!(!selected.contains("app-misc/c"), "{selected:?}");
}

#[test]
fn differential_any_of_prefers_a_use_satisfied_installed_branch() {
    // portage-utils: openmp? ( || ( sys-devel/gcc:*[openmp] llvm-runtimes/openmp ) )
    // Both are installed, but gcc lacks openmp, so the llvm branch wins.
    let scenario = Scenario::new("|| prefers an installed branch whose USE dep holds")
        .package(pkg("sys-devel/gcc-15.2.0", "15").iuse(&["openmp"]))
        .package(pkg("llvm-runtimes/openmp-23.1.7", "0"))
        .package(
            pkg("app-portage/portage-utils-0.97.1", "0")
                .iuse(&["cond"])
                .rdepend(vec![DepEntry::UseConditional {
                    flag: "cond".into(),
                    negate: false,
                    children: vec![DepEntry::AnyOf(vec![
                        dep("sys-devel/gcc:*[openmp]"),
                        dep("llvm-runtimes/openmp"),
                    ])],
                }]),
        )
        .installed_full(InstalledPackage {
            cpn: cpn("sys-devel/gcc"),
            version: Version::parse("15.2.0").unwrap(),
            slot: Some("15".into()),
            policy: InstalledPolicy::Favor,
            active_use: vec![],
            iuse: vec!["openmp".into()],
            blockers: vec![],
        })
        .installed("llvm-runtimes/openmp-23.1.7", "0", InstalledPolicy::Favor)
        .use_flag("cond", true)
        .use_flag("openmp", false)
        .target(any("app-portage/portage-utils"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let selected: BTreeSet<String> = plan
        .selected
        .iter()
        .map(|s| s.package.cpn.to_string())
        .collect();
    assert!(selected.contains("llvm-runtimes/openmp"), "{selected:?}");
    assert!(!selected.contains("sys-devel/gcc"), "{selected:?}");
}

#[test]
fn differential_kept_installed_runtime_only() {
    for prefer_update in [false, true] {
        for with_bdeps in [false, true] {
            Scenario::new("kept installed lists runtime deps only")
                .package(pkg("dev-build/tool-1.0", "0"))
                .package(pkg("dev-libs/runtime-1.0", "0"))
                .package(
                    pkg("app-misc/app-1.0", "0")
                        .rdepend(vec![dep("dev-libs/runtime")])
                        .bdepend(vec![dep("dev-build/tool")]),
                )
                .installed("app-misc/app-1.0", "0", InstalledPolicy::Favor)
                .prefer_update(prefer_update)
                .with_bdeps(with_bdeps)
                .target(any("app-misc/app"))
                .run();
        }
    }
}

#[test]
fn differential_unoffered_installed_dependency() {
    for (prefer_update, expected) in [(false, "2.0"), (true, "1.0")] {
        let scenario = Scenario::new("unoffered installed dependency")
            .package(pkg("app-admin/pass-1.0", "0").rdepend(vec![dep("app-text/tree")]))
            .package(pkg("app-text/tree-1.0", "0"))
            .installed("app-text/tree-2.0", "0", InstalledPolicy::Favor)
            .prefer_update(prefer_update)
            .target(any("app-admin/pass"));
        scenario.run();
        let plan = scenario.resolvo().unwrap();
        let tree = plan
            .selected
            .iter()
            .find(|s| s.package.cpn.package == "tree")
            .expect("tree is selected");
        assert_eq!(
            tree.package.version.to_string(),
            expected,
            "prefer_update={prefer_update}"
        );
    }
}

#[test]
fn differential_unoffered_installed_root_target() {
    Scenario::new("unoffered installed root target")
        .package(pkg("app-text/tree-1.0", "0"))
        .installed("app-text/tree-2.0", "0", InstalledPolicy::Favor)
        .target(any("app-text/tree"))
        .run();
}

#[test]
fn differential_rebuild_tree_expands_build_deps() {
    Scenario::new("rebuild tree expands build deps")
        .package(pkg("dev-build/tool-1.0", "0"))
        .package(pkg("app-misc/app-1.0", "0").bdepend(vec![dep("dev-build/tool")]))
        .installed("app-misc/app-1.0", "0", InstalledPolicy::Rebuild)
        .rebuild_tree(true)
        .target(any("app-misc/app"))
        .run();
}

#[test]
fn differential_installed_favor_rebuild_tree() {
    let scenario = Scenario::new("installed Favor under rebuild_tree")
        .package(pkg("dev-build/tool-1.0", "0"))
        .package(pkg("dev-libs/runtime-1.0", "0"))
        .package(
            pkg("app-misc/app-1.0", "0")
                .rdepend(vec![dep("dev-libs/runtime")])
                .bdepend(vec![dep("dev-build/tool")]),
        )
        .installed("app-misc/app-1.0", "0", InstalledPolicy::Favor)
        .rebuild_tree(true)
        .target(any("app-misc/app"))
        .expect_divergence(
            "pubgrub keeps the installed version (runtime deps only) under rebuild_tree; resolvo rebuilds the full closure",
        );
    scenario.run();
    let selects =
        |plan: &Plan, name: &str| plan.selected.iter().any(|s| s.package.cpn.package == name);
    let pubgrub = scenario.pubgrub().unwrap();
    let resolvo = scenario.resolvo().unwrap();
    assert!(
        !selects(&pubgrub, "tool"),
        "pubgrub keeps the installed twin"
    );
    assert!(
        selects(&resolvo, "tool"),
        "resolvo expands the rebuild closure"
    );
}

#[test]
fn differential_dropped_hard_dep() {
    let scenario = Scenario::new("missing hard dep")
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![dep("dev-libs/missing")]))
        .target(any("app-misc/foo"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(
            plan.dropped_deps
                .iter()
                .any(|d| d.cpn == cpn("dev-libs/missing")),
            "{:?}",
            plan.dropped_deps
        );
    }
}

#[test]
fn differential_dropped_dep_carries_its_version_set() {
    let scenario = Scenario::new("dropped dep keeps its version range")
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![dep(">=dev-libs/missing-2")]))
        .target(any("app-misc/foo"));
    scenario.run();
    let expected = Ranges::higher_than(Version::parse("2").unwrap());
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        let dep = plan
            .dropped_deps
            .iter()
            .find(|d| d.cpn == cpn("dev-libs/missing"))
            .unwrap_or_else(|| panic!("missing dropped dep: {:?}", plan.dropped_deps));
        assert_eq!(dep.slot, None);
        assert_eq!(dep.version_set, expected);
        assert!(dep.alternatives.is_empty());
    }
}

#[test]
fn differential_or_branch_unknown_is_dropped() {
    let scenario = Scenario::new("|| with an unknown branch")
        .package(pkg("dev-libs/b-1.0", "0"))
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![DepEntry::AnyOf(vec![
            dep("dev-libs/a"),
            dep("dev-libs/b"),
        ])]))
        .target(any("app-misc/foo"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(plan.selected.iter().any(|s| s.package.cpn.package == "b"));
        // `a` has an available sibling, so it is not a genuine drop.
        assert!(
            !plan.dropped_deps.iter().any(|d| d.cpn == cpn("dev-libs/a")),
            "{:?}",
            plan.dropped_deps
        );
    }
}

#[test]
fn differential_unsat() {
    Scenario::new("missing target version")
        .package(pkg("app-misc/foo-1.0", "0"))
        .target(target("app-misc/foo", Operator::GreaterOrEqual, "2.0"))
        .run();
}

// ---- REQUIRED_USE over ceded flags ----
//
// The scenarios mirror pubgrub's `required_use_*` tests: `app-misc/a` declares
// the four flags and pulls `dev-libs/p<flag>` when a flag is on. The harness
// gives both backends one global UseConfig, so flags are ceded globally.

fn ru_flag(name: &str, negated: bool) -> RequiredUse {
    RequiredUse::Flag {
        name: name.into(),
        negated,
    }
}

fn ru_cond(name: &str, negated: bool, entries: Vec<RequiredUse>) -> RequiredUse {
    RequiredUse::UseConditional {
        flag: name.into(),
        negated,
        entries,
    }
}

fn markers(plan: &Plan) -> BTreeSet<String> {
    plan.selected
        .iter()
        .filter(|s| {
            s.package.cpn.category.as_str() == "dev-libs" && s.package.cpn.package.starts_with('p')
        })
        .map(|s| s.package.cpn.package.to_string())
        .collect()
}

fn required_use_scenario(
    name: &'static str,
    ru: RequiredUse,
    prefer: &[(&str, bool)],
    fixed: &[(&str, bool)],
) -> Scenario {
    let mut scenario = Scenario::new(name);
    for f in ["w", "x", "y", "z"] {
        scenario = scenario.package(pkg(&format!("dev-libs/p{f}-1.0"), "0"));
    }
    scenario = scenario.package(
        pkg("app-misc/a-1.0", "0")
            .iuse(&["w", "x", "y", "z"])
            .rdepend(
                DepEntry::parse(
                    "w? ( dev-libs/pw ) x? ( dev-libs/px ) y? ( dev-libs/py ) z? ( dev-libs/pz )",
                )
                .unwrap(),
            )
            .required_use(ru),
    );
    for (flag, p) in prefer {
        scenario = scenario.cede(flag, *p);
    }
    for (flag, on) in fixed {
        scenario = scenario.use_flag(flag, *on);
    }
    scenario.target(any("app-misc/a"))
}

fn run_required_use(
    name: &'static str,
    ru: RequiredUse,
    prefer: &[(&str, bool)],
    fixed: &[(&str, bool)],
) -> BTreeSet<String> {
    let scenario = required_use_scenario(name, ru, prefer, fixed);
    scenario.run();
    markers(&scenario.resolvo().unwrap())
}

#[test]
fn differential_required_use_exactly_one_picks_one() {
    let got = run_required_use(
        "^^ picks one",
        RequiredUse::ExactlyOne(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("x", false), ("y", false)],
        &[],
    );
    assert_eq!(got.len(), 1, "exactly one marker, got {got:?}");
}

#[test]
fn differential_required_use_any_of_enables_at_least_one() {
    let got = run_required_use(
        "|| enables at least one",
        RequiredUse::AnyOf(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("x", false), ("y", false)],
        &[],
    );
    assert!(!got.is_empty(), "at least one marker, got {got:?}");
}

#[test]
fn differential_required_use_at_most_one_caps_preferences() {
    // Both flags prefer on, so flipping either one is equally good: a genuine
    // tie, resolved in favour of the first-listed operand on both backends.
    let scenario = required_use_scenario(
        "?? caps preferences",
        RequiredUse::AtMostOne(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("x", true), ("y", true)],
        &[],
    );
    scenario.run();
    let got = markers(&scenario.resolvo().unwrap());
    assert_eq!(
        got,
        ["px".to_string()].into(),
        "first-listed wins, got {got:?}"
    );
    // The tie is resolved by the exclusion union's literal order, not by a
    // HashMap seed: fresh providers must all keep the same flag.
    for _ in 0..50 {
        assert_eq!(markers(&scenario.resolvo().unwrap()), got);
    }
}

#[test]
fn differential_required_use_exactly_one_keeps_first_preferred() {
    // ^^ is || plus the pairwise exclusions, so its tie also keeps the first.
    let scenario = required_use_scenario(
        "^^ keeps the first preferred",
        RequiredUse::ExactlyOne(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("x", true), ("y", true)],
        &[],
    );
    scenario.run();
    assert_eq!(
        markers(&scenario.resolvo().unwrap()),
        ["px".to_string()].into()
    );
}

#[test]
fn differential_required_use_conditional_forces_consequent() {
    let got = run_required_use(
        "guard forces consequent",
        ru_cond("x", false, vec![ru_flag("y", false)]),
        &[("x", true), ("y", false)],
        &[],
    );
    assert!(got.contains("px"), "x on, got {got:?}");
    assert!(got.contains("py"), "y forced on, got {got:?}");
}

#[test]
fn differential_required_use_exactly_one_with_fixed_on_disables_rest() {
    let got = run_required_use(
        "^^ with a fixed-on flag",
        RequiredUse::ExactlyOne(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("y", true)],
        &[("x", true)],
    );
    assert!(got.contains("px"), "x fixed on, got {got:?}");
    assert!(!got.contains("py"), "y must be off, got {got:?}");
}

#[test]
fn differential_required_use_preference_kept_when_unconstrained() {
    let got = run_required_use(
        "|| keeps preference",
        RequiredUse::AnyOf(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("x", true), ("y", false)],
        &[],
    );
    assert!(got.contains("px"), "x preferred on, got {got:?}");
    assert!(
        !got.contains("py"),
        "y keeps its preferred off, got {got:?}"
    );
}

#[test]
fn differential_required_use_exactly_one_keeps_preferred_not_first() {
    let got = run_required_use(
        "^^ keeps the preferred, not the first",
        RequiredUse::ExactlyOne(vec![ru_flag("x", false), ru_flag("y", false)]),
        &[("x", false), ("y", true)],
        &[],
    );
    assert!(got.contains("py"), "preferred y kept, got {got:?}");
    assert!(!got.contains("px"), "x not gratuitously on, got {got:?}");
}

#[test]
fn differential_required_use_any_of_keeps_preferred_no_extra() {
    let got = run_required_use(
        "|| keeps preferred, no extra",
        RequiredUse::AnyOf(vec![
            ru_flag("x", false),
            ru_flag("y", false),
            ru_flag("z", false),
        ]),
        &[("x", false), ("y", false), ("z", true)],
        &[],
    );
    assert!(got.contains("pz"), "preferred z kept, got {got:?}");
    assert!(
        !got.contains("px") && !got.contains("py"),
        "no extra flips, got {got:?}"
    );
}

#[test]
fn differential_required_use_nested_exactly_one_under_guard() {
    let got = run_required_use(
        "^^ under a guard",
        ru_cond(
            "x",
            false,
            vec![RequiredUse::ExactlyOne(vec![
                ru_flag("y", false),
                ru_flag("z", false),
            ])],
        ),
        &[("x", true), ("y", false), ("z", false)],
        &[],
    );
    assert!(got.contains("px"), "x kept on, got {got:?}");
    let yz = got.iter().filter(|n| *n == "py" || *n == "pz").count();
    assert_eq!(yz, 1, "exactly one of y/z, got {got:?}");
}

#[test]
fn differential_required_use_nested_group_inert_when_guard_off() {
    let got = run_required_use(
        "nested group, guard off",
        ru_cond(
            "x",
            false,
            vec![RequiredUse::ExactlyOne(vec![
                ru_flag("y", false),
                ru_flag("z", false),
            ])],
        ),
        &[("x", false), ("y", false), ("z", false)],
        &[],
    );
    assert!(got.is_empty(), "guard off forces nothing, got {got:?}");
}

#[test]
fn differential_required_use_nested_conditional_fixed_inner_guard() {
    let got = run_required_use(
        "nested guard, fixed inner",
        ru_cond(
            "x",
            false,
            vec![ru_cond("y", false, vec![ru_flag("z", false)])],
        ),
        &[("x", true), ("z", false)],
        &[("y", true)],
    );
    assert!(
        got.contains("px") && got.contains("py"),
        "x,y on, got {got:?}"
    );
    assert!(got.contains("pz"), "z forced on, got {got:?}");
}

#[test]
fn differential_required_use_doubly_ceded_chain_forces_consequent() {
    let got = run_required_use(
        "double chain forces z",
        ru_cond(
            "x",
            false,
            vec![ru_cond("y", false, vec![ru_flag("z", false)])],
        ),
        &[("x", true), ("y", true), ("z", false)],
        &[],
    );
    assert!(
        got.contains("px") && got.contains("py"),
        "guards kept, got {got:?}"
    );
    assert!(got.contains("pz"), "z forced on, got {got:?}");
}

#[test]
fn differential_required_use_doubly_ceded_chain_inactive_guard_no_flip() {
    let got = run_required_use(
        "double chain, inactive guard",
        ru_cond(
            "x",
            false,
            vec![ru_cond("y", false, vec![ru_flag("z", false)])],
        ),
        &[("x", true), ("y", false), ("z", false)],
        &[],
    );
    assert!(got.contains("px"), "x kept on, got {got:?}");
    assert!(
        !got.contains("py") && !got.contains("pz"),
        "no flips, got {got:?}"
    );
}

#[test]
fn differential_required_use_chain_negated_inner_guard() {
    let got = run_required_use(
        "negated inner guard",
        ru_cond(
            "x",
            false,
            vec![ru_cond("y", true, vec![ru_flag("z", false)])],
        ),
        &[("x", true), ("y", false), ("z", false)],
        &[],
    );
    assert!(got.contains("px"), "x kept on, got {got:?}");
    assert!(!got.contains("py"), "y not gratuitously on, got {got:?}");
    assert!(got.contains("pz"), "z forced on, got {got:?}");
}

#[test]
fn differential_required_use_triple_ceded_chain() {
    let got = run_required_use(
        "triple chain",
        ru_cond(
            "w",
            false,
            vec![ru_cond(
                "x",
                false,
                vec![ru_cond("y", false, vec![ru_flag("z", false)])],
            )],
        ),
        &[("w", true), ("x", true), ("y", true), ("z", false)],
        &[],
    );
    assert!(
        got.contains("pw") && got.contains("px") && got.contains("py"),
        "guards kept, got {got:?}"
    );
    assert!(got.contains("pz"), "z forced on, got {got:?}");
}

#[test]
fn differential_required_use_chain_fixed_false_body_escapes_guard() {
    let got = run_required_use(
        "fixed false body escapes",
        ru_cond(
            "x",
            false,
            vec![ru_cond("y", false, vec![ru_flag("z", false)])],
        ),
        &[("x", true), ("y", true)],
        &[("z", false)],
    );
    assert!(!got.contains("pz"), "z is fixed off, got {got:?}");
    let guards = got.iter().filter(|n| *n == "px" || *n == "py").count();
    assert_eq!(guards, 1, "exactly one guard escapes, got {got:?}");
}

#[test]
fn differential_required_use_any_of_under_ceded_chain() {
    let got = run_required_use(
        "|| under a ceded chain",
        ru_cond(
            "x",
            false,
            vec![ru_cond(
                "y",
                false,
                vec![RequiredUse::AnyOf(vec![
                    ru_flag("w", false),
                    ru_flag("z", false),
                ])],
            )],
        ),
        &[("w", false), ("x", true), ("y", true), ("z", false)],
        &[],
    );
    assert!(
        got.contains("px") && got.contains("py"),
        "guards kept, got {got:?}"
    );
    let wz = got.iter().filter(|n| *n == "pw" || *n == "pz").count();
    assert!(wz >= 1, "at least one of w/z, got {got:?}");
}

#[test]
fn differential_required_use_at_most_one_under_ceded_chain() {
    let got = run_required_use(
        "?? under a ceded chain",
        ru_cond(
            "x",
            false,
            vec![ru_cond(
                "y",
                false,
                vec![RequiredUse::AtMostOne(vec![
                    ru_flag("w", false),
                    ru_flag("z", false),
                ])],
            )],
        ),
        &[("w", true), ("x", true), ("y", true), ("z", true)],
        &[],
    );
    assert!(
        got.contains("px") && got.contains("py"),
        "guards kept, got {got:?}"
    );
    let wz = got.iter().filter(|n| *n == "pw" || *n == "pz").count();
    assert!(wz <= 1, "at most one of w/z, got {got:?}");
}

#[test]
fn differential_required_use_nested_at_most_one_under_guard() {
    let got = run_required_use(
        "?? under a guard",
        ru_cond(
            "x",
            false,
            vec![RequiredUse::AtMostOne(vec![
                ru_flag("y", false),
                ru_flag("z", false),
            ])],
        ),
        &[("x", true), ("y", true), ("z", true)],
        &[],
    );
    assert!(got.contains("px"), "x kept on, got {got:?}");
    let yz = got.iter().filter(|n| *n == "py" || *n == "pz").count();
    assert!(yz <= 1, "at most one of y/z, got {got:?}");
}

#[test]
fn differential_required_use_of_fixed_flags_never_constrains_the_solve() {
    // ^^ ( x y ) with both flags fixed off is unsatisfiable, but with nothing
    // ceded the fact is not encoded: the plan matches the same repo without it.
    let build = |with_ru: bool| {
        let mut scenario = Scenario::new("fixed REQUIRED_USE");
        if with_ru {
            scenario = scenario.package(pkg("app-misc/a-1.0", "0").iuse(&["x", "y"]).required_use(
                RequiredUse::ExactlyOne(vec![ru_flag("x", false), ru_flag("y", false)]),
            ));
        } else {
            scenario = scenario.package(pkg("app-misc/a-1.0", "0").iuse(&["x", "y"]));
        }
        scenario = scenario.target(any("app-misc/a"));
        scenario.run();
        keys(&scenario.resolvo().unwrap())
    };
    assert_eq!(
        build(true),
        build(false),
        "fixed REQUIRED_USE must not change the solution"
    );
}

#[test]
fn differential_required_use_ceded_flags_are_reported() {
    // x is ceded preferring off but REQUIRED_USE forces it on: reported as
    // flipped. q is ceded but referenced nowhere: no decision, not reported.
    let scenario = required_use_scenario(
        "ceded flags reported",
        RequiredUse::All(vec![ru_flag("x", false)]),
        &[("x", false), ("q", true)],
        &[],
    );
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    assert_eq!(plan.ceded_flags.len(), 1, "{:?}", plan.ceded_flags);
    let ceded = &plan.ceded_flags[0];
    assert_eq!(ceded.cpn, cpn("app-misc/a"));
    assert_eq!(ceded.flag.as_str(), "x");
    assert!(ceded.value, "x was forced on");
    assert!(ceded.flipped, "x differs from its preferred off");
}

/// (cpn, version, upgrade_to, required_enabled, required_disabled, required_by)
type UseRequirementKey = (
    String,
    String,
    Option<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
);

/// The USE requirements both backends derive, in a comparable shape.
fn use_requirements(plan: &Plan) -> BTreeSet<UseRequirementKey> {
    plan.use_flag_requirements
        .iter()
        .map(|r| {
            let flags = |set: &[portage_atom::interner::Interned<
                portage_atom::interner::DefaultInterner,
            >]| { set.iter().map(|f| f.as_str().to_string()).collect() };
            (
                r.cpn.to_string(),
                r.version.to_string(),
                r.upgrade_to.as_ref().map(|v| v.to_string()),
                flags(&r.required_enabled),
                flags(&r.required_disabled),
                r.required_by.clone(),
            )
        })
        .collect()
}

/// Assert both backends derive the same USE requirements for a scenario.
fn compare_use_requirements(scenario: &Scenario) -> BTreeSet<UseRequirementKey> {
    scenario.run();
    let pubgrub = use_requirements(&scenario.pubgrub().unwrap());
    let resolvo = use_requirements(&scenario.resolvo().unwrap());
    assert_eq!(
        pubgrub, resolvo,
        "USE requirements diverged for {:?}",
        scenario.name
    );
    resolvo
}

#[test]
fn differential_use_dep_requirement_reported() {
    let scenario = Scenario::new("USE-dep requirement")
        .package(pkg("dev-libs/b-1.0", "0").iuse(&["flag"]))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b[flag]")]))
        .target(any("app-misc/a"));
    let reqs = compare_use_requirements(&scenario);
    let b = reqs
        .iter()
        .find(|r| r.0 == "dev-libs/b")
        .expect("b has a requirement");
    assert_eq!(b.3, vec!["flag".to_string()]);
}

#[test]
fn differential_use_dep_not_needed_when_iuse_default_on() {
    let scenario = Scenario::new("USE-dep satisfied by IUSE default")
        .package(
            pkg("dev-libs/b-1.0", "0")
                .iuse(&["flag"])
                .iuse_default("flag", IUseDefault::Enabled),
        )
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b[flag]")]))
        .target(any("app-misc/a"));
    let reqs = compare_use_requirements(&scenario);
    assert!(reqs.iter().all(|r| r.3.is_empty()), "{reqs:?}");
}

#[test]
fn differential_use_dep_not_needed_when_config_enables() {
    let scenario = Scenario::new("USE-dep satisfied by the config")
        .package(pkg("dev-libs/b-1.0", "0").iuse(&["flag"]))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b[flag]")]))
        .use_flag("flag", true)
        .target(any("app-misc/a"));
    let reqs = compare_use_requirements(&scenario);
    assert!(reqs.iter().all(|r| r.3.is_empty()), "{reqs:?}");
}

fn installed_b(active_use: Vec<&str>) -> InstalledPackage {
    InstalledPackage {
        cpn: cpn("dev-libs/b"),
        version: Version::parse("1.0").unwrap(),
        slot: Some("0".into()),
        policy: InstalledPolicy::Favor,
        active_use: active_use.into_iter().map(Into::into).collect(),
        iuse: vec!["flag".into()],
        blockers: vec![],
    }
}

#[test]
fn differential_use_dep_requirement_for_installed_target() {
    let scenario = Scenario::new("installed target USE-dep")
        .package(pkg("dev-libs/b-1.0", "0").iuse(&["flag"]))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b[flag]")]))
        .installed_full(installed_b(vec![]))
        .target(any("app-misc/a"));
    let reqs = compare_use_requirements(&scenario);
    let b = reqs
        .iter()
        .find(|r| r.0 == "dev-libs/b")
        .expect("b must be flagged for rebuild");
    assert_eq!(b.3, vec!["flag".to_string()]);
}

#[test]
fn differential_use_dep_installed_target_satisfied() {
    let scenario = Scenario::new("installed target USE-dep satisfied")
        .package(pkg("dev-libs/b-1.0", "0").iuse(&["flag"]))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b[flag]")]))
        .installed_full(installed_b(vec!["flag"]))
        .target(any("app-misc/a"));
    let reqs = compare_use_requirements(&scenario);
    assert!(
        reqs.iter().all(|r| r.0 != "dev-libs/b"),
        "no rebuild when the USE dep holds: {reqs:?}"
    );
}

#[test]
fn differential_use_dep_from_new_parent_on_installed_target() {
    // a-2.0 BDEPENDs `b[flag(-)?]`; b is installed built without `flag` while
    // the config has `flag` on. The requirement must still be raised.
    let scenario = Scenario::new("new parent USE-dep on installed target")
        .package(pkg("dev-libs/b-1.0", "0").iuse(&["flag"]))
        .package(pkg("app-misc/a-1.0", "0"))
        .package(
            pkg("app-misc/a-2.0", "0")
                .iuse(&["flag"])
                .bdepend(vec![dep("dev-libs/b[flag(-)?]")]),
        )
        .installed("app-misc/a-1.0", "0", InstalledPolicy::Favor)
        .installed_full(installed_b(vec![]))
        .use_flag("flag", true)
        .target(any("app-misc/a"));
    let reqs = compare_use_requirements(&scenario);
    let b = reqs
        .iter()
        .find(|r| r.0 == "dev-libs/b")
        .expect("b must be flagged for rebuild");
    assert_eq!(b.3, vec!["flag".to_string()]);
}

// Not differential: pubgrub upgrades the installed target during the solve
// here, so the two plans already differ before the post-solve pass.
#[test]
fn use_dep_upgrade_to_for_installed_target() {
    let scenario = Scenario::new("USE-dep upgrades an installed target")
        .package(pkg("dev-libs/b-1.0", "0").iuse(&["flag"]))
        .package(pkg("dev-libs/b-2.0", "0").iuse(&["flag"]))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b[flag]")]))
        .installed_full(installed_b(vec![]))
        .target(any("app-misc/a"));
    let reqs = use_requirements(&scenario.resolvo().unwrap());
    let b = reqs
        .iter()
        .find(|r| r.0 == "dev-libs/b")
        .expect("b flagged");
    assert_eq!(
        b.2,
        Some("2.0".to_string()),
        "upgrade_to names the newer version"
    );
}

/// a-1.0 using ssl pulls b; used by the kept-twin scenarios below.
fn kept_twin_scenario(name: &'static str, policy: InstalledPolicy) -> Scenario {
    Scenario::new(name)
        .package(pkg("dev-libs/b-1.0", "0"))
        .package(pkg("app-misc/a-1.0", "0").iuse(&["ssl"]).rdepend(vec![
            DepEntry::UseConditional {
                flag: "ssl".into(),
                negate: false,
                children: vec![dep("dev-libs/b")],
            },
        ]))
        .installed_full(InstalledPackage {
            cpn: cpn("app-misc/a"),
            version: Version::parse("1.0").unwrap(),
            slot: Some("0".into()),
            policy,
            active_use: vec![],
            iuse: vec!["ssl".into()],
            blockers: vec![],
        })
        .cede("ssl", true)
}

#[test]
fn differential_kept_twin_ignores_ceded_flags() {
    // a is only a dependency, so it stays kept and its built USE (ssl off)
    // wins over the global cede.
    let scenario = kept_twin_scenario("kept twin ignores ceded flags", InstalledPolicy::Favor)
        .package(pkg("app-misc/c-1.0", "0").rdepend(vec![dep("app-misc/a")]))
        .target(any("app-misc/c"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(plan.ceded_flags.is_empty(), "{:?}", plan.ceded_flags);
        assert!(
            !plan.selected.iter().any(|s| s.package.cpn.package == "b"),
            "a kept twin must not pull a ceded-flag dep"
        );
    }
}

#[test]
fn differential_named_target_keeps_twin() {
    let scenario = kept_twin_scenario("named target kept twin", InstalledPolicy::Favor)
        .target(any("app-misc/a"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(plan.ceded_flags.is_empty(), "{:?}", plan.ceded_flags);
        assert!(
            !plan.selected.iter().any(|s| s.package.cpn.package == "b"),
            "a kept twin must not pull a ceded-flag dep"
        );
    }
}

#[test]
fn differential_named_target_lock_keeps_twin() {
    // Lock pins the installed twin even for a named target.
    let scenario =
        kept_twin_scenario("named target locked", InstalledPolicy::Lock).target(any("app-misc/a"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(plan.ceded_flags.is_empty(), "{:?}", plan.ceded_flags);
        assert!(
            !plan.selected.iter().any(|s| s.package.cpn.package == "b"),
            "a locked twin keeps its built USE"
        );
    }
}

#[test]
fn differential_cross_rdeps_drops_target_depend() {
    let scenario = |rdeps: bool| {
        Scenario::new("cross --root-deps=rdeps drops a target DEPEND")
            .package(pkg("dev-build/buildtool-1.0", "0"))
            .package(pkg("sys-libs/runlib-1.0", "0"))
            .package(
                pkg("app-misc/leaf-1.0", "0")
                    .deps(vec![dep("dev-build/buildtool")])
                    .rdepend(vec![dep("sys-libs/runlib")]),
            )
            .cross(true)
            .root_deps_rdeps(rdeps)
            .target(any("app-misc/leaf"))
    };
    let with_rdeps = scenario(true);
    with_rdeps.run();
    for plan in [with_rdeps.pubgrub().unwrap(), with_rdeps.resolvo().unwrap()] {
        let names: BTreeSet<_> = keys(&plan).into_iter().map(|(cpn, _, _)| cpn).collect();
        assert_eq!(
            names,
            BTreeSet::from(["app-misc/leaf".to_string(), "sys-libs/runlib".to_string()]),
            "rdeps drops DEPEND and keeps RDEPEND"
        );
    }
    let without = scenario(false);
    without.run();
    for plan in [without.pubgrub().unwrap(), without.resolvo().unwrap()] {
        assert!(
            keys(&plan)
                .iter()
                .any(|(cpn, _, _)| cpn == "dev-build/buildtool"),
            "without rdeps the target DEPEND stays"
        );
    }
}

#[test]
fn differential_host_installed_satisfies_cross_idepend() {
    let scenario = Scenario::new("host-satisfied cross IDEPEND is not built")
        .package(pkg("sys-apps/locale-gen-1.0", "0"))
        .package(pkg("sys-libs/glibc-1.0", "0").idepend(vec![dep("sys-apps/locale-gen")]))
        .host_installed("sys-apps/locale-gen-1.0", "0")
        .cross(true)
        .target(any("sys-libs/glibc"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(
            !keys(&plan)
                .iter()
                .any(|(cpn, _, _)| cpn == "sys-apps/locale-gen"),
            "a host-satisfied IDEPEND must not be built"
        );
    }
}

#[test]
fn differential_host_installed_satisfies_cross_bdepend() {
    let scenario = Scenario::new("host-satisfied cross BDEPEND is not built")
        .package(pkg("dev-build/b-1.0", "0"))
        .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b")]))
        .host_installed("dev-build/b-1.0", "0")
        .cross(true)
        .host_build_deps(true)
        .target(any("app-misc/a"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(
            !keys(&plan).iter().any(|(cpn, _, _)| cpn == "dev-build/b"),
            "a host-satisfied BDEPEND must not be built"
        );
    }
}

#[test]
fn differential_cross_target_build_pulls_unsatisfied_bdepend() {
    // No host entry for b: BDEPEND must schedule a Host-root b, never a
    // target-sysroot one.
    let scenario = Scenario::new("unsatisfied cross BDEPEND lands on the host")
        .package(pkg("dev-build/b-1.0", "0"))
        .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b")]))
        .cross(true)
        .host_build_deps(true)
        .target(any("app-misc/a"))
        .compare_roots();
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(
            keys_with_root(&plan).iter().any(|(cpn, _, _, root)| {
                cpn == "dev-build/b" && *root == portage_solver::MergeRoot::Host
            }),
            "an unsatisfied BDEPEND is scheduled onto the host root"
        );
        assert!(
            plan.graph.iter().any(|e| e.class == DepClass::Bdepend
                && e.from.cpn.package == "a"
                && e.to.cpn.package == "b"
                && e.to.merge_root == portage_solver::MergeRoot::Host),
            "the BDEPEND edge must end at the host root: {:?}",
            plan.graph
        );
    }
}

#[test]
fn differential_same_cpn_at_both_roots() {
    // b is a runtime dep (target sysroot) and a build dep (host) of a, so the
    // same cpn has to be selectable at both roots in one solution.
    let scenario = Scenario::new("same cpn selected at host and target")
        .package(pkg("dev-build/b-1.0", "0"))
        .package(
            pkg("app-misc/a-1.0", "0")
                .rdepend(vec![dep("dev-build/b")])
                .bdepend(vec![dep("dev-build/b")]),
        )
        .cross(true)
        .host_build_deps(true)
        .target(any("app-misc/a"))
        .compare_roots();
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        let roots: BTreeSet<_> = keys_with_root(&plan)
            .into_iter()
            .filter(|(cpn, _, _, _)| cpn == "dev-build/b")
            .map(|(_, _, _, root)| root)
            .collect();
        assert_eq!(
            roots,
            BTreeSet::from([
                portage_solver::MergeRoot::Host,
                portage_solver::MergeRoot::Target
            ]),
            "b must be selected at both roots: {plan:?}"
        );
    }
}

#[test]
fn differential_cross_target_build_pulls_unsatisfied_bdepend_even_if_target_already_has_it() {
    // A same-named package installed at the target sysroot cannot satisfy a
    // BDEPEND, which resolves on BROOT.
    let scenario = Scenario::new("installed target twin does not satisfy a cross BDEPEND")
        .package(pkg("dev-build/b-1.0", "0"))
        .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b")]))
        .installed("dev-build/b-1.0", "0", InstalledPolicy::Favor)
        .cross(true)
        .host_build_deps(true)
        .target(any("app-misc/a"))
        .compare_roots();
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(
            keys_with_root(&plan).iter().any(|(cpn, _, _, root)| {
                cpn == "dev-build/b" && *root == portage_solver::MergeRoot::Host
            }),
            "the target-installed b cannot satisfy a cross BDEPEND"
        );
    }
}

#[test]
fn differential_native_host_installed_satisfies_bdepend() {
    // Native (single root): BROOT is the same machine, so an installed host
    // package satisfies a BDEPEND edge just as it does in a cross build.
    let scenario = Scenario::new("native host-satisfied BDEPEND is not built")
        .package(pkg("dev-build/b-1.0", "0"))
        .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b")]))
        .host_installed("dev-build/b-1.0", "0")
        .target(any("app-misc/a"));
    scenario.run();
    for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
        assert!(
            !keys(&plan).iter().any(|(cpn, _, _)| cpn == "dev-build/b"),
            "a native host-satisfied BDEPEND must not be built"
        );
    }
}

#[test]
fn differential_host_use_dep_gates_satisfaction() {
    // A host instance that lacks a flag the edge requires does not satisfy
    // it: the package is rebuilt with the new USE. With the flag on, it is.
    for (active, planned) in [(&[][..], true), (&["ssl"][..], false)] {
        let scenario = Scenario::new("host USE dep gates BDEPEND satisfaction")
            .package(pkg("dev-build/b-1.0", "0").iuse(&["ssl"]))
            .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b[ssl]")]))
            .host_installed_use("dev-build/b-1.0", "0", active, &["ssl"])
            .cross(true)
            .host_build_deps(true)
            .target(any("app-misc/a"));
        scenario.run();
        for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
            let built = keys(&plan).iter().any(|(cpn, _, _)| cpn == "dev-build/b");
            assert_eq!(
                built, planned,
                "host ssl={active:?}: b planned={planned}: {plan:?}"
            );
        }
    }
}

#[test]
fn differential_host_owner_routing_follows_with_bdeps() {
    // A package built for the host routes its own deps to the host only
    // under --with-bdeps; otherwise pubgrub falls back to the broot-filtered
    // path and stamps them on the target sysroot.
    for with_bdeps in [false, true] {
        let scenario = Scenario::new("host-owner routing follows with_bdeps")
            .package(pkg("dev-build/b-1.0", "0").rdepend(vec![dep("sys-libs/c")]))
            .package(pkg("sys-libs/c-1.0", "0"))
            .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b")]))
            .cross(true)
            .host_build_deps(with_bdeps)
            .target(any("app-misc/a"))
            .compare_roots();
        scenario.run();
        let expected = if with_bdeps {
            portage_solver::MergeRoot::Host
        } else {
            portage_solver::MergeRoot::Target
        };
        for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
            let root = keys_with_root(&plan)
                .into_iter()
                .find(|(cpn, _, _, _)| cpn == "sys-libs/c")
                .map(|(_, _, _, root)| root);
            assert_eq!(
                root,
                Some(expected),
                "with_bdeps={with_bdeps}: c root: {plan:?}"
            );
        }
    }
}

#[test]
fn differential_same_arch_offset_filters_depend() {
    // A same-arch offset (`--root`, not a foreign-arch build) host-filters
    // DEPEND like BDEPEND; a genuine cross build keeps DEPEND on the target.
    for is_cross_arch in [false, true] {
        let scenario = Scenario::new("same-arch offset filters DEPEND")
            .package(pkg("dev-build/b-1.0", "0"))
            .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("dev-build/b")]))
            .host_installed("dev-build/b-1.0", "0")
            .cross(true)
            .cross_arch(is_cross_arch)
            .target(any("app-misc/a"));
        scenario.run();
        for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
            let built = keys(&plan).iter().any(|(cpn, _, _)| cpn == "dev-build/b");
            assert_eq!(
                built, is_cross_arch,
                "is_cross_arch={is_cross_arch}: b planned={is_cross_arch}: {plan:?}"
            );
        }
    }
}

#[test]
fn differential_prefer_update_keeps_satisfied_build_deps() {
    // A deep update walks build edges the host already satisfies, so their
    // upgrades and USE changes are found; without it they are filtered out.
    for (prefer_update, walk) in [(false, false), (true, false), (false, true)] {
        let scenario = Scenario::new("deep update keeps host-satisfied build deps")
            .package(pkg("dev-build/b-1.0", "0"))
            .package(pkg("app-misc/a-1.0", "0").bdepend(vec![dep("dev-build/b")]))
            .host_installed("dev-build/b-1.0", "0")
            .prefer_update(prefer_update)
            .walk_satisfied_build_deps(walk)
            .target(any("app-misc/a"));
        scenario.run();
        let deep = prefer_update || walk;
        for plan in [scenario.pubgrub().unwrap(), scenario.resolvo().unwrap()] {
            let built = keys(&plan).iter().any(|(cpn, _, _)| cpn == "dev-build/b");
            assert_eq!(
                built, deep,
                "prefer_update={prefer_update} walk={walk}: b planned={deep}: {plan:?}"
            );
        }
    }
}

#[test]
fn differential_install_order_chain_is_exact() {
    // c <- b <- a is a total order, so both backends must agree exactly.
    Scenario::new("install order chain")
        .package(pkg("dev-libs/c-1.0", "0"))
        .package(pkg("dev-libs/b-1.0", "0").deps(vec![dep("dev-libs/c")]))
        .package(pkg("dev-libs/a-1.0", "0").rdepend(vec![dep("dev-libs/b")]))
        .target(any("dev-libs/a"))
        .order_check(OrderCheck::Exact)
        .run();
}

#[test]
fn differential_install_order_pdepend_cycle() {
    Scenario::new("PDEPEND cycle")
        .package(pkg("app-misc/a-1.0", "0").pdepend(vec![dep("app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0").pdepend(vec![dep("app-misc/a")]))
        .target(any("app-misc/a"))
        .order_check(OrderCheck::Exact)
        .run();
}

#[test]
fn differential_install_order_rdepend_cycle() {
    Scenario::new("RDEPEND cycle")
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0").rdepend(vec![dep("app-misc/a")]))
        .target(any("app-misc/a"))
        .order_check(OrderCheck::Exact)
        .run();
}

#[test]
fn differential_install_order_hard_cycle() {
    Scenario::new("DEPEND/BDEPEND cycle")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0").bdepend(vec![dep("app-misc/a")]))
        .target(any("app-misc/a"))
        .order_check(OrderCheck::Exact)
        .run();
}

#[test]
fn differential_any_of_prefers_an_installed_branch() {
    // virtual/editor: nano is installed, vim is merely in the plan.
    let scenario = Scenario::new("|| prefers an installed branch over one in the plan")
        .package(pkg("app-editors/nano-8.0", "0"))
        .package(pkg("app-editors/vim-9.0", "0"))
        .package(
            pkg("app-misc/foo-1.0", "0").rdepend(vec![DepEntry::AnyOf(vec![
                dep("app-editors/nano"),
                dep("app-editors/vim"),
            ])]),
        )
        .installed("app-editors/nano-8.0", "0", InstalledPolicy::Favor)
        .installed("app-editors/vim-9.0", "0", InstalledPolicy::Favor)
        .target(any("app-editors/vim"))
        .target(any("app-misc/foo"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let selected: BTreeSet<String> = plan
        .selected
        .iter()
        .map(|s| s.package.cpn.to_string())
        .collect();
    assert!(selected.contains("app-editors/nano"), "{selected:?}");

    // An installed branch in the wrong slot needs a new one: the branch that
    // needs no new slot wins.
    let scenario = Scenario::new("|| skips an installed branch needing a new slot")
        .package(pkg("app-misc/a-1.0", "1"))
        .package(pkg("app-misc/a-2.0", "2"))
        .package(pkg("app-misc/b-1.0", "0"))
        .package(
            pkg("app-misc/foo-1.0", "0").rdepend(vec![DepEntry::AnyOf(vec![
                dep("app-misc/a:1"),
                dep("app-misc/b"),
            ])]),
        )
        .installed("app-misc/a-2.0", "2", InstalledPolicy::Favor)
        .installed("app-misc/b-1.0", "0", InstalledPolicy::Favor)
        .target(any("app-misc/foo"));
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let selected: BTreeSet<String> = plan
        .selected
        .iter()
        .map(|s| s.package.cpn.to_string())
        .collect();
    assert!(selected.contains("app-misc/b"), "{selected:?}");
    assert!(!selected.contains("app-misc/a"), "{selected:?}");
}

#[test]
fn differential_any_of_unslotted_installed_branch() {
    // portage-utils: openmp? ( || ( sys-devel/gcc:*[openmp] llvm-runtimes/openmp ) ),
    // under -e @system (rebuild, newest slot, an unoffered installed openmp).
    let scenario = Scenario::new("|| unslotted installed branch")
        .package(pkg("sys-devel/gcc-15.2.0", "15").iuse(&["openmp"]))
        .package(pkg("sys-devel/gcc-16.1.0", "16").iuse(&["openmp"]))
        .package(pkg("llvm-runtimes/openmp-23.1.7", "0"))
        .package(
            pkg("app-portage/portage-utils-0.97.1", "0")
                .iuse(&["cond"])
                .rdepend(vec![DepEntry::UseConditional {
                    flag: "cond".into(),
                    negate: false,
                    children: vec![DepEntry::AnyOf(vec![
                        dep("sys-devel/gcc:*[openmp]"),
                        dep("llvm-runtimes/openmp"),
                    ])],
                }]),
        )
        .installed_full(InstalledPackage {
            cpn: cpn("sys-devel/gcc"),
            version: Version::parse("15.2.0").unwrap(),
            slot: Some("15".into()),
            policy: InstalledPolicy::Rebuild,
            active_use: vec!["openmp".into()],
            iuse: vec!["openmp".into()],
            blockers: vec![],
        })
        .installed_full(InstalledPackage {
            cpn: cpn("sys-devel/gcc"),
            version: Version::parse("16.1.0").unwrap(),
            slot: Some("16".into()),
            policy: InstalledPolicy::Rebuild,
            active_use: vec!["openmp".into()],
            iuse: vec!["openmp".into()],
            blockers: vec![],
        })
        .installed("llvm-runtimes/openmp-23.1.4", "0", InstalledPolicy::Rebuild)
        .use_flag("cond", true)
        .prefer_newest_slot(true)
        .rebuild_tree(true)
        .target(any("app-portage/portage-utils"))
        .expect_divergence("pubgrub counts an unslotted gcc:* branch as not installed");
    scenario.run();
    let names = |plan: Plan| -> BTreeSet<String> {
        plan.selected
            .iter()
            .map(|s| s.package.cpn.to_string())
            .collect()
    };
    assert!(
        names(scenario.pubgrub().unwrap()).contains("llvm-runtimes/openmp"),
        "pubgrub picks the llvm branch"
    );
    assert!(
        names(scenario.resolvo().unwrap()).contains("sys-devel/gcc"),
        "resolvo picks the gcc branch"
    );
}

#[test]
fn differential_nodeps_selects_only_the_targets() {
    Scenario::new("nodeps selects only the targets")
        .package(pkg("dev-libs/dep-1.0", "0"))
        .package(pkg("dev-lang/app-1.0", "0").deps(vec![dep("dev-libs/dep")]))
        .target(any("dev-lang/app"))
        .nodeps(true)
        .run();
}

#[test]
fn differential_selective_no_update_keeps_an_installed_root() {
    let scenario = |selective: bool| {
        Scenario::new("selective no-update keeps an installed root")
            .package(pkg("dev-libs/openssl-3.0.0", "0"))
            .package(pkg("dev-libs/openssl-3.1.0", "0"))
            .installed("dev-libs/openssl-3.0.0", "0", InstalledPolicy::Favor)
            .selective_no_update(selective)
            .target(any("dev-libs/openssl"))
    };
    scenario(true).run();
    scenario(false).run();

    let version = |plan: Plan| -> String {
        plan.selected
            .iter()
            .find(|s| s.package.cpn.package.as_str() == "openssl")
            .map(|s| s.package.version.to_string())
            .expect("openssl selected")
    };
    assert_eq!(version(scenario(true).resolvo().unwrap()), "3.0.0");
    assert_eq!(version(scenario(false).resolvo().unwrap()), "3.1.0");
}

#[test]
fn differential_repair_keeps_the_installed_subslot() {
    // 23.1.4 installed, same-subslot 23.1.6/23.1.7 offered, 23.2.0 in a new
    // subslot: the repair takes the newest same-subslot version.
    let scenario = Scenario::new("repair keeps the installed subslot")
        .package(pkg("llvm-core/clang-23.1.4", "0").subslot("0"))
        .package(pkg("llvm-core/clang-23.1.6", "0").subslot("0"))
        .package(pkg("llvm-core/clang-23.1.7", "0").subslot("0"))
        .package(pkg("llvm-core/clang-23.2.0", "0").subslot("1"))
        .installed("llvm-core/clang-23.1.4", "0", InstalledPolicy::Favor)
        .repair(any_slot("llvm-core/clang", "0"));
    scenario.run();
    let picked = scenario
        .resolvo()
        .unwrap()
        .selected
        .into_iter()
        .find(|s| s.package.cpn.package.as_str() == "clang")
        .map(|s| s.package.version.to_string());
    assert_eq!(picked.as_deref(), Some("23.1.7"));
}

#[test]
fn differential_repair_falls_back_to_the_oldest_at_or_above_installed() {
    // No same-subslot candidate: the oldest offered version at or above the
    // installed one wins over the newest.
    let scenario = Scenario::new("repair takes the oldest at or above installed")
        .package(pkg("llvm-core/clang-23.1.5", "0").subslot("1"))
        .package(pkg("llvm-core/clang-23.2.0", "0").subslot("1"))
        .installed("llvm-core/clang-23.1.4", "0", InstalledPolicy::Favor)
        .repair(any_slot("llvm-core/clang", "0"));
    scenario.run();
    let picked = scenario
        .resolvo()
        .unwrap()
        .selected
        .into_iter()
        .find(|s| s.package.cpn.package.as_str() == "clang")
        .map(|s| s.package.version.to_string());
    assert_eq!(picked.as_deref(), Some("23.1.5"));
}

#[test]
fn differential_repair_prefer_update_takes_the_newest() {
    let scenario = Scenario::new("repair under prefer_update takes the newest")
        .package(pkg("llvm-core/clang-23.1.5", "0").subslot("1"))
        .package(pkg("llvm-core/clang-23.2.0", "0").subslot("1"))
        .installed("llvm-core/clang-23.1.4", "0", InstalledPolicy::Favor)
        .repair(any_slot("llvm-core/clang", "0"))
        .prefer_update(true);
    scenario.run();
}

#[test]
fn differential_root_use_deps_report_a_requirement() {
    use portage_atom::{UseDep, UseDepKind};

    let scenario = Scenario::new("root atom USE dep")
        .package(pkg("sys-libs/zlib-1.3.1", "0").iuse(&["minizip"]))
        .use_flag("minizip", false)
        .target(any("sys-libs/zlib"))
        .root_use(
            any("sys-libs/zlib"),
            vec![UseDep::new("minizip", UseDepKind::Enabled)],
            "sys-libs/zlib",
        );
    scenario.run();

    let requirement = |plan: Plan| -> Option<(Vec<String>, Vec<String>)> {
        plan.use_flag_requirements
            .into_iter()
            .find(|r| r.cpn.package.as_str() == "zlib")
            .map(|r| {
                (
                    r.required_enabled.iter().map(|f| f.to_string()).collect(),
                    r.required_by,
                )
            })
    };
    let pubgrub = requirement(scenario.pubgrub().unwrap());
    let resolvo = requirement(scenario.resolvo().unwrap());
    assert_eq!(
        pubgrub,
        Some((
            vec!["minizip".to_string()],
            vec!["sys-libs/zlib".to_string()]
        ))
    );
    assert_eq!(resolvo, pubgrub);
}

#[test]
fn differential_masked_newest_yields_to_an_accepted_older() {
    Scenario::new("masked newest yields to an accepted older")
        .package(pkg("dev-libs/tool-1.0", "0"))
        .package(pkg("dev-libs/tool-2.0", "0").needs_unmask())
        .target(any("dev-libs/tool"))
        .compare_selection_facts()
        .run();
}

#[test]
fn differential_masked_only_version_is_picked_and_flagged() {
    let scenario = Scenario::new("masked only version is picked and flagged")
        .package(pkg("dev-libs/tool-2.0", "0").needs_unmask())
        .target(any("dev-libs/tool"))
        .compare_selection_facts();
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    assert_eq!(plan.selected.len(), 1);
    assert!(plan.selected[0].facts.needs_unmask);
}

#[test]
fn differential_live_version_is_flagged() {
    let scenario = Scenario::new("live version is flagged")
        .package(pkg("dev-libs/tool-9999", "0").live())
        .target(any("dev-libs/tool"))
        .compare_selection_facts();
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    assert_eq!(plan.selected.len(), 1);
    assert!(plan.selected[0].facts.live);
}

#[test]
fn differential_installed_only_version_is_flagged() {
    let scenario = Scenario::new("installed-only version is flagged")
        .package(pkg("app-admin/pass-1.0", "0").rdepend(vec![dep("app-text/tree")]))
        .package(pkg("app-text/tree-1.0", "0"))
        .installed("app-text/tree-2.0", "0", InstalledPolicy::Favor)
        .target(any("app-admin/pass"))
        .compare_selection_facts();
    scenario.run();
    let plan = scenario.resolvo().unwrap();
    let tree = plan
        .selected
        .iter()
        .find(|s| s.package.cpn.package == "tree")
        .expect("tree selected");
    assert!(tree.facts.installed_only);
}

#[test]
fn differential_blocker_against_a_retained_installed_package() {
    // The blocker's victim is installed but not pulled into the solve, so it
    // stays after the plan: a removal candidate, not a solution member.
    Scenario::new("blocker against a retained installed package")
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("!app-misc/b")]))
        .installed("app-misc/b-1.0", "0", InstalledPolicy::Favor)
        .target(any("app-misc/a"))
        .expect_blocker_violations(1)
        .run();
}

#[test]
fn differential_held_back_target_names_the_blocking_edge() {
    let scenario = Scenario::new("held back target names the blocking edge")
        .package(pkg("app-misc/foo-1.0", "0"))
        .package(pkg("app-misc/foo-2.0", "0").rdepend(vec![dep(">=dev-libs/bar-2")]))
        .package(pkg("dev-libs/bar-1.0", "0"))
        .package(pkg("dev-libs/bar-2.0", "0"))
        .target(any("app-misc/foo"))
        .target(target("dev-libs/bar", Operator::Equal, "1.0"));
    scenario.run();
    let expected = vec![HeldBackKey {
        package: "app-misc/foo-1.0:0".to_string(),
        selected: "1.0".to_string(),
        newest: "2.0".to_string(),
        blocked_by: Some(("dev-libs/bar-1.0:0".to_string(), "1.0".to_string())),
    }];
    assert_eq!(held_back(&scenario.pubgrub().unwrap()), expected);
    assert_eq!(held_back(&scenario.resolvo().unwrap()), expected);
}

#[test]
fn differential_repo_constraint_is_advisory_in_pubgrub_and_hard_in_resolvo() {
    // Documented divergence: pubgrub's solver does not model `::repo`, so it
    // picks the newest candidate and reports the conflict; resolvo treats the
    // repo pin as a hard candidate constraint and picks the right repo.
    let scenario = Scenario::new("::repo constraint")
        .package(pkg("dev-libs/b-1.0", "0").repo("repo1"))
        .package(pkg("dev-libs/b-2.0", "0").repo("repo2"))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![dep("dev-libs/b::repo1")]))
        .target(any("app-misc/a"))
        .expect_divergence("pubgrub reports the ::repo conflict, resolvo enforces it");
    scenario.run();
    let pubgrub = scenario.pubgrub().unwrap();
    assert!(
        pubgrub
            .selected
            .iter()
            .any(|s| s.package.version.to_string() == "2.0"),
        "{pubgrub:?}"
    );
    assert!(
        pubgrub
            .violations
            .iter()
            .any(|v| matches!(v, Violation::Repo(..))),
        "{pubgrub:?}"
    );
    let resolvo = scenario.resolvo().unwrap();
    assert!(
        resolvo
            .selected
            .iter()
            .any(|s| s.package.version.to_string() == "1.0"),
        "{resolvo:?}"
    );
    assert!(resolvo.violations.is_empty(), "{resolvo:?}");
}

/// The plan's dropped deps as `(cpn, sorted alternatives)`, sorted.
fn dropped(plan: &Plan) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<_> = plan
        .dropped_deps
        .iter()
        .map(|d| {
            let mut alternatives: Vec<String> =
                d.alternatives.iter().map(|c| c.to_string()).collect();
            alternatives.sort();
            (d.cpn.to_string(), alternatives)
        })
        .collect();
    out.sort();
    out
}

#[test]
fn differential_dropped_deps_skip_an_or_branch_with_a_sibling() {
    let scenario = Scenario::new("dropped deps skip an || branch with a sibling")
        .package(pkg("dev-libs/ok-1.0", "0"))
        .package(pkg("app-misc/a-1.0", "0").rdepend(vec![
            DepEntry::AnyOf(vec![dep("dev-libs/typo"), dep("dev-libs/ok")]),
            dep("dev-libs/typo2"),
        ]))
        .target(any("app-misc/a"));
    scenario.run();
    let expected = vec![("dev-libs/typo2".to_string(), vec![])];
    assert_eq!(dropped(&scenario.pubgrub().unwrap()), expected);
    assert_eq!(dropped(&scenario.resolvo().unwrap()), expected);
}

#[test]
fn differential_no_solution_text_is_human_readable() {
    // Both `||` branches need a newer c than the pinned root target allows.
    let scenario = Scenario::new("no solution through a || group")
        .package(
            pkg("app-misc/foo-1.0", "0").rdepend(vec![DepEntry::AnyOf(vec![
                dep("dev-libs/a"),
                dep("dev-libs/b"),
            ])]),
        )
        .package(pkg("dev-libs/a-1.0", "0").rdepend(vec![dep(">=dev-libs/c-2")]))
        .package(pkg("dev-libs/b-1.0", "0").rdepend(vec![dep(">=dev-libs/c-3")]))
        .package(pkg("dev-libs/c-1.0", "0"))
        .package(pkg("dev-libs/c-2.0", "0"))
        .target(any("app-misc/foo"))
        .target(target("dev-libs/c", Operator::Equal, "1.0"));
    scenario.run();
    let text = |result: Result<Plan, SolveError>| match result {
        Err(SolveError::NoSolution(text)) => text,
        other => panic!("expected no solution, got {other:?}"),
    };
    let pubgrub = text(scenario.pubgrub());
    let resolvo = text(scenario.resolvo());
    eprintln!("pubgrub:\n{pubgrub}\nresolvo:\n{resolvo}");
    assert!(!resolvo.contains("__internal__"), "{resolvo}");
}
