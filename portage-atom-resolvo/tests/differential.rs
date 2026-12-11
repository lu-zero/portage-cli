//! Differential scenarios: the same problem through both solver backends.
//!
//! Each scenario is built into both backends' own test repositories and then
//! driven only through [`portage_solver::Solver`], comparing the selected set
//! and checking each plan's install order is a valid topological order of its
//! own graph.

use std::collections::{BTreeSet, HashMap};

use portage_atom::{Cpn, Cpv, DepEntry, Operator, Version};
use portage_atom_pubgrub::{
    InMemoryRepository as PgRepo, PackageDeps as PgDeps, PortageDependencyProvider as PgProvider,
};
use portage_atom_resolvo::{
    InMemoryRepository as ResRepo, PackageDeps, PortageDependencyProvider as ResProvider,
    UseConfig, VersionFacts,
};
use portage_solver::{
    DepClass, InstalledPackage, InstalledPolicy, Plan, SelectedPackage, SolveError, Solver,
    TargetSpec,
};

/// One package version in a scenario.
struct Pkg {
    cpv: Cpv,
    slot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    subslot: Option<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    iuse: Vec<portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>>,
    deps: PackageDeps,
}

fn pkg(cpv: &str, slot: &str) -> Pkg {
    Pkg {
        cpv: Cpv::parse(cpv).unwrap(),
        slot: Some(portage_atom::interner::Interned::intern(slot)),
        subslot: None,
        iuse: vec![],
        deps: PackageDeps::default(),
    }
}

impl Pkg {
    fn deps(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.depend = deps;
        self
    }

    fn rdepend(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.rdepend = deps;
        self
    }

    fn bdepend(mut self, deps: Vec<DepEntry>) -> Self {
        self.deps.bdepend = deps;
        self
    }

    fn iuse(mut self, flags: &[&str]) -> Self {
        self.iuse = flags.iter().map(|f| (*f).into()).collect();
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
    targets: Vec<TargetSpec>,
    divergence: Option<&'static str>,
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
            targets: vec![],
            divergence: None,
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

    fn use_flag(mut self, flag: &str, on: bool) -> Self {
        if on {
            self.use_config.enable(flag.into());
        } else {
            self.use_config.disable(flag.into());
        }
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

    fn target(mut self, target: TargetSpec) -> Self {
        self.targets.push(target);
        self
    }

    fn expect_divergence(mut self, reason: &'static str) -> Self {
        self.divergence = Some(reason);
        self
    }

    fn pubgrub(&self) -> Result<Plan, SolveError> {
        let mut repo = PgRepo::new();
        repo.set_use_config(self.use_config.clone());
        for pkg in &self.packages {
            repo.add_version_with_iuse(
                pkg.cpv.clone(),
                pkg.slot,
                pkg.subslot,
                pkg.iuse.clone(),
                PgDeps::new(
                    pkg.deps.depend.clone(),
                    pkg.deps.rdepend.clone(),
                    pkg.deps.bdepend.clone(),
                    pkg.deps.pdepend.clone(),
                    pkg.deps.idepend.clone(),
                ),
            );
        }
        let mut provider = PgProvider::new(repo);
        self.configure(&mut provider)
    }

    fn resolvo(&self) -> Result<Plan, SolveError> {
        let mut repo = ResRepo::new();
        for pkg in &self.packages {
            repo.add(
                pkg.cpv.clone(),
                VersionFacts {
                    slot: pkg.slot,
                    subslot: pkg.subslot,
                    repo: None,
                    iuse: pkg.iuse.clone(),
                    iuse_defaults: Default::default(),
                    deps: pkg.deps.clone(),
                    required_use: None,
                },
                self.use_config.clone(),
            );
        }
        let mut provider = ResProvider::new(&repo);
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
        provider.resolve_targets(&self.targets)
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
                let (ka, kb) = (keys(a), keys(b));
                if let Some(reason) = self.divergence {
                    assert_ne!(ka, kb, "{reason}: {}", side_by_side());
                } else {
                    assert_eq!(ka, kb, "{}", side_by_side());
                }
                assert_topological(a, "pubgrub");
                assert_topological(b, "resolvo");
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
    plan.selected.iter().map(key).collect()
}

/// The install order must place every non-PDEPEND dependency before its dependent.
fn assert_topological(plan: &Plan, backend: &str) {
    let position: HashMap<(String, String, String), usize> = plan
        .install_order
        .iter()
        .enumerate()
        .map(|(i, p)| (key(p), i))
        .collect();
    for edge in &plan.graph {
        if edge.class == DepClass::Pdepend {
            continue;
        }
        let (from, to) = (key(&edge.from), key(&edge.to));
        if let (Some(&fi), Some(&ti)) = (position.get(&from), position.get(&to)) {
            assert!(
                ti < fi,
                "{backend}: {} must install before {}",
                edge.to,
                edge.from
            );
        }
    }
}

fn cpn(name: &str) -> Cpn {
    let (category, package) = name.split_once('/').expect("category/package");
    Cpn::new(category, package)
}

fn any(name: &str) -> TargetSpec {
    TargetSpec::any_in(cpn(name), None)
}

fn target(name: &str, op: Operator, version: &str) -> TargetSpec {
    TargetSpec {
        cpn: cpn(name),
        slot: None,
        op: Some(op),
        version: Some(Version::parse(version).unwrap()),
        glob: false,
    }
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
            .find(|p| p.cpn.package == "python")
            .expect("python is selected");
        assert_eq!(python.version.to_string(), expected, "knob={knob}");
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
        .expect_divergence("suspected pubgrub bug: an unknown first || branch becomes vacuous and wins; resolvo installs b (emerge behaviour)")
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
    Scenario::new("weak blocker")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0"))
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_divergence("pubgrub reports a blocker violation, resolvo fails the solve; R7")
        .run();
    Scenario::new("strong blocker")
        .package(pkg("app-misc/a-1.0", "0").deps(vec![dep("!!app-misc/b")]))
        .package(pkg("app-misc/b-1.0", "0"))
        .target(any("app-misc/a"))
        .target(any("app-misc/b"))
        .expect_divergence("pubgrub reports a blocker violation, resolvo fails the solve; R7")
        .run();
}

#[test]
fn differential_kept_installed_runtime_only() {
    for prefer_update in [false, true] {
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
            .target(any("app-misc/app"))
            .run();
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
            .find(|p| p.cpn.package == "tree")
            .expect("tree is selected");
        assert_eq!(
            tree.version.to_string(),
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
    let selects = |plan: &Plan, name: &str| plan.selected.iter().any(|p| p.cpn.package == name);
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
fn differential_or_branch_unknown_is_dropped() {
    let scenario = Scenario::new("|| with an unknown branch")
        .package(pkg("dev-libs/b-1.0", "0"))
        .package(pkg("app-misc/foo-1.0", "0").deps(vec![DepEntry::AnyOf(vec![
            dep("dev-libs/a"),
            dep("dev-libs/b"),
        ])]))
        .target(any("app-misc/foo"));
    let plan = scenario.resolvo().unwrap();
    assert!(plan.selected.iter().any(|p| p.cpn.package == "b"));
    assert!(
        plan.dropped_deps.iter().any(|d| d.cpn == cpn("dev-libs/a")),
        "{:?}",
        plan.dropped_deps
    );
}

#[test]
fn differential_unsat() {
    Scenario::new("missing target version")
        .package(pkg("app-misc/foo-1.0", "0"))
        .target(target("app-misc/foo", Operator::GreaterOrEqual, "2.0"))
        .run();
}
