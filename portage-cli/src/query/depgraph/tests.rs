//! Fixture solves through [`super::depgraph`]. The live `capture-plan.sh`
//! oracle only snapshots `--emptytree` on a real tree and never sets
//! `autounmask_widen`.

use std::collections::HashSet;

use camino::Utf8PathBuf;
use gentoo_core::Arch;
use portage_atom::interner::Interned;
use portage_atom::{Cpn, Cpv, Dep, Version};
use portage_atom_pubgrub::{MergeRoot, PortagePackage};
use portage_repo::RepoSet;

use super::targets::TargetAtom;
use super::{
    AutounmaskPersist, DepgraphOpts, HeldBack, apply_order_filters, check_resolver, depgraph,
    settle_repairs,
};
use crate::cli::{DepgraphFormat, Resolver};

struct Pkg {
    cpv: &'static str,
    keywords: &'static str,
    depend: &'static str,
    rdepend: &'static str,
    bdepend: &'static str,
    iuse: &'static str,
    slot: &'static str,
    required_use: &'static str,
}

struct Fix {
    _dir: tempfile::TempDir,
    set: RepoSet,
    root: Utf8PathBuf,
    roots: portage_resolve::Roots,
}

struct Solve<'a> {
    atoms: &'a [TargetAtom],
    empty: bool,
    selective: Option<bool>,
    widen: bool,
    onlydeps: bool,
    update: bool,
    deep: bool,
    newuse: bool,
    with_bdeps: bool,
    complete_graph: bool,
    exclude: &'a [String],
    resume: HashSet<(MergeRoot, Cpv)>,
    pending_rebuilds: HashSet<(MergeRoot, Cpv)>,
    cycle_split: bool,
    resolver: Resolver,
    /// `--autounmask-write`, and when the run may write config changes
    autounmask: (bool, AutounmaskPersist),
}

impl<'a> Solve<'a> {
    fn new(atoms: &'a [TargetAtom]) -> Self {
        Self {
            atoms,
            empty: false,
            selective: None,
            widen: false,
            onlydeps: false,
            update: false,
            deep: false,
            newuse: false,
            with_bdeps: false,
            complete_graph: false,
            exclude: &[],
            resume: HashSet::new(),
            pending_rebuilds: HashSet::new(),
            cycle_split: true,
            resolver: Resolver::Pubgrub,
            autounmask: (false, AutounmaskPersist::Never),
        }
    }

    #[cfg(feature = "resolvo")]
    fn resolver(mut self, resolver: Resolver) -> Self {
        self.resolver = resolver;
        self
    }
}

fn cache_text(pkg: &Pkg) -> String {
    let mut text = format!(
        "EAPI=8\nDESCRIPTION=t\nSLOT={}\nKEYWORDS={}\nDEPEND={}\n",
        pkg.slot, pkg.keywords, pkg.depend
    );
    if !pkg.iuse.is_empty() {
        text.push_str(&format!("IUSE={}\n", pkg.iuse));
    }
    if !pkg.rdepend.is_empty() {
        text.push_str(&format!("RDEPEND={}\n", pkg.rdepend));
    }
    if !pkg.bdepend.is_empty() {
        text.push_str(&format!("BDEPEND={}\n", pkg.bdepend));
    }
    if !pkg.required_use.is_empty() {
        text.push_str(&format!("REQUIRED_USE={}\n", pkg.required_use));
    }
    text
}

fn plant_vdb(root: &Utf8PathBuf, cpv: &str) {
    plant_vdb_rdepend(root, cpv, None);
}

fn plant_installed(root: &Utf8PathBuf, cpv: &str, slot: &str, use_flags: &str, iuse: &str) {
    let cpv = Cpv::parse(cpv).unwrap();
    let dir = root
        .join("var/db/pkg")
        .join(cpv.cpn.category.as_str())
        .join(format!("{}-{}", cpv.cpn.package, cpv.version));
    std::fs::create_dir_all(dir.as_std_path()).unwrap();
    std::fs::write(dir.join("SLOT").as_std_path(), format!("{slot}\n")).unwrap();
    std::fs::write(dir.join("EAPI").as_std_path(), "8\n").unwrap();
    if !use_flags.is_empty() {
        std::fs::write(dir.join("USE").as_std_path(), format!("{use_flags}\n")).unwrap();
    }
    if !iuse.is_empty() {
        std::fs::write(dir.join("IUSE").as_std_path(), format!("{iuse}\n")).unwrap();
    }
}

fn plant_vdb_rdepend(root: &Utf8PathBuf, cpv: &str, rdepend: Option<&str>) {
    let cpv = Cpv::parse(cpv).unwrap();
    let dir = root
        .join("var/db/pkg")
        .join(cpv.cpn.category.as_str())
        .join(format!("{}-{}", cpv.cpn.package, cpv.version));
    std::fs::create_dir_all(dir.as_std_path()).unwrap();
    std::fs::write(dir.join("SLOT").as_std_path(), "0\n").unwrap();
    std::fs::write(dir.join("EAPI").as_std_path(), "8\n").unwrap();
    if let Some(rdepend) = rdepend {
        std::fs::write(dir.join("RDEPEND").as_std_path(), format!("{rdepend}\n")).unwrap();
    }
}

fn fixture(pkgs: &[Pkg], installed: &[&str]) -> Fix {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let root = dir.path().join("root");
    std::fs::create_dir_all(repo.join("metadata")).unwrap();
    std::fs::create_dir_all(repo.join("profiles/base")).unwrap();
    std::fs::write(repo.join("metadata/layout.conf"), "masters =\n").unwrap();
    std::fs::write(repo.join("profiles/repo_name"), "fixture\n").unwrap();
    std::fs::write(
        repo.join("profiles/base/make.defaults"),
        "ARCH=\"amd64\"\nACCEPT_KEYWORDS=\"amd64\"\n",
    )
    .unwrap();
    for pkg in pkgs {
        let cpv = Cpv::parse(pkg.cpv).unwrap();
        let cache = repo
            .join("metadata/md5-cache")
            .join(cpv.cpn.category.as_str());
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            cache.join(format!("{}-{}", cpv.cpn.package, cpv.version)),
            cache_text(pkg),
        )
        .unwrap();
    }

    let root_path = Utf8PathBuf::try_from(root.clone()).unwrap();
    std::fs::create_dir_all(root.join("etc/portage")).unwrap();
    std::fs::write(
        root.join("etc/portage/make.conf"),
        "ARCH=\"amd64\"\nACCEPT_KEYWORDS=\"amd64\"\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        repo.join("profiles/base"),
        root.join("etc/portage/make.profile"),
    )
    .unwrap();
    for cpv in installed {
        plant_vdb(&root_path, cpv);
    }

    let opened = portage_repo::Repository::builder()
        .in_memory_cache()
        .open(&repo)
        .unwrap();
    let roots = portage_resolve::Roots::default()
        .with_config(Some(root_path.clone()))
        .with_base(Some(root_path.clone()))
        .with_target(Some(root_path.clone()))
        .with_broot(Some(root_path.clone()));
    Fix {
        _dir: dir,
        set: RepoSet::single(opened),
        root: root_path,
        roots,
    }
}

#[test]
fn resolvo_resolver_is_gated_on_the_feature() {
    assert!(check_resolver(Resolver::Pubgrub).is_ok());
    #[cfg(feature = "resolvo")]
    assert!(check_resolver(Resolver::Resolvo).is_ok());
    #[cfg(not(feature = "resolvo"))]
    {
        let err = check_resolver(Resolver::Resolvo).unwrap_err().to_string();
        assert!(err.contains("`resolvo` Cargo feature"), "{err}");
    }
}

fn solve(fix: &Fix, opts: Solve<'_>) -> super::DepgraphOutcome {
    try_solve(fix, opts).unwrap()
}

fn try_solve(fix: &Fix, opts: Solve<'_>) -> anyhow::Result<super::DepgraphOutcome> {
    let arch = Arch::intern("amd64");
    let world: &[Dep] = &[];
    let extra: &[(Dep, Vec<gentoo_core::UseToken>)] = &[];
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(depgraph(DepgraphOpts {
        set: fix.set.clone(),
        atoms: opts.atoms,
        world_additions: world,
        arch: &arch,
        format: DepgraphFormat::Pretty,
        verbose: 0,
        empty: opts.empty,
        autounmask_write: opts.autounmask.0,
        autounmask_persist: opts.autounmask.1,
        autosolve_use: false,
        cycle_split: opts.cycle_split,
        resolver: opts.resolver,
        autounmask_widen: opts.widen,
        roots: &fix.roots,
        host_merge_root: &fix.root,
        onlydeps: opts.onlydeps,
        with_bdeps: opts.with_bdeps,
        root_deps_rdeps: false,
        deep: opts.deep,
        update: opts.update,
        newuse: opts.newuse,
        changed_use: false,
        selective: opts.selective,
        nodeps: false,
        extra_use_override: None,
        extra_package_use: extra,
        pending_config: None,
        binpkg_index: None,
        exclude: opts.exclude,
        resume_completed: opts.resume,
        pending_rebuilds: opts.pending_rebuilds,
        complete_graph: opts.complete_graph,
        quiet: true,
    }))
}

fn names(outcome: &super::DepgraphOutcome) -> Vec<String> {
    outcome.plan.iter().map(|p| p.cpv.to_string()).collect()
}

fn pair() -> Vec<Pkg> {
    vec![
        Pkg {
            cpv: "app-misc/foo-1",
            keywords: "amd64",
            depend: "app-misc/bar",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/bar-1",
            keywords: "amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
    ]
}

/// `bar-1` is installed. `consumer-1` is installed with `RDEPEND="<app-misc/bar-2"`.
/// `consumer-2` accepts `bar-2`, so a repair round can upgrade the consumer
/// instead of leaving the pin broken.
fn pinned_consumer() -> Vec<Pkg> {
    vec![
        Pkg {
            cpv: "app-misc/bar-1",
            keywords: "amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/bar-2",
            keywords: "amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/consumer-1",
            keywords: "amd64",
            depend: "<app-misc/bar-2",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/consumer-2",
            keywords: "amd64",
            depend: ">=app-misc/bar-2",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
    ]
}

fn masked_dep() -> Vec<Pkg> {
    vec![
        Pkg {
            cpv: "app-misc/qux-1",
            keywords: "amd64",
            depend: "app-misc/masked",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/masked-1",
            keywords: "~amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
    ]
}

#[test]
fn emptytree_orders_the_dependency_before_its_parent() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let mut opts = Solve::new(&atoms);
    opts.empty = true;
    let outcome = solve(&fix, opts);
    let planned = names(&outcome);
    let bar = planned.iter().position(|n| n == "app-misc/bar-1").unwrap();
    let foo = planned.iter().position(|n| n == "app-misc/foo-1").unwrap();
    assert!(bar < foo);
    assert!(outcome.build_blockers[foo].contains(&bar));
    assert_eq!(outcome.exit_code, 0);
}

#[test]
fn emptytree_still_plans_a_package_that_is_already_installed() {
    let fix = fixture(&pair(), &["app-misc/bar-1"]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let mut opts = Solve::new(&atoms);
    opts.empty = true;
    let planned = names(&solve(&fix, opts));
    assert!(planned.iter().any(|n| n == "app-misc/bar-1"));
    assert!(planned.iter().any(|n| n == "app-misc/foo-1"));
}

#[test]
fn exclude_removes_the_dependency_after_the_solve() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let excluded = ["app-misc/bar".to_string()];
    let mut opts = Solve::new(&atoms);
    opts.empty = true;
    opts.exclude = &excluded;
    let planned = names(&solve(&fix, opts));
    assert_eq!(planned, ["app-misc/foo-1"]);
}

#[test]
fn resume_omits_a_package_already_completed() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let mut opts = Solve::new(&atoms);
    opts.empty = true;
    opts.resume
        .insert((MergeRoot::Target, Cpv::parse("app-misc/bar-1").unwrap()));
    let planned = names(&solve(&fix, opts));
    assert_eq!(planned, ["app-misc/foo-1"]);
}

#[test]
fn noreplace_leaves_an_installed_target_out_of_the_plan() {
    let fix = fixture(&pair(), &["app-misc/foo-1", "app-misc/bar-1"]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let mut opts = Solve::new(&atoms);
    opts.selective = Some(true);
    assert!(names(&solve(&fix, opts)).is_empty());
}

#[test]
fn an_installed_target_is_reinstalled_when_the_resolve_is_not_selective() {
    let fix = fixture(&pair(), &["app-misc/foo-1", "app-misc/bar-1"]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let outcome = solve(&fix, Solve::new(&atoms));
    assert_eq!(names(&outcome), ["app-misc/foo-1"]);
    assert!(outcome.plan[0].reinstall);
}

#[test]
fn selective_n_reinstalls_a_target_update_would_keep() {
    let fix = fixture(&pair(), &["app-misc/foo-1", "app-misc/bar-1"]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let mut opts = Solve::new(&atoms);
    opts.update = true;
    assert!(
        names(&solve(&fix, opts)).is_empty(),
        "-u implies --selective"
    );
    let mut opts = Solve::new(&atoms);
    opts.update = true;
    opts.selective = Some(false);
    assert_eq!(names(&solve(&fix, opts)), ["app-misc/foo-1"]);
}

fn plain(cpv: &'static str, depend: &'static str, iuse: &'static str) -> Pkg {
    Pkg {
        cpv,
        keywords: "amd64",
        depend,
        rdepend: "",
        bdepend: "",
        iuse,
        slot: "0",
        required_use: "",
    }
}

/// `-N`, with emerge's default `--with-bdeps` under `--deep`
fn newuse(atoms: &[TargetAtom], deep: bool) -> Solve<'_> {
    let mut opts = Solve::new(atoms);
    opts.newuse = true;
    opts.deep = deep;
    opts.with_bdeps = deep;
    opts
}

// `-N` checks root targets, and every installed package only under `--deep`, even below a merged one. A drifted package is
// compared with the best visible version, whose new IUSE counts, and rebuilds onto it.
#[test]
fn newuse_checks_targets_or_everything_under_deep_against_the_best_version() {
    let runtime = |cpv, rdepend| Pkg {
        rdepend,
        ..plain(cpv, "", "")
    };
    let pkgs = [
        runtime("app-misc/top-1", "app-misc/dep"),
        plain("app-misc/dep-1", "", "foo"),
        plain("app-misc/dep-2", "", "foo"),
        plain("app-misc/other-1", "", ""),
        plain("app-misc/other-2", "", "bar"),
    ];
    let installed = ["app-misc/top-1", "app-misc/dep-1", "app-misc/other-1"];
    let fix = fixture(&pkgs, &installed);
    let top = [TargetAtom::explicit("app-misc/top")];
    assert!(
        names(&solve(&fix, newuse(&top, false))).is_empty(),
        "dep drifted, but is no target"
    );
    assert_eq!(names(&solve(&fix, newuse(&top, true))), ["app-misc/dep-2"]);
    let fresh = fixture(&pkgs, &["app-misc/dep-1", "app-misc/other-1"]);
    assert_eq!(
        names(&solve(&fresh, newuse(&top, false))),
        ["app-misc/top-1"],
        "a merged package's drifted dependency stays without --deep"
    );
    let other = [TargetAtom::explicit("app-misc/other")];
    assert_eq!(
        names(&solve(&fix, newuse(&other, false))),
        ["app-misc/other-2"],
        "other-1 matches its own ebuild; other-2 adds IUSE"
    );
}

// Under `-ND`, a rebuilt package's build tools the host already has are still checked.
#[test]
fn deep_newuse_checks_the_build_tools_of_a_rebuild() {
    let build = |cpv, iuse| Pkg {
        bdepend: "app-misc/tool",
        ..plain(cpv, "", iuse)
    };
    let pkgs = [
        build("app-misc/top-1", ""),
        build("app-misc/top-2", "bar"),
        plain("app-misc/tool-1", "", ""),
        plain("app-misc/tool-2", "", "baz"),
    ];
    let fix = fixture(&pkgs, &["app-misc/top-1", "app-misc/tool-1"]);
    let top = [TargetAtom::explicit("app-misc/top")];
    assert_eq!(names(&solve(&fix, newuse(&top, false))), ["app-misc/top-2"]);
    assert_eq!(
        names(&solve(&fix, newuse(&top, true))),
        ["app-misc/tool-2", "app-misc/top-2"]
    );
}

// An installed package rebuilt because a USE dependency needs a flag it was built without is solved
// as a rebuild: its build tools come into the plan and build first.
#[test]
fn a_use_rebuild_brings_its_build_tools_and_orders_them_first() {
    let pkgs = [
        Pkg {
            rdepend: "app-misc/lib[py_new]",
            ..plain("app-misc/top-1", "", "")
        },
        Pkg {
            bdepend: "app-misc/tool[py_new]",
            ..plain("app-misc/lib-1", "", "py_new")
        },
        plain("app-misc/tool-1", "", "py_new"),
    ];
    let fix = fixture(&pkgs, &[]);
    plant_installed(&fix.root, "app-misc/lib-1", "0", "", "py_new");
    plant_installed(&fix.root, "app-misc/tool-1", "0", "", "py_new");
    let make_conf = fix.root.join("etc/portage/make.conf");
    let mut text = std::fs::read_to_string(&make_conf).unwrap();
    text.push_str("USE=\"py_new\"\n");
    std::fs::write(&make_conf, text).unwrap();
    let atoms = [TargetAtom::explicit("app-misc/top")];
    assert_eq!(
        names(&solve(&fix, Solve::new(&atoms))),
        ["app-misc/tool-1", "app-misc/lib-1", "app-misc/top-1"]
    );
}

/// `app-misc/foo` and `app-misc/bar` with L10N flags, `L10N` declared by the profile, and `conf`
/// appended to make.conf and `package_use` written as package.use
fn l10n_fixture(conf: &str, package_use: &str) -> Fix {
    let pkgs = [
        plain("app-misc/foo-1", "", "l10n_de l10n_fr other"),
        plain("app-misc/bar-1", "", "l10n_de"),
    ];
    let fix = fixture(&pkgs, &[]);
    let defaults = fix.set.main().path().join("profiles/base/make.defaults");
    std::fs::write(
        &defaults,
        "ARCH=\"amd64\"\nACCEPT_KEYWORDS=\"amd64\"\nUSE_EXPAND=\"L10N\"\n",
    )
    .unwrap();
    let make_conf = fix.root.join("etc/portage/make.conf");
    let mut text = std::fs::read_to_string(&make_conf).unwrap();
    text.push_str(conf);
    std::fs::write(&make_conf, text).unwrap();
    std::fs::write(fix.root.join("etc/portage/package.use"), package_use).unwrap();
    fix
}

/// The `l10n_` flags each planned package builds with
fn l10n_flags(fix: &Fix) -> Vec<(String, Vec<String>)> {
    let atoms = [
        TargetAtom::explicit("app-misc/foo"),
        TargetAtom::explicit("app-misc/bar"),
    ];
    let mut out: Vec<_> = solve(fix, Solve::new(&atoms))
        .plan
        .iter()
        .map(|p| {
            let mut flags: Vec<String> = p
                .use_flags
                .iter()
                .map(|f| f.as_str().to_owned())
                .filter(|f| f.starts_with("l10n_"))
                .collect();
            flags.sort();
            (p.cpv.cpn.to_string(), flags)
        })
        .collect();
    out.sort();
    out
}

// `L10N="*"` enables every L10N value in a package's IUSE, over a narrower package.use disable.
#[test]
fn a_use_expand_wildcard_enables_every_value_in_iuse() {
    let fix = l10n_fixture("L10N=\"*\"\n", "app-misc/bar -l10n_de\n");
    assert_eq!(
        l10n_flags(&fix),
        [
            ("app-misc/bar".to_owned(), vec!["l10n_de".to_owned()]),
            (
                "app-misc/foo".to_owned(),
                vec!["l10n_de".to_owned(), "l10n_fr".to_owned()]
            ),
        ]
    );
}

// A wildcard token expands in place, so a later `-value` in any layer stays off; a make.conf
// `L10N="*"` stays a literal that wins. Each row checked with emerge on sys-apps/man-pages.
#[test]
fn a_wildcard_token_expands_where_it_stands() {
    let cases: [(&str, &str, &[&str]); 9] = [
        ("L10N=\"fr\"\n", "app-misc/foo -* l10n_de\n", &["l10n_de"]),
        ("", "app-misc/foo L10N: * -de\n", &["l10n_fr"]),
        ("", "app-misc/foo L10N: -de *\n", &["l10n_de", "l10n_fr"]),
        (
            "",
            "app-misc/foo L10N: *\napp-misc/foo L10N: -de\n",
            &["l10n_fr"],
        ),
        (
            "",
            "app-misc/foo L10N: *\n=app-misc/foo-0 L10N: * -de\n",
            &["l10n_de", "l10n_fr"],
        ),
        ("L10N=\"* -de\"\n", "", &["l10n_de", "l10n_fr"]),
        ("USE=\"${USE} l10n_* -l10n_de\"\n", "", &["l10n_fr"]),
        (
            "USE=\"${USE} l10n_*\"\n",
            "app-misc/foo -l10n_de\n",
            &["l10n_fr"],
        ),
        ("USE=\"${USE} l10n_de l10n_* -l10n_de\"\n", "", &["l10n_fr"]),
    ];
    for (conf, package_use, want) in cases {
        let fix = l10n_fixture(conf, package_use);
        let foo = l10n_flags(&fix)
            .into_iter()
            .find(|(cpn, _)| cpn == "app-misc/foo")
            .unwrap()
            .1;
        assert_eq!(foo, want, "make.conf {conf:?}, package.use {package_use:?}");
    }
}

// A make.conf USE_EXPAND variable replaces its group after the layer's own USE, ignores
// `-value`, and keeps `*` as a literal. Each row checked with emerge on sys-apps/man-pages.
#[test]
fn a_use_expand_assignment_replaces_its_group() {
    let cases: [(&str, &[&str]); 3] = [
        ("L10N=\"de fr -de\"\n", &["l10n_de", "l10n_fr"]),
        ("L10N=\"* -*\"\n", &["l10n_de", "l10n_fr"]),
        ("USE=\"${USE} l10n_fr\"\nL10N=\"de\"\n", &["l10n_de"]),
    ];
    for (conf, want) in cases {
        let fix = l10n_fixture(conf, "");
        let foo = l10n_flags(&fix)
            .into_iter()
            .find(|(cpn, _)| cpn == "app-misc/foo")
            .unwrap()
            .1;
        assert_eq!(foo, want, "make.conf {conf:?}");
    }
}

// `cat/pkg L10N: *` in package.use reaches only that package.
#[test]
fn a_package_use_wildcard_stays_with_its_package() {
    let fix = l10n_fixture("", "app-misc/foo L10N: *\n");
    assert_eq!(
        l10n_flags(&fix),
        [
            ("app-misc/bar".to_owned(), Vec::new()),
            (
                "app-misc/foo".to_owned(),
                vec!["l10n_de".to_owned(), "l10n_fr".to_owned()]
            ),
        ]
    );
}

#[test]
fn onlydeps_plans_the_dependency_and_omits_the_target() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let mut opts = Solve::new(&atoms);
    opts.empty = true;
    opts.onlydeps = true;
    assert_eq!(names(&solve(&fix, opts)), ["app-misc/bar-1"]);
}

/// `flagged-1` has `IUSE=foo` (off), `flagged-2` has no `foo`, `defaulted-1` has `IUSE=+foo`
fn flagged() -> Vec<Pkg> {
    let pkg = |cpv, iuse| Pkg {
        cpv,
        keywords: "amd64",
        depend: "",
        rdepend: "",
        bdepend: "",
        iuse,
        slot: "0",
        required_use: "",
    };
    vec![
        pkg("app-misc/flagged-1", "foo"),
        pkg("app-misc/flagged-2", ""),
        pkg("app-misc/defaulted-1", "+foo"),
    ]
}

#[test]
fn a_target_use_requirement_picks_a_version_with_the_flag_and_asks_for_it() {
    let fix = fixture(&flagged(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/flagged[foo]")];
    let outcome = solve(&fix, Solve::new(&atoms));
    assert_eq!(names(&outcome), ["app-misc/flagged-1"]);
    assert_eq!(
        outcome.exit_code, 1,
        "foo is off, so a USE change is required"
    );
    assert!(
        outcome.plan_listed,
        "a quiet run still lists a plan that needs config changes, as emerge does"
    );
    let change = |c: &crate::activity::ConfigChange| {
        let tokens: Vec<&str> = c.tokens.iter().map(|t| &**t).collect();
        (c.file.to_string(), c.atom.to_string(), tokens.join(" "))
    };
    let changes: Vec<_> = outcome.config_needs.changes.iter().map(change).collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].0, "package.use");
    assert!(changes[0].1.contains("app-misc/flagged"), "{changes:?}");
    assert_eq!(changes[0].2, "foo");
    assert!(outcome.config_needs.problems.is_empty());
}

#[test]
fn autounmask_write_writes_package_use_only_when_the_run_may_persist() {
    let atoms = [TargetAtom::explicit("app-misc/flagged[foo]")];
    for (persist, written) in [
        (AutounmaskPersist::Never, false),
        (AutounmaskPersist::Always, true),
    ] {
        let fix = fixture(&flagged(), &[]);
        let opts = Solve {
            autounmask: (true, persist),
            ..Solve::new(&atoms)
        };
        assert_eq!(solve(&fix, opts).exit_code, 1);
        let package_use = fix.root.join("etc/portage/package.use");
        assert_eq!(package_use.exists(), written, "{persist:?}");
    }
}

#[test]
fn a_target_use_requirement_already_met_needs_no_change() {
    let fix = fixture(&flagged(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/defaulted[foo]")];
    let outcome = solve(&fix, Solve::new(&atoms));
    assert_eq!(names(&outcome), ["app-misc/defaulted-1"]);
    assert_eq!(outcome.exit_code, 0);
    assert!(
        !outcome.plan_listed,
        "a quiet run with nothing to fix lists no plan"
    );
}

#[test]
fn a_target_use_requirement_no_version_has_is_unsatisfiable() {
    let fix = fixture(&flagged(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/flagged[nosuchflag]")];
    let Err(err) = try_solve(&fix, Solve::new(&atoms)) else {
        panic!("a flag no version has must not resolve");
    };
    let message = err
        .downcast_ref::<crate::error::UnsatisfiableTarget>()
        .map(|e| e.0.clone())
        .unwrap_or_default();
    assert!(message.contains("Missing IUSE: nosuchflag"), "{err:#}");
}

// A target's sub-slot picks among the versions of its slot, `=` or not; one no version has is unsatisfiable.
#[test]
fn a_target_sub_slot_pins_the_version() {
    let subslotted = |cpv, slot| Pkg {
        slot,
        required_use: "",
        ..plain(cpv, "", "")
    };
    let pkgs = [
        subslotted("app-misc/lib-1", "0/1"),
        subslotted("app-misc/lib-2", "0/2"),
    ];
    let fix = fixture(&pkgs, &[]);
    for atom in ["app-misc/lib:0/1", "app-misc/lib:0/1="] {
        let atoms = [TargetAtom::explicit(atom)];
        assert_eq!(
            names(&solve(&fix, Solve::new(&atoms))),
            ["app-misc/lib-1"],
            "{atom}"
        );
    }
    let atoms = [TargetAtom::explicit("app-misc/lib:0/3")];
    assert!(
        try_solve(&fix, Solve::new(&atoms)).is_err(),
        "no version has sub-slot 3"
    );
}

// A target masked in package.mask is reported with the file and the comment above the entry.
#[test]
fn a_masked_target_shows_the_mask_file_and_comment() {
    let fix = fixture(&pair(), &[]);
    let mask = fix.root.join("etc/portage/package.mask");
    std::fs::write(&mask, "# Broken on this box, see bug 1.\napp-misc/foo\n").unwrap();
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let Err(err) = try_solve(&fix, Solve::new(&atoms)) else {
        panic!("a masked target must not resolve");
    };
    let message = err
        .downcast_ref::<crate::error::UnsatisfiableTarget>()
        .map(|e| e.0.clone())
        .unwrap_or_default();
    assert!(
        message.contains(&format!(
            "    {mask}:\n    # Broken on this box, see bug 1."
        )),
        "{message}"
    );
}

#[test]
fn every_fatal_unsatisfiable_target_is_reported() {
    let pkgs = [
        Pkg {
            cpv: "app-misc/flagged-1",
            keywords: "amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "foo",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/gone-1",
            keywords: "",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
    ];
    let fix = fixture(&pkgs, &[]);
    let atoms = [
        TargetAtom::explicit("app-misc/flagged[nosuchflag]"),
        TargetAtom::explicit("app-misc/gone"),
    ];
    let Err(err) = try_solve(&fix, Solve::new(&atoms)) else {
        panic!("unsatisfiable targets must not resolve");
    };
    let message = err
        .downcast_ref::<crate::error::UnsatisfiableTarget>()
        .map(|e| e.0.clone())
        .unwrap_or_default();
    let flagged = message
        .find("app-misc/flagged[nosuchflag]")
        .expect(&message);
    let gone = message.find("app-misc/gone").expect(&message);
    assert!(flagged < gone, "{message}");
    assert!(message.contains("Missing IUSE: nosuchflag"), "{message}");
    assert!(message.contains("missing keyword"), "{message}");
}

#[test]
fn a_keyword_dropped_dependency_is_not_installable() {
    let fix = fixture(&masked_dep(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/qux")];
    let outcome = solve(&fix, Solve::new(&atoms));
    let planned = names(&outcome);
    assert!(
        planned.iter().any(|n| n == "app-misc/qux-1"),
        "plan was {planned:?}"
    );
    assert!(
        !planned.iter().any(|n| n == "app-misc/masked-1"),
        "plan was {planned:?}"
    );
    assert_eq!(outcome.exit_code, 1);
    let files: Vec<&str> = outcome
        .config_needs
        .changes
        .iter()
        .map(|c| &*c.file)
        .collect();
    assert!(
        files.contains(&"package.accept_keywords"),
        "{:?}",
        outcome.config_needs
    );
}

#[test]
fn complete_graph_pulls_the_installed_package_whose_pin_the_update_breaks() {
    let fix = fixture(&pinned_consumer(), &[]);
    plant_vdb(&fix.root, "app-misc/bar-1");
    plant_vdb_rdepend(&fix.root, "app-misc/consumer-1", Some("<app-misc/bar-2"));
    let atoms = [TargetAtom::explicit("app-misc/bar")];

    let mut update = Solve::new(&atoms);
    update.update = true;
    update.deep = true;
    assert_eq!(names(&solve(&fix, update)), ["app-misc/bar-2"]);

    let mut repair = Solve::new(&atoms);
    repair.update = true;
    repair.deep = true;
    repair.complete_graph = true;
    let planned = names(&solve(&fix, repair));
    let bar = planned
        .iter()
        .position(|n| n == "app-misc/bar-2")
        .unwrap_or_else(|| panic!("plan was {planned:?}"));
    let consumer = planned
        .iter()
        .position(|n| n == "app-misc/consumer-2")
        .unwrap_or_else(|| panic!("plan was {planned:?}"));
    assert!(bar < consumer, "plan was {planned:?}");
}

#[test]
fn complete_graph_keeps_the_pulled_in_package_through_the_build_dep_trim() {
    let mut pkgs = pinned_consumer();
    pkgs.retain(|p| p.cpv != "app-misc/consumer-1");
    let fix = fixture(&pkgs, &[]);
    plant_vdb(&fix.root, "app-misc/bar-1");
    plant_vdb_rdepend(&fix.root, "app-misc/consumer-1", Some("<app-misc/bar-2"));
    let atoms = [TargetAtom::explicit("app-misc/bar")];

    let mut repair = Solve::new(&atoms);
    repair.update = true;
    repair.with_bdeps = true;
    repair.complete_graph = true;
    let planned = names(&solve(&fix, repair));
    assert!(
        planned.iter().any(|n| n == "app-misc/consumer-2"),
        "plan was {planned:?}"
    );
}

#[test]
fn complete_graph_keeps_the_plan_when_the_broken_package_cannot_follow() {
    let fix = fixture(&pinned_consumer()[..2], &[]);
    plant_vdb(&fix.root, "app-misc/bar-1");
    plant_vdb_rdepend(&fix.root, "app-misc/consumer-1", Some("<app-misc/bar-2"));
    let atoms = [TargetAtom::explicit(">=app-misc/bar-2")];

    let mut repair = Solve::new(&atoms);
    repair.complete_graph = true;
    assert_eq!(names(&solve(&fix, repair)), ["app-misc/bar-2"]);
}

#[test]
fn complete_graph_without_update_keeps_the_installed_pin() {
    let fix = fixture(&pinned_consumer()[..2], &[]);
    plant_vdb(&fix.root, "app-misc/bar-1");
    plant_vdb_rdepend(&fix.root, "app-misc/consumer-1", Some("<app-misc/bar-2"));
    let atoms = [TargetAtom::explicit("app-misc/bar")];

    let mut repair = Solve::new(&atoms);
    repair.complete_graph = true;
    assert_eq!(names(&solve(&fix, repair)), ["app-misc/bar-1"]);
}

#[test]
fn widen_schedules_a_testing_keyword_dependency_the_strict_solve_drops() {
    let fix = fixture(&masked_dep(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/qux")];
    let strict = names(&solve(&fix, Solve::new(&atoms)));
    assert!(
        !strict.iter().any(|n| n == "app-misc/masked-1"),
        "strict plan was {strict:?}"
    );

    let mut opts = Solve::new(&atoms);
    opts.widen = true;
    let widened = names(&solve(&fix, opts));
    assert!(
        widened.iter().any(|n| n == "app-misc/masked-1"),
        "widened plan was {widened:?}"
    );
    let masked = widened
        .iter()
        .position(|n| n == "app-misc/masked-1")
        .unwrap();
    let qux = widened.iter().position(|n| n == "app-misc/qux-1").unwrap();
    assert!(masked < qux);
}

#[test]
fn a_missing_explicit_atom_is_fatal() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/missing")];
    let arch = Arch::intern("amd64");
    let world: &[Dep] = &[];
    let extra: &[(Dep, Vec<gentoo_core::UseToken>)] = &[];
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(depgraph(DepgraphOpts {
            set: fix.set.clone(),
            atoms: &atoms,
            world_additions: world,
            arch: &arch,
            format: DepgraphFormat::Pretty,
            verbose: 0,
            empty: false,
            autounmask_write: false,
            autounmask_persist: AutounmaskPersist::Never,
            autosolve_use: false,
            cycle_split: false,
            autounmask_widen: false,
            roots: &fix.roots,
            host_merge_root: &fix.root,
            onlydeps: false,
            with_bdeps: false,
            root_deps_rdeps: false,
            deep: false,
            update: false,
            newuse: false,
            changed_use: false,
            resolver: crate::cli::Resolver::Pubgrub,
            selective: None,
            nodeps: false,
            extra_use_override: None,
            extra_package_use: extra,
            pending_config: None,
            binpkg_index: None,
            exclude: &[],
            resume_completed: HashSet::new(),
            pending_rebuilds: HashSet::new(),
            complete_graph: false,
            quiet: true,
        }));
    let Err(err) = result else {
        panic!("a missing explicit atom must abort the resolve");
    };
    let msg = format!("{err:#}");
    assert!(msg.contains("app-misc/missing"), "{msg}");
}

#[test]
fn a_missing_world_member_does_not_abort() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom {
        atom: "app-misc/missing".to_string(),
        origin: super::targets::TargetOrigin::Set("world".to_string()),
    }];
    let outcome = solve(&fix, Solve::new(&atoms));
    assert!(outcome.plan.is_empty());
    assert_eq!(outcome.exit_code, 0);
}

#[cfg(feature = "resolvo")]
#[test]
fn resolvo_resolver_shapes_a_plan() {
    let fix = fixture(&pair(), &[]);
    let atoms = [TargetAtom::explicit("app-misc/foo")];
    let outcome = solve(&fix, Solve::new(&atoms).resolver(Resolver::Resolvo));
    let names: Vec<&str> = outcome
        .plan
        .iter()
        .map(|m| m.cpv.cpn.package.as_str())
        .collect();
    assert!(
        names.contains(&"foo") && names.contains(&"bar"),
        "{names:?}"
    );
}

#[cfg(feature = "resolvo")]
#[test]
fn resolvo_widened_retry_matches_pubgrub() {
    let config = |outcome: &super::DepgraphOutcome| -> Vec<(String, String, String)> {
        let change = |c: &crate::activity::ConfigChange| {
            let tokens: Vec<&str> = c.tokens.iter().map(|t| &**t).collect();
            (c.file.to_string(), c.atom.to_string(), tokens.join(" "))
        };
        outcome.config_needs.changes.iter().map(change).collect()
    };
    for depend in ["app-misc/masked", "app-misc/masked:0"] {
        let mut pkgs = masked_dep();
        pkgs[0].depend = depend;
        let fix = fixture(&pkgs, &[]);
        let atoms = [TargetAtom::explicit("app-misc/qux")];
        let run = |resolver| {
            let mut opts = Solve::new(&atoms).resolver(resolver);
            opts.widen = true;
            solve(&fix, opts)
        };
        let pubgrub = run(Resolver::Pubgrub);
        let resolvo = run(Resolver::Resolvo);
        assert_eq!(
            names(&resolvo),
            ["app-misc/masked-1", "app-misc/qux-1"],
            "{depend}"
        );
        assert_eq!(names(&resolvo), names(&pubgrub), "{depend}");
        assert_eq!(resolvo.exit_code, pubgrub.exit_code, "{depend}");
        assert!(
            config(&resolvo)
                .iter()
                .any(|(file, atom, _)| file == "package.accept_keywords"
                    && atom.contains("app-misc/masked")),
            "{depend}: {:?}",
            resolvo.config_needs
        );
        assert_eq!(config(&resolvo), config(&pubgrub), "{depend}");
    }
}

#[test]
fn apply_order_filters_reappends_a_reinstall_missing_from_the_order() {
    let cpn = Cpn::parse("app-misc/re").unwrap();
    let pkg = PortagePackage::slotted(cpn, Interned::intern("0"));
    let ver = Version::parse("1").unwrap();
    let (order, excluded, resumed) = apply_order_filters(
        Vec::new(),
        &[(pkg.clone(), ver.clone(), None)],
        &[],
        &HashSet::new(),
        false,
    );
    assert_eq!(order, vec![(pkg, ver)]);
    assert_eq!((excluded, resumed), (0, 0));
}

#[test]
fn apply_order_filters_counts_exclude_and_resume_and_drops_host_rows() {
    let target =
        PortagePackage::slotted(Cpn::parse("app-misc/foo").unwrap(), Interned::intern("0"));
    let host = PortagePackage::slotted_at(
        Cpn::parse("app-misc/tool").unwrap(),
        Interned::intern("0"),
        MergeRoot::Host,
    );
    let ver = Version::parse("1").unwrap();
    let order = vec![(target.clone(), ver.clone()), (host, ver.clone())];
    let exclude = [Dep::parse("app-misc/foo").unwrap()];
    let mut resume = HashSet::new();
    resume.insert((MergeRoot::Host, Cpv::parse("app-misc/tool-1").unwrap()));
    let (kept, excluded, resumed) = apply_order_filters(order, &[], &exclude, &resume, true);
    assert!(kept.is_empty());
    assert_eq!((excluded, resumed), (1, 1));
}

fn masked_names(outcome: &super::DepgraphOutcome) -> Vec<String> {
    outcome
        .masked_installed
        .iter()
        .map(|(cpv, _)| cpv.to_string())
        .collect()
}

#[test]
fn a_masked_installed_package_is_reported_when_nothing_replaces_it() {
    let pkgs = vec![
        Pkg {
            cpv: "app-misc/consumer-1",
            keywords: "amd64",
            depend: "app-misc/bar",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/bar-1",
            keywords: "~amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
    ];
    let fix = fixture(&pkgs, &[]);
    plant_installed(&fix.root, "app-misc/bar-1", "0", "", "");
    let atoms = [TargetAtom::explicit("app-misc/consumer")];
    let outcome = solve(&fix, Solve::new(&atoms));
    assert_eq!(names(&outcome), ["app-misc/consumer-1"]);
    assert_eq!(masked_names(&outcome), ["app-misc/bar-1"]);
    // The kept package is still a dropped keyword dep, so autounmask fails
    // the plan. The warning itself is not what sets the exit code.
    assert_eq!(outcome.exit_code, 1);
}

#[test]
fn a_masked_installed_package_is_not_reported_when_its_slot_is_upgraded() {
    let pkgs = vec![
        Pkg {
            cpv: "app-misc/other-1",
            keywords: "amd64",
            depend: ">=app-misc/bar-2",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/bar-1",
            keywords: "~amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/bar-2",
            keywords: "amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
    ];
    let fix = fixture(&pkgs, &[]);
    plant_installed(&fix.root, "app-misc/bar-1", "0", "", "");
    // The first atom matches only the masked installed version and is dropped.
    let atoms = [
        TargetAtom::explicit("<app-misc/bar-2"),
        TargetAtom::explicit("app-misc/other"),
    ];
    let mut opts = Solve::new(&atoms);
    opts.selective = Some(true);
    let outcome = solve(&fix, opts);
    assert_eq!(names(&outcome), ["app-misc/bar-2", "app-misc/other-1"]);
    assert!(
        masked_names(&outcome).is_empty(),
        "masked was {:?}",
        masked_names(&outcome)
    );
}

#[test]
fn a_masked_installed_package_in_another_slot_is_not_reported() {
    let pkgs = vec![
        Pkg {
            cpv: "app-misc/consumer-1",
            keywords: "amd64",
            depend: "app-misc/bar:0",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "0",
            required_use: "",
        },
        Pkg {
            cpv: "app-misc/bar-1",
            keywords: "~amd64",
            depend: "",
            rdepend: "",
            bdepend: "",
            iuse: "",
            slot: "1",
            required_use: "",
        },
    ];
    let fix = fixture(&pkgs, &[]);
    plant_installed(&fix.root, "app-misc/bar-1", "0", "", "");
    let atoms = [TargetAtom::explicit("app-misc/consumer")];
    let outcome = solve(&fix, Solve::new(&atoms));
    assert_eq!(names(&outcome), ["app-misc/consumer-1"]);
    assert!(
        masked_names(&outcome).is_empty(),
        "masked was {:?}",
        masked_names(&outcome)
    );
    assert_eq!(outcome.exit_code, 0);
}

#[test]
fn settle_repairs_splits_pulled_in_held_back_and_still_broken() {
    let held = |proposed: &str, owner: &str| HeldBack {
        proposed: Cpv::parse(proposed).unwrap(),
        dep: Dep::parse("<app-misc/bar-2").unwrap(),
        owner: Cpv::parse(owner).unwrap(),
    };
    let tried = vec![
        held("app-misc/bar-2", "app-misc/pulled-1"),
        held("app-misc/bar-2", "app-misc/pulled-1"),
        held("app-misc/bar-2", "app-misc/kept-1"),
        held("app-misc/baz-2", "app-misc/broken-1"),
    ];
    let slot = Some(Interned::intern("0"));
    let order = [(
        PortagePackage::slotted(
            Cpn::parse("app-misc/pulled").unwrap(),
            Interned::intern("0"),
        ),
        Version::parse("2").unwrap(),
    )];
    let proposed = [super::conflicts::ProposedPkg {
        cpn: Cpn::parse("app-misc/baz").unwrap(),
        slot,
        subslot: None,
        version: Version::parse("2").unwrap(),
    }];
    let (pulled_in, held_back) = settle_repairs(tried, &order, &proposed);
    assert_eq!(pulled_in, [Cpn::parse("app-misc/pulled").unwrap()]);
    let held_back: Vec<String> = held_back.iter().map(|h| h.owner.to_string()).collect();
    assert_eq!(held_back, ["app-misc/kept-1"]);
}

#[test]
fn a_blocked_package_only_the_installed_record_still_needs_is_unmerged() {
    let pkg = |cpv, depend| Pkg {
        cpv,
        keywords: "amd64",
        depend,
        rdepend: "",
        bdepend: "",
        iuse: "",
        slot: "0",
        required_use: "",
    };
    let fix = fixture(
        &[
            pkg("app-misc/x-1", "!app-misc/y"),
            pkg("app-misc/y-1", ""),
            pkg("app-misc/z-1", ""),
        ],
        &[],
    );
    plant_vdb(&fix.root, "app-misc/y-1");
    plant_vdb_rdepend(&fix.root, "app-misc/z-1", Some("app-misc/y"));
    let atoms = [TargetAtom::explicit("app-misc/x")];

    let outcome = solve(&fix, Solve::new(&atoms));
    let unmerged: Vec<String> = outcome.unmerges.iter().map(|u| u.cpv.to_string()).collect();
    assert_eq!(unmerged, ["app-misc/y-1"]);
}

// A `:*` dep keeps the installed slot that satisfies it unless updating: emerge -D, -ND and
// -UD leave automake:1.18 for libtool's `>=automake-1.13:*`; -uD moves to the new slot.
#[test]
fn deep_without_update_keeps_an_installed_any_slot_choice() {
    let slotted = |cpv, slot| Pkg {
        slot,
        required_use: "",
        ..plain(cpv, "", "")
    };
    let pkgs = [
        Pkg {
            rdepend: ">=app-misc/tool-1:*",
            ..plain("app-misc/top-1", "", "")
        },
        slotted("app-misc/tool-1", "1"),
        slotted("app-misc/tool-2", "2"),
    ];
    let fix = fixture(&pkgs, &["app-misc/top-1"]);
    plant_installed(&fix.root, "app-misc/tool-1", "1", "", "");
    let top = [TargetAtom::explicit("app-misc/top")];
    let mut deep = Solve::new(&top);
    deep.deep = true;
    assert_eq!(names(&solve(&fix, deep)), ["app-misc/top-1"]);
    let mut update = Solve::new(&top);
    update.deep = true;
    update.update = true;
    assert_eq!(names(&solve(&fix, update)), ["app-misc/tool-2"]);
}

// The best version is the highest by version, not the last read: `1.10` beats `1.9`, whose
// missing IUSE must not make the installed `1.10` look drifted.
#[test]
fn newuse_compares_with_the_highest_version_not_the_last_listed() {
    let pkgs = [
        plain("app-misc/kbd-1.10", "", "xkb"),
        plain("app-misc/kbd-1.9", "", ""),
    ];
    let fix = fixture(&pkgs, &[]);
    plant_installed(&fix.root, "app-misc/kbd-1.10", "0", "", "xkb");
    let kbd = [TargetAtom::explicit("app-misc/kbd")];
    assert!(names(&solve(&fix, newuse(&kbd, false))).is_empty());
}

// emerge counts an IUSE flag the best version dropped even if it was never enabled.
#[test]
fn newuse_rebuilds_when_the_best_version_drops_a_disabled_flag() {
    let pkgs = [
        plain("app-misc/json-1", "", "doc"),
        plain("app-misc/json-2", "", ""),
    ];
    let fix = fixture(&pkgs, &[]);
    plant_installed(&fix.root, "app-misc/json-1", "0", "", "doc");
    let json = [TargetAtom::explicit("app-misc/json")];
    assert_eq!(
        names(&solve(&fix, newuse(&json, false))),
        ["app-misc/json-2"]
    );
}

/// The docbook bootstrap cycle: dxsl -R-> bdc -R-> ul -B(nls)-> po4a -B-> dxsl.
fn docbook_cycle() -> Vec<Pkg> {
    let pkg = |cpv, rdepend, bdepend, iuse| Pkg {
        cpv,
        keywords: "amd64",
        depend: "",
        rdepend,
        bdepend,
        iuse,
        slot: "0",
        required_use: "",
    };
    vec![
        pkg("app-text/dxsl-1", "app-text/bdc", "", ""),
        pkg(
            "app-text/bdc-1",
            "|| ( sys-apps/ul app-misc/getopt )",
            "",
            "",
        ),
        pkg("sys-apps/ul-1", "", "nls? ( app-text/po4a )", "+nls"),
        pkg("app-text/po4a-1", "", "app-text/dxsl", ""),
    ]
}

#[test]
fn cycle_split_builds_the_package_flag_off_first_then_rebuilds_it() {
    let fix = fixture(&docbook_cycle(), &[]);
    let atoms = [TargetAtom::explicit("app-text/dxsl")];
    let plain = solve(
        &fix,
        Solve {
            cycle_split: false,
            ..Solve::new(&atoms)
        },
    );
    assert_eq!(
        names(&plain)
            .iter()
            .filter(|n| *n == "sys-apps/ul-1")
            .count(),
        1
    );

    let outcome = solve(
        &fix,
        Solve {
            cycle_split: true,
            ..Solve::new(&atoms)
        },
    );
    assert_eq!(
        names(&outcome),
        [
            "sys-apps/ul-1",
            "app-text/bdc-1",
            "app-text/dxsl-1",
            "app-text/po4a-1",
            "sys-apps/ul-1"
        ]
    );
    let has_nls = |i: usize| {
        outcome.plan[i]
            .use_flags
            .iter()
            .any(|f| f.as_str() == "nls")
    };
    assert!(!has_nls(0) && has_nls(4));
    // The rebuild must not be skipped as already in the VDB once the first build is merged.
    assert!(outcome.plan[0].rebuilt_later && !outcome.plan[0].reinstall);
    assert!(outcome.plan[4].reinstall && !outcome.plan[4].rebuilt_later);
    let mut rebuild_blockers = outcome.build_blockers[4].clone();
    rebuild_blockers.sort_unstable();
    assert_eq!(
        rebuild_blockers,
        [0, 3],
        "the rebuild waits for the first build and po4a"
    );
    for (i, blockers) in outcome.build_blockers.iter().enumerate() {
        assert!(
            blockers.iter().all(|&b| b < i),
            "entry {i} waits on a later one: {blockers:?}"
        );
    }
}

#[cfg(feature = "resolvo")]
#[test]
fn resolvo_cycle_split_builds_the_package_flag_off_first_then_rebuilds_it() {
    let fix = fixture(&docbook_cycle(), &[]);
    let atoms = [TargetAtom::explicit("app-text/dxsl")];
    let resolvo = |cycle_split| {
        solve(
            &fix,
            Solve {
                cycle_split,
                ..Solve::new(&atoms).resolver(Resolver::Resolvo)
            },
        )
    };
    let ul_builds = |outcome: &super::DepgraphOutcome| {
        names(outcome)
            .iter()
            .filter(|n| *n == "sys-apps/ul-1")
            .count()
    };
    assert_eq!(ul_builds(&resolvo(false)), 1);

    let outcome = resolvo(true);
    assert_eq!(ul_builds(&outcome), 2, "{:?}", names(&outcome));
    let ul: Vec<usize> = (0..outcome.plan.len())
        .filter(|&i| outcome.plan[i].cpv.to_string() == "sys-apps/ul-1")
        .collect();
    let has_nls = |i: usize| {
        outcome.plan[i]
            .use_flags
            .iter()
            .any(|f| f.as_str() == "nls")
    };
    assert!(!has_nls(ul[0]) && has_nls(ul[1]));
    let po4a = names(&outcome)
        .iter()
        .position(|n| n == "app-text/po4a-1")
        .unwrap();
    assert!(ul[0] < po4a && po4a < ul[1], "{:?}", names(&outcome));
}

#[cfg(feature = "resolvo")]
#[test]
fn resolvo_cycle_split_never_turns_off_a_flag_that_is_already_off() {
    let mut pkgs = docbook_cycle();
    pkgs[2].bdepend = "!nls? ( app-text/po4a )";
    pkgs[2].iuse = "nls";
    let fix = fixture(&pkgs, &[]);
    let atoms = [TargetAtom::explicit("app-text/dxsl")];
    let outcome = solve(&fix, Solve::new(&atoms).resolver(Resolver::Resolvo));
    let ul = names(&outcome)
        .iter()
        .filter(|n| *n == "sys-apps/ul-1")
        .count();
    assert_eq!(ul, 1, "{:?}", names(&outcome));
}

#[test]
fn cycle_split_opens_two_independent_cycles() {
    let pkgs: Vec<Pkg> = ["x", "y"]
        .into_iter()
        .flat_map(|p| {
            let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
            let pkg = |name: &str, rdepend: String, bdepend: String, iuse| Pkg {
                cpv: leak(format!("app-misc/{p}{name}-1")),
                keywords: "amd64",
                depend: "",
                rdepend: leak(rdepend),
                bdepend: leak(bdepend),
                iuse,
                slot: "0",
                required_use: "",
            };
            [
                pkg("top", format!("app-misc/{p}mid"), String::new(), ""),
                pkg("mid", format!("app-misc/{p}ul"), String::new(), ""),
                pkg(
                    "ul",
                    String::new(),
                    format!("nls? ( app-misc/{p}tool )"),
                    "+nls",
                ),
                pkg("tool", String::new(), format!("app-misc/{p}top"), ""),
            ]
        })
        .collect();
    let fix = fixture(&pkgs, &[]);
    let atoms = [
        TargetAtom::explicit("app-misc/xtop"),
        TargetAtom::explicit("app-misc/ytop"),
    ];
    let outcome = solve(
        &fix,
        Solve {
            cycle_split: true,
            ..Solve::new(&atoms)
        },
    );
    let names = names(&outcome);
    for p in ["x", "y"] {
        let ul = format!("app-misc/{p}ul-1");
        let tool = format!("app-misc/{p}tool-1");
        let first = names.iter().position(|n| *n == ul).unwrap();
        let rebuild = names.iter().rposition(|n| *n == ul).unwrap();
        let tool = names.iter().position(|n| *n == tool).unwrap();
        assert!(first < tool && tool < rebuild, "{names:?}");
        let has_nls = |i: usize| {
            outcome.plan[i]
                .use_flags
                .iter()
                .any(|f| f.as_str() == "nls")
        };
        assert!(!has_nls(first) && has_nls(rebuild), "{names:?}");
    }
}

#[test]
fn cycle_split_turns_off_the_flags_required_use_ties_to_the_split_flag() {
    let mut pkgs = docbook_cycle();
    let ul = pkgs.iter_mut().find(|p| p.cpv == "sys-apps/ul-1").unwrap();
    ul.depend = "pam? ( sys-libs/pam )";
    ul.iuse = "+nls +pam +su";
    ul.required_use = "su? ( pam )";
    pkgs.push(Pkg {
        cpv: "sys-libs/pam-1",
        bdepend: "app-text/ns",
        ..plain("sys-libs/pam-1", "", "")
    });
    pkgs.push(Pkg {
        rdepend: "app-text/bdc",
        ..plain("app-text/ns-1", "", "")
    });
    let fix = fixture(&pkgs, &[]);
    let atoms = [
        TargetAtom::explicit("app-text/dxsl"),
        TargetAtom::explicit("app-text/ns"),
    ];
    let outcome = solve(
        &fix,
        Solve {
            cycle_split: true,
            ..Solve::new(&atoms)
        },
    );
    let names = names(&outcome);
    let at = |n: &str| names.iter().position(|x| x == n).unwrap();
    let first = at("sys-apps/ul-1");
    let rebuild = names.iter().rposition(|n| n == "sys-apps/ul-1").unwrap();
    assert!(
        first < at("app-text/bdc-1") && at("app-text/bdc-1") < at("app-text/ns-1"),
        "{names:?}"
    );
    assert!(
        at("sys-libs/pam-1") < rebuild && at("app-text/po4a-1") < rebuild,
        "{names:?}"
    );
    let flags = |i: usize| -> Vec<&str> {
        outcome.plan[i]
            .use_flags
            .iter()
            .map(|f| f.as_str())
            .collect()
    };
    assert!(flags(first).is_empty(), "{:?}", flags(first));
    assert_eq!(flags(rebuild), ["nls", "pam", "su"]);
}

#[test]
fn a_pending_split_rebuild_is_planned_on_resume() {
    let fix = fixture(
        &docbook_cycle(),
        &["sys-apps/ul-1", "app-text/bdc-1", "app-text/dxsl-1"],
    );
    let atoms = [TargetAtom::explicit("app-text/dxsl")];
    let plain = solve(&fix, Solve::new(&atoms));
    assert!(
        !names(&plain).contains(&"sys-apps/ul-1".to_string()),
        "{:?}",
        names(&plain)
    );

    let ul = (MergeRoot::Target, Cpv::parse("sys-apps/ul-1").unwrap());
    let resumed = solve(
        &fix,
        Solve {
            pending_rebuilds: HashSet::from([ul]),
            ..Solve::new(&atoms)
        },
    );
    let names = names(&resumed);
    let at = |n: &str| names.iter().position(|x| x == n);
    let rebuild = at("sys-apps/ul-1").expect("the pending rebuild is planned");
    let builds = names.iter().filter(|n| *n == "sys-apps/ul-1").count();
    assert_eq!(
        builds, 1,
        "the installed flags-off build is not built again: {names:?}"
    );
    assert!(
        at("app-text/po4a-1").is_some_and(|p| p < rebuild),
        "{names:?}"
    );
    let ul = &resumed.plan[rebuild];
    assert!(ul.reinstall && ul.use_flags.iter().any(|f| f.as_str() == "nls"));
}

/// `flagged` plus `user-1`, which needs `flagged-1` built without `foo`
fn flagged_and_user() -> Vec<Pkg> {
    let mut pkgs = flagged();
    pkgs.push(Pkg {
        cpv: "app-misc/user-1",
        keywords: "amd64",
        depend: "=app-misc/flagged-1[-foo]",
        rdepend: "",
        bdepend: "",
        iuse: "",
        slot: "0",
        required_use: "",
    });
    pkgs
}

#[test]
fn a_target_use_requirement_contested_by_a_dependency_is_a_conflict() {
    let fix = fixture(&flagged_and_user(), &[]);
    for target in ["app-misc/flagged[foo]", "app-misc/flagged[!foo=]"] {
        let atoms = [
            TargetAtom::explicit(target),
            TargetAtom::explicit("app-misc/user"),
        ];
        let outcome = solve(&fix, Solve::new(&atoms));
        assert_eq!(outcome.exit_code, 1, "{target}");
    }
}
