use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use bzip2::Compression;
use bzip2::write::BzEncoder;
use camino::{Utf8Path, Utf8PathBuf};
use portage_atom::Cpv;
use portage_distfiles::{DistfileResolver, FetchConfig, FetchStatus, Fetcher, RestrictGate};
use portage_metadata::{Eapi, RestrictExpr, SrcUriEntry};
use portage_repo::{Ebuild, EbuildEnv, Manifest, ReposConf, Repository};
use portage_vdb::{ContentsEntry, ContentsKind, InstalledPackage, MergeSpec, OwnershipIndex, Vdb};
use tracing::Instrument;

use crate::postprocess;
use crate::preserve_libs;

mod binpkg;
mod flock;
mod protect;

use binpkg::{build_binpkg_standalone, ed_image_dir};
use flock::{CleanWhen, acquire_flock, filter_clean_subs, lock_builddir, lock_merge_flock};
use protect::scan_cfg;
// `etc`/`quickpkg` resolve config protection through this path.
pub(crate) use protect::ConfigProtect;

/// Which phases a [`run_phase_group`] call owns — the single source of truth for the
/// build-tree epilogues (clean, env-dump/restore, buildpkg, tree-drop).
///
/// The pseudoroot/sudo scoping (Q6: the per-syscall tax / real root must
/// stay off the compile) splits a source build into [`PhaseGroup::Compile`] (parent,
/// un-wrapped) + [`PhaseGroup::Install`] (wrapped `__worker` child). The other
/// backends (real root, hakoniwa umbrella) use [`PhaseGroup::Full`] — one
/// process. [`PhaseGroup::Debug`] backs `em ebuild`.
#[derive(Clone, Debug)]
enum PhaseGroup {
    /// Full source build + merge: clean → `pretend..qmerge` → buildpkg → tree-drop
    Full,
    /// Pre-install phases only (the un-wrapped parent): clean → `pretend..compile` → dump env
    /// to `worker-env`
    ///
    /// No buildpkg, no tree-drop — the compile artifacts must survive for the Install worker.
    Compile,
    /// Install + qmerge (the wrapped worker): restore env from `worker-env` → `install,qmerge`
    /// → buildpkg → tree-drop
    ///
    /// Does NOT wipe `work/` (the compile artifacts live there); only `image/temp/homedir`.
    Install,
    /// Merge a pre-built GPKG (`-k`/`-g`): clean → extract image and saved environment →
    /// `pretend,setup,qmerge` → tree-drop
    ///
    /// PMS has a binary install skip the `src_*` phases only; the extracted image is the
    /// payload.
    BinpkgMerge,
    /// `-B`/`--buildpkgonly`: clean → `pretend..install` → buildpkg → tree-drop
    ///
    /// No `qmerge` at all, unlike every other merge-shaped group — the image is packaged but
    /// never installed into the live ROOT/VDB. Real emerge's own caveat applies: this doesn't
    /// resolve or install anything, so the ebuild's own DEPEND/BDEPEND closure must already be
    /// satisfied on the build host.
    BuildOnly,
    /// `-f`/`--fetchonly`: resolve `SRC_URI` under the plan's USE and download distfiles into
    /// DISTDIR
    ///
    /// No unpack/build/install — mirrors emerge's `EbuildFetcher` short-circuit (no phase shell
    /// beyond what's needed for SRC_URI + RESTRICT=fetch / `pkg_nofetch`). `all_uri` is
    /// `-F`/`--fetch-all-uri`: every `SRC_URI` entry regardless of USE, instead of just what
    /// the plan's own USE selection asks for.
    FetchOnly { all_uri: bool },
    /// Debug (`em ebuild`): run the given phases only; no clean/drop/buildpkg
    Debug(Vec<RunPhase>),
}

/// A phase `em`'s own build pipeline runs — a real PMS-defined ebuild phase
/// function, or one of `em`'s own orchestration steps around it
///
/// `Fetch`/`Clean`/`Qmerge` are not PMS phase functions (`run_one_phase`
/// intercepts them before ever reaching [`portage_repo::EbuildShell::run_phase`]);
/// every other name is looked up via [`portage_metadata::Phase`], the real
/// PMS 9 vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum RunPhase {
    Ebuild(portage_metadata::Phase),
    Fetch,
    Clean,
    Qmerge,
}

impl RunPhase {
    const PRETEND: Self = Self::Ebuild(portage_metadata::Phase::PkgPretend);
    const SETUP: Self = Self::Ebuild(portage_metadata::Phase::PkgSetup);
    const UNPACK: Self = Self::Ebuild(portage_metadata::Phase::SrcUnpack);
    const PREPARE: Self = Self::Ebuild(portage_metadata::Phase::SrcPrepare);
    const CONFIGURE: Self = Self::Ebuild(portage_metadata::Phase::SrcConfigure);
    const COMPILE: Self = Self::Ebuild(portage_metadata::Phase::SrcCompile);
    const TEST: Self = Self::Ebuild(portage_metadata::Phase::SrcTest);
    const INSTALL: Self = Self::Ebuild(portage_metadata::Phase::SrcInstall);
}

impl std::fmt::Display for RunPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ebuild(p) => write!(f, "{p}"),
            Self::Fetch => write!(f, "fetch"),
            Self::Clean => write!(f, "clean"),
            Self::Qmerge => write!(f, "qmerge"),
        }
    }
}

impl std::str::FromStr for RunPhase {
    type Err = portage_metadata::Error;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "fetch" => Ok(Self::Fetch),
            "clean" => Ok(Self::Clean),
            "merge" | "qmerge" => Ok(Self::Qmerge),
            _ => s.parse().map(Self::Ebuild),
        }
    }
}

impl PhaseGroup {
    /// The phases this group runs, in order
    fn phases(&self) -> Vec<RunPhase> {
        use RunPhase as P;
        match self {
            Self::Full => vec![
                P::PRETEND,
                P::SETUP,
                P::Fetch,
                P::UNPACK,
                P::PREPARE,
                P::CONFIGURE,
                P::COMPILE,
                P::TEST,
                P::INSTALL,
                P::Qmerge,
            ],
            Self::Compile => vec![
                P::PRETEND,
                P::SETUP,
                P::Fetch,
                P::UNPACK,
                P::PREPARE,
                P::CONFIGURE,
                P::COMPILE,
                P::TEST,
            ],
            Self::Install => vec![P::INSTALL, P::Qmerge],
            Self::BinpkgMerge => vec![P::PRETEND, P::SETUP, P::Qmerge],
            Self::BuildOnly => vec![
                P::PRETEND,
                P::SETUP,
                P::Fetch,
                P::UNPACK,
                P::PREPARE,
                P::CONFIGURE,
                P::COMPILE,
                P::TEST,
                P::INSTALL,
            ],
            // `run_fetch` sources the ebuild when needed and reads SRC_URI/USE
            // from the live shell — no pretend/setup required for download.
            Self::FetchOnly { .. } => vec![P::Fetch],
            Self::Debug(p) => p.clone(),
        }
    }

    /// A real build/merge (not `em ebuild`): gates `src_test` skip and the
    /// merge critical-section lock.
    fn is_merge(&self) -> bool {
        !matches!(self, Self::Debug(_))
    }

    /// Subdirs to wipe before the phase loop (stale-tree clean)
    ///
    /// Full/Compile/BinpkgMerge: everything (starting fresh). Install:
    /// `image` only — `work/` *and* `temp` (`${T}`) hold state the Compile
    /// parent produced that `src_install` may still need. Debug: none.
    ///
    /// Keep `temp` (`${T}`) across Compile→Install: PMS scratch that
    /// `src_prepare` may stage for `src_install` (e.g. gnupg systemd units).
    /// Install's phase list is only `install`/`qmerge`, so wiping temp here
    /// would drop that staged state.
    fn clean_subs(&self) -> Option<&'static [&'static str]> {
        match self {
            Self::Full | Self::Compile | Self::BinpkgMerge | Self::BuildOnly => {
                Some(&["work", "image", "temp", "homedir"])
            }
            Self::Install => Some(&["image", "homedir"]),
            // FetchOnly only needs DISTDIR; no build tree to scrub.
            Self::FetchOnly { .. } | Self::Debug(_) => None,
        }
    }

    /// Dump the live env to `worker-env` after the phase loop (Compile only —
    /// the Install worker sources it to recover BUILD_DIR etc. across the
    /// process boundary).
    fn should_dump_env(&self) -> bool {
        matches!(self, Self::Compile)
    }

    /// Source `worker-env` before the phase loop (Install only)
    fn should_restore_env(&self) -> bool {
        matches!(self, Self::Install)
    }

    /// Build a binpkg (Full + Install, when `-b` is set; BuildOnly
    /// unconditionally, since packaging the image is the entire point).
    fn should_buildpkg(&self) -> bool {
        matches!(self, Self::Full | Self::Install | Self::BuildOnly)
    }

    /// Drop the build tree afterward
    fn should_tree_drop(&self) -> bool {
        matches!(
            self,
            Self::Full | Self::Install | Self::BinpkgMerge | Self::BuildOnly
        )
    }
}

/// The root-model views an ebuild execution needs, bundled so the
/// build/merge call chain (`run`/`build_and_merge`/`merge_binpkg`/
/// `run_phase_group`) takes one parameter for this instead of one per field.
#[derive(Clone, Copy, Default)]
pub struct RootContext<'a> {
    pub config_root: Option<&'a Utf8Path>,
    pub sysroot: Option<&'a Utf8Path>,
    pub eprefix: Option<&'a Utf8Path>,
    /// Where BDEPEND-class build tools (a cross toolchain, its pkg-config, …)
    /// live for this invocation — `Cli::host_roots()`'s merge root. See
    /// `EbuildShell::build_broot`'s doc comment for the full rationale.
    pub broot: Option<&'a Utf8Path>,
    /// The native toolchain bootstrap (`em toolchain --setup`) is
    /// unconditionally self-contained regardless of `--root`/`--prefix`
    /// topology — it must not source the `--prefix` overlay's
    /// config-overlay `bashrc`.
    ///
    /// That recipe's `CPPFLAGS="-I<prefix>/usr/include ..."` suits an ordinary
    /// package layered over a populated prefix, but for THIS bootstrap it can
    /// shadow a version-matched local header with an incompatible one from the
    /// freshly installed target libc (the `--root` case is fixed the same way;
    /// see `setup/mod.rs`'s `BASHRC_PREFIX`).
    pub self_contained_bootstrap: bool,
    /// Directories ahead of the sanitised phase `PATH` ([`portage_repo::phase_path_dirs`]),
    /// resolved by the caller
    ///
    /// Empty except under a `--local` prefix, which reaches the host tools `em setup --local`
    /// found it has to borrow.
    pub extra_path: &'a [Utf8PathBuf],
}

/// `LD_LIBRARY_PATH` for a build phase: the host's own `ld.so.conf` when sharing it
/// for DEPEND (`sysroot` set — a `--prefix` overlay, not `--local`), then the prefix's
/// (`eprefix`). Without this, build-time tools like `llvm-min-tblgen` died loading
/// shared libraries neither path had been exported for.
///
/// Host first: the variable outranks `RUNPATH`, and the tools a build runs from the
/// host must keep the host's libraries of the same soname.
pub(crate) fn build_ld_library_path(
    eprefix: Option<&Utf8Path>,
    sysroot: Option<&Utf8Path>,
) -> Option<String> {
    let prefix_conf = eprefix.map(|eprefix| eprefix.join("etc/ld.so.conf"));
    let host_conf = sysroot.map(|_| Utf8Path::new("/etc/ld.so.conf"));
    ld_library_dirs(host_conf, prefix_conf.as_deref())
}

/// The `ld.so.conf` directories of `host_conf`, then `prefix_conf`, joined for `LD_LIBRARY_PATH`
fn ld_library_dirs(host_conf: Option<&Utf8Path>, prefix_conf: Option<&Utf8Path>) -> Option<String> {
    let dirs: Vec<String> = [host_conf, prefix_conf]
        .into_iter()
        .flatten()
        .filter_map(|conf| ldconfig::SearchPaths::from_file(conf, None).ok())
        .flat_map(|paths| paths.iter().map(|p| p.to_string()).collect::<Vec<_>>())
        .collect();
    (!dirs.is_empty()).then(|| dirs.join(":"))
}

/// The base directory for build work trees: `<prefix>/var/tmp/portage` under
/// a prefix; otherwise the system `/var/tmp/portage` when writable, falling
/// back to the user cache.
///
/// Per-package trees live under [`package_work_dir`], which further keys by
/// merge root so dual-root plan entries (host + target) never share a WORKDIR.
pub fn default_work_base(prefix: Option<&Utf8Path>) -> Utf8PathBuf {
    if let Some(p) = prefix {
        return p.join("var/tmp/portage");
    }
    let system = Utf8Path::new("/var/tmp/portage");
    let probe = system.join(format!(".em-write-probe-{}", std::process::id()));
    if std::fs::create_dir_all(system).is_ok() && std::fs::write(&probe, b"").is_ok() {
        let _ = std::fs::remove_file(&probe);
        return system.to_owned();
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    Utf8PathBuf::from(home).join(".cache/em/build")
}

/// Stable subdirectory key for a merge root under [`default_work_base`]
///
/// Portage keeps `$PORTAGE_TMPDIR/portage/$CATEGORY/$PF` without ROOT in the
/// path and serializes dual-ROOT same-CPV merges instead. em prefers
/// **per-root builddirs** so host and target copies of the same CPV can run
/// under `--jobs` without sharing a WORKDIR.
///
/// `/` → `host`; other paths → path with `/` replaced by `-` (trimmed).
pub fn work_root_key(merge_root: &Utf8Path) -> String {
    let s = merge_root.as_str().trim_end_matches('/');
    if s.is_empty() || s == "/" {
        return "host".to_string();
    }
    s.trim_start_matches('/').replace('/', "-")
}

/// Per-package work tree: `$work_base/<root-key>/<category>/<pf>`
///
/// See [`work_root_key`]. Callers that only know the outer prefix work base
/// must also pass the entry's merge root so dual-root plans isolate.
pub fn package_work_dir(
    work_base: &Utf8Path,
    merge_root: &Utf8Path,
    category: &str,
    pf: &str,
) -> Utf8PathBuf {
    work_base
        .join(work_root_key(merge_root))
        .join(category)
        .join(pf)
}

/// Source the host profile stack (`/etc/portage/make.profile` +
/// `/etc/portage/profile`) and make.conf into the shell, and set its
/// effective USE. Returns `false` when no profile is resolvable (the build
/// proceeds with bare defaults).
pub(crate) async fn apply_profile_env(
    shell: &mut portage_repo::EbuildShell,
    config_root: Option<&Utf8Path>,
    config_overlay: Option<&Utf8Path>,
) -> Result<bool> {
    // PORTAGE_CONFIGROOT: profile/make.conf come from here (host unless --root
    // / --config-root offsets it). See docs/design/root-topology.md.
    let base = config_root.unwrap_or_else(|| Utf8Path::new("/"));
    let Some(stack) = crate::settings::profile_stack(base, config_overlay)? else {
        return Ok(false);
    };
    let conf_owned = crate::settings::make_conf_files(base)?;
    let confs: Vec<portage_repo::ConfSource> = conf_owned
        .iter()
        .map(|p| portage_repo::ConfSource::File(p.as_path()))
        .collect();
    stack
        .configure_shell(shell, &confs)
        .await
        .context("sourcing profile environment")?;

    // Every profile/make.conf-derived variable (CHOST, ELIBC, MULTILIB_ABIS,
    // DEFAULT_ABI, …) must reach real subprocesses an ebuild/eclass spawns
    // directly, not just em's own Rust builtins — see export_sourced_env.
    shell
        .export_sourced_env()
        .context("exporting profile environment")?;

    // Portage `bashrc` hooks (not PMS): each profile's `profile.bashrc` in stack
    // order, then the user's `${config_root}/etc/portage/bashrc`. run_phase
    // sources these per phase with the full env — the user hook is where overlay
    // search paths can be wired without build-system knowledge in our code.
    let mut bashrc: Vec<Utf8PathBuf> = Vec::new();
    for profile in stack.profiles() {
        let p = profile.path().join("profile.bashrc");
        if p.is_file()
            && let Ok(p) = Utf8PathBuf::from_path_buf(p)
        {
            bashrc.push(p);
        }
    }
    let user = base.join("etc/portage/bashrc");
    if user.is_file() {
        bashrc.push(user);
    }
    // User config overlay bashrc (e.g. `--local`'s ~/.gentoo/etc/portage/bashrc),
    // sourced last so it wins — the natural home for the overlay search-path
    // recipe, without writing the host /etc/portage.
    if let Some(overlay) = config_overlay {
        let ob = overlay.join("bashrc");
        if ob.is_file() {
            bashrc.push(ob);
        }
    }
    shell.set_bashrc_files(bashrc);

    Ok(true)
}

pub async fn run(
    ebuild_path: &str,
    phases: &[String],
    work_dir: Option<&Utf8Path>,
    repo_override: Option<&str>,
    root: &Utf8Path,
    roots: RootContext<'_>,
) -> Result<()> {
    let phases: Vec<RunPhase> = phases
        .iter()
        .map(|p| p.parse().map_err(|e| anyhow!("unknown phase {p:?}: {e}")))
        .collect::<Result<_>>()?;
    // Standalone `em ebuild <path> <phase>`: no resolved plan entry exists, so
    // there's no authoritative Cpv to pass — `run_phase_group` falls back to
    // deriving one from `ebuild_path` (fine here: this debug entry point only
    // ever targets a real on-disk ebuild, never a cross-derived virtual one).
    run_phase_group(PhaseGroupRun {
        ebuild_path,
        cpv: None,
        group: &PhaseGroup::Debug(phases),
        work_dir,
        repo_override,
        root,
        use_flags: None,
        distdir: None,
        phase_log: None,
        roots,
        merge_gate: None,
        buildpkg: false,
        binpkg: None,
        force_verify_signature: false,
        activity: None,
    })
    .await
}

struct MergeBatchState {
    ownership: HashMap<Utf8PathBuf, OwnershipIndex>,
    preserve: HashMap<Utf8PathBuf, preserve_libs::MergePreserveState>,
    reuse_index: bool,
}

impl MergeBatchState {
    fn new(reuse_index: bool) -> Self {
        Self {
            ownership: HashMap::new(),
            preserve: HashMap::new(),
            reuse_index,
        }
    }

    fn take_or_build(
        &mut self,
        merge_root: &Utf8Path,
        vdb: &Vdb,
    ) -> Result<Option<OwnershipIndex>> {
        if !self.reuse_index {
            self.finish_preserve_all();
            return Ok(None);
        }
        // The two maps have different identities: the ownership index is
        // stamped from the VDB, the preserve state from the merge root (which
        // is also where its registry lives, and what names the merge lock).
        let vdb_key = vdb.root().to_owned();
        let current = self
            .ownership
            .get(&vdb_key)
            .is_some_and(|index| index.is_current(vdb));
        if !current {
            self.finish_preserve(merge_root);
        }
        Ok(Some(match self.ownership.remove(&vdb_key) {
            Some(index) if current => index,
            _ => OwnershipIndex::build(vdb)?,
        }))
    }

    fn preserve_mut(
        &mut self,
        root: &Utf8Path,
        vdb: &Vdb,
    ) -> &mut preserve_libs::MergePreserveState {
        self.preserve
            .entry(root.to_owned())
            .or_insert_with(|| preserve_libs::MergePreserveState::load(root, vdb))
    }

    fn finish_preserve(&mut self, root: &Utf8Path) {
        if let Some(mut preserve) = self.preserve.remove(root) {
            preserve.finish();
        }
    }

    fn finish_preserve_all(&mut self) {
        for (_, mut preserve) in std::mem::take(&mut self.preserve) {
            preserve.finish();
        }
    }

    fn put(&mut self, vdb: &Vdb, index: OwnershipIndex) {
        self.ownership.insert(vdb.root().to_owned(), index);
    }
}

/// Serializes in-process qmerge and carries per-VDB-root ownership and
/// preserve-libs state.
///
/// Both snapshots are run-scoped and are updated after successful qmerge
/// mutations; scheduled unmerges persist preserve-libs state and clear both
/// snapshots under the same gate. A VDB metadata stamp catches normal external
/// register/unregister changes after the merge lock; in-place `CONTENTS` edits
/// require a new batch. Plans below the indexed threshold flush preserve state
/// per qmerge, and child privilege workers do not share this in-memory state and
/// use the one-shot paths.
pub struct MergeGate {
    state: tokio::sync::Mutex<MergeBatchState>,
}

impl MergeGate {
    /// Create an empty merge gate with both run-scoped snapshot caches enabled.
    pub fn new() -> Self {
        Self::with_index(true)
    }

    pub(crate) fn without_index() -> Self {
        Self::with_index(false)
    }

    fn with_index(reuse_index: bool) -> Self {
        Self {
            state: tokio::sync::Mutex::new(MergeBatchState::new(reuse_index)),
        }
    }

    async fn lock(&self) -> tokio::sync::MutexGuard<'_, MergeBatchState> {
        self.state.lock().await
    }

    /// Flush deferred preserve-libs reclamation after the merge loop, holding
    /// the cross-process merge lock qmerge takes — the same inode
    /// [`lock_merge_flock`] resolves from a package work dir, one per work
    /// base rather than per merge root.
    pub(crate) async fn finish(&self, work_base: &Utf8Path) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.preserve.is_empty() {
            return Ok(());
        }
        let _merge_lock = lock_merge_lock(work_base).await?;
        state.finish_preserve_all();
        Ok(())
    }

    pub(crate) async fn with_invalidation<F, Fut>(&self, work_base: &Utf8Path, f: F) -> Result<()>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut state = self.state.lock().await;
        let _merge_lock = lock_merge_lock(work_base).await?;
        state.finish_preserve_all();
        let output = f().await;
        state.ownership.clear();
        state.preserve.clear();
        output
    }
}

/// The merge lock for a work base: the same file [`lock_merge_flock`] reaches
/// by popping three parents off a package work dir, named directly for callers
/// that know only the work base.
///
/// Failing to take it aborts the flush rather than proceeding unlocked —
/// `prune_unneeded` unlinks files and `store` rewrites a shared registry, so
/// running either without the lock is worse than skipping the flush.
async fn lock_merge_lock(work_base: &Utf8Path) -> Result<std::fs::File> {
    acquire_flock(
        work_base.join(".merge.lock").into_std_path_buf(),
        "merge lock",
    )
    .await
    .ok_or_else(|| {
        anyhow!(
            "could not acquire merge lock at {}",
            work_base.join(".merge.lock")
        )
    })
}

/// Inputs for [`build_and_merge`] — one resolved plan entry through the full
/// phase chain into `root`.
pub struct BuildAndMerge<'a> {
    pub ebuild_path: &'a Utf8Path,
    /// The repository's location: the build opens it, not the directory above `ebuild_path`
    pub repo: &'a Utf8Path,
    pub cpv: &'a portage_atom::Cpv,
    pub use_flags:
        &'a [portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>],
    pub work_base: &'a Utf8Path,
    pub root: &'a Utf8Path,
    pub distdir: Option<&'a Utf8Path>,
    pub quiet: bool,
    pub roots: RootContext<'a>,
    pub merge_gate: Option<&'a MergeGate>,
    pub buildpkg: bool,
    /// `-B`/`--buildpkgonly`: package the image, never qmerge it
    ///
    /// Checked first and unconditionally single-process — there's no install into the live
    /// ROOT/VDB to delegate to a privilege-wrapped worker, so the compile/install split this
    /// function otherwise does has nothing to scope around (an unprivileged run is wrapped
    /// whole instead, see `needs_whole_process_wrap`).
    ///
    /// `buildpkg` is forced `true` for the `run_phase_group` call below regardless
    /// of the caller's own `-b`: producing the binpkg is the entire point of
    /// `-B`, not a separate opt-in on top of it.
    pub buildpkgonly: bool,
    /// `-f`/`--fetchonly`: download distfiles only (wins over `-b`/`-B`)
    pub fetchonly: bool,
    /// `-F`/`--fetch-all-uri`: like `fetchonly`, but ignores USE conditionals
    /// when resolving SRC_URI (every entry, not just what's USE-selected).
    pub fetch_all_uri: bool,
    /// When set, emit phase enter/leave on the activity bus
    pub activity: Option<crate::activity::ActivityPkgCtx>,
}

/// Build one resolved plan entry through the full phase chain and merge it
/// into `root`: the per-package effective USE replaces the make.conf USE, the
/// work tree lives under `work_base/<root-key>/<category>/<pf>` (see
/// [`package_work_dir`]), and `distdir` (when set, e.g.
/// `<prefix>/var/cache/distfiles`) overrides the writable distfiles location.
pub async fn build_and_merge(opts: BuildAndMerge<'_>) -> Result<()> {
    let BuildAndMerge {
        ebuild_path,
        repo,
        cpv,
        use_flags,
        work_base,
        root,
        distdir,
        quiet,
        roots,
        merge_gate,
        buildpkg,
        buildpkgonly,
        fetchonly,
        fetch_all_uri,
        activity,
    } = opts;
    let ebuild = Ebuild::with_cpv(cpv.clone(), ebuild_path);
    let pf = format!("{}-{}", ebuild.name(), ebuild.version());
    let work_dir = package_work_dir(work_base, root, ebuild.category(), &pf);
    let log = work_dir.join("build.log");

    // Fetch-only short-circuit (emerge `EbuildBuild` when opts.fetchonly): no
    // privilege worker, no compile, no qmerge. Checked before `-B` so `-fB`
    // still only fetches. `-F` implies the same short-circuit, just with a
    // different SRC_URI resolution mode inside `run_fetch`.
    if fetchonly || fetch_all_uri {
        return run_phase_group(PhaseGroupRun {
            ebuild_path: ebuild_path.as_str(),
            cpv: Some(cpv),
            group: &PhaseGroup::FetchOnly {
                all_uri: fetch_all_uri,
            },
            work_dir: Some(&work_dir),
            repo_override: Some(repo.as_str()),
            root,
            use_flags: Some(use_flags),
            distdir,
            phase_log: Some((log.clone(), quiet)),
            roots,
            merge_gate,
            buildpkg: false,
            binpkg: None,
            force_verify_signature: false,
            activity,
        })
        .await
        .with_context(|| format!("fetch log: {log}"));
    }

    let result = if buildpkgonly {
        run_phase_group(PhaseGroupRun {
            ebuild_path: ebuild_path.as_str(),
            cpv: Some(cpv),
            group: &PhaseGroup::BuildOnly,
            work_dir: Some(&work_dir),
            repo_override: Some(repo.as_str()),
            root,
            use_flags: Some(use_flags),
            distdir,
            phase_log: Some((log.clone(), quiet)),
            roots,
            merge_gate,
            buildpkg: true,
            binpkg: None,
            force_verify_signature: false,
            activity,
        })
        .await
        .context(BuildLog(log.clone()))
    } else if let Some(backend) = crate::privilege::install_wrap_backend() {
        // Scoped privilege (Q6): compile runs un-wrapped in this process;
        // install+qmerge(+binpkg) delegates to a wrapped __worker child so the
        // ptrace tax / real root stays off the compile's make/gcc tree.
        // Activity: compile phases emit on the parent bus; install phases
        // continue via LiveFs in the worker (same job_id / live_root).
        run_phase_group(PhaseGroupRun {
            ebuild_path: ebuild_path.as_str(),
            cpv: Some(cpv),
            group: &PhaseGroup::Compile,
            work_dir: Some(&work_dir),
            repo_override: Some(repo.as_str()),
            root,
            use_flags: Some(use_flags),
            distdir,
            phase_log: Some((log.clone(), quiet)),
            roots,
            merge_gate: None,
            buildpkg: false,
            binpkg: None,
            force_verify_signature: false,
            activity: activity.clone(),
        })
        .await
        .context(BuildLog(log.clone()))?;

        spawn_install_worker_step(
            backend,
            WorkerStep {
                ebuild_path,
                repo,
                cpv,
                use_flags,
                work_base,
                root,
                roots,
                quiet,
                distdir,
                buildpkg,
                binpkg: None,
                force_verify_signature: false,
                activity: activity.as_ref(),
                log_label: "build",
                log: &log,
            },
        )
        .await
    } else {
        run_phase_group(PhaseGroupRun {
            ebuild_path: ebuild_path.as_str(),
            cpv: Some(cpv),
            group: &PhaseGroup::Full,
            work_dir: Some(&work_dir),
            repo_override: Some(repo.as_str()),
            root,
            use_flags: Some(use_flags),
            distdir,
            phase_log: Some((log.clone(), quiet)),
            roots,
            merge_gate,
            buildpkg,
            binpkg: None,
            force_verify_signature: false,
            activity,
        })
        .await
        .context(BuildLog(log.clone()))
    };

    // Whatever the merge chain left for the `echo` module — this process for a
    // whole-chain run, the `__worker` child for a split one — is held here and
    // replayed once the whole run finishes, as `mod_echo` does.
    crate::elog::take_pending(cpv, &work_dir, root);
    result
}

/// Inputs for [`merge_binpkg`] — reuse a pre-built GPKG without compiling
pub struct MergeBinpkg<'a> {
    pub binpkg_path: &'a Utf8Path,
    pub ebuild_path: &'a Utf8Path,
    /// See [`BuildAndMerge::repo`]
    pub repo: &'a Utf8Path,
    pub cpv: &'a portage_atom::Cpv,
    pub use_flags:
        &'a [portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>],
    pub work_base: &'a Utf8Path,
    pub root: &'a Utf8Path,
    pub quiet: bool,
    pub roots: RootContext<'a>,
    pub merge_gate: Option<&'a MergeGate>,
    /// This binpkg's origin (a `binrepos.conf` entry with
    /// `verify-signature = yes`) forces cryptographic signature
    /// verification, independent of `FEATURES=binpkg-request-signature`.
    /// `false` for a local `-k` reuse.
    pub force_verify_signature: bool,
    pub activity: Option<crate::activity::ActivityPkgCtx>,
}

/// Merge a pre-built binary package (`-k`/`--usepkg`): extract the GPKG's image
/// and saved environment into the work tree, then run `pkg_pretend`,
/// `pkg_setup` and the merge from `work_root/image`. The phase functions are
/// the package's own, from its saved environment. The caller has already
/// validated the binpkg is reusable (version + USE + slot match) via
/// [`portage_binpkg::BinpkgIndex`].
pub async fn merge_binpkg(opts: MergeBinpkg<'_>) -> Result<()> {
    let MergeBinpkg {
        binpkg_path,
        ebuild_path,
        repo,
        cpv,
        use_flags,
        work_base,
        root,
        quiet,
        roots,
        force_verify_signature,
        merge_gate,
        activity,
    } = opts;
    let ebuild = Ebuild::with_cpv(cpv.clone(), ebuild_path);
    let pf = format!("{}-{}", ebuild.name(), ebuild.version());
    let work_dir = package_work_dir(work_base, root, ebuild.category(), &pf);
    let log = work_dir.join("build.log");

    let result = if let Some(backend) = crate::privilege::install_wrap_backend() {
        // The qmerge chowns must run under (fake) root. Delegate to the
        // wrapped __worker (BinpkgMerge group, binpkg set).
        spawn_install_worker_step(
            backend,
            WorkerStep {
                ebuild_path,
                repo,
                cpv,
                use_flags,
                work_base,
                root,
                roots,
                quiet,
                distdir: None,
                buildpkg: false,
                binpkg: Some(binpkg_path),
                force_verify_signature,
                activity: activity.as_ref(),
                log_label: "merge",
                log: &log,
            },
        )
        .await
    } else {
        // The image is extracted inside run_phase_group (after its clean step) from
        // the binpkg, then the qmerge phase merges from work_root/image.
        run_phase_group(PhaseGroupRun {
            ebuild_path: ebuild_path.as_str(),
            cpv: Some(cpv),
            group: &PhaseGroup::BinpkgMerge,
            work_dir: Some(&work_dir),
            repo_override: Some(repo.as_str()),
            root,
            use_flags: Some(use_flags),
            distdir: None,
            phase_log: Some((log.clone(), quiet)),
            roots,
            merge_gate,
            buildpkg: false,
            binpkg: Some(binpkg_path),
            force_verify_signature,
            activity,
        })
        .await
        .with_context(|| format!("merge log: {log}"))
    };

    // A binpkg still runs pkg_preinst/pkg_postinst, so it has elog messages of
    // its own to hand to the end-of-run replay.
    crate::elog::take_pending(cpv, &work_dir, root);
    result
}

/// Inputs for [`run_install_worker`] (the privilege-wrapped `__worker` child)
pub struct InstallWorker<'a> {
    pub ebuild_path: &'a str,
    /// See [`BuildAndMerge::repo`]
    pub repo: &'a str,
    pub cpv_str: &'a str,
    pub use_flags_str: &'a str,
    pub work_base: &'a str,
    pub root: &'a str,
    pub distdir: Option<&'a str>,
    pub roots: RootContext<'a>,
    pub binpkg: Option<&'a str>,
    /// See `PhaseGroupRun`'s field of the same name; relayed across the
    /// `__worker` process boundary as a bare flag (`--force-verify-signature`)
    /// rather than the keyring/config itself — the worker re-sources
    /// `make.conf`/profile via the normal `EbuildShell` sweep and re-reads
    /// `FEATURES`/`BINPKG_GPG_VERIFY_GPG_HOME` itself, same as everything
    /// else it re-derives.
    pub force_verify_signature: bool,
    pub buildpkg: bool,
    pub quiet: bool,
    pub activity_job_id: Option<&'a str>,
    pub activity_parent_job_id: Option<&'a str>,
    pub activity_live_root: Option<&'a str>,
    pub activity_side: Option<&'a str>,
    /// Parent-bound Unix socket for phase JSONL re-emit onto the parent bus
    pub activity_reemit_path: Option<&'a str>,
}

/// CLI strings for the install worker's activity identity (owned so they outlive
/// the `WorkerArgs` borrow of local `String`s).
fn worker_activity_cli(
    activity: Option<&crate::activity::ActivityPkgCtx>,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let Some(act) = activity else {
        return (None, None, None, None);
    };
    let Some(live) = act.live_root.as_ref() else {
        return (None, None, None, None);
    };
    (
        Some(act.job_id.to_string()),
        act.parent_job_id.as_deref().map(str::to_string),
        Some(live.to_string()),
        Some(act.merge_root.as_str().to_string()),
    )
}

/// The fields that differ between the two [`spawn_install_worker_step`] call
/// sites (`build_and_merge`'s scoped-install path vs `merge_binpkg`); the rest
/// of the `WorkerArgs` is assembled from the shared context.
struct WorkerStep<'a> {
    ebuild_path: &'a Utf8Path,
    repo: &'a Utf8Path,
    cpv: &'a portage_atom::Cpv,
    use_flags: &'a [portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>],
    work_base: &'a Utf8Path,
    root: &'a Utf8Path,
    roots: RootContext<'a>,
    quiet: bool,
    distdir: Option<&'a Utf8Path>,
    buildpkg: bool,
    binpkg: Option<&'a Utf8Path>,
    force_verify_signature: bool,
    activity: Option<&'a crate::activity::ActivityPkgCtx>,
    /// `build`/`merge` — names the log in the non-zero-exit error only
    log_label: &'a str,
    log: &'a Utf8Path,
}

/// Assemble the `WorkerArgs` and run one privilege-wrapped `__worker` install, bailing on a
/// non-zero exit
///
/// Shared by the two spawn sites so a new `WorkerArgs` field lands in one place, not three.
async fn spawn_install_worker_step(
    backend: crate::privilege::Backend,
    step: WorkerStep<'_>,
) -> Result<()> {
    let use_str = step
        .use_flags
        .iter()
        .map(|f| f.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let cpv_str = step.cpv.to_string();
    let extra_path = step
        .roots
        .extra_path
        .iter()
        .map(|d| d.as_str())
        .collect::<Vec<_>>()
        .join(":");
    let (act_job, act_parent, act_live, act_side) = worker_activity_cli(step.activity);
    let reemit = step.activity.map(|a| a.bus.clone());
    let code = crate::privilege::spawn_install_worker(
        backend,
        &crate::privilege::WorkerArgs {
            ebuild_path: step.ebuild_path.as_str(),
            repo: step.repo.as_str(),
            cpv: &cpv_str,
            use_flags: &use_str,
            work_base: step.work_base.as_str(),
            root: step.root.as_str(),
            distdir: step.distdir.map(|d| d.as_str()),
            config_root: step.roots.config_root.map(|c| c.as_str()),
            sysroot: step.roots.sysroot.map(|s| s.as_str()),
            eprefix: step.roots.eprefix.map(|e| e.as_str()),
            broot: step.roots.broot.map(|b| b.as_str()),
            self_contained_bootstrap: step.roots.self_contained_bootstrap,
            extra_path: &extra_path,
            buildpkg: step.buildpkg,
            quiet: step.quiet,
            binpkg: step.binpkg.map(|b| b.as_str()),
            force_verify_signature: step.force_verify_signature,
            activity_job_id: act_job.as_deref(),
            activity_parent_job_id: act_parent.as_deref(),
            activity_live_root: act_live.as_deref(),
            activity_side: act_side.as_deref(),
            activity_reemit_path: None,
        },
        reemit,
    )
    .await
    .context("starting the install worker")?;
    if code != 0 {
        anyhow::bail!(
            "install worker exited with status {code} ({} log: {})",
            step.log_label,
            step.log
        );
    }
    Ok(())
}

/// Rebuild a package activity handle inside the install worker (LiveFs + optional re-emit)
fn worker_activity_ctx(
    job_id: Option<&str>,
    parent_job_id: Option<&str>,
    live_root: Option<&str>,
    side: Option<&str>,
    reemit_path: Option<&str>,
    cpv: &str,
) -> Option<crate::activity::ActivityPkgCtx> {
    let job_id = job_id.filter(|s| !s.is_empty())?;
    let live_root = live_root.filter(|s| !s.is_empty())?;
    let cpv: Cpv = cpv.parse().ok()?;
    let side = match side.unwrap_or("target") {
        "host" => crate::activity::ActivityMergeRoot::Host,
        _ => crate::activity::ActivityMergeRoot::Target,
    };
    let bus = crate::activity::worker_activity_bus(Utf8Path::new(live_root), reemit_path);
    Some(
        crate::activity::ActivityPkgCtx::new(
            bus,
            job_id.into(),
            parent_job_id.filter(|s| !s.is_empty()).map(Into::into),
            std::sync::Arc::new(cpv),
            side,
        )
        .with_live_root(Utf8PathBuf::from(live_root)),
    )
}

/// The `em __worker` body: run the install group (install+qmerge+binpkg) for one
/// package inside the privilege session the parent spawned us into. The ebuild
/// is re-sourced (portage spawns each phase in its own process); the parent's
/// captured env is restored so cross-phase state (BUILD_DIR, …) survives.
pub async fn run_install_worker(opts: InstallWorker<'_>) -> Result<()> {
    let InstallWorker {
        ebuild_path,
        repo,
        cpv_str,
        use_flags_str,
        work_base,
        root,
        distdir,
        roots,
        binpkg,
        force_verify_signature,
        buildpkg,
        quiet,
        activity_job_id,
        activity_parent_job_id,
        activity_live_root,
        activity_side,
        activity_reemit_path,
    } = opts;
    use portage_atom::interner::{DefaultInterner, Interned};
    let use_flags: Vec<Interned<DefaultInterner>> = use_flags_str
        .split_whitespace()
        .map(Interned::<DefaultInterner>::intern)
        .collect();

    // The parent already resolved this identity (`WorkerArgs::cpv`) — parsed
    // here, not re-derived from `ebuild_path`'s on-disk directory name, which
    // is wrong for a cross-derived package (see `Ebuild::with_cpv`).
    let cpv = portage_atom::Cpv::parse(cpv_str)
        .with_context(|| format!("invalid --cpv {cpv_str:?} passed to __worker"))?;
    let ebuild_obj = Ebuild::with_cpv(cpv.clone(), Utf8Path::new(ebuild_path));
    let pf = format!("{}-{}", ebuild_obj.name(), ebuild_obj.version());
    // `root` is the merge root the parent used when choosing the work tree.
    let work_dir = package_work_dir(
        Utf8Path::new(work_base),
        Utf8Path::new(root),
        ebuild_obj.category(),
        &pf,
    );
    let log = work_dir.join("build.log");

    // LiveFs + optional JSONL re-emit to parent bus; parent owns Session/Pkg*/history.
    let activity = worker_activity_ctx(
        activity_job_id,
        activity_parent_job_id,
        activity_live_root,
        activity_side,
        activity_reemit_path,
        cpv_str,
    );

    let group = if binpkg.is_some() {
        PhaseGroup::BinpkgMerge
    } else {
        PhaseGroup::Install
    };
    let result = run_phase_group(PhaseGroupRun {
        ebuild_path,
        cpv: Some(&cpv),
        group: &group,
        work_dir: Some(&work_dir),
        repo_override: Some(repo),
        root: Utf8Path::new(root),
        use_flags: Some(&use_flags),
        distdir: distdir.map(Utf8Path::new),
        phase_log: Some((log.clone(), quiet)),
        roots,
        merge_gate: None,
        buildpkg,
        binpkg: binpkg.map(Utf8Path::new),
        force_verify_signature,
        activity,
    })
    .await
    .with_context(|| format!("merge log: {log}"));

    // A slot replacement runs the old package's pkg_prerm/pkg_postrm here, and
    // those queue their `echo` share in this process — the parent only ever
    // collects the *new* package's handoff. Print them before the worker exits
    // or they die with it.
    crate::elog::finalize_echo();
    result
}

/// Resolve a repo's master repositories (depth-first), so eclasses inherited from a master
/// are found
///
/// Master locations come from `repos.conf` by name, falling back to a sibling of
/// `repo_root`. Masters that can't be opened are skipped with a warning rather than
/// aborting the build.
fn resolve_masters(
    repo: &Repository,
    repo_root: &Utf8Path,
    conf: Option<&ReposConf>,
) -> Vec<Repository> {
    fn recurse(
        repo: &Repository,
        repo_root: &Utf8Path,
        conf: Option<&ReposConf>,
        out: &mut Vec<Repository>,
        seen: &mut HashSet<String>,
    ) {
        for name in &repo.layout().masters {
            if !seen.insert(name.clone()) {
                continue;
            }
            let location = conf
                .and_then(|c| c.find(name))
                .and_then(|e| e.location.as_path().map(std::path::PathBuf::from))
                .and_then(|p| Utf8PathBuf::from_path_buf(p).ok())
                .unwrap_or_else(|| repo_root.parent().unwrap_or(repo_root).join(name));
            match crate::repo_open::open(location.as_std_path()) {
                Ok(master) => {
                    recurse(&master, &location, conf, out, seen);
                    out.push(master);
                }
                Err(e) => {
                    crate::style::warn_line!(
                        "master repo '{name}' for {repo_root} unavailable: {e}"
                    );
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(repo.name().to_string());
    recurse(repo, repo_root, conf, &mut out, &mut seen);
    out
}

/// Core phase-runner inputs (shared by build, binpkg merge, worker, debug)
struct PhaseGroupRun<'a> {
    ebuild_path: &'a str,
    /// Authoritative Cpv from the plan when present; `None` for standalone
    /// `em ebuild` (derived from the on-disk path — fine for real ebuilds).
    cpv: Option<&'a portage_atom::Cpv>,
    group: &'a PhaseGroup,
    work_dir: Option<&'a Utf8Path>,
    repo_override: Option<&'a str>,
    root: &'a Utf8Path,
    use_flags:
        Option<&'a [portage_atom::interner::Interned<portage_atom::interner::DefaultInterner>]>,
    distdir: Option<&'a Utf8Path>,
    phase_log: Option<(Utf8PathBuf, bool)>,
    roots: RootContext<'a>,
    merge_gate: Option<&'a MergeGate>,
    buildpkg: bool,
    /// Pre-built GPKG to extract after clean (`-k`/`-g`); Install group only
    binpkg: Option<&'a Utf8Path>,
    /// This binpkg's origin (a `binrepos.conf` entry with
    /// `verify-signature = yes`) forces cryptographic signature
    /// verification for `binpkg`, independent of whether
    /// `FEATURES=binpkg-request-signature` is set. `false` for a local
    /// `-k` reuse or when the remote repo didn't request it.
    force_verify_signature: bool,
    activity: Option<crate::activity::ActivityPkgCtx>,
}

async fn run_phase_group(opts: PhaseGroupRun<'_>) -> Result<()> {
    let setup = PackageSetup::load(&opts).await?;
    let PhaseGroupRun {
        group,
        work_dir,
        root,
        roots,
        merge_gate,
        buildpkg,
        binpkg,
        force_verify_signature,
        activity,
        ..
    } = opts;
    setup
        .run_group(GroupRun {
            group,
            work_dir,
            root,
            roots,
            merge_gate,
            buildpkg,
            binpkg,
            force_verify_signature,
            activity,
        })
        .await
}

/// What [`PackageSetup::run_group`] needs besides the setup: the group and
/// where it works. The fields are those of [`PhaseGroupRun`].
struct GroupRun<'a> {
    group: &'a PhaseGroup,
    work_dir: Option<&'a Utf8Path>,
    root: &'a Utf8Path,
    roots: RootContext<'a>,
    merge_gate: Option<&'a MergeGate>,
    buildpkg: bool,
    binpkg: Option<&'a Utf8Path>,
    force_verify_signature: bool,
    activity: Option<crate::activity::ActivityPkgCtx>,
}

/// One package ready for its phases: the configuration read and applied
///
/// [`PackageSetup::load`] fills it from the configuration on disk;
/// [`PackageSetup::run_group`] works from these fields and reads no profile,
/// `make.conf` or `repos.conf` itself.
struct PackageSetup {
    ebuild: Ebuild,
    repo: Repository,
    /// Carries the profile, `make.conf` and `package.env` variables, the bashrc
    /// hooks, the roots and the effective USE
    shell: portage_repo::EbuildShell,
    work_root: Utf8PathBuf,
    /// `FEATURES` as configured for this package
    features: std::collections::HashSet<String>,
    /// The key of the flags this package is configured to build with, before
    /// the ebuild has had a chance to change them
    build_env_key: String,
    /// Portage `EbuildBuildDir`: exclusive use of this package tree for the
    /// whole phase chain (also blocks a second concurrent `em` on the same path).
    _builddir_lock: Option<std::fs::File>,
}

impl PackageSetup {
    /// Open the repository and build the shell the package's phases run in
    async fn load(opts: &PhaseGroupRun<'_>) -> Result<Self> {
        let PhaseGroupRun {
            ebuild_path,
            cpv,
            work_dir,
            repo_override,
            root,
            use_flags,
            distdir,
            ref phase_log,
            roots,
            ..
        } = *opts;
        let RootContext {
            config_root,
            sysroot,
            eprefix,
            broot,
            self_contained_bootstrap,
            extra_path,
        } = roots;
        let path = Utf8Path::new(ebuild_path);
        let ebuild = match cpv {
            Some(cpv) => Ebuild::with_cpv(cpv.clone(), path),
            None => Ebuild::from_path(path).with_context(|| format!("loading {ebuild_path}"))?,
        };

        let repo_root = match repo_override {
            Some(r) => Utf8PathBuf::from(r),
            None => ebuild
                .repo_root()
                .ok_or_else(|| anyhow::anyhow!("cannot determine repo root from ebuild path"))?
                .to_owned(),
        };

        let repo = crate::repo_open::open(repo_root.as_std_path())
            .with_context(|| format!("opening repo at {repo_root}"))?;

        // Cross-* packages sidestep masters (they symlink into gentoo, so
        // `repo_root` already is gentoo), but plain overlays inherit a master's
        // eclasses and need its tree resolved — see `resolve_masters`.
        let repos_conf = {
            let cr = config_root.unwrap_or_else(|| Utf8Path::new("/"));
            let overlay = eprefix.map(|e| e.join("etc/portage"));
            let extra: Vec<&Utf8Path> = overlay.as_deref().into_iter().collect();
            ReposConf::load_rooted(cr, &extra).ok()
        };
        let masters = resolve_masters(&repo, &repo_root, repos_conf.as_ref());

        let work_root = match work_dir {
            Some(p) => p.to_owned(),
            None => {
                let pf = format!("{}-{}", ebuild.name(), ebuild.version());
                package_work_dir(
                    Utf8Path::new("/var/tmp/portage"),
                    root,
                    ebuild.category(),
                    &pf,
                )
            }
        };

        let builddir_lock = lock_builddir(&work_root).await;

        let master_refs: Vec<&Repository> = masters.iter().collect();
        let mut shell = repo
            .shell_with_masters(&master_refs)
            .await
            .context("creating shell")?;
        if let Some(dir) = distdir {
            shell.set_distdir(dir.to_owned());
        }
        shell.set_phase_log(phase_log.clone());

        // Profile build environment: source the make.defaults chain and make.conf
        // into the shell so phases see CHOST, CFLAGS/LDFLAGS, MULTILIB_ABIS/ABI/
        // LIBDIR_*, and the USE_EXPAND variables (PYTHON_TARGETS, …) that eclasses
        // read directly. This also resolves the profile's effective USE.
        // The config overlay (`package.use`/`bashrc` over host config) is the
        // prefix's `etc/portage` in an in-place `--local` build (`EPREFIX/etc/portage`).
        let config_overlay = (!self_contained_bootstrap)
            .then_some(eprefix)
            .flatten()
            .map(|e| e.join("etc/portage"));
        if !apply_profile_env(&mut shell, config_root, config_overlay.as_deref()).await? {
            let cr = config_root.unwrap_or_else(|| Utf8Path::new("/"));
            crate::style::warn_line!(
                "no usable profile at {cr}/etc/portage/make.profile — building without profile defaults"
            );
        }
        let key = crate::settings::Key::new(config_root, config_overlay.as_deref(), root, eprefix);
        let settings = crate::settings::cached(key, &repo).await?;
        if let Some(settings) = &settings {
            crate::settings::seed_build_shell(&mut shell, settings).await?;
        }

        // Per-package build environment: `/etc/portage/package.env` maps this package
        // to env files under `/etc/portage/env/`, sourced on top of `make.conf` so
        // FEATURES, *FLAGS, MAKEOPTS, … take effect per package. Sourced before the
        // resolved USE is applied (below) so the plan's USE wins — USE set by an env
        // file is intentionally not reflected here (a resolver-side follow-up).
        {
            let base = config_root.unwrap_or_else(|| Utf8Path::new("/"));
            let mut portage_dirs = vec![base.join("etc/portage").into_std_path_buf()];
            if let Some(overlay) = config_overlay.as_deref() {
                portage_dirs.push(overlay.as_std_path().to_path_buf());
            }
            let slot = repo
                .cache_entry(ebuild.cpv())
                .ok()
                .flatten()
                .map(|c| c.metadata.slot);
            for env_file in portage_repo::env_files_for(&portage_dirs, ebuild.cpv(), slot.as_ref())
            {
                shell
                    .source_env_file(&env_file)
                    .await
                    .with_context(|| format!("sourcing package.env file {}", env_file.display()))?;
            }
            // Package-env overrides (FEATURES/*FLAGS/…) need the same subprocess
            // visibility as the profile/make.conf sweep above.
            shell
                .export_sourced_env()
                .context("exporting package.env environment")?;
        }

        // Root model (docs/design/root-topology.md): PORTAGE_CONFIGROOT = config_root, and
        // SYSROOT/ESYSROOT = the build-against base — the real host `/` for a
        // --prefix overlay or a same-arch --root; SYSROOT = ROOT only for a
        // topology with its own build closure (--local, cross --target).
        //
        // NB: in overlay mode (target ≠ base) a package merged into the target is
        // not yet visible to later builds in the run — that needs a merged sysroot,
        // which is shelved (see docs/design/root-topology.md "Overlay support — shelved").
        let ld_library_path = build_ld_library_path(eprefix, sysroot);
        shell.set_build_roots(
            config_root,
            sysroot,
            eprefix,
            broot,
            ld_library_path.as_deref(),
        );
        shell.set_extra_path(extra_path.to_vec());
        // Like portage, env.d's PATH wins over the one em inherited, so a package
        // merged earlier in this run (llvm's /usr/lib/llvm/N/bin) is on it.
        let env_d = crate::maint::env::merged_env_d(broot.unwrap_or(Utf8Path::new("/")));
        shell.set_base_path(env_d.get("PATH").cloned());
        shell.set_terminal(crate::style::terminal_config());

        if let Some(flags) = use_flags {
            // The resolved plan's effective USE for this package overrides the
            // profile-resolved set (the sourced environment stays).
            let refs: Vec<&str> = flags.iter().map(|f| f.as_str()).collect();
            shell.set_use_flags(&refs).context("setting USE flags")?;
        } else if let Ok(Some(entry)) = repo.cache_entry(ebuild.cpv()) {
            // Standalone `em ebuild` (no resolved plan): apply the ebuild's own IUSE
            // `+` defaults on top of the profile USE, so phases see the flags the
            // merge path would compute (e.g. llvm-r1's `+llvm_slot_NN`). The full
            // resolver isn't run here, so package.use / REQUIRED_USE nuances aren't
            // reflected — this just closes the common IUSE-default gap that
            // otherwise makes standalone phase runs diverge from a real merge.
            let mut use_set: Vec<String> = shell
                .get_var("USE")
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_string)
                .collect();
            let have: std::collections::HashSet<String> = use_set.iter().cloned().collect();
            let mut added = false;
            for iuse in &entry.metadata.iuse {
                if iuse.is_enabled_default() && !have.contains(iuse.name()) {
                    use_set.push(iuse.name().to_string());
                    added = true;
                }
            }
            if added {
                let refs: Vec<&str> = use_set.iter().map(String::as_str).collect();
                shell
                    .set_use_flags(&refs)
                    .context("applying IUSE defaults for em ebuild")?;
            }
        }

        // The ebuild sees, and em acts on, the FEATURES em provides.
        let features: std::collections::HashSet<String> =
            crate::settings::export_provided_features(&mut shell, settings.as_deref())
                .await?
                .split_whitespace()
                .map(str::to_string)
                .collect();

        let flags = |name: &str| shell.get_var(name).unwrap_or_default();
        let build_env_key = portage_binpkg::build_env_key(
            &flags("CFLAGS"),
            &flags("CXXFLAGS"),
            &flags("LDFLAGS"),
            &flags("RUSTFLAGS"),
        );

        Ok(Self {
            ebuild,
            repo,
            shell,
            work_root,
            features,
            build_env_key,
            _builddir_lock: builddir_lock,
        })
    }

    /// Run `opts.group` for this package
    async fn run_group(self, opts: GroupRun<'_>) -> Result<()> {
        // The lock is bound first so that it is released last.
        let Self {
            _builddir_lock,
            mut ebuild,
            repo,
            mut shell,
            work_root,
            features,
            build_env_key,
        } = self;
        let GroupRun {
            group,
            work_dir,
            root,
            roots,
            merge_gate,
            buildpkg,
            binpkg,
            force_verify_signature,
            activity,
        } = opts;
        let config_root = roots.config_root;
        // Before this package's merge type and replacing versions, so a
        // removal on this shell does not see them.
        shell.save_profile_session();
        shell.set_merge_type(match group {
            PhaseGroup::BinpkgMerge => portage_repo::MergeType::Binary,
            PhaseGroup::BuildOnly => portage_repo::MergeType::BuildOnly,
            _ => portage_repo::MergeType::Source,
        });

        // Also for a debug `em ebuild … qmerge`, which merges without a plan.
        if group.is_merge()
            || matches!(group, PhaseGroup::Debug(p) if p.contains(&RunPhase::Qmerge))
        {
            preset_replacing_versions(&mut shell, &repo, &ebuild, root);
        }
        let merge_mode = group.is_merge();

        if let (Some(wd), Some(subs)) = (work_dir, group.clean_subs()) {
            clean_stale_tree(wd, subs, &features);
            // A new attempt starts its own log, as Portage's does; the install worker continues one.
            if !matches!(group, PhaseGroup::Install) {
                let _ = std::fs::remove_file(wd.join("build.log"));
            }
        }

        if let (Some(wd), Some(bp)) = (work_dir, binpkg) {
            // FEATURES=binpkg-request-signature, or the origin's own
            // binrepos.conf verify-signature=yes.
            let require_signature =
                features.contains("binpkg-request-signature") || force_verify_signature;
            // Where src_install would have put it: the package holds `ED`.
            let image = shell.image_ed(&ebuild, wd.as_std_path(), root.as_std_path());
            let saved = extract_binpkg(&shell, bp, &image, config_root, require_signature)?;
            if let Some(shipped) = portage_binpkg::read_ebuild(bp.as_std_path())
                .with_context(|| format!("reading the ebuild of {bp}"))?
            {
                // The shipped ebuild is used even when a saved environment
                // supplies the phases, because EAPI, FILESDIR, and the VDB
                // copy follow that text.
                let copy = wd.join(format!("{}-{}.ebuild", ebuild.name(), ebuild.version()));
                std::fs::write(copy.as_std_path(), shipped)
                    .with_context(|| format!("writing {copy}"))?;
                ebuild = Ebuild::with_cpv(ebuild.cpv().clone(), &copy);
            }
            if let Some(saved) = saved {
                // What the installing system configured stays its own. Listed
                // now, while the shell holds nothing of the package yet.
                let configured = variable_names(&mut shell, &work_root).await?;
                let shield = Shield {
                    plain: configured.clone(),
                    exported: configured,
                };
                restore_package_environment(&mut shell, &ebuild, &work_root, &saved, &shield)
                    .await
                    .with_context(|| format!("{bp} cannot be installed"))?;
            }
        }

        if group.should_restore_env()
            && let Some(wd) = work_dir
        {
            restore_worker_env(&mut shell, &ebuild, wd).await?;
        }

        let fetch_all_uri = matches!(group, PhaseGroup::FetchOnly { all_uri: true });
        let phases = group.phases();
        // The chain's outcome is held rather than propagated, so the elog dispatch
        // below runs whether it succeeded or failed — portage dispatches from a
        // `finally` (`Scheduler.py`'s `_locked_task_cleanup`) for the same reason:
        // the `ewarn`/`eerror` a phase raised on its way to dying is precisely the
        // message elog exists to preserve, and `${T}` is about to be cleaned.
        let chain_result: Result<()> = async {
            for phase in &phases {
                // In the merge chain, src_test only runs under FEATURES=test
                // (an explicit `em ebuild … test` always runs it).
                if merge_mode && *phase == RunPhase::TEST && !features.contains("test") {
                    continue;
                }

                // Serialise the merge critical section under `--jobs`: builds (compile
                // phases) run concurrently, but the qmerge — collision check, VDB
                // counter, world/profile updates — must not interleave across packages.
                // The guard is held only for this phase; non-merge phases stay parallel.
                // The in-process gate only covers tasks in this process; parallel
                // `__worker` children serialise on the flock (design Q2 — released by
                // the kernel if a worker dies).
                let mut _merge_guard = match (merge_gate, *phase) {
                    (Some(gate), RunPhase::Qmerge) => Some(gate.lock().await),
                    _ => None,
                };
                let _merge_flock = match (merge_mode, work_dir, *phase) {
                    (true, Some(wd), RunPhase::Qmerge) => Some(
                        lock_merge_flock(wd)
                            .await
                            .ok_or_else(|| anyhow!("could not acquire merge lock"))?,
                    ),
                    _ => None,
                };
                let phase_name = phase.to_string();
                let phase_started = activity.as_ref().map(|a| a.phase_enter(&phase_name));
                let phase_result = async {
                    run_one_phase(
                        &mut shell,
                        &ebuild,
                        &repo,
                        *phase,
                        &work_root,
                        root,
                        PhaseContext {
                            fetch_all_uri,
                            merge_state: _merge_guard.as_deref_mut(),
                        },
                    )
                    .await
                }
                .instrument(tracing::info_span!("phase", phase = %phase))
                .await;
                if let (Some(act), Some(started)) = (activity.as_ref(), phase_started) {
                    // Emit leave even on failure so dashboards do not stick mid-phase.
                    act.phase_leave(&phase_name, started);
                }
                phase_result?;
                drop(_merge_flock);
                drop(_merge_guard);

                // Portage runs ecompress/estrip at the tail of __dyn_install: the
                // shell still holds the docompress/dostrip lists src_install built
                // up, and everything downstream (preinst, CONTENTS, qmerge) sees
                // the final image.
                if *phase == RunPhase::INSTALL {
                    post_process_after_install(&shell, &work_root, &features)?;
                    // The package holds the image as src_install left it: a binary
                    // install runs pkg_preinst itself, on the installing system.
                    if buildpkg && group.should_buildpkg() {
                        match build_binpkg_standalone(
                            &mut shell,
                            &ebuild,
                            &work_root,
                            root,
                            &build_env_key,
                        )
                        .await
                        {
                            Ok(path) => tracing::info!("Created binary package: {path}"),
                            Err(e) if matches!(group, PhaseGroup::BuildOnly) => {
                                return Err(e.context("--buildpkgonly: creating binary package"));
                            }
                            Err(e) => {
                                tracing::warn!("--buildpkg failed for {}: {e:#}", ebuild.cpv())
                            }
                        }
                    }
                }
            }

            // Compile parent: dump the live variables for the Install worker to
            // source. Lives at work_dir top-level — the Install clean doesn't touch it.
            if group.should_dump_env() {
                let env_data = capture_variables(&mut shell, &work_root)
                    .await
                    .map_err(|e| anyhow!("capturing environment for worker-env handoff: {e}"))?;
                let env_path = work_root.join("worker-env");
                std::fs::write(env_path.as_std_path(), &env_data)
                    .with_context(|| format!("writing {env_path}"))?;
            }

            Ok(())
        }
        .await;

        // File the messages the phases left in `${T}/logging` before the build tree
        // — and with it `${T}` — goes away. This side of the split is the one that
        // still has the files, and (being the privilege-wrapped `__worker` for a
        // split build) the one that can write under `<broot>/var/log/portage`; the
        // parent picks up the `echo` module's share from the work dir afterwards.
        //
        // On success only the group that ends the chain dispatches, so a split
        // build files once (from the worker) rather than twice. A *failure* ends
        // the chain wherever it happens, so any group dispatches — otherwise a
        // compile failure in the un-wrapped parent, which never tree-drops, would
        // lose exactly the diagnostics that explain it.
        if let Some(wd) = work_dir
            && (group.should_tree_drop() || chain_result.is_err())
        {
            dispatch_elog(&shell, &ebuild, &work_root, wd, roots);
        }
        chain_result?;

        if group.should_tree_drop()
            && let Some(wd) = work_dir
        {
            drop_build_tree(wd, &features);
        }

        Ok(())
    }
}

/// Extract a binary package's image into `image_dir` and return its saved
/// environment, still compressed
///
/// Runs after the stale-tree clean, which wipes the image.
fn extract_binpkg(
    shell: &portage_repo::EbuildShell,
    bp: &Utf8Path,
    image_dir: &std::path::Path,
    config_root: Option<&Utf8Path>,
    require_signature: bool,
) -> Result<Option<Vec<u8>>> {
    std::fs::create_dir_all(image_dir)
        .with_context(|| format!("creating {}", image_dir.display()))?;

    // BINPKG_GPG_VERIFY_GPG_HOME names the keyring. The default is under the
    // config root, never the host's path for another --root/--target/--prefix.
    let verify_home = shell
        .get_var("BINPKG_GPG_VERIFY_GPG_HOME")
        .map(Utf8PathBuf::from)
        .unwrap_or_else(|| {
            config_root
                .unwrap_or(Utf8Path::new("/"))
                .join("etc/portage/gnupg")
        });
    let keyring = portage_binpkg::gpg::load_keyring_dir(verify_home.as_std_path())
        .with_context(|| format!("loading GPG verify keyring at {verify_home}"))?;
    if require_signature && keyring.is_none() {
        bail!(
            "FEATURES=binpkg-request-signature (or this binpkg's binrepos.conf verify-signature=yes) requires a GPG verify keyring at {verify_home} — run `em maint binpkg gpg-import <keyfile>` first"
        );
    }
    let policy = portage_binpkg::VerifyPolicy {
        require_signature,
        keyring: keyring.as_ref(),
    };
    portage_binpkg::extract_image(bp.as_std_path(), image_dir, policy)
        .with_context(|| format!("extracting image from {bp}"))?;
    portage_binpkg::read_environment(bp.as_std_path())
        .with_context(|| format!("reading the saved environment of {bp}"))
}

/// Install worker: take over the compile parent's shell state from `worker-env`
///
/// The ebuild is sourced for its functions, the captured variables go on top,
/// and the shell is marked sourced so that `src_install` does not re-source
/// and put the default `S` back over the restored one.
async fn restore_worker_env(
    shell: &mut portage_repo::EbuildShell,
    ebuild: &Ebuild,
    wd: &Utf8Path,
) -> Result<()> {
    let env_path = wd.join("worker-env");
    if env_path.exists() {
        shell
            .source_ebuild(ebuild)
            .await
            .context("sourcing ebuild for env restore")?;
        shell
            .source_env_file(env_path.as_std_path())
            .await
            .with_context(|| format!("restoring environment {env_path}"))?;
        shell.mark_phase_sourced(ebuild);
    }
    Ok(())
}

/// Preset `REPLACING_VERSIONS`: the installed version this merge replaces (same slot)
///
/// PMS 11.1. Read from the target root's VDB and the ebuild's SLOT.
fn preset_replacing_versions(
    shell: &mut portage_repo::EbuildShell,
    repo: &Repository,
    ebuild: &Ebuild,
    root: &Utf8Path,
) {
    let slot = repo
        .cache_entry(ebuild.cpv())
        .ok()
        .flatten()
        .map(|c| c.metadata.slot.slot.as_str().to_string())
        .unwrap_or_else(|| "0".to_string());
    let replacing = open_or_create_vdb(&vdb_root_for(root))
        .ok()
        .and_then(|vdb| vdb.find_slot_occupant(&ebuild.cpv().cpn, &slot).ok())
        .flatten()
        .map(|old| old.cpv().version.to_string())
        .unwrap_or_default();
    shell.preset_var("REPLACING_VERSIONS", &replacing);
}

/// Wipe what an earlier attempt left in the build tree before a merge starts
///
/// `run_phase` only adds to `work`, `image`, `temp` and `homedir`, so a stale
/// `${D}` would otherwise be merged. `FEATURES=keepwork` and `keeptemp` are
/// honoured; the helper shims stay.
fn clean_stale_tree(
    wd: &Utf8Path,
    subs: &[&'static str],
    features: &std::collections::HashSet<String>,
) {
    for sub in filter_clean_subs(subs, features, CleanWhen::Pre) {
        let _ = std::fs::remove_dir_all(wd.join(sub));
    }
    // The elog handoff sits at the work dir's top level, out of reach of
    // the clean above (like `build.log`). A run killed between the worker
    // writing it and the parent collecting it would otherwise have its
    // messages replayed against this merge.
    crate::elog::discard_stale_pending(wd);
}

/// Drop the build tree after a successful merge chain, keeping `build.log`
///
/// `FEATURES`: `keepwork` keeps everything, `noclean` keeps `work` and `temp`,
/// `keeptemp` keeps `temp`. `image` and `homedir` go unless `keepwork`.
fn drop_build_tree(wd: &Utf8Path, features: &std::collections::HashSet<String>) {
    let post_subs = ["work", "image", "temp", "homedir"];
    let keep = filter_clean_subs(&post_subs, features, CleanWhen::Post);
    for sub in keep {
        let _ = std::fs::remove_dir_all(wd.join(sub));
    }
    if !features.contains("keepwork") {
        let _ = std::fs::remove_file(wd.join("worker-env").as_std_path());
    }
}

/// Build the ecompress/estrip configuration from the post-`src_install`
/// shell state (docompress/dostrip accumulators, FEATURES, RESTRICT,
/// PORTAGE_COMPRESS) and run the image post-processing pass.
fn post_process_after_install(
    shell: &portage_repo::EbuildShell,
    work_root: &Utf8Path,
    features: &std::collections::HashSet<String>,
) -> Result<()> {
    // `ED` is the prefix subtree of the image (`image/${EPREFIX}`); == the image
    // dir when EPREFIX is empty. Post-process exactly what will be merged.
    let image_dir = ed_image_dir(shell, work_root);
    if !image_dir.exists() {
        return Ok(());
    }

    // docompress/dostrip path lists the install phase accumulated (PMS
    // 12.3.9/12.3.10), pushed into shared state by the Rust builtins.
    let paths = shell.install_paths();
    let to_paths =
        |v: Vec<String>| -> Vec<Utf8PathBuf> { v.into_iter().map(Utf8PathBuf::from).collect() };

    // PMS 12.3.9 defaults, then whatever the ebuild added via docompress.
    let mut compress_include = vec![
        Utf8PathBuf::from("/usr/share/doc"),
        Utf8PathBuf::from("/usr/share/info"),
        Utf8PathBuf::from("/usr/share/man"),
    ];
    compress_include.extend(to_paths(paths.compress));
    let mut compress_exclude = to_paths(paths.compress_exclude);
    if let Some(pf) = shell.get_var("PF") {
        compress_exclude.push(Utf8Path::new("/usr/share/doc").join(pf).join("html"));
    }

    let compress_cmd = shell
        .get_var("PORTAGE_COMPRESS")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "bzip2".to_string());
    let compress_flags: Vec<String> = shell
        .get_var("PORTAGE_COMPRESS_FLAGS")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-9".to_string())
        .split_whitespace()
        .map(str::to_string)
        .collect();

    // Conservative RESTRICT check: a conditional `use? ( strip )` counts as
    // restricted; the cost is only an unstripped binary.
    let restrict_strip = shell
        .get_var("RESTRICT")
        .unwrap_or_default()
        .split_whitespace()
        .any(|t| t == "strip");
    let strip = if features.contains("nostrip") {
        postprocess::StripMode::Disabled
    } else if restrict_strip {
        // dostrip <path> opts paths back in under RESTRICT=strip.
        postprocess::StripMode::Only(to_paths(paths.strip))
    } else {
        postprocess::StripMode::All
    };

    let cfg = postprocess::PostProcess {
        compress_include,
        compress_exclude,
        compress_cmd,
        compress_flags,
        strip,
        strip_exclude: to_paths(paths.strip_exclude),
        strip_cmd: shell
            .get_var("STRIP")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "strip".to_string()),
        path: shell.get_var("PATH"),
    };

    let stats = postprocess::post_process_image(&image_dir, &cfg)?;
    if stats.compressed + stats.relinked + stats.stripped > 0 {
        // debug, not info: real portage doesn't print an interactive
        // ecompress/estrip summary either — this is developer detail
        // (`-vv`/`RUST_LOG`), not something that belongs mixed into the
        // default `>>>`-style merge output.
        tracing::debug!(
            "post-install: {} file(s) compressed, {} symlink(s) retargeted, {} object(s) stripped",
            stats.compressed,
            stats.relinked,
            stats.stripped
        );
    }
    Ok(())
}

struct PhaseContext<'a> {
    fetch_all_uri: bool,
    merge_state: Option<&'a mut MergeBatchState>,
}

async fn run_one_phase(
    shell: &mut portage_repo::EbuildShell,
    ebuild: &Ebuild,
    repo: &Repository,
    phase: RunPhase,
    work_root: &Utf8Path,
    root: &Utf8Path,
    context: PhaseContext<'_>,
) -> Result<()> {
    match phase {
        RunPhase::Fetch => run_fetch(shell, ebuild, repo, work_root, context.fetch_all_uri).await,
        RunPhase::Clean => run_clean(work_root),
        RunPhase::Qmerge => run_merge(shell, ebuild, work_root, root, context.merge_state).await,
        RunPhase::Ebuild(p) => {
            // PMS: pkg_pretend takes no part in environment saving, so nothing
            // it sets may reach pkg_setup. An ebuild known not to define it
            // keeps the shell, and with it the sourcing, as it is. A restored
            // binary package may define the function when the tree cache does not.
            let defines_pretend = phase == RunPhase::PRETEND
                && (shell.defines_function("pkg_pretend")
                    || repo
                        .cache_entry(ebuild.cpv())
                        .ok()
                        .flatten()
                        .is_none_or(|e| e.metadata.defined_phases.contains(&p)));
            let session = defines_pretend.then(|| shell.save_session());
            let result = shell
                .run_phase(
                    ebuild,
                    p.as_str(),
                    work_root.as_std_path(),
                    root.as_std_path(),
                )
                .await
                .context(PhaseFailed(phase.to_string()));
            if let Some(session) = session {
                shell.restore_session(session);
            }
            result
        }
    }
}

/// A failed ebuild phase, as context on its error, so a caller can tell which phase it was
#[derive(Debug)]
pub(crate) struct PhaseFailed(pub(crate) String);

impl std::fmt::Display for PhaseFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "phase {} failed", self.0)
    }
}

/// The build log of a failed build, as context on its error
#[derive(Debug)]
pub(crate) struct BuildLog(pub(crate) Utf8PathBuf);

impl std::fmt::Display for BuildLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "build log: {}", self.0)
    }
}

/// Append one plain-text line to a phase log, matching `run_phase`'s own
/// create-parent-dirs-then-append pattern (`portage-repo`'s
/// `EbuildShell::run_phase`) — for native (non-subshell) status lines like
/// `run_fetch`'s that never go through that pty tee.
fn append_log_line(path: &Utf8Path, line: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path.as_std_path())
        .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes()));
}

async fn run_fetch(
    shell: &mut portage_repo::EbuildShell,
    ebuild: &Ebuild,
    repo: &Repository,
    work_root: &Utf8Path,
    // `-F`/`--fetch-all-uri`: resolve every SRC_URI entry regardless of USE.
    fetch_all_uri: bool,
) -> Result<()> {
    // Read SRC_URI from the live shell. In a merge run the ebuild is already
    // sourced (the `pretend` phase ran first), so avoid re-sourcing here: doing
    // so over an already-sourced shell no-ops the eclasses (their include guards
    // are set) and would drop their global-scope effects (e.g. gnome.org's
    // custom `S`). Only source when running `fetch` standalone (nothing sourced
    // yet), where there are no later phases to disturb.
    if !shell.is_phase_sourced(ebuild) {
        shell
            .source_ebuild(ebuild)
            .await
            .context("sourcing ebuild")?;
    }
    shell.set_a_from_src_uri();

    let src_uri_str = shell.get_var("SRC_URI").unwrap_or_default();
    let distdir = Utf8PathBuf::from(
        shell
            .get_var("DISTDIR")
            .unwrap_or_else(|| "/var/cache/distfiles".into()),
    );

    if src_uri_str.trim().is_empty() {
        tracing::info!("fetch: nothing to fetch (SRC_URI is empty)");
        return Ok(());
    }

    let entries = SrcUriEntry::parse(&src_uri_str).context("parsing SRC_URI")?;

    let use_flags: HashSet<String> = shell
        .get_var("USE")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();

    let gentoo_mirrors = gentoo_mirrors_list(shell);
    let resolver = DistfileResolver::from_repo(repo, gentoo_mirrors).context("loading mirrors")?;
    let restrict_gate = RestrictGate::from_restrict(
        &RestrictExpr::parse(&shell.get_var("RESTRICT").unwrap_or_default()).unwrap_or_default(),
    );
    let distfiles = if fetch_all_uri {
        resolver.resolve_all_with(&entries, restrict_gate)
    } else {
        resolver.resolve_with(&entries, &use_flags, restrict_gate)
    };

    if distfiles.is_empty() {
        tracing::info!("fetch: nothing to fetch");
        return Ok(());
    }

    let manifest_path = ebuild
        .path()
        .parent()
        .map(|p| p.join("Manifest"))
        .filter(|p| p.exists());
    let manifest = match manifest_path {
        Some(ref p) => {
            let raw = std::fs::read_to_string(p).context("reading Manifest")?;
            Manifest::parse(&raw).context("parsing Manifest")?
        }
        None => Manifest { entries: vec![] },
    };

    let (fetch_cmd, resume_cmd) = read_fetch_commands(shell);
    let config = FetchConfig::from_make_conf(fetch_cmd, resume_cmd);
    let ro_distdirs: Vec<Utf8PathBuf> = shell
        .get_var("PORTAGE_RO_DISTDIRS")
        .unwrap_or_default()
        .split_whitespace()
        .map(Utf8PathBuf::from)
        .collect();
    let fetcher = Fetcher::new(distdir.clone(), config)
        .with_ro_distdirs(ro_distdirs)
        .with_restrict(restrict_gate);

    std::fs::create_dir_all(distdir.as_std_path())
        .with_context(|| format!("creating distdir {distdir}"))?;

    let results = fetcher.fetch_all(&distfiles, &manifest).await;

    // A SRC_URI naming the same file more than once currently produces one
    // `Distfile`/result per URI, not per filename (a separate, pre-existing
    // bug in `DistfileResolver::resolve`/`resolve_all`, not fixed here — see
    // `resolve_uri_map`'s own doc comment). Render each filename's outcome
    // once rather than once per underlying URI.
    //
    // Real portage's own fetch check reports each distfile via `ebegin`/
    // `eend` — a colored `" * "` line ending in a right-aligned `"[ ok ]"`/
    // `"[ !! ]"` bracket, not a log line. `crate::style::estatus_line`
    // renders that same shape in one shot instead of real portage's
    // separate begin-now/finish-later calls (see its own doc comment).
    //
    // Fetch runs outside `run_phase`'s pty tee, so it must honour
    // `phase_output_quiet` itself: under `--jobs N` (`N > 1`) these lines
    // would otherwise print straight to the console with no coordination
    // against the persistent `Jobs: …` status line, garbling both.
    let width = crate::style::term_width();
    let ansi = crate::diag::stderr_wants_color();
    let quiet = shell.phase_output_quiet();
    let log_path = shell.phase_log_path().map(Utf8Path::to_owned);
    let report_fetch_line = |msg: &str, ok: bool| {
        if quiet {
            if let Some(log) = &log_path {
                append_log_line(log, &crate::style::estatus_line(msg, ok, width, false));
            }
        } else {
            eprintln!("{}", crate::style::estatus_line(msg, ok, width, ansi));
        }
    };
    let mut seen = std::collections::HashSet::new();
    let mut any_failed = false;
    let mut any_restricted = false;
    for (df, result) in results {
        if !seen.insert(df.filename.clone()) {
            continue;
        }
        let msg = format!("fetch: {}", df.filename);
        match result {
            Ok(FetchStatus::AlreadyPresent | FetchStatus::Downloaded) => {
                report_fetch_line(&msg, true);
            }
            Ok(FetchStatus::FetchRestricted) => {
                report_fetch_line(&msg, false);
                crate::style::error_line!("{} is fetch-restricted (RESTRICT=fetch)", df.filename);
                any_restricted = true;
            }
            Err(e) => {
                report_fetch_line(&msg, false);
                crate::style::error_line!("{} failed: {e}", df.filename);
                any_failed = true;
            }
        }
    }

    if any_restricted || any_failed {
        shell
            .run_phase(ebuild, "nofetch", work_root.as_std_path(), Path::new("/"))
            .await
            .context("pkg_nofetch failed")?;
    }

    if any_failed {
        bail!("one or more distfiles could not be fetched");
    }
    Ok(())
}

/// Refuse the merge when another installed package owns one of `planned`'s paths
fn check_collisions(
    planned: &[ContentsEntry],
    vdb: &Vdb,
    index: Option<&OwnershipIndex>,
    replaced: Option<&portage_atom::Cpv>,
) -> Result<()> {
    let collisions = match index {
        Some(index) => index.find_collisions(planned, replaced),
        None => vdb
            .find_collisions(planned, replaced)
            .context("collision check failed")?,
    };
    if collisions.is_empty() {
        return Ok(());
    }
    for c in &collisions {
        crate::style::warn_line!("collision: {} is already owned by {}", c.path, c.owner);
    }
    bail!(
        "{} file collision(s) detected — aborting merge",
        collisions.len()
    );
}

/// Record the merged package in the VDB, with its ebuild and its environment
/// as it was before `pkg_preinst`
fn register_merged(
    vdb: &Vdb,
    ebuild: &Ebuild,
    env: EbuildEnv,
    contents: Vec<ContentsEntry>,
    size: u64,
    image_dir: &Utf8Path,
    env_dump: &std::result::Result<Vec<u8>, String>,
) -> Result<(InstalledPackage, MergeSpec)> {
    let build_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let counter = vdb.next_counter()?;
    let elf = crate::elfscan::scan_image(image_dir);
    let spec = merge_spec_from_env(
        env,
        ebuild.cpv().clone(),
        contents,
        elf,
        size,
        build_time,
        counter,
    );
    let installed = vdb.register(&spec)?;

    // Copy the ebuild into the VDB entry as `<PF>.ebuild`, as portage does.
    let pf = format!("{}-{}", ebuild.name(), ebuild.version());
    let ebuild_dest = installed.path().join(format!("{pf}.ebuild"));
    if let Err(e) = std::fs::copy(ebuild.path(), ebuild_dest.as_std_path()) {
        crate::style::warn_line!("could not copy ebuild into VDB: {e}");
    }

    if let Ok(data) = env_dump
        && let Err(e) = write_environment_bz2(&installed, data)
    {
        crate::style::warn_line!("could not write environment.bz2: {e}");
    }

    // debug, not info: this is internal VDB bookkeeping (the counter), and
    // at info level it was rendered with the enclosing `phase{phase="qmerge"}:`
    // span label leaking straight into default output — real portage has no
    // equivalent line at all in normal mode.
    tracing::debug!(
        "merge: {}/{}-{} registered (counter={counter})",
        ebuild.category(),
        ebuild.name(),
        ebuild.version()
    );
    Ok((installed, spec))
}

/// Tell the user which config files were installed under a `._cfg` name
fn report_protected(protected: &[Utf8PathBuf]) {
    if protected.is_empty() {
        return;
    }
    println!();
    crate::style::einfo_line!(
        "{} protected config file(s) were installed with a ._cfg name.",
        protected.len()
    );
    crate::style::einfo_line!("Run `em dispatch` (dispatch-conf) or `em etc` to merge them:");
    for p in protected {
        crate::style::einfo_line!("  {p}");
    }
}

async fn run_merge(
    shell: &mut portage_repo::EbuildShell,
    ebuild: &Ebuild,
    work_root: &Utf8Path,
    root: &Utf8Path,
    mut merge_state: Option<&mut MergeBatchState>,
) -> Result<()> {
    let temp_dir = work_root.join("temp");
    std::fs::create_dir_all(temp_dir.as_std_path()).context("creating temp dir")?;

    // Already sourced in an earlier phase of this shell — do not re-source
    // (can drop eclass IUSE contributions; matches `run_fetch`).
    if !shell.is_phase_sourced(ebuild) {
        shell
            .source_ebuild(ebuild)
            .await
            .context("sourcing ebuild")?;
    }
    shell.apply_iuse_effective();
    let env = shell.collect_env();

    let env_dump = capture_environment(shell, work_root).await;

    let vdb_root = vdb_root_for(root);
    let vdb = open_or_create_vdb(&vdb_root)?;

    let slot_main = env.slot_main().to_owned();
    // The slot occupant (if any) is the package being replaced — its files are
    // exempt from collision detection and it is unmerged after the new content
    // lands. This includes a same-cpv reinstall (emerge's default for a
    // requested atom): a self-replace whose old/new CONTENTS match, so the
    // unmerge removes nothing but the own-file collision exemption still applies.
    let old_pkg = vdb
        .find_slot_occupant(&ebuild.cpv().cpn, &slot_main)
        .context("slot conflict query failed")?;

    // The prefix subtree of the image (`ED = image/${EPREFIX}`) goes into the
    // merge root (`EROOT`); identity when EPREFIX is empty.
    let image_dir = shell.image_ed(ebuild, work_root.as_std_path(), root.as_std_path());
    let image_dir = Utf8PathBuf::try_from(image_dir).context("image path is not UTF-8")?;
    let cp = ConfigProtect::from_shell(shell);
    let rewrite_d = rewrite_d_symlinks(&env);

    // Collisions are judged before pkg_preinst runs and before a single file
    // is written: an abort must leave the root as it was. As in Portage, what
    // pkg_preinst adds to the image afterwards is not checked.
    let planned = walk_image(
        &image_dir,
        &work_root.join("image"),
        root,
        &cp,
        rewrite_d,
        Walk::Scan { digests: false },
    )?
    .contents;
    let exclude_cpv = old_pkg.as_ref().map(|p| p.cpv().clone());
    let mut ownership_index = if let Some(state) = merge_state.as_deref_mut() {
        state.take_or_build(root, &vdb)?
    } else {
        None
    };
    check_collisions(
        &planned,
        &vdb,
        ownership_index.as_ref(),
        exclude_cpv.as_ref(),
    )?;

    shell
        .run_phase(
            ebuild,
            "preinst",
            work_root.as_std_path(),
            root.as_std_path(),
        )
        .await
        .context("pkg_preinst failed")?;

    let WalkResult {
        contents,
        size,
        protected,
    } = walk_image(
        &image_dir,
        &work_root.join("image"),
        root,
        &cp,
        rewrite_d,
        Walk::Merge,
    )?;

    let preserve_is_local = merge_state.is_none();
    let mut local_preserve =
        preserve_is_local.then(|| preserve_libs::MergePreserveState::load(root, &vdb));
    let preserve = if let Some(state) = merge_state.as_deref_mut() {
        state.preserve_mut(root, &vdb)
    } else {
        local_preserve
            .as_mut()
            .expect("local preserve state initialized")
    };
    let mut local_preserve_finished = false;
    let result: Result<()> = async {
        if let Some(ref old) = old_pkg {
            let (graph, registry) = preserve.graph_and_registry(old.cpv());
            // The old occupant's pkg_prerm/pkg_postrm run on this same shell, from
            // a different ebuild path — if it shares an eclass with `ebuild` (the
            // package actually being installed), `inherit`'s dedup list *and* the
            // eclass's own include guard would otherwise treat it as
            // already-sourced on the way back to pkg_postinst, silently dropping
            // that eclass's IUSE/RDEPEND/etc. contribution (found live: awk-4's
            // reinstall losing app-alternatives.eclass's `mawk` IUSE this way).
            let session = shell.save_session();
            unmerge_slot_occupant(UnmergeSlotOccupant {
                shell,
                old_pkg: old,
                work_root,
                root,
                vdb: &vdb,
                new_contents: &contents,
                new_version: &ebuild.cpv().version,
                graph,
                registry,
            })
            .await?;
            shell.restore_session(session);
            preserve.package_removed(old.cpv());
            if let Some(index) = ownership_index.as_mut() {
                index.remove_package(old.cpv());
            }
        }

        let (installed, spec) =
            register_merged(&vdb, ebuild, env, contents, size, &image_dir, &env_dump)?;
        preserve.package_added(&installed);
        if let Some(index) = ownership_index.as_mut() {
            index.add_package(&installed, &spec.contents);
            index.refresh(&vdb);
        }
        if preserve_is_local {
            preserve.finish();
            local_preserve_finished = true;
        }

        report_protected(&protected);

        shell
            .run_phase(
                ebuild,
                "postinst",
                work_root.as_std_path(),
                root.as_std_path(),
            )
            .await
            .context("pkg_postinst failed")?;

        // A later pkg_prerm/pkg_postrm must see what pkg_preinst and
        // pkg_postinst set, so the saved environment is refreshed here.
        if let Ok(ref data) = capture_environment(shell, work_root).await
            && let Err(e) = write_environment_bz2(&installed, data)
        {
            crate::style::warn_line!("could not update environment.bz2: {e}");
        }

        Ok(())
    }
    .await;

    if preserve_is_local && !local_preserve_finished {
        preserve.finish();
    }
    if result.is_ok()
        && let Some(state) = merge_state
        && let Some(index) = ownership_index
    {
        state.put(&vdb, index);
    }
    result
}

/// Inputs for removing an installed package, in place or with `-C`
///
/// `new_contents` is empty for a full removal. `old_work_root` is a scratch
/// directory the caller owns. `replaced_by` is applied after the saved
/// environment is restored, so a value saved with it cannot overwrite it.
struct UnmergePackage<'a> {
    shell: &'a mut portage_repo::EbuildShell,
    old_pkg: &'a InstalledPackage,
    old_work_root: &'a Utf8Path,
    root: &'a Utf8Path,
    vdb: &'a Vdb,
    new_contents: &'a [ContentsEntry],
    replaced_by: Option<&'a portage_atom::Version>,
    graph: &'a preserve_libs::LinkGraph,
    registry: &'a mut preserve_libs::PreservedLibsRegistry,
}

/// Remove `old_pkg`: `pkg_prerm`, delete its unique files, unregister, then
/// `pkg_postrm`. A slot replace passes `replaced_by`; `-C` passes none.
async fn unmerge_package(u: UnmergePackage<'_>) -> Result<()> {
    let UnmergePackage {
        shell,
        old_pkg,
        old_work_root,
        root,
        vdb,
        new_contents,
        replaced_by,
        graph,
        registry,
    } = u;
    // The shield below is the names still in the shell. Start from the
    // configured shell so the previous package's functions are not among them.
    shell.restore_profile_session();
    let old_pn = old_pkg.cpv().cpn.package.as_ref();
    let old_pvr = old_pkg.cpv().version.to_string();
    let old_pf = format!("{old_pn}-{old_pvr}");

    std::fs::create_dir_all(old_work_root.join("temp").as_std_path())
        .context("creating old work root")?;

    // `run_merge` copies the ebuild into the VDB entry itself as `<PF>.ebuild`
    // (see the `std::fs::copy` next to `write_environment_bz2`), so this is
    // reliably present for any cleanly-merged package — no need to re-derive
    // a repo-relative path from `old_pkg.category()`, which for a
    // cross-derived package is the virtual alias identity
    // (`cross-<tuple>`), never a real on-disk category: that always missed,
    // forcing every cross-category replace through the `environment.bz2`
    // fallback below unconditionally.
    //
    // Copied (not sourced in place) into `old_work_root`, which outlives
    // `vdb.unregister()` below: pkg_postrm runs *after* unregister removes
    // the VDB directory, so sourcing straight from `old_pkg.path()` would
    // work for pkg_prerm but then fail for pkg_postrm with an I/O error once
    // its source file is gone.
    let old_ebuild_src = old_pkg.path().join(format!("{old_pf}.ebuild"));
    let old_ebuild_path = old_work_root.join(format!("{old_pf}.ebuild"));

    // The VDB already has this package's authoritative Cpv (`old_pkg.cpv()`),
    // which for a cross-derived package is the virtual identity
    // (`cross-<tuple>/gcc-...`) it was registered under — `Ebuild::from_path`
    // would instead re-derive CATEGORY from `old_ebuild_path`'s on-disk
    // directory name, recovering the wrong (real, not virtual) category.
    let old_ebuild =
        if std::fs::copy(old_ebuild_src.as_std_path(), old_ebuild_path.as_std_path()).is_ok() {
            Some(Ebuild::with_cpv(old_pkg.cpv().clone(), &old_ebuild_path))
        } else {
            None
        };

    // Stage environment.bz2 *before* unregister deletes the VDB directory, so
    // pkg_postrm can still run when the ebuild copy is missing.
    let staged_env = if old_ebuild.is_none() {
        stage_env_bz2(old_pkg, old_work_root)
    } else {
        None
    };
    if old_ebuild.is_none() && staged_env.is_none() {
        crate::style::warn_line!(
            "old ebuild not found at {old_ebuild_src} and no environment.bz2 — skipping pkg_prerm/pkg_postrm"
        );
    }

    let old_sourced = match &old_ebuild {
        Some(e) => {
            // What the package's own phases set when it was installed. It was
            // saved on this system, so its plain variables go in as they are;
            // an exported one yields to what this shell already exports.
            // Without a saved environment the ebuild copy is sourced instead.
            let env_file = old_pkg.path().join("environment.bz2");
            let restored = match std::fs::read(env_file.as_std_path()) {
                Ok(saved) => {
                    async {
                        let shield = Shield {
                            plain: HashSet::new(),
                            exported: variable_names(shell, old_work_root).await?,
                        };
                        restore_package_environment(shell, e, old_work_root, &saved, &shield).await
                    }
                    .await
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(anyhow!("reading {env_file}: {e}")),
            };
            match restored {
                Ok(()) => {
                    // The phases see the USE the package was built with, not today's configuration.
                    let recorded = old_pkg.use_flags().unwrap_or_default();
                    let recorded: Vec<&str> = recorded.iter().map(|f| f.as_str()).collect();
                    shell
                        .set_use_flags(&recorded)
                        .context("setting the recorded USE")?;
                    if let Some(version) = replaced_by {
                        shell.preset_var("REPLACED_BY_VERSION", &version.to_string());
                    }
                    shell
                        .run_phase(e, "prerm", old_work_root.as_std_path(), root.as_std_path())
                        .await
                        .context("pkg_prerm failed")?;
                    true
                }
                // As Portage does: the removal goes on without its phases, and
                // the user is told how to get them to run.
                Err(error) => {
                    crate::style::error_line!(
                        "pkg_prerm and pkg_postrm of {} were not run: {error:#}",
                        old_pkg.cpv()
                    );
                    crate::style::error_line!(
                        "Removing {env_file} beforehand makes them run from {old_pf}.ebuild \
                         next to it, with the eclasses of the current repository."
                    );
                    false
                }
            }
        }
        None => match &staged_env {
            Some(env_file) => {
                try_run_phase_from_env_file(
                    shell,
                    "prerm",
                    old_work_root,
                    root,
                    env_file,
                    replaced_by,
                )
                .await
            }
            None => false,
        },
    };

    let old_contents = old_pkg.contents().context("reading old CONTENTS")?;

    // preserve-libs (portage's FEATURES=preserve-libs): never physically
    // delete a shared library some other still-installed object's
    // NEEDED.ELF.2 genuinely requires and that nothing else provides. See
    // `preserve_libs` module doc. Normal merges retain and update the
    // graph/registry across the batch; standalone removals share one pair.
    let preserving = shell
        .get_var("FEATURES")
        .is_some_and(|f| f.split_whitespace().any(|t| t == "preserve-libs"));
    let to_preserve = if preserving {
        preserve_libs::find_libs_to_preserve(graph, old_pkg, &old_contents)
    } else {
        Vec::new()
    };
    // Slot replace: files the incoming package already owns (or will leave
    // on disk via remove_old_unique_files) must not enter the preserved-libs
    // registry — they are not orphaned.
    let new_paths: HashSet<&Utf8PathBuf> = new_contents.iter().map(|e| &e.path).collect();
    let to_preserve: Vec<_> = to_preserve
        .into_iter()
        .filter_map(|mut e| {
            if new_paths.contains(&e.path) {
                return None;
            }
            if e.soname_symlink
                .as_ref()
                .is_some_and(|s| new_paths.contains(s))
            {
                e.soname_symlink = None;
            }
            Some(e)
        })
        .collect();
    let preserve_paths: HashSet<Utf8PathBuf> = to_preserve
        .iter()
        .flat_map(|e| std::iter::once(e.path.clone()).chain(e.soname_symlink.clone()))
        .collect();
    if !to_preserve.is_empty() {
        preserve_libs::report_preserved(old_pkg.cpv(), &to_preserve, vdb);
    }
    registry.register(
        old_pkg.cpv(),
        &old_pkg.slot_raw().unwrap_or_default(),
        old_pkg.counter().ok().flatten().unwrap_or(0),
        preserve_paths.iter().cloned().collect(),
    );

    remove_old_unique_files(&old_contents, new_contents, &preserve_paths, root);

    vdb.unregister(old_pkg)
        .context("unregistering old package")?;

    if old_sourced {
        match &old_ebuild {
            Some(e) => {
                shell
                    .run_phase(e, "postrm", old_work_root.as_std_path(), root.as_std_path())
                    .await
                    .context("pkg_postrm failed")?;
            }
            None => {
                if let Some(env_file) = &staged_env {
                    let _ = try_run_phase_from_env_file(
                        shell,
                        "postrm",
                        old_work_root,
                        root,
                        env_file,
                        replaced_by,
                    )
                    .await;
                }
            }
        }
    }

    // Both removal phases have run; file what they said before the caller
    // deletes the scratch tree they said it in.
    dispatch_unmerge_elog(shell, old_pkg.cpv(), old_work_root, root);

    Ok(())
}

/// `graph`/`registry` are supplied by the caller. A normal merge keeps them
/// in its run-scoped state; a standalone replacement has one occupant only.
struct UnmergeSlotOccupant<'a> {
    shell: &'a mut portage_repo::EbuildShell,
    old_pkg: &'a InstalledPackage,
    work_root: &'a Utf8Path,
    root: &'a Utf8Path,
    vdb: &'a Vdb,
    new_contents: &'a [ContentsEntry],
    new_version: &'a portage_atom::Version,
    graph: &'a preserve_libs::LinkGraph,
    registry: &'a mut preserve_libs::PreservedLibsRegistry,
}

async fn unmerge_slot_occupant(u: UnmergeSlotOccupant<'_>) -> Result<()> {
    let UnmergeSlotOccupant {
        shell,
        old_pkg,
        work_root,
        root,
        vdb,
        new_contents,
        new_version,
        graph,
        registry,
    } = u;
    let old_pn = old_pkg.cpv().cpn.package.as_ref();
    let old_pvr = old_pkg.cpv().version.to_string();
    let old_pf = format!("{old_pn}-{old_pvr}");
    let old_work_root = work_root
        .parent()
        .unwrap_or(work_root)
        .join(format!("{old_pf}.old"));

    unmerge_package(UnmergePackage {
        shell,
        old_pkg,
        old_work_root: &old_work_root,
        root,
        vdb,
        new_contents,
        replaced_by: Some(new_version),
        graph,
        registry,
    })
    .await?;
    let _ = std::fs::remove_dir_all(old_work_root.as_std_path());
    Ok(())
}

/// Standalone removal for `-C`/`--unmerge` (`emerge.rs::unmerge_atoms`): no
/// replacement and no active install to derive a sibling scratch dir from,
/// so the scratch tree is `<work_base>/<root-key>/<category>/<pf>.unmerge`.
/// Reuses [`unmerge_package`] with an empty `new_contents`, so every file the
/// package owns is removed (except any preserve-libs finds still in use).
///
/// `graph`/`registry`: built/loaded once by the caller for the *whole*
/// removal batch (all atoms matched on the command line, not just
/// `old_pkg`) — see `preserve_libs::build_link_graph`'s doc for why a
/// multi-atom batch needs one shared graph, not one per package.
pub async fn unmerge_standalone(
    shell: &mut portage_repo::EbuildShell,
    old_pkg: &InstalledPackage,
    work_base: &Utf8Path,
    root: &Utf8Path,
    vdb: &Vdb,
    graph: &preserve_libs::LinkGraph,
    registry: &mut preserve_libs::PreservedLibsRegistry,
) -> Result<()> {
    let old_work_root = package_work_dir(
        work_base,
        root,
        old_pkg.category(),
        &format!("{}.unmerge", old_pkg.pf()),
    );

    unmerge_package(UnmergePackage {
        shell,
        old_pkg,
        old_work_root: &old_work_root,
        root,
        vdb,
        new_contents: &[],
        replaced_by: None,
        graph,
        registry,
    })
    .await?;
    let _ = std::fs::remove_dir_all(old_work_root.as_std_path());
    Ok(())
}

/// Runs `pkg_info` from the ebuild and saved environment of an installed package.
pub async fn run_installed_info(
    shell: &mut portage_repo::EbuildShell,
    pkg: &InstalledPackage,
    work_root: &Utf8Path,
    root: &Utf8Path,
) -> Result<()> {
    let pf = pkg.pf();
    let source = pkg.path().join(format!("{pf}.ebuild"));
    std::fs::create_dir_all(work_root.join("temp").as_std_path())
        .with_context(|| format!("creating {work_root}"))?;
    let path = work_root.join(format!("{pf}.ebuild"));
    std::fs::copy(source.as_std_path(), path.as_std_path())
        .with_context(|| format!("no ebuild found at {source}"))?;
    let ebuild = Ebuild::with_cpv(pkg.cpv().clone(), &path);
    let env_file = pkg.path().join("environment.bz2");
    match std::fs::read(env_file.as_std_path()) {
        Ok(saved) => {
            let shield = Shield {
                plain: HashSet::new(),
                exported: variable_names(shell, work_root).await?,
            };
            restore_package_environment(shell, &ebuild, work_root, &saved, &shield).await?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow!("reading {env_file}: {e}")),
    }
    let recorded = pkg.use_flags().unwrap_or_default();
    let recorded: Vec<&str> = recorded.iter().map(|flag| flag.as_str()).collect();
    shell
        .set_use_flags(&recorded)
        .context("setting the recorded USE")?;
    shell
        .run_phase(&ebuild, "info", work_root.as_std_path(), root.as_std_path())
        .await
        .context("pkg_info failed")
}

/// Decompress `environment.bz2` from the VDB into `work_root/temp/` so
/// prerm/postrm can both use it after the VDB directory is removed.
fn stage_env_bz2(pkg: &InstalledPackage, work_root: &Utf8Path) -> Option<Utf8PathBuf> {
    let env_bz2 = pkg.path().join("environment.bz2");
    if !env_bz2.exists() {
        return None;
    }
    let temp_dir = work_root.join("temp");
    if let Err(e) = std::fs::create_dir_all(temp_dir.as_std_path()) {
        crate::style::warn_line!("could not create {temp_dir}: {e}");
        return None;
    }
    let temp_env = temp_dir.join("environment.old");
    let compressed = match std::fs::read(env_bz2.as_std_path()) {
        Ok(d) => d,
        Err(e) => {
            crate::style::warn_line!("could not read environment.bz2: {e}");
            return None;
        }
    };
    let decompressed = match decompress_bzip2(&compressed) {
        Ok(d) => d,
        Err(e) => {
            crate::style::warn_line!("could not decompress environment.bz2: {e}");
            return None;
        }
    };
    if let Err(e) = std::fs::write(temp_env.as_std_path(), &decompressed) {
        crate::style::warn_line!("could not write temp environment: {e}");
        return None;
    }
    Some(temp_env)
}

/// Run `pkg_prerm` / `pkg_postrm` from a previously staged environment dump
async fn try_run_phase_from_env_file(
    shell: &mut portage_repo::EbuildShell,
    phase: &str,
    work_root: &Utf8Path,
    root: &Utf8Path,
    env_file: &Utf8Path,
    replaced_by: Option<&portage_atom::Version>,
) -> bool {
    let source_cmd = format!(". '{}'", env_file.as_str().replace('\'', "'\\''"));
    if shell.run_string(&source_cmd).await.is_err() {
        crate::style::warn_line!("could not source saved environment");
        return false;
    }

    // The saved file carries the directories, phase and roots of the build that wrote it.
    if let Err(e) = shell
        .prepare_saved_phase(phase, work_root.as_std_path(), root.as_std_path())
        .await
    {
        crate::style::warn_line!("could not set up {phase} from the saved environment: {e}");
        return false;
    }
    if let Some(version) = replaced_by {
        shell.preset_var("REPLACED_BY_VERSION", &version.to_string());
    }

    let func = match phase {
        "prerm" => "pkg_prerm",
        "postrm" => "pkg_postrm",
        other => other,
    };

    // The phase function is entirely optional (PMS: an ebuild need not
    // define pkg_prerm/pkg_postrm at all) — guard the call so a package
    // that simply never defined it doesn't produce a spurious "command
    // not found" for a hook nothing was ever supposed to run. REPLACED_BY_VERSION
    // is set after `prepare_saved_phase` exported the rest.
    if let Err(e) = shell
        .run_string(&format!(
            "if declare -F '{func}' >/dev/null 2>&1; then \
             export REPLACED_BY_VERSION; \
             {func}; \
             fi"
        ))
        .await
    {
        crate::style::warn_line!("{func} from environment.bz2 failed: {e}");
    }

    true
}

/// Resolve a CONTENTS/image path under `root`, rejecting absolute segments and
/// `..` components that would escape the intended merge root.
fn safe_dest_under(root: &Utf8Path, path: &Utf8Path) -> Result<Utf8PathBuf> {
    let rel = path.strip_prefix("/").unwrap_or(path);
    for c in rel.components() {
        match c {
            camino::Utf8Component::Normal(_) | camino::Utf8Component::CurDir => {}
            _ => {
                bail!("unsafe path escapes root {root}: {path}");
            }
        }
    }
    Ok(root.join(rel))
}

fn remove_old_unique_files(
    old_contents: &[ContentsEntry],
    new_contents: &[ContentsEntry],
    preserve: &HashSet<Utf8PathBuf>,
    root: &Utf8Path,
) {
    let new_paths: HashSet<&Utf8PathBuf> = new_contents.iter().map(|e| &e.path).collect();

    for entry in old_contents.iter().rev() {
        if new_paths.contains(&entry.path) || preserve.contains(&entry.path) {
            continue;
        }
        let dest = match safe_dest_under(root, &entry.path) {
            Ok(d) => d,
            Err(e) => {
                crate::style::warn_line!("skipping unsafe CONTENTS path: {e:#}");
                continue;
            }
        };

        match entry.kind {
            ContentsKind::Obj | ContentsKind::Sym => {
                if (dest.exists() || std::fs::symlink_metadata(dest.as_std_path()).is_ok())
                    && let Err(e) = std::fs::remove_file(dest.as_std_path())
                {
                    crate::style::warn_line!("could not remove {dest}: {e}");
                }
            }
            ContentsKind::Dir => {
                let _ = std::fs::remove_dir(dest.as_std_path());
            }
            _ => {}
        }
    }
}

fn run_clean(work_root: &Utf8Path) -> Result<()> {
    if work_root.exists() {
        std::fs::remove_dir_all(work_root).with_context(|| format!("cleaning {work_root}"))?;
        println!("clean: removed {work_root}");
    } else {
        println!("clean: {work_root} does not exist, nothing to do");
    }
    Ok(())
}

/// Set a symlink's own atime/mtime
///
/// `std::fs` always follows symlinks, so we go through `utimensat(AT_SYMLINK_NOFOLLOW)`.
/// Best-effort: failures are ignored, matching the regular-file mtime path.
fn set_symlink_times(path: &Utf8Path, meta: &std::fs::Metadata) {
    use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
    let to_ts = |t: std::io::Result<std::time::SystemTime>| -> Timespec {
        let d = t
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .unwrap_or_default();
        Timespec {
            tv_sec: d.as_secs() as i64,
            tv_nsec: d.subsec_nanos() as i64,
        }
    };
    let times = Timestamps {
        last_access: to_ts(meta.accessed()),
        last_modification: to_ts(meta.modified()),
    };
    let _ = utimensat(CWD, path.as_str(), &times, AtFlags::SYMLINK_NOFOLLOW);
}

/// What a pass over the image does besides listing it
#[derive(Clone, Copy, PartialEq, Eq)]
enum Walk {
    /// List only: nothing under the destination is created or changed.
    /// `digests` reads every file for its checksum; leave it off when only
    /// the paths matter.
    Scan { digests: bool },
    /// List and install into the destination
    Merge,
}

/// Result of a pass over the image
struct WalkResult {
    contents: Vec<ContentsEntry>,
    size: u64,
    /// Installed paths whose update was diverted to a `._cfg` file
    protected: Vec<Utf8PathBuf>,
}

fn rewrite_d_symlinks(env: &EbuildEnv) -> bool {
    env.eapi
        .parse::<Eapi>()
        .is_ok_and(|e| e.rewrites_d_symlinks())
}

/// Walk `image_dir` (`$ED`, where the built files physically live) into `dest_root`
///
/// `d_dir` is the bare `$D` (`work_root/image`, without the `$EPREFIX`
/// offset `$ED` adds) — PMS 13.4.1 rewrites an absolute symlink whose
/// target starts with `$D`, not `$ED`; stripping the wrong one either
/// leaves a leaked build-time `$D` path dangling or, under a real
/// `EPREFIX`, drops the offset entirely and escapes the prefix.
fn walk_image(
    image_dir: &Utf8Path,
    d_dir: &Utf8Path,
    dest_root: &Utf8Path,
    cp: &ConfigProtect,
    rewrite_d: bool,
    walk: Walk,
) -> Result<WalkResult> {
    let mut pass = ImagePass {
        d_dir,
        cp,
        rewrite_d,
        walk,
        result: WalkResult {
            contents: vec![],
            size: 0,
            protected: vec![],
        },
        hardlinks: std::collections::HashMap::new(),
    };
    if !image_dir.exists() {
        return Ok(pass.result);
    }

    let mut queue: std::collections::VecDeque<Utf8PathBuf> = std::collections::VecDeque::new();
    queue.push_back(image_dir.to_path_buf());

    while let Some(dir) = queue.pop_front() {
        let read_dir = std::fs::read_dir(dir.as_std_path())
            .with_context(|| format!("reading image dir {dir}"))?;

        for entry in read_dir {
            let entry = entry.context("reading dir entry")?;
            let src_path: Utf8PathBuf = entry
                .path()
                .try_into()
                .map_err(|_| anyhow::anyhow!("non-UTF-8 path in image"))?;

            let rel = src_path
                .strip_prefix(image_dir)
                .map_err(|_| anyhow::anyhow!("path escape: {src_path}"))?;
            // Reject `..` / absolute components in the relative image path so a
            // hostile image cannot write outside dest_root.
            let dest_path = safe_dest_under(dest_root, &Utf8PathBuf::from("/").join(rel))?;
            let entry = ImageEntry {
                installed: Utf8PathBuf::from("/").join(rel),
                meta: std::fs::symlink_metadata(src_path.as_std_path())
                    .with_context(|| format!("stat {src_path}"))?,
                src_path,
                dest_path,
            };

            if entry.meta.file_type().is_symlink() {
                pass.symlink(entry)?;
            } else if entry.meta.is_dir() {
                queue.push_back(entry.src_path.clone());
                pass.dir(entry)?;
            } else if entry.meta.is_file() {
                pass.file(entry)?;
            }
        }
    }

    Ok(pass.result)
}

/// One entry of the image and where it goes
struct ImageEntry {
    src_path: Utf8PathBuf,
    /// The path under the destination root
    dest_path: Utf8PathBuf,
    /// The path as CONTENTS records it
    installed: Utf8PathBuf,
    meta: std::fs::Metadata,
}

impl ImageEntry {
    fn mtime(&self) -> Option<u64> {
        let modified = self.meta.modified().ok()?;
        Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
    }
}

/// The state of one [`walk_image`] pass
struct ImagePass<'a> {
    d_dir: &'a Utf8Path,
    cp: &'a ConfigProtect,
    rewrite_d: bool,
    walk: Walk,
    result: WalkResult,
    /// Source (dev, ino) -> first merged dest, for re-creating intra-image
    /// hardlinks as shared inodes in ROOT
    hardlinks: std::collections::HashMap<(u64, u64), Utf8PathBuf>,
}

impl ImagePass<'_> {
    fn merging(&self) -> bool {
        self.walk == Walk::Merge
    }

    fn record(
        &mut self,
        kind: ContentsKind,
        entry: ImageEntry,
        md5: Option<String>,
        target: Option<Utf8PathBuf>,
    ) {
        let mtime = match kind {
            ContentsKind::Sym => entry.mtime(),
            ContentsKind::Obj if md5.is_some() => entry.mtime(),
            _ => None,
        };
        self.result.contents.push(ContentsEntry {
            kind,
            path: entry.installed,
            md5,
            mtime,
            target,
        });
    }

    fn dir(&mut self, entry: ImageEntry) -> Result<()> {
        if self.merging() {
            std::fs::create_dir_all(entry.dest_path.as_std_path())
                .with_context(|| format!("mkdir {}", entry.dest_path))?;
            preserve_owner(&entry.dest_path, &entry.meta);
        }
        self.record(ContentsKind::Dir, entry, None, None);
        Ok(())
    }

    fn symlink(&mut self, entry: ImageEntry) -> Result<()> {
        let ImageEntry {
            src_path,
            dest_path,
            installed,
            meta,
        } = &entry;
        let raw_target = std::fs::read_link(src_path.as_std_path())
            .with_context(|| format!("readlink {src_path}"))?;
        let mut target: Utf8PathBuf = raw_target
            .try_into()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 symlink target"))?;
        if self.rewrite_d
            && target.is_absolute()
            && let Ok(rest) = target.strip_prefix(self.d_dir)
        {
            let rewritten = Utf8PathBuf::from("/").join(rest);
            tracing::info!("rewriting absolute symlink {installed} -> {target} to {rewritten}");
            target = rewritten;
        }
        // Symlinks are config-protectable too (portage bug #485598):
        // divert when an existing link points somewhere different.
        let write_path = if self.cp.is_protected(installed) {
            match std::fs::read_link(dest_path.as_std_path()) {
                Ok(existing) if existing == target.as_std_path() => dest_path.clone(),
                Ok(_) => {
                    let (next, latest) = scan_cfg(dest_path);
                    let reuse = latest.filter(|p| {
                        std::fs::read_link(p.as_std_path()).is_ok_and(|t| t == target.as_std_path())
                    });
                    self.result.protected.push(installed.clone());
                    reuse.unwrap_or(next)
                }
                Err(_) => dest_path.clone(),
            }
        } else {
            dest_path.clone()
        };
        if self.merging() {
            if std::fs::symlink_metadata(write_path.as_std_path()).is_ok() {
                std::fs::remove_file(write_path.as_std_path())
                    .with_context(|| format!("removing {write_path}"))?;
            }
            std::os::unix::fs::symlink(target.as_std_path(), write_path.as_std_path())
                .with_context(|| format!("symlink {write_path}"))?;
            // Preserve the link's own mtime (std follows symlinks; this
            // does not), so the on-disk time matches CONTENTS.
            set_symlink_times(&write_path, meta);
            preserve_owner(&write_path, meta);
        }
        self.record(ContentsKind::Sym, entry, None, Some(target));
        Ok(())
    }

    fn file(&mut self, entry: ImageEntry) -> Result<()> {
        self.result.size += entry.meta.len();
        if self.walk == (Walk::Scan { digests: false }) {
            self.record(ContentsKind::Obj, entry, None, None);
            return Ok(());
        }
        let ImageEntry {
            src_path,
            dest_path,
            installed,
            meta,
        } = &entry;
        let src_data =
            std::fs::read(src_path.as_std_path()).with_context(|| format!("reading {src_path}"))?;
        let md5_str = format!("{:x}", md5::compute(&src_data));

        // Config protection: an existing, differing file in a protected path
        // is written to a `._cfg` sidecar (.keep placeholders are never
        // protected). CONTENTS still records the real path with the new md5,
        // matching portage.
        let is_keep = meta.len() == 0
            && installed
                .file_name()
                .is_some_and(|n| n.starts_with(".keep"));
        let write_path = if !is_keep
            && self.cp.is_protected(installed)
            && std::fs::symlink_metadata(dest_path.as_std_path()).is_ok()
        {
            let same = std::fs::read(dest_path.as_std_path())
                .is_ok_and(|d| format!("{:x}", md5::compute(&d)) == md5_str);
            if same {
                dest_path.clone()
            } else {
                let (next, latest) = scan_cfg(dest_path);
                let reuse = latest.filter(|p| {
                    std::fs::read(p.as_std_path())
                        .is_ok_and(|d| format!("{:x}", md5::compute(&d)) == md5_str)
                });
                self.result.protected.push(installed.clone());
                reuse.unwrap_or(next)
            }
        } else {
            dest_path.clone()
        };

        if self.merging() {
            self.install_file(src_path, &write_path, meta)?;
        }
        self.record(ContentsKind::Obj, entry, Some(md5_str), None);
        Ok(())
    }

    /// Put one regular file of the image at `write_path`
    fn install_file(
        &mut self,
        src_path: &Utf8Path,
        write_path: &Utf8Path,
        meta: &std::fs::Metadata,
    ) -> Result<()> {
        use std::os::unix::fs::MetadataExt;

        if let Some(parent) = write_path.parent() {
            std::fs::create_dir_all(parent.as_std_path())
                .with_context(|| format!("mkdir {parent}"))?;
        }
        // A file already hardlinked inside the image (nlink > 1) is recreated
        // as a hardlink in ROOT, sharing one inode, rather than copied
        // independently (matches portage's source-inode `_hardlink_merge_map`).
        let inode = (meta.dev(), meta.ino());
        let mut linked = false;
        if meta.nlink() > 1
            && let Some(first) = self.hardlinks.get(&inode)
        {
            let _ = std::fs::remove_file(write_path.as_std_path());
            linked = std::fs::hard_link(first.as_std_path(), write_path.as_std_path()).is_ok();
        }
        if !linked {
            // Portage unlinks the destination before installing: `copy` would
            // open an existing file for writing, which fails on a read-only
            // one (bash's mode-0555 `bashbug` on re-merge). A fresh file needs
            // write permission on the directory only.
            let _ = std::fs::remove_file(write_path.as_std_path());
            std::fs::copy(src_path.as_std_path(), write_path.as_std_path())
                .with_context(|| format!("copy {src_path} → {write_path}"))?;
            std::fs::set_permissions(write_path.as_std_path(), meta.permissions())
                .with_context(|| format!("chmod {write_path}"))?;
            // Preserve the image file's mtime (portage does), so the on-disk
            // time matches what CONTENTS records.
            if let Ok(modified) = meta.modified()
                && let Ok(f) = std::fs::File::options()
                    .write(true)
                    .open(write_path.as_std_path())
            {
                let _ = f.set_modified(modified);
            }
            if meta.nlink() > 1 {
                self.hardlinks.insert(inode, write_path.to_owned());
            }
        }
        preserve_owner(write_path, meta);
        Ok(())
    }
}

/// Set the merged path's owner to the image entry's uid/gid (`lchown`, so a
/// symlink's own ownership is set, not its target). Succeeds as real root
/// and under a fake root (pseudoroot records the intended owner); an
/// unprivileged merge can't set foreign ownership, so the error is ignored
/// and the file keeps the build user (portage's own behaviour).
///
/// em previously left even a *root* install with `acct-user/*` dirs owned
/// by the invoking user.
fn preserve_owner(path: &Utf8Path, meta: &std::fs::Metadata) {
    use std::os::unix::fs::MetadataExt;
    let _ = std::os::unix::fs::lchown(path.as_std_path(), Some(meta.uid()), Some(meta.gid()));
}

async fn capture_environment(
    shell: &mut portage_repo::EbuildShell,
    work_root: &Utf8Path,
) -> std::result::Result<Vec<u8>, String> {
    // `filter_declare_dump` only touches lines that literally start with
    // `declare -` (no leading whitespace), so it strips the top-level
    // `declare -p` variable entries it targets (readonly/dynamic bash
    // specials like EUID, PIPESTATUS, ...) without touching any `declare -f`
    // function definition or its (always-indented) body. Without this,
    // `try_run_phase_from_env_bz2` re-sourcing this dump to run
    // pkg_prerm/pkg_postrm hits "declare: cannot mutate readonly variable"
    // for every bash-builtin-readonly var the dump captured — re-declaring
    // them is never meaningful since a fresh shell already has them set.
    let dump = capture_shell_dump(shell, work_root, "{ declare -p; declare -f; }").await?;
    let text = String::from_utf8_lossy(&dump);
    let text = filter_declare_dump(&text);
    let text = drop_run_state(&text);
    Ok(drop_inherited_environment(&text, |name| std::env::var(name).ok()).into_bytes())
}

/// What a saved environment leaves out: the profile's list of `USE_EXPAND` groups, configuration
/// and roots set again for every run, and the state of the run that saved it
const RUN_STATE: &[&str] = &[
    "USE_EXPAND",
    "ROOT",
    "EROOT",
    "DISTDIR",
    "PKGDIR",
    "ACCEPT_LICENSE",
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "NOCOLOR",
    "NO_COLOR",
    "COLUMNS",
    "MAKEFLAGS",
    "LD_PRELOAD",
    "FAKEROOTKEY",
];

/// Drop the [`RUN_STATE`] variables from a `declare -p` dump
fn drop_run_state(text: &str) -> String {
    text.lines()
        .filter(|l| !declared_name(l).is_some_and(|name| RUN_STATE.contains(&name)))
        .fold(String::with_capacity(text.len()), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// Drop from a `declare -p` dump the exported variables that still hold the
/// value `em` itself was started with
///
/// Those are the invoking process's environment (`LD_PRELOAD` under a fake
/// root, `SSH_AUTH_SOCK`, …), not the package's state, and the dump goes into
/// the VDB and into binary packages. A value the build changed is kept; so is
/// one whose quoting is not the plain `"…"` form, to stay on the safe side.
fn drop_inherited_environment(text: &str, inherited: impl Fn(&str) -> Option<String>) -> String {
    let plain = |value: &str| !value.contains(['"', '\\', '$', '`', '\n']);
    text.lines()
        .filter(|line| {
            let Some(rest) = line.strip_prefix("declare -x ") else {
                return true;
            };
            let Some((name, quoted)) = rest.split_once('=') else {
                return true;
            };
            !inherited(name).is_some_and(|value| plain(&value) && quoted == format!("\"{value}\""))
        })
        .fold(String::with_capacity(text.len()), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// Variables-only dump for the Compile→Install worker handoff
///
/// Deliberately no `declare -f`: the worker re-sources the ebuild (defining every
/// ebuild/eclass function), and brush's function printer doesn't round-trip heredoc bodies
/// (the indented `<<-EOF` delimiter never terminates), which would make the whole dump
/// unparseable.
///
/// Readonly declares are dropped too (re-declaring them in the worker only
/// produces "cannot mutate readonly variable" noise).
///
/// Also drops bash's own dynamic/special variables (`PIPESTATUS`,
/// `FUNCNAME`, …): `declare -p` prints them like any other variable, but
/// re-`declare`ing them in the worker pins a stale snapshot in place of the
/// shell's live tracking. Confirmed concretely for `PIPESTATUS`: real bash
/// unconditionally replaces the whole array on every new pipeline regardless
// of a prior explicit `declare`, but brush does not — once user code (here,
// our own restore) has declared it, brush never resizes it again, so a
// later 2-stage pipe in the Install worker still reports the compile
// parent's stale 1-element snapshot. That silently broke `distutils-r1`'s
// `pipestatus || die` check (`dev-python/jinja2`, the `install//usr/bin`
// listing failure).
// Filtering the dump is the correct fix independent of that brush bug: these
// variables are bash-maintained state, not build environment, and were never
// meant to cross a process boundary.
/// Bash's own dynamic/special variables: never worth restoring across the
/// Compile→Install process boundary (see `capture_variables`'s doc comment).
const DYNAMIC_VAR_DENYLIST: &[&str] = &[
    "PIPESTATUS",
    "FUNCNAME",
    "BASH_LINENO",
    "BASH_SOURCE",
    "BASH_ARGV",
    "BASH_ARGV0",
    "BASH_ARGC",
    "BASH_CMDS",
    "BASH_COMMAND",
    "BASH_SUBSHELL",
    "BASH_ALIASES",
];

/// The variable name declared by one `declare -p` output line, e.g. `"PATH"`
/// from `declare -x PATH="/usr/bin"`.
fn declared_name(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("declare -")?;
    let (_flags, name_and_value) = rest.split_once(char::is_whitespace)?;
    Some(name_and_value.trim_start().split('=').next().unwrap_or(""))
}

/// Drop readonly declares and bash's dynamic/special variables from a
/// `declare -p` dump, keeping everything else verbatim (including blank/
/// non-`declare` lines, so callers can filter arbitrary text defensively).
fn filter_declare_dump(text: &str) -> String {
    text.lines()
        .filter(|l| {
            let is_readonly = l
                .strip_prefix("declare -")
                .and_then(|rest| rest.split_whitespace().next())
                .is_some_and(|flags| flags.contains('r'));
            let is_dynamic =
                declared_name(l).is_some_and(|name| DYNAMIC_VAR_DENYLIST.contains(&name));
            !is_readonly && !is_dynamic
        })
        .fold(String::with_capacity(text.len()), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// Which saved variables a shell does not take from a package: it has its own
#[derive(Default)]
struct Shield {
    /// Names whose plain (not exported) variable stays the shell's
    plain: HashSet<String>,
    /// Names whose exported variable stays the shell's
    exported: HashSet<String>,
}

/// Whether a saved variable describes the process that saved it and not the
/// package: where programs and libraries are found, the terminal, the locale.
///
/// What the phase runner sets for every phase (`D`, `ROOT`, `T`, …) needs no
/// entry: it is set again whatever the package saved. What an ebuild exports
/// at global scope (`CTARGET`) must come back, since the ebuild is not sourced.
fn describes_the_process(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "LD_LIBRARY_PATH" | "TERM" | "COLUMNS" | "NOCOLOR" | "NO_COLOR" | "LANG"
    ) || name.starts_with("LC_")
}

/// The variables a package's saved environment adds to a shell
///
/// `dump` is `declare -p` output followed by function definitions. Left out:
/// what `shield` names, read-only and bash-maintained variables, and those
/// that [describe the saving process](describes_the_process).
fn package_variables(dump: &str, shield: &Shield) -> String {
    let mut out = String::new();
    let mut keep = false;
    let mut lines = dump.lines().peekable();
    while let Some(line) = lines.next() {
        let is_function = !line.starts_with(char::is_whitespace)
            && line.trim_end().ends_with(" ()")
            && lines.peek().is_some_and(|next| next.trim_end() == "{");
        if is_function {
            break;
        }
        if let Some(rest) = line.strip_prefix("declare -") {
            let flags = rest.split_whitespace().next().unwrap_or("");
            let name = declared_name(line).unwrap_or("");
            let shielded = if flags.contains('x') {
                shield.exported.contains(name)
            } else {
                shield.plain.contains(name)
            };
            keep = !flags.contains('r')
                && !DYNAMIC_VAR_DENYLIST.contains(&name)
                && !describes_the_process(name)
                && !shielded;
        }
        // A line that is not a declaration continues the value above it.
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The names of the variables set in the shell
async fn variable_names(
    shell: &mut portage_repo::EbuildShell,
    work_root: &Utf8Path,
) -> Result<HashSet<String>> {
    let temp = work_root.join("temp");
    std::fs::create_dir_all(temp.as_std_path()).with_context(|| format!("creating {temp}"))?;
    let dump = capture_variables(shell, work_root)
        .await
        .map_err(|e| anyhow!("listing the shell's variables: {e}"))?;
    let dump = String::from_utf8_lossy(&dump);
    Ok(dump
        .lines()
        .filter_map(declared_name)
        .map(str::to_owned)
        .collect())
}

/// The function definitions of a saved environment: everything from the
/// first one on. Empty when the dump holds none.
fn package_functions(dump: &str) -> &str {
    let mut offset = 0;
    let mut lines = dump.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let is_function = !line.starts_with(char::is_whitespace)
            && line.trim_end().ends_with(" ()")
            && lines.peek().is_some_and(|next| next.trim_end() == "{");
        if is_function {
            return &dump[offset..];
        }
        offset += line.len();
    }
    ""
}

/// Give the shell the package as its earlier phases left it: its functions and
/// its variables
///
/// PMS keeps a variable's value from one phase function to the next, a later
/// uninstall included; for a binary package the earlier ones ran where it was
/// built. As in Portage the saved environment is the package's code too, so
/// neither the ebuild nor its eclasses have to be what they were then. The
/// variables `shield` names stay the shell's.
///
/// A saved environment that does not read back is an error, as in Portage:
/// running other code in its place would hide a damaged package. One that
/// holds no functions at all gets them from the ebuild, variables on top.
async fn restore_package_environment(
    shell: &mut portage_repo::EbuildShell,
    ebuild: &Ebuild,
    work_root: &Utf8Path,
    saved_bz2: &[u8],
    shield: &Shield,
) -> Result<()> {
    let temp = work_root.join("temp");
    std::fs::create_dir_all(temp.as_std_path()).with_context(|| format!("creating {temp}"))?;
    let dump = decompress_bzip2(saved_bz2).map_err(|e| anyhow!("saved environment: {e}"))?;
    let dump = String::from_utf8_lossy(&dump);
    let variables = package_variables(&dump, shield);
    let functions = package_functions(&dump);
    let path = temp.join("environment.binpkg");
    let write = |text: &str| {
        std::fs::write(path.as_std_path(), text).with_context(|| format!("writing {path}"))
    };

    if !functions.is_empty() {
        // A file that does not parse fails here with a non-zero status.
        write(&format!("{variables}{functions}\n"))?;
        shell
            .source_env_file(path.as_std_path())
            .await
            .with_context(|| format!("sourcing the saved environment {path}"))?;
        shell.mark_phase_sourced(ebuild);
        return Ok(());
    }

    write(&variables)?;
    // Sourcing twice would skip the eclasses, whose include guards are set,
    // and leave the ebuild's own globals without their contributions.
    if !shell.is_phase_sourced(ebuild) {
        shell
            .source_ebuild(ebuild)
            .await
            .context("sourcing ebuild for the saved environment")?;
    }
    shell
        .source_env_file(path.as_std_path())
        .await
        .with_context(|| format!("restoring the saved environment {path}"))?;
    shell.mark_phase_sourced(ebuild);
    Ok(())
}

async fn capture_variables(
    shell: &mut portage_repo::EbuildShell,
    work_root: &Utf8Path,
) -> std::result::Result<Vec<u8>, String> {
    let dump = capture_shell_dump(shell, work_root, "declare -p").await?;
    let text = String::from_utf8_lossy(&dump);
    Ok(filter_declare_dump(&text).into_bytes())
}

async fn capture_shell_dump(
    shell: &mut portage_repo::EbuildShell,
    work_root: &Utf8Path,
    dump_cmd: &str,
) -> std::result::Result<Vec<u8>, String> {
    let dump_path = work_root.join("temp/environment");
    let path_escaped = dump_path.as_str().replace('\'', "'\\''");
    shell
        .run_string(&format!(
            "{dump_cmd} > '{path_escaped}' 2>/dev/null || true"
        ))
        .await
        .map_err(|e| format!("environment capture failed: {e}"))?;
    std::fs::read(dump_path.as_std_path()).map_err(|e| format!("reading env dump: {e}"))
}

fn write_environment_bz2(pkg: &InstalledPackage, env_data: &[u8]) -> Result<()> {
    use std::io::Write;

    let path = pkg.path().join("environment.bz2");
    let mut encoder = BzEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(env_data)
        .context("compressing environment")?;
    let compressed = encoder.finish().context("finalizing bzip2")?;
    std::fs::write(path.as_std_path(), compressed).context("writing environment.bz2")
}

fn decompress_bzip2(data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    use bzip2::read::BzDecoder;
    use std::io::Read;

    let mut decoder = BzDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("bzip2 decompress: {e}"))?;
    Ok(out)
}

fn merge_spec_from_env(
    env: EbuildEnv,
    cpv: portage_atom::Cpv,
    contents: Vec<ContentsEntry>,
    elf: crate::elfscan::ElfScan,
    size: u64,
    build_time: u64,
    counter: u64,
) -> MergeSpec {
    MergeSpec {
        cpv,
        eapi: env.eapi,
        slot: env.slot,
        use_flags: env.use_flags,
        iuse: env.iuse,
        iuse_effective: env.iuse_effective,
        depend: env.depend,
        rdepend: env.rdepend,
        bdepend: env.bdepend,
        pdepend: env.pdepend,
        idepend: env.idepend,
        keywords: env.keywords,
        license: env.license,
        description: env.description,
        homepage: env.homepage,
        restrict: env.restrict,
        properties: env.properties,
        defined_phases: env.defined_phases,
        repository: env.repository,
        inherited: env.inherited,
        features: env.features,
        chost: env.chost,
        cbuild: env.cbuild,
        cflags: env.cflags,
        cxxflags: env.cxxflags,
        ldflags: env.ldflags,
        rustflags: env.rustflags,
        needed: elf.needed,
        needed_elf2: elf.needed_elf2,
        requires: elf.requires,
        provides: elf.provides,
        contents,
        build_time,
        size,
        counter,
    }
}

fn vdb_root_for(root: &Utf8Path) -> Utf8PathBuf {
    if root.as_str() == "/" {
        Utf8PathBuf::from("/var/db/pkg")
    } else {
        root.join("var/db/pkg")
    }
}

fn open_or_create_vdb(path: &Utf8Path) -> Result<Vdb> {
    if !path.exists() {
        std::fs::create_dir_all(path.as_std_path())
            .with_context(|| format!("creating VDB at {path}"))?;
    }
    Vdb::open(path).with_context(|| format!("opening VDB at {path}"))
}

/// `GENTOO_MIRRORS`: the environment's, else the shell's, which holds make.conf's or the
/// make.globals default seeded from the settings
fn gentoo_mirrors_list(shell: &portage_repo::EbuildShell) -> Vec<String> {
    if let Ok(val) = std::env::var("GENTOO_MIRRORS")
        && !val.trim().is_empty()
    {
        return val.split_whitespace().map(str::to_owned).collect();
    }
    shell
        .get_var("GENTOO_MIRRORS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// One `PORTAGE_ELOG_*` setting: the environment's, else the shell's, which holds make.conf's
/// or the make.globals default seeded from the settings
///
/// The first layer that *sets* it wins, empty or not: `PORTAGE_ELOG_SYSTEM=""` turns elog off.
fn elog_setting(shell: &portage_repo::EbuildShell, name: &str) -> String {
    std::env::var(name)
        .ok()
        .or_else(|| shell.get_var(name))
        .unwrap_or_default()
}

/// Run the configured elog modules over whatever this package's phases left in
/// `${T}/logging`.
///
/// The log directory follows portage's `mod_save`: `PORTAGE_LOGDIR` when set,
/// otherwise [`crate::elog::default_logdir`] of `broot` — `broot` rather than the merge root
/// because the logs describe what *this* `em` did, and belong where `em` runs.
fn dispatch_elog(
    shell: &portage_repo::EbuildShell,
    ebuild: &Ebuild,
    work_root: &Utf8Path,
    work_dir: &Utf8Path,
    roots: RootContext<'_>,
) {
    let log = crate::elog::PackageLog::collect(&work_root.join("temp/logging"));
    if log.is_empty() {
        return;
    }
    let config = elog_config(shell, roots.broot);
    crate::elog::dispatch(
        &config,
        ebuild.cpv(),
        &log,
        crate::elog::Echo::Handoff(work_dir),
    );
}

/// The same, for the `pkg_prerm`/`pkg_postrm` of a package being removed
///
/// Real portage files these too (`vartree.py`'s
/// `_elog_process(phasefilter=("prerm", "postrm"))`) — the "after removing
/// this, you should …" `ewarn` is one of the more useful things elog carries.
/// They are echoed [in process](crate::elog::Echo::InProcess): the removal's
/// scratch work root is deleted the moment it finishes, so there is nowhere to
/// leave a handoff, and every caller is a process that finalizes its own queue.
fn dispatch_unmerge_elog(
    shell: &portage_repo::EbuildShell,
    cpv: &portage_atom::Cpv,
    old_work_root: &Utf8Path,
    root: &Utf8Path,
) {
    let log = crate::elog::PackageLog::collect(&old_work_root.join("temp/logging"));
    if log.is_empty() {
        return;
    }
    let config = elog_config(shell, None);
    crate::elog::dispatch(
        &config,
        cpv,
        &log,
        crate::elog::Echo::InProcess { root: Some(root) },
    );
}

/// Resolve the elog settings from the live shell
///
/// The log directory follows portage's `mod_save`: `PORTAGE_LOGDIR` when set,
/// otherwise [`crate::elog::default_logdir`] of `broot` — `broot` rather than the merge root
/// because the logs describe what *this* `em` did, and belong where `em` runs.
/// `broot_hint` is the caller's root model when it has one; otherwise the
/// shell's own `BROOT`, which the build environment already set for the active
/// topology, stands in.
fn elog_config(
    shell: &portage_repo::EbuildShell,
    broot_hint: Option<&Utf8Path>,
) -> crate::elog::Config {
    let configured = elog_setting(shell, "PORTAGE_LOGDIR");
    let logdir = if configured.trim().is_empty() {
        let broot = broot_hint
            .map(Utf8Path::to_owned)
            .or_else(|| shell.get_var("BROOT").map(Utf8PathBuf::from))
            .filter(|b| !b.as_str().is_empty())
            .unwrap_or_else(|| Utf8PathBuf::from("/"));
        crate::elog::default_logdir(&broot)
    } else {
        Utf8PathBuf::from(configured.trim())
    };
    crate::elog::Config::new(
        &elog_setting(shell, "PORTAGE_ELOG_CLASSES"),
        &elog_setting(shell, "PORTAGE_ELOG_SYSTEM"),
        logdir,
    )
}

/// `FETCHCOMMAND`/`RESUMECOMMAND` from the live ebuild shell — root-aware for
/// the same reason as [`gentoo_mirrors_list`].
fn read_fetch_commands(shell: &portage_repo::EbuildShell) -> (Option<String>, Option<String>) {
    let fetch = shell.get_var("FETCHCOMMAND").filter(|s| !s.is_empty());
    let resume = shell.get_var("RESUMECOMMAND").filter(|s| !s.is_empty());
    (fetch, resume)
}

#[cfg(test)]
mod tests {
    use super::*;
    use portage_vdb::ContentsKind;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn host_library_dirs_precede_the_prefix_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let (host, prefix) = (dir.join("host.conf"), dir.join("prefix.conf"));
        fs::write(&host, "/usr/lib/llvm/23/lib64\n/usr/lib64\n").unwrap();
        fs::write(&prefix, "/p/usr/lib/llvm/23/lib64\n").unwrap();

        assert_eq!(
            ld_library_dirs(Some(&host), Some(&prefix)).as_deref(),
            Some("/usr/lib/llvm/23/lib64:/usr/lib64:/p/usr/lib/llvm/23/lib64")
        );
        assert_eq!(
            ld_library_dirs(None, Some(&prefix)).as_deref(),
            Some("/p/usr/lib/llvm/23/lib64")
        );
        assert_eq!(ld_library_dirs(None, None), None);
    }

    #[test]
    fn a_stale_vdb_stamp_drops_the_preserve_state() {
        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        let vdb = open_or_create_vdb(&vdb_root_for(&root)).unwrap();
        let mut state = MergeBatchState::new(true);
        state.preserve_mut(&root, &vdb);
        assert_eq!(state.preserve.len(), 1);
        // The ownership key is the VDB path and the preserve key is the merge
        // root; passing the wrong one to finish_preserve left stale preserve
        // state (a pre-rebuild LinkGraph and registry) in the batch.
        state.take_or_build(&root, &vdb).unwrap();
        assert!(
            state.preserve.is_empty(),
            "a stale VDB stamp must drop the merge root's preserve state"
        );
    }

    /// The batch-boundary flush must resolve to the same lock file qmerge
    /// takes, or a concurrent `em` can have `prune_unneeded` unlink a library
    /// the other's in-flight merge still needs.
    ///
    /// Regression guard: a work base is `work_base/<root-key>/<cat>/<pf>` deep
    /// when `lock_merge_flock` sees it, so three parents land on the work base —
    /// not on `<root-key>`, which is the off-by-one that once made these two
    /// look like different inodes.
    #[tokio::test]
    async fn the_batch_flush_takes_the_same_lock_file_as_qmerge() {
        let tmp = tempfile::tempdir().unwrap();
        let work_base = Utf8PathBuf::try_from(tmp.path().join("work")).unwrap();
        let wd = package_work_dir(&work_base, Utf8Path::new("/"), "dev-libs", "zlib-1.3.1");
        let from_qmerge = wd
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".merge.lock");
        assert_eq!(work_base.join(".merge.lock"), from_qmerge);
        std::fs::create_dir_all(&work_base).unwrap();
        assert!(lock_merge_lock(&work_base).await.is_ok());
    }

    // Dual-root same-CPV plan entries must not share a WORKDIR (Sonnet
    #[test]
    fn package_work_dir_isolates_merge_roots() {
        let base = Utf8Path::new("/tmp/em-work");
        let host = package_work_dir(base, Utf8Path::new("/"), "llvm-core", "clang-22.1.8");
        let target = package_work_dir(
            base,
            Utf8Path::new("/opt/xp/usr/riscv64-unknown-linux-gnu"),
            "llvm-core",
            "clang-22.1.8",
        );
        assert_ne!(host, target);
        assert!(host.as_str().contains("/host/llvm-core/clang-22.1.8"));
        assert!(
            target
                .as_str()
                .contains("opt-xp-usr-riscv64-unknown-linux-gnu")
        );
        assert_eq!(work_root_key(Utf8Path::new("/")), "host");
        assert_eq!(
            work_root_key(Utf8Path::new("/")),
            work_root_key(Utf8Path::new("//"))
        );
    }

    // Regression test for the gnupg stage1 failure: the Install worker must
    // never wipe `temp` (`${T}`) — it's cross-phase scratch space the
    // Compile parent may have staged a file into for `src_install` to
    // consume, not throwaway-per-process state like `image` (`${D}`).
    #[test]
    fn install_worker_clean_subs_never_includes_temp() {
        let install_subs = PhaseGroup::Install.clean_subs().unwrap();
        assert!(
            !install_subs.contains(&"temp"),
            "Install must not wipe temp (${{T}}): {install_subs:?}"
        );
        // image (${D}) still must be wiped: a stale install destination from
        // an earlier attempt must never leak into the current merge.
        assert!(install_subs.contains(&"image"));
    }

    #[test]
    fn safe_dest_under_rejects_parent_and_absolute_escapes() {
        let root = Utf8Path::new("/var/tmp/root");
        assert_eq!(
            safe_dest_under(root, Utf8Path::new("/usr/bin/foo")).unwrap(),
            Utf8PathBuf::from("/var/tmp/root/usr/bin/foo")
        );
        assert!(safe_dest_under(root, Utf8Path::new("/../../etc/passwd")).is_err());
        assert!(safe_dest_under(root, Utf8Path::new("../etc/passwd")).is_err());
        assert!(safe_dest_under(root, Utf8Path::new("/usr/../etc/passwd")).is_err());
    }

    #[test]
    fn run_phase_round_trips_short_and_full_pms_names() {
        use portage_metadata::Phase;
        assert_eq!("compile".parse::<RunPhase>().unwrap(), RunPhase::COMPILE);
        assert_eq!(
            "src_compile".parse::<RunPhase>().unwrap(),
            RunPhase::Ebuild(Phase::SrcCompile)
        );
        assert_eq!(
            "preinst".parse::<RunPhase>().unwrap().to_string(),
            "preinst"
        );
    }

    #[test]
    fn run_phase_accepts_merge_and_qmerge_as_the_same_phase() {
        assert_eq!("merge".parse::<RunPhase>().unwrap(), RunPhase::Qmerge);
        assert_eq!("qmerge".parse::<RunPhase>().unwrap(), RunPhase::Qmerge);
        assert_eq!(RunPhase::Qmerge.to_string(), "qmerge");
    }

    #[test]
    fn run_phase_rejects_an_unknown_name() {
        assert!("not-a-real-phase".parse::<RunPhase>().is_err());
    }

    #[test]
    fn full_phase_group_runs_fetch_before_unpack_and_ends_on_qmerge() {
        let phases = PhaseGroup::Full.phases();
        assert_eq!(phases.first(), Some(&RunPhase::PRETEND));
        assert_eq!(phases.last(), Some(&RunPhase::Qmerge));
        let fetch_pos = phases.iter().position(|p| *p == RunPhase::Fetch).unwrap();
        let unpack_pos = phases.iter().position(|p| *p == RunPhase::UNPACK).unwrap();
        assert!(fetch_pos < unpack_pos);
    }

    // Full/Compile/BinpkgMerge start genuinely fresh, so they wipe
    // everything including `work` — unlike Install, which relies on
    // `work`'s compile artifacts surviving the process boundary.
    #[test]
    fn full_and_compile_clean_subs_wipe_work_too() {
        for group in [
            PhaseGroup::Full,
            PhaseGroup::Compile,
            PhaseGroup::BinpkgMerge,
        ] {
            let subs = group.clean_subs().unwrap();
            assert!(subs.contains(&"work"), "{group:?}: {subs:?}");
            assert!(subs.contains(&"temp"), "{group:?}: {subs:?}");
        }
    }

    // Regression test for the jinja2 stage3 failure: restoring `PIPESTATUS`
    // (or the other bash dynamic vars) into the Install worker pins a stale
    // snapshot that brush never resizes on later pipelines.
    // The fix is simply never dumping them in the first place.
    /// A scratch repository, work area and root for tests that run real
    /// phases and merges
    struct Probe {
        dir: tempfile::TempDir,
        /// Whole-group runs treat their root as an in-place prefix (`--local`)
        prefixed: bool,
    }

    impl Probe {
        fn new() -> Self {
            let probe = Self {
                dir: tempfile::tempdir().unwrap(),
                prefixed: false,
            };
            let repo = probe.path("repo");
            fs::create_dir_all(repo.join("metadata")).unwrap();
            fs::create_dir_all(repo.join("profiles")).unwrap();
            fs::write(repo.join("metadata/layout.conf"), "masters =\n").unwrap();
            fs::write(repo.join("profiles/repo_name"), "probe\n").unwrap();
            fs::create_dir_all(probe.path("root")).unwrap();
            probe
        }

        fn path(&self, rel: &str) -> Utf8PathBuf {
            Utf8Path::from_path(self.dir.path()).unwrap().join(rel)
        }

        /// Write `app-misc/<pf>.ebuild` with `phases` as its body. `note <word>`
        /// in a phase appends the word to the probe's log.
        fn ebuild(&self, pn: &str, pv: &str, phases: &str) -> Ebuild {
            let dir = self.path("repo/app-misc").join(pn);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{pn}-{pv}.ebuild"));
            let log = self.path("log");
            let head = format!(
                "EAPI=8\nDESCRIPTION=\"probe\"\nSLOT=\"0\"\nS=\"${{WORKDIR}}\"\n\
                 note() {{ echo \"$*\" >> '{log}'; }}\n"
            );
            fs::write(&path, format!("{head}{phases}")).unwrap();

            // A metadata cache entry, as a real tree has: what the ebuild
            // defines decides, for one, whether pkg_pretend is isolated.
            let defined: Vec<&str> = [
                ("pkg_pretend()", "pretend"),
                ("pkg_setup()", "setup"),
                ("src_install()", "install"),
                ("pkg_preinst()", "preinst"),
                ("pkg_postinst()", "postinst"),
                ("pkg_prerm()", "prerm"),
                ("pkg_postrm()", "postrm"),
            ]
            .into_iter()
            .filter_map(|(function, phase)| phases.contains(function).then_some(phase))
            .collect();
            let cache = self.path("repo/metadata/md5-cache/app-misc");
            fs::create_dir_all(&cache).unwrap();
            let entry = format!(
                "DEFINED_PHASES={}\nDESCRIPTION=probe\nEAPI=8\nSLOT=0\n",
                if defined.is_empty() {
                    "-".to_owned()
                } else {
                    defined.join(" ")
                }
            );
            fs::write(cache.join(format!("{pn}-{pv}")), entry).unwrap();
            Ebuild::from_path(&path).unwrap()
        }

        fn repo(&self) -> Repository {
            Repository::builder()
                .in_memory_cache()
                .open(self.path("repo"))
                .unwrap()
        }

        fn log(&self) -> String {
            let log = fs::read_to_string(self.path("log")).unwrap_or_default();
            log.split_whitespace().collect::<Vec<_>>().join(" ")
        }

        /// Run `phases` for `ebuild` in a shell of its own, merging into the
        /// probe's root
        async fn run(&self, ebuild: &Ebuild, phases: &[RunPhase]) -> Result<()> {
            let repo = self.repo();
            let mut shell = repo.shell().await.unwrap();
            // A removal on this shell starts from here, as `run_group` does.
            shell.save_profile_session();
            let pf = format!("{}-{}", ebuild.name(), ebuild.version());
            let work = self.path("work").join(pf);
            for phase in phases {
                let context = PhaseContext {
                    fetch_all_uri: false,
                    merge_state: None,
                };
                let root = self.path("root");
                run_one_phase(&mut shell, ebuild, &repo, *phase, &work, &root, context).await?;
            }
            Ok(())
        }

        /// Run a whole phase group for `ebuild` on a setup filled in by hand,
        /// merging into `root` (a directory of the probe)
        async fn run_group(
            &self,
            ebuild: &Ebuild,
            group: PhaseGroup,
            root: &str,
            binpkg: Option<&Utf8Path>,
        ) -> Result<()> {
            let repo = self.repo();
            let mut shell = repo.shell().await.unwrap();
            let pf = format!("{}-{}", ebuild.name(), ebuild.version());
            let work = self.path("work").join(root).join(pf);
            let root = self.path(root);
            if self.prefixed {
                shell.set_build_roots(None, None, Some(&root), None, None);
            }
            let setup = PackageSetup {
                ebuild: ebuild.clone(),
                repo,
                shell,
                work_root: work.clone(),
                features: Default::default(),
                build_env_key: String::new(),
                _builddir_lock: None,
            };
            setup
                .run_group(GroupRun {
                    group: &group,
                    work_dir: Some(&work),
                    root: &root,
                    roots: RootContext::default(),
                    merge_gate: None,
                    buildpkg: true,
                    binpkg,
                    force_verify_signature: false,
                    activity: None,
                })
                .await
        }

        /// The one binary package under `root`'s default `PKGDIR`
        fn package(&self, root: &str) -> Option<Utf8PathBuf> {
            let dir = self.path(root).join("var/cache/binpkgs");
            let mut found = Vec::new();
            portage_binpkg::find_gpkg_containers(dir.as_std_path(), dir.as_std_path(), &mut found)
                .ok()?;
            let (_, full) = found.into_iter().next()?;
            Utf8PathBuf::try_from(full).ok()
        }
    }

    /// The packager honours `PKGDIR` from the process environment, which
    /// would take these tests' packages out of their scratch root.
    fn pkgdir_is_redirected() -> bool {
        std::env::var_os("PKGDIR").is_some()
    }

    const BUILD_AND_MERGE: &[RunPhase] = &[RunPhase::SETUP, RunPhase::INSTALL, RunPhase::Qmerge];

    #[tokio::test]
    async fn pkg_pretend_leaves_nothing_for_pkg_setup() {
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            "pkg_pretend() { FROM_PRETEND=1; }\npkg_setup() { note \"${FROM_PRETEND-unset}\"; }\n",
        );
        probe
            .run(&ebuild, &[RunPhase::PRETEND, RunPhase::SETUP])
            .await
            .unwrap();
        assert_eq!(probe.log(), "unset");
    }

    const INSTALLS_A_FILE: &str = "src_install() { note install; dodir /usr/share/probe; \
         echo \"${PV}\" > \"${ED}/usr/share/probe/file\" || die; }\n";

    #[tokio::test]
    async fn a_merge_runs_preinst_then_installs_then_postinst() {
        let probe = Probe::new();
        let installed = probe.path("root/usr/share/probe/file");
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "pkg_setup() {{ note setup; }}\n{INSTALLS_A_FILE}\
                 pkg_preinst() {{ [[ -e '{installed}' ]] && note early; note preinst; }}\n\
                 pkg_postinst() {{ [[ -e '{installed}' ]] && note there; note postinst; }}\n"
            ),
        );
        probe.run(&ebuild, BUILD_AND_MERGE).await.unwrap();

        assert_eq!(probe.log(), "setup install preinst there postinst");
        let contents = probe.path("root/var/db/pkg/app-misc/probe-1/CONTENTS");
        let contents = fs::read_to_string(contents).unwrap();
        assert!(
            contents.contains("obj /usr/share/probe/file "),
            "{contents}"
        );
    }

    #[tokio::test]
    async fn a_replacement_removes_the_old_version_between_preinst_and_postinst() {
        let probe = Probe::new();
        let old = probe.ebuild(
            "probe",
            "1",
            &format!(
                "IUSE=\"flag\"\n{INSTALLS_A_FILE}\
                 pkg_postinst() {{ FROM_POSTINST=kept; export EXPORTED=too; }}\n\
                 pkg_prerm() {{ use flag; note \"prerm-1:by=${{REPLACED_BY_VERSION}}\"; }}\n\
                 pkg_postrm() {{ note \"postrm-1:${{FROM_POSTINST-lost}}:${{EXPORTED-lost}}\"; }}\n"
            ),
        );
        let new = probe.ebuild(
            "probe",
            "2",
            &format!(
                "{INSTALLS_A_FILE}pkg_preinst() {{ note preinst-2; }}\n\
                 pkg_postinst() {{ note postinst-2; }}\n"
            ),
        );
        probe.run(&old, BUILD_AND_MERGE).await.unwrap();
        probe.run(&new, BUILD_AND_MERGE).await.unwrap();

        assert_eq!(
            probe.log(),
            "install install preinst-2 prerm-1:by=2 postrm-1:kept:too postinst-2"
        );
        let file = fs::read_to_string(probe.path("root/usr/share/probe/file")).unwrap();
        assert_eq!(file.trim(), "2");
        assert!(!probe.path("root/var/db/pkg/app-misc/probe-1").exists());
    }

    // The saved environment is the package's code at uninstall when its ebuild
    // is gone: every function in it has to read back, here-documents included.
    #[tokio::test]
    async fn the_saved_environment_can_be_sourced_again() {
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "{INSTALLS_A_FILE}\
                 piped() {{\n\tcat <<-EOF | tr a-z A-Z\n\t\tpiped\n\tEOF\n}}\n\
                 checked() {{\n\tcat <<-EOF || note failed\n\t\tchecked\n\tEOF\n}}\n"
            ),
        );
        probe.run(&ebuild, BUILD_AND_MERGE).await.unwrap();

        let saved = probe.path("root/var/db/pkg/app-misc/probe-1/environment.bz2");
        let dump = decompress_bzip2(&fs::read(saved).unwrap()).unwrap();
        let script = probe.path("saved-environment");
        fs::write(&script, dump).unwrap();
        let out = probe.path("out");

        let repo = probe.repo();
        let mut shell = repo.shell().await.unwrap();
        shell
            .run_string(&format!(". '{script}' && {{ piped; checked; }} > '{out}'"))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(out).unwrap(), "PIPED\nchecked\n");
    }

    #[tokio::test]
    async fn a_collision_aborts_the_merge_with_the_other_owner_intact() {
        let probe = Probe::new();
        let owner = probe.ebuild("owner", "1", INSTALLS_A_FILE);
        let intruder = probe.ebuild(
            "intruder",
            "7",
            &format!("{INSTALLS_A_FILE}pkg_preinst() {{ note preinst; }}\n"),
        );
        probe.run(&owner, BUILD_AND_MERGE).await.unwrap();

        let refused = probe.run(&intruder, BUILD_AND_MERGE).await;

        assert!(refused.is_err());
        assert_eq!(probe.log(), "install install");
        let file = fs::read_to_string(probe.path("root/usr/share/probe/file")).unwrap();
        assert_eq!(file.trim(), "1");
        assert!(!probe.path("root/var/db/pkg/app-misc/intruder-7").exists());
    }

    const NOTES_ITS_PHASES: &str = "PLAIN=global\n\
         pkg_setup() { note \"setup:${MERGE_TYPE}\"; }\n\
         src_install() { export FROM_INSTALL=built; PLAIN=too; dodir /usr/share/probe; \
         echo hi > \"${ED}/usr/share/probe/file\" || die; }\n\
         pkg_preinst() { note \"preinst:${MERGE_TYPE}:${FROM_INSTALL-lost}:${PLAIN-lost}\"; \
         rm \"${ED}/usr/share/probe/file\" || die; }\n\
         pkg_postinst() { note postinst; }\n";

    #[tokio::test]
    async fn a_package_built_with_a_merge_installs_like_the_source_did() {
        if pkgdir_is_redirected() {
            return;
        }
        for prefixed in [false, true] {
            let mut probe = Probe::new();
            probe.prefixed = prefixed;
            built_then_installed_from_the_package(&probe).await;
        }
    }

    async fn built_then_installed_from_the_package(probe: &Probe) {
        let ebuild = probe.ebuild("probe", "1", NOTES_ITS_PHASES);
        probe
            .run_group(&ebuild, PhaseGroup::Full, "root", None)
            .await
            .unwrap();
        let package = probe.package("root").expect("a package next to the merge");
        let index = fs::read_to_string(probe.path("root/var/cache/binpkgs/Packages")).unwrap();
        assert!(index.contains("BUILD_ENV_KEY: generic\n"), "{index}");
        fs::create_dir_all(probe.path("root2")).unwrap();
        probe
            .run_group(&ebuild, PhaseGroup::BinpkgMerge, "root2", Some(&package))
            .await
            .unwrap();

        // pkg_preinst removes the file from the image on both sides, which it
        // can only do the second time if the package still held it.
        assert_eq!(
            probe.log(),
            "setup:source preinst:source:built:too postinst \
             setup:binary preinst:binary:built:too postinst"
        );
        let contents = |root: &str| {
            let path = probe
                .path(root)
                .join("var/db/pkg/app-misc/probe-1/CONTENTS");
            fs::read_to_string(path).unwrap()
        };
        assert!(contents("root").contains("/usr/share/probe"));
        assert_eq!(contents("root"), contents("root2"));
    }

    // A package carries the code it was built with: what the tree or the VDB's
    // ebuild copy says by the time it is installed or removed does not count.
    #[tokio::test]
    async fn a_binary_install_runs_the_functions_the_package_was_built_with() {
        if pkgdir_is_redirected() {
            return;
        }
        let probe = Probe::new();
        let says = |word: &str| format!("{INSTALLS_A_FILE}pkg_postinst() {{ note {word}; }}\n");
        let built = probe.ebuild("probe", "1", &says("packaged"));
        probe
            .run_group(&built, PhaseGroup::BuildOnly, "root", None)
            .await
            .unwrap();
        let package = probe.package("root").unwrap();

        let changed = probe.ebuild("probe", "1", &says("from-the-tree"));
        fs::create_dir_all(probe.path("root2")).unwrap();
        probe
            .run_group(&changed, PhaseGroup::BinpkgMerge, "root2", Some(&package))
            .await
            .unwrap();
        assert_eq!(probe.log(), "install packaged");
    }

    // The ebuild is not sourced at a binary install, so what it exports at
    // global scope has to come back from the package: binutils' pkg_postinst
    // calls `binutils-config ${CTARGET}-${PV}`.
    #[tokio::test]
    async fn a_binary_install_sees_what_the_ebuild_exported_at_global_scope() {
        if pkgdir_is_redirected() {
            return;
        }
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "export CTARGET=probe-target\n{INSTALLS_A_FILE}\
                 pkg_postinst() {{ note \"${{CTARGET-lost}}\"; }}\n"
            ),
        );
        probe
            .run_group(&ebuild, PhaseGroup::BuildOnly, "root", None)
            .await
            .unwrap();
        let package = probe.package("root").unwrap();
        fs::create_dir_all(probe.path("root2")).unwrap();
        probe
            .run_group(&ebuild, PhaseGroup::BinpkgMerge, "root2", Some(&package))
            .await
            .unwrap();
        assert_eq!(probe.log(), "install probe-target");
    }

    #[tokio::test]
    async fn an_uninstall_runs_the_functions_the_package_was_installed_with() {
        let probe = Probe::new();
        let says = |word: &str| format!("{INSTALLS_A_FILE}pkg_prerm() {{ note {word}; }}\n");
        let old = probe.ebuild("probe", "1", &says("installed"));
        probe.run(&old, BUILD_AND_MERGE).await.unwrap();

        let copy = probe.path("root/var/db/pkg/app-misc/probe-1/probe-1.ebuild");
        let text = fs::read_to_string(&copy).unwrap();
        fs::write(&copy, text.replace("note installed", "note from-the-copy")).unwrap();

        let new = probe.ebuild("probe", "2", INSTALLS_A_FILE);
        probe.run(&new, BUILD_AND_MERGE).await.unwrap();
        assert_eq!(probe.log(), "install install installed");
    }

    /// A saved environment holding a function the shell cannot read back
    fn unreadable_environment() -> Vec<u8> {
        use std::io::Write;

        let dump = concat!(
            "declare -- STATE=\"saved\"\n",
            "broken () \n{ \n    cat <<EOF\nbody\nEOF\n     |tr a-z A-Z\n}\n",
        );
        let mut saved = BzEncoder::new(Vec::new(), Compression::fast());
        saved.write_all(dump.as_bytes()).unwrap();
        saved.finish().unwrap()
    }

    // As in Portage: other code is not run in place of a package's own.
    #[tokio::test]
    async fn a_saved_environment_that_does_not_read_back_is_an_error() {
        let probe = Probe::new();
        let ebuild = probe.ebuild("probe", "1", "pkg_setup() { note ebuild; }\n");
        let repo = probe.repo();
        let mut shell = repo.shell().await.unwrap();
        let work = probe.path("work/probe-1");
        let saved = unreadable_environment();
        let restored =
            restore_package_environment(&mut shell, &ebuild, &work, &saved, &Shield::default())
                .await;
        let error = format!("{:#}", restored.unwrap_err());
        assert!(error.contains("sourcing the saved environment"), "{error}");
        assert!(!shell.is_phase_sourced(&ebuild));
    }

    const NOTES_ITS_REMOVAL: &str = "pkg_prerm() { note prerm; }\npkg_postrm() { note postrm; }\n";

    #[tokio::test]
    async fn a_removal_goes_on_without_its_phases_when_the_environment_is_unreadable() {
        let probe = Probe::new();
        let old = probe.ebuild(
            "probe",
            "1",
            &format!("{INSTALLS_A_FILE}{NOTES_ITS_REMOVAL}"),
        );
        probe.run(&old, BUILD_AND_MERGE).await.unwrap();
        let vdb = probe.path("root/var/db/pkg/app-misc/probe-1");
        fs::write(vdb.join("environment.bz2"), unreadable_environment()).unwrap();

        let new = probe.ebuild("probe", "2", INSTALLS_A_FILE);
        probe.run(&new, BUILD_AND_MERGE).await.unwrap();

        assert_eq!(probe.log(), "install install");
        assert!(!vdb.exists());
        assert!(probe.path("root/var/db/pkg/app-misc/probe-2").exists());
    }

    #[tokio::test]
    async fn a_removal_without_a_saved_environment_runs_the_ebuild_copy() {
        let probe = Probe::new();
        let old = probe.ebuild(
            "probe",
            "1",
            &format!("{INSTALLS_A_FILE}{NOTES_ITS_REMOVAL}"),
        );
        probe.run(&old, BUILD_AND_MERGE).await.unwrap();
        let vdb = probe.path("root/var/db/pkg/app-misc/probe-1");
        fs::remove_file(vdb.join("environment.bz2")).unwrap();
        let copy = vdb.join("probe-1.ebuild");
        let text = fs::read_to_string(&copy).unwrap();
        fs::write(&copy, text.replace("note prerm", "note prerm-of-the-copy")).unwrap();

        let new = probe.ebuild("probe", "2", INSTALLS_A_FILE);
        probe.run(&new, BUILD_AND_MERGE).await.unwrap();

        assert_eq!(probe.log(), "install install prerm-of-the-copy postrm");
    }

    #[tokio::test]
    async fn a_package_without_a_saved_environment_runs_the_ebuild_it_ships() {
        let probe = Probe::new();
        let says = |word: &str| format!("pkg_postinst() {{ note {word}; }}\n");
        let tree = probe.ebuild("probe", "1", &says("from-the-tree"));

        let image = probe.path("image");
        fs::create_dir_all(image.join("usr/share/probe")).unwrap();
        fs::write(image.join("usr/share/probe/file"), "1\n").unwrap();
        let meta = probe.path("meta");
        fs::create_dir_all(&meta).unwrap();
        for (file, value) in [("CATEGORY", "app-misc"), ("PF", "probe-1"), ("SLOT", "0")] {
            fs::write(meta.join(file), format!("{value}\n")).unwrap();
        }
        let shipped = fs::read_to_string(tree.path()).unwrap();
        fs::write(
            meta.join("probe-1.ebuild"),
            shipped.replace("from-the-tree", "shipped"),
        )
        .unwrap();
        let package = probe.path("probe-1-1.gpkg.tar");
        portage_binpkg::write_gpkg(
            &portage_binpkg::GpkgInput {
                image_dir: image.as_std_path(),
                metadata_dir: meta.as_std_path(),
                basename: "probe-1",
                signing: None,
                build_id: None,
            },
            package.as_std_path(),
        )
        .unwrap();

        probe
            .run_group(&tree, PhaseGroup::BinpkgMerge, "root", Some(&package))
            .await
            .unwrap();
        assert_eq!(probe.log(), "shipped");
        assert!(probe.path("root/usr/share/probe/file").exists());
    }

    #[tokio::test]
    async fn an_upgrade_is_told_the_version_it_replaces() {
        if pkgdir_is_redirected() {
            return;
        }
        let probe = Probe::new();
        let told = "pkg_setup() { note \"replacing=${REPLACING_VERSIONS}\"; }\n";
        let old = probe.ebuild("probe", "1", &format!("{told}{INSTALLS_A_FILE}"));
        let new = probe.ebuild("probe", "2", &format!("{told}{INSTALLS_A_FILE}"));
        for ebuild in [&old, &new] {
            probe
                .run_group(ebuild, PhaseGroup::Full, "root", None)
                .await
                .unwrap();
        }
        assert_eq!(probe.log(), "replacing= install replacing=1 install");
    }

    #[tokio::test]
    async fn a_build_only_run_packages_and_installs_nothing() {
        if pkgdir_is_redirected() {
            return;
        }
        let probe = Probe::new();
        let ebuild = probe.ebuild("probe", "1", NOTES_ITS_PHASES);
        probe
            .run_group(&ebuild, PhaseGroup::BuildOnly, "root", None)
            .await
            .unwrap();

        assert_eq!(probe.log(), "setup:buildonly");
        assert!(probe.package("root").is_some());
        assert!(!probe.path("root/var/db/pkg/app-misc").exists());
        assert!(!probe.path("root/usr").exists());
    }

    #[test]
    fn package_variables_keeps_what_the_build_set_and_the_host_did_not() {
        let dump = concat!(
            "declare -- CHOST=\"build-host\"\n",
            "declare -x LD_PRELOAD=\"/build/lib.so\"\n",
            "declare -x PATH=\"/build/bin\"\n",
            "declare -x LC_ALL=\"C\"\n",
            "declare -x CTARGET=\"build-target\"\n",
            "declare -x EPYTHON=\"python3.14\"\n",
            "declare -r FROZEN=\"1\"\n",
            "declare -a PIPESTATUS=([0]=\"0\")\n",
            "declare -- MY_STATE=\"first\n",
            "second ()\n",
            "third\"\n",
            "declare -a MY_LIST=([0]=\"a\")\n",
            "pkg_setup () \n",
            "{ \n",
            "    declare -- INSIDE=\"body\"\n",
            "}\n",
        );
        let shield = Shield {
            plain: HashSet::from(["CHOST".to_owned()]),
            exported: HashSet::from(["LD_PRELOAD".to_owned()]),
        };
        assert_eq!(
            package_variables(dump, &shield),
            concat!(
                "declare -x CTARGET=\"build-target\"\n",
                "declare -x EPYTHON=\"python3.14\"\n",
                "declare -- MY_STATE=\"first\n",
                "second ()\n",
                "third\"\n",
                "declare -a MY_LIST=([0]=\"a\")\n",
            )
        );
    }

    #[test]
    fn drop_inherited_environment_keeps_what_the_build_changed() {
        let dump = concat!(
            "declare -x LD_PRELOAD=\"/fake/root.so\"\n",
            "declare -x PATH=\"/build/bin:/usr/bin\"\n",
            "declare -x ODD=\"a\\$b\"\n",
            "declare -- LD_PRELOAD_NOTE=\"/fake/root.so\"\n",
            "pkg_setup () \n",
        );
        let inherited = |name: &str| match name {
            "LD_PRELOAD" => Some("/fake/root.so".to_owned()),
            "PATH" => Some("/usr/bin".to_owned()),
            "ODD" => Some("a$b".to_owned()),
            _ => None,
        };
        assert_eq!(
            drop_inherited_environment(dump, inherited),
            dump.replace("declare -x LD_PRELOAD=\"/fake/root.so\"\n", "")
        );
    }

    #[test]
    fn a_saved_environment_leaves_the_run_state_out() {
        let dump = concat!(
            "declare -x USE_EXPAND=\"ELIBC VIDEO_CARDS\"\n",
            "declare -x VIDEO_CARDS=\"\"\n",
            "declare -x ROOT=\"/\"\n",
            "declare -x HOME=\"/var/tmp/portage/x/homedir\"\n",
            "declare -x T=\"/var/tmp/portage/x/temp\"\n",
            "declare -- MY_PKG_STATE=\"kept\"\n",
            "my_func ()\n{\n    : HOME\n}\n",
        );
        let kept = drop_run_state(dump);
        assert_eq!(
            kept,
            concat!(
                "declare -x VIDEO_CARDS=\"\"\n",
                "declare -x T=\"/var/tmp/portage/x/temp\"\n",
                "declare -- MY_PKG_STATE=\"kept\"\n",
                "my_func ()\n{\n    : HOME\n}\n",
            )
        );
    }

    #[test]
    fn filter_declare_dump_drops_readonly_and_dynamic_vars() {
        let dump = concat!(
            "declare -x PATH=\"/usr/bin\"\n",
            "declare -ar SOME_READONLY=([0]=\"x\")\n",
            "declare -a PIPESTATUS=([0]=\"1\")\n",
            "declare -a FUNCNAME=\n",
            "declare -- BASH_ARGV0=\"\"\n",
            "declare -x BUILD_DIR=\"/work/foo\"\n",
        );
        let filtered = filter_declare_dump(dump);
        assert!(filtered.contains("PATH="));
        assert!(filtered.contains("BUILD_DIR="));
        assert!(!filtered.contains("SOME_READONLY"));
        assert!(!filtered.contains("PIPESTATUS"));
        assert!(!filtered.contains("FUNCNAME"));
        assert!(!filtered.contains("BASH_ARGV0"));
    }

    // The collision check and the packager list the image through the same
    // walk as the merge; a scan must report what a merge would install while
    // leaving the destination untouched.
    #[test]
    fn walk_image_scan_lists_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        fs::create_dir_all(image.join("usr/bin").as_std_path()).unwrap();
        fs::write(image.join("usr/bin/prog").as_std_path(), b"new").unwrap();
        symlink("prog", image.join("usr/bin/p").as_std_path()).unwrap();
        fs::create_dir_all(root.join("usr/bin").as_std_path()).unwrap();
        fs::write(root.join("usr/bin/prog").as_std_path(), b"other package").unwrap();

        let listing = |walk| {
            let found = walk_image(&image, &image, &root, &ConfigProtect::none(), false, walk);
            let mut found: Vec<_> = found
                .unwrap()
                .contents
                .into_iter()
                .map(|e| (e.path, e.md5))
                .collect();
            found.sort();
            found
        };
        let paths = listing(Walk::Scan { digests: false });
        let digests = listing(Walk::Scan { digests: true });
        assert_eq!(
            fs::read(root.join("usr/bin/prog").as_std_path()).unwrap(),
            b"other package"
        );
        assert!(!root.join("usr/bin/p").as_std_path().is_symlink());
        assert!(paths.iter().all(|(_, md5)| md5.is_none()));

        let merged = listing(Walk::Merge);
        assert_eq!(digests, merged);
        let names = |l: &[(Utf8PathBuf, Option<String>)]| -> Vec<Utf8PathBuf> {
            l.iter().map(|(p, _)| p.clone()).collect()
        };
        assert_eq!(names(&paths), names(&merged));
        assert_eq!(
            fs::read(root.join("usr/bin/prog").as_std_path()).unwrap(),
            b"new"
        );
    }

    #[test]
    fn walk_image_copies_files_and_builds_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();

        fs::create_dir_all(image.join("usr/bin").as_std_path()).unwrap();
        fs::write(image.join("usr/bin/testprog").as_std_path(), b"#!/bin/sh\n").unwrap();
        symlink("testprog", image.join("usr/bin/tp").as_std_path()).unwrap();
        fs::create_dir_all(root.as_std_path()).unwrap();

        let WalkResult { contents, size, .. } = walk_image(
            &image,
            &image,
            &root,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .unwrap();

        assert!(root.join("usr/bin/testprog").exists());
        assert!(
            root.join("usr/bin/tp")
                .as_std_path()
                .symlink_metadata()
                .is_ok()
        );

        let dirs: Vec<_> = contents
            .iter()
            .filter(|e| e.kind == ContentsKind::Dir)
            .collect();
        let objs: Vec<_> = contents
            .iter()
            .filter(|e| e.kind == ContentsKind::Obj)
            .collect();
        let syms: Vec<_> = contents
            .iter()
            .filter(|e| e.kind == ContentsKind::Sym)
            .collect();
        assert!(!dirs.is_empty());
        assert_eq!(objs.len(), 1);
        assert_eq!(syms.len(), 1);
        assert_eq!(objs[0].path, Utf8PathBuf::from("/usr/bin/testprog"));
        assert!(objs[0].md5.is_some());
        assert_eq!(syms[0].path, Utf8PathBuf::from("/usr/bin/tp"));
        assert_eq!(syms[0].target.as_deref(), Some(Utf8Path::new("testprog")));
        assert!(size > 0);
    }

    #[test]
    fn walk_image_rewrites_absolute_symlink_into_d() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root_on = Utf8PathBuf::try_from(tmp.path().join("root-on")).unwrap();
        let root_off = Utf8PathBuf::try_from(tmp.path().join("root-off")).unwrap();
        fs::create_dir_all(image.join("usr/bin").as_std_path()).unwrap();
        fs::write(image.join("usr/bin/tool").as_std_path(), b"x").unwrap();
        let abs = image.join("usr/bin/tool");
        symlink(abs.as_std_path(), image.join("usr/bin/tp").as_std_path()).unwrap();
        fs::create_dir_all(root_on.as_std_path()).unwrap();
        fs::create_dir_all(root_off.as_std_path()).unwrap();

        let WalkResult { contents, .. } = walk_image(
            &image,
            &image,
            &root_on,
            &ConfigProtect::none(),
            true,
            Walk::Merge,
        )
        .unwrap();
        let tp = contents
            .iter()
            .find(|e| e.path.as_str() == "/usr/bin/tp")
            .unwrap();
        assert_eq!(tp.target.as_deref(), Some(Utf8Path::new("/usr/bin/tool")));

        let WalkResult { contents, .. } = walk_image(
            &image,
            &image,
            &root_off,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .unwrap();
        let tp = contents
            .iter()
            .find(|e| e.path.as_str() == "/usr/bin/tp")
            .unwrap();
        assert_eq!(tp.target.as_deref(), Some(abs.as_path()));
    }

    // PMS 13.4.1 strips a leading $D, not $ED. Under a real EPREFIX, $ED is
    // a subdir of $D (`$D$EPREFIX`) — the two prior bugs: a target using
    // bare $D didn't match a strip-$ED prefix at all and stayed dangling;
    // a target using $ED got the whole prefix offset stripped, escaping it.
    #[test]
    fn walk_image_strips_bare_d_not_ed_under_a_real_eprefix() {
        let tmp = tempfile::tempdir().unwrap();
        let d = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let ed = d.join("prefixoff");
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        fs::create_dir_all(ed.join("usr/bin").as_std_path()).unwrap();
        fs::write(ed.join("usr/bin/tool").as_std_path(), b"x").unwrap();
        // A symlink target using the bare $D path (a common ebuild mistake
        // under offset-prefix EAPIs).
        symlink(
            d.join("usr/bin/tool").as_std_path(),
            ed.join("usr/bin/tp_bare_d").as_std_path(),
        )
        .unwrap();
        // A symlink target using $ED (the correct convention).
        symlink(
            ed.join("usr/bin/tool").as_std_path(),
            ed.join("usr/bin/tp_ed").as_std_path(),
        )
        .unwrap();
        fs::create_dir_all(root.as_std_path()).unwrap();

        let WalkResult { contents, .. } =
            walk_image(&ed, &d, &root, &ConfigProtect::none(), true, Walk::Merge).unwrap();

        let bare_d = contents
            .iter()
            .find(|e| e.path.as_str() == "/usr/bin/tp_bare_d")
            .unwrap();
        assert_eq!(
            bare_d.target.as_deref(),
            Some(Utf8Path::new("/usr/bin/tool")),
            "a bare-$D target must be rewritten relative to $D, not left unmodified"
        );

        let via_ed = contents
            .iter()
            .find(|e| e.path.as_str() == "/usr/bin/tp_ed")
            .unwrap();
        assert_eq!(
            via_ed.target.as_deref(),
            Some(Utf8Path::new("/prefixoff/usr/bin/tool")),
            "an $ED-based target must keep the $EPREFIX offset, not have it stripped away"
        );
    }

    #[test]
    fn walk_image_empty_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        fs::create_dir_all(image.as_std_path()).unwrap();
        fs::create_dir_all(root.as_std_path()).unwrap();

        let WalkResult { contents, size, .. } = walk_image(
            &image,
            &image,
            &root,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .unwrap();
        assert!(contents.is_empty());
        assert_eq!(size, 0);
    }

    #[test]
    fn walk_image_nonexistent() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("no-such-image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        let WalkResult { contents, size, .. } = walk_image(
            &image,
            &image,
            &root,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .unwrap();
        assert!(contents.is_empty());
        assert_eq!(size, 0);
    }

    #[test]
    fn config_protect_diverts_existing_differing_files() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();

        // An existing, differing config file under a protected path.
        fs::create_dir_all(root.join("etc").as_std_path()).unwrap();
        fs::write(root.join("etc/foo.conf").as_std_path(), b"old\n").unwrap();
        // A masked subpath that auto-updates, and a brand-new protected file.
        fs::create_dir_all(root.join("etc/env.d").as_std_path()).unwrap();
        fs::write(root.join("etc/env.d/99x").as_std_path(), b"old\n").unwrap();

        fs::create_dir_all(image.join("etc/env.d").as_std_path()).unwrap();
        fs::write(image.join("etc/foo.conf").as_std_path(), b"new\n").unwrap();
        fs::write(image.join("etc/env.d/99x").as_std_path(), b"new\n").unwrap();
        fs::write(image.join("etc/new.conf").as_std_path(), b"fresh\n").unwrap();

        let cp = ConfigProtect::for_test(&["/etc"], &["/etc/env.d"]);
        let WalkResult {
            contents,
            protected,
            ..
        } = walk_image(&image, &image, &root, &cp, false, Walk::Merge).unwrap();

        // Differing protected file diverted; original untouched.
        assert_eq!(
            fs::read(root.join("etc/foo.conf").as_std_path()).unwrap(),
            b"old\n"
        );
        assert_eq!(
            fs::read(root.join("etc/._cfg0000_foo.conf").as_std_path()).unwrap(),
            b"new\n"
        );
        // Masked path overwritten in place (no divert).
        assert_eq!(
            fs::read(root.join("etc/env.d/99x").as_std_path()).unwrap(),
            b"new\n"
        );
        assert!(!root.join("etc/._cfg0000_99x").exists());
        // New protected file merged directly.
        assert_eq!(
            fs::read(root.join("etc/new.conf").as_std_path()).unwrap(),
            b"fresh\n"
        );

        assert_eq!(protected, [Utf8PathBuf::from("/etc/foo.conf")]);
        // CONTENTS records the real path with the new md5, never the ._cfg.
        let foo = contents
            .iter()
            .find(|e| e.path == Utf8Path::new("/etc/foo.conf"))
            .unwrap();
        assert_eq!(
            foo.md5.as_deref(),
            Some(&*format!("{:x}", md5::compute(b"new\n")))
        );
        assert!(!contents.iter().any(|e| e.path.as_str().contains("._cfg")));
    }

    #[test]
    fn walk_image_overwrites_readonly_file() {
        // Re-merging over an existing read-only file (e.g. bash's mode-0555
        // bashbug) must not EACCES: the destination is unlinked before copy, so
        // the copy creates a fresh file (directory write perm is enough).
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();

        fs::create_dir_all(root.join("usr/bin").as_std_path()).unwrap();
        fs::write(root.join("usr/bin/bug").as_std_path(), b"old\n").unwrap();
        // Make the existing destination read-only (mode 0555).
        std::fs::set_permissions(
            root.join("usr/bin/bug").as_std_path(),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();

        fs::create_dir_all(image.join("usr/bin").as_std_path()).unwrap();
        fs::write(image.join("usr/bin/bug").as_std_path(), b"new\n").unwrap();

        let WalkResult { contents, .. } = walk_image(
            &image,
            &image,
            &root,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .expect("re-merge over a read-only file must succeed (unlink before copy)");

        assert_eq!(
            fs::read(root.join("usr/bin/bug").as_std_path()).unwrap(),
            b"new\n"
        );
        // The image mode is applied after copy; the read-only 0555 dest was
        // replaced, so the new content is readable.
        assert!(contents.iter().any(|e| e.path == "/usr/bin/bug"));
    }

    #[test]
    fn walk_image_preserves_symlink_mtime() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        fs::create_dir_all(image.join("usr/bin").as_std_path()).unwrap();
        fs::write(image.join("usr/bin/tool").as_std_path(), b"x").unwrap();
        symlink("tool", image.join("usr/bin/tp").as_std_path()).unwrap();
        fs::create_dir_all(root.as_std_path()).unwrap();

        // Backdate the image symlink's own mtime.
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
        let want = Timespec {
            tv_sec: 1_000_000_000,
            tv_nsec: 0,
        };
        let _ = utimensat(
            CWD,
            image.join("usr/bin/tp").as_str(),
            &Timestamps {
                last_access: want,
                last_modification: want,
            },
            AtFlags::SYMLINK_NOFOLLOW,
        );

        walk_image(
            &image,
            &image,
            &root,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .unwrap();

        let merged = fs::symlink_metadata(root.join("usr/bin/tp").as_std_path()).unwrap();
        assert_eq!(merged.mtime(), 1_000_000_000);
    }

    #[test]
    fn walk_image_preserves_intra_image_hardlinks() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();

        fs::create_dir_all(image.join("usr/bin").as_std_path()).unwrap();
        fs::write(
            image.join("usr/bin/tool").as_std_path(),
            b"#!/bin/sh\necho hi\n",
        )
        .unwrap();
        // Two hardlinks to the same inode in the image.
        fs::hard_link(
            image.join("usr/bin/tool").as_std_path(),
            image.join("usr/bin/tool-alias").as_std_path(),
        )
        .unwrap();
        // A separate, identical-content file that is NOT a hardlink.
        fs::write(
            image.join("usr/bin/copy").as_std_path(),
            b"#!/bin/sh\necho hi\n",
        )
        .unwrap();
        fs::create_dir_all(root.as_std_path()).unwrap();

        walk_image(
            &image,
            &image,
            &root,
            &ConfigProtect::none(),
            false,
            Walk::Merge,
        )
        .unwrap();

        let a = fs::metadata(root.join("usr/bin/tool").as_std_path()).unwrap();
        let b = fs::metadata(root.join("usr/bin/tool-alias").as_std_path()).unwrap();
        let c = fs::metadata(root.join("usr/bin/copy").as_std_path()).unwrap();
        // The two image-hardlinks share one inode in ROOT.
        assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
        // The non-hardlinked file stays independent.
        assert_ne!((a.dev(), a.ino()), (c.dev(), c.ino()));
    }

    #[test]
    fn config_protect_reuses_matching_cfg_and_increments_otherwise() {
        let tmp = tempfile::tempdir().unwrap();
        let image = Utf8PathBuf::try_from(tmp.path().join("image")).unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().join("root")).unwrap();
        fs::create_dir_all(root.join("etc").as_std_path()).unwrap();
        fs::write(root.join("etc/foo.conf").as_std_path(), b"old\n").unwrap();
        // A pending ._cfg already holding the exact content we're about to install.
        fs::write(root.join("etc/._cfg0000_foo.conf").as_std_path(), b"new\n").unwrap();
        fs::create_dir_all(image.join("etc").as_std_path()).unwrap();
        fs::write(image.join("etc/foo.conf").as_std_path(), b"new\n").unwrap();

        let cp = ConfigProtect::for_test(&["/etc"], &[]);
        walk_image(&image, &image, &root, &cp, false, Walk::Merge).unwrap();
        // Reused the existing ._cfg0000 rather than creating ._cfg0001.
        assert!(!root.join("etc/._cfg0001_foo.conf").exists());
        assert_eq!(
            fs::read(root.join("etc/._cfg0000_foo.conf").as_std_path()).unwrap(),
            b"new\n"
        );
    }

    #[test]
    fn remove_old_unique_files_removes_only_unique() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::try_from(tmp.path().to_owned()).unwrap();

        fs::create_dir_all(root.join("usr/bin").as_std_path()).unwrap();
        fs::write(root.join("usr/bin/old-only").as_std_path(), b"old").unwrap();
        fs::write(root.join("usr/bin/shared").as_std_path(), b"shared").unwrap();

        let old_contents = vec![
            ContentsEntry {
                kind: ContentsKind::Dir,
                path: "/usr/bin".into(),
                md5: None,
                mtime: None,
                target: None,
            },
            ContentsEntry {
                kind: ContentsKind::Obj,
                path: "/usr/bin/old-only".into(),
                md5: Some("aa".into()),
                mtime: Some(0),
                target: None,
            },
            ContentsEntry {
                kind: ContentsKind::Obj,
                path: "/usr/bin/shared".into(),
                md5: Some("bb".into()),
                mtime: Some(0),
                target: None,
            },
        ];
        let new_contents = vec![ContentsEntry {
            kind: ContentsKind::Obj,
            path: "/usr/bin/shared".into(),
            md5: Some("cc".into()),
            mtime: Some(1),
            target: None,
        }];

        remove_old_unique_files(&old_contents, &new_contents, &HashSet::new(), &root);

        assert!(!root.join("usr/bin/old-only").exists());
        assert!(root.join("usr/bin/shared").exists());
        assert!(root.join("usr/bin").exists());
    }

    #[tokio::test]
    async fn a_replacement_does_not_run_the_new_packages_shell_in_the_old_prerm() {
        let probe = Probe::new();
        let old = probe.ebuild(
            "probe",
            "1",
            &format!(
                "{INSTALLS_A_FILE}\
                 pkg_prerm() {{ \
                   if declare -F leaked_func >/dev/null 2>&1; then note func:leaked; \
                   else note clean-func; fi; \
                   note \"var:${{LEAKED-clean}}\"; \
                   note \"by=${{REPLACED_BY_VERSION}}\"; \
                 }}\n"
            ),
        );
        let new = probe.ebuild(
            "probe",
            "2",
            &format!("export LEAKED=from-the-new\nleaked_func() {{ :; }}\n{INSTALLS_A_FILE}"),
        );
        probe.run(&old, BUILD_AND_MERGE).await.unwrap();
        probe.run(&new, BUILD_AND_MERGE).await.unwrap();
        let log = probe.log();
        assert!(log.contains("clean-func"), "{log}");
        assert!(log.contains("var:clean"), "{log}");
        assert!(log.contains("by=2"), "{log}");
        assert!(!log.contains("func:leaked"), "{log}");
        assert!(!log.contains("from-the-new"), "{log}");
    }

    #[tokio::test]
    async fn a_later_removal_does_not_keep_the_previous_shell() {
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "{INSTALLS_A_FILE}\
                 pkg_prerm() {{ \
                   if declare -F leaked_func >/dev/null 2>&1; then note func:leaked; \
                   else note clean-func; fi; \
                   note \"var:${{LEAKED-clean}}\"; \
                 }}\n"
            ),
        );
        probe.run(&ebuild, BUILD_AND_MERGE).await.unwrap();

        let root = probe.path("root");
        let vdb = Vdb::open(root.join("var/db/pkg")).unwrap();
        let pkg = vdb.packages().into_iter().next().unwrap();
        let repo = probe.repo();
        let mut shell = repo.shell().await.unwrap();
        shell.save_profile_session();
        shell
            .run_string("leaked_func() { :; }; export LEAKED=from-the-previous")
            .await
            .unwrap();
        let mut registry = preserve_libs::PreservedLibsRegistry::load(&root);
        let graph = preserve_libs::build_link_graph(&vdb, &HashSet::new(), &registry, &root);
        unmerge_standalone(
            &mut shell,
            &pkg,
            &probe.path("work"),
            &root,
            &vdb,
            &graph,
            &mut registry,
        )
        .await
        .unwrap();
        let log = probe.log();
        assert!(log.contains("clean-func"), "{log}");
        assert!(log.contains("var:clean"), "{log}");
        assert!(!log.contains("func:leaked"), "{log}");
        assert!(!log.contains("from-the-previous"), "{log}");
    }

    /// Remove the one package the probe's root holds, from a shell whose configuration is `config`
    async fn remove_probe(probe: &Probe, config: &str) {
        let root = probe.path("root");
        let vdb = Vdb::open(root.join("var/db/pkg")).unwrap();
        let pkg = vdb.packages().into_iter().next().unwrap();
        let repo = probe.repo();
        let mut shell = repo.shell().await.unwrap();
        shell.run_string(config).await.unwrap();
        shell.save_profile_session();
        let mut registry = preserve_libs::PreservedLibsRegistry::load(&root);
        let graph = preserve_libs::build_link_graph(&vdb, &HashSet::new(), &registry, &root);
        unmerge_standalone(
            &mut shell,
            &pkg,
            &probe.path("unmerge"),
            &root,
            &vdb,
            &graph,
            &mut registry,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn pkg_info_runs_with_what_the_build_saved() {
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "IUSE=\"foo\"\n{INSTALLS_A_FILE}\
                 pkg_setup() {{ FROM_BUILD=kept; }}\n\
                 pkg_info() {{ note \"${{EBUILD_PHASE}}:${{FROM_BUILD}}:$(usex foo yes no)\"; }}\n"
            ),
        );
        probe.run(&ebuild, BUILD_AND_MERGE).await.unwrap();
        let root = probe.path("root");
        let vdb = Vdb::open(root.join("var/db/pkg")).unwrap();
        let pkg = vdb.packages().into_iter().next().unwrap();
        fs::write(pkg.path().join("USE"), "foo\n").unwrap();
        let repo = probe.repo();
        let mut shell = repo.shell().await.unwrap();
        run_installed_info(&mut shell, &pkg, &probe.path("info"), &root)
            .await
            .unwrap();
        let log = probe.log();
        assert!(log.contains("info:kept:yes"), "{log}");
    }

    // The removal phases see the USE the package was recorded with, groups included.
    #[tokio::test]
    async fn a_removal_runs_with_the_recorded_use() {
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "IUSE=\"foo\"\n{INSTALLS_A_FILE}\
                 pkg_prerm() {{ note \"foo=$(usex foo yes no) cards=${{VIDEO_CARDS}}\"; }}\n"
            ),
        );
        probe.run(&ebuild, BUILD_AND_MERGE).await.unwrap();
        let record = probe.path("root/var/db/pkg/app-misc/probe-1/USE");
        fs::write(&record, "foo video_cards_fbdev\n").unwrap();
        remove_probe(
            &probe,
            "export USE=video_cards_intel USE_EXPAND=VIDEO_CARDS VIDEO_CARDS=intel",
        )
        .await;
        let log = probe.log();
        assert!(log.contains("foo=yes cards=fbdev"), "{log}");
    }

    // Without an ebuild copy the saved environment runs the phases, in this removal's directories.
    #[tokio::test]
    async fn a_removal_from_the_saved_environment_runs_in_its_own_phase() {
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "{INSTALLS_A_FILE}\
                 pkg_prerm() {{ note \"${{EBUILD_PHASE}}:${{T}}:${{HOME}} distdir=${{DISTDIR:+set}}\"; }}\n\
                 pkg_postrm() {{ note \"${{EBUILD_PHASE}}:${{T}}\"; }}\n"
            ),
        );
        probe.run(&ebuild, BUILD_AND_MERGE).await.unwrap();
        fs::remove_file(probe.path("root/var/db/pkg/app-misc/probe-1/probe-1.ebuild")).unwrap();
        remove_probe(&probe, ":").await;
        let (unmerge, build) = (probe.path("unmerge"), probe.path("work"));
        let log = probe.log();
        assert!(log.contains(&format!("prerm:{unmerge}/")), "{log}");
        assert!(
            log.contains(".unmerge/temp:") && log.contains(".unmerge/homedir"),
            "{log}"
        );
        assert!(log.contains(&format!("postrm:{unmerge}/")), "{log}");
        assert!(log.contains("distdir=set"), "{log}");
        assert!(!log.contains(build.as_str()), "{log}");
    }

    #[tokio::test]
    async fn a_binary_install_uses_the_ebuild_the_package_ships() {
        if pkgdir_is_redirected() {
            return;
        }
        let probe = Probe::new();
        let ebuild = probe.ebuild(
            "probe",
            "1",
            &format!(
                "pkg_pretend() {{ FROM_PRETEND=1; }}\n\
                 pkg_setup() {{ note \"eapi=${{EAPI}} pretend=${{FROM_PRETEND-unset}} \
                 files=${{FILESDIR}}\"; }}\n\
                 {INSTALLS_A_FILE}"
            ),
        );
        probe
            .run_group(&ebuild, PhaseGroup::BuildOnly, "root", None)
            .await
            .unwrap();
        let package = probe.package("root").unwrap();

        let text = fs::read_to_string(ebuild.path()).unwrap();
        fs::write(
            ebuild.path(),
            text.replace("EAPI=8", "EAPI=5")
                .replace("pkg_pretend() { FROM_PRETEND=1; }\n", ""),
        )
        .unwrap();
        let cache = probe.path("repo/metadata/md5-cache/app-misc/probe-1");
        let cache_text = fs::read_to_string(&cache).unwrap();
        fs::write(&cache, cache_text.replace("pretend ", "")).unwrap();

        fs::create_dir_all(probe.path("root2")).unwrap();
        probe
            .run_group(&ebuild, PhaseGroup::BinpkgMerge, "root2", Some(&package))
            .await
            .unwrap();

        let log = probe.log();
        assert!(log.contains("eapi=8"), "{log}");
        assert!(!log.contains("eapi=5"), "{log}");
        assert!(!log.contains("pretend=1"), "{log}");
        assert!(log.contains("work/root2/probe-1/files"), "{log}");

        let shipped =
            fs::read_to_string(probe.path("root2/var/db/pkg/app-misc/probe-1/probe-1.ebuild"))
                .unwrap();
        assert!(shipped.contains("EAPI=8"), "{shipped}");
        assert!(shipped.contains("pkg_pretend"), "{shipped}");
    }
}
