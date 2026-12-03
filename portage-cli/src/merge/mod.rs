//! Parallel and sequential merge scheduling

use std::collections::{BTreeMap, VecDeque};

use anyhow::{Context, bail};
use futures_util::stream::{FuturesUnordered, StreamExt};
use tracing::Instrument;

use crate::binpkg;
use crate::cli;
use crate::ebuild;
use crate::error::Result;
use crate::maint;
use crate::query;

/// One package's merge failure, for the end-of-run report
struct MergeFailure {
    cpv: String,
    /// The build log, for a failed source build
    log: Option<camino::Utf8PathBuf>,
}

/// Build-log lines a failure shows when the build's own output never reached the terminal
const FAILURE_LOG_TAIL: usize = 20;

/// The end of `log` a failure report shows: none when the build output was on the terminal
/// or `-q` asked for less, the whole log under `-v`, else its last [`FAILURE_LOG_TAIL`] lines
fn failure_log_excerpt(
    log: &camino::Utf8Path,
    output_hidden: bool,
    globals: &cli::Cli,
) -> Vec<String> {
    if !output_hidden || globals.quiet() {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(log) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let keep = if globals.verbose() > 0 {
        lines.len()
    } else {
        FAILURE_LOG_TAIL
    };
    lines[lines.len().saturating_sub(keep)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

/// Caller-facing inputs to [`run_merge_plan`] — keeps the public surface a
/// single struct instead of an ever-growing positional arg list.
pub(crate) struct MergePlanRequest<'a> {
    pub plan: &'a [query::depgraph::PlannedMerge],
    pub blockers: &'a [Vec<usize>],
    /// Blocker-triggered auto-unmerges to interleave into the merge order at
    /// their owner's actual position — every entry here must already have
    /// every owner locatable in `plan` (see [`partition_positioned_unmerges`]);
    /// the caller runs anything else through the old before/after-the-whole-plan
    /// batch itself.
    pub unmerges: &'a [portage_resolve::conflicts::PlannedUnmerge],
    pub roots: &'a portage_resolve::Roots,
    pub work_base: &'a camino::Utf8Path,
    pub distdir: Option<&'a camino::Utf8Path>,
    pub merge_flags: &'a cli::MergeFlags,
    pub globals: &'a cli::Cli,
    /// Directories to put ahead of the sanitised build `PATH`, resolved by the caller
    pub extra_path: &'a [camino::Utf8PathBuf],
    /// When set, each successful package gets a completion marker under this
    /// job id (see `maint::resume`) so `-r` can skip finished work.
    pub resume_job: Option<ResumeJob<'a>>,
    /// Structured activity bus (session already started by caller)
    pub activity: Option<ActivityTrack>,
}

/// Where to record per-package completion for a live resume job
#[derive(Clone, Copy)]
pub(crate) struct ResumeJob<'a> {
    pub root: &'a camino::Utf8Path,
    pub job_id: &'a str,
}

/// Activity correlation for package-level emit during the merge loop
#[derive(Clone)]
pub(crate) struct ActivityTrack {
    pub bus: crate::activity::ActivityBus,
    pub job_id: String,
    pub parent_job_id: Option<String>,
    /// Session live-FS root so install workers can re-open the same tree
    pub live_root: camino::Utf8PathBuf,
    /// A live display owns the terminal, so build output goes to `build.log` only
    pub builds_log_only: bool,
}

/// The one binpkg lookup shared by status rendering and the action path.
#[derive(Debug)]
struct BinpkgReuse {
    local: Option<std::path::PathBuf>,
    /// Remote URL and its binrepo's signature-verification setting.
    remote: Option<(String, bool)>,
}

impl BinpkgReuse {
    fn kind(&self, flags: &ActionFlags) -> crate::activity::PkgKind {
        if flags.fetches_only() {
            crate::activity::PkgKind::FetchOnly
        } else if self.local.is_some() || self.remote.is_some() {
            crate::activity::PkgKind::Binpkg
        } else {
            crate::activity::PkgKind::Source
        }
    }
}

fn find_binpkg_reuse(
    planned: &query::depgraph::PlannedMerge,
    binpkg_index: Option<&portage_binpkg::BinpkgIndex>,
    remote_indices: &[portage_binpkg::RemoteBinpkgIndex],
    desired_chost: &str,
    desired_build_env_key: &str,
) -> BinpkgReuse {
    let desired_use: Vec<String> = planned
        .use_flags
        .iter()
        .map(|f| f.as_str().to_string())
        .collect();
    let local = binpkg_index.and_then(|idx| {
        idx.find_reusable(
            &planned.cpv.to_string(),
            &desired_use,
            desired_chost,
            desired_build_env_key,
        )
    });
    let remote = if local.is_none() {
        remote_indices.iter().find_map(|idx| {
            idx.find_reusable(
                &planned.cpv.to_string(),
                &desired_use,
                desired_chost,
                desired_build_env_key,
            )
            .map(|url| (url, idx.verify_signature()))
        })
    } else {
        None
    };
    BinpkgReuse { local, remote }
}

/// `work_base` and `merge_root` locate a source build's log
fn emit_pkg_start(
    activity: &Option<ActivityTrack>,
    planned: &query::depgraph::PlannedMerge,
    (index, of): (u32, u32),
    kind: crate::activity::PkgKind,
    work_base: &camino::Utf8Path,
    merge_root: &camino::Utf8Path,
) -> f64 {
    let at = crate::activity::ActivityEvent::now();
    let Some(act) = activity else {
        return at;
    };
    let log = (kind == crate::activity::PkgKind::Source).then(|| {
        let pf = format!("{}-{}", planned.cpv.cpn.package, planned.cpv.version);
        let dir = ebuild::package_work_dir(
            work_base,
            merge_root,
            planned.cpv.cpn.category.as_str(),
            &pf,
        );
        dir.join("build.log").as_str().into()
    });
    act.bus.emit(crate::activity::ActivityEvent::PkgStart {
        v: crate::activity::ACTIVITY_EVENT_VERSION,
        job_id: act.job_id.as_str().into(),
        parent_job_id: act.parent_job_id.as_deref().map(Into::into),
        cpv: std::sync::Arc::new(planned.cpv.clone()),
        cpn: planned.cpv.cpn,
        merge_root: planned.merge_root.into(),
        index,
        of,
        kind,
        at,
        log,
    });
    at
}

/// The failed phase and the build log a source build's error carries
fn build_failure(e: &anyhow::Error) -> (Option<&str>, Option<&camino::Utf8PathBuf>) {
    let phase = e.downcast_ref::<crate::ebuild::PhaseFailed>();
    let log = e.downcast_ref::<crate::ebuild::BuildLog>();
    (phase.map(|p| p.0.as_str()), log.map(|l| &l.0))
}

/// `failure` is the error as rendered for the user, and the error it was rendered from
fn emit_pkg_end(
    activity: &Option<ActivityTrack>,
    planned: &query::depgraph::PlannedMerge,
    kind: crate::activity::PkgKind,
    started: f64,
    failure: Option<(&str, &anyhow::Error)>,
    phases: Vec<crate::activity::PhaseTiming>,
) {
    let Some(act) = activity else {
        return;
    };
    let ok = failure.is_none();
    let error = failure.map(|(rendered, _)| rendered);
    let (failed_phase, log) = failure.map_or((None, None), |(_, e)| build_failure(e));
    let at = crate::activity::ActivityEvent::now();
    act.bus.emit(crate::activity::ActivityEvent::PkgEnd {
        v: crate::activity::ACTIVITY_EVENT_VERSION,
        job_id: act.job_id.as_str().into(),
        parent_job_id: act.parent_job_id.as_deref().map(Into::into),
        cpv: std::sync::Arc::new(planned.cpv.clone()),
        cpn: planned.cpv.cpn,
        merge_root: planned.merge_root.into(),
        kind,
        ok,
        at,
        seconds: (at - started).max(0.0),
        phases,
        error: error.map(Into::into),
        failed_phase: failed_phase.map(Into::into),
        log: log.map(|l| l.as_str().into()),
    });
}

fn activity_pkg_ctx(
    activity: &Option<ActivityTrack>,
    planned: &query::depgraph::PlannedMerge,
) -> Option<crate::activity::ActivityPkgCtx> {
    activity.as_ref().map(|act| {
        crate::activity::ActivityPkgCtx::new(
            act.bus.clone(),
            act.job_id.as_str().into(),
            act.parent_job_id.as_deref().map(Into::into),
            std::sync::Arc::new(planned.cpv.clone()),
            planned.merge_root.into(),
        )
        .with_live_root(act.live_root.clone())
    })
}

/// Plan-wide state shared by the sequential and parallel merge loops
struct MergeRun<'a> {
    plan: &'a [query::depgraph::PlannedMerge],
    unmerges: &'a [portage_resolve::conflicts::PlannedUnmerge],
    globals: &'a cli::Cli,
    roots: &'a portage_resolve::Roots,
    host_roots: &'a portage_resolve::Roots,
    base_roots: &'a portage_resolve::Roots,
    work_base: &'a camino::Utf8Path,
    distdir: Option<&'a camino::Utf8Path>,
    quiet: bool,
    merge_flags: &'a cli::MergeFlags,
    extra_path: &'a [camino::Utf8PathBuf],
    binpkg_index: Option<&'a portage_binpkg::BinpkgIndex>,
    host_binpkg_index: Option<&'a portage_binpkg::BinpkgIndex>,
    remote_indices: &'a [portage_binpkg::RemoteBinpkgIndex],
    enforce_no_source: bool,
    target_env: &'a binpkg::DesiredBuildEnv,
    target_dirs: &'a [std::path::PathBuf],
    host_env: &'a binpkg::DesiredBuildEnv,
    host_dirs: &'a [std::path::PathBuf],
    resume_job: Option<ResumeJob<'a>>,
    activity: Option<ActivityTrack>,
}

/// Per-run mode bits derived once from [`MergeRun`] / [`cli::MergeFlags`]
struct ActionFlags {
    keep_going: bool,
    emptytree: bool,
    buildpkg: bool,
    buildpkgonly: bool,
    fetchonly: bool,
    fetch_all_uri: bool,
    enforce_no_source: bool,
    quiet: bool,
    self_contained_bootstrap: bool,
}

impl ActionFlags {
    fn fetches_only(&self) -> bool {
        self.fetchonly || self.fetch_all_uri
    }
}

impl MergeRun<'_> {
    fn action_flags(&self) -> ActionFlags {
        ActionFlags {
            keep_going: self.merge_flags.keep_going,
            emptytree: self.merge_flags.emptytree,
            buildpkg: self.merge_flags.buildpkg,
            buildpkgonly: self.merge_flags.buildpkgonly,
            fetchonly: self.merge_flags.fetchonly,
            fetch_all_uri: self.merge_flags.fetch_all_uri,
            enforce_no_source: self.enforce_no_source,
            quiet: self.quiet,
            // See `ebuild::RootContext::self_contained_bootstrap` — native
            // toolchain bootstrap sets this on `roots`.
            self_contained_bootstrap: self.roots.installed_view_target_only(),
        }
    }

    fn has_binpkg_candidates(&self) -> bool {
        self.binpkg_index.is_some_and(|idx| !idx.is_empty())
            || self.remote_indices.iter().any(|idx| !idx.is_empty())
    }
}

/// Everything needed to act on one plan entry (fetch / binpkg / source)
struct PackageAction<'a> {
    planned: &'a query::depgraph::PlannedMerge,
    merge_root: &'a camino::Utf8Path,
    host_roots: &'a portage_resolve::Roots,
    entry_roots: &'a portage_resolve::Roots,
    work_base: &'a camino::Utf8Path,
    distdir: Option<&'a camino::Utf8Path>,
    flags: &'a ActionFlags,
    extra_path: &'a [camino::Utf8PathBuf],
    merge_gate: Option<&'a ebuild::MergeGate>,
    reuse: BinpkgReuse,
    /// Phase enter/leave emitter for this package (if activity is enabled)
    activity_pkg: Option<crate::activity::ActivityPkgCtx>,
}

/// Verify `pkgdir` can actually be written to (creating it if missing) — the
/// `--buildpkg` preflight in [`run_merge_plan`]. A probe file is written and
/// removed rather than just checking metadata, since permission bits alone
/// don't capture every reason a write can fail (e.g. a read-only mount).
fn check_pkgdir_writable(pkgdir: &camino::Utf8Path) -> Result<()> {
    std::fs::create_dir_all(pkgdir.as_std_path()).with_context(|| format!("creating {pkgdir}"))?;
    let probe = pkgdir.join(".em-write-probe");
    std::fs::write(probe.as_std_path(), b"").with_context(|| format!("writing to {pkgdir}"))?;
    let _ = std::fs::remove_file(probe.as_std_path());
    Ok(())
}

/// Prompt before acting on `count` packages (`--ask`) — `verb` is what the
/// run would do ("merge", "unmerge", "build"). Defaults to no on empty
/// input or EOF.
///
/// Real portage forbids `--ask` outside a terminal and exits immediately
/// with this message, rather than silently reading EOF as "No" once it
/// gets around to asking. Shared by every `--ask` prompt
/// ([`confirm_action`], [`crate::config_plan::confirm_config_write`]).
pub(crate) fn require_ask_tty() -> Result<()> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        Ok(())
    } else {
        bail!("\"--ask\" should only be used in a terminal. Exiting.")
    }
}

/// `action` is the full description ("merge these 3 package(s)") — the
/// caller composes it, since what belongs in it (e.g. PMS 8.3.2 blocker
/// victims a merge will also unmerge) is caller-specific; this just handles
/// the prompt itself.
pub(crate) fn confirm_action(action: &str) -> Result<bool> {
    use std::io::Write;

    use crate::style::{C_CHOICE_DEFAULT, C_CHOICE_OTHER};

    require_ask_tty()?;
    // "N" is the default (empty input / EOF -> no), so it gets
    // PROMPT_CHOICE_DEFAULT's green, matching real portage's own
    // `UserQuery.query` — the color follows which answer is the default,
    // not a fixed "y is green" rule. Through anstream (not a bare `print!`)
    // so the color strips itself when stdout is not a terminal.
    let mut out = anstream::stdout();
    let _ = write!(
        out,
        "\n>>> Would you like to {action}? [{C_CHOICE_OTHER}y{C_CHOICE_OTHER:#}/{C_CHOICE_DEFAULT}N{C_CHOICE_DEFAULT:#}] "
    );
    let _ = out.flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        return Ok(false);
    }
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "Yes"))
}

/// Which [`portage_resolve::Roots`] a plan entry actually installs into
///
/// The outer EROOT (`host_roots`) for a Host entry (an unsatisfied BDEPEND
/// scheduled onto the build host); the toolchain sysroot (`base_roots`) for
/// a Base entry (`root_closure::base`' DEPEND entry, board-root topology
/// only); the
/// `--target`-substituted sysroot (`roots`) otherwise. `host_roots`/
/// `base_roots` both equal `roots` outside `--target`, a no-op there.
///
/// Before this split existed, every entry used `roots` regardless of
/// `PlannedMerge.merge_root`, so a Host BDEPEND (e.g. `dev-python/jinja2`,
/// rebuilt for a python target the real host lacked) silently built into
/// the sysroot instead — the package "succeeded" but never became
/// available where the later build that needed it actually looked.
fn entry_roots<'a>(
    planned: &query::depgraph::PlannedMerge,
    roots: &'a portage_resolve::Roots,
    host_roots: &'a portage_resolve::Roots,
    base_roots: &'a portage_resolve::Roots,
) -> &'a portage_resolve::Roots {
    match planned.merge_root {
        query::depgraph::MergeRoot::Host => host_roots,
        query::depgraph::MergeRoot::Base => base_roots,
        query::depgraph::MergeRoot::Target => roots,
    }
}

/// Refuse a merge into a root this user cannot write, before anything builds
///
/// A fake root (pseudoroot, hakoniwa) only fakes ownership: it cannot write a root the user does
/// not own, such as the real `/` a missing build dependency merges into under `--root`.
pub(crate) fn check_merge_roots_writable(
    plan: &[query::depgraph::PlannedMerge],
    roots: &portage_resolve::Roots,
    globals: &cli::Cli,
) -> Result<()> {
    if rustix::process::geteuid().is_root()
        || crate::privilege::install_wrap_backend() == Some(crate::privilege::Backend::Sudo)
    {
        return Ok(());
    }
    let host_roots = globals.host_roots();
    let base_roots = globals.sysroot_roots().unwrap_or_else(|| roots.clone());
    let mut blocked: std::collections::BTreeMap<&camino::Utf8Path, Vec<&portage_atom::Cpv>> =
        std::collections::BTreeMap::new();
    for planned in plan {
        let root = entry_roots(planned, roots, &host_roots, &base_roots).merge_root();
        if !can_write(&root.join("var/db/pkg")) {
            blocked.entry(root).or_default().push(&planned.cpv);
        }
    }
    if blocked.is_empty() {
        return Ok(());
    }
    let mut msg = String::new();
    for (root, cpvs) in &blocked {
        msg.push_str(&format!(
            "{} package(s) in this plan merge into {root}, which is not writable:\n",
            cpvs.len()
        ));
        for cpv in cpvs {
            msg.push_str(&format!("    {cpv}\n"));
        }
    }
    msg.push_str("Please install them on the build host first");
    bail!(msg)
}

/// Whether this user can write `path`, or the nearest existing directory it would be created in
pub(crate) fn can_write(path: &camino::Utf8Path) -> bool {
    path.ancestors()
        .find(|dir| dir.as_std_path().exists())
        .is_some_and(|dir| {
            rustix::fs::access(dir.as_std_path(), rustix::fs::Access::WRITE_OK).is_ok()
        })
}

// Which local binpkg index a plan entry's reuse lookup consults: the host's
// own (built with host CHOST/CFLAGS) for a `MergeRoot::Host` entry, the
// target's otherwise. Mirrors [`entry_roots`]'s selection — see
// `run_merge_plan`'s `dual_pkgdir` for why these can genuinely differ under
// `--target`.
fn entry_binpkg_index<'a>(
    planned: &query::depgraph::PlannedMerge,
    target: Option<&'a portage_binpkg::BinpkgIndex>,
    host: Option<&'a portage_binpkg::BinpkgIndex>,
) -> Option<&'a portage_binpkg::BinpkgIndex> {
    if planned.merge_root == query::depgraph::MergeRoot::Host {
        host
    } else {
        target
    }
}

/// Which precomputed [`binpkg::DesiredBuildEnv`] (and its `portage_dirs`) a
/// plan entry's desired build_env_key/CHOST reads from — mirrors
/// [`entry_roots`]'s selection.
fn entry_desired_env<'a>(
    planned: &query::depgraph::PlannedMerge,
    target: (&'a binpkg::DesiredBuildEnv, &'a [std::path::PathBuf]),
    host: (&'a binpkg::DesiredBuildEnv, &'a [std::path::PathBuf]),
) -> (&'a binpkg::DesiredBuildEnv, &'a [std::path::PathBuf]) {
    if planned.merge_root == query::depgraph::MergeRoot::Host {
        host
    } else {
        target
    }
}

/// Build and merge a resolved plan in install order
///
/// **Resume progress:** when [`MergePlanRequest::resume_job`] is `Some`,
/// each successful package creates a marker file under that job id so a
/// later `-r` can drop completed work from the re-resolved plan. Required
/// under `--emptytree` (VDB presence alone isn't a completion marker).
///
/// Markers are independent files, so `--jobs N` never contends on a shared
/// JSON rewrite. Non-emptytree installs also still VDB-skip
/// already-present non-reinstall entries in the merge loop.
///
/// With `-f`/`--fetchonly`, only distfiles (or remote binpkgs under `-g`) are
/// downloaded — no build, no install, no env-update.
pub(crate) async fn run_merge_plan(req: MergePlanRequest<'_>) -> Result<()> {
    let MergePlanRequest {
        plan,
        blockers,
        unmerges,
        roots,
        work_base,
        distdir,
        merge_flags,
        globals,
        extra_path,
        resume_job,
        activity,
    } = req;

    let jobs = merge_flags.jobs.map(|j| j as usize).unwrap_or(1).max(1);
    // With more than one job the interleaved per-phase console output is
    // unreadable, so send it to build.log only (real emerge does the same
    // under `--jobs`: the tee comes off, the one-line banners stay — those are
    // now rendered from the activity bus by `HumanStdoutSink`). `-q` silences
    // the sink too, and `FEATURES=candy`'s bars own the terminal.
    let quiet = globals.quiet() || jobs > 1 || activity.as_ref().is_some_and(|a| a.builds_log_only);
    let buildpkg = merge_flags.buildpkg;
    let buildpkgonly = merge_flags.buildpkgonly;
    // `-F`/`--fetch-all-uri` is fetch-only too (just a different SRC_URI
    // resolution mode inside the fetch phase — see `merge_flags.fetch_all_uri`'s
    // own doc comment); every top-level "did anything actually get merged"
    // gate below treats the two identically.
    let fetchonly = merge_flags.fetches_only();
    let usepkg = merge_flags.usepkg;
    let getbinpkg = merge_flags.getbinpkg;
    let getbinpkgonly = merge_flags.getbinpkgonly;

    let merge_root = roots.merge_root();
    let total = plan.len();

    // A `--target` plan can carry `MergeRoot::Host` entries (an unsatisfied
    // BDEPEND scheduled onto the build host). `roots` here is the
    // `--target`-substituted sysroot; `host_roots()` is where a Host entry
    // actually belongs — the real host `/` for plain `--root` (BDEPEND
    // resolves and installs on the host, full stop), matching
    // `base_roots()` for `--prefix`/`--local`.
    //
    // NOT `base_roots()` directly: that's "the outer EROOT" (where
    // crossdev's own `cross-*` toolchain *bootstrap* packages land via the
    // separate `use_outer_eroot` mechanism) — a different concern from
    // "where does an ordinary package's BDEPEND resolve". Equal to `roots`
    // when `--target` isn't active, so this is a no-op outside cross builds.
    let host_roots = globals.host_roots();
    // Board-root topology only (`--target T --root R`): where a
    // `MergeRoot::Base` entry (`root_closure::base`' toolchain-sysroot DEPEND entry)
    // actually merges. Falls back to `roots` (a no-op) everywhere else,
    // where no plan entry is ever stamped `Base` to begin with.
    let base_roots = globals.sysroot_roots().unwrap_or_else(|| roots.clone());

    // Per-entry PKGDIR: a Host entry's binpkgs live in the *host*'s PKGDIR
    // (built with host CHOST/CFLAGS), a Target entry's in the target's own —
    // distinct whenever the two roots' own PKGDIR resolution disagrees
    // (config-root make.conf, or simply a different merge_root falling to the
    // root-relative default). Outside `--target` (and for `--root`/`--prefix`/
    // `--local` with no distinct host config), `host_roots` resolves to the
    // same PKGDIR as `roots`, so this is a no-op there — deliberately compared
    // by resolved path, not gated on "is --target active", so a plain `--root`
    // whose config-root make.conf
    // sets a different PKGDIR is still handled correctly.
    let target_pkgdir = binpkg::resolve_pkgdir_for_roots(roots).await;
    let host_pkgdir = binpkg::resolve_pkgdir_for_roots(&host_roots).await;
    let plan_has_host_entries = plan
        .iter()
        .any(|p| p.merge_root == query::depgraph::MergeRoot::Host);
    let dual_pkgdir = plan_has_host_entries && host_pkgdir != target_pkgdir;

    // Fail fast: verify PKGDIR is actually writable *before* starting a
    // potentially multi-hour build, rather than discovering it deep into a
    // `--keep-going` run once dozens of packages have already silently died.
    // hit a permission-denied PKGDIR (fixed separately — resolve_pkgdir is now
    // root-aware), and each failure surfaced as an unexplained, silent worker
    // death rather than the single clear error this check now gives instead.
    // Fetch-only never writes PKGDIR (remote binpkg cache is under work_base).
    // When `dual_pkgdir`, a Host entry's producer path (`write_binpkg`,
    // already per-entry) writes into `host_pkgdir` too — check it up front
    // for the same reason.
    if !fetchonly && (buildpkg || buildpkgonly) {
        let flag = if buildpkg {
            "--buildpkg"
        } else {
            "--buildpkgonly"
        };
        check_pkgdir_writable(&target_pkgdir)
            .with_context(|| format!("{flag}: PKGDIR {target_pkgdir} is not writable"))?;
        if dual_pkgdir {
            check_pkgdir_writable(&host_pkgdir)
                .with_context(|| format!("{flag}: host PKGDIR {host_pkgdir} is not writable"))?;
        }
    }

    let usepkgonly = merge_flags.usepkgonly;

    // Implication chain (portage actions.py): -g ⇒ --usepkg, -G ⇒ --getbinpkg +
    // binpkg-only (no source). -K is its own local-only binpkg-only flag. So
    // all of -k/-K/-g/-G enable local reuse; local overrides remote; -K/-G
    // both refuse to fall back to a source build.
    let want_local = usepkg || usepkgonly || getbinpkg || getbinpkgonly;
    let want_remote = getbinpkg || getbinpkgonly;
    let enforce_no_source = usepkgonly || getbinpkgonly;

    // Open the local binpkg index once if any binpkg reuse is in effect.
    let binpkg_index = if want_local {
        match portage_binpkg::BinpkgIndex::open(target_pkgdir.as_std_path()) {
            Ok(idx) => {
                if !idx.is_empty() {
                    tracing::info!(
                        "--usepkg: {} local binary package(s) in {target_pkgdir}",
                        idx.len()
                    );
                }
                Some(idx)
            }
            Err(e) => {
                tracing::warn!("--usepkg index unavailable ({target_pkgdir}): {e:#}");
                None
            }
        }
    } else {
        None
    };

    // A second, host-rooted index for Host plan entries when their PKGDIR
    // genuinely differs from the target's. No fallback to the target index
    // when this fails to open or `want_local` is false: falling back would
    // reintroduce exactly the cross-PKGDIR confusion this separates out (the
    // CHOST/build_env_key gates would usually save us, but Phase 1a was
    // about not relying on "usually") — a Host entry with no host index
    // simply misses and builds/uses the normal source or remote path.
    let host_binpkg_index_owned = if want_local && dual_pkgdir {
        match portage_binpkg::BinpkgIndex::open(host_pkgdir.as_std_path()) {
            Ok(idx) => {
                if !idx.is_empty() {
                    tracing::info!(
                        "--usepkg: {} host binary package(s) in {host_pkgdir}",
                        idx.len()
                    );
                }
                Some(idx)
            }
            Err(e) => {
                tracing::warn!("--usepkg host index unavailable ({host_pkgdir}): {e:#}");
                None
            }
        }
    } else {
        None
    };
    // A Host entry consults its own PKGDIR's index when distinct, else the
    // shared one already opened above (dual_pkgdir false: same PKGDIR, no
    // point opening it twice).
    let host_binpkg_index = if dual_pkgdir {
        host_binpkg_index_owned.as_ref()
    } else {
        binpkg_index.as_ref()
    };

    // Fetch each configured remote binhost's Packages index. `-g`/`-G` only.
    let remote_indices: Vec<portage_binpkg::RemoteBinpkgIndex> = if want_remote {
        let binhosts = binpkg::portage_binhosts(globals).await?;
        if binhosts.is_empty() {
            crate::style::warn_line!(
                "--getbinpkg set but no binhost configured (PORTAGE_BINHOST unset, no binrepos.conf)",
            );
        }
        let mut fetched = Vec::new();
        for repo in &binhosts {
            let base = &repo.sync_uri;
            match portage_distfiles::fetch_index_cached(
                &repo.sync_uri,
                repo.frozen,
                roots.merge_root(),
            )
            .await
            {
                Ok((text, reason)) => {
                    let idx = portage_binpkg::RemoteBinpkgIndex::new(&text, base)
                        .with_verify_signature(repo.verify_signature);
                    tracing::info!("--getbinpkg: {} package(s) on {base} ({reason})", idx.len());
                    fetched.push(idx);
                }
                Err(e) => {
                    tracing::warn!("could not fetch binhost index {base}: {e:#}");
                }
            }
        }
        fetched
    } else {
        Vec::new()
    };

    // Per-plan, not per-entry: each Roots value's make.conf/package.env
    // portage_dirs only depend on `roots`/`host_roots`, both fixed for the
    // whole plan. Computing once here (instead of the old per-entry 5x
    // read_make_conf_var_for_roots calls) also fixes the perf cost of
    // re-parsing the same make.conf file once per plan entry.
    let target_env = binpkg::DesiredBuildEnv::for_roots(roots).await;
    let target_dirs = binpkg::DesiredBuildEnv::portage_dirs(roots);
    let host_env = binpkg::DesiredBuildEnv::for_roots(&host_roots).await;
    let host_dirs = binpkg::DesiredBuildEnv::portage_dirs(&host_roots);

    let run = MergeRun {
        plan,
        unmerges,
        globals,
        roots,
        host_roots: &host_roots,
        base_roots: &base_roots,
        work_base,
        distdir,
        quiet,
        merge_flags,
        extra_path,
        binpkg_index: binpkg_index.as_ref(),
        host_binpkg_index,
        remote_indices: &remote_indices,
        enforce_no_source,
        target_env: &target_env,
        target_dirs: &target_dirs,
        host_env: &host_env,
        host_dirs: &host_dirs,
        resume_job,
        activity,
    };

    let (merged, skipped, failures) = if jobs <= 1 {
        merge_sequential(&run).await
    } else {
        let extended_blockers = extend_blockers_with_unmerges(blockers, plan, unmerges);
        merge_parallel(&run, &extended_blockers, jobs, merge_flags.load_average).await
    };

    // Refresh ${ROOT}/etc/profile.env and the linker cache, as emerge does
    // after merging — only worthwhile if something was actually installed.
    // `-B` / `-f` leave the live root untouched by contract.
    if merged > 0
        && !buildpkgonly
        && !fetchonly
        && let Err(e) = maint::env::env_update(merge_root)
    {
        crate::style::warn_line!("env-update failed: {e:#}");
    }

    // Replay what the elog `echo` module collected, now that every package in
    // the run has been through its phases — portage's `mod_echo.finalize`, and
    // the reason those messages are batched rather than printed inline.
    crate::elog::finalize_echo();

    // On success, stay silent: `HumanStdoutSink` already prints a
    // `>>> Completed (N of M) {cpv} to {ROOT}/` line per merged package
    // (and `>>> Emerging`/`>>> Fetching` for the start), so a trailing
    // `>>> Done — N package(s) merged into …` would just repeat the last
    // banner. Real emerge likewise prints no end-of-run summary on a
    // successful merge. Failures still get a structured report below.
    if failures.is_empty() {
        return Ok(());
    }

    let fail_verb = if fetchonly { "fetch" } else { "merge" };
    // Each failure printed its cause when it happened; like emerge, list them again only
    // when there is more than one to find, or the run carried on past them.
    if failures.len() > 1 || merge_flags.keep_going {
        crate::console::suspend(|| {
            eprintln!("\n>>> {} package(s) failed to {fail_verb}:", failures.len());
            for f in &failures {
                match &f.log {
                    Some(log) => crate::style::ewarn_sub_bullet!("{}, log: {log}", f.cpv),
                    None => crate::style::ewarn_sub_bullet!("{}", f.cpv),
                }
            }
            if merged > 0 || skipped > 0 {
                eprintln!(
                    "    ({merged} ok, {skipped} already installed, {} failed of {total})",
                    failures.len()
                );
            }
        });
    }
    bail!(
        "{} of {total} package(s) failed to {fail_verb}",
        failures.len()
    );
}

/// Act on one plan entry: fetch-only, binpkg merge, or source build
async fn act_on_package(a: PackageAction<'_>) -> anyhow::Result<()> {
    let PackageAction {
        planned,
        merge_root,
        host_roots,
        entry_roots,
        work_base,
        distdir,
        flags,
        extra_path,
        merge_gate,
        reuse,
        activity_pkg,
    } = a;
    let ActionFlags {
        buildpkg,
        buildpkgonly,
        fetchonly,
        fetch_all_uri,
        enforce_no_source,
        quiet,
        self_contained_bootstrap,
        ..
    } = *flags;
    let ebuild_path = planned.ebuild.checkout()?;
    let repo = planned.ebuild.location();

    let BinpkgReuse {
        local: reused,
        remote: remote_match,
    } = reuse;
    let remote_url = remote_match.as_ref().map(|(url, _)| url.clone());

    let root_ctx = ebuild::RootContext {
        config_root: entry_roots.config(),
        sysroot: entry_roots.build_sysroot(),
        eprefix: entry_roots.build_eprefix(),
        broot: Some(host_roots.merge_root()),
        self_contained_bootstrap,
        extra_path,
    };

    if fetchonly || fetch_all_uri {
        // Local binpkg already present → nothing to download.
        if let Some(binpkg_path) = reused {
            tracing::info!(
                "binpkg already present (no fetch needed): {}",
                binpkg_path.display()
            );
            return Ok(());
        }
        // Remote binpkg: download into the run cache, do not merge.
        if let Some(url) = remote_url {
            let path = fetch_remote_binpkg(&url, work_base).await?;
            tracing::info!("Fetched binary package: {url} -> {path}");
            return Ok(());
        }
        if enforce_no_source {
            bail!("no matching binpkg and source builds disabled (-K/--getbinpkgonly)");
        }
        // Source: distfile fetch only.
        return ebuild::build_and_merge(ebuild::BuildAndMerge {
            ebuild_path: &ebuild_path,
            repo,
            cpv: &planned.cpv,
            use_flags: &planned.use_flags,
            work_base,
            root: merge_root,
            distdir,
            quiet,
            roots: root_ctx,
            merge_gate,
            buildpkg: false,
            buildpkgonly: false,
            fetchonly,
            fetch_all_uri,
            activity: activity_pkg.clone(),
        })
        .await;
    }

    if let Some(binpkg_path) = reused {
        tracing::info!("Using binary package: {}", binpkg_path.display());
        let path = camino::Utf8Path::from_path(binpkg_path.as_path())
            .unwrap_or_else(|| camino::Utf8Path::new("/invalid-binpkg-path"));
        return ebuild::merge_binpkg(ebuild::MergeBinpkg {
            binpkg_path: path,
            ebuild_path: &ebuild_path,
            repo,
            cpv: &planned.cpv,
            use_flags: &planned.use_flags,
            work_base,
            root: merge_root,
            quiet,
            roots: root_ctx,
            merge_gate,
            force_verify_signature: false,
            activity: activity_pkg.clone(),
        })
        .await;
    }

    if let Some((url, verify_signature)) = remote_match {
        match fetch_remote_binpkg(&url, work_base).await {
            Ok(path) => {
                tracing::info!("Fetched binary package: {url}");
                ebuild::merge_binpkg(ebuild::MergeBinpkg {
                    binpkg_path: &path,
                    ebuild_path: &ebuild_path,
                    repo,
                    cpv: &planned.cpv,
                    use_flags: &planned.use_flags,
                    work_base,
                    root: merge_root,
                    quiet,
                    roots: root_ctx,
                    merge_gate,
                    force_verify_signature: verify_signature,
                    activity: activity_pkg.clone(),
                })
                .await
            }
            Err(e) if enforce_no_source => Err(e),
            Err(e) => {
                crate::style::warn_line!(
                    "failed to fetch binpkg {url} — {e:#}; building from source"
                );
                ebuild::build_and_merge(ebuild::BuildAndMerge {
                    ebuild_path: &ebuild_path,
                    repo,
                    cpv: &planned.cpv,
                    use_flags: &planned.use_flags,
                    work_base,
                    root: merge_root,
                    distdir,
                    quiet,
                    roots: root_ctx,
                    merge_gate,
                    buildpkg,
                    buildpkgonly,
                    fetchonly: false,
                    fetch_all_uri: false,
                    activity: activity_pkg.clone(),
                })
                .await
            }
        }
    } else if enforce_no_source {
        bail!("no matching binpkg and source builds disabled (-K/--getbinpkgonly)");
    } else {
        ebuild::build_and_merge(ebuild::BuildAndMerge {
            ebuild_path: &ebuild_path,
            repo,
            cpv: &planned.cpv,
            use_flags: &planned.use_flags,
            work_base,
            root: merge_root,
            distdir,
            quiet,
            roots: root_ctx,
            merge_gate,
            buildpkg,
            buildpkgonly,
            fetchonly: false,
            fetch_all_uri: false,
            activity: activity_pkg.clone(),
        })
        .await
    }
}

/// What befell one plan entry once `act_on_package` returned — the inputs the
/// shared post-package bookkeeping needs.
struct PackageOutcome {
    kind: crate::activity::PkgKind,
    pkg_started: f64,
    phases: Vec<crate::activity::PhaseTiming>,
    result: Result<()>,
}

/// Post-package bookkeeping shared by the sequential and parallel loops:
/// emit the `PkgEnd` event, and on success bump `merged`, record resume
/// progress, and refresh the root's `ld.so.cache`; on failure log it and push
/// a [`MergeFailure`]. Returns `false` when the caller should stop starting new
/// work (a failure without `--keep-going`) — the caller owns its own
/// stop message and loop-exit mechanics.
fn record_package_outcome(
    run: &MergeRun<'_>,
    flags: &ActionFlags,
    planned: &query::depgraph::PlannedMerge,
    merge_root: &camino::Utf8Path,
    outcome: PackageOutcome,
    merged: &mut usize,
    failures: &mut Vec<MergeFailure>,
) -> bool {
    let PackageOutcome {
        kind,
        pkg_started,
        phases,
        result,
    } = outcome;
    match result {
        Ok(()) => {
            *merged += 1;
            emit_pkg_end(&run.activity, planned, kind, pkg_started, None, phases);
            // A split package's first build leaves its rebuild due, which `-r` must still run.
            let mark = if planned.rebuilt_later {
                crate::maint::resume::mark_pending_rebuild
            } else {
                crate::maint::resume::mark_completed
            };
            if let Some(job) = run.resume_job
                && let Err(e) = mark(
                    job.root,
                    job.job_id,
                    planned.merge_root,
                    &planned.cpv.to_string(),
                )
            {
                crate::style::warn_line!("could not update resume progress: {e:#}");
            }
            // Refresh this root's `ld.so.cache` immediately, not just once at
            // the very end of the whole batch (the caller's own `env_update`
            // after the loop returns) — a later package in this same batch may
            // need to dynamically load a library this one just installed (found
            // live: `pkgconf` merging mid-`stages --stage1` left a stale cache,
            // so the very next package's `configure` couldn't load the freshly
            // installed `libpkgconf.so`). `-B`/`-f` installed nothing to refresh.
            if !flags.buildpkgonly
                && !flags.fetchonly
                && !flags.fetch_all_uri
                && let Err(e) = maint::env::env_update(merge_root)
            {
                crate::style::warn_line!("env-update failed: {e:#}");
            }
            true
        }
        Err(e) => {
            let fail_verb = if flags.fetches_only() {
                "fetch"
            } else {
                "emerge"
            };
            // One line per context layer (see its own doc comment) instead
            // of `{e:#}` squashing "build log: …: phase X failed: shell
            // error: …: die: edo: command failed: <huge command>" onto one
            // unreadable line — reused for every rendering of this failure
            // below (console, activity event, end-of-run summary).
            let rendered = crate::style::render_error_chain(&e);
            let log = build_failure(&e).1.cloned();
            let excerpt = log
                .as_deref()
                .map(|l| failure_log_excerpt(l, flags.quiet, run.globals))
                .unwrap_or_default();
            crate::style::print_failure_report(
                &excerpt,
                format_args!(">>> Failed to {fail_verb} {} — ", planned.cpv),
                &rendered,
            );
            emit_pkg_end(
                &run.activity,
                planned,
                kind,
                pkg_started,
                Some((&rendered, &e)),
                phases,
            );
            failures.push(MergeFailure {
                cpv: planned.cpv.to_string(),
                log,
            });
            flags.keep_going
        }
    }
}

/// Plan indices of every one of `unmerge`'s owners, matched by cpv — `None`
/// if any owner isn't present in `plan` (owners always come from the same
/// solve's `proposed` set that produced `plan` in practice, but a caller
/// must not assume it, and should fall back to the coarse
/// before/after-the-whole-plan batch instead).
fn owner_plan_indices(
    unmerge: &portage_resolve::conflicts::PlannedUnmerge,
    plan: &[query::depgraph::PlannedMerge],
) -> Option<Vec<usize>> {
    unmerge
        .owners
        .iter()
        .map(|owner| plan.iter().position(|p| &p.cpv == owner))
        .collect()
}

/// Split `unmerges` into those whose every owner is locatable in `plan`
/// (schedulable at a real position, see [`splice_points`]/
/// [`extend_blockers_with_unmerges`]) and those that aren't (the caller runs
/// these through the old before/after-the-whole-plan batch instead).
pub(crate) fn partition_positioned_unmerges(
    plan: &[query::depgraph::PlannedMerge],
    unmerges: &[portage_resolve::conflicts::PlannedUnmerge],
) -> (
    Vec<portage_resolve::conflicts::PlannedUnmerge>,
    Vec<portage_resolve::conflicts::PlannedUnmerge>,
) {
    unmerges
        .iter()
        .cloned()
        .partition(|u| owner_plan_indices(u, plan).is_some())
}

/// Index -> unmerges due at that splice point (see [`splice_points`]).
type SplicePoints<'a> = BTreeMap<usize, Vec<&'a portage_resolve::conflicts::PlannedUnmerge>>;

/// Where to run each already-positioned unmerge in [`merge_sequential`]'s own
/// array walk: a strong (`!!`) victim right before its *earliest* owner's
/// index, a weak (`!`) victim right after its *latest* owner's index — real
/// PMS 8.3.2 scheduling relative to the specific blocking merge, not the
/// whole plan.
fn splice_points<'a>(
    plan: &[query::depgraph::PlannedMerge],
    unmerges: &'a [portage_resolve::conflicts::PlannedUnmerge],
) -> (SplicePoints<'a>, SplicePoints<'a>) {
    let mut before: BTreeMap<usize, Vec<&portage_resolve::conflicts::PlannedUnmerge>> =
        BTreeMap::new();
    let mut after: BTreeMap<usize, Vec<&portage_resolve::conflicts::PlannedUnmerge>> =
        BTreeMap::new();
    for u in unmerges {
        let Some(idxs) = owner_plan_indices(u, plan) else {
            continue;
        };
        match u.order {
            portage_resolve::conflicts::UnmergeOrder::BeforeBlocker => {
                let Some(&pos) = idxs.iter().min() else {
                    continue;
                };
                before.entry(pos).or_default().push(u);
            }
            portage_resolve::conflicts::UnmergeOrder::AfterBlocker => {
                let Some(&pos) = idxs.iter().max() else {
                    continue;
                };
                after.entry(pos).or_default().push(u);
            }
        }
    }
    (before, after)
}

/// Extend the `--jobs N` [`Scheduler`]'s node space by one node per unmerge
/// (indices `plan.len()..`), with real precedence edges — packages can
/// finish out of array order under `--jobs`, so [`splice_points`]'s
/// position-only approach isn't safe here. A strong victim's node blocks its
/// owner(s); a weak victim's node is blocked on its owner(s).
/// `merge_parallel` dispatches node indices `>= plan.len()` to an unmerge.
fn extend_blockers_with_unmerges(
    blockers: &[Vec<usize>],
    plan: &[query::depgraph::PlannedMerge],
    unmerges: &[portage_resolve::conflicts::PlannedUnmerge],
) -> Vec<Vec<usize>> {
    let mut out = blockers.to_vec();
    out.resize(plan.len() + unmerges.len(), Vec::new());
    for (k, u) in unmerges.iter().enumerate() {
        let node = plan.len() + k;
        let Some(idxs) = owner_plan_indices(u, plan) else {
            continue;
        };
        match u.order {
            portage_resolve::conflicts::UnmergeOrder::BeforeBlocker => {
                for owner_idx in idxs {
                    if !out[owner_idx].contains(&node) {
                        out[owner_idx].push(node);
                    }
                }
            }
            portage_resolve::conflicts::UnmergeOrder::AfterBlocker => {
                out[node] = idxs;
            }
        }
    }
    out
}

/// Run the unmerges scheduled at one splice point, recording any failure as a
/// [`MergeFailure`] the same way a package failure is reported. Returns
/// `true` if the loop should keep going — only ever `false` for a **strong**
/// blocker's unmerge (see the call site's doc comment for why that one can't
/// be deferred).
async fn run_due_unmerges(
    cli: &cli::Cli,
    roots: &portage_resolve::Roots,
    work_base: &camino::Utf8Path,
    due: &[&portage_resolve::conflicts::PlannedUnmerge],
    failures: &mut Vec<MergeFailure>,
    merge_gate: &ebuild::MergeGate,
) -> bool {
    let mut keep_going = true;
    // Scheduled unmerges mutate the same VDB, so they must invalidate the batch snapshot.
    for u in due {
        let result = merge_gate
            .with_invalidation(work_base, || {
                crate::emerge::unmerge_blocker_victim(cli, roots, &u.cpv)
            })
            .await;
        if let Err(e) = result {
            let rendered = crate::style::render_error_chain(&e);
            crate::style::print_failure_banner(
                format_args!(">>> Failed to unmerge {} — ", u.cpv),
                &rendered,
            );
            failures.push(MergeFailure {
                cpv: u.cpv.to_string(),
                log: None,
            });
            if u.order == portage_resolve::conflicts::UnmergeOrder::BeforeBlocker {
                keep_going = false;
            }
        }
    }
    keep_going
}

// A full ownership index costs more than several streaming scans; short plans keep the one-shot path.
const MIN_INDEXED_MERGES: usize = 16;

/// Sequential build+merge in install order (the `--jobs 1` / default path)
/// Returns `(merged, skipped, failures)`.
async fn merge_sequential(run: &MergeRun<'_>) -> (usize, usize, Vec<MergeFailure>) {
    let flags = run.action_flags();
    let total = run.plan.len();
    let merge_gate = if run.plan.len() >= MIN_INDEXED_MERGES {
        ebuild::MergeGate::new()
    } else {
        ebuild::MergeGate::without_index()
    };
    let mut merged = 0usize;
    let mut skipped = 0usize;
    let mut failures: Vec<MergeFailure> = Vec::new();
    let (before_unmerges, after_unmerges) = splice_points(run.plan, run.unmerges);

    for (i, planned) in run.plan.iter().enumerate() {
        // An interrupt stops the plan between packages; whatever is mid-merge
        // when it arrives still finishes (see `crate::interrupt`).
        if crate::interrupt::requested() {
            break;
        }
        if let Some(due) = before_unmerges.get(&i)
            && !run_due_unmerges(
                run.globals,
                run.roots,
                run.work_base,
                due,
                &mut failures,
                &merge_gate,
            )
            .await
        {
            // A strong (`!!`) victim failed to unmerge: it must be gone
            // before its owner can merge at all, so this cannot be deferred
            // — matches the old before-the-whole-plan `?`-abort.
            crate::style::error_line!("stopping: a required blocker unmerge failed");
            break;
        }
        let entry_roots = entry_roots(planned, run.roots, run.host_roots, run.base_roots);
        let merge_root = entry_roots.merge_root();
        let entry_index = entry_binpkg_index(planned, run.binpkg_index, run.host_binpkg_index);

        // VDB-presence skip for non-emptytree non-reinstall entries (an
        // interrupted ordinary install/upgrade). `--emptytree` must not use
        // this path — the tree starts installed — resume completion is
        // tracked via `maint::resume` and filtered out of the plan before
        // we get here. Intentional reinstalls (explicit target / USE rebuild)
        // always build.
        // Under `-f`, still skip fully-installed packages that are not being
        // reinstalled — their distfiles are not needed for this plan step.
        let pkg_vdb = merge_root.join("var/db/pkg").join(planned.cpv.to_string());
        if !flags.emptytree && !planned.reinstall && pkg_vdb.exists() {
            // Skips are silent during the merge (counted in the end summary);
            // the `HumanStdoutSink` only renders packages that actually start.
            skipped += 1;
            continue;
        }

        let reuse = if run.has_binpkg_candidates() {
            // Per-entry desired build_env_key (S6: package.env-aware) and CHOST
            // — proper binpkg reuse across cross-compilation and multi-arch
            // scenarios, host vs target selected the same way entry_roots is.
            let (desired_env, desired_dirs) = entry_desired_env(
                planned,
                (run.target_env, run.target_dirs),
                (run.host_env, run.host_dirs),
            );
            let desired_build_env_key = desired_env.key_for(desired_dirs, &planned.cpv).await;
            find_binpkg_reuse(
                planned,
                entry_index,
                run.remote_indices,
                &desired_env.chost,
                &desired_build_env_key,
            )
        } else {
            BinpkgReuse {
                local: None,
                remote: None,
            }
        };

        // `>>> Emerging (N of M)` is rendered by `HumanStdoutSink` from the
        // `PkgStart` event emitted below — no ad-hoc print here.
        let kind = reuse.kind(&flags);
        let pkg_started = emit_pkg_start(
            &run.activity,
            planned,
            ((i + 1) as u32, total as u32),
            kind,
            run.work_base,
            merge_root,
        );
        let activity_pkg = activity_pkg_ctx(&run.activity, planned);
        let result = act_on_package(PackageAction {
            planned,
            merge_root,
            host_roots: run.host_roots,
            entry_roots,
            work_base: run.work_base,
            distdir: run.distdir,
            flags: &flags,
            extra_path: run.extra_path,
            merge_gate: Some(&merge_gate),
            reuse,
            activity_pkg: activity_pkg.clone(),
        })
        .instrument(tracing::info_span!("pkg", cpv = %planned.cpv))
        .await;
        let succeeded = result.is_ok();
        let phases = activity_pkg
            .as_ref()
            .map(|a| a.phases_done())
            .unwrap_or_default();
        let keep_going = record_package_outcome(
            run,
            &flags,
            planned,
            merge_root,
            PackageOutcome {
                kind,
                pkg_started,
                phases,
                result,
            },
            &mut merged,
            &mut failures,
        );
        // A weak (`!`) victim is only safe to remove once its owner actually
        // merged — matches the old `done`-filtered after-the-whole-plan
        // batch, just checked per-owner instead of once at the very end.
        if succeeded && let Some(due) = after_unmerges.get(&i) {
            run_due_unmerges(
                run.globals,
                run.roots,
                run.work_base,
                due,
                &mut failures,
                &merge_gate,
            )
            .await;
        }
        if !keep_going {
            crate::style::error_line!("stopping (pass --keep-going to continue past failures)");
            break;
        }
    }
    if let Err(e) = merge_gate.finish(run.work_base).await {
        crate::style::print_failure_banner(
            format_args!(">>> preserve-libs failed — "),
            &crate::style::render_error_chain(&e),
        );
        failures.push(MergeFailure {
            cpv: "(preserve-libs)".to_string(),
            log: None,
        });
    }
    (merged, skipped, failures)
}

/// Download a remote binpkg from `url` into a per-run cache under `work_base`, returning
/// the local path
///
/// Cached per filename so a retry doesn't re-download.
async fn fetch_remote_binpkg(
    url: &str,
    work_base: &camino::Utf8Path,
) -> Result<camino::Utf8PathBuf> {
    let cache_dir = work_base.join("binpkg-cache");
    tokio::fs::create_dir_all(cache_dir.as_std_path())
        .await
        .with_context(|| format!("creating {cache_dir}"))?;
    // Filename: the last path segment of the URL (e.g. foo-1.0-1.gpkg.tar).
    let name = url.rsplit('/').next().unwrap_or("binpkg.gpkg.tar");
    let dest = cache_dir.join(name);
    if !dest.exists() {
        portage_distfiles::fetch_binpkg(url, dest.as_std_path())
            .await
            .with_context(|| format!("downloading {url}"))?;
    }
    Ok(dest)
}

/// Tracks which plan entries are ready to build given the build-dep `blockers`
/// (each entry's in-plan predecessors). A node is ready once all its blockers
/// have `complete`d; this is the topological bookkeeping behind `--jobs`,
/// independent of how many run at once or in what real-time order they finish.
struct Scheduler {
    /// Remaining un-completed blockers per node
    outstanding: Vec<usize>,
    /// Reverse adjacency: `dependents[j]` are nodes blocked on `j`
    dependents: Vec<Vec<usize>>,
    /// Nodes with no outstanding blockers, awaiting a build slot
    ready: VecDeque<usize>,
}

impl Scheduler {
    fn new(blockers: &[Vec<usize>]) -> Self {
        let outstanding: Vec<usize> = blockers.iter().map(Vec::len).collect();
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); blockers.len()];
        for (i, bs) in blockers.iter().enumerate() {
            for &j in bs {
                dependents[j].push(i);
            }
        }
        let ready = (0..blockers.len())
            .filter(|&i| outstanding[i] == 0)
            .collect();
        Scheduler {
            outstanding,
            dependents,
            ready,
        }
    }

    /// Pop the next ready node for which `path_free` is true (e.g. workdir not held by an
    /// inflight merge)
    ///
    /// Blocked nodes stay queued in order.
    fn next_ready_free(&mut self, mut path_free: impl FnMut(usize) -> bool) -> Option<usize> {
        let n = self.ready.len();
        for _ in 0..n {
            let i = self.ready.pop_front()?;
            if path_free(i) {
                return Some(i);
            }
            self.ready.push_back(i);
        }
        None
    }

    /// Mark node `i` finished (built or skipped), unblocking its dependents
    fn complete(&mut self, i: usize) {
        for d in std::mem::take(&mut self.dependents[i]) {
            self.outstanding[d] -= 1;
            if self.outstanding[d] == 0 {
                self.ready.push_back(d);
            }
        }
    }
}

/// What one `--jobs N` scheduler node turned out to be, once its future
/// resolves — a real package merge, or a blocker-triggered unmerge node
/// (index `>= plan.len()`, see [`extend_blockers_with_unmerges`]).
enum FinishedNode {
    Merge {
        work_key: String,
        kind: crate::activity::PkgKind,
        pkg_started: f64,
        phases: Vec<crate::activity::PhaseTiming>,
    },
    Unmerge {
        cpv: portage_atom::Cpv,
    },
}

/// One scheduler node's future, boxed: a merge and an unmerge node are
/// different concrete future types, so [`FuturesUnordered`] needs them
/// erased to run side by side.
type NodeFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = (usize, Result<()>, FinishedNode)> + 'a>>;

/// Parallel build+merge for `--jobs N > 1`
///
/// Up to `jobs` packages *build* concurrently; each only starts once its in-plan build
/// dependencies (`blockers`) have completed, so build order is respected. The compile
/// phases run in parallel, while the merge critical section is serialised by a shared async
/// lock — so the live root, VDB counter, and world/profile files are only mutated by one
/// package at a time.
///
/// Returns `(merged, skipped, failures)`.
///
/// `--load-average LOAD` (Portage `PollScheduler._can_add_job`): once at least
/// one job is running, further starts wait until the 1-minute load average
/// drops below `LOAD`. The first concurrent job is always allowed.
///
/// Concurrency is single-threaded (`FuturesUnordered`, not spawned tasks): the
/// `EbuildShell` need not be `Send`, and parallelism still comes from the
/// concurrently-running build subprocesses.
async fn merge_parallel(
    run: &MergeRun<'_>,
    blockers: &[Vec<usize>],
    jobs: usize,
    load_average: Option<f64>,
) -> (usize, usize, Vec<MergeFailure>) {
    let flags = run.action_flags();
    let total = run.plan.len();
    let merge_gate = if run.plan.len() >= MIN_INDEXED_MERGES {
        ebuild::MergeGate::new()
    } else {
        ebuild::MergeGate::without_index()
    };

    let mut sched = Scheduler::new(blockers);
    let mut merged = 0usize;
    let mut skipped = 0usize;
    let mut failures: Vec<MergeFailure> = Vec::new();
    let mut started = 0usize;
    let mut stop_new = false;
    let mut inflight: FuturesUnordered<NodeFuture<'_>> = FuturesUnordered::new();
    // Portage `_prevent_builddir_collisions`: never run two merges that share
    // a workdir path concurrently. Per-root builddirs make dual-ROOT same-CPV
    // keys distinct; this still guards true path collisions (and same-key
    // duplicates).
    let mut inflight_workdirs: std::collections::HashSet<String> = std::collections::HashSet::new();

    loop {
        while !stop_new && !crate::interrupt::requested() && inflight.len() < jobs {
            // Load throttle before pulling a ready package, so a high-load
            // machine does not even dequeue work that cannot start yet.
            if !crate::activity::can_start_under_load(load_average, inflight.len()) {
                break;
            }
            let Some(i) = sched.next_ready_free(|j| {
                // An unmerge node (see `extend_blockers_with_unmerges`) has
                // no build workdir to collide on.
                let Some(planned) = run.plan.get(j) else {
                    return true;
                };
                let mr =
                    entry_roots(planned, run.roots, run.host_roots, run.base_roots).merge_root();
                let key = ebuild::package_work_dir(
                    run.work_base,
                    mr,
                    planned.cpv.cpn.category.as_str(),
                    &format!("{}-{}", planned.cpv.cpn.package, planned.cpv.version),
                )
                .to_string();
                !inflight_workdirs.contains(&key)
            }) else {
                break;
            };
            if i >= run.plan.len() {
                let u = &run.unmerges[i - run.plan.len()];
                let cpv = u.cpv.clone();
                let (cli, roots) = (run.globals, run.roots);
                let gate = &merge_gate;
                let unmerge_span = tracing::info_span!("unmerge", cpv = %cpv);
                inflight.push(Box::pin(
                    async move {
                        let res = gate
                            .with_invalidation(run.work_base, || {
                                crate::emerge::unmerge_blocker_victim(cli, roots, &cpv)
                            })
                            .await;
                        (i, res, FinishedNode::Unmerge { cpv })
                    }
                    .instrument(unmerge_span),
                ));
                continue;
            }
            let planned = &run.plan[i];
            let entry_roots = entry_roots(planned, run.roots, run.host_roots, run.base_roots);
            let merge_root = entry_roots.merge_root();
            let work_key = ebuild::package_work_dir(
                run.work_base,
                merge_root,
                planned.cpv.cpn.category.as_str(),
                &format!("{}-{}", planned.cpv.cpn.package, planned.cpv.version),
            )
            .to_string();
            inflight_workdirs.insert(work_key.clone());
            let entry_index = entry_binpkg_index(planned, run.binpkg_index, run.host_binpkg_index);

            if !flags.emptytree
                && !planned.reinstall
                && merge_root
                    .join("var/db/pkg")
                    .join(planned.cpv.to_string())
                    .exists()
            {
                // Skips are silent (counted in the end summary); the
                // `HumanStdoutSink` renders only packages that actually start.
                skipped += 1;
                inflight_workdirs.remove(&work_key);
                sched.complete(i);
                continue;
            }

            let reuse = if run.has_binpkg_candidates() {
                // Per-entry desired build_env_key (S6: package.env-aware) and
                // CHOST — see the matching comment in `merge_sequential`.
                let (desired_env, desired_dirs) = entry_desired_env(
                    planned,
                    (run.target_env, run.target_dirs),
                    (run.host_env, run.host_dirs),
                );
                let desired_build_env_key = desired_env.key_for(desired_dirs, &planned.cpv).await;
                find_binpkg_reuse(
                    planned,
                    entry_index,
                    run.remote_indices,
                    &desired_env.chost,
                    &desired_build_env_key,
                )
            } else {
                BinpkgReuse {
                    local: None,
                    remote: None,
                }
            };
            started += 1;
            // `>>> Emerging (N of M)` is rendered by `HumanStdoutSink` from the
            // `PkgStart` event emitted below — no ad-hoc print here.
            let kind = reuse.kind(&flags);
            let pkg_started = emit_pkg_start(
                &run.activity,
                planned,
                (started as u32, total as u32),
                kind,
                run.work_base,
                merge_root,
            );
            let gate = &merge_gate;
            let entry_roots_clone = entry_roots.clone();
            let flags_ref = &flags;
            let activity_pkg = activity_pkg_ctx(&run.activity, planned);
            let pkg_span = tracing::info_span!("pkg", cpv = %planned.cpv);
            inflight.push(Box::pin(
                async move {
                    let res = act_on_package(PackageAction {
                        planned,
                        merge_root,
                        host_roots: run.host_roots,
                        entry_roots: &entry_roots_clone,
                        work_base: run.work_base,
                        distdir: run.distdir,
                        flags: flags_ref,
                        extra_path: run.extra_path,
                        merge_gate: Some(gate),
                        reuse,
                        activity_pkg: activity_pkg.clone(),
                    })
                    .await;
                    let phases = activity_pkg
                        .as_ref()
                        .map(|a| a.phases_done())
                        .unwrap_or_default();
                    (
                        i,
                        res,
                        FinishedNode::Merge {
                            work_key,
                            kind,
                            pkg_started,
                            phases,
                        },
                    )
                }
                .instrument(pkg_span),
            ));
        }

        let Some((i, res, finish)) = inflight.next().await else {
            break;
        };
        // On success the entry's dependents are unblocked; on failure they stay
        // blocked (their count never reaches 0), so a package whose build dep
        // — or, for an unmerge node's owner, a required blocker removal —
        // failed is never started.
        if res.is_ok() {
            sched.complete(i);
        }
        match finish {
            FinishedNode::Merge {
                work_key,
                kind,
                pkg_started,
                phases,
            } => {
                inflight_workdirs.remove(&work_key);
                let planned = &run.plan[i];
                let merge_root =
                    entry_roots(planned, run.roots, run.host_roots, run.base_roots).merge_root();
                let keep_going = record_package_outcome(
                    run,
                    &flags,
                    planned,
                    merge_root,
                    PackageOutcome {
                        kind,
                        pkg_started,
                        phases,
                        result: res,
                    },
                    &mut merged,
                    &mut failures,
                );
                if !keep_going && !stop_new {
                    stop_new = true;
                    crate::style::error_line!(
                        "stopping new builds (pass --keep-going to continue past failures)"
                    );
                }
            }
            // A failed strong (`!!`) unmerge stalls only its own owner(s) —
            // `sched.complete` above was skipped, so they (and anything
            // depending on them) simply never become ready; unrelated
            // branches keep running. A failed weak (`!`) unmerge has no
            // dependents to stall (its owner already merged). Either way the
            // failure is recorded so the run still ends non-zero.
            FinishedNode::Unmerge { cpv } => {
                if let Err(e) = res {
                    let rendered = crate::style::render_error_chain(&e);
                    crate::style::print_failure_banner(
                        format_args!(">>> Failed to unmerge {cpv} — "),
                        &rendered,
                    );
                    failures.push(MergeFailure {
                        cpv: cpv.to_string(),
                        log: None,
                    });
                }
            }
        }
    }
    if let Err(e) = merge_gate.finish(run.work_base).await {
        crate::style::print_failure_banner(
            format_args!(">>> preserve-libs failed — "),
            &crate::style::render_error_chain(&e),
        );
        failures.push(MergeFailure {
            cpv: "(preserve-libs)".to_string(),
            log: None,
        });
    }
    (merged, skipped, failures)
}

#[cfg(test)]
mod build_failure_tests {
    use super::*;

    #[test]
    fn a_failure_shows_the_log_only_when_the_terminal_did_not() {
        let dir = tempfile::tempdir().unwrap();
        let log = camino::Utf8Path::from_path(dir.path())
            .unwrap()
            .join("build.log");
        let mut text: Vec<u8> = (1..=29)
            .flat_map(|i| format!("line {i}\n").into_bytes())
            .collect();
        text.extend_from_slice(b"line \xff30\n");
        std::fs::write(&log, text).unwrap();
        let cli = |extra: &[&str]| {
            let mut argv = vec!["em", "-1"];
            argv.extend_from_slice(extra);
            argv.push("app-misc/boom");
            crate::cli::parse_cli(&argv)
        };

        let tail = failure_log_excerpt(&log, true, &cli(&[]));
        assert_eq!(tail.len(), FAILURE_LOG_TAIL);
        assert_eq!(tail.last().map(String::as_str), Some("line \u{fffd}30"));
        assert_eq!(failure_log_excerpt(&log, true, &cli(&["-v"])).len(), 30);
        assert!(failure_log_excerpt(&log, true, &cli(&["-q"])).is_empty());
        assert!(failure_log_excerpt(&log, false, &cli(&[])).is_empty());
    }

    #[test]
    fn a_source_build_error_yields_its_phase_and_log() {
        let log = camino::Utf8PathBuf::from("/var/tmp/portage/cat/pkg-1/build.log");
        let e = Err::<(), _>(anyhow::anyhow!("die: deliberate failure"))
            .context(crate::ebuild::PhaseFailed("compile".into()))
            .context(crate::ebuild::BuildLog(log.clone()))
            .unwrap_err();
        assert_eq!(build_failure(&e), (Some("compile"), Some(&log)));
        assert_eq!(
            build_failure(&anyhow::anyhow!("fetch failed")),
            (None, None)
        );
    }
}

#[cfg(test)]
mod entry_roots_tests {
    use super::*;
    use query::depgraph::{MergeRoot, PlannedMerge};

    fn planned(merge_root: MergeRoot) -> Result<PlannedMerge> {
        Ok(PlannedMerge {
            merge_root,
            cpv: portage_atom::Cpv::parse("dev-python/jinja2-3.1.6")?,
            slot: None,
            ebuild: portage_repo::tree::EbuildFile::on_disk(camino::Utf8Path::new("")),
            use_flags: Vec::new(),
            depend: Vec::new(),
            bdepend: Vec::new(),
            reinstall: false,
            rebuilt_later: false,
        })
    }

    #[test]
    fn host_entry_installs_into_outer_eroot_not_the_cross_sysroot() -> Result<()> {
        let roots =
            portage_resolve::Roots::for_test("/var/tmp/cross-stage1/usr/riscv64-unknown-linux-gnu");
        let host_roots = portage_resolve::Roots::for_test("/var/tmp/cross-stage1");
        let p = planned(MergeRoot::Host)?;
        assert_eq!(
            entry_roots(&p, &roots, &host_roots, &roots)
                .merge_root()
                .as_str(),
            "/var/tmp/cross-stage1"
        );
        Ok(())
    }

    #[test]
    fn target_entry_uses_the_plans_own_root() -> Result<()> {
        let roots =
            portage_resolve::Roots::for_test("/var/tmp/cross-stage1/usr/riscv64-unknown-linux-gnu");
        let host_roots = portage_resolve::Roots::for_test("/var/tmp/cross-stage1");
        let p = planned(MergeRoot::Target)?;
        assert_eq!(
            entry_roots(&p, &roots, &host_roots, &roots)
                .merge_root()
                .as_str(),
            "/var/tmp/cross-stage1/usr/riscv64-unknown-linux-gnu"
        );
        Ok(())
    }

    /// The board-root topology (`--target T --root R`): a `MergeRoot::Base`
    /// entry (`root_closure::base`' DEPEND entry) must merge into the toolchain
    /// sysroot (`base_roots`), not the board root (`roots`) — the exact bug
    /// that let the sysroot `ncurses` copy silently collide with the board
    /// root's own copy and get skipped as "already installed".
    #[test]
    fn base_entry_installs_into_the_toolchain_sysroot_not_the_board_root() -> Result<()> {
        let roots = portage_resolve::Roots::for_test("/board-fresh-check");
        let host_roots = portage_resolve::Roots::for_test("/");
        let base_roots = portage_resolve::Roots::for_test("/usr/i586-pc-linux-gnu");
        let p = planned(MergeRoot::Base)?;
        assert_eq!(
            entry_roots(&p, &roots, &host_roots, &base_roots)
                .merge_root()
                .as_str(),
            "/usr/i586-pc-linux-gnu"
        );
        Ok(())
    }

    /// `--prefix`: an unsatisfied `MergeRoot::Host` entry must merge into
    /// the prefix, not the real host — an unprivileged overlay can't write
    /// `/`. `host_roots` here is `Cli::host_roots()`'s output for `--prefix`,
    /// which now resolves to the prefix (`outer_roots()`), not the host.
    #[test]
    fn host_entry_installs_into_the_prefix_under_overlay_not_the_host() -> Result<()> {
        let roots = portage_resolve::Roots::for_test("/opt/p");
        let host_roots = portage_resolve::Roots::for_test_overlay("/", "/opt/p");
        let p = planned(MergeRoot::Host)?;
        assert_eq!(
            entry_roots(&p, &roots, &host_roots, &roots)
                .merge_root()
                .as_str(),
            "/opt/p",
            "an unsatisfied Host-routed entry must merge into the prefix, not the real host"
        );
        Ok(())
    }

    /// Seed `dir/Packages` with a single-entry index so `BinpkgIndex::open`
    /// (the only public constructor) can load it in tests.
    fn seed_index(dir: &std::path::Path) {
        std::fs::write(
            dir.join("Packages"),
            "CPV: dev-python/jinja2-3.1.6\nIUSE:\nPATH: dev-python/jinja2-3.1.6-1.gpkg.tar\nUSE:\n",
        )
        .unwrap();
    }

    /// A Host entry's reuse lookup must hit the *host* PKGDIR's index, a
    /// Target entry's the target's — even when both indices contain the same
    /// cpv (S1/S4: distinct boards/roots, not distinct package sets).
    #[test]
    fn host_entry_uses_host_index_target_entry_uses_target_index() -> Result<()> {
        let host_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        seed_index(host_dir.path());
        seed_index(target_dir.path());
        let host_idx = portage_binpkg::BinpkgIndex::open(host_dir.path()).unwrap();
        let target_idx = portage_binpkg::BinpkgIndex::open(target_dir.path()).unwrap();

        let host_entry = planned(MergeRoot::Host)?;
        let target_entry = planned(MergeRoot::Target)?;

        let picked = entry_binpkg_index(&host_entry, Some(&target_idx), Some(&host_idx)).unwrap();
        assert_eq!(
            picked
                .find_reusable("dev-python/jinja2-3.1.6", &[], "", "")
                .unwrap(),
            host_dir.path().join("dev-python/jinja2-3.1.6-1.gpkg.tar")
        );

        let picked = entry_binpkg_index(&target_entry, Some(&target_idx), Some(&host_idx)).unwrap();
        assert_eq!(
            picked
                .find_reusable("dev-python/jinja2-3.1.6", &[], "", "")
                .unwrap(),
            target_dir.path().join("dev-python/jinja2-3.1.6-1.gpkg.tar")
        );
        Ok(())
    }

    /// When the host index is unavailable (`dual_pkgdir` but it failed to
    /// open, or `want_local` off), a Host entry must get `None` — never
    /// silently fall back to the target index. Falling back would
    /// reintroduce exactly the cross-PKGDIR confusion Phase 1b removes.
    #[test]
    fn host_entry_gets_none_not_target_fallback_when_host_index_missing() -> Result<()> {
        let target_dir = tempfile::tempdir().unwrap();
        seed_index(target_dir.path());
        let target_idx = portage_binpkg::BinpkgIndex::open(target_dir.path()).unwrap();
        let host_entry = planned(MergeRoot::Host)?;
        assert!(entry_binpkg_index(&host_entry, Some(&target_idx), None).is_none());
        Ok(())
    }

    #[test]
    fn binpkg_reuse_decision_is_shared_with_action_kind() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        seed_index(dir.path());
        let local = portage_binpkg::BinpkgIndex::open(dir.path()).unwrap();
        let remote = portage_binpkg::RemoteBinpkgIndex::new(
            "VERSION: 0\n\nCPV: dev-python/jinja2-3.1.6\nPATH: remote.gpkg.tar\nUSE:\n",
            "https://binhost.example/",
        );
        let p = planned(MergeRoot::Target)?;
        let flags = ActionFlags {
            keep_going: false,
            emptytree: false,
            buildpkg: false,
            buildpkgonly: false,
            fetchonly: false,
            fetch_all_uri: false,
            enforce_no_source: false,
            quiet: false,
            self_contained_bootstrap: false,
        };

        let reuse = find_binpkg_reuse(&p, Some(&local), &[remote], "", "");
        assert!(reuse.local.is_some());
        assert!(reuse.remote.is_none(), "local reuse must retain precedence");
        assert_eq!(reuse.kind(&flags), crate::activity::PkgKind::Binpkg);

        let fetch_flags = ActionFlags {
            fetchonly: true,
            ..flags
        };
        assert_eq!(
            reuse.kind(&fetch_flags),
            crate::activity::PkgKind::FetchOnly
        );
        Ok(())
    }

    #[test]
    #[ignore = "explicit performance benchmark"]
    fn benchmark_binpkg_key_and_reuse_lookup() -> Result<()> {
        use std::hint::black_box;
        use std::time::Instant;

        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8PathBuf::try_from(tmp.path().to_owned())?;
        let etc = root.join("etc/portage");
        std::fs::create_dir_all(etc.join("env"))?;
        std::fs::write(
            etc.join("make.conf"),
            "CFLAGS='-O2'\nCHOST='x86_64-pc-linux-gnu'\n",
        )?;
        std::fs::write(
            etc.join("package.env"),
            "dev-python/jinja2-3.1.6 jinja.env\n",
        )?;
        std::fs::write(etc.join("env/jinja.env"), "CFLAGS=\"${CFLAGS} -pipe\"\n")?;
        let roots = portage_resolve::Roots::for_test(root.as_str());
        let cpv = portage_atom::Cpv::parse("dev-python/jinja2-3.1.6")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (env, dirs) = runtime.block_on(async {
            (
                binpkg::DesiredBuildEnv::for_roots(&roots).await,
                binpkg::DesiredBuildEnv::portage_dirs(&roots),
            )
        });
        let index_dir = tempfile::tempdir().unwrap();
        seed_index(index_dir.path());
        let index = portage_binpkg::BinpkgIndex::open(index_dir.path())?;
        let p = planned(MergeRoot::Target)?;
        let env_key = env.key();

        let mut key_samples = Vec::new();
        let mut lookup_samples = Vec::new();
        let mut duplicate_lookup_samples = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            runtime.block_on(async {
                for _ in 0..128 {
                    black_box(env.key_for(&dirs, &cpv).await);
                }
            });
            key_samples.push(start.elapsed());

            let start = Instant::now();
            for _ in 0..128 {
                black_box(find_binpkg_reuse(
                    &p,
                    Some(&index),
                    &[],
                    &env.chost,
                    &env_key,
                ));
            }
            lookup_samples.push(start.elapsed());

            let start = Instant::now();
            for _ in 0..128 {
                black_box(find_binpkg_reuse(
                    &p,
                    Some(&index),
                    &[],
                    &env.chost,
                    &env_key,
                ));
                black_box(find_binpkg_reuse(
                    &p,
                    Some(&index),
                    &[],
                    &env.chost,
                    &env_key,
                ));
            }
            duplicate_lookup_samples.push(start.elapsed());
        }
        key_samples.sort();
        lookup_samples.sort();
        duplicate_lookup_samples.sort();
        println!(
            "binpkg benchmark: key*128={:?}, reuse*128={:?}, duplicate-reuse*128={:?}",
            key_samples[2], lookup_samples[2], duplicate_lookup_samples[2]
        );
        Ok(())
    }

    /// `entry_desired_env` picks the same side `entry_roots`/
    /// `entry_binpkg_index` would for the same entry.
    #[test]
    fn entry_desired_env_picks_host_or_target() -> Result<()> {
        let target_env = binpkg::DesiredBuildEnv::for_test("riscv64-unknown-linux-gnu");
        let host_env = binpkg::DesiredBuildEnv::for_test("aarch64-unknown-linux-gnu");
        let dirs: Vec<std::path::PathBuf> = Vec::new();

        let host_entry = planned(MergeRoot::Host)?;
        let (picked, _) = entry_desired_env(&host_entry, (&target_env, &dirs), (&host_env, &dirs));
        assert_eq!(picked.chost, "aarch64-unknown-linux-gnu");

        let target_entry = planned(MergeRoot::Target)?;
        let (picked, _) =
            entry_desired_env(&target_entry, (&target_env, &dirs), (&host_env, &dirs));
        assert_eq!(picked.chost, "riscv64-unknown-linux-gnu");
        Ok(())
    }
}

#[cfg(test)]
mod writable_root_tests {
    use super::*;

    // A root that does not exist yet is judged by the directory it would be created in; an
    // existing VDB this user cannot write refuses the merge.
    #[test]
    fn can_write_judges_the_nearest_existing_directory() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let base = camino::Utf8Path::from_path(dir.path()).expect("utf-8 tempdir");
        assert!(can_write(&base.join("fresh-root/var/db/pkg")));
        let locked = base.join("locked");
        let vdb = locked.join("var/db/pkg");
        std::fs::create_dir_all(&vdb).expect("create vdb");
        std::fs::set_permissions(&vdb, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        assert!(!can_write(&vdb));
        std::fs::set_permissions(&vdb, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
    }
}

#[cfg(test)]
mod unmerge_scheduling_tests {
    use super::*;
    use portage_resolve::conflicts::{PlannedUnmerge, UnmergeOrder};
    use query::depgraph::{MergeRoot, PlannedMerge};

    fn planned(cpv: &str) -> PlannedMerge {
        PlannedMerge {
            merge_root: MergeRoot::Target,
            cpv: portage_atom::Cpv::parse(cpv).unwrap(),
            slot: None,
            ebuild: portage_repo::tree::EbuildFile::on_disk(camino::Utf8Path::new("")),
            use_flags: Vec::new(),
            depend: Vec::new(),
            bdepend: Vec::new(),
            reinstall: false,
            rebuilt_later: false,
        }
    }

    fn unmerge(victim: &str, order: UnmergeOrder, owners: &[&str]) -> PlannedUnmerge {
        PlannedUnmerge {
            cpv: portage_atom::Cpv::parse(victim).unwrap(),
            order,
            owners: owners
                .iter()
                .map(|o| portage_atom::Cpv::parse(o).unwrap())
                .collect(),
        }
    }

    #[test]
    fn strong_unmerge_splices_before_its_earliest_owner() {
        let plan = vec![
            planned("app-misc/a-1"),
            planned("app-misc/b-1"),
            planned("app-misc/c-1"),
        ];
        let u = unmerge(
            "app-misc/old-1",
            UnmergeOrder::BeforeBlocker,
            &["app-misc/b-1"],
        );
        let (before, after) = splice_points(&plan, std::slice::from_ref(&u));
        assert!(after.is_empty());
        assert_eq!(before.get(&1).map(Vec::len), Some(1));
    }

    #[test]
    fn weak_unmerge_splices_after_its_latest_owner() {
        let plan = vec![planned("app-misc/a-1"), planned("app-misc/b-1")];
        let u = unmerge(
            "app-misc/old-1",
            UnmergeOrder::AfterBlocker,
            &["app-misc/a-1", "app-misc/b-1"],
        );
        let (before, after) = splice_points(&plan, std::slice::from_ref(&u));
        assert!(before.is_empty());
        assert_eq!(after.get(&1).map(Vec::len), Some(1));
    }

    #[test]
    fn two_unmerges_sharing_one_owner_both_splice_at_it() {
        let plan = vec![planned("app-misc/a-1")];
        let unmerges = vec![
            unmerge(
                "app-misc/old1-1",
                UnmergeOrder::BeforeBlocker,
                &["app-misc/a-1"],
            ),
            unmerge(
                "app-misc/old2-1",
                UnmergeOrder::BeforeBlocker,
                &["app-misc/a-1"],
            ),
        ];
        let (before, _after) = splice_points(&plan, &unmerges);
        assert_eq!(before.get(&0).map(Vec::len), Some(2));
    }

    #[test]
    fn orphaned_owner_falls_back_and_is_excluded_from_positioning() {
        let plan = vec![planned("app-misc/a-1")];
        // Owner "app-misc/missing-1" never appears in `plan` at all.
        let u = unmerge(
            "app-misc/old-1",
            UnmergeOrder::BeforeBlocker,
            &["app-misc/missing-1"],
        );
        let unmerges = vec![u.clone()];

        let (positioned, orphaned) = partition_positioned_unmerges(&plan, &unmerges);
        assert!(positioned.is_empty());
        assert_eq!(orphaned, vec![u]);

        let (before, after) = splice_points(&plan, &unmerges);
        assert!(before.is_empty() && after.is_empty());
    }

    #[test]
    fn extend_blockers_makes_the_owner_depend_on_a_strong_unmerge() {
        let plan = vec![planned("app-misc/a-1"), planned("app-misc/b-1")];
        let blockers: Vec<Vec<usize>> = vec![Vec::new(), Vec::new()];
        let u = unmerge(
            "app-misc/old-1",
            UnmergeOrder::BeforeBlocker,
            &["app-misc/b-1"],
        );
        let extended = extend_blockers_with_unmerges(&blockers, &plan, std::slice::from_ref(&u));
        assert_eq!(extended.len(), 3);
        // Node 2 is the unmerge; owner index 1 ("b") must depend on it.
        assert_eq!(extended[1], vec![2]);
        assert!(extended[2].is_empty());
    }

    #[test]
    fn extend_blockers_makes_a_weak_unmerge_depend_on_every_owner() {
        let plan = vec![planned("app-misc/a-1"), planned("app-misc/b-1")];
        let blockers: Vec<Vec<usize>> = vec![Vec::new(), Vec::new()];
        let u = unmerge(
            "app-misc/old-1",
            UnmergeOrder::AfterBlocker,
            &["app-misc/a-1", "app-misc/b-1"],
        );
        let extended = extend_blockers_with_unmerges(&blockers, &plan, std::slice::from_ref(&u));
        assert_eq!(extended.len(), 3);
        let mut deps = extended[2].clone();
        deps.sort_unstable();
        assert_eq!(deps, vec![0, 1]);
    }
}
