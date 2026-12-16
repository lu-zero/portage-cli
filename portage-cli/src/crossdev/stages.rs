//! Staged ordered-build plans — the stage1/toolchain-bootstrap problem
//!
//! A [`StagePlan`] is a curated, *ordered* list of builds that the dependency
//! solver cannot produce on its own, because the steps break a bootstrap
//! chicken-and-egg cycle (a compiler needs a libc; a libc needs a compiler).
//! Two flavours ([`BootstrapKind`]) break that cycle differently:
//!
//! - **cross** — the toolchain bootstrap into the crossdev prefix
//!   (`/usr/<chost>`), atoms under the `cross-<tuple>` overlay. There is no
//!   compiler for `CTARGET` yet, so it needs the classic two-stage bootstrap:
//!   binutils → gcc-stage1 (freestanding, no libc/headers needed) → headers →
//!   libc → gcc-stage2 — matching real crossdev's own order (verified live,
//!   2026-08-24: a real `crossdev i586-...` run builds gcc-stage1 before even
//!   kernel-headers, and glibc's *only* pass is the full build, no separate
//!   headers-only step). An earlier version of this plan ran a `--nodeps`
//!   `headers-only` libc pass *before* gcc-stage1 to "give gcc-stage1 the
//!   headers it needs" — gcc-stage1 doesn't need them; that ordering instead
//!   forced glibc's own `configure` (which is not skipped for `headers-only`
//!   builds) to run its full autoconf codegen checks against the *host's*
//!   native compiler, since no target compiler existed yet — fine on riscv64,
//!   fatal on x86 (`sysdeps/x86`'s `-Os inlines trunc` check can't be
//!   answered by a wrong-arch CC).
//! - **native** — a self-hosting stage1 into `--root` (`CHOST == CBUILD`), plain
//!   `::gentoo` atoms. The seed compiler at `BROOT=/` already targets this arch,
//!   so it builds *full* glibc directly and a single full gcc links against it:
//!   baselayout → os-headers → python → perl → binutils → glibc → gcc. The two-stage split is
//!   cross-only —
//!   `toolchain.eclass` gates every stage1 affordance on `is_crosscompile`, so a
//!   native gcc is always `--enable-shared` and *requires* a full in-ROOT libc.
//!
//! Each step is one `em`-equivalent merge with a per-step USE override and the
//! `--nodeps` / `headers-only` bootstrap flags crossdev uses (`/usr/bin/crossdev`
//! `doemerge` loop). em owns only the ordering + USE/flags here; the
//! stage1-vs-stage2 gcc *behaviour* (cross) is auto-detected by
//! `toolchain.eclass` from whether the libc is present in the prefix yet.

use anyhow::Result;
use portage_repo::ProfileStack;

use portage_atom::Dep;

use super::spec::{ClangToolchain, SysrootSpec};
use super::target::CrossTarget;

/// gcc USE forced off for **every** cross gcc build (crossdev `GUSE_DISABLE`)
const GCC_DISABLE: &[&str] = &["-objc", "-objc++", "-objc-gc", "-vtv"];
/// Additional gcc USE forced off for **stage1** — a freestanding C compiler with
/// no libc yet (crossdev `GUSE_DISABLE_STAGE_1`).
const GCC_DISABLE_STAGE1: &[&str] = &[
    "-fortran",
    "-d",
    "-go",
    "-jit",
    "-cxx",
    "-openmp",
    "-sanitize",
    "-zstd",
    "-zlib",
];
/// Additional gcc USE forced off for **stage2** (crossdev `GUSE_DISABLE_STAGE_2`)
const GCC_DISABLE_STAGE2: &[&str] = &["-sanitize"];

/// One ordered build in a [`StagePlan`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageStep {
    /// Human label for progress / dry-run (e.g. `gcc-stage1`)
    pub label: String,
    /// Atoms to merge for this step, in order (e.g. `cross-riscv64-…/gcc`)
    pub atoms: Vec<String>,
    /// USE tokens forced for this step, in emerge syntax (`headers-only`, `-cxx`)
    ///
    /// Applied on top of the configured USE.
    pub use_override: Vec<String>,
    /// Skip dependency resolution (crossdev's `--nodeps`): used for the
    /// headers-only libc step, to break the glibc→newer-gcc cycle before a
    /// compiler exists.
    pub nodeps: bool,
    /// Merge into `--target`'s sysroot even when the plan-wide driver uses
    /// outer EROOT (`use_outer_eroot` for host-side `cross-*` tools). Needed
    /// for sysroot baselayout: it is not a `cross-*` atom, so without this it
    /// only seeds the outer prefix while libc writes under `usr/<tuple>/`.
    /// Keep the default merged-usr profile; match disk to it.
    pub into_sysroot: bool,
    /// The crossdev stage this step belongs to
    pub level: Level,
}

/// crossdev's cumulative stages (`--stage N`), plus the extras that follow the last one
///
/// A step's prerequisites (baselayout, a self-contained root's python) share its stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Stage 0: binutils, or the clang wrappers
    Binutils,
    /// Stage 1: a bare C compiler, or compiler-rt with the headers it needs
    Compiler,
    /// Stage 2: kernel headers
    Headers,
    /// Stage 3: the C library
    Libc,
    /// Stage 4: the full compiler, or the LLVM runtimes
    Full,
    /// `--ex-pkg` packages, built after stage 4
    Extra,
}

impl Level {
    /// The last level `--stage n` builds, `None` past stage 4; stage 4 includes the extras
    pub fn of_stage(n: u8) -> Option<Self> {
        [
            Self::Binutils,
            Self::Compiler,
            Self::Headers,
            Self::Libc,
            Self::Extra,
        ]
        .get(usize::from(n))
        .copied()
    }
}

impl StagePlan {
    /// The leading steps up to and including `last`
    ///
    /// Levels never decrease along a cross plan, so this keeps the milestone record valid.
    pub fn through(mut self, last: Level) -> Self {
        let keep = self.steps.iter().take_while(|s| s.level <= last).count();
        self.steps.truncate(keep);
        self
    }

    /// How many leading steps come before the extras
    pub fn base_len(&self) -> usize {
        self.steps
            .iter()
            .take_while(|s| s.level < Level::Extra)
            .count()
    }
}

/// An ordered sequence of [`StageStep`]s run against one root
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagePlan {
    /// The steps, in build order
    pub steps: Vec<StageStep>,
}

/// The flavour of staged toolchain bootstrap: **cross** or **native**
///
/// The ordered step sequence ([`toolchain_plan`]) is identical; only how each component is
/// named as an atom differs — cross rewrites the category to `cross-<tuple>`, native keeps
/// the real `::gentoo` category. One typed decision point: building a toolchain into a fresh
/// root.
#[derive(Debug, Clone)]
pub enum BootstrapKind {
    /// Cross-compilation into a `<CTARGET>` sysroot (`CBUILD ≠ CHOST`): atoms
    /// resolve to the `cross-<tuple>` overlay category.
    Cross(CrossTarget),
    /// Native self-hosting stage1 into `--root` (`CBUILD == CHOST`): atoms keep their real
    /// `::gentoo` category
    ///
    /// Single full gcc (the seed compiler builds glibc — no two-stage split), with kernel
    /// headers. (A native LLVM stage1 has the same shape but is not yet wired.)
    Native,
}

impl BootstrapKind {
    /// The category-qualified atom for component `(real_cat, pkg)` in `::gentoo`
    ///
    /// Cross maps every component under `cross-<tuple>`; native uses the real category
    /// verbatim.
    fn atom(&self, real_cat: &str, pkg: &str) -> String {
        match self {
            BootstrapKind::Cross(t) => format!("{}/{pkg}", t.category()),
            BootstrapKind::Native => format!("{real_cat}/{pkg}"),
        }
    }

    /// The atom for an LLVM-model component, bound to the spec's LLVM slot
    fn llvm_atom(&self, spec: &SysrootSpec, dep: &Dep) -> String {
        let atom = self.atom(dep.cpn.category.as_str(), dep.cpn.package.as_str());
        match spec.llvm_slot() {
            Some(slot) => format!("={atom}-{slot}*"),
            None => atom,
        }
    }

    /// The "clang wrappers" step: the ebuild when the spec names one, else the clang, lld and
    /// slot config the wrappers run; the runtimes read that config from `${ESYSROOT}`
    fn wrapper_atoms(&self, spec: &SysrootSpec, clang: &ClangToolchain) -> Vec<String> {
        match &clang.wrappers {
            Some(wrappers) => vec![self.llvm_atom(spec, wrappers)],
            None => {
                let slot = spec
                    .llvm_slot()
                    .map(|slot| format!(":{slot}"))
                    .unwrap_or_default();
                [&clang.compiler, &clang.linker]
                    .map(|dep| format!("{}/{}{slot}", dep.cpn.category, dep.cpn.package))
                    .into_iter()
                    .chain(CLANG_CONFIGS.iter().map(|cfg| format!("{cfg}{slot}")))
                    .collect()
            }
        }
    }

    /// The kernel-headers step atom
    ///
    /// Native merges the `virtual/os-headers` meta (glibc DEPENDs on the virtual, which must be
    /// installed *in* a SYSROOT=ROOT build — merging it registers the virtual plus the
    /// linux-headers provider in the ROOT VDB). Cross builds the provider directly: no
    /// `virtual/*` in its overlay, and its DEPENDs resolve against the host where the virtual
    /// exists.
    fn kernel_headers_atom(&self) -> String {
        match self {
            BootstrapKind::Cross(_) => self.atom("sys-kernel", "linux-headers"),
            BootstrapKind::Native => "virtual/os-headers".to_string(),
        }
    }
}

/// The staged toolchain-bootstrap plan for `kind`: the ordered crossdev
/// sequence that produces a working compiler + headers + libc in a fresh root.
/// The driver must run the whole thing — the compiler is not usable until the
/// libc step lands, so the toolchain and the (stage1) libc are one intertwined
/// bootstrap.
///
/// `self_contained` distinguishes a from-scratch `--root DIR` EPREFIX (own
/// empty VDB, no host-shared merged-usr skeleton) from the default
/// `--local`/`--prefix` crossdev EPREFIX, which shares the host's
/// already-populated system. `BootstrapKind::Native` is always
/// self-contained and ignores this flag; it only changes
/// `BootstrapKind::Cross`'s plan (baselayout skeleton, dropping debuginfod).
///
/// `prefix_guest` is `BootstrapKind::Native`-only (`Cross` ignores it).
/// `virtual/libc`'s RDEPEND already collapses to a bare blocker under it, so
/// kernel-headers needs no change; the libc step merges `sys-libs/<libc>`
/// with `--nodeps` (breaking the glibc-needs-gcc cycle), bypassing that
/// RDEPEND, so it reads the flag itself.
pub fn toolchain_plan(
    kind: &BootstrapKind,
    spec: &SysrootSpec,
    self_contained: bool,
    prefix_guest: bool,
) -> StagePlan {
    let dep_atom = |dep: &Dep| kind.atom(dep.cpn.category.as_str(), dep.cpn.package.as_str());
    let libc_atom = || dep_atom(&spec.libc.atom);
    let owned = |toks: &[&str]| toks.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut steps = Vec::new();

    // Baselayout first for every empty-ROOT/sysroot bootstrap — native,
    // self-contained cross, **and** default host-shared cross. gcc's startfile
    // osdir is `../lib64` (needs `/usr/lib`); modern `merged-usr` profiles also
    // need baselayout's bin↔usr/bin skeleton before any package writes real
    // content into `/bin` vs `/usr/bin`. `link_abi_osdirs` only bridges libdirs
    // and does not create that layout.
    //
    // Real category (not `atom()`): baselayout is not in the cross overlay.
    // Cross: `into_sysroot` so it lands under `--target` despite plan-wide
    // `use_outer_eroot` for host tools. Keep merged-usr profile; match disk.
    let baselayout_into_sysroot = matches!(kind, BootstrapKind::Cross(_));
    steps.push(StageStep {
        label: "baselayout".into(),
        atoms: vec!["sys-apps/baselayout".to_string()],
        use_override: owned(&["build"]),
        nodeps: false,
        into_sysroot: baselayout_into_sysroot,
        level: Level::Binutils,
    });

    if let Some(clang) = spec
        .toolchain
        .clang
        .as_ref()
        .filter(|_| spec.toolchain.gcc.is_none())
    {
        // LLVM model: host clang already cross-targets, so there is no two-stage
        // gcc. baselayout → wrappers → kernel headers → libc → runtimes.
        steps.push(StageStep {
            label: "clang wrappers".into(),
            atoms: kind.wrapper_atoms(spec, clang),
            use_override: vec![],
            nodeps: false,
            into_sysroot: false,
            level: Level::Binutils,
        });
        if spec.kernel_headers.is_some() {
            steps.push(StageStep {
                label: "kernel headers".into(),
                atoms: vec![kind.kernel_headers_atom()],
                use_override: owned(&["headers-only"]),
                nodeps: false,
                into_sysroot: false,
                level: Level::Compiler,
            });
        }
        // compiler-rt's builtins need the libc headers, and the full libc
        // links against those builtins (long-double helpers on aarch64).
        steps.push(StageStep {
            label: "libc headers".into(),
            atoms: vec![libc_atom()],
            use_override: owned(&["headers-only"]),
            nodeps: false,
            into_sysroot: false,
            level: Level::Compiler,
        });
        steps.push(StageStep {
            label: "compiler-rt".into(),
            atoms: vec![kind.llvm_atom(spec, &clang.rtlib)],
            use_override: vec![],
            nodeps: false,
            into_sysroot: false,
            level: Level::Compiler,
        });
        steps.push(StageStep {
            label: "libc".into(),
            atoms: vec![libc_atom()],
            use_override: owned(&["-headers-only"]),
            nodeps: false,
            into_sysroot: false,
            level: Level::Libc,
        });
        for (rt, use_override) in [
            (&clang.unwind, owned(&["static-libs"])),
            (&clang.cxxabi, vec![]),
            (&clang.cxx, vec![]),
        ] {
            steps.push(StageStep {
                label: rt.cpn.package.as_str().into(),
                atoms: vec![kind.llvm_atom(spec, rt)],
                use_override,
                nodeps: false,
                into_sysroot: false,
                level: Level::Full,
            });
        }
        steps.extend(extra_steps(kind, spec));
        return StagePlan { steps };
    }

    // Self-contained still gates other empty-ROOT specials (debuginfod drop,
    // os-headers for EPREFIX) below — baselayout is no longer one of them.
    // Every spec has a toolchain: the built-in ones do, and a loaded one is
    // checked for it.
    let gcc = spec
        .toolchain
        .gcc
        .as_ref()
        .expect("a spec without a clang-only toolchain has a gcc one");
    let is_self_contained_bootstrap = matches!(kind, BootstrapKind::Native) || self_contained;

    // A real python merge, not a `package.provided` claim: python.eclass's
    // own checks re-verify against the VDB at build time, independent of
    // whatever satisfied the depgraph — found live, `dev-build/ninja` died
    // `No supported Python implementation installed` even with
    // `dev-lang/python` in `package.provided` (that only ever satisfies
    // dependency *resolution*, never writes a VDB entry). Host-shared cross
    // skips this: the host VDB is dual-rooted in already.
    //
    // Placed before binutils: on an empty VDB, binutils's own dependency
    // closure already reaches python-consuming build tools (meson, ninja),
    // so python must be real by the time that step resolves, not just gcc's.
    // Native headers go in before anything else is built: a gcc pulled in by the python or perl
    // closure is configured `--with-sysroot=${EPREFIX}` and sees no host headers.
    if matches!(kind, BootstrapKind::Native) && spec.kernel_headers.is_some() {
        steps.push(StageStep {
            label: "kernel headers".into(),
            atoms: vec![kind.kernel_headers_atom()],
            use_override: owned(&["headers-only"]),
            nodeps: false,
            into_sysroot: false,
            level: Level::Headers,
        });
    }

    if is_self_contained_bootstrap {
        steps.push(StageStep {
            label: "python".into(),
            atoms: vec!["dev-lang/python".to_string()],
            use_override: vec![],
            nodeps: false,
            into_sysroot: false,
            level: Level::Binutils,
        });
        // Same reasoning as python above: `dev-perl/*` packages built via
        // `Module::Build`/`ExtUtils::MakeMaker` read real install paths out
        // of perl's own `Config.pm`, which a provided (borrowed, host)
        // perl reports without EPREFIX — files land under plain `${D}`
        // instead of the real `${ED}`, and `perl_fix_permissions` then
        // dies chmod'ing an `${ED}` nothing ever created (found live
        // 2026-08-24, `dev-perl/Module-Build`).
        steps.push(StageStep {
            label: "perl".into(),
            atoms: vec!["dev-lang/perl".to_string()],
            use_override: vec![],
            nodeps: false,
            into_sysroot: false,
            level: Level::Binutils,
        });
    }

    // Empty ROOT + debuginfod pulls elfutils→curl→…→glibc and trips
    // os-headers pre-flight. Host-shared cross keeps debuginfod; native and
    // self-contained cross drop it.
    let binutils_use = if is_self_contained_bootstrap {
        owned(&["-debuginfod"])
    } else {
        vec![]
    };
    steps.push(StageStep {
        label: "binutils".into(),
        atoms: vec![dep_atom(&gcc.binutils)],
        use_override: binutils_use,
        nodeps: false,
        into_sysroot: false,
        level: Level::Binutils,
    });

    // Native: seed compiler at BROOT builds full glibc; one full gcc after.
    // No in-ROOT gcc exists yet, so a normal libc resolve tries to pull gcc
    // (and libxcrypt) into ROOT and cycles with glibc. `--nodeps` on libc
    // mirrors cross's headers-first break: use already-merged headers + BROOT.
    if let BootstrapKind::Native = kind {
        if !prefix_guest {
            steps.push(StageStep {
                label: "libc".into(),
                atoms: vec![libc_atom()],
                use_override: vec![],
                nodeps: true,
                into_sysroot: false,
                level: Level::Libc,
            });
        }
        steps.push(StageStep {
            label: "gcc".into(),
            atoms: vec![dep_atom(&gcc.compiler)],
            use_override: owned(GCC_DISABLE),
            nodeps: false,
            into_sysroot: false,
            level: Level::Full,
        });
        return StagePlan { steps };
    }

    // Cross has no compiler for CTARGET yet, so it needs the classic two-stage
    // bootstrap: gcc-stage1 (freestanding, `GCC_DISABLE_STAGE1` — no libc or
    // headers needed) → headers → full libc → gcc-stage2. gcc-stage1 comes
    // *first*, matching real crossdev's own order: it needs neither
    // kernel-headers nor libc-headers, and running any glibc pass (even
    // headers-only, which does not skip glibc's own autoconf configure)
    // before a real target compiler exists forces that configure to run its
    // codegen-sensitive checks against the wrong-arch host compiler — see
    // the module doc comment.
    let mut stage1 = owned(GCC_DISABLE);
    stage1.extend(owned(GCC_DISABLE_STAGE1));
    steps.push(StageStep {
        label: "gcc-stage1".into(),
        atoms: vec![dep_atom(&gcc.compiler)],
        use_override: stage1,
        nodeps: false,
        into_sysroot: false,
        level: Level::Compiler,
    });
    if spec.kernel_headers.is_some() {
        // Target `linux-headers` into the sysroot does not satisfy
        // `virtual/os-headers` on the EPREFIX installed view (glibc BDEPEND).
        // Host-shared mode already has it; self-contained needs it merged.
        if self_contained {
            steps.push(StageStep {
                label: "os-headers (EPREFIX)".into(),
                atoms: vec!["virtual/os-headers".to_string()],
                use_override: owned(&["headers-only"]),
                nodeps: false,
                into_sysroot: false,
                level: Level::Headers,
            });
        }
        steps.push(StageStep {
            label: "kernel headers".into(),
            atoms: vec![kind.kernel_headers_atom()],
            use_override: owned(&["headers-only"]),
            nodeps: false,
            into_sysroot: false,
            level: Level::Headers,
        });
    }
    // Single full libc pass, no separate headers-only step: gcc-stage1
    // already satisfies glibc's own `>=sys-devel/gcc-*` DEPEND (it merged
    // sys-devel/gcc, just with reduced USE), so this resolves normally
    // without `--nodeps`.
    steps.push(StageStep {
        label: "libc".into(),
        atoms: vec![libc_atom()],
        use_override: vec![],
        nodeps: false,
        into_sysroot: false,
        level: Level::Libc,
    });
    let mut stage2 = owned(GCC_DISABLE);
    stage2.extend(owned(GCC_DISABLE_STAGE2));
    steps.push(StageStep {
        label: "gcc-stage2".into(),
        atoms: vec![dep_atom(&gcc.compiler)],
        use_override: stage2,
        nodeps: false,
        into_sysroot: false,
        level: Level::Full,
    });
    // Mixed: the gcc toolchain built the libc; the per-target clang starts on gcc's
    // runtimes and builds LLVM's own for the target.
    if let Some(clang) = &spec.toolchain.clang {
        steps.push(StageStep {
            label: "clang wrappers".into(),
            atoms: kind.wrapper_atoms(spec, clang),
            use_override: vec![],
            nodeps: false,
            into_sysroot: false,
            level: Level::Full,
        });
        for (rt, use_override) in [
            (&clang.rtlib, vec![]),
            (&clang.unwind, owned(&["static-libs"])),
            (&clang.cxxabi, vec![]),
            (&clang.cxx, vec![]),
        ] {
            steps.push(StageStep {
                label: rt.cpn.package.as_str().into(),
                atoms: vec![kind.llvm_atom(spec, rt)],
                use_override,
                nodeps: false,
                into_sysroot: false,
                level: Level::Full,
            });
        }
        // The target's own LLVM runtimes BDEPEND on these but read them from ESYSROOT
        // (`--config=${ESYSROOT}/etc/clang/<slot>/…`), so the sysroot needs them too. `--nodeps`: under
        // `features/llvm` their RDEPEND is the target's LLVM, lld and runtimes, which only the stage needs.
        let slot = spec
            .llvm_slot()
            .map(|s| format!(":{s}"))
            .unwrap_or_default();
        steps.push(StageStep {
            label: "clang config (sysroot)".into(),
            atoms: CLANG_CONFIGS
                .iter()
                .map(|cfg| format!("{cfg}{slot}"))
                .collect(),
            use_override: vec![],
            nodeps: true,
            into_sysroot: true,
            level: Level::Full,
        });
    }
    steps.extend(extra_steps(kind, spec));
    StagePlan { steps }
}

fn extra_steps<'a>(
    kind: &'a BootstrapKind,
    spec: &'a SysrootSpec,
) -> impl Iterator<Item = StageStep> + 'a {
    spec.extra.iter().map(|dep| StageStep {
        label: format!("extra {}", dep.cpn.package),
        atoms: vec![kind.atom(dep.cpn.category.as_str(), dep.cpn.package.as_str())],
        use_override: vec![],
        nodeps: false,
        into_sysroot: false,
        level: Level::Extra,
    })
}

/// The per-slot clang configuration packages (`/etc/clang/<slot>/gentoo-*.cfg`)
const CLANG_CONFIGS: &[&str] = &[
    "llvm-runtimes/clang-rtlib-config",
    "llvm-runtimes/clang-unwindlib-config",
    "llvm-runtimes/clang-stdlib-config",
    "llvm-core/clang-linker-config",
];

/// Just the gcc refresh for an **already-bootstrapped** cross toolchain:
/// gcc-stage1 → gcc-stage2, reusing the existing binutils/libc untouched.
///
/// Not part of [`toolchain_plan`] (which is for a from-scratch bootstrap and
/// includes the unconditional-reinstall `libc headers` `--nodeps` step to
/// break the empty-sysroot cycle) — rerunning that against an
/// already-bootstrapped sysroot would blindly reinstall the headers-only
/// variant on top of the real, full glibc already there.
///
/// A version-only gcc refresh needs neither that nor the full "libc"
/// rebuild step between gcc-stage1/gcc-stage2 (that step exists there
/// because, mid-*bootstrap*, only libc *headers* exist before it runs; here
/// the full libc is already in place and gcc-stage2 just links against it).
///
/// Used when `sys-devel/gcc`'s resolved version needs a newer
/// `cross-<CTARGET>/gcc` than what `gcc-config` currently has active — see
/// `stage1()` in `crossdev/mod.rs`.
///
/// `version` pins the exact `sys-devel/gcc` version just resolved (e.g.
/// `"16.1.1_p20260606"`), via an `=` atom rather than a bare `cross-<CTARGET>
/// /gcc`. A bare atom resolves like a plain `emerge <atom>` — reinstalling
/// whatever's already satisfied/installed rather than upgrading — which
/// silently rebuilds the same old major. Pinning keeps the cross compiler
/// and the `sys-devel/gcc` it builds on the same major release.
pub fn gcc_refresh_plan(target: &CrossTarget, version: &str) -> StagePlan {
    let kind = BootstrapKind::Cross(target.clone());
    let atom = |real_cat: &str, pkg: &str| format!("={}-{version}", kind.atom(real_cat, pkg));
    let owned = |toks: &[&str]| toks.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    let mut stage1 = owned(GCC_DISABLE);
    stage1.extend(owned(GCC_DISABLE_STAGE1));
    let mut stage2 = owned(GCC_DISABLE);
    stage2.extend(owned(GCC_DISABLE_STAGE2));

    StagePlan {
        steps: vec![
            StageStep {
                label: "gcc-stage1 (refresh)".into(),
                atoms: vec![atom("sys-devel", "gcc")],
                use_override: stage1,
                nodeps: false,
                into_sysroot: false,
                level: Level::Compiler,
            },
            StageStep {
                label: "gcc-stage2 (refresh)".into(),
                atoms: vec![atom("sys-devel", "gcc")],
                use_override: stage2,
                nodeps: false,
                into_sysroot: false,
                level: Level::Full,
            },
        ],
    }
}

/// The native **stage1** plan (catalyst `stage1/chroot.sh`): baselayout first
/// (`USE=build`, `--nodeps`), then the profile's
/// [`packages.build`](ProfileStack::stage1_packages) set with
/// `USE="-* build ${BOOTSTRAP_USE}"`: `BOOTSTRAP_USE` is not part of the profile's USE fold, so `-*`
/// would drop it, and `--autosolve-use` is always on to settle the `REQUIRED_USE` the wipe breaks.
///
/// Distinct from [`toolchain_plan`]'s `BootstrapKind::Native`, which builds
/// the *compiler* itself (binutils/glibc/gcc) — stage1 assumes that
/// toolchain already exists and just emerges the minimal bootable package
/// set with it, mirroring crossdev-stages' `install_stage1`.
pub fn stage1_plan(stack: &ProfileStack, bootstrap_use: &[String]) -> Result<StagePlan> {
    let mut steps = vec![StageStep {
        label: "baselayout".into(),
        atoms: vec!["sys-apps/baselayout".to_string()],
        use_override: vec!["build".to_string()],
        nodeps: true,
        into_sysroot: false,
        level: Level::Binutils,
    }];
    let atoms: Vec<String> = stack
        .stage1_packages()?
        .iter()
        .map(|d| d.to_string())
        .collect();
    let mut use_override = vec!["-*".to_string(), "build".to_string()];
    use_override.extend(bootstrap_use.iter().cloned());
    steps.push(StageStep {
        label: "packages.build".into(),
        atoms,
        use_override,
        nodeps: false,
        into_sysroot: false,
        level: Level::Full,
    });
    Ok(StagePlan { steps })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plan for `kind` under its built-in spec
    fn plan_of(kind: &BootstrapKind, self_contained: bool, prefix_guest: bool) -> StagePlan {
        let spec = match kind {
            BootstrapKind::Cross(t) => SysrootSpec::builtin(t, &[]),
            BootstrapKind::Native => SysrootSpec::native("x86_64-pc-linux-gnu"),
        };
        toolchain_plan(kind, &spec, self_contained, prefix_guest)
    }

    fn labels(plan: &StagePlan) -> Vec<&str> {
        plan.steps.iter().map(|s| s.label.as_str()).collect()
    }

    #[test]
    fn cross_plans_climb_the_stages_so_each_stage_is_a_prefix() {
        let gnu = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let gpkg = SysrootSpec::builtin(&gnu, &[portage_atom::Cpn::new("dev-debug", "gdb")]);
        let musl = CrossTarget::parse("aarch64-unknown-linux-musl", true).unwrap();
        let mixed = crate::crossdev::spec::clang_main_spec();
        let plans = [
            toolchain_plan(&BootstrapKind::Cross(gnu.clone()), &gpkg, false, false),
            toolchain_plan(&BootstrapKind::Cross(gnu), &gpkg, true, false),
            plan_of(&BootstrapKind::Cross(musl), false, false),
            toolchain_plan(
                &BootstrapKind::Cross(mixed.cross_target().unwrap()),
                &mixed,
                false,
                false,
            ),
        ];
        for plan in &plans {
            assert!(
                plan.steps.is_sorted_by_key(|s| s.level),
                "{:?}",
                labels(plan)
            );
        }

        let gcc = &plans[0];
        let through = |n| labels(&gcc.clone().through(Level::of_stage(n).unwrap())).len();
        assert_eq!(
            labels(&gcc.clone().through(Level::Binutils)),
            ["baselayout", "binutils"]
        );
        assert_eq!(through(1), 3);
        assert_eq!(through(2), 4);
        assert_eq!(through(3), 5);
        assert_eq!(through(4), gcc.steps.len());
        assert_eq!(gcc.base_len(), gcc.steps.len() - 1);
        assert!(Level::of_stage(5).is_none());

        let llvm = plans[2].clone().through(Level::Compiler);
        assert_eq!(labels(&llvm).last(), Some(&"compiler-rt"));
    }

    #[test]
    fn a_mixed_spec_builds_the_gcc_toolchain_then_the_llvm_runtimes() {
        let spec = crate::crossdev::spec::clang_main_spec();
        let kind = BootstrapKind::Cross(spec.cross_target().unwrap());
        let plan = toolchain_plan(&kind, &spec, false, false);
        assert_eq!(
            labels(&plan),
            [
                "baselayout",
                "binutils",
                "gcc-stage1",
                "kernel headers",
                "libc",
                "gcc-stage2",
                "clang wrappers",
                "compiler-rt",
                "libunwind",
                "libcxxabi",
                "libcxx",
                "clang config (sysroot)",
            ]
        );
        assert!(plan.steps[11].into_sysroot && plan.steps[11].nodeps);
        assert_eq!(
            plan.steps[11].atoms[0],
            "llvm-runtimes/clang-rtlib-config:23"
        );
        let cat = "cross-riscv64-unknown-linux-gnu";
        assert_eq!(plan.steps[4].atoms, [format!("{cat}/glibc")]);
        assert_eq!(plan.steps[10].atoms, [format!("={cat}/libcxx-23*")]);
    }

    #[test]
    fn stage1_plan_is_baselayout_then_the_versioned_build_set() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(
            profile.join("packages.build"),
            "sys-devel/binutils\nsys-apps/baselayout\nsys-devel/gcc\n",
        )
        .unwrap();
        std::fs::write(profile.join("packages"), "*>=sys-devel/gcc-13\n").unwrap();

        let stack = ProfileStack::build(profile).unwrap();
        let plan = stage1_plan(&stack, &[]).unwrap();

        assert_eq!(labels(&plan), ["baselayout", "packages.build"]);
        // Step 1: the isolated USE=build --nodeps baselayout merge.
        assert!(plan.steps[0].nodeps);
        assert_eq!(plan.steps[0].atoms, ["sys-apps/baselayout"]);
        assert_eq!(plan.steps[0].use_override, ["build"]);
        // Step 2: the full build-order list, version-qualified from `packages`,
        // with the collapse-all USE (alternative defaults via --autosolve-use).
        assert_eq!(plan.steps[1].use_override, ["-*", "build"]);
        assert_eq!(
            plan.steps[1].atoms,
            [
                "sys-devel/binutils",
                "sys-apps/baselayout",
                ">=sys-devel/gcc-13"
            ]
        );
    }

    // Regression: catalyst's stage1 recipe re-adds the profile's own
    // `BOOTSTRAP_USE` after the `-*` clear (`targets/stage1/chroot.sh`:
    // `USE="${CATALYST_USE} ${USE} ${BOOTSTRAP_USE} ..."`) — without it,
    // anything gated only on a profile-level default (e.g.
    // `python_targets_python3_14`, per `profiles/base/make.defaults`'s own
    // comment) gets wiped by `-*` and never comes back, breaking packages
    // that need a python impl.
    #[test]
    fn stage1_plan_reapplies_bootstrap_use_after_the_wildcard_reset() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("packages.build"), "sys-apps/baselayout\n").unwrap();

        let stack = ProfileStack::build(profile).unwrap();
        let bootstrap_use = [
            "unicode".to_string(),
            "python_targets_python3_14".to_string(),
        ];
        let plan = stage1_plan(&stack, &bootstrap_use).unwrap();

        assert_eq!(
            plan.steps[1].use_override,
            ["-*", "build", "unicode", "python_targets_python3_14"]
        );
    }

    #[test]
    fn gcc_glibc_plan_is_the_two_stage_bootstrap() {
        let t = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        // gcc-stage1 comes right after binutils (real crossdev's own order,
        // verified live 2026-08-24) — it needs neither kernel-headers nor a
        // separate libc-headers pass, and running any glibc pass first forces
        // glibc's configure against the wrong-arch host compiler (fine on
        // riscv64, fatal on x86's sysdeps checks). No separate "libc headers"
        // step either: a single full libc pass after gcc-stage1 resolves its
        // `>=sys-devel/gcc-*` DEPEND normally, no `--nodeps` needed.
        assert_eq!(
            labels(&plan),
            [
                "baselayout",
                "binutils",
                "gcc-stage1",
                "kernel headers",
                "libc",
                "gcc-stage2",
            ]
        );
        // Baselayout is always real-category; cross-* atoms start at binutils.
        assert_eq!(plan.steps[0].atoms, ["sys-apps/baselayout"]);
        assert!(
            plan.steps[1].atoms[0].starts_with("cross-riscv64-unknown-linux-gnu/"),
            "{:?}",
            plan.steps[1].atoms
        );
        // Cross builds the linux-headers provider directly (no virtual/* in the
        // overlay; the cross DEPENDs resolve against the host).
        assert_eq!(
            plan.steps[3].atoms[0],
            "cross-riscv64-unknown-linux-gnu/linux-headers"
        );
        // The full libc step is a normal resolve — no --nodeps cycle-breaker
        // needed once gcc-stage1 already satisfies glibc's own gcc DEPEND.
        assert!(!plan.steps[4].nodeps);
        // stage1 gcc drops cxx/libc-dependent USE; stage2 keeps them.
        assert!(plan.steps[2].use_override.contains(&"-cxx".to_string()));
        assert!(!plan.steps[5].use_override.contains(&"-cxx".to_string()));
    }

    // **Invariant:** every `cross-<tuple>/<pkg>` atom `toolchain_plan` emits
    // for a cross target must be derivable — i.e. its underlying real
    // `(category, package)` must be in `CrossTarget::packages()`, the single
    // source of truth the alias-derivation map (`Location::Alias`) is built
    // from. If this fails, the plan references a package the resolver cannot
    // alias, so a from-scratch `--setup` would `NoVersions` at runtime.
    //
    // Real-category bypass atoms (`sys-apps/baselayout`, `virtual/os-headers`)
    // are intentionally not cross-aliased — they're host/EPREFIX-arch packages
    // merged via their real category — so they're filtered out before the
    // check, keeping the build plan honest.
    #[test]
    fn toolchain_plan_atoms_are_all_in_packages_set() {
        use portage_atom::Dep;
        for tuple in [
            "riscv64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "armv7a-unknown-linux-gnueabihf",
        ] {
            let t = CrossTarget::parse(tuple, false).unwrap();
            let category = t.category();
            let plan = plan_of(&BootstrapKind::Cross(t.clone()), true, false);
            let packages_set: std::collections::HashSet<(String, String)> = t
                .packages()
                .into_iter()
                .map(|(c, p, _)| (c.to_string(), p.to_string()))
                .collect();
            for step in &plan.steps {
                for atom in &step.atoms {
                    // Only check cross-category atoms; real-category bypass
                    // atoms (baselayout, virtual/os-headers) are intentionally
                    // not aliased.
                    let Ok(dep) = Dep::parse(atom) else {
                        continue;
                    };
                    if dep.category() != category {
                        continue;
                    }
                    let pkg = dep.package();
                    assert!(
                        packages_set.iter().any(|(_, p)| p == pkg),
                        "{tuple}: plan atom {atom:?} (pkg {pkg}) is not in \
                         CrossTarget::packages() {packages_set:?} — the alias \
                         derivation cannot resolve it",
                    );
                    // The derivation maps cross-<tuple>/<pkg> → <real-cat>/<pkg>,
                    // so the real category for this package must exist in the set
                    // (a package with no real category can't be aliased).
                    assert!(
                        packages_set
                            .iter()
                            .any(|(c, p)| p == pkg && c.as_str() != category),
                        "{tuple}: plan atom {atom:?}: package {pkg} has no real \
                         category in CrossTarget::packages() {packages_set:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn extras_are_built_after_the_toolchain_in_both_models() {
        for (tuple, llvm, cat) in [
            (
                "riscv64-unknown-linux-gnu",
                false,
                "cross-riscv64-unknown-linux-gnu",
            ),
            (
                "aarch64-unknown-linux-musl",
                true,
                "cross_llvm-aarch64-unknown-linux-musl",
            ),
        ] {
            let target = CrossTarget::parse(tuple, llvm).unwrap();
            let extra = portage_atom::Cpn::new("dev-debug", "gdb");
            let spec = SysrootSpec::builtin(&target, &[extra]);
            let plan = toolchain_plan(&BootstrapKind::Cross(target), &spec, false, false);
            let last = plan.steps.last().unwrap();
            assert_eq!(last.label, "extra gdb", "{tuple}");
            assert_eq!(last.atoms, [format!("{cat}/gdb")]);
            assert!(!last.into_sysroot);
        }
    }

    #[test]
    fn gcc_refresh_plan_is_just_the_two_gcc_stages() {
        // Refreshing an already-bootstrapped toolchain's gcc must not touch
        // binutils/headers/libc — those are the fresh-bootstrap-only steps
        // toolchain_plan needs, and rerunning "libc headers" (an unconditional
        // --nodeps reinstall) would overwrite an already-full glibc with the
        // stripped bootstrap headers.
        let t = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let plan = gcc_refresh_plan(&t, "16.1.1_p20260606");
        assert_eq!(
            labels(&plan),
            ["gcc-stage1 (refresh)", "gcc-stage2 (refresh)"]
        );
        for step in &plan.steps {
            assert!(!step.nodeps);
            // Pinned to the exact resolved version (`=` atom), not a bare
            // atom — see the doc comment on why a bare atom is wrong here.
            assert_eq!(
                step.atoms[0],
                "=cross-riscv64-unknown-linux-gnu/gcc-16.1.1_p20260606"
            );
        }
        // Same USE split as toolchain_plan's own gcc-stage1/gcc-stage2.
        assert!(plan.steps[0].use_override.contains(&"-cxx".to_string()));
        assert!(!plan.steps[1].use_override.contains(&"-cxx".to_string()));
    }

    #[test]
    fn self_contained_cross_gets_baselayout_and_drops_debuginfod() {
        // A from-scratch `--root DIR` crossdev EPREFIX has no host-shared
        // merged-usr skeleton or libs — same needs as native
        let t = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), true, false);
        assert_eq!(labels(&plan)[0], "baselayout");
        assert!(plan.steps[0].atoms[0].ends_with("/baselayout"));
        let binutils = plan.steps.iter().find(|s| s.label == "binutils").unwrap();
        assert!(binutils.use_override.contains(&"-debuginfod".to_string()));
        // The EPREFIX's own installed view has nothing satisfying
        // virtual/os-headers (unlike host-shared mode), so it needs its own
        // real merge of the virtual, distinct from the cross-specific target
        // linux-headers step.
        let os_headers = plan
            .steps
            .iter()
            .find(|s| s.label == "os-headers (EPREFIX)")
            .expect("self-contained cross plan must merge virtual/os-headers for the EPREFIX");
        assert_eq!(os_headers.atoms, ["virtual/os-headers"]);
        let idx_os_headers = plan.steps.iter().position(|s| s == os_headers).unwrap();
        let idx_kernel_headers = plan
            .steps
            .iter()
            .position(|s| s.label == "kernel headers")
            .unwrap();
        assert!(idx_os_headers < idx_kernel_headers);
    }

    #[test]
    fn default_cross_seeds_baselayout_and_keeps_debuginfod() {
        // Host-shared cross still needs baselayout in the sysroot (merged-usr);
        // debuginfod stays on (host satisfies DEPEND). os-headers is
        // self-contained-only.
        let t = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        assert_eq!(labels(&plan)[0], "baselayout");
        assert_eq!(plan.steps[0].atoms, ["sys-apps/baselayout"]);
        let binutils = plan.steps.iter().find(|s| s.label == "binutils").unwrap();
        assert!(binutils.use_override.is_empty());
        assert!(!labels(&plan).contains(&"os-headers (EPREFIX)"));
    }

    #[test]
    fn llvm_plan_seeds_baselayout_before_wrappers() {
        let t = CrossTarget::parse("aarch64-unknown-linux-musl", true).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        assert_eq!(labels(&plan)[0], "baselayout");
        assert_eq!(plan.steps[0].atoms, ["sys-apps/baselayout"]);
        assert!(
            plan.steps[0].into_sysroot,
            "cross baselayout must merge into the target sysroot, not only outer EROOT"
        );
        assert_eq!(labels(&plan)[1], "clang wrappers");
        assert!(!plan.steps[1].into_sysroot);
    }

    #[test]
    fn native_baselayout_does_not_force_sysroot() {
        let plan = plan_of(&BootstrapKind::Native, true, false);
        assert_eq!(plan.steps[0].label, "baselayout");
        assert!(
            !plan.steps[0].into_sysroot,
            "native toolchain has no --target sysroot substitution to force"
        );
    }

    #[test]
    fn baremetal_newlib_has_no_kernel_headers() {
        let t = CrossTarget::parse("riscv64-unknown-elf", false).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        assert!(!labels(&plan).contains(&"kernel headers"));
        assert!(plan.steps.iter().any(|s| s.atoms[0].ends_with("/newlib")));
    }

    #[test]
    fn llvm_plan_has_runtimes_not_two_stage_gcc() {
        let t = CrossTarget::parse("aarch64-unknown-linux-musl", true).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        let l = labels(&plan);
        assert!(l.contains(&"clang wrappers"));
        assert!(l.contains(&"compiler-rt"));
        assert!(!l.iter().any(|s| s.starts_with("gcc-stage")));
        assert!(plan.steps.iter().any(|s| s.atoms[0].ends_with("/musl")));
    }

    #[test]
    fn llvm_plan_builds_compiler_rt_between_libc_headers_and_libc() {
        let t = CrossTarget::parse("aarch64-unknown-linux-musl", true).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        let l = labels(&plan);
        let pos = |name: &str| l.iter().position(|s| *s == name).unwrap();
        assert!(pos("libc headers") < pos("compiler-rt"));
        assert!(pos("compiler-rt") < pos("libc"));
    }

    #[test]
    fn llvm_plan_binds_wrappers_and_runtimes_to_the_llvm_slot() {
        let mut t = CrossTarget::parse("aarch64-unknown-linux-musl", true).unwrap();
        t.llvm_slot = Some(21);
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        let atom = |label: &str| {
            plan.steps
                .iter()
                .find(|s| s.label == label)
                .map(|s| s.atoms[0].clone())
                .unwrap()
        };
        let cat = "cross_llvm-aarch64-unknown-linux-musl";
        let wrappers = plan.steps.iter().find(|s| s.label == "clang wrappers");
        assert_eq!(
            wrappers.unwrap().atoms,
            [
                "llvm-core/clang:21",
                "llvm-core/lld:21",
                "llvm-runtimes/clang-rtlib-config:21",
                "llvm-runtimes/clang-unwindlib-config:21",
                "llvm-runtimes/clang-stdlib-config:21",
                "llvm-core/clang-linker-config:21",
            ]
        );
        assert_eq!(atom("libcxx"), format!("={cat}/libcxx-21*"));
        assert_eq!(atom("libc"), format!("{cat}/musl"));
    }

    #[test]
    fn native_plan_is_seed_built_single_stage_gcc() {
        // A native stage1 (CHOST == CBUILD) uses plain ::gentoo atoms (no cross-*
        // overlay) and — unlike cross — has NO two-stage gcc: the seed compiler
        // builds full glibc, then a single full gcc links against it.
        // toolchain.eclass gates all stage1 affordances on is_crosscompile, so a
        // native gcc is always --enable-shared and needs a full libc present.
        let plan = plan_of(&BootstrapKind::Native, true, false);
        assert_eq!(
            labels(&plan),
            [
                "baselayout",
                "kernel headers",
                "python",
                "perl",
                "binutils",
                "libc",
                "gcc"
            ]
        );
        // Real categories, no `cross-` rewrite.
        let atoms: Vec<&str> = plan
            .steps
            .iter()
            .flat_map(|s| s.atoms.iter().map(|a| a.as_str()))
            .collect();
        // baselayout first: lays down the /usr/lib skeleton for gcc's osdir.
        assert_eq!(atoms[0], "sys-apps/baselayout");
        assert!(plan.steps[0].use_override.contains(&"build".to_string()));
        // Native merges the virtual (registers it in the ROOT VDB for glibc's
        // DEPEND), not the bare linux-headers provider, and before any other
        // build so a gcc in a later closure finds the headers under EPREFIX.
        assert_eq!(atoms[1], "virtual/os-headers");
        // Real python next: an empty VDB means anything binutils's own
        // closure needs that's python-eclass-based must already be real,
        // not just depgraph-satisfied.
        assert_eq!(atoms[2], "dev-lang/python");
        // Real perl next, same reasoning: a borrowed host perl's Config.pm
        // has no EPREFIX, so Module::Build-driven installs land outside
        // ${ED} entirely.
        assert_eq!(atoms[3], "dev-lang/perl");
        assert_eq!(atoms[4], "sys-devel/binutils");
        assert_eq!(atoms[5], "sys-libs/glibc");
        assert_eq!(atoms[6], "sys-devel/gcc");
        assert!(atoms.iter().all(|a| !a.starts_with("cross-")));
        // The full libc step is a real (non-headers-only) build, but --nodeps:
        // glibc's own COMMON_DEPEND (`>=sys-devel/gcc-6.2`) can't be satisfied
        // from ROOT here (no gcc-stage1 landed first, unlike cross) — the seed
        // compiler at BROOT does the actual compiling instead.
        assert!(plan.steps[5].nodeps);
        assert!(plan.steps[5].use_override.is_empty());
        // The single gcc is full (keeps cxx — only GCC_DISABLE applies, no STAGE1).
        assert!(!plan.steps[6].use_override.contains(&"-cxx".to_string()));
        assert!(plan.steps[6].use_override.contains(&"-vtv".to_string()));
        // Native binutils drops debuginfod (else its elfutils→…→glibc closure
        // explodes the binutils step into the empty ROOT).
        assert!(
            plan.steps[4]
                .use_override
                .contains(&"-debuginfod".to_string())
        );
    }

    #[test]
    fn native_prefix_guest_skips_the_libc_step() {
        // FreeBSD/Darwin: ::gentoo has no libc ebuilds for the target OS at
        // all, but virtual/os-headers already collapses to an empty merge
        // under prefix-guest via its own RDEPEND conditional (no plan change
        // needed there) — only the libc step, which bypasses virtual/libc
        // entirely via --nodeps, needs an explicit skip.
        let plan = plan_of(&BootstrapKind::Native, true, true);
        assert_eq!(
            labels(&plan),
            [
                "baselayout",
                "kernel headers",
                "python",
                "perl",
                "binutils",
                "gcc"
            ]
        );
        let atoms: Vec<&str> = plan
            .steps
            .iter()
            .flat_map(|s| s.atoms.iter().map(|a| a.as_str()))
            .collect();
        assert!(!atoms.contains(&"sys-libs/glibc"));
        // gcc step is otherwise unchanged.
        assert_eq!(atoms.last(), Some(&"sys-devel/gcc"));
    }

    #[test]
    fn cross_binutils_keeps_debuginfod() {
        // Cross binutils is host-rooted (via crossdev::setup's
        // use_outer_eroot), so its debuginfod deps are host-satisfied —
        // no need to force the flag off (behaviour-preserving).
        let t = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let plan = plan_of(&BootstrapKind::Cross(t), false, false);
        let binutils = plan
            .steps
            .iter()
            .find(|s| s.label == "binutils")
            .expect("binutils step");
        assert!(binutils.use_override.is_empty());
    }
}
