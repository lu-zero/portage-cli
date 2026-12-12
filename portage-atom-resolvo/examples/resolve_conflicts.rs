//! Example: demonstrate dependency resolution **failure modes** with resolvo.
//!
//! Each scenario builds a tiny repository, attempts to solve, and prints
//! the human-readable conflict explanation produced by
//! `Conflict::display_user_friendly`.

use portage_atom::{Cpv, Dep, DepEntry};
use portage_atom_resolvo::{
    InMemoryRepository, InstalledPackage, InstalledPolicy, InstalledSet, PackageDeps,
    PortageDependencyProvider, VersionFacts,
};
use resolvo::{Problem, Solver, UnsolvableOrCancelled};

/// A repository entry under construction.
struct TestPkg {
    cpv: Cpv,
    facts: VersionFacts,
}

/// Shorthand to build a repository entry from a CPV string.
fn pkg(cpv: &str, slot: &str, deps: Vec<DepEntry>) -> TestPkg {
    TestPkg {
        cpv: Cpv::parse(cpv).unwrap(),
        facts: VersionFacts {
            slot: Some(slot.into()),
            subslot: None,
            repo: None,
            iuse: vec![],
            iuse_defaults: Default::default(),
            deps: PackageDeps {
                depend: deps.into(),
                ..PackageDeps::default()
            },
            required_use: None,
            ..VersionFacts::default()
        },
    }
}

fn add_entry(repo: &mut InMemoryRepository, pkg: TestPkg) {
    repo.add(pkg.cpv, pkg.facts, Default::default());
}

fn add_installed(installed: &mut InstalledSet, pkg: TestPkg, policy: InstalledPolicy) {
    let package = InstalledPackage {
        cpn: pkg.cpv.cpn,
        version: pkg.cpv.version.clone(),
        slot: pkg.facts.slot,
        policy,
        active_use: vec![],
        iuse: pkg.facts.iuse.clone(),
        blockers: vec![],
    };
    installed.add(package, Some(pkg.facts));
}

/// Build a provider, solve, and print the result (expected to fail).
fn try_solve(title: &str, repo: &InMemoryRepository, root_atoms: &[&str]) {
    println!("\n{}", "=".repeat(60));
    println!("{title}");
    println!("{}", "=".repeat(60));

    let mut provider = PortageDependencyProvider::new(repo);

    let reqs: Vec<_> = root_atoms
        .iter()
        .map(|s| provider.intern_requirement(&Dep::parse(s).unwrap()))
        .collect();
    let problem = Problem::new().requirements(reqs);

    let mut solver = Solver::new(provider);
    match solver.solve(problem) {
        Ok(_solution) => {
            println!("  Resolved successfully (unexpected for this example).");
        }
        Err(UnsolvableOrCancelled::Unsolvable(conflict)) => {
            println!("{}", conflict.display_user_friendly(&solver));
        }
        Err(UnsolvableOrCancelled::Cancelled(_)) => {
            println!("  Cancelled.");
        }
    }
}

/// Variant of [`try_solve`] that accepts an installed set.
fn try_solve_with_installed(
    title: &str,
    repo: &InMemoryRepository,
    installed: &InstalledSet,
    root_atoms: &[&str],
) {
    println!("\n{}", "=".repeat(60));
    println!("{title}");
    println!("{}", "=".repeat(60));

    let mut provider = PortageDependencyProvider::with_installed(repo, installed);

    let reqs: Vec<_> = root_atoms
        .iter()
        .map(|s| provider.intern_requirement(&Dep::parse(s).unwrap()))
        .collect();
    let problem = Problem::new().requirements(reqs);

    let mut solver = Solver::new(provider);
    match solver.solve(problem) {
        Ok(_solution) => {
            println!("  Resolved successfully (unexpected for this example).");
        }
        Err(UnsolvableOrCancelled::Unsolvable(conflict)) => {
            println!("{}", conflict.display_user_friendly(&solver));
        }
        Err(UnsolvableOrCancelled::Cancelled(_)) => {
            println!("  Cancelled.");
        }
    }
}

fn main() {
    // ── 1. Missing dependency ─────────────────────────────────────────
    {
        let mut repo = InMemoryRepository::new();
        add_entry(
            &mut repo,
            pkg(
                "app-misc/hello-1.0",
                "0",
                vec![DepEntry::Atom(Dep::parse("dev-lib/nonexistent").unwrap())],
            ),
        );
        try_solve(
            "1. Missing dependency — no candidates at all",
            &repo,
            &["app-misc/hello"],
        );
    }

    // ── 2. Version conflict ───────────────────────────────────────────
    {
        let mut repo = InMemoryRepository::new();
        add_entry(&mut repo, pkg("dev-lib/foo-1.0", "0", vec![]));
        add_entry(
            &mut repo,
            pkg(
                "app-misc/myapp-1.0",
                "0",
                vec![DepEntry::Atom(Dep::parse(">=dev-lib/foo-2.0").unwrap())],
            ),
        );
        try_solve(
            "2. Version conflict — needs >=2.0, only 1.0 exists",
            &repo,
            &["app-misc/myapp"],
        );
    }

    // ── 3. Mutual blockers ────────────────────────────────────────────
    {
        let mut repo = InMemoryRepository::new();
        add_entry(
            &mut repo,
            pkg(
                "dev-libs/openssl-3.2.1",
                "0",
                vec![DepEntry::Atom(Dep::parse("!dev-libs/libressl").unwrap())],
            ),
        );
        add_entry(
            &mut repo,
            pkg(
                "dev-libs/libressl-3.9.2",
                "0",
                vec![DepEntry::Atom(Dep::parse("!!dev-libs/openssl").unwrap())],
            ),
        );
        add_entry(
            &mut repo,
            pkg(
                "app-misc/myapp-1.0",
                "0",
                vec![
                    DepEntry::Atom(Dep::parse("dev-libs/openssl").unwrap()),
                    DepEntry::Atom(Dep::parse("dev-libs/libressl").unwrap()),
                ],
            ),
        );
        try_solve(
            "3. Mutual blockers — app requires both openssl and libressl",
            &repo,
            &["app-misc/myapp"],
        );
    }

    // ── 4. Locked package conflict ────────────────────────────────────
    {
        let mut repo = InMemoryRepository::new();
        add_entry(&mut repo, pkg("dev-lib/bar-1.0", "0", vec![]));
        add_entry(&mut repo, pkg("dev-lib/bar-2.0", "0", vec![]));
        add_entry(
            &mut repo,
            pkg(
                "app-misc/myapp-1.0",
                "0",
                vec![DepEntry::Atom(Dep::parse(">=dev-lib/bar-2.0").unwrap())],
            ),
        );

        let mut installed = InstalledSet::new();
        add_installed(
            &mut installed,
            pkg("dev-lib/bar-1.0", "0", vec![]),
            InstalledPolicy::Lock,
        );

        try_solve_with_installed(
            "4. Locked package conflict — bar-1.0 locked, app needs >=2.0",
            &repo,
            &installed,
            &["app-misc/myapp"],
        );
    }

    // ── 5. Slot conflict ──────────────────────────────────────────────
    {
        let mut repo = InMemoryRepository::new();
        add_entry(&mut repo, pkg("dev-lang/python-3.12.4", "3.12", vec![]));
        add_entry(
            &mut repo,
            pkg(
                "app-misc/myapp-1.0",
                "0",
                vec![DepEntry::Atom(Dep::parse("dev-lang/python:3.11").unwrap())],
            ),
        );
        try_solve(
            "5. Slot conflict — needs python:3.11, only :3.12 available",
            &repo,
            &["app-misc/myapp"],
        );
    }
}
