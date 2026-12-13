//! `em crossdev` — set up a cross-compilation target, a `crossdev` workalike
//!
//! Implements the **no-build setup** (`--init-target` / `--show-target-cfg`):
//! overlay creation (the `cross-*` symlink category + `metadata`/`profiles` + a
//! `repos.conf` entry), the cross sysroot `make.conf`, and the **direct**
//! `make.profile` symlink (`eselect profile` refuses a foreign arch). `--setup`
//! additionally derives the ordered [`stages::toolchain_plan`] bootstrap
//! (binutils → headers → gcc-stage1 → libc → gcc-stage2) and runs each step
//! through the shared merge path.
//!
//! The staged-bootstrap driver ([`run_staged`]) and the [`stages::BootstrapKind`]
//! plan are shared with the **native toolchain** ([`toolchain`], `em toolchain
//! --setup`): a self-hosting toolchain into `--root` (`CHOST == CBUILD`) is the
//! same `glibc ↔ gcc` cycle as a cross toolchain, broken the same staged way.
//!
//! The install location follows em's root model: the sysroot is
//! `<EROOT>/usr/<CTARGET>`, so `em crossdev --target <t>` targets `/usr/<CTARGET>`
//! (like crossdev), `em crossdev --local --target <t>` targets
//! `~/.gentoo/usr/<CTARGET>`, and `--prefix DIR` retargets under `DIR`.
//! `--root` is not accepted on `crossdev`.
//!
//! ## `cross-<CTARGET>/gcc` vs `sys-devel/gcc` — two different packages
//!
//! Easy to conflate, and doing so caused real confusion chasing a stage1
//! failure: they are **not** the same compiler at any point.
//!
//! - **`cross-<CTARGET>/gcc`** (this module's overlay category, built by
//!   [`stages::toolchain_plan`]) is the **host-side cross-compiler**: it runs
//!   on `CBUILD`, emits code for `CTARGET`, and is what every ordinary
//!   package's `PATH` resolves `<CTARGET>-gcc`/`riscv64-unknown-linux-gnu-gcc`
//!   to via `gcc-config` (see `env_d.rs`). It's built once during
//!   `--setup`/`--init-target` and only changes if you explicitly rebuild or
//!   upgrade it — nothing else in `em` re-solves or upgrades it implicitly.
//! - **`sys-devel/gcc`** is the ordinary, real-category ebuild for "the
//!   compiler built with `CHOST == CTARGET`" — i.e. a compiler that will
//!   *itself run on* whatever `CHOST` currently is, no matter which host that
//!   happens to be. Installed via `em stages --stage1`/plain `em` merges, its
//!   version is resolved completely independently of `cross-<CTARGET>/gcc`.
//!
//! Because these are separate, independently-resolved atoms, they can drift:
//! `em stages --stage1 --target <t>` installing a newer `sys-devel/gcc` into
//! the target sysroot does **not** upgrade the `cross-<t>/gcc` cross-compiler
//! actually used to *build* it — and GCC cannot reliably self-bootstrap a
//! newer major version using an older one as `CC_FOR_TARGET` (a real GCC
//! limitation, not an em bug). Keeping the two in sync is a `--update`/rebuild
//! concern.
// Pending work: crossdev update and version-mismatch warnings.

mod milestones;
mod multilib;
pub mod spec;
pub mod stages;
pub mod target;

use crate::config_plan;

use std::io::Write;

use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use gentoo_core::UseToken;
use portage_atom::interner::{DefaultInterner, Interned};
use portage_atom::{Cpn, Cpv, Dep, Operator, Pf, Version};
use portage_atom_pubgrub::DepClass;
use portage_repo::{MakeConf, ProfileStack, ReposConf, Repository};
use portage_resolve::repo::AcceptToken;
use portage_resolve::use_env::{PendingConfig, PendingProfile, ProfileLayer};
use portage_vdb::{SlotName, Vdb};

use crate::cli::{Cli, CrossdevArgs, DepgraphFlags, MergeFlags};
use crate::style::{C_LABEL, C_PKG};
use target::CrossTarget;

/// Merge two [`DepgraphFlags`]: `over` taking precedence, bools OR'd.
/// Used by `-r`/`--resume` to overlay the current invocation on a saved job.
pub(crate) fn merge_depgraph_flags_fields(
    base: &DepgraphFlags,
    over: &DepgraphFlags,
) -> DepgraphFlags {
    DepgraphFlags {
        deep: over.deep || base.deep,
        newuse: over.newuse || base.newuse,
        changed_use: over.changed_use || base.changed_use,
        resolver: over.resolver,
    }
}

fn with_buildpkg(mut flags: MergeFlags) -> MergeFlags {
    flags.buildpkg = true;
    flags
}

/// The overlay name prefix crossdev uses for its `Location::Alias` repos.conf
/// entries.
const OVERLAY_NAME: &str = "crossdev";

/// Per-target overlay/section name (`crossdev.<tuple>`)
///
/// One section per target so a second `--setup` under `FillGapsOnly` cannot treat a shared
/// `crossdev.conf` as "already present" and skip a different target's alias.
fn overlay_name(target: &CrossTarget) -> String {
    format!("{OVERLAY_NAME}.{}", target.tuple)
}

pub async fn run(args: &CrossdevArgs, globals: &Cli) -> Result<()> {
    let tuple = globals
        .target()
        .ok_or_else(|| anyhow::anyhow!("em crossdev needs a target tuple: pass --target/-T"))?;
    let extras = ex_pkg_atoms(args)?;
    let last = stage_selection(args, &extras)?;
    let building = args.setup || last.is_some() || args.ex_only;
    let own = own_spec(globals)?;
    // A spec with more than the tuple implies (a file, a saved one, clang-main) gets its own profile.
    let (target, spec, own_profile) = match own {
        Some(mut spec) => {
            anyhow::ensure!(
                !args.llvm || spec.toolchain.clang.is_some(),
                "-L/--llvm picks a built-in target's toolchain; this target's spec has no clang"
            );
            let mut target = spec.cross_target()?;
            if spec.toolchain.clang.is_some() {
                target.llvm_slot = match spec.llvm_slot() {
                    Some(slot) => Some(slot),
                    None => llvm_slot(&main_repo(globals)?),
                };
                if let Some(slot) = target.llvm_slot {
                    spec.bind_llvm_slot(slot);
                }
            }
            for cpn in extras.iter().copied() {
                if !spec.extras().contains(&cpn) {
                    spec.extra.push(Dep::new(cpn));
                }
            }
            (target, spec, true)
        }
        None => {
            let (mut target, clang_main) = builtin_target(&tuple, args.llvm)?;
            if args.llvm {
                target.llvm_slot = llvm_slot(&main_repo(globals)?);
            }
            let builtin = |extras: &[Cpn]| {
                if clang_main {
                    spec::SysrootSpec::clang_main(&target, extras)
                } else {
                    spec::SysrootSpec::builtin(&target, extras)
                }
            };
            let mut all_extras = extras.clone();
            if building {
                let base = builtin(&[]).packages();
                let mut recorded: Vec<Cpn> = alias_packages(&target, globals)
                    .into_iter()
                    .flatten()
                    .filter(|cpn| !base.contains(cpn) && !all_extras.contains(cpn))
                    .collect();
                recorded.sort_by_key(ToString::to_string);
                all_extras.extend(recorded);
            }
            let spec = builtin(&all_extras);
            (target, spec, clang_main)
        }
    };

    if args.clean {
        return clean(&target, globals).await;
    }
    let derived = own_profile.then(|| DerivedProfile::of(&spec)).transpose()?;

    if args.show_target_cfg {
        show_target_cfg(&target, &spec, globals, &extras);
        return Ok(());
    }
    if args.print_spec {
        print!("{}", spec.to_toml()?);
        return Ok(());
    }
    // `--root` after `crossdev` is a parse error; prefix `--root` is refused by
    // validation. Neither reaches this function.
    if args.init_target {
        return init_target(
            &target,
            globals,
            args,
            &spec,
            derived.as_ref(),
            config_plan::RefreshPolicy::Sync,
        )
        .await
        .map(|_| ());
    }
    if building {
        return setup(&target, globals, args, &spec, derived.as_ref(), last).await;
    }
    bail!(
        "em crossdev does setup only for now — pass --init-target to lay down the \
         overlay + sysroot config, --setup to bootstrap the cross toolchain, or \
         --show-target-cfg to preview the derived config"
    );
}

/// The target `-T <tuple>` names, and whether `-L` makes it clang-main: a glibc target keeps the GCC
/// model for its libc and builds everything else with clang
fn builtin_target(tuple: &str, llvm: bool) -> Result<(CrossTarget, bool)> {
    let gcc = CrossTarget::parse(tuple, false)?;
    if llvm && gcc.libc == target::Libc::Glibc {
        return Ok((gcc, true));
    }
    Ok((CrossTarget::parse(tuple, llvm)?, false))
}

/// Parse the `--ex-pkg CATEGORY/PN` atoms: extra packages built onto an established cross
/// target after the base toolchain, always on the host side like `binutils`/`gcc`
fn ex_pkg_atoms(args: &CrossdevArgs) -> Result<Vec<Cpn>> {
    args.ex_pkg
        .iter()
        .map(|pkg| {
            Cpn::parse(pkg).map_err(|e| anyhow::anyhow!("--ex-pkg {pkg:?} is not CATEGORY/PN: {e}"))
        })
        .collect()
}

/// `em crossdev -T <tuple> -C`: unmerge the target's `cross-<tuple>` packages, then remove the
/// toolchain links, host config, `usr/lib/gcc/<tuple>` and the sysroot
///
/// `-p` lists what goes; `-a` asks once for all of it.
async fn clean(target: &CrossTarget, globals: &Cli) -> Result<()> {
    reject_same_arch_target(&target.tuple, &host_chost())?;
    let roots = globals.outer_roots();
    let root = roots.merge_root().to_owned();
    let category = target.category();
    let vdb_dir = root.join("var/db/pkg");
    let vdb = Vdb::open(&vdb_dir).with_context(|| format!("opening {vdb_dir}"))?;
    let packages: Vec<_> = vdb
        .packages()
        .into_iter()
        .filter(|pkg| pkg.category() == category)
        .collect();
    let mut paths = HostConfigPaths::of(target, globals).all();
    paths.extend([
        sysroot(target, globals),
        root.join("usr/lib/gcc").join(&target.tuple),
    ]);
    paths.retain(|p| p.symlink_metadata().is_ok());
    let links = globals
        .outer_roots()
        .with_own_config_root_if_self_contained();

    println!("\n>>> Uninstalling cross target {}:\n", target.tuple);
    for pkg in &packages {
        println!(" {pkg}");
    }
    for path in &paths {
        println!(" {path}");
    }
    println!(
        " the {}-* links in usr/bin and their env.d selections\n",
        target.tuple
    );
    if globals.pretend() {
        return Ok(());
    }
    if globals.merge_flags().ask && !crate::merge::confirm_action("uninstall this cross target")? {
        println!(">>> Quitting.");
        return Ok(());
    }

    if !packages.is_empty() {
        let exclude = packages.iter().map(|p| p.cpv().clone()).collect();
        crate::emerge::execute_unmerge_batch(
            globals,
            &roots,
            &vdb,
            &packages,
            &exclude,
            "unmerge",
            "Unmerging",
        )
        .await?;
    }
    paths.extend(crate::select::activation_paths(&links, &target.tuple));
    paths.push(vdb_dir.join(&category));
    for path in &paths {
        remove_path(path)?;
    }
    println!(">>> cross target {} uninstalled", target.tuple);
    Ok(())
}

/// Remove `path`, a whole directory or a file or link; already gone is fine
fn remove_path(path: &Utf8Path) -> Result<()> {
    let result = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
    };
    result.with_context(|| format!("removing {path}"))
}

/// The last stage `--stage` builds, checked against the extras named on the command line
fn stage_selection(args: &CrossdevArgs, extras: &[Cpn]) -> Result<Option<stages::Level>> {
    let Some(n) = args.stage else {
        return Ok(None);
    };
    let last = stages::Level::of_stage(n)
        .with_context(|| format!("--stage {n}: crossdev stages are 0 to 4"))?;
    if last < stages::Level::Full
        && let Some(cpn) = extras.first()
    {
        bail!("--ex-pkg {cpn} is built after stage 4, not with --stage {n}");
    }
    Ok(Some(last))
}

/// The real packages the target's on-disk alias declares, if it has been initialized
fn alias_packages(target: &CrossTarget, globals: &Cli) -> Option<std::collections::HashSet<Cpn>> {
    let dir = setup_root(globals).join("etc/portage/repos.conf");
    let conf = ReposConf::load_from(std::slice::from_ref(&dir)).ok()?;
    match &conf.find(&overlay_name(target))?.location {
        portage_repo::Location::Alias { aliases, .. } => aliases.get(&target.category()).cloned(),
        _ => None,
    }
}

/// `em crossdev <tuple> --setup`: bootstrap the cross toolchain into the prefix
/// (`/usr/<chost>`)
///
/// The full intertwined sequence (binutils → headers → gcc-stage1 → libc → gcc-stage2) —
/// the compiler is not usable until the libc step lands, so toolchain and stage1 libc are
/// one bootstrap.
///
/// Lays down the FS config through `init_target`: a spec file given on this command is
/// applied in full, otherwise only what's missing is created, so a hand edit survives.
/// Then runs each step of the
/// ordered [`StagePlan`](stages::StagePlan) through the shared merge path
/// ([`crate::emerge_atoms`]) — per-step `USE` override + `--nodeps`. With
/// `-p` each step prints its plan instead of building.
async fn setup(
    target: &CrossTarget,
    globals: &Cli,
    args: &CrossdevArgs,
    spec: &spec::SysrootSpec,
    derived: Option<&DerivedProfile>,
    last: Option<stages::Level>,
) -> Result<()> {
    // Same-tuple as host CHOST is not cross: ebuilds treat CTARGET==CHOST as
    // native and install into host paths (collisions with real packages).
    // Real crossdev has the same limit — reject early.
    reject_same_arch_target(&target.tuple, &host_chost())?;
    // A self-contained `--root DIR` EPREFIX has no host-shared merged-usr
    // skeleton or libs, so the plan needs the same from-scratch treatment as
    // native. `outer_roots()`, not `roots()`: this must stay anchored to the
    // outer EROOT even if `--target` happens to also be set on this
    // invocation.
    let self_contained = globals.outer_roots().is_self_contained_root();
    let mut plan = stages::toolchain_plan(
        &stages::BootstrapKind::Cross(target.clone()),
        spec,
        self_contained,
        false,
    );
    if let Some(last) = last {
        plan = plan.through(last);
    }

    // Milestones: what `-r` and `--ex-only` may skip, and the record each completed step
    // updates. Extra steps are matched one by one, so the key leaves them out.
    let sysroot_dir = sysroot(target, globals);
    let spec_text = spec::SysrootSpec {
        extra: Vec::new(),
        ..spec.clone()
    }
    .to_toml()?;
    let outer_root = globals.outer_roots().merge_root().to_owned();
    let vdb_root = |step: &stages::StageStep| {
        if step.into_sysroot {
            sysroot_dir.clone()
        } else {
            outer_root.clone()
        }
    };
    let recorded = || {
        milestones::Milestones::load(&sysroot_dir, &spec_text)
            .map_or(0, |m| m.done(&plan.steps, vdb_root))
    };
    let done_steps = skipped_steps(&plan, args, recorded).with_context(|| target.tuple.clone())?;
    // A spec file given here is the target's whole configuration; otherwise hand edits survive.
    let policy = if globals.target_spec().is_some() {
        config_plan::RefreshPolicy::Sync
    } else {
        config_plan::RefreshPolicy::FillGapsOnly
    };
    // `FillGapsOnly` cannot add an extra to an existing alias, so its step could never resolve.
    if policy == config_plan::RefreshPolicy::FillGapsOnly
        && let Some(known) = alias_packages(target, globals)
        && let Some(cpn) = spec.extras().into_iter().find(|c| !known.contains(c))
    {
        bail!(
            "{cpn} is not part of the initialized target {}: run --init-target --ex-pkg {cpn} first",
            target.tuple
        );
    }
    // `init_target` is `-p`/`-a`-aware.
    // A declined `-a` config write must stop here, not fall through to
    // building the toolchain against config that was never actually
    // written — `Outcome::applied()` alone can't tell that apart from a
    // `-p` preview (both skip the "ready" banner), so check explicitly.
    let init_outcome = init_target(target, globals, args, spec, derived, policy).await?;
    if matches!(init_outcome, config_plan::Outcome::Declined) {
        return Ok(());
    }
    let mut out = anstream::stdout();
    let verb = if globals.pretend() {
        "Plan"
    } else {
        "Bootstrap"
    };
    writeln!(
        out,
        "\n{C_LABEL}{verb} cross toolchain{C_LABEL:#} ({}) — {} steps:",
        target.tuple,
        plan.steps.len()
    )
    .ok();

    if globals.base_roots().eprefix().is_some()
        && let Some(wrappers) = spec
            .toolchain
            .clang
            .as_ref()
            .and_then(|clang| clang.wrappers.as_ref())
    {
        crate::style::warn_line!(
            "{wrappers} reads its config from the host's /etc/clang/cross, not the prefix's: \
             unset `wrappers` in the spec to have em write them"
        );
    }
    if done_steps == 0 && !globals.pretend() {
        milestones::Milestones::clear(&sysroot_dir)?;
    }
    let post_step = {
        let target = target.clone();
        let mixed = spec.toolchain.gcc.is_some() && spec.toolchain.clang.is_some();
        let em_wrappers = spec
            .toolchain
            .clang
            .as_ref()
            .is_some_and(|clang| clang.wrappers.is_none());
        let (plan, sysroot_dir, spec_text) = (&plan, &sysroot_dir, &spec_text);
        move |step: &stages::StageStep| {
            post_step_cross(&target, globals, step, mixed, em_wrappers)?;
            let index = plan
                .steps
                .iter()
                .position(|s| s == step)
                .context("a step outside its own plan")?;
            milestones::Milestones::complete(
                sysroot_dir,
                spec_text,
                &plan.steps,
                index,
                &vdb_root(step),
            )
        }
    };
    // Empty-target bootstrap: plain DEPEND is not satisfiable yet. Matches
    // crossdev's `<CTARGET>-emerge` (always implies `--root-deps=rdeps`).
    let mut merge_flags = globals.merge_flags();
    merge_flags.root_deps = true;
    // Host-side `cross-*` tools must resolve against the outer EROOT, not the
    // `--target` sysroot (sysroot make.conf is target-arch). Under `-p`,
    // init_target only previews config — pass the alias in-memory so the
    // staged plan still sees `cross-*` packages.
    let pretend_alias;
    let extra_aliases: &[portage_repo::RepoEntry] = if globals.pretend() {
        pretend_alias = [alias_repo_entry(target, spec)];
        &pretend_alias
    } else {
        &[]
    };
    // Same pretend-only gate as `extra_aliases` above: a never-initialized
    // target's `make.conf`/`make.profile` don't exist on disk yet under `-p`
    // (init_target only previewed them), so depgraph's own config read would
    // otherwise hard-fail. The parents are real `::gentoo` profiles; a spec's derived
    // profile is applied from memory, the same value its files are rendered from.
    let pending = if globals.pretend() {
        let gentoo_path = main_repo(globals)?.path().to_owned();
        let sysroot = PendingConfig {
            profile: Some(PendingProfile {
                parents: spec
                    .profile
                    .iter()
                    .map(|p| gentoo_path.join("profiles").join(p))
                    .collect(),
                layer: derived.map(|d| d.layer.clone()),
            }),
            make_conf: Some(sysroot_make_conf(
                target,
                spec,
                globals.outer_roots().merge_root(),
            )),
            ..Default::default()
        };
        let host = host_cross_config(target, globals, &gentoo_path, spec, derived)?;
        Some(PendingTarget { sysroot, host })
    } else {
        None
    };
    run_staged(
        RunStagedOpts {
            plan: &plan,
            globals,
            depgraph_flags: globals.depgraph_flags(),
            merge_flags,
            use_outer_eroot: true,
            target_only_installed_view: false,
            extra_aliases,
            pending: pending.as_ref(),
            extra_package_use: &[],
            done_steps,
        },
        post_step,
    )
    .await?;

    if !globals.pretend() {
        writeln!(
            out,
            "\n>>> cross toolchain {} ready in {}/usr/{}",
            target.tuple,
            globals.outer_roots().merge_root(),
            target.tuple,
        )
        .ok();
    }
    Ok(())
}

/// How many leading steps of `plan` this run skips, given how many the milestones vouch for
///
/// `-r` skips what the record holds; `--ex-only` skips the whole base and needs it recorded.
fn skipped_steps(
    plan: &stages::StagePlan,
    args: &CrossdevArgs,
    recorded: impl FnOnce() -> usize,
) -> Result<usize> {
    if !args.ex_only {
        return Ok(if args.resume { recorded() } else { 0 });
    }
    let base = plan.base_len();
    anyhow::ensure!(
        plan.steps.len() > base,
        "--ex-only needs packages to build: pass --ex-pkg"
    );
    let done = recorded();
    anyhow::ensure!(
        done >= base,
        "--ex-only needs a complete bootstrap: run --setup -r first"
    );
    Ok(if args.resume { done } else { base })
}

/// Cross post-step hook: activate the freshly-built toolchain
/// (`<CTARGET>-*` wrappers via `binutils-config`/`gcc-config`), and after the
/// full libc lands (not the headers-only bootstrap step) bridge the ABI osdir
/// symlinks so the next gcc step links target code against it.
fn post_step_cross(
    target: &CrossTarget,
    globals: &Cli,
    step: &stages::StageStep,
    mixed: bool,
    em_wrappers: bool,
) -> Result<()> {
    activate_toolchain(target, globals, step)?;
    match step.label.as_str() {
        "clang wrappers" if em_wrappers => {
            let slot = target
                .llvm_slot
                .context("the clang wrappers need an LLVM slot")?;
            crate::select::compiler::install_clang_wrappers(
                globals.outer_roots().merge_root(),
                &target.tuple,
                slot,
            )?;
        }
        "libc" => link_abi_osdirs(target, globals)?,
        // A mixed target's clang links gcc's runtimes until LLVM's are built for it.
        "gcc-stage2" if mixed => write_clang_cfg(target, globals, ClangRuntimes::Gcc)?,
        "libcxx" if mixed => write_clang_cfg(target, globals, ClangRuntimes::Llvm)?,
        _ => {}
    }
    Ok(())
}

/// The config `--init-target` would write for a target, held in memory for a `-p` run
struct PendingTarget {
    /// The sysroot's profile and `make.conf`
    sysroot: PendingConfig,
    /// The host's `package.*` entries for the cross category
    host: PendingConfig,
}

/// Options for the staged bootstrap driver ([`run_staged`])
struct RunStagedOpts<'a> {
    plan: &'a stages::StagePlan,
    globals: &'a Cli,
    depgraph_flags: crate::cli::DepgraphFlags,
    merge_flags: MergeFlags,
    /// Force each step into the plain outer EROOT even when `globals.target`
    /// is set — required for host-side `cross-*` tools (and woven-in gcc
    /// refresh under a `--target`-active stage1). Per-step
    /// [`stages::StageStep::into_sysroot`] can still override this for
    /// sysroot baselayout.
    use_outer_eroot: bool,
    /// Restrict the installed view to the target VDB only (native toolchain
    /// into an empty `--root`).
    target_only_installed_view: bool,
    /// In-memory crossdev aliases (pretend / repos.conf not written yet)
    extra_aliases: &'a [portage_repo::RepoEntry],
    /// The config `--init-target` would write, for a `-p` run before it. `None` for native
    /// `toolchain --setup` and for an initialized target.
    pending: Option<&'a PendingTarget>,
    /// How many leading steps an earlier run already completed (`--setup -r`); they are
    /// reported, not run
    done_steps: usize,
    /// In-memory `package.use` for this staged run only. Native toolchain
    /// fills it; every other caller leaves it empty.
    extra_package_use: &'a [(portage_atom::Dep, Vec<gentoo_core::UseToken>)],
}

/// Run each step of a staged [`stages::StagePlan`] through [`crate::emerge_atoms`],
/// printing per-step progress
///
/// `post_step` fires after each *built* step (skipped under `-p`) for flavour-specific
/// activation — cross activates `<CTARGET>-*` wrappers + ABI osdirs; native activates host
/// wrappers. Shared by `crossdev --setup`, `toolchain --setup`, and stage1 plans.
async fn run_staged(
    opts: RunStagedOpts<'_>,
    post_step: impl Fn(&stages::StageStep) -> Result<()>,
) -> Result<()> {
    let RunStagedOpts {
        plan,
        globals,
        depgraph_flags,
        merge_flags,
        use_outer_eroot,
        target_only_installed_view,
        extra_aliases,
        pending,
        done_steps,
        extra_package_use,
    } = opts;
    let run = StepRun::new(globals, plan.steps.len())?;
    let mut out = anstream::stdout();
    for (i, step) in plan.steps.iter().enumerate() {
        // Flush before building so progress survives `process::exit` on a
        // step that needs config changes (does not flush buffered stdout).
        writeln!(
            out,
            "\n{C_LABEL}[{n}/{total}] {label}{C_LABEL:#}{flags}",
            n = i + 1,
            total = plan.steps.len(),
            label = step.label,
            flags = step_flags(step),
        )
        .ok();
        out.flush().ok();
        if i < done_steps {
            writeln!(out, "    done by an earlier run, skipped").ok();
            run.emit(i, step, StepState::Skipped);
            continue;
        }
        let started = run.emit(i, step, StepState::Start);
        // Sysroot baselayout must honour `--target` even when the plan-wide
        // flag forces outer EROOT for host-arch cross-* tools.
        let step_outer = if step.into_sysroot {
            false
        } else {
            use_outer_eroot
        };
        // A host-side `cross-*` step resolves against the outer EROOT's real profile, so it
        // reads only the host's pending entries; a sysroot step reads the sysroot's.
        let step_pending = pending.map(|p| if step_outer { &p.host } else { &p.sysroot });
        let merged = crate::emerge_atoms(
            globals,
            &step.atoms,
            crate::EmergeOpts {
                use_override: &step.use_override,
                nodeps: step.nodeps,
                depgraph_flags: Some(depgraph_flags.clone()),
                merge_flags: Some(merge_flags.clone()),
                use_outer_eroot: step_outer,
                target_only_installed_view,
                // Staged step, not a user selection — leave world alone.
                update_world: false,
                is_resume: false,
                activity: None,
                activity_session: crate::activity::ActivitySessionOpts {
                    job_id: None,
                    parent_job_id: Some(run.id.to_string()),
                },
                extra_aliases,
                extra_path: &[],
                autounmask_widen: true,
                extra_package_use,
                pending_config: step_pending,
            },
        )
        .await;
        let result = merged.and_then(|()| {
            if globals.pretend() {
                Ok(())
            } else {
                post_step(step)
            }
        });
        run.emit(
            i,
            step,
            StepState::End {
                ok: result.is_ok(),
                started,
            },
        );
        result?;
    }
    Ok(())
}

enum StepState {
    Start,
    Skipped,
    End { ok: bool, started: f64 },
}

/// A staged run's step events, on the activity outputs the user asked for
struct StepRun {
    bus: crate::activity::ActivityBus,
    /// Each step's merge session carries it as `parent_job_id`
    id: std::sync::Arc<str>,
    of: u32,
}

impl StepRun {
    fn new(globals: &Cli, steps: usize) -> Result<Self> {
        let bus = crate::activity::ActivityBus::new();
        let outputs = globals.effective_activity();
        crate::activity::attach_jsonl_outputs(
            &bus,
            outputs.activity_fd,
            outputs.activity_jsonl.as_deref(),
        )?;
        Ok(Self {
            bus,
            id: crate::activity::resolve_job_id(&Default::default(), None).into(),
            of: steps as u32,
        })
    }

    /// Emit step `i`'s event (1-based `index` on the wire); returns its time
    fn emit(&self, i: usize, step: &stages::StageStep, state: StepState) -> f64 {
        use crate::activity::{ACTIVITY_EVENT_VERSION as v, ActivityEvent};
        let (job_id, index, of, label) = (
            self.id.clone(),
            i as u32 + 1,
            self.of,
            step.label.as_str().into(),
        );
        let at = ActivityEvent::now();
        self.bus.emit(match state {
            StepState::Start => ActivityEvent::StepStart {
                v,
                job_id,
                index,
                of,
                label,
                at,
            },
            StepState::Skipped => ActivityEvent::StepSkipped {
                v,
                job_id,
                index,
                of,
                label,
                at,
            },
            StepState::End { ok, started } => ActivityEvent::StepEnd {
                v,
                job_id,
                index,
                of,
                label,
                ok,
                at,
                seconds: at - started,
            },
        });
        at
    }
}

/// Whether `atom`'s package name is `pkg`
///
/// Handles bare (`cross-<T>/gcc`) and version-pinned (`=cross-<T>/gcc-16…`) forms; a suffix
/// check misses the latter and would skip activating a refreshed compiler.
fn atom_is_package(atom: &str, pkg: &str) -> bool {
    Dep::parse(atom).is_ok_and(|dep| dep.cpn.package == pkg)
}

/// After a toolchain step, run `binutils-config`/`gcc-config` to create
/// `<EROOT>/usr/bin/<CTARGET>-*` wrappers
///
/// Always uses `outer_roots()` (not `roots()` / `base_roots()`): `cross-*` packages install
/// into the outer EROOT; `base_roots().merge_root()` is BROOT (host `/` under `--prefix`).
fn activate_toolchain(target: &CrossTarget, globals: &Cli, step: &stages::StageStep) -> Result<()> {
    let Some(atom) = step.atoms.first() else {
        return Ok(());
    };
    let tuple = &target.tuple;
    let roots = globals
        .outer_roots()
        .with_own_config_root_if_self_contained();
    let activated = if atom_is_package(atom, "binutils") {
        crate::select::activate_binutils(&roots, tuple)?
    } else if atom_is_package(atom, "gcc") {
        let activated = crate::select::activate_compiler(&roots, tuple)?;
        // pkg-config has no separate plan step (crossdev: static script +
        // symlink). See `select/pkgconf.rs`. `is_native: false` = foreign CTARGET.
        crate::select::activate_pkgconf(&roots, tuple, false)?;
        activated
    } else {
        return Ok(());
    };
    if activated {
        println!("    activated {} for {tuple}", step.label);
    }
    Ok(())
}

/// Native twin of [`activate_toolchain`]: create `<EROOT>/usr/bin/<CHOST>-*`
/// wrappers after each native toolchain step. CHOST comes from the host
/// profile/make.conf (`select::get_chost`).
fn activate_native_toolchain(globals: &Cli, step: &stages::StageStep) -> Result<()> {
    let Some(atom) = step.atoms.first() else {
        return Ok(());
    };
    let tuple = crate::select::get_chost(globals);
    let roots = globals
        .outer_roots()
        .with_own_config_root_if_self_contained();
    let activated = if atom_is_package(atom, "binutils") {
        crate::select::activate_binutils(&roots, &tuple)?
    } else if atom_is_package(atom, "gcc") {
        let activated = crate::select::activate_compiler(&roots, &tuple)?;
        // `is_native` must be explicit; see `activate_pkgconf`.
        crate::select::activate_pkgconf(&roots, &tuple, true)?;
        activated
    } else {
        return Ok(());
    };
    if activated {
        println!("    activated {} for {tuple}", step.label);
    }
    Ok(())
}

/// Render a step's USE override / `--nodeps` as a compact suffix for the plan
fn step_flags(step: &stages::StageStep) -> String {
    let mut parts = Vec::new();
    if step.nodeps {
        parts.push("--nodeps".to_string());
    }
    if !step.use_override.is_empty() {
        parts.push(format!("USE=\"{}\"", step.use_override.join(" ")));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("  [{}]", parts.join(" "))
    }
}

/// Whether the active profile has `USE=prefix-guest` set: Gentoo Prefix's
/// signal that the host, not this tree, owns the libc. `virtual/libc` and
/// `virtual/os-headers` RDEPEND collapse to a bare blocker under it, and
/// `toolchain.eclass` gates gcc's libc-linking on it. `em setup` leaves the
/// flag to the selected profile.
///
/// Read the same way `info.rs` reads USE for its own display (`main_repo` →
/// `repo.shell()` → `apply_profile_env` → `shell.get_var`) rather than a
/// second, lighter parser that could diverge from real
/// profile-inheritance/USE-conditional semantics. `false` on any failure to
/// open the repo/profile — matches today's behaviour.
async fn native_prefix_guest(globals: &Cli, roots: &portage_resolve::Roots) -> bool {
    let Ok(repo) = main_repo(globals) else {
        return false;
    };
    let Ok(mut shell) = repo.shell().await else {
        return false;
    };
    if crate::ebuild::apply_profile_env(&mut shell, roots.config(), roots.config_overlay())
        .await
        .is_err()
    {
        return false;
    }
    shell
        .get_var("USE")
        .unwrap_or_default()
        .split_whitespace()
        .any(|f| f == "prefix-guest")
}

/// In-memory `package.use` for `em toolchain --setup` only — never written
///
/// Python RDEPEND `util-linux`, whose profile `pam` plus REQUIRED_USE
/// `su? ( pam )` pulls pambase then openrc. Prefix-guest baselayout already
/// owns a stub `/sbin/openrc-run`. `-pam -su` stops that chain; a prefix
/// does not need its own `su`.
///
/// Perl's PDEPEND closure reaches `sys-apps/portage`, whose `pkg_preinst` upgrade scripts need an existing
/// install in the prefix unless `USE=build`, as in Gentoo's own prefix bootstrap.
fn native_toolchain_package_use() -> Vec<(Dep, Vec<UseToken>)> {
    [
        ("sys-apps/util-linux", ["-pam", "-su"].as_slice()),
        ("sys-apps/portage", ["build"].as_slice()),
    ]
    .into_iter()
    .map(|(atom, flags)| {
        (
            Dep::parse(atom).expect("static atom"),
            flags.iter().copied().filter_map(UseToken::user).collect(),
        )
    })
    .collect()
}

/// `em toolchain --setup`: bootstrap a self-hosting native toolchain
/// (`CHOST == CBUILD`) into `--root` / `--prefix` / `--local`
///
/// The native twin of crossdev `--setup`, sharing its staged driver but with the *native*
/// plan (baselayout → os-headers → python → perl → binutils → full glibc → full gcc): the seed compiler at
/// `BROOT=/` builds glibc directly, no two-stage gcc (cross-only — see [`stages`]). Plain
/// `::gentoo` atoms, no cross overlay/wrapper ceremony.
///
/// Under `USE=prefix-guest` (see [`native_prefix_guest`]) the libc step is
/// skipped: `virtual/libc` and `toolchain.eclass` already expect gcc to link
/// against the host libc. The flag comes from the profile; `em setup` does
/// not set it.
///
/// This is the *toolchain* primitive only — the compiler the stages build
/// against. The actual stage production (stage1 `packages.build`, stage3
/// `--emptytree @system`) lives in `em stages`. A toolchain into host `/`
/// is meaningless; pass `--root`, `--prefix`, or `--local`. With `-p` each
/// step prints its plan instead of building.
pub(crate) async fn toolchain(args: &crate::cli::ToolchainArgs, globals: &Cli) -> Result<()> {
    if !args.setup {
        bail!(
            "em toolchain does setup only for now — pass --setup to bootstrap the \
             native toolchain"
        );
    }
    if globals.target().is_some()
        && (args.topology.root.is_some() || globals.root_topology.root.is_some())
    {
        bail!(
            "em toolchain --setup does not take --root together with --target: \
             --root under --target is `stages`' board-root override, and a native \
             toolchain has no cross sysroot — drop --target to bootstrap into --root."
        );
    }
    // outer_roots(), not roots(): a native toolchain bootstrap must anchor to
    // the outer EROOT even if a global --target happens to also be set.
    let roots = globals.outer_roots();
    let merge_root = roots.merge_root();
    globals.require_destination_not_bare_host(&roots, "em toolchain --setup")?;
    if !globals.pretend() {
        ensure_self_contained_prefix(globals)?;
    }
    let prefix_guest = native_prefix_guest(globals, &roots).await;
    let spec = spec::SysrootSpec::native(&host_chost());
    let plan = stages::toolchain_plan(&stages::BootstrapKind::Native, &spec, true, prefix_guest);
    let mut out = anstream::stdout();
    let verb = if globals.pretend() {
        "Plan"
    } else {
        "Bootstrap"
    };
    writeln!(
        out,
        "\n{C_LABEL}{verb} native toolchain{C_LABEL:#} into {merge_root} — {} steps:",
        plan.steps.len()
    )
    .ok();
    // Empty-ROOT bootstrap: plain DEPEND is a cycle (glibc ↔ libxcrypt ↔ …).
    // Same `--root-deps=rdeps` as crossdev --setup.
    let mut merge_flags = globals.merge_flags();
    merge_flags.root_deps = true;
    let extra_package_use = native_toolchain_package_use();
    run_staged(
        RunStagedOpts {
            plan: &plan,
            globals,
            depgraph_flags: globals.depgraph_flags(),
            merge_flags,
            use_outer_eroot: false,
            target_only_installed_view: true,
            extra_aliases: &[],
            pending: None,
            extra_package_use: &extra_package_use,
            done_steps: 0,
        },
        move |step: &stages::StageStep| activate_native_toolchain(globals, step),
    )
    .await?;
    if !globals.pretend() {
        writeln!(out, "\n>>> native toolchain ready in {merge_root}").ok();
    }
    Ok(())
}

/// `em stages --stage1` / `--stage3`: stage production into `--root`
///
/// - **stage1** — baselayout + `packages.build` (USE="-* build"), catalyst
///   `stage1/chroot.sh`; needs a working ROOT toolchain ([`toolchain`]).
/// - **stage3** — emptytree `@system` (`-e -uD --with-bdeps y`), catalyst
///   `stage3/chroot.sh`. No stage2 (crossdev model).
///
/// Both may be passed: stage1 runs first, then stage3. With `-p` each step
/// prints a plan instead of building.
pub(crate) async fn stage1(args: &crate::cli::StagesArgs, globals: &Cli) -> Result<()> {
    if !args.stage1 && !args.stage3 {
        bail!(
            "em stages: pass --stage1 and/or --stage3 \
             (--stage1 = packages.build bootstrap; --stage3 = emptytree @system)"
        );
    }
    if args.stage1 {
        run_stage1(args, globals).await?;
    }
    if args.stage3 {
        run_stage3(args, globals).await?;
    }
    Ok(())
}

/// Under `--target`, `stages` must be given an explicit `--root`: the
/// board-root override in `Cli::roots()` only kicks in for a bare
/// `--target`+`--root` combo, so a bare `--target` alone would silently
/// install stage1/stage3 straight into the shared toolchain sysroot.
fn require_explicit_root_under_target(
    globals: &Cli,
    args: &crate::cli::StagesArgs,
    action: &str,
) -> Result<()> {
    let root = args
        .topology
        .root
        .as_deref()
        .or(globals.root_topology.root.as_deref());
    if globals.target().is_some() && root.is_none() {
        bail!(
            "{action} requires --root under --target: pass --root <board dir> \
             to pick where packages install, or drop --target to build into \
             the plain --root/--local/--prefix destination instead."
        );
    }
    Ok(())
}

async fn run_stage1(args: &crate::cli::StagesArgs, globals: &Cli) -> Result<()> {
    require_explicit_root_under_target(globals, args, "em stages --stage1")?;
    let roots = globals.roots();
    let merge_root = roots.merge_root();
    globals.require_root_distinct_from_host(&roots, "em stages --stage1")?;
    let stack = profile_stack(globals)?;
    let bootstrap_use = bootstrap_use(&stack, globals).await;
    let plan = stages::stage1_plan(&stack, &bootstrap_use)?;
    let refresh = maybe_weave_in_gcc_update(&stack, globals).await;
    let mut out = anstream::stdout();
    let verb = if globals.pretend() {
        "Plan"
    } else {
        "Bootstrap"
    };

    // Cross-compiler refresh installs into the outer EROOT, never the
    // `--target` sysroot that stage1 packages below use.
    if let Some((target, refresh_plan)) = &refresh {
        writeln!(
            out,
            "\n{C_LABEL}{verb} cross-compiler refresh{C_LABEL:#} ({}) — {} steps:",
            target.tuple,
            refresh_plan.steps.len()
        )
        .ok();
        let post_step = {
            let target = target.clone();
            move |step: &stages::StageStep| post_step_cross(&target, globals, step, false, false)
        };
        run_staged(
            RunStagedOpts {
                plan: refresh_plan,
                globals,
                depgraph_flags: globals.depgraph_flags(),
                // Stages seed PKGDIR for the next re-roll (catalyst model).
                merge_flags: with_buildpkg(globals.merge_flags()),
                use_outer_eroot: true,
                target_only_installed_view: false,
                extra_aliases: &[],
                pending: None,
                extra_package_use: &[],
                done_steps: 0,
            },
            post_step,
        )
        .await?;
    }

    writeln!(
        out,
        "\n{C_LABEL}{verb} native stage1{C_LABEL:#} into {merge_root} — {} steps:",
        plan.steps.len()
    )
    .ok();
    // Stage1's `USE="-* build"` resets the spec's `package-use`, which states what its
    // toolchain needs; carry it above the reset.
    let spec_use = match own_spec(globals)? {
        Some(spec) => DerivedProfile::of(&spec)?.use_overrides(),
        None => Vec::new(),
    };
    let mut stage1_merge = with_buildpkg(globals.merge_flags());
    // Conf-layer `USE=-*` wipes IUSE `+` defaults (Portage-identical), so
    // packages like app-alternatives/* violate REQUIRED_USE until Level-C
    // cedes those flags. Always enable --autosolve-use; cede prefers the
    // ebuild's + IUSE default when the config left the flag off.
    stage1_merge.autosolve_use = true;
    run_staged(
        RunStagedOpts {
            plan: &plan,
            globals,
            depgraph_flags: globals.depgraph_flags(),
            merge_flags: stage1_merge,
            use_outer_eroot: false,
            // A board root's plan must not be satisfied by the shared
            // crossdev sysroot's own VDB (gcc/glibc/binutils, or whatever a
            // *previous* board happened to install there) — no-op when
            // base == target (every other topology), same fix as native
            // toolchain bootstrap under `--local`/`--prefix` above.
            target_only_installed_view: true,
            extra_aliases: &[],
            pending: None,
            extra_package_use: &spec_use,
            done_steps: 0,
        },
        |_| Ok(()),
    )
    .await?;
    if !globals.pretend() {
        // stage1 rebuilds the toolchain step's gcc with fewer languages; its
        // wrappers have to follow. A `--target` stage's compiler is not this
        // host's to activate.
        if globals.target().is_none() {
            let tuple = crate::select::get_chost(globals);
            let roots = globals
                .outer_roots()
                .with_own_config_root_if_self_contained();
            crate::select::activate_compiler(&roots, &tuple)?;
        }
        writeln!(out, "\n>>> stage1 ready in {merge_root}").ok();
    }
    Ok(())
}

/// Emptytree `@system` rebuild into `--root` (catalyst stage3)
async fn run_stage3(args: &crate::cli::StagesArgs, globals: &Cli) -> Result<()> {
    require_explicit_root_under_target(globals, args, "em stages --stage3")?;
    let roots = globals.roots();
    let merge_root = roots.merge_root();
    globals.require_root_distinct_from_host(&roots, "em stages --stage3")?;
    let mut out = anstream::stdout();
    let verb = if globals.pretend() {
        "Plan"
    } else {
        "Bootstrap"
    };
    writeln!(
        out,
        "\n{C_LABEL}{verb} stage3{C_LABEL:#} into {merge_root} — emptytree @system (-e -uD --with-bdeps y)"
    )
    .ok();
    out.flush().ok();

    // Catalyst `stage3/chroot.sh`: emerge -e --update --deep --with-bdeps=y @system.
    // Force those knobs on top of the user's merge/depgraph flags; still seed
    // PKGDIR with -b like stage1.
    let mut merge_flags = with_buildpkg(globals.merge_flags());
    merge_flags.emptytree = true;
    merge_flags.update = true;
    merge_flags.with_bdeps = Some(crate::cli::YesNo::Y);
    let mut depgraph_flags = globals.depgraph_flags();
    depgraph_flags.deep = true;

    crate::emerge_atoms(
        globals,
        &["@system".to_string()],
        crate::EmergeOpts {
            use_override: &[],
            nodeps: false,
            depgraph_flags: Some(depgraph_flags),
            merge_flags: Some(merge_flags),
            use_outer_eroot: false,
            // Same fix as stage1 above: a board root's @system rebuild must
            // not be satisfied by the shared crossdev sysroot's own VDB.
            target_only_installed_view: true,
            update_world: false,
            is_resume: false,
            activity: None,
            activity_session: Default::default(),
            extra_aliases: &[],
            extra_path: &[],
            autounmask_widen: true,
            extra_package_use: &[],
            pending_config: None,
        },
    )
    .await?;

    if !globals.pretend() {
        writeln!(out, "\n>>> stage3 ready in {merge_root}").ok();
    }
    Ok(())
}

/// If this is a cross build and the stage1 set includes `sys-devel/gcc`,
/// check whether `gcc-config`'s currently *active* `cross-<CTARGET>/gcc` is
/// new enough to build it, and if not, return a
/// [`stages::gcc_refresh_plan`] to run (into the outer EROOT, via
/// `use_outer_eroot` — see [`run_staged`]) before the stage1 plan itself.
///
/// `sys-devel/gcc` (`CHOST == CTARGET`) builds single-pass, not as a
/// self-hosting bootstrap — the active cross-compiler is its *only* build
/// tool. GCC's own target libraries can pass driver flags only a
/// matching-or-newer major version understands, so an older active
/// cross-compiler silently breaks deep inside a target library's `configure`.
///
/// Best-effort: any failure determining compatibility (no active compiler
/// yet is the *expected* "needs building" case and always weaves in; an
/// unparseable slot, an LLVM cross target with no `cross-<CTARGET>/gcc`
/// package at all, or a resolve failure are all treated as "can't tell,
/// leave the plan alone" rather than blocking the stage1 run).
async fn maybe_weave_in_gcc_update(
    stack: &ProfileStack,
    globals: &Cli,
) -> Option<(CrossTarget, stages::StagePlan)> {
    let tuple = globals.target()?;
    let stage1_atoms = stack.stage1_packages().ok()?;
    if !stage1_atoms.iter().any(|d| d.cpn.package.as_str() == "gcc") {
        return None;
    }
    let needed_version = resolve_gcc_version(globals).await?;
    let needed_slot = needed_version.split(['.', '_']).next()?;
    let target = CrossTarget::parse(&tuple, false).ok()?;
    let active_slot = crate::select::current_compiler_slot(
        &globals
            .outer_roots()
            .with_own_config_root_if_self_contained(),
        &target.tuple,
    );
    if gcc_needs_refresh(active_slot.as_deref(), needed_slot) {
        let refresh_plan = stages::gcc_refresh_plan(&target, &needed_version);
        Some((target, refresh_plan))
    } else {
        None
    }
}

/// Whether the active cross-compiler slot is too old to build a
/// `needed_slot` `sys-devel/gcc`: nothing activated yet (`None`) or a
/// strictly older slot. A newer-or-equal active slot is assumed fine (a
/// numeric gate, not exact-match, to avoid gratuitous rebuilds).
///
/// An unparseable slot (either side) is treated as "can't tell" rather than
/// "needs refresh" — GCC's SLOT is always a plain integer, so this should
/// never happen; if it does, doing nothing is safer than an unwanted rebuild.
fn gcc_needs_refresh(active_slot: Option<&str>, needed_slot: &str) -> bool {
    let Ok(needed_num) = needed_slot.parse::<u32>() else {
        return false;
    };
    match active_slot {
        None => true,
        Some(active) => active.parse::<u32>().is_ok_and(|n| n < needed_num),
    }
}

/// The exact version `sys-devel/gcc` would resolve to for this invocation's
/// config (`ACCEPT_KEYWORDS`/masks), e.g. `"16.1.1_p20260606"`. A lightweight
/// `--nodeps` resolve of the single atom, reusing the same `depgraph()`
/// machinery every merge already goes through. GCC's own `SLOT` is always
/// its major version (`gcc.eclass`: `SLOT="$(ver_cut 1)"`), so callers needing
/// just the slot take the version's first component.
async fn resolve_gcc_version(globals: &Cli) -> Option<String> {
    let repo_path_str = globals.repo_path();
    let roots = globals.roots();
    // See `DepgraphOpts::host_merge_root`: `Cli::host_roots()` stays overlay-aware
    // under `--target` substitution, unlike `roots`.
    let host_roots = globals.host_roots();
    let repo = crate::repo_open::open(&repo_path_str).ok()?;
    let set = crate::repo_open::repo_set_from_conf(repo, &roots, globals.repo_flag().is_none());
    let outcome = crate::query::depgraph::depgraph(crate::query::depgraph::DepgraphOpts {
        set,
        atoms: &[crate::query::depgraph::TargetAtom::explicit(
            "sys-devel/gcc",
        )],
        // Internal probe: nothing is merged and nothing reaches the world
        // file, so no row is bold for "would be added" (see the `ask: false`
        // note below).
        world_additions: &[],
        arch: &globals.arch(),
        format: crate::cli::DepgraphFormat::Pretty,
        verbose: 0,
        empty: false,
        autounmask_write: false,
        autounmask_persist: crate::query::depgraph::AutounmaskPersist::Never,
        // Internal `sys-devel/gcc` version probe, not a user-facing merge:
        // never prompts.
        ask: false,
        autosolve_use: false,
        cycle_split: false,
        autounmask_widen: false,
        roots: &roots,
        host_merge_root: host_roots.merge_root(),
        onlydeps: false,
        with_bdeps: false,
        root_deps_rdeps: false,
        deep: false,
        update: false,
        newuse: false,
        changed_use: false,
        resolver: crate::cli::Resolver::Pubgrub,
        selective: None,
        nodeps: true,
        extra_use_override: None,
        extra_package_use: &[],
        pending_config: None,
        binpkg_index: None,
        exclude: &[],
        resume_completed: std::collections::HashSet::new(),
        pending_rebuilds: std::collections::HashSet::new(),
        // Single-atom --nodeps probe: no update, so the gate is off regardless.
        complete_graph: false,
        // Only the resolved `sys-devel/gcc` version is read off `outcome`
        // below; the plan preview `depgraph` would otherwise print is a
        // stray merge list the user never asked for.
        quiet: true,
    })
    .await
    .ok()?;
    let merge = outcome
        .plan
        .iter()
        .find(|m| m.cpv.cpn.category == "sys-devel" && m.cpv.cpn.package == "gcc")?;
    Some(merge.cpv.version.to_string())
}

/// Build the [`ProfileStack`] for the invocation's config-root (host `/`
/// unless `--config-root`/`--root` offsets it), resolving
/// `etc/portage/make.profile` the same way `@system`/`@world` expansion does.
fn profile_stack(globals: &Cli) -> Result<ProfileStack> {
    let roots = globals.roots();
    let config_root = roots.config().unwrap_or(Utf8Path::new("/"));
    let profile_link = config_root.join("etc/portage/make.profile");
    let canon = std::fs::canonicalize(profile_link.as_std_path())
        .with_context(|| format!("cannot resolve make.profile at {profile_link}"))?;
    ProfileStack::build_in(canon, config_root).context("failed to build profile stack")
}

/// The profile's `BOOTSTRAP_USE` variable, after sourcing the profile chain
/// — see [`stages::stage1_plan`]'s doc for why stage1 must re-add this
/// after its `-*` clear. Read directly off the shell rather than
/// `ProfileEnv::merge`: its per-layer capture only tracks `USE`/
/// `USE_EXPAND`-family variables, and this plain, non-incremental one just
/// needs to still be sitting in the shell after the chain is sourced.
///
/// Best-effort: any failure sourcing the profile chain just means no extra
/// flags get restored, same "can't tell, leave the plan alone" posture as
/// [`maybe_weave_in_gcc_update`] — this fixes correctness, not availability.
async fn bootstrap_use(stack: &ProfileStack, globals: &Cli) -> Vec<String> {
    async fn try_read(stack: &ProfileStack, globals: &Cli) -> Result<Vec<String>> {
        let repo = main_repo(globals)?;
        let mut shell = repo.shell().await?;
        stack.profile_env(&mut shell).await?;
        let mut use_tokens: Vec<String> = shell
            .get_var("BOOTSTRAP_USE")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        // `ELIBC`/`KERNEL` (`USE_EXPAND_IMPLICIT` in every profile) are
        // folded as ordinary USE_EXPAND tokens (`elibc_glibc`,
        // `kernel_linux`) at the same "defaults" layer BOOTSTRAP_USE needs
        // re-adding from, for the identical reason: `-*` wipes them too.
        // Real catalyst's CATALYST_USE construction must re-add these too.
        //
        // Found live: without this, `sys-libs/glibc` never enters the
        // stage1 plan at all (`virtual/libc`'s `elibc_glibc? (
        // sys-libs/glibc )` RDEPEND silently never fires), and `gcc`'s own
        // `libgcc` build then fails `stdio.h: No such file or directory`.
        for var in ["ELIBC", "KERNEL"] {
            if let Some(val) = shell.get_var(var).filter(|v| !v.is_empty()) {
                use_tokens.push(format!("{}_{val}", var.to_lowercase()));
            }
        }
        Ok(use_tokens)
    }
    try_read(stack, globals).await.unwrap_or_default()
}

/// `EROOT`/prefix the overlay, `repos.conf`, and `package.env` are written under
/// (`~/.gentoo` for `--local`), so an unprivileged setup is writable + readable.
///
/// `outer_roots()`, not `roots()`: this is the outer EROOT the overlay lives
/// in, which must stay stable even if a global `--target` happens to also be
/// set on the invocation (`roots()` would already be `--target`'s sysroot
/// substitution, doubly-nesting anything joined onto it below).
fn setup_root(globals: &Cli) -> Utf8PathBuf {
    globals.outer_roots().merge_root().to_owned()
}

/// The target sysroot `<EROOT>/usr/<CTARGET>` (EROOT = `/` by default, the prefix
/// for `--local`/`--prefix`, the root for `--root`).
fn sysroot(target: &CrossTarget, globals: &Cli) -> Utf8PathBuf {
    globals
        .outer_roots()
        .merge_root()
        .join("usr")
        .join(&target.tuple)
}

/// The configured main repo (`gentoo`) — the real ebuilds the overlay links to
///
/// A self-contained `--root DIR` target starts with no `repos.conf` of its
/// own — that's exactly the "stage1 from scratch" case, and `--init-target`
/// is what's supposed to lay one down. So this can't rely solely on the
/// target's own config-root: it falls back to the host's `repos.conf`, then
/// portage's well-known default, so the very first `--init-target` on a
/// fresh root can still find the real ebuild tree to symlink/reference.
pub(crate) fn main_repo(globals: &Cli) -> Result<Repository> {
    let target_conf = globals.outer_roots().repos_conf()?;
    let host_conf = ReposConf::load_rooted(Utf8Path::new("/"), &[])?;
    let entry = [&target_conf, &host_conf]
        .into_iter()
        .find_map(|c| c.main_repo().or_else(|| c.find("gentoo")));
    match entry {
        Some(e) => crate::repo_open::open(e.location.as_path().unwrap_or(std::path::Path::new(".")))
            .with_context(|| format!("opening main repo at {}", e.location.as_path().map(|p| p.display().to_string()).unwrap_or_else(|| "(virtual)".to_string()))),
        None => crate::repo_open::open("/var/db/repos/gentoo")
            .context("no main repo configured in repos.conf (target or host) and the default /var/db/repos/gentoo is not a repo either"),
    }
}

/// multilib.eclass's text from the main repository
fn multilib_eclass(globals: &Cli) -> Result<String> {
    let gentoo = main_repo(globals)?;
    gentoo
        .eclass_text("multilib")?
        .with_context(|| format!("multilib.eclass not found in {}", gentoo.name()))
}

fn show_target_cfg(target: &CrossTarget, spec: &spec::SysrootSpec, globals: &Cli, extras: &[Cpn]) {
    let mut out = anstream::stdout();
    let row = |out: &mut dyn Write, k: &str, v: &str| {
        writeln!(out, "  {C_LABEL}{k:<9}{C_LABEL:#} {v}").ok();
    };
    row(&mut out, "Target", &target.tuple);
    row(&mut out, "Model", &model_name(spec));
    row(&mut out, "Category", &target.category());
    row(&mut out, "ARCH", &target.gentoo_arch());
    row(&mut out, "Profile", &spec.profile.join(" + "));
    row(&mut out, "Sysroot", sysroot(target, globals).as_str());
    row(&mut out, "CFLAGS", &spec.cflags);
    writeln!(out, "  {C_LABEL}Packages{C_LABEL:#}").ok();
    let category = target.category();
    for cpn in spec.packages() {
        let pkg = cpn.package;
        writeln!(out, "    {C_PKG}{category}/{pkg}{C_PKG:#} → {cpn}").ok();
    }
    if !extras.is_empty() {
        writeln!(out, "  {C_LABEL}Extra (--ex-pkg, host-arch){C_LABEL:#}").ok();
        for cpn in extras {
            let pkg = cpn.package;
            writeln!(out, "    {C_PKG}{category}/{pkg}{C_PKG:#} → {cpn}").ok();
        }
    }
}

/// The toolchains a spec builds with, the system's first
fn model_name(spec: &spec::SysrootSpec) -> String {
    let clang = match spec.llvm_slot() {
        Some(slot) => format!("LLVM/Clang {slot}"),
        None => "LLVM/Clang".to_owned(),
    };
    match (&spec.toolchain.gcc, &spec.toolchain.clang) {
        (Some(_), Some(_)) if spec.system.built_by == spec::ToolchainId::Clang => {
            format!("{clang}, GCC for the libc")
        }
        (Some(_), Some(_)) => format!("GCC, {clang}"),
        (None, Some(_)) => clang,
        _ => "GCC".to_owned(),
    }
}

/// Lay down the overlay + sysroot config for `target`
///
/// Collects every file `em` wants in a particular state as a [`config_plan::ConfigEntry`],
/// then hands the whole batch to [`config_plan::apply`] — so this now honours `-p` (preview
/// instead of writing) and `-a` (confirm before writing) like any other mutating `em` path,
/// instead of writing blindly.
///
/// `extras` are `--ex-pkg` atoms (crossdev's own "Extra Fun"):
/// additional packages onto the established cross target, beyond
/// [`CrossTarget::packages`]'s fixed base set — always host-arch, matching
/// real crossdev's `set_env` treatment of `--ex-pkg`.
///
/// `policy` distinguishes the explicit `--init-target` flag (`Sync`: always
/// reconcile to the freshly-computed state, including re-detecting a hand
/// edit as drift) from `--setup`'s own implied config-laydown step
/// (`FillGapsOnly`: only create what's missing, so a hand edit made between
/// an earlier `--init-target` and this `--setup` survives).
async fn init_target(
    target: &CrossTarget,
    globals: &Cli,
    _args: &CrossdevArgs,
    spec: &spec::SysrootSpec,
    derived: Option<&DerivedProfile>,
    policy: config_plan::RefreshPolicy,
) -> Result<config_plan::Outcome> {
    let ask = globals.merge_flags().ask;
    // For a retargeted prefix (`--local`/`--prefix`/`--root`) bootstrap it first:
    // `setup::bootstrap` writes the prefix `bashrc` that re-adds `<EROOT>/usr/bin`
    // to the build PATH (the shell sanitiser strips `$HOME` paths, so a `--local`
    // prefix's own bin is otherwise invisible). That is what makes the cross
    // toolchain wrappers we install reachable by the gcc-stage builds. Idempotent.
    // Kept outside the config plan below (a separate, already pretend-aware
    // subsystem) — only actually bootstraps for real when not previewing.
    let roots = globals.outer_roots();
    if roots.merge_root().as_str() != "/" && !globals.pretend() {
        crate::setup::bootstrap(&roots)?;
        // Outer EPREFIX layout via real baselayout (not mkdir), so
        // `${EPREFIX}/bin/bash` etc. work before toolchain packages merge.
        // Sysroot baselayout is a separate step in `toolchain_plan`.
        crate::setup::merge_baselayout(globals, &[]).await?;
    }
    if !globals.pretend() {
        ensure_config_site_packages(globals).await?;
    }
    let gentoo_path = main_repo(globals)?.path().to_owned();
    let sysroot = sysroot(target, globals);
    let category = target.category();

    let mut entries = Vec::new();
    entries.extend(self_contained_prefix_entries(globals, &gentoo_path)?);
    // Derive the cross packages on the fly: a `Location::Alias` repos.conf
    // entry declares `cross-<tuple>/<pkg>` as a virtual alias for its real
    // `::gentoo` package, materialised in-memory at load time. No on-disk
    // symlink overlay.
    entries.push(alias_repo_conf_entry(
        globals,
        &gentoo_path,
        target,
        &category,
        spec,
    )?);
    entries.extend(cross_env_entries(
        target,
        globals,
        &gentoo_path,
        spec,
        derived,
    )?);
    entries.extend(sysroot_config_entries(
        target,
        spec,
        &sysroot,
        globals.outer_roots().merge_root(),
        &gentoo_path,
        derived,
    )?);
    entries.extend(sysroot_repos_conf_entries(
        &sysroot,
        &gentoo_path,
        target,
        &category,
        spec,
        derived,
    ));

    let outcome = config_plan::apply(&entries, globals.pretend(), ask, policy)?;
    if !outcome.applied() {
        return Ok(outcome);
    }

    println!(">>> cross target {} ready", target.tuple);
    println!("    alias:     {category}  (derived from ::gentoo)");
    println!("    sysroot:  {sysroot}");
    // The toolchain itself is a HOST build (compiler lands on /), so it resolves
    // with host config — NOT the sysroot (that fights the cross make.conf ROOT).
    println!(
        "    toolchain: em -p {}/gcc          # host build of the cross compiler",
        target.category()
    );
    Ok(outcome)
}

/// Write the virtual `Location::Alias` repos.conf entry that derives
/// `cross-<tuple>/<pkg>` packages from `::gentoo` at resolve time — the
/// in-memory replacement for the old on-disk symlink overlay. The entry maps
/// the destination cross category to the real `(category, package)` set from
/// [`CrossTarget::packages`], the single source of truth.
///
/// The real packages' existence under `gentoo` is verified up front (a missing
/// source package would later surface as a resolver `NoVersions` with no hint
/// at the cause); the alias declaration itself is always written so a partial
/// tree still resolves the packages that *are* present.
fn alias_repo_conf_entry(
    globals: &Cli,
    gentoo: &Utf8Path,
    target: &CrossTarget,
    category: &str,
    spec: &spec::SysrootSpec,
) -> Result<config_plan::ConfigEntry> {
    // Validate every source package exists under ::gentoo, with a clear error
    // naming the cross package it's needed for, before declaring the alias.
    // Covers `--ex-pkg` extras too — same requirement, same error
    // shape, so a typo'd or nonexistent extra is rejected up front instead of
    // surfacing later as an opaque resolver `NoVersions`.
    for cpn in spec.packages() {
        let (real_cat, pkg) = (cpn.category.as_str(), cpn.package.as_str());
        let dst = gentoo.join(real_cat).join(pkg);
        if !dst.is_dir() {
            bail!("{real_cat}/{pkg} not found at {dst} (needed for {category}/{pkg})");
        }
    }
    for cpn in spec.extras() {
        let dst = gentoo
            .join(cpn.category.as_str())
            .join(cpn.package.as_str());
        if !dst.is_dir() {
            bail!(
                "--ex-pkg {cpn} not found at {dst} (needed for {category}/{})",
                cpn.package
            );
        }
    }

    Ok(config_plan::ConfigEntry::Alias {
        path: HostConfigPaths::of(target, globals).alias,
        name: overlay_name(target),
        category: category.to_owned(),
        packages_line: alias_packages_line(spec),
    })
}

/// In-memory form of the crossdev alias — same identity as
/// [`alias_repo_conf_entry`]'s on-disk file, for `load_repos` without writing
/// (e.g. `crossdev --setup -p` on a never-initialized target).
fn alias_repo_entry(target: &CrossTarget, spec: &spec::SysrootSpec) -> portage_repo::RepoEntry {
    use std::collections::{HashMap, HashSet};

    let category = target.category();
    let pkgs: HashSet<Cpn> = spec.packages().into_iter().chain(spec.extras()).collect();
    let mut aliases = HashMap::new();
    aliases.insert(category, pkgs);
    portage_repo::RepoEntry {
        name: Interned::<DefaultInterner>::intern(&overlay_name(target)),
        location: portage_repo::Location::Alias {
            source: Interned::intern("gentoo"),
            aliases,
        },
        masters: None,
        sync_type: None,
        sync_uri: None,
        auto_sync: false,
        volatile: None,
        priority: None,
        sync_git_verify_commit_signature: false,
        sync_openpgp_key_path: None,
    }
}

/// The self-contained-`--root`-only config entries (`gentoo.conf` +
/// `make.profile` link) that both `em toolchain --setup` (native) and `em
/// crossdev --setup`/`--init-target` (cross) need before merging anything:
///
/// - a `gentoo` `repos.conf` entry, for a self-contained `--root DIR`
///   target only — unlike `--local`/`--prefix`, which merge this directory
///   onto the host's real repos.conf and already resolve `gentoo` there;
/// - a `make.profile` link, same condition — it links the *host's* resolved
///   profile (host-arch packages always land on `ROOT=/`-equivalent),
///   unlike the cross target sysroot, which links the target's own profile.
///
/// Without this a self-contained `--root` cannot resolve ebuilds.
/// `gentoo_path` is the resolved `::gentoo` path; skeleton dirs come from
/// `setup::bootstrap` outside the config plan.
fn self_contained_prefix_entries(
    globals: &Cli,
    gentoo_path: &Utf8Path,
) -> Result<Vec<config_plan::ConfigEntry>> {
    let roots = globals.outer_roots();
    if !roots.is_self_contained_root() {
        return Ok(Vec::new());
    }
    let conf_dir = setup_root(globals).join("etc/portage/repos.conf");
    let mut entries = vec![config_plan::ConfigEntry::CreateOnly {
        path: conf_dir.join("gentoo.conf"),
        desired: format!("[gentoo]\nlocation = {gentoo_path}\n"),
    }];
    entries.extend(prefix_profile_entries(globals)?);
    Ok(entries)
}

/// Native toolchain (`em toolchain --setup`) entry point: bootstrap the
/// EPREFIX skeleton and apply the self-contained-`--root`-only config
/// entries eagerly, no preview/confirm — this path is already externally
/// gated by `!globals.pretend()` at its one call site. Returns the resolved
/// `::gentoo` repo path.
fn ensure_self_contained_prefix(globals: &Cli) -> Result<Utf8PathBuf> {
    let roots = globals.outer_roots();
    if roots.merge_root().as_str() != "/" {
        crate::setup::bootstrap(&roots)?;
    }
    let gentoo_path = main_repo(globals)?.path().to_owned();
    config_plan::apply_now(&self_contained_prefix_entries(globals, &gentoo_path)?)?;
    Ok(gentoo_path)
}

/// The whitespace-separated real-cpn list for `alias-packages`: the base set
/// from [`CrossTarget::packages`] in stage order, followed by any `--ex-pkg`
/// `extras`. The parser re-parses each token as a `Cpn`, so this
/// is pure config-file serialisation — no identity is carried as an opaque
/// string downstream.
fn alias_packages_line(spec: &spec::SysrootSpec) -> String {
    spec.packages()
        .iter()
        .chain(&spec.extras())
        .map(Cpn::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Link a `make.profile` for a self-contained `--root DIR` EPREFIX (same
/// "stage1 from scratch" gap as [`ensure_repos_conf`]'s `gentoo.conf`):
/// unlike `--local`/`--prefix`, which share the host's `make.profile`,
/// plain `--root` has none of its own.
///
/// The EPREFIX builds *host-arch* packages, so — unlike the target sysroot,
/// which links the target's own arch profile — this links the *host's*
/// resolved profile. A no-op for `--local`/`--prefix`, whose config already
/// comes from the host.
fn prefix_profile_entries(globals: &Cli) -> Result<Vec<config_plan::ConfigEntry>> {
    if !globals.outer_roots().is_self_contained_root() {
        return Ok(Vec::new());
    }
    let link = setup_root(globals).join("etc/portage/make.profile");
    // Already there: skip resolving the host profile entirely (matches the
    // original "create once, never re-verify" behaviour) rather than paying
    // the canonicalize cost just to report "unchanged".
    if link.exists() {
        return Ok(Vec::new());
    }
    let host_profile = std::fs::canonicalize("/etc/portage/make.profile")
        .context("resolving the host's make.profile")?;
    let host_profile = Utf8PathBuf::from_path_buf(host_profile)
        .map_err(|p| anyhow::anyhow!("host make.profile path {p:?} is not valid UTF-8"))?;
    Ok(vec![config_plan::ConfigEntry::Symlink {
        link,
        target: host_profile,
    }])
}

/// Ensure the host has real crossdev's own config.site machinery
///
/// autoconf reads `${prefix}/share/config.site` automatically; `sys-apps/
/// config-site` owns that loader, and `sys-devel/crossdev` owns the
/// selector plus the full per-target cache-answer library that answers
/// configure's RUN-tests while cross-compiling (e.g. gnulib's "whether
/// strcasecmp works", dev-lang/python's `/dev/ptmx` device-file probe).
async fn ensure_config_site_packages(globals: &Cli) -> Result<()> {
    // Install when missing; an explicit atom would otherwise be rebuilt every run.
    let mut merge_flags = globals.merge_flags().clone();
    merge_flags.noreplace = true;
    crate::emerge_atoms(
        globals,
        &[
            "sys-apps/config-site".to_string(),
            "sys-devel/crossdev".to_string(),
        ],
        crate::EmergeOpts {
            use_override: &[],
            nodeps: false,
            depgraph_flags: None,
            merge_flags: Some(merge_flags),
            use_outer_eroot: true,
            target_only_installed_view: false,
            update_world: false,
            is_resume: false,
            activity: None,
            activity_session: Default::default(),
            extra_aliases: &[],
            extra_path: &[],
            autounmask_widen: false,
            extra_package_use: &[],
            pending_config: None,
        },
    )
    .await
}

/// Write the cross sysroot `etc/portage/{make.conf,make.profile}`
fn sysroot_config_entries(
    target: &CrossTarget,
    spec: &spec::SysrootSpec,
    sysroot: &Utf8Path,
    outer_root: &Utf8Path,
    gentoo: &Utf8Path,
    derived: Option<&DerivedProfile>,
) -> Result<Vec<config_plan::ConfigEntry>> {
    let portage = sysroot.join("etc/portage");
    let mut entries = Vec::new();

    // Materialise an (empty) target package database. Without it the installed
    // loader finds no VDB at `<sysroot>/var/db/pkg` and falls back to the host
    // VDB, so host-installed packages wrongly satisfy target requests and the
    // cross plan comes up empty. An empty dir = "nothing installed in the
    // sysroot yet", which is what we want for a fresh target.
    entries.push(config_plan::ConfigEntry::Dir {
        path: sysroot.join("var/db/pkg"),
    });

    // Always regenerate: entirely em-managed (unlike the host's real
    // make.conf, never hand-edited), and its content (CTARGET/CFLAGS/`ROOT`)
    // is derived from `target`/`outer_root`, both of which can legitimately
    // change across `--init-target` re-runs (e.g. a different `--prefix`).
    // A create-only write here would leave it silently stale, the same class
    // of bug just fixed for the alias-packages entry.
    entries.push(config_plan::ConfigEntry::File {
        path: portage.join("make.conf"),
        desired: sysroot_make_conf(target, spec, outer_root),
    });

    // Link make.profile DIRECTLY (absolute) to the target-arch profile — eselect
    // profile validates against the host arch and refuses a foreign one.
    let profile_dirs: Vec<Utf8PathBuf> = spec
        .profile
        .iter()
        .map(|p| gentoo.join("profiles").join(p))
        .collect();
    if let Some((name, dir)) = spec
        .profile
        .iter()
        .zip(&profile_dirs)
        .find(|(_, dir)| !dir.is_dir())
    {
        bail!("target profile '{name}' not found at {dir}");
    }
    let profile_target = if let Some(derived) = derived {
        entries.extend(spec_profile_entries(spec, derived, sysroot)?);
        sysroot.join(SPEC_REPO_DIR).join(SPEC_PROFILE)
    } else {
        let [dir] = profile_dirs.as_slice() else {
            bail!(
                "a built-in target has one profile, not {}",
                profile_dirs.len()
            );
        };
        dir.clone()
    };
    entries.push(config_plan::ConfigEntry::Symlink {
        link: portage.join("make.profile"),
        target: profile_target,
    });
    Ok(entries)
}

/// The overlay holding the profile `spec` derives, and the sysroot user config for the
/// packages another toolchain builds (`package.env` has no profile form)
fn spec_profile_entries(
    spec: &spec::SysrootSpec,
    derived: &DerivedProfile,
    sysroot: &Utf8Path,
) -> Result<Vec<config_plan::ConfigEntry>> {
    let repo = sysroot.join(SPEC_REPO_DIR);
    let profile = repo.join(SPEC_PROFILE);
    let portage = sysroot.join("etc/portage");
    let file =
        |path: Utf8PathBuf, desired: String| config_plan::ConfigEntry::File { path, desired };
    let parents: String = derived
        .parents
        .iter()
        .map(|p| format!("gentoo:{p}\n"))
        .collect();
    let package_use: String = derived
        .layer
        .package_use
        .iter()
        .map(|(dep, flags)| format!("{dep} {}\n", flags.join(" ")))
        .collect();
    let mut package_env = String::new();
    let mut entries = vec![
        file(
            repo.join("metadata/layout.conf"),
            "masters = gentoo\nprofile-formats = portage-2\n".into(),
        ),
        file(repo.join("profiles/repo_name"), format!("{SPEC_REPO}\n")),
        // Without an `eapi` file the profile is EAPI 0, which has no slot dependencies.
        file(profile.join("eapi"), "8\n".into()),
        file(profile.join("parent"), parents),
        file(profile.join(SPEC_FILE), spec.to_toml()?),
        file(
            profile.join("package.mask"),
            dep_lines(&derived.layer.package_mask),
        ),
        file(
            profile.join("package.unmask"),
            dep_lines(&derived.layer.package_unmask),
        ),
        file(profile.join("package.use"), package_use),
        file(
            profile.join("make.defaults"),
            env_lines(&derived.make_defaults),
        ),
    ];
    for (id, atoms) in &spec.system.exceptions {
        let env = spec
            .env_of(*id)
            .context("an exception names an undefined toolchain")?;
        let name = format!("{}-toolchain.conf", toolchain_name(*id));
        entries.push(file(portage.join("env").join(&name), env_lines(env)));
        package_env.extend(atoms.iter().map(|atom| format!("{atom} {name}\n")));
    }
    entries.push(file(
        portage.join("package.env").join(SPEC_REPO),
        package_env,
    ));
    Ok(entries)
}

/// `KEY="value"` lines, as `make.defaults` and an env file take them
fn env_lines(env: &std::collections::BTreeMap<String, String>) -> String {
    env.iter().map(|(k, v)| format!("{k}=\"{v}\"\n")).collect()
}

fn toolchain_name(id: spec::ToolchainId) -> &'static str {
    match id {
        spec::ToolchainId::Gcc => "gcc",
        spec::ToolchainId::Clang => "clang",
    }
}

/// The profile a spec derives, in memory: `--init-target` renders it to files, and a `-p`
/// run before that resolves with it as is
struct DerivedProfile {
    /// `::gentoo` profiles it inherits, repo-relative
    parents: Vec<String>,
    /// Its masks, unmasks and `package.use`
    layer: ProfileLayer,
    /// Its `make.defaults`: the system toolchain's variables
    make_defaults: std::collections::BTreeMap<String, String>,
}

impl DerivedProfile {
    fn of(spec: &spec::SysrootSpec) -> Result<Self> {
        let (mut package_mask, package_unmask) = pin_masks(spec);
        package_mask.extend(llvm_slot_masks(spec)?);
        let package_use = spec.package_use.clone();
        let make_defaults = spec
            .env_of(spec.system.built_by)
            .context("the system's toolchain is not defined")?
            .clone();
        Ok(Self {
            parents: spec.profile.clone(),
            layer: ProfileLayer {
                package_mask,
                package_unmask,
                package_use,
            },
            make_defaults,
        })
    }

    /// Its `package-use` as staged-run USE overrides, which stage1's `-*` does not reset
    fn use_overrides(&self) -> Vec<(Dep, Vec<UseToken>)> {
        self.layer
            .package_use
            .iter()
            .map(|(dep, flags)| {
                (
                    dep.clone(),
                    flags.iter().filter_map(|f| UseToken::user(f)).collect(),
                )
            })
            .collect()
    }
}

/// Masks above the clang toolchain's LLVM slot for the target's own LLVM packages: their
/// runtimes build with `<tuple>-clang-<slot>`, which only the cross toolchain's slot provides
fn llvm_slot_masks(spec: &spec::SysrootSpec) -> Result<Vec<Dep>> {
    let (Some(clang), Some(slot)) = (&spec.toolchain.clang, spec.llvm_slot()) else {
        return Ok(Vec::new());
    };
    let from_next_slot = |cpn| versioned(cpn, Operator::GreaterOrEqual, Version::new(&[slot + 1]));
    let llvm = Cpn::new("llvm-core", "llvm");
    let cpns = [
        &clang.compiler,
        &clang.linker,
        &clang.rtlib,
        &clang.unwind,
        &clang.cxxabi,
        &clang.cxx,
    ]
    .map(|dep| dep.cpn);
    Ok(std::iter::once(llvm)
        .chain(cpns)
        .map(from_next_slot)
        .collect())
}

/// The spec's pins as a mask of each package and an unmask of the pin, which together leave
/// only the versions the pin allows
fn pin_masks(spec: &spec::SysrootSpec) -> (Vec<Dep>, Vec<Dep>) {
    spec.pins()
        .into_iter()
        .map(|pin| (Dep::new(pin.cpn), pin.clone()))
        .unzip()
}

/// One atom per line, as `package.mask`/`package.unmask` take them
fn dep_lines<'a>(deps: impl IntoIterator<Item = &'a Dep>) -> String {
    deps.into_iter().map(|dep| format!("{dep}\n")).collect()
}

/// Repository name of the sysroot overlay holding the profile a spec derives
const SPEC_REPO: &str = "cross-sysroot";
/// That overlay's directory under the sysroot
const SPEC_REPO_DIR: &str = "var/db/repos/cross-sysroot";
/// The derived profile, relative to the overlay
const SPEC_PROFILE: &str = "profiles/sysroot";
/// The spec, saved beside the profile it derives
const SPEC_FILE: &str = "cross-sysroot.toml";

/// The spec file given as `--target`, else the one an earlier `--init-target` saved
fn own_spec(globals: &Cli) -> Result<Option<spec::SysrootSpec>> {
    match globals.target_spec() {
        Some(spec) => Ok(Some(spec)),
        None => saved_spec(globals),
    }
}

/// The spec saved in the sysroot by an earlier `--init-target` with a spec file, if
/// `make.profile` links to the profile holding one
fn saved_spec(globals: &Cli) -> Result<Option<spec::SysrootSpec>> {
    let Some(config) = globals.roots().config().map(Utf8Path::to_owned) else {
        return Ok(None);
    };
    let Ok(profile) = config.join("etc/portage/make.profile").canonicalize_utf8() else {
        return Ok(None);
    };
    let file = profile.join(SPEC_FILE);
    if !file.is_file() {
        return Ok(None);
    }
    spec::SysrootSpec::load(&file).map(Some)
}

/// `<sysroot>/etc/portage/repos.conf` entries referencing the host gentoo
/// (main) repo and the crossdev overlay, so a cross build with
/// `PORTAGE_CONFIGROOT=<sysroot>` still sees the ebuild tree — the sysroot has no
/// repos of its own (crossdev-stages copies the host `repos.conf` likewise).
fn sysroot_repos_conf_entries(
    sysroot: &Utf8Path,
    gentoo: &Utf8Path,
    target: &CrossTarget,
    category: &str,
    spec: &spec::SysrootSpec,
    derived: Option<&DerivedProfile>,
) -> Vec<config_plan::ConfigEntry> {
    let dir = sysroot.join("etc/portage/repos.conf");
    let name = overlay_name(target);
    let own = derived.is_some().then(|| config_plan::ConfigEntry::File {
        path: dir.join(format!("{SPEC_REPO}.conf")),
        desired: format!(
            "[{SPEC_REPO}]\nlocation = {}\n",
            sysroot.join(SPEC_REPO_DIR)
        ),
    });
    let mut entries = vec![
        config_plan::ConfigEntry::CreateOnly {
            path: dir.join("gentoo.conf"),
            desired: format!("[DEFAULT]\nmain-repo = gentoo\n\n[gentoo]\nlocation = {gentoo}\n"),
        },
        config_plan::ConfigEntry::Alias {
            path: dir.join(format!("{name}.conf")),
            name,
            category: category.to_owned(),
            packages_line: alias_packages_line(spec),
        },
    ];
    entries.extend(own);
    entries
}

/// The special cross `make.conf` body (crossdev `set_metadata`): `CHOST`/`CBUILD`
/// so the cross context is detectable, `ARCH`/keywords + target `CFLAGS`. `ROOT`
/// tracks the actual sysroot so a retargeted prefix (`--local`/`--prefix`, e.g.
/// `~/.gentoo/usr/<CTARGET>`) is honoured, not the hardcoded `/usr/<CTARGET>`.
///
/// Deliberately no `CTARGET` here — real crossdev's own target template
/// never sets it either. `CTARGET` only applies to the host-side
/// `cross-<CTARGET>/{binutils,gcc,...}` builds (scoped via
/// [`write_cross_env`]'s `package.env`); leaking it into the sysroot-wide
/// make.conf makes `econf` pass `--target=` to *every* ordinary package,
/// which custom (non-autoconf) `configure` scripts like sqlite's reject.
///
/// `MAKEOPTS` mirrors the host's (like `setup::host_makeopts`, for the same
/// reason): without it, every `sys-*` package resolved against this sysroot
/// (`sys-devel/gcc` included) builds fully serial — this make.conf is the
/// *only* one they read, so there is no other source for build parallelism.
/// 128-core host because this was missing.
///
/// The sysroot's `make.conf`: the generated body, then the spec's `[make-conf]`, which wins
fn sysroot_make_conf(
    target: &CrossTarget,
    spec: &spec::SysrootSpec,
    outer_root: &Utf8Path,
) -> String {
    let body = make_conf_body(target, &spec.cflags, outer_root);
    format!("{body}{}", env_lines(&spec.make_conf))
}

/// Deliberately no static `PKG_CONFIG_SYSROOT_DIR`/`PKG_CONFIG_LIBDIR` here
/// (dropped 2026-08-26, was a net-libs/libtirpc host-`.pc`-leak fix): being
/// ambient for the whole phase, it leaked into `econf_build`'s native
/// sub-configures too — no override exists there — breaking
/// `dev-lang/python`'s CBUILD mini-python under `--target` (found live).
/// Target packages still get scoped `PKG_CONFIG` via the pkgconf wrapper.
fn make_conf_body(target: &CrossTarget, cflags: &str, outer_root: &Utf8Path) -> String {
    let arch = target.gentoo_arch();
    let tuple = &target.tuple;
    let cbuild = host_chost();
    let makeopts = crate::setup::host_makeopts();
    format!(
        "# Autogenerated by `em crossdev` — cross sysroot for {tuple}.\n\
         CBUILD={cbuild}\n\
         CHOST={tuple}\n\
         ARCH=\"{arch}\"\n\
         ACCEPT_KEYWORDS=\"{arch} ~{arch}\"\n\
         ROOT=\"/\"\n\
         MAKEOPTS=\"{makeopts}\"\n\
         CFLAGS=\"{}\"\n\
         CXXFLAGS=\"${{CFLAGS}}\"\n\
         # meson.eclass (and any buildsystem following the same convention) reads\n\
         # BUILD_PKG_CONFIG_LIBDIR for its *native* build-machine pkg-config search\n\
         # path — the same host/target conflation bug as the bare zstd.m4 case in\n\
         # sys-devel/binutils, just for buildsystems that otherwise do the right\n\
         # thing. Point it at the outer EROOT's own native pkgconfig dirs (host\n\
         # BDEPEND packages build there), not the bare host `/`.\n\
         BUILD_PKG_CONFIG_LIBDIR=\"{outer_root}/usr/lib64/pkgconfig:{outer_root}/usr/lib/pkgconfig:{outer_root}/usr/share/pkgconfig\"\n",
        cflags,
    )
}

/// The host's own installed `(version, slot)` pairs for `cat/pkg`, newest
/// first — queried against the build host's own BROOT
/// (`roots.satisfaction_root(DepClass::Bdepend)`), the same root a Host-arch
/// merge actually lands on and is checked against everywhere else this
/// session (`preflight`/`bdepend_avail`/`root_closure`).
fn host_installed_versions(
    roots: &portage_resolve::Roots,
    cat: &str,
    pkg: &str,
) -> Vec<(Version, SlotName)> {
    let root = roots.satisfaction_root(DepClass::Bdepend);
    let Ok(vdb) = Vdb::open(root.join("var/db/pkg")) else {
        return Vec::new();
    };
    let Some(category) = vdb.category(cat) else {
        return Vec::new();
    };
    let mut out: Vec<(Version, SlotName)> = category
        .packages()
        .collect_vec()
        .into_iter()
        .filter(|p| p.cpn().package.as_str() == pkg)
        .filter_map(|p| Some((p.cpv().version.clone(), p.slot_main().ok()?)))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

/// Every version `cat/pkg` has an ebuild for in `gentoo` (the on-disk
/// `::gentoo` checkout), parsed from the ebuild filenames — no md5-cache
/// read needed, matching `alias_repo_conf_entry`'s own lightweight
/// filesystem-only existence check.
fn ebuild_versions(gentoo: &Utf8Path, cat: &str, pkg: &str) -> Vec<Version> {
    let dir = gentoo.join(cat).join(pkg);
    let Ok(read_dir) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    read_dir
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?.strip_suffix(".ebuild")?;
            let pf = Pf::parse(name).ok()?;
            (pf.package.as_str() == pkg).then_some(pf.version)
        })
        .collect()
}

/// `{major}.{minor}.9999` from `version`'s first two numeric components —
/// the upper bound of its release branch (see [`host_arch_keyword`]):
/// includes every dated snapshot on that branch (`X.Y.Z_pDATE` sorts below
/// `X.Y.9999`) but excludes the branch's own live/rolling `X.Y.9999` ebuild
/// and any newer branch or slot.
fn branch_bound(version: &Version) -> Version {
    let major = version.component(0).unwrap_or(0);
    let minor = version.component(1).unwrap_or(0);
    Version::new(&[major, minor, 9999])
}

/// `cpn` constrained to `op version`
fn versioned(cpn: Cpn, op: Operator, version: Version) -> Dep {
    Dep {
        op: Some(op),
        version: Some(version),
        ..Dep::new(cpn)
    }
}

/// The LLVM slot a clang toolchain binds to when the spec names none: the newest
/// `llvm-core/clang` release, i.e. with KEYWORDS (live and snapshot ebuilds have none)
///
/// The wrappers run the host's clang of that slot, which the bootstrap builds if missing.
fn llvm_slot(repo: &Repository) -> Option<u64> {
    let clang = Cpn::new("llvm-core", "clang");
    ebuild_versions(repo.path(), "llvm-core", "clang")
        .into_iter()
        .filter(|version| {
            repo.cache_entry(&Cpv::new(clang, version.clone()))
                .ok()
                .flatten()
                .is_some_and(|entry| !entry.metadata.keywords.is_empty())
        })
        .max()
        .and_then(|version| version.component(0))
}

/// `package.accept_keywords` for a host-arch cross-category package: mirror
/// what the host would select for the real package — not a blanket `**`
/// (which prefers live `9999` ebuilds over dated releases).
///
/// - Installed version still in tree → pin exactly (host/cross stay aligned).
/// - Else → [`branch_bound`] of installed or newest available, with `**`
///   only inside that bound (some packages are permanently unkeyworded).
fn host_arch_keyword(
    roots: &portage_resolve::Roots,
    gentoo: &Utf8Path,
    category: &str,
    pkg: &str,
    real_cat: &str,
    real_pkg: &str,
) -> Result<Dep> {
    let available = ebuild_versions(gentoo, real_cat, real_pkg);
    let installed = host_installed_versions(roots, real_cat, real_pkg);

    let cpn = Cpn::new(category, pkg);
    Ok(if let Some((version, slot)) = installed.first() {
        let atom = if available.contains(version) {
            versioned(cpn, Operator::Equal, version.clone())
        } else {
            versioned(cpn, Operator::Less, branch_bound(version))
        };
        Dep {
            slot_dep: (slot != "0").then(|| portage_atom::SlotDep::Slot {
                slot: Some(portage_atom::Slot::new(slot)),
                op: None,
            }),
            ..atom
        }
    } else {
        match available.iter().max() {
            Some(newest) => versioned(cpn, Operator::Less, branch_bound(newest)),
            // No ebuild at all — unreachable in practice (existence is already
            // validated up front by `alias_repo_conf_entry`), but a blanket `**`
            // is a safe, honest fallback rather than silently writing nothing.
            None => Dep::new(cpn),
        }
    })
}

/// Write the cross packages' `package.env` + `env/<category>/<pkg>.conf` into the
/// config root's `etc/portage` (where the host-side `cross-*` builds read it).
///
/// Each env file carries the collision-safety crossdev sets on every cross
/// package (`SYMLINK_LIB=no`, a `COLLISION_IGNORE`) plus the per-ABI
/// multilib block from [`multilib`]: the target ABI's `CFLAGS_<abi>` is
/// what lets libc build for `<CTARGET>` instead of inheriting host CFLAGS.
/// em owns these generated files, like crossdev, so they're rewritten
/// rather than preserved.
fn cross_env_entries(
    target: &CrossTarget,
    globals: &Cli,
    gentoo: &Utf8Path,
    spec: &spec::SysrootSpec,
    derived: Option<&DerivedProfile>,
) -> Result<Vec<config_plan::ConfigEntry>> {
    let eclass = multilib_eclass(globals)?;
    let host_ml = multilib::query(&host_chost(), &eclass)?;
    let target_ml = multilib::query(&target.tuple, &eclass)?;

    let header = format!(
        "CTARGET={}\nSYMLINK_LIB=no\nCOLLISION_IGNORE=\"${{COLLISION_IGNORE}} /usr/lib/debug/.build-id\"\n",
        target.tuple
    );

    // Write into the outer EROOT's `etc/portage`, where HOST-arch-built
    // `cross-<tuple>/*` packages (binutils/gcc produce target code,
    // glibc/linux-headers carry target runtime info) read config via
    // package.env — exactly what real crossdev does
    // (`/etc/portage/package.env/cross-<tuple>`). Writes per-target
    // CTARGET/ABI-CFLAGS env files plus the `package.env` mapping.
    //
    // The read path (`env_files_for`, `ebuild.rs`) consults the config
    // overlay on top of the config root, so we write into the overlay when
    // one exists (`--prefix`/`--local`: the user-writable
    // `<prefix>/etc/portage`, avoiding a privileged host write) and fall
    // back to the bare config root otherwise (`--root`/plain host).
    let paths = HostConfigPaths::of(target, globals);
    let category = target.category();

    let env_dir = &paths.env_dir;
    let mut entries = Vec::new();

    let mut mappings = String::new();
    for cpn in spec.packages() {
        let (real_cat, pkg) = (cpn.category.as_str(), cpn.package.as_str());
        // Host, as real crossdev treats a package its table does not name.
        let arch = target::cross_package_arch(real_cat, pkg).unwrap_or(target::PackageArch::Host);
        let body = format!(
            "{header}{}",
            multilib::env_block(&host_ml, &target_ml, arch.is_target())
        );
        entries.push(config_plan::ConfigEntry::File {
            path: env_dir.join(format!("{pkg}.conf")),
            desired: body,
        });
        mappings.push_str(&env_mapping(&category, pkg, clang_built(target, spec, cpn)));
    }
    // `--ex-pkg` extras: always the host-ABI branch, matching real
    // crossdev's `for_each_extra_pkg set_portage X` (set_env's `case ${l} in
    // K|L) target ;; *) host` always falls to the host branch for `l=X`) —
    // and get the same host-mirrored keyword line as the base host-arch
    // tools above (e.g. `sys-devel/rust-std`, permanently unkeyworded by
    // Gentoo convention — not live in the churning sense — still resolves,
    // since nothing installed on the host falls through to the newest
    // available version, branch-bounded).
    for cpn in spec.extras() {
        let pkg = cpn.package;
        let body = format!(
            "{header}{}",
            multilib::env_block(&host_ml, &target_ml, false)
        );
        entries.push(config_plan::ConfigEntry::File {
            path: env_dir.join(format!("{pkg}.conf")),
            desired: body,
        });
        mappings.push_str(&env_mapping(&category, pkg.as_str(), target.llvm));
    }

    entries.push(config_plan::ConfigEntry::File {
        path: paths.package_env.clone(),
        desired: mappings,
    });
    if let Some(clang) = &spec.toolchain.clang {
        entries.push(config_plan::ConfigEntry::File {
            path: env_dir.join("llvm.conf"),
            desired: env_lines(&clang.env),
        });
    }
    // A mixed target writes this config as its bootstrap reaches each runtime set
    // (`write_clang_cfg`); an LLVM-model one has no gcc to start from.
    if target.llvm {
        entries.push(config_plan::ConfigEntry::File {
            path: paths.clang_cfg.clone(),
            desired: clang_cfg(target, globals, ClangRuntimes::Llvm)?,
        });
    }
    let host = host_cross_config(target, globals, gentoo, spec, derived)?;
    let keywords: String = host
        .package_accept_keywords
        .iter()
        .map(|(dep, toks)| {
            let toks: Vec<String> = toks.iter().map(AcceptToken::to_string).collect();
            format!("{dep} {}\n", toks.join(" "))
        })
        .collect();
    entries.push(config_plan::ConfigEntry::Derived {
        path: paths.accept_keywords.clone(),
        desired: keywords,
    });
    if derived.is_some() {
        entries.extend([
            config_plan::ConfigEntry::File {
                path: paths.mask.clone(),
                desired: dep_lines(&host.package_mask),
            },
            config_plan::ConfigEntry::File {
                path: paths.unmask.clone(),
                desired: dep_lines(&host.package_unmask),
            },
        ]);
    }
    Ok(entries)
}

/// Built by clang: everything on an LLVM-model target, the clang roles on a mixed one
fn clang_built(target: &CrossTarget, spec: &spec::SysrootSpec, cpn: Cpn) -> bool {
    target.llvm || spec.clang_roles().contains(&cpn)
}

/// The host-side config of the cross category: what `--init-target` writes to the host's
/// `package.accept_keywords`/`package.mask`/`package.unmask` for it, and what a `-p` run
/// before that resolves the `cross-*` steps with
///
/// Host-arch tools (binutils/gcc/…, see `PackageArch`) run on the build host, so they are
/// keyworded for the host arch, preferring the host's installed or release-branch version
/// over a blanket `**`, which would also pick live ebuilds. Masks and unmasks carry a spec's pins.
fn host_cross_config(
    target: &CrossTarget,
    globals: &Cli,
    gentoo: &Utf8Path,
    spec: &spec::SysrootSpec,
    derived: Option<&DerivedProfile>,
) -> Result<PendingConfig> {
    let base = globals.base_roots();
    let category = target.category();
    let pins = spec.pins();
    let repo = if pins.is_empty() && spec.extra.is_empty() {
        None
    } else {
        Some(main_repo(globals)?)
    };
    let mut keywords = Vec::new();
    for cpn in spec.packages() {
        let (real_cat, pkg) = (cpn.category.as_str(), cpn.package.as_str());
        let arch = target::cross_package_arch(real_cat, pkg).unwrap_or(target::PackageArch::Host);
        if arch != target::PackageArch::Host {
            continue;
        }
        let pin = pins.iter().find(|pin| pin.cpn == cpn);
        let atom = match (
            pin,
            &repo,
            target.llvm_slot.filter(|_| clang_built(target, spec, cpn)),
        ) {
            (Some(pin), Some(repo), _) => pinned_keyword(repo, &category, pin)?,
            (_, _, Some(slot)) => Dep {
                glob: true,
                ..versioned(
                    Cpn::new(&category, pkg),
                    Operator::Equal,
                    Version::new(&[slot]),
                )
            },
            _ => host_arch_keyword(&base, gentoo, &category, pkg, real_cat, pkg)?,
        };
        keywords.push((atom, vec![AcceptToken::Any]));
    }
    // `--ex-pkg` extras: always the host-ABI branch, like crossdev's own extras.
    if let Some(repo) = &repo {
        for dep in &spec.extra {
            let atom = extra_keyword(repo, &base, &category, dep)?;
            keywords.push((atom, vec![AcceptToken::Any]));
        }
    }
    let (package_mask, package_unmask) = if derived.is_some() {
        let cross = |pin: &Dep| Dep {
            cpn: Cpn::new(&category, pin.cpn.package.as_str()),
            ..pin.clone()
        };
        let (mask, unmask) = pin_masks(spec);
        (
            mask.iter().map(cross).collect(),
            unmask.iter().map(cross).collect(),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(PendingConfig {
        package_accept_keywords: keywords,
        package_mask,
        package_unmask,
        ..Default::default()
    })
}

/// The cross package's keyword atom under a spec pin: every version up to the release branch
/// of the newest keyworded one the pin allows, so a live ebuild the pin also matches stays out
fn pinned_keyword(repo: &Repository, category: &str, pin: &Dep) -> Result<Dep> {
    let pkg = pin.cpn.package.as_str();
    let newest = newest_keyworded(repo, pin)
        .with_context(|| format!("no keyworded version of {} matches {pin}", pin.cpn))?;
    Ok(versioned(
        Cpn::new(category, pkg),
        Operator::Less,
        branch_bound(&newest),
    ))
}

/// The newest version matching `dep` that some arch keywords
fn newest_keyworded(repo: &Repository, dep: &Dep) -> Option<Version> {
    let (cat, pkg) = (dep.cpn.category.as_str(), dep.cpn.package.as_str());
    ebuild_versions(repo.path(), cat, pkg)
        .into_iter()
        .filter(|version| {
            let cpv = Cpv::new(dep.cpn, version.clone());
            repo.cache_entry(&cpv).ok().flatten().is_some_and(|entry| {
                !entry.metadata.keywords.is_empty()
                    && dep.matches_cpv(&cpv, Some(&entry.metadata.slot))
            })
        })
        .max()
}

/// The keyword atom of an extra package: the host's installed version for a bare atom, else up
/// to the newest keyworded release, so an unreleased ebuild never wins over one
///
/// A package with no keyworded version at all (`sys-devel/rust-std`) takes its newest ebuild.
fn extra_keyword(
    repo: &Repository,
    base: &portage_resolve::Roots,
    category: &str,
    dep: &Dep,
) -> Result<Dep> {
    let (cat, pkg) = (dep.cpn.category.as_str(), dep.cpn.package.as_str());
    let bare = *dep == Dep::new(dep.cpn);
    if bare && !host_installed_versions(base, cat, pkg).is_empty() {
        return host_arch_keyword(base, repo.path(), category, pkg, cat, pkg);
    }
    let newest = newest_keyworded(repo, dep).or_else(|| {
        ebuild_versions(repo.path(), cat, pkg)
            .into_iter()
            .filter(|version| {
                let cpv = Cpv::new(dep.cpn, version.clone());
                let slot = repo.cache_entry(&cpv).ok().flatten();
                dep.matches_cpv(&cpv, slot.as_ref().map(|e| &e.metadata.slot))
            })
            .max()
    });
    let newest = newest.with_context(|| format!("no version of {} matches {dep}", dep.cpn))?;
    Ok(versioned(
        Cpn::new(category, pkg),
        Operator::Less,
        branch_bound(&newest),
    ))
}

/// A cross package's `package.env` line: its own env file, plus the shared
/// `llvm.conf` for every package of an LLVM-model target.
fn env_mapping(category: &str, pkg: &str, llvm: bool) -> String {
    let llvm_conf = if llvm {
        format!(" {category}/llvm.conf")
    } else {
        String::new()
    };
    format!("{category}/{pkg} {category}/{pkg}.conf{llvm_conf}\n")
}

/// Where `--init-target` writes a target's host-side config, outside its sysroot
struct HostConfigPaths {
    /// The alias `repos.conf` entry
    alias: Utf8PathBuf,
    /// The per-package env files, one directory
    env_dir: Utf8PathBuf,
    package_env: Utf8PathBuf,
    accept_keywords: Utf8PathBuf,
    mask: Utf8PathBuf,
    unmask: Utf8PathBuf,
    /// The config the per-target clang wrappers run `clang --config=` with
    clang_cfg: Utf8PathBuf,
}

impl HostConfigPaths {
    /// Every path, for `-C` to remove
    fn all(self) -> Vec<Utf8PathBuf> {
        vec![
            self.alias,
            self.env_dir,
            self.package_env,
            self.accept_keywords,
            self.mask,
            self.unmask,
            self.clang_cfg,
        ]
    }

    /// The paths for `target`: the setup root's `repos.conf`, and the config overlay when there
    /// is one (`--prefix`/`--local`), else the merge root's `etc/portage`
    fn of(target: &CrossTarget, globals: &Cli) -> Self {
        let base = globals.base_roots();
        let portage = base
            .config_overlay()
            .map(Utf8Path::to_owned)
            .unwrap_or_else(|| base.merge_root().join("etc/portage"));
        let etc = portage
            .parent()
            .map(Utf8Path::to_owned)
            .unwrap_or(portage.clone());
        let category = target.category();
        Self {
            alias: setup_root(globals)
                .join("etc/portage/repos.conf")
                .join(format!("{}.conf", overlay_name(target))),
            env_dir: portage.join("env").join(&category),
            package_env: portage.join("package.env").join(&category),
            accept_keywords: portage.join("package.accept_keywords").join(&category),
            mask: portage.join("package.mask").join(&category),
            unmask: portage.join("package.unmask").join(&category),
            clang_cfg: etc
                .join("clang/cross")
                .join(format!("{}.cfg", target.tuple)),
        }
    }
}

/// Which runtimes the per-target clang links against
#[derive(Clone, Copy)]
enum ClangRuntimes {
    /// The cross gcc's libgcc and libstdc++, before LLVM's runtimes exist
    Gcc,
    /// compiler-rt, libunwind and libc++, built for the target
    Llvm,
}

/// The clang config for `target`, linking `runtimes`
///
/// Not the host clang's defaults (`gentoo-runtimes.cfg`): those are the host's own runtimes.
fn clang_cfg(target: &CrossTarget, globals: &Cli, runtimes: ClangRuntimes) -> Result<String> {
    let head = format!(
        "--sysroot={}\n--target={}\n",
        sysroot(target, globals),
        target.tuple
    );
    Ok(match runtimes {
        ClangRuntimes::Llvm => format!(
            "{head}--rtlib=compiler-rt\n--unwindlib=libunwind\n--stdlib=libc++\n-fuse-ld=lld\n"
        ),
        ClangRuntimes::Gcc => {
            let dir = globals
                .outer_roots()
                .merge_root()
                .join("usr/lib/gcc")
                .join(&target.tuple);
            let newest = std::fs::read_dir(&dir)
                .with_context(|| format!("reading {dir}"))?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter_map(|name| Some((name.parse::<u64>().ok()?, name)))
                .max()
                .with_context(|| format!("no cross gcc under {dir}"))?;
            format!("{head}--gcc-install-dir={}\n", dir.join(newest.1))
        }
    })
}

/// Point the per-target clang at `runtimes`
fn write_clang_cfg(target: &CrossTarget, globals: &Cli, runtimes: ClangRuntimes) -> Result<()> {
    let path = HostConfigPaths::of(target, globals).clang_cfg;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {dir}"))?;
    }
    std::fs::write(&path, clang_cfg(target, globals, runtimes)?)
        .with_context(|| format!("writing {path}"))
}

/// Create the ABI osdir compatibility symlinks the libc leaves out, so the cross
/// gcc finds the target CRT/libc.
///
/// `multilib.eclass` gives the **default ABI** the *un-suffixed* libdir
/// (riscv `LIBDIR_lp64d=lib64`), and glibc installs its CRTs/`libc.so`
/// straight into that bare `lib64`. But gcc searches the ABI-suffixed osdir
/// (`lib64/lp64d`), so without a bridge `<CTARGET>-gcc` fails with `cannot
/// find Scrt1.o`. A real crossdev sysroot carries `lib64/lp64d -> .` —
/// untracked compat symlinks; em creates them here after the libc lands.
fn link_abi_osdirs(target: &CrossTarget, globals: &Cli) -> Result<()> {
    let sysroot = sysroot(target, globals);
    let ml = multilib::query(&target.tuple, &multilib_eclass(globals)?)?;
    let default_abi = ml.default_abi();
    // Only the default ABI is bare-named (`lib64` rather than `lib64/<abi>`);
    // the others already install into their suffixed osdir, which gcc finds.
    let Some(libdir) = ml.libdir(default_abi) else {
        return Ok(());
    };
    if libdir.contains('/') || default_abi.is_empty() || default_abi == "default" {
        return Ok(());
    }
    for base in [sysroot.clone(), sysroot.join("usr")] {
        let dir = base.join(libdir);
        if !dir.is_dir() {
            continue;
        }
        let link = dir.join(default_abi);
        config_plan::symlink_force(Utf8Path::new("."), &link)?;
        println!("    osdir compat: {link} -> .");
    }
    Ok(())
}

/// Reject a cross target tuple identical to the host's own CHOST:
/// `cross-<tuple>/linux-headers` (and every other cross-* package) decides
/// where to install purely by comparing `CTARGET != CHOST` inside the
/// ebuild itself. Same-tuple as host CHOST installs into host paths and
/// collides with native packages — for a same-arch separate root, use
/// `--root`/`--local` instead.
fn reject_same_arch_target(tuple: &str, host: &str) -> Result<()> {
    if tuple == host {
        bail!(
            "em crossdev --setup {tuple}: target tuple is identical to the host's \
             own CHOST ({host}) — cross-* packages install by checking \
             CTARGET != CHOST inside the ebuild itself, so a same-arch target \
             collides with the native packages already on the host instead of \
             installing anywhere separate. For a separate sysroot of the same \
             architecture with its own settings, use `--root`/`--local` instead \
             of `crossdev --setup` — otherwise pick a genuinely different \
             target tuple."
        );
    }
    Ok(())
}

/// The host `CHOST` (= the target's `CBUILD`), read from the host `make.conf`
fn host_chost() -> String {
    MakeConf::load_default()
        .ok()
        .and_then(|m| m.get("CHOST").map(str::to_owned))
        .unwrap_or_else(|| "unknown-host".to_owned())
}

#[cfg(test)]
mod tests {

    use super::*;
    use winnow_args::Args as _;

    fn crossdev_args(show_target_cfg: bool) -> CrossdevArgs {
        CrossdevArgs {
            llvm: false,
            init_target: false,
            setup: false,
            show_target_cfg,
            print_spec: false,
            resume: false,
            stage: None,
            ex_only: false,
            clean: false,
            ex_pkg: Vec::new(),
            depgraph_flags: crate::cli::DepgraphFlags::default(),
            merge_flags: crate::cli::MergeFlags::default(),
            activity: crate::cli::ActivityArgs::default(),
            verbose_arg: crate::cli::VerboseArg::default(),
            quiet_arg: crate::cli::QuietArg::default(),
            pretend_arg: crate::cli::PretendArg::default(),
            arch_arg: crate::cli::ArchArg::default(),
            repo_arg: crate::cli::RepoArg::default(),
            topology: crate::cli::Topology::default(),
            privilege: crate::cli::Privilege::Auto,
        }
    }

    /// Parse `["em", "crossdev", ...argv]` — needed (rather than the plain
    /// `crossdev_args()` literal above) whenever a test's `--target`/`--root`
    /// must reach `run()` through the real parsed args, not a hand-built
    /// default. Callers destructure `cli.applet` to get `&CrossdevArgs`
    /// borrowed from the same `Cli` `run()` also takes, so both sides agree.
    fn parse_crossdev(argv: &[&str]) -> Cli {
        let mut full = vec!["em", "crossdev"];
        full.extend_from_slice(argv);
        crate::cli::parse_cli(&full)
    }

    // Test-only compatibility shim: build the alias `ConfigEntry` and apply
    // it immediately (no preview/confirm), matching the old
    // `write_alias_repo_conf`'s eager-write behaviour the tests below assert
    // against.
    fn write_alias_repo_conf(
        globals: &Cli,
        gentoo: &Utf8Path,
        target: &CrossTarget,
        category: &str,
    ) -> Result<()> {
        let spec = spec::SysrootSpec::builtin(target, &[]);
        let entry = alias_repo_conf_entry(globals, gentoo, target, category, &spec)?;
        config_plan::apply_now(std::slice::from_ref(&entry))
    }

    #[test]
    fn a_spec_gets_a_sysroot_profile_that_leads_back_to_it() {
        let (_tmp, _g) = crate::test_support::isolate_active_state();
        let prefix = tempfile::tempdir().unwrap();
        let prefix = Utf8Path::from_path(prefix.path()).unwrap();
        let gentoo = prefix.join("gentoo");
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let mut spec = spec::SysrootSpec::builtin(&target, &[]);
        spec.cflags = "-O3 -march=rva23u64 -pipe".into();
        if let Some(gcc) = &mut spec.toolchain.gcc {
            gcc.compiler = Dep::parse("sys-devel/gcc:16").unwrap();
        }
        let parent = gentoo.join("profiles").join(&spec.profile[0]);
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::write(gentoo.join("profiles/repo_name"), "gentoo\n").unwrap();
        let sysroot = prefix.join("usr").join(&target.tuple);
        let derived = DerivedProfile::of(&spec).unwrap();
        let mut entries =
            sysroot_config_entries(&target, &spec, &sysroot, prefix, &gentoo, Some(&derived))
                .unwrap();
        entries.extend(sysroot_repos_conf_entries(
            &sysroot,
            &gentoo,
            &target,
            &target.category(),
            &spec,
            Some(&derived),
        ));
        config_plan::apply_now(&entries).unwrap();

        let own = sysroot.join(SPEC_REPO_DIR).join(SPEC_PROFILE);
        let read = |file: &str| std::fs::read_to_string(own.join(file)).unwrap();
        assert_eq!(read("package.mask"), "sys-devel/gcc\n");
        assert_eq!(read("package.unmask"), "sys-devel/gcc:16\n");
        // Portage drops a slot dependency from an EAPI 0 profile's package.unmask.
        assert_eq!(read("eapi"), "8\n");

        let cli = parse_crossdev(&[
            "--prefix",
            prefix.as_str(),
            "--target",
            &target.tuple,
            "--print-spec",
        ]);
        assert_eq!(saved_spec(&cli).unwrap(), Some(spec));
        let profile = sysroot
            .join("etc/portage/make.profile")
            .canonicalize_utf8()
            .unwrap();
        let stack =
            portage_repo::ProfileStack::build_in(profile.into_std_path_buf(), &sysroot).unwrap();
        assert_eq!(
            stack.profiles()[0].path(),
            parent.canonicalize_utf8().unwrap().as_std_path()
        );
    }

    #[test]
    fn a_clang_main_spec_writes_its_toolchains_into_profile_and_user_config() {
        let dir = tempfile::tempdir().unwrap();
        let sysroot = Utf8Path::from_path(dir.path()).unwrap();
        let spec = spec::clang_main_spec();
        let t = &spec.tuple;
        let derived = DerivedProfile::of(&spec).unwrap();
        config_plan::apply_now(&spec_profile_entries(&spec, &derived, sysroot).unwrap()).unwrap();

        let profile = sysroot.join(SPEC_REPO_DIR).join(SPEC_PROFILE);
        let read = |path: Utf8PathBuf| std::fs::read_to_string(path).unwrap();
        assert_eq!(
            read(profile.join("parent")),
            "gentoo:default/linux/riscv/23.0/rv64/lp64d\ngentoo:features/llvm\n"
        );
        assert!(read(profile.join("make.defaults")).contains(&format!("CC=\"{t}-clang\"\n")));
        assert_eq!(
            read(profile.join("package.use")),
            "llvm-runtimes/libcxx static-libs\nllvm-runtimes/libcxxabi static-libs\n\
             llvm-runtimes/libunwind static-libs\n"
        );
        let mask = read(profile.join("package.mask"));
        assert!(
            mask.contains(">=llvm-core/llvm-24\n") && mask.contains(">=llvm-runtimes/libcxx-24\n"),
            "{mask}"
        );
        let portage = sysroot.join("etc/portage");
        assert!(
            read(portage.join("env/gcc-toolchain.conf")).contains(&format!("CC=\"{t}-gcc\"\n"))
        );
        assert_eq!(
            read(portage.join("package.env").join(SPEC_REPO)),
            "sys-libs/glibc gcc-toolchain.conf\n"
        );
    }

    #[test]
    fn a_spec_package_use_becomes_a_stage1_override() {
        let uses = DerivedProfile::of(&spec::clang_main_spec())
            .unwrap()
            .use_overrides();
        let deps: Vec<String> = uses.iter().map(|(dep, _)| dep.to_string()).collect();
        assert_eq!(
            deps,
            [
                "llvm-runtimes/libcxx",
                "llvm-runtimes/libcxxabi",
                "llvm-runtimes/libunwind"
            ]
        );
        for (_, flags) in &uses {
            assert_eq!(flags.as_slice(), UseToken::user("static-libs").as_slice());
        }
    }

    #[test]
    fn reject_same_arch_target_rejects_when_tuple_matches_host() {
        let err = reject_same_arch_target("aarch64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("identical to the host's own CHOST")
        );
    }

    #[test]
    fn reject_same_arch_target_allows_a_genuinely_different_tuple() {
        reject_same_arch_target("riscv64-unknown-linux-gnu", "aarch64-unknown-linux-gnu").unwrap();
    }

    // `--target` lives on `CrossdevArgs`'s own `Topology` now — given after
    // `crossdev`, not before it (there is nothing left on `Cli`'s own root
    // to accept it before the subcommand token).
    //
    // One flag for both "set up" and "use" — no local `-t` to disagree with it.
    // `--show-target-cfg` only prints (no filesystem writes), so `run()` is safe to exercise
    // directly here.
    #[tokio::test]
    async fn run_reads_the_crossdev_target() {
        let cli = parse_crossdev(&["--target", "riscv64-unknown-linux-gnu", "--show-target-cfg"]);
        let Some(crate::cli::Applet::Crossdev(args)) = &cli.applet else {
            panic!("expected Applet::Crossdev");
        };
        let result = run(args, &cli).await;
        assert!(result.is_ok(), "{:?}", result.err());
    }

    #[tokio::test]
    async fn clean_removes_what_the_target_left_and_nothing_shared() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = Utf8Path::from_path(dir.path()).unwrap();
        let t = "riscv64-unknown-linux-gnu";
        let cat = format!("cross-{t}");
        let mine = [
            format!("etc/portage/repos.conf/{OVERLAY_NAME}.{t}.conf"),
            format!("etc/portage/env/{cat}/gcc.conf"),
            format!("etc/portage/package.env/{cat}"),
            format!("etc/portage/package.accept_keywords/{cat}"),
            format!("etc/env.d/gcc/config-{t}"),
            format!("usr/{t}/etc/portage/make.conf"),
            format!("usr/lib/gcc/{t}/16/libgcc.a"),
            format!("var/db/pkg/{cat}/.keep"),
        ];
        let shared = [
            "etc/portage/package.env/cross-aarch64-unknown-linux-musl".to_string(),
            "etc/env.d/05binutils".into(),
            "usr/bin/pkgfile".into(),
        ];
        for file in mine.iter().chain(&shared) {
            let path = prefix.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let link = prefix.join(format!("usr/bin/{t}-gcc"));
        std::os::unix::fs::symlink("gone", &link).unwrap();

        let run_clean = |extra: &'static str| {
            let mut argv = vec!["--prefix", prefix.as_str(), "--target", t, "-C"];
            argv.extend(Some(extra).filter(|e| !e.is_empty()));
            parse_crossdev(&argv)
        };
        let cli = run_clean("-p");
        let Some(crate::cli::Applet::Crossdev(args)) = &cli.applet else {
            panic!("expected Applet::Crossdev");
        };
        run(args, &cli).await.unwrap();
        assert!(
            mine.iter().all(|f| prefix.join(f).exists()),
            "-p removed something"
        );

        let cli = run_clean("");
        let Some(crate::cli::Applet::Crossdev(args)) = &cli.applet else {
            panic!("expected Applet::Crossdev");
        };
        run(args, &cli).await.unwrap();
        for file in &mine {
            assert!(!prefix.join(file).exists(), "{file} left behind");
        }
        assert!(link.symlink_metadata().is_err());
        assert!(!prefix.join("usr").join(t).exists());
        for file in &shared {
            assert!(prefix.join(file).exists(), "{file} removed");
        }
    }

    #[tokio::test]
    async fn a_staged_run_reports_its_steps_and_parents_their_sessions() {
        use crate::activity::ActivityEvent;
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        let jsonl = root.join("activity.jsonl");
        let cli = crate::cli::parse_cli(&[
            "em",
            "--config-root",
            root.as_str(),
            "crossdev",
            "--target",
            "riscv64-unknown-linux-gnu",
            "--activity-jsonl",
            jsonl.as_str(),
            "-p",
        ]);
        let step = |label: &str| stages::StageStep {
            label: label.into(),
            atoms: vec!["virtual/em-no-such-package".into()],
            use_override: vec![],
            nodeps: true,
            into_sysroot: false,
            level: stages::Level::Binutils,
        };
        let plan = stages::StagePlan {
            steps: vec![step("done"), step("fails"), step("never")],
        };
        let result = run_staged(
            RunStagedOpts {
                plan: &plan,
                globals: &cli,
                depgraph_flags: Default::default(),
                merge_flags: Default::default(),
                use_outer_eroot: true,
                target_only_installed_view: false,
                extra_aliases: &[],
                pending: None,
                done_steps: 1,
                extra_package_use: &[],
            },
            |_| Ok(()),
        )
        .await;
        assert!(result.is_err());

        let events: Vec<_> = std::fs::read_to_string(&jsonl)
            .unwrap()
            .lines()
            .map(|line| ActivityEvent::from_jsonl_line(line).unwrap())
            .collect();
        let [
            ActivityEvent::StepSkipped {
                job_id: run,
                index: 1,
                of: 3,
                ..
            },
            ActivityEvent::StepStart {
                index: 2, label, ..
            },
            ActivityEvent::PlanFailed {
                parent_job_id: Some(parent),
                ..
            },
            ActivityEvent::StepEnd {
                index: 2,
                ok: false,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("{events:#?}");
        };
        assert_eq!(&**label, "fails");
        assert_eq!(parent, run);
    }

    #[test]
    fn stage_takes_0_to_4_and_extras_only_at_4() {
        let mut args = crossdev_args(false);
        let gdb = [Cpn::new("dev-debug", "gdb")];
        assert_eq!(stage_selection(&args, &gdb).unwrap(), None);
        args.stage = Some(1);
        assert_eq!(
            stage_selection(&args, &[]).unwrap(),
            Some(stages::Level::Compiler)
        );
        assert!(stage_selection(&args, &gdb).is_err());
        args.stage = Some(4);
        assert_eq!(
            stage_selection(&args, &gdb).unwrap(),
            Some(stages::Level::Extra)
        );
        args.stage = Some(5);
        assert!(stage_selection(&args, &[]).is_err());
    }

    #[test]
    fn ex_only_skips_a_recorded_base_and_refuses_an_incomplete_one() {
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let plain = stages::toolchain_plan(
            &stages::BootstrapKind::Cross(target.clone()),
            &spec::SysrootSpec::builtin(&target, &[]),
            false,
            false,
        );
        let gdb = [Cpn::new("dev-debug", "gdb")];
        let plan = stages::toolchain_plan(
            &stages::BootstrapKind::Cross(target.clone()),
            &spec::SysrootSpec::builtin(&target, &gdb),
            false,
            false,
        );
        let base = plan.base_len();
        let mut args = crossdev_args(false);
        assert_eq!(skipped_steps(&plan, &args, || base).unwrap(), 0);
        args.resume = true;
        assert_eq!(skipped_steps(&plan, &args, || 2).unwrap(), 2);

        args.ex_only = true;
        args.resume = false;
        assert_eq!(skipped_steps(&plan, &args, || base + 1).unwrap(), base);
        assert!(skipped_steps(&plan, &args, || base - 1).is_err());
        assert!(skipped_steps(&plain, &args, || base).is_err());
        args.resume = true;
        assert_eq!(skipped_steps(&plan, &args, || base + 1).unwrap(), base + 1);
    }

    // Neither given: a clear error, not a panic or a silent bare-host guess
    #[tokio::test]
    async fn run_without_target_is_an_error() {
        let cli = parse_crossdev(&["--show-target-cfg"]);
        let Some(crate::cli::Applet::Crossdev(args)) = &cli.applet else {
            panic!("expected Applet::Crossdev");
        };
        assert!(run(args, &cli).await.is_err());
    }

    #[tokio::test]
    async fn setup_with_root_is_rejected() {
        // `--root` after `crossdev` has nowhere to land at all now
        // (`CrossdevArgs` never flattens `RootArg`) — a parse error,
        // not a runtime one.
        let argv = crate::cli::os_argv(&[
            "em",
            "crossdev",
            "--target",
            "riscv64-unknown-linux-gnu",
            "--root",
            "/tmp/board",
            "--setup",
        ]);
        assert!(Cli::parse_from_argv(&argv).is_err());
    }

    #[tokio::test]
    async fn init_target_with_root_is_rejected() {
        let argv = crate::cli::os_argv(&[
            "em",
            "crossdev",
            "--target",
            "riscv64-unknown-linux-gnu",
            "--root",
            "/tmp/board",
            "--init-target",
        ]);
        assert!(Cli::parse_from_argv(&argv).is_err());
    }

    // `--root` alongside `--show-target-cfg` used to be harmlessly ignored;
    // now it's a parse error like every other `crossdev` + `--root`
    // combination after the applet — a deliberate small tightening.
    #[tokio::test]
    async fn show_target_cfg_with_root_is_rejected() {
        let argv = crate::cli::os_argv(&[
            "em",
            "crossdev",
            "--target",
            "riscv64-unknown-linux-gnu",
            "--root",
            "/tmp/board",
            "--show-target-cfg",
        ]);
        assert!(Cli::parse_from_argv(&argv).is_err());
    }

    /// Parse `["em", "toolchain", ...argv]`; callers destructure `cli.applet`
    /// for `&ToolchainArgs` borrowed from the same `Cli` `toolchain()` takes.
    fn parse_toolchain(argv: &[&str]) -> Cli {
        let mut full = vec!["em", "toolchain"];
        full.extend_from_slice(argv);
        crate::cli::parse_cli(&full)
    }

    #[tokio::test]
    async fn toolchain_setup_rejects_root_with_target() {
        let cli = parse_toolchain(&[
            "--root",
            "/tmp/board",
            "--target",
            "riscv64-unknown-linux-gnu",
            "--setup",
        ]);
        let Some(crate::cli::Applet::Toolchain(args)) = &cli.applet else {
            panic!("expected Applet::Toolchain");
        };
        let err = toolchain(args, &cli).await.unwrap_err();
        assert!(err.to_string().contains("--root"), "{err}");
    }

    // Bare `--root` (no `--target`) is toolchain --setup's ordinary case —
    // untouched by the new guard. Asserts the guard specifically, not full
    // resolution success: CI has no real ::gentoo checkout, so the actual
    // plan preview fails on "no main repo configured" there — a real
    // failure mode this test isn't about. A machine with a real repo (any
    // dev box) still exercises the full, successful preview.
    #[tokio::test]
    async fn toolchain_setup_allows_bare_root() {
        let cli = parse_toolchain(&["--root", "/tmp/board", "-p", "--setup"]);
        let Some(crate::cli::Applet::Toolchain(args)) = &cli.applet else {
            panic!("expected Applet::Toolchain");
        };
        if let Err(e) = toolchain(args, &cli).await {
            assert!(
                !e.to_string().contains("--root"),
                "bare --root must not trip the --root/--target guard: {e}"
            );
        }
    }

    #[test]
    fn native_toolchain_package_use_trims_util_linux_and_builds_portage_minimal() {
        let entries = native_toolchain_package_use();
        let flags = |cpn: &str| -> Vec<UseToken> {
            let (_, tokens) = entries
                .iter()
                .find(|(dep, _)| dep.cpn.to_string() == cpn)
                .expect("an entry for the package");
            tokens.clone()
        };
        let user = |names: &[&str]| -> Vec<UseToken> {
            names.iter().copied().filter_map(UseToken::user).collect()
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(flags("sys-apps/util-linux"), user(&["-pam", "-su"]));
        assert_eq!(flags("sys-apps/portage"), user(&["build"]));
    }

    #[test]
    fn alias_packages_line_is_the_real_cpns_in_stage_order() {
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let line = alias_packages_line(&spec::SysrootSpec::builtin(&target, &[]));
        // Every token is a real ::gentoo cpn, in packages() order, no cross
        // category, no version — pure derivation source for Location::Alias.
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let expected: Vec<String> = target
            .packages()
            .into_iter()
            .map(|(c, p, _)| format!("{c}/{p}"))
            .collect();
        assert_eq!(
            tokens,
            expected.iter().map(|s| s.as_str()).collect::<Vec<_>>()
        );
        // Every token round-trips through Cpn::parse (the repos.conf reader
        // re-parses these, so an unparseable token would silently drop a
        // package from the derivation map).
        for tok in &tokens {
            assert!(
                portage_atom::Cpn::parse(tok).is_ok(),
                "alias-packages token {tok:?} is not a valid Cpn"
            );
        }
        assert!(!tokens.contains(&"sys-devel/gcc") || line.contains("sys-devel/gcc"));
    }

    #[test]
    fn ex_pkg_atoms_parses_category_pn() {
        let mut args = crossdev_args(false);
        args.ex_pkg = vec!["sys-devel/rust-std".to_owned()];
        let atoms = ex_pkg_atoms(&args).unwrap();
        assert_eq!(atoms, vec![Cpn::new("sys-devel", "rust-std")]);
    }

    #[test]
    fn llvm_on_glibc_is_clang_main_on_the_gcc_model() {
        for (tuple, llvm, expect_llvm, expect_clang_main) in [
            ("riscv64-unknown-linux-gnu", true, false, true),
            ("riscv64-unknown-linux-gnu", false, false, false),
            ("aarch64-unknown-linux-musl", true, true, false),
            ("riscv64-unknown-elf", true, true, false),
        ] {
            let (target, clang_main) = builtin_target(tuple, llvm).unwrap();
            assert_eq!(
                (target.llvm, clang_main),
                (expect_llvm, expect_clang_main),
                "{tuple} -L={llvm}"
            );
        }
    }

    #[test]
    fn ex_pkg_atoms_rejects_bad_shape() {
        let mut args = crossdev_args(false);
        args.ex_pkg = vec!["not-a-cpn".to_owned()];
        let err = ex_pkg_atoms(&args).expect_err("bare package name rejected");
        assert!(format!("{err:#}").contains("not-a-cpn"));
    }

    // `--ex-pkg` extras: validated for existence like the base set, appended
    // to the alias-packages line, and always get the host-ABI env +
    // `**` keyword treatment (real crossdev's `--ex-pkg` is always host-arch,
    // regardless of what the package actually does).
    #[test]
    fn ex_pkg_extras_are_validated_aliased_and_host_classified() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let gentoo = root.join("gentoo");
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let category = target.category();
        for (cat, pkg, _) in target.packages() {
            std::fs::create_dir_all(gentoo.join(cat).join(pkg)).unwrap();
        }
        let globals = test_cli_at_root(root);

        // Missing extra: rejected up front, same shape as a missing base package.
        let missing = [Cpn::new("sys-devel", "rust-std")];
        let missing = spec::SysrootSpec::builtin(&target, &missing);
        let err = alias_repo_conf_entry(&globals, &gentoo, &target, &category, &missing)
            .expect_err("missing --ex-pkg source rejected");
        assert!(format!("{err:#}").contains("sys-devel/rust-std"));

        // Present: appended to the alias-packages line.
        std::fs::create_dir_all(gentoo.join("sys-devel").join("rust-std")).unwrap();
        let entry = alias_repo_conf_entry(&globals, &gentoo, &target, &category, &missing).unwrap();
        let config_plan::ConfigEntry::Alias { packages_line, .. } = &entry else {
            panic!("expected an Alias entry");
        };
        assert!(packages_line.ends_with("sys-devel/rust-std"));

        // `cross_env_entries`'s host-ABI/`**`-keyword treatment for extras
        // needs a real `multilib.eclass` (sourced via brush) that a bare
        // temp-dir fixture doesn't have — live-verified separately instead,
        // same as the rest of `write_cross_env`'s multilib-dependent
        // behaviour, which has no unit test either for the same reason.
    }

    #[test]
    fn branch_bound_uses_major_minor() {
        assert_eq!(
            branch_bound(&Version::parse("16.2.1_p20260523").unwrap()).to_string(),
            "16.2.9999"
        );
        // Single-component version: minor defaults to 0.
        assert_eq!(
            branch_bound(&Version::parse("9").unwrap()).to_string(),
            "9.0.9999"
        );
    }

    fn write_ebuild(gentoo: &camino::Utf8Path, cat: &str, pkg: &str, version: &str) {
        let dir = gentoo.join(cat).join(pkg);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{pkg}-{version}.ebuild")), "").unwrap();
    }

    #[test]
    fn ebuild_versions_lists_versions_from_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let gentoo = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("gentoo");
        write_ebuild(&gentoo, "sys-devel", "gcc", "15.2.1_p20260214");
        write_ebuild(&gentoo, "sys-devel", "gcc", "16.2.9999");

        let mut versions = ebuild_versions(&gentoo, "sys-devel", "gcc");
        versions.sort();
        assert_eq!(
            versions,
            vec![
                Version::parse("15.2.1_p20260214").unwrap(),
                Version::parse("16.2.9999").unwrap(),
            ]
        );
    }

    fn write_vdb_entry(root: &camino::Utf8Path, cat: &str, pf: &str, slot: &str) {
        let dir = root.join("var/db/pkg").join(cat).join(pf);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("EAPI"), "8").unwrap();
        std::fs::write(dir.join("SLOT"), slot).unwrap();
        std::fs::write(dir.join("CONTENTS"), "").unwrap();
        std::fs::write(dir.join("USE"), "").unwrap();
    }

    #[test]
    fn host_installed_versions_reads_the_given_broot() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        write_vdb_entry(root, "sys-devel", "binutils-2.46.0", "2.46");
        let roots = portage_resolve::Roots::for_test(root.as_str());

        let installed = host_installed_versions(&roots, "sys-devel", "binutils");
        assert_eq!(
            installed,
            vec![(
                Version::parse("2.46.0").unwrap(),
                portage_atom::interner::Interned::intern("2.46")
            )]
        );
    }

    // Nothing installed, no ebuilds at all: the safe fallback is a blanket
    // `**` rather than silently writing nothing (existence is otherwise
    // already validated up front by `alias_repo_conf_entry`).
    #[test]
    fn host_arch_keyword_line_falls_back_to_blanket_when_nothing_exists() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let gentoo = root.join("gentoo");
        let roots = portage_resolve::Roots::for_test(root.as_str());

        let line = host_arch_keyword(
            &roots,
            &gentoo,
            "cross-riscv64-unknown-linux-gnu",
            "gcc",
            "sys-devel",
            "gcc",
        )
        .unwrap()
        .to_string();
        assert_eq!(line, "cross-riscv64-unknown-linux-gnu/gcc");
    }

    /// A `gentoo` repo holding `llvm-core/clang` ebuilds, each with an
    /// md5-cache entry carrying `KEYWORDS` only when given.
    fn clang_repo(gentoo: &camino::Utf8Path, versions: &[(&str, &str)]) -> Repository {
        std::fs::create_dir_all(gentoo.join("metadata/md5-cache/llvm-core")).unwrap();
        std::fs::write(gentoo.join("metadata/layout.conf"), "masters =\n").unwrap();
        std::fs::create_dir_all(gentoo.join("profiles")).unwrap();
        std::fs::write(gentoo.join("profiles/repo_name"), "gentoo\n").unwrap();
        for (version, keywords) in versions {
            write_ebuild(gentoo, "llvm-core", "clang", version);
            let slot = version.split('.').next().unwrap();
            let mut entry = format!("EAPI=8\nDESCRIPTION=t\nSLOT={slot}\n");
            if !keywords.is_empty() {
                entry.push_str(&format!("KEYWORDS={keywords}\n"));
            }
            std::fs::write(
                gentoo.join(format!("metadata/md5-cache/llvm-core/clang-{version}")),
                entry,
            )
            .unwrap();
        }
        Repository::builder()
            .in_memory_cache()
            .open(gentoo)
            .unwrap()
    }

    // An unreleased, unkeyworded slot must not beat the newest keyworded one.
    #[test]
    fn extra_keyword_stops_at_the_newest_keyworded_release() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let repo = clang_repo(
            &root.join("gentoo"),
            &[("22.1.0", "arm64"), ("23.1.4", "~arm64"), ("24.0.0", "")],
        );
        let roots = portage_resolve::Roots::for_test(root.as_str());
        let keyword = |atom: &str| {
            extra_keyword(&repo, &roots, "cross-t", &Dep::parse(atom).unwrap())
                .unwrap()
                .to_string()
        };
        assert_eq!(keyword("llvm-core/clang"), "<cross-t/clang-23.1.9999");
        assert_eq!(keyword("<llvm-core/clang-23"), "<cross-t/clang-22.1.9999");
    }

    // A package nothing keywords still resolves, to its newest ebuild.
    #[test]
    fn extra_keyword_takes_the_newest_ebuild_when_nothing_is_keyworded() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let repo = clang_repo(&root.join("gentoo"), &[("1.94.0", ""), ("1.95.0", "")]);
        let roots = portage_resolve::Roots::for_test(root.as_str());
        let dep = Dep::parse("llvm-core/clang").unwrap();
        let atom = extra_keyword(&repo, &roots, "cross-t", &dep).unwrap();
        assert_eq!(atom.to_string(), "<cross-t/clang-1.95.9999");
    }

    // The newest release wins whatever the host has installed; live ebuilds carry no KEYWORDS.
    #[test]
    fn llvm_slot_is_the_newest_clang_release() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let repo = clang_repo(
            &root.join("gentoo"),
            &[
                ("21.1.8", "arm64"),
                ("23.1.4", "~arm64"),
                ("24.0.0.9999", ""),
            ],
        );
        write_vdb_entry(root, "llvm-core", "clang-21.1.8", "21");
        assert_eq!(llvm_slot(&repo), Some(23));
    }

    // Every package of an LLVM target also sources the shared `llvm.conf`
    // (clang + LLVM tools); GCC targets never do.
    #[test]
    fn env_mapping_adds_llvm_conf_only_for_llvm_targets() {
        let cat = "cross_llvm-aarch64-unknown-linux-musl";
        assert_eq!(
            env_mapping(cat, "musl", true),
            format!("{cat}/musl {cat}/musl.conf {cat}/llvm.conf\n")
        );
        assert_eq!(
            env_mapping(cat, "musl", false),
            format!("{cat}/musl {cat}/musl.conf\n")
        );
    }

    // Nothing installed, but ebuilds exist: bound to the newest available
    // version's branch — this is the `sys-devel/rust-std` shape (never
    // installed on the host, permanently unkeyworded, still needs `**`
    // scoped to its own branch rather than a blanket category-wide grant).
    #[test]
    fn host_arch_keyword_line_bounds_to_newest_when_nothing_installed() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let gentoo = root.join("gentoo");
        write_ebuild(&gentoo, "sys-devel", "rust-std", "1.94.0");
        write_ebuild(&gentoo, "sys-devel", "rust-std", "1.95.0");
        let roots = portage_resolve::Roots::for_test(root.as_str());

        let line = host_arch_keyword(
            &roots,
            &gentoo,
            "cross-riscv64-unknown-linux-gnu",
            "rust-std",
            "sys-devel",
            "rust-std",
        )
        .unwrap()
        .to_string();
        assert_eq!(line, "<cross-riscv64-unknown-linux-gnu/rust-std-1.95.9999");
    }

    // Installed, and that exact version's ebuild still exists in the tree:
    // pin exactly to it (host and cross-compiler track the same version).
    #[test]
    fn host_arch_keyword_line_pins_the_installed_version_when_still_available() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let gentoo = root.join("gentoo");
        write_ebuild(&gentoo, "sys-devel", "binutils", "2.45.1");
        write_ebuild(&gentoo, "sys-devel", "binutils", "2.46.0");
        write_vdb_entry(root, "sys-devel", "binutils-2.46.0", "2.46");
        let roots = portage_resolve::Roots::for_test(root.as_str());

        let line = host_arch_keyword(
            &roots,
            &gentoo,
            "cross-riscv64-unknown-linux-gnu",
            "binutils",
            "sys-devel",
            "binutils",
        )
        .unwrap()
        .to_string();
        assert_eq!(
            line,
            "=cross-riscv64-unknown-linux-gnu/binutils-2.46.0:2.46"
        );
    }

    // Installed, but that exact version's ebuild is gone from the tree
    // (e.g. cleaned up after a version bump): bound to the installed
    // version's own branch instead of silently jumping to whatever's
    // newest (which could be a different, newer branch/slot).
    #[test]
    fn host_arch_keyword_line_bounds_to_installed_branch_when_exact_version_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let gentoo = root.join("gentoo");
        // The installed version itself is no longer in the tree; a newer
        // slot (17) is present but must not be silently preferred.
        write_ebuild(&gentoo, "sys-devel", "gcc", "16.2.1_p20260523");
        write_ebuild(&gentoo, "sys-devel", "gcc", "17.0.9999");
        write_vdb_entry(root, "sys-devel", "gcc-16.1.0", "16");
        let roots = portage_resolve::Roots::for_test(root.as_str());

        let line = host_arch_keyword(
            &roots,
            &gentoo,
            "cross-riscv64-unknown-linux-gnu",
            "gcc",
            "sys-devel",
            "gcc",
        )
        .unwrap()
        .to_string();
        assert_eq!(line, "<cross-riscv64-unknown-linux-gnu/gcc-16.1.9999:16");
    }

    // `write_alias_repo_conf` emits a `Location::Alias` repos.conf entry that
    // (a) parses back into the expected alias declaration, (b) is idempotent
    // across re-runs with the same target, and (c) rejects a missing source
    // package up front with a clear error. Covers the producer half of
    // derive-on-the-fly in isolation from the prefix-bootstrap topology.
    #[test]
    fn write_alias_repo_conf_emits_a_parseable_alias_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let conf = root.join("etc/portage/repos.conf");
        let gentoo = root.join("gentoo");
        // Skeleton ::gentoo with just the source packages' dirs present.
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let category = target.category();
        for (cat, pkg, _) in target.packages() {
            std::fs::create_dir_all(gentoo.join(cat).join(pkg)).unwrap();
        }
        let globals = test_cli_at_root(root);

        write_alias_repo_conf(&globals, &gentoo, &target, &category).unwrap();
        let name = overlay_name(&target);
        let file = conf.join(format!("{name}.conf"));
        let body = std::fs::read_to_string(&file).unwrap();
        assert!(body.contains("alias-source = gentoo"));
        assert!(body.contains(&format!("alias-target = {category}")));
        assert!(body.contains("alias-packages = "));

        // Parses back into a Location::Alias with the full package set.
        let rc = portage_repo::ReposConf::load_from(std::slice::from_ref(&conf)).unwrap();
        let entry = rc.find(&name).expect("crossdev entry present");
        let portage_repo::Location::Alias { source, aliases } = &entry.location else {
            panic!("expected Location::Alias, got {:?}", entry.location);
        };
        assert_eq!(source, "gentoo");
        let pkgs = aliases
            .get(&category)
            .expect("alias target category present");
        let got: std::collections::HashSet<String> = pkgs.iter().map(|c| c.to_string()).collect();
        for (cat, pkg, _) in target.packages() {
            assert!(
                got.contains(&format!("{cat}/{pkg}")),
                "{cat}/{pkg} missing from parsed alias set {got:?}"
            );
        }

        // Idempotent: a second run with the same target doesn't rewrite.
        let body_before = std::fs::read_to_string(&file).unwrap();
        write_alias_repo_conf(&globals, &gentoo, &target, &category).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), body_before);
    }

    // Two targets on one prefix keep separate alias files; a second setup
    // must not clobber or skip the first under `FillGapsOnly`.
    #[test]
    fn write_alias_repo_conf_lets_two_targets_coexist() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let conf = root.join("etc/portage/repos.conf");
        let gentoo = root.join("gentoo");
        let riscv64 = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let aarch64 = CrossTarget::parse("aarch64-unknown-linux-gnu", false).unwrap();
        for target in [&riscv64, &aarch64] {
            for (cat, pkg, _) in target.packages() {
                std::fs::create_dir_all(gentoo.join(cat).join(pkg)).unwrap();
            }
        }
        let globals = test_cli_at_root(root);

        write_alias_repo_conf(&globals, &gentoo, &riscv64, &riscv64.category()).unwrap();
        write_alias_repo_conf(&globals, &gentoo, &aarch64, &aarch64.category()).unwrap();

        let rc = portage_repo::ReposConf::load_from(std::slice::from_ref(&conf)).unwrap();
        for target in [&riscv64, &aarch64] {
            let name = overlay_name(target);
            let entry = rc
                .find(&name)
                .unwrap_or_else(|| panic!("{name} entry present"));
            let portage_repo::Location::Alias { aliases, .. } = &entry.location else {
                panic!("expected Location::Alias, got {:?}", entry.location);
            };
            assert!(
                aliases.contains_key(&target.category()),
                "{}'s alias missing after setting up the other target",
                target.category()
            );
        }
    }

    // A stale alias file from an earlier run (a different package set, e.g
    // before `gdb` was removed from `CrossTarget::packages()`) must be
    // refreshed, not left in place. `write_if_absent` alone would silently
    // no-op here — this was a real, live bug: a re-run of `--init-target`
    // after a `packages()` change never actually updated the alias, so a
    // removed package kept resolving until the file was deleted by hand.
    #[test]
    fn write_alias_repo_conf_refreshes_a_stale_own_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let conf = root.join("etc/portage/repos.conf");
        let gentoo = root.join("gentoo");
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let category = target.category();
        for (cat, pkg, _) in target.packages() {
            std::fs::create_dir_all(gentoo.join(cat).join(pkg)).unwrap();
        }
        let globals = test_cli_at_root(root);

        let conf_dir = conf;
        std::fs::create_dir_all(&conf_dir).unwrap();
        let name = overlay_name(&target);
        let file = conf_dir.join(format!("{name}.conf"));
        // Simulate a stale own-entry: our alias format, but a package set
        // that no longer matches what `packages()` computes now.
        std::fs::write(
            &file,
            format!(
                "[{name}]\nalias-source = gentoo\nalias-target = {category}\n\
                 alias-packages = sys-devel/binutils dev-debug/gdb\n"
            ),
        )
        .unwrap();

        write_alias_repo_conf(&globals, &gentoo, &target, &category).unwrap();
        let refreshed = std::fs::read_to_string(&file).unwrap();
        assert!(
            !refreshed.contains("dev-debug/gdb"),
            "stale alias-packages line was not refreshed: {refreshed:?}"
        );
        let expected = format!(
            "[{name}]\nalias-source = gentoo\nalias-target = {category}\n\
             alias-packages = {}\n",
            alias_packages_line(&spec::SysrootSpec::builtin(&target, &[]))
        );
        assert_eq!(refreshed, expected);
    }

    // A foreign, non-alias `[crossdev]` entry (e.g. a real crossdev/eselect-
    // managed physical overlay pointing `location =` at a real repo
    // directory) must never be touched — only an entry recognisably written
    // by `em` itself (has an `alias-target =` key) is ever refreshed.
    #[test]
    fn write_alias_repo_conf_never_touches_a_foreign_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let conf = root.join("etc/portage/repos.conf");
        let gentoo = root.join("gentoo");
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let category = target.category();
        for (cat, pkg, _) in target.packages() {
            std::fs::create_dir_all(gentoo.join(cat).join(pkg)).unwrap();
        }
        let globals = test_cli_at_root(root);

        std::fs::create_dir_all(&conf).unwrap();
        let name = overlay_name(&target);
        let file = conf.join(format!("{name}.conf"));
        let foreign = format!("[{name}]\nlocation = /var/db/repos/{OVERLAY_NAME}\n");
        std::fs::write(&file, &foreign).unwrap();

        write_alias_repo_conf(&globals, &gentoo, &target, &category).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), foreign);
    }

    // A source package missing from ::gentoo is rejected before any alias is
    // written — the producer never declares a derivation it can't satisfy.
    #[test]
    fn write_alias_repo_conf_rejects_a_missing_source_package() {
        let dir = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(dir.path()).unwrap();
        let gentoo = root.join("gentoo");
        // Empty ::gentoo: none of the source packages exist.
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let category = target.category();
        let globals = test_cli_at_root(root);
        let err = write_alias_repo_conf(&globals, &gentoo, &target, &category)
            .expect_err("missing source package rejected");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("not found") && msg.contains(&category),
            "error should name the cross category and missing source: {msg}"
        );
    }

    // Build a `Cli` whose roots resolve under `root`, so `setup_root`/config
    // helpers used by the writer land inside the tempdir.
    fn test_cli_at_root(root: &camino::Utf8Path) -> Cli {
        // `--config-root` scopes both config reads and `setup_root` writes.
        crate::cli::parse_cli(&[
            "em",
            "emerge",
            "--config-root",
            root.as_str(),
            "--root",
            root.as_str(),
        ])
    }

    #[test]
    fn gcc_needs_refresh_cases() {
        // Nothing activated yet: always needs building.
        assert!(gcc_needs_refresh(None, "16"));
        // Older active slot: needs a refresh.
        assert!(gcc_needs_refresh(Some("15"), "16"));
        // Matching or newer active slot: fine as-is.
        assert!(!gcc_needs_refresh(Some("16"), "16"));
        assert!(!gcc_needs_refresh(Some("17"), "16"));
        // Unparseable slots: can't tell, don't force a rebuild.
        assert!(!gcc_needs_refresh(Some("not-a-number"), "16"));
        assert!(!gcc_needs_refresh(Some("15"), "not-a-number"));
    }

    #[test]
    fn atom_is_package_matches_bare_and_version_pinned_atoms() {
        // Bare atom, as toolchain_plan's own gcc-stage1/gcc-stage2 use.
        assert!(atom_is_package(
            "cross-riscv64-unknown-linux-gnu/gcc",
            "gcc"
        ));
        // Version-pinned atom, as gcc_refresh_plan uses to force an exact
        // upgrade — the bug this test guards: a bare `ends_with("/gcc")`
        // check misses this form entirely, silently skipping activation of
        // the freshly-built compiler.
        assert!(atom_is_package(
            "=cross-riscv64-unknown-linux-gnu/gcc-16.1.1_p20260606",
            "gcc"
        ));
        // Doesn't false-positive on an unrelated package with a shared prefix.
        assert!(!atom_is_package(
            "cross-riscv64-unknown-linux-gnu/gcc-doc",
            "gcc"
        ));
        assert!(!atom_is_package("sys-devel/binutils", "gcc"));
    }

    // The sysroot-wide `make.conf` must never set `CTARGET`: unlike real
    // crossdev, which scopes it via `package.env` to the host-side
    // `cross-<CTARGET>/{binutils,gcc,...}` builds only, a sysroot-wide
    // `CTARGET` leaks into every ordinary package's `econf` invocation
    // (`--target=`), which non-autoconf `configure` scripts (e.g. sqlite's)
    // reject outright.
    #[test]
    fn make_conf_body_never_sets_ctarget() {
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let body = make_conf_body(&target, target.cflags(), Utf8Path::new("/"));
        assert!(
            !body.lines().any(|l| l.starts_with("CTARGET=")),
            "sysroot make.conf must not set CTARGET:\n{body}"
        );
        assert!(body.contains("CHOST=riscv64-unknown-linux-gnu"));
    }

    // The sysroot make.conf is the only config a stage1 package resolves
    // against `--target`, and unlike a self-contained `--root`'s make.conf
    // (`setup::host_makeopts`) there is no host config to inherit MAKEOPTS from.
    // Without it a stage1 build ran fully serial; `self_contained_root_gets_real_makeopts`
    // in `setup/mod.rs` guards the same gap.
    #[test]
    fn make_conf_body_sets_makeopts() {
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let body = make_conf_body(&target, target.cflags(), Utf8Path::new("/"));
        assert!(body.contains("MAKEOPTS="), "sysroot make.conf:\n{body}");
        assert!(
            !body.contains("MAKEOPTS=\"\""),
            "must be non-empty:\n{body}"
        );
    }

    // Was a regression test for the iproute2 stage3 failure (bare
    // pkg-config found the host's net-libs/libtirpc.pc, linked a
    // library not in the sysroot) — fixed then via static
    // PKG_CONFIG_SYSROOT_DIR/PKG_CONFIG_LIBDIR. Reverted 2026-08-26:
    // ambient for the whole phase, that leaked into econf_build's native
    // sub-configures too, breaking dev-lang/python's CBUILD mini-python
    // under any --target (found live) — far more common than iproute2's
    // bare-call case. Target packages still get scoped PKG_CONFIG via
    // em select pkgconf's wrapper; only a bare, unwrapped pkg-config
    // call can regress again until that gets its own wrapper fix too.
    #[test]
    fn make_conf_body_no_longer_sets_static_pkg_config_sysroot_scoping() {
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let body = make_conf_body(&target, target.cflags(), Utf8Path::new("/"));
        assert!(
            !body.contains("PKG_CONFIG_SYSROOT_DIR="),
            "must not be ambient for the whole phase:\n{body}"
        );
        assert!(
            !body.lines().any(|l| l.starts_with("PKG_CONFIG_LIBDIR=")),
            "must not be ambient for the whole phase:\n{body}"
        );
    }

    // meson.eclass (and any buildsystem following the same convention) reads
    // `BUILD_PKG_CONFIG_LIBDIR` for its native build-machine pkg-config
    // search path — the same host/target conflation that broke
    // `sys-devel/binutils`'s bare `zstd.m4` check (#29), just for
    // buildsystems that otherwise get this right. It must point at the
    // outer EROOT (where Host BDEPEND packages actually build — see
    // `entry_roots()` in `main.rs`), not the target sysroot and not the
    // bare host `/`.
    #[test]
    fn make_conf_body_sets_build_pkg_config_libdir_to_the_outer_root() {
        let target = CrossTarget::parse("riscv64-unknown-linux-gnu", false).unwrap();
        let sysroot = "/var/tmp/cross-stage1-riscv64/usr/riscv64-unknown-linux-gnu";
        let outer_root = "/var/tmp/cross-stage1-riscv64";
        let body = make_conf_body(&target, target.cflags(), Utf8Path::new(outer_root));
        assert!(
            body.contains(&format!(
                "BUILD_PKG_CONFIG_LIBDIR=\"{outer_root}/usr/lib64/pkgconfig"
            )),
            "BUILD_PKG_CONFIG_LIBDIR must point into the outer EROOT:\n{body}"
        );
        assert!(
            !body.contains(&format!("BUILD_PKG_CONFIG_LIBDIR=\"{sysroot}")),
            "BUILD_PKG_CONFIG_LIBDIR must not point into the target sysroot:\n{body}"
        );
    }

    // `stages --stage1`/`--stage3` under a bare `--target` need an explicit
    // `--root` (the board-root override) — a bare `--target` alone would
    // silently install straight into the shared toolchain sysroot instead.
    fn stages_cli(argv: &[&str]) -> Cli {
        let mut full = vec!["em", "stages"];
        full.extend_from_slice(argv);
        crate::cli::parse_cli(&full)
    }

    fn stages_args_of(cli: &Cli) -> &crate::cli::StagesArgs {
        match &cli.applet {
            Some(crate::cli::Applet::Stages(args)) => args,
            _ => panic!("expected Applet::Stages"),
        }
    }

    #[test]
    fn require_explicit_root_under_target_rejects_bare_target() {
        let bare = stages_cli(&["--stage1", "--target", "riscv64-unknown-linux-gnu", "-p"]);
        assert!(require_explicit_root_under_target(&bare, stages_args_of(&bare), "test").is_err());

        let with_root = stages_cli(&[
            "--stage1",
            "--root",
            "/board",
            "--target",
            "riscv64-unknown-linux-gnu",
            "-p",
        ]);
        assert!(
            require_explicit_root_under_target(&with_root, stages_args_of(&with_root), "test")
                .is_ok()
        );

        // No `--target` at all: never gated, `--root` is optional as usual.
        let no_target = stages_cli(&["--stage1", "-p"]);
        assert!(
            require_explicit_root_under_target(&no_target, stages_args_of(&no_target), "test")
                .is_ok()
        );
    }
}
