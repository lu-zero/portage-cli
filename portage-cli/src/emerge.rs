//! Emerge resolve-and-merge orchestration

use std::io::Write;
use std::str::FromStr;

use anyhow::{Context, bail};
use camino::Utf8Path;

use crate::cli;
use crate::error::{self, Result};
use crate::merge::confirm_action;
use crate::merge::run_merge_plan;
use crate::query::depgraph::{TargetAtom, TargetOrigin};
use crate::vdb::open_cli_vdb;
use crate::{binpkg, ebuild, maint, preflight, preserve_libs, query, search};

/// Parse every token as a [`portage_atom::Dep`], failing the whole list on the first
/// invalid atom
///
/// Use this for destructive operations (`-c`/`--depclean`) where dropping a typo would
/// change the meaning of the command (e.g. a targeted depclean silently becoming a
/// full-system clean).
pub(crate) fn parse_atoms_strict(raw: &[String]) -> Result<Vec<portage_atom::Dep>> {
    raw.iter()
        .map(|s| portage_atom::Dep::from_str(s).with_context(|| format!("invalid atom '{s}'")))
        .collect()
}

/// Expand `@set` references in `raw` to concrete atoms, leaving plain atoms untouched
///
/// Sets are a portage-config concept (not PMS); resolution lives in
/// `portage_repo::SetResolver`. The profile stack comes from
/// `<config_root>/etc/portage/make.profile` (for `@system`/`@profile`); user sets,
/// `@world`, and `@selected` are read from `eroot`.
///
/// `@preserved-rebuild` is handled separately, inline below — a
/// VDB/preserve-libs-registry query `SetResolver` has no access to.
///
/// Failures (unknown set, bad profile link) are reported and the offending
/// token dropped, matching `parse_atoms`' tolerance of bad atoms — a typo
/// shouldn't abort the whole run, and `@system` against a host with no profile
/// is a configuration error, not a crash.
///
/// Each expanded atom keeps the name of the set it came from: whether an
/// unsatisfiable target aborts the run or merely warns depends on it (see
/// [`TargetOrigin`]).
/// Expand `@set` references; used by emerge and quickpkg.
pub(crate) fn expand_sets(raw: &[String], roots: &portage_resolve::Roots) -> Vec<TargetAtom> {
    // Build the resolver lazily, only when a set ref is actually present, so a
    // plain `em foo` (no sets) pays no profile-build cost.
    let config_root = roots.config();
    let eroot = roots.merge_root();
    let mut out = Vec::with_capacity(raw.len());
    #[allow(unused_assignments)]
    // stack_holder's initial None may not be read if no sets are expanded
    let mut stack_holder: Option<portage_repo::ProfileStack> = None;
    let mut resolver: Option<portage_repo::SetResolver<'_>> = None;

    for s in raw {
        let Some(name) = portage_repo::set_name(s) else {
            out.push(TargetAtom::explicit(s.clone()));
            continue;
        };

        // `@security` needs the GLSA repo + the configured arch + the VDB —
        // all derivable from `roots` (a system set should reflect actual
        // config, not `--repo`/`--arch` CLI overrides, so it deliberately
        // does NOT go through the `&Cli`-based applet helpers).
        if name == "security" {
            match crate::glsa::security_atoms_from_roots(roots) {
                Ok(atoms) => out.extend(atoms.iter().map(|d| TargetAtom {
                    atom: d.to_string(),
                    origin: TargetOrigin::Set(name.to_string()),
                })),
                Err(e) => crate::style::warn_line!("skipping @{name}: {e}"),
            }
            continue;
        }

        // VDB-aware built-in sets (@preserved-rebuild, …) need the live VDB
        // and/or related registries, none of which `SetResolver` (profile/
        // config-only, in `portage_repo`) has access to — route them through
        // the shared `resolve_vdb_set` instead of the generic resolver below.
        // `None` means "not a VDB-aware name"; fall through to `SetResolver`.
        if let Some(res) = maint::sets::resolve_vdb_set(name, eroot) {
            match res {
                Ok(atoms) => out.extend(atoms.iter().map(|d| TargetAtom {
                    atom: d.to_string(),
                    origin: TargetOrigin::Set(name.to_string()),
                })),
                Err(e) => crate::style::warn_line!("skipping @{name}: {e}"),
            }
            continue;
        }

        if resolver.is_none() {
            let config_root = config_root.unwrap_or(Utf8Path::new("/"));
            let portage_dir = config_root.join("etc/portage");
            let profile_link = portage_dir.join("make.profile");
            match portage_repo::resolve_profile_path(profile_link.as_std_path())
                .map_err(|e| anyhow::anyhow!("cannot resolve make.profile for @set expansion: {e}"))
                .and_then(|p| {
                    portage_repo::ProfileStack::build_in(p, config_root)
                        .map_err(|e| anyhow::anyhow!("failed to build profile stack: {e}"))
                })
                .and_then(|st| {
                    st.with_user_profile(portage_dir.join("profile").into_std_path_buf())
                        .map_err(|e| {
                            anyhow::anyhow!("failed to append site-local user profile: {e}")
                        })
                }) {
                Ok(st) => {
                    // get_or_insert (not `stack_holder = Some(st); ...unwrap()`) hands
                    // back the `&ProfileStack` directly, so there's nothing to unwrap.
                    let stack = stack_holder.get_or_insert(st);
                    resolver = Some(portage_repo::SetResolver::new(stack, eroot));
                }
                Err(e) => {
                    crate::style::warn_line!("cannot expand @{name}: {e}");
                    // Cannot expand any sets if resolver creation failed; push raw string
                    out.push(TargetAtom::explicit(s.clone()));
                    continue;
                }
            }
        }

        // If we have a resolver, use it; otherwise skip (resolver creation failed earlier)
        if let Some(res) = resolver.as_ref() {
            match res.resolve(name) {
                Ok(atoms) => out.extend(atoms.iter().map(|d| TargetAtom {
                    atom: d.to_string(),
                    origin: TargetOrigin::Set(name.to_string()),
                })),
                Err(e) => crate::style::warn_line!("skipping @{name}: {e}"),
            }
        } else {
            // Resolver creation failed for earlier set; push raw string
            out.push(TargetAtom::explicit(s.clone()));
        }
    }
    out
}
pub(crate) struct EmergeOpts<'a> {
    /// USE tokens forced for resolve + build (emerge syntax: `headers-only`, `-cxx`)
    ///
    /// Applied as a transient *conf-layer* override (`DepgraphOpts::extra_use_override`,
    /// catalyst's `CATALYST_USE` layer), not the process environment — env sits above
    /// `package.use` and would wipe package.use / break `--autosolve-use` under
    /// `USE="-* build"`.
    pub use_override: &'a [String],
    /// `--nodeps`: merge only the named atoms, no dependency expansion
    pub nodeps: bool,
    /// Override depgraph flags for this call; `None` → `cli.depgraph_flags`
    pub depgraph_flags: Option<crate::cli::DepgraphFlags>,
    /// Override merge flags for this call; `None` → `cli.merge_flags`
    ///
    /// The staged driver merges subcommand + top-level flags so either position works
    /// (`em -j 80 stages …` vs `em stages … -j 80`).
    pub merge_flags: Option<crate::cli::MergeFlags>,
    /// Install into the plain outer EROOT, ignoring `--target` sysroot substitution
    ///
    /// Used for host-side `cross-*` toolchain steps.
    pub use_outer_eroot: bool,
    /// Use only the target VDB as the installed view (no host-base sharing)
    /// Native toolchain bootstrap into an empty `--root`.
    pub target_only_installed_view: bool,
    /// Update world on a successful real user merge (emerge `_world_atom`)
    /// Staged/internal steps leave this false.
    pub update_world: bool,
    /// Replaying `-r`/`--resume` — resume-state save must not rotate backup
    /// Only [`resume_atoms`] sets this true.
    pub is_resume: bool,
    /// Optional activity bus; `None` → default live-FS sink for real merges
    pub activity: Option<crate::activity::ActivityBus>,
    /// Session correlation (outer job_id / parent_job_id for staged plans)
    pub activity_session: crate::activity::ActivitySessionOpts,
    /// In-memory crossdev aliases for this resolve
    ///
    /// Empty for normal emerges; staged crossdev `-p` passes the planned alias here.
    pub extra_aliases: &'a [portage_repo::RepoEntry],
    /// Directories ahead of the sanitised build `PATH`
    ///
    /// Empty to use what `em setup --local` recorded for the prefix, if any.
    pub extra_path: &'a [camino::Utf8PathBuf],
    /// Force widened candidate supply even without an active `--target`
    ///
    /// `emerge_atoms` already widens automatically under `--target` (crossdev
    /// flows); this is for callers outside that gate.
    pub autounmask_widen: bool,
    /// In-memory `package.use` for this merge only — see
    /// [`query::depgraph::DepgraphOpts::extra_package_use`]
    pub extra_package_use: &'a [(portage_atom::Dep, Vec<gentoo_core::UseToken>)],
    /// Config pending `--init-target`'s writes, read in place of the files: staged crossdev
    /// `-p` or an unconfirmed `-a` on a never-initialized target. `None` for every normal
    /// emerge, and for a target that already exists.
    pub pending_config: Option<&'a portage_resolve::use_env::PendingConfig>,
}

/// [`EmergeOpts`] minus its borrowed `use_override` (already folded into
/// `extra_use_override` by the time [`emerge_atoms_inner`] needs it) — keeps
/// that function to a single options argument instead of one parameter per
/// field.
struct ResolvedEmergeOpts<'a> {
    nodeps: bool,
    depgraph_flags: Option<crate::cli::DepgraphFlags>,
    merge_flags: Option<crate::cli::MergeFlags>,
    use_outer_eroot: bool,
    target_only_installed_view: bool,
    extra_use_override: Option<String>,
    update_world: bool,
    is_resume: bool,
    activity: Option<crate::activity::ActivityBus>,
    activity_session: crate::activity::ActivitySessionOpts,
    extra_aliases: &'a [portage_repo::RepoEntry],
    extra_path: &'a [camino::Utf8PathBuf],
    autounmask_widen: bool,
    extra_package_use: &'a [(portage_atom::Dep, Vec<gentoo_core::UseToken>)],
    pending_config: Option<&'a portage_resolve::use_env::PendingConfig>,
    /// Set once the merge's own activity bus exists; until then a failure is reported as
    /// [`crate::activity::ActivityEvent::PlanFailed`]
    bus_attached: &'a std::sync::atomic::AtomicBool,
}

pub(crate) async fn emerge_atoms(
    cli: &cli::Cli,
    raw_atoms: &[String],
    opts: EmergeOpts<'_>,
) -> Result<()> {
    // A conf-layer `USE=` assignment for this step, sourced at the same
    // position as a real make.conf (`resolve_use_flags`'s `extra_use_override`)
    // — not a process-env mutation, so it correctly sits *below*
    // `package.use` (layer 5) instead of wiping it.
    let extra_use_override = (!opts.use_override.is_empty())
        .then(|| format!("USE=\"{}\"\n", opts.use_override.join(" ")));
    let bus_attached = std::sync::atomic::AtomicBool::new(false);
    let failure_bus = opts.activity.clone();
    let session = opts.activity_session.clone();
    let result = emerge_atoms_inner(
        cli,
        raw_atoms,
        ResolvedEmergeOpts {
            nodeps: opts.nodeps,
            depgraph_flags: opts.depgraph_flags,
            merge_flags: opts.merge_flags,
            use_outer_eroot: opts.use_outer_eroot,
            target_only_installed_view: opts.target_only_installed_view,
            extra_use_override,
            update_world: opts.update_world,
            is_resume: opts.is_resume,
            activity: opts.activity,
            activity_session: opts.activity_session,
            extra_aliases: opts.extra_aliases,
            extra_path: opts.extra_path,
            autounmask_widen: opts.autounmask_widen,
            extra_package_use: opts.extra_package_use,
            pending_config: opts.pending_config,
            bus_attached: &bus_attached,
        },
    )
    .await;
    if let Err(e) = &result
        && !bus_attached.load(std::sync::atomic::Ordering::Relaxed)
    {
        report_plan_failure(cli, failure_bus, &session, e);
    }
    result
}

fn plan_failure(e: &anyhow::Error) -> crate::activity::PlanFailure {
    use crate::activity::PlanFailure;
    if e.downcast_ref::<error::ResolveFailed>().is_some() {
        PlanFailure::Unresolvable
    } else if e.downcast_ref::<error::UnsatisfiableTarget>().is_some() {
        PlanFailure::UnsatisfiableTarget
    } else if e.downcast_ref::<error::ConfigChangesNeeded>().is_some() {
        PlanFailure::ConfigChangesNeeded
    } else if e.downcast_ref::<error::NoValidAtoms>().is_some() {
        PlanFailure::NoValidAtoms
    } else {
        PlanFailure::Other
    }
}

/// Tell the activity outputs why a merge stopped before its session: the terminal already has it
fn report_plan_failure(
    cli: &cli::Cli,
    bus: Option<crate::activity::ActivityBus>,
    session: &crate::activity::ActivitySessionOpts,
    e: &anyhow::Error,
) {
    let reason = plan_failure(e);
    let needs = e
        .downcast_ref::<error::ConfigChangesNeeded>()
        .map(|c| c.0.clone())
        .unwrap_or_default();
    let bus = match bus {
        Some(bus) => bus,
        None => {
            let bus = crate::activity::ActivityBus::new();
            let outputs = cli.effective_activity();
            let attached = crate::activity::attach_jsonl_outputs(
                &bus,
                outputs.activity_fd,
                outputs.activity_jsonl.as_deref(),
            );
            if let Err(e) = attached {
                crate::style::warn_line!("{e:#}");
                return;
            }
            bus
        }
    };
    bus.emit(crate::activity::ActivityEvent::PlanFailed {
        v: crate::activity::ACTIVITY_EVENT_VERSION,
        job_id: crate::activity::resolve_job_id(session, None).into(),
        parent_job_id: session.parent_job_id.as_deref().map(Into::into),
        reason,
        message: crate::style::render_error_chain(e).into(),
        changes: needs.changes,
        problems: needs.problems,
        at: crate::activity::ActivityEvent::now(),
    });
}

/// `--eta` estimate for `outcome.plan`, formatted for terminal display
/// Shared by the `-p`/`--pretend` preview and the `-a`/`--ask` confirmation
/// prompt, so "am I about to start a 25-minute build" is visible at the
/// point the user is actually asked to confirm, not only under a dry-run
/// preview.
fn eta_message(
    roots: &portage_resolve::Roots,
    merge_flags: &cli::MergeFlags,
    outcome: &query::depgraph::DepgraphOutcome,
) -> String {
    let store = crate::activity::DurationStore::load(roots.merge_root());
    let pkgs: Vec<_> = outcome
        .plan
        .iter()
        .map(|p| crate::activity::EtaPkg {
            cpn: p.cpv.cpn,
            cpv: p.cpv.to_string(),
        })
        .collect();
    let jobs = merge_flags.jobs.unwrap_or(1);
    // Prefer critical-path list-schedule when the depgraph gave us
    // build_blockers (same graph as --jobs parallel merge).
    let eta = crate::activity::estimate_remaining_with_blockers(
        &store,
        &pkgs,
        &outcome.build_blockers,
        jobs,
        15,
    );
    crate::activity::format_eta(&eta)
}

/// `--ask` confirmation for a merge: "{verb} these N package(s)", plus an
/// "and unmerge M blocked package(s)" clause when this merge will also
/// auto-unmerge PMS 8.3.2 blocker victims. `skip_unmerge` is `-f`/`-F`/`-B`
/// (which never install, so never unmerge either) — the prompt must not
/// promise a removal that won't actually happen.
fn confirm_merge(
    verb: &str,
    outcome: &query::depgraph::DepgraphOutcome,
    skip_unmerge: bool,
) -> Result<bool> {
    let unmerge_count = if skip_unmerge {
        0
    } else {
        outcome.unmerges.len()
    };
    let removal_suffix = if unmerge_count > 0 {
        format!(" and unmerge {unmerge_count} blocked package(s)")
    } else {
        String::new()
    };
    confirm_action(&format!(
        "{verb} these {} package(s){removal_suffix}",
        outcome.plan.len()
    ))
}

/// Resolve and (unless `--pretend`) merge `raw_atoms` with the global
/// config in `cli`, plus the per-call [`EmergeOpts`]. Factored out of
/// [`run_emerge`] so the crossdev staged-build driver can run each
/// toolchain step through the very same path.
async fn emerge_atoms_inner(
    cli: &cli::Cli,
    raw_atoms: &[String],
    opts: ResolvedEmergeOpts<'_>,
) -> Result<()> {
    let ResolvedEmergeOpts {
        nodeps,
        depgraph_flags: depgraph_flags_override,
        merge_flags: merge_flags_override,
        use_outer_eroot,
        target_only_installed_view,
        extra_use_override,
        update_world,
        is_resume,
        activity: activity_override,
        activity_session,
        extra_aliases,
        extra_path,
        autounmask_widen,
        extra_package_use,
        pending_config,
        bus_attached,
    } = opts;
    let extra_use_override = extra_use_override.as_deref();
    let merge_flags = merge_flags_override.unwrap_or_else(|| cli.merge_flags());
    let merge_flags = &merge_flags;
    let resolved = cli.repo_path();
    let repo_path = camino::Utf8Path::new(&resolved);
    let repo = crate::repo_open::open(repo_path.as_std_path())?;
    let vdb = open_cli_vdb(cli).ok();
    // `-a` takes precedence over `-u`: explicitly asking to be asked beats a
    // silent auto-pick. Neither still hard-errors on ambiguity (a mutating
    // command shouldn't silently guess), but that error now names the
    // installed candidate and suggests `-u` — real emerge just dumps the
    // candidate list with no such hint, regardless of any flag. See
    // docs/design/architecture.md's "Ambiguous names and failed targets" section.
    let mode = if merge_flags.ask {
        query::ResolveMode::Ask
    } else if merge_flags.update {
        query::ResolveMode::PreferInstalled
    } else {
        query::ResolveMode::Error
    };
    // Root model (docs/design/root-topology.md): config from roots.config, installed
    // view = VDB(base) ∪ VDB(target), merge into target. `use_outer_eroot`
    // skips `--target` sysroot substitution for host-side `cross-*` steps.
    // Use `outer_roots()`, not `base_roots()`: the latter is BROOT (host `/`
    // under `--prefix`), not the outer EPREFIX those packages install into.
    let roots = if use_outer_eroot {
        cli.outer_roots()
    } else {
        cli.roots()
    };
    let roots = if target_only_installed_view {
        roots.with_target_only_installed_view()
    } else {
        roots
    };
    // `em setup --local` passes its fresh check; every later merge reads what it recorded.
    let borrowed;
    let extra_path = match roots.eprefix() {
        Some(eprefix) if extra_path.is_empty() => {
            borrowed = crate::setup::borrowed_path(eprefix);
            &borrowed[..]
        }
        _ => extra_path,
    };
    // `Cli::host_roots()` (not `roots`): stays overlay-aware under `--target`
    // substitution, so a `MergeRoot::Host` entry's `-p` display matches its
    // real merge destination even when `roots` has had its own overlay-ness
    // cleared by the sysroot substitution. See `DepgraphOpts::host_merge_root`.
    let host_roots = cli.host_roots();
    // `--target <tuple>` targets `<EROOT>/usr/<tuple>`; fail early with a setup
    // hint if that sysroot has not been laid down by `em crossdev --init-target`
    // (otherwise the profile/make.conf read fails with an opaque ENOENT). Skipped
    // for `use_outer_eroot`: those steps target the outer EROOT on purpose, not
    // the sysroot this check is guarding. Also skipped when a pending profile
    // supplies the not-yet-written config in memory (staged crossdev `-p`/an
    // unconfirmed `-a` on a never-initialized target).
    let profile_pending = pending_config.is_some_and(|p| p.profile.is_some());
    if let Some(tuple) = cli
        .target()
        .filter(|_| !use_outer_eroot && !profile_pending)
    {
        let cfg = roots.config().unwrap_or_else(|| camino::Utf8Path::new("/"));
        if !cfg.join("etc/portage/make.conf").exists() {
            bail!(
                "cross target '{tuple}' is not set up at {cfg}\n  \
                 run: em crossdev --target {tuple} --init-target"
            );
        }
    }
    // Expand @set references (e.g. @system, @world) to concrete atoms before
    // resolution. Sets are read from the config root's profile (@system) and
    // the merge target (@world/@selected, user sets).
    let expanded = expand_sets(raw_atoms, &roots);
    // A set-only request (e.g. `@preserved-rebuild`, `@world` on an
    // up-to-date system) legitimately expanding to nothing is not a typo —
    // unlike a bad literal atom, which always yields at least one
    // `TargetAtom::explicit` entry from `expand_sets` even when invalid (it
    // only ever drops *set* references). Report it the same way real emerge
    // does for an empty selection, rather than falling into the generic
    // "no valid atoms" error below.
    if expanded.is_empty()
        && !raw_atoms.is_empty()
        && raw_atoms.iter().all(|s| portage_repo::is_set_ref(s))
    {
        println!(">>> Nothing to merge; quitting.");
        return Ok(());
    }
    // So bare-name atoms (not just `cat/pkg`) can resolve to an overlay-only
    // package, not just the main repo — see `query::resolve_atom`'s doc.
    let mut set = crate::repo_open::repo_set_from_conf(repo, &roots, cli.repo_flag().is_none());
    // Caller-supplied aliases first so a pretend crossdev plan can inject the
    // target about to be written; on-disk entries with the same name still
    // apply (load_repos skips already-seen CPVs). Prepended here (not inside
    // `depgraph()`) so the same set is shared with `resolve_atom` below and
    // the solver — one build, one repo world for the whole invocation.
    set.prepend_aliases(extra_aliases);
    // Resolved one at a time (not via `resolve_atoms`) so each atom keeps the
    // provenance `expand_sets` gave it; unresolvable ones are warned about and
    // dropped, exactly as `resolve_atoms` does.
    let atoms: Vec<TargetAtom> = expanded
        .iter()
        .filter_map(
            |t| match query::resolve_atom_noted(&set, vdb.as_ref(), mode, &t.atom) {
                Ok(resolved) => {
                    if let Some(note) = &resolved.note
                        && !cli.quiet()
                    {
                        crate::style::einfo_stderr_line!(
                            "{}",
                            note.render(query::Outcome::UsedInstalled)
                        );
                    }
                    Some(TargetAtom {
                        atom: resolved.dep.to_string(),
                        origin: t.origin.clone(),
                    })
                }
                Err(e) => {
                    crate::style::warn_line!("{e}");
                    None
                }
            },
        )
        .collect();
    if atoms.is_empty() {
        // No extra "!!! no valid atoms" line: each atom that failed already
        // printed its own warning above (unresolvable, ambiguous + "-u"
        // hint, ...) — a generic follow-up line adds nothing and reads as a
        // second, unrelated failure. `NoValidAtoms` just drives the exit
        // code; main.rs recognises it and stays quiet.
        return Err(error::NoValidAtoms.into());
    }

    // World selection (real emerge's `_world_atom`): only the genuine
    // top-level invocation (`update_world`), and only the literal,
    // explicitly-named atoms go to `world` — a `@set` ref's *members* never
    // do (they're recorded as the set reference itself, in `world_sets`,
    // via `world_set_refs` below).
    //
    // Computed once, under the *display* gate — real emerge's
    // `check_system_world` suppresses "would be added to world" bolding for
    // `--oneshot` alone, so a `-p` preview still bolds what a real run would
    // record (see `DepgraphOpts::world_additions`). `select_world_atoms`
    // warns on unparsable atoms, so it must not run twice.
    let world_additions: Vec<portage_atom::Dep> = if update_world && !merge_flags.oneshot {
        select_world_atoms(&atoms)
    } else {
        Vec::new()
    };
    // What actually gets written to the world file after a successful merge
    // is narrower still: skipped for the same extra flag set real portage
    // skips the write for, `--pretend` included. `world_set_refs` shares
    // this same narrower gate directly (no display half): a `@set` ref never
    // appears as a plan row of its own, so there is nothing for it to bold.
    let world_atoms: Vec<portage_atom::Dep> =
        if !cli.pretend() && merge_flags.run_mode().installs() && !merge_flags.onlydeps {
            world_additions.clone()
        } else {
            Vec::new()
        };
    let world_set_refs: Vec<String> = if update_world
        && !merge_flags.oneshot
        && !cli.pretend()
        && merge_flags.run_mode().installs()
        && !merge_flags.onlydeps
    {
        select_world_set_refs(&atoms)
    } else {
        Vec::new()
    };
    let format = if merge_flags.json {
        cli::DepgraphFormat::Json
    } else if merge_flags.tree {
        cli::DepgraphFormat::Tree
    } else {
        cli::DepgraphFormat::Pretty
    };
    let depgraph_flags = depgraph_flags_override
        .as_ref()
        .map(|f| (f.deep, f.newuse, f.changed_use, f.resolver))
        .unwrap_or_else(|| {
            let f = cli.depgraph_flags();
            (f.deep, f.newuse, f.changed_use, f.resolver)
        });
    let binpkg_index = binpkg::open_local_index_for_preview(cli, merge_flags).await;
    // Cross-alias targets (`cross-<tuple>/pkg`) only exist under crossdev
    // management, so they opt this resolve into widened candidate supply —
    // the same rescue `em crossdev` gets, available to a manual merge of a
    // cross package too.
    let cross_alias_targets = raw_atoms
        .iter()
        .filter_map(|a| portage_atom::Dep::parse(a).ok())
        .any(|d| d.cpn.category.as_str().starts_with("cross-"));
    let mut outcome = query::depgraph::depgraph(query::depgraph::DepgraphOpts {
        set,
        atoms: &atoms,
        world_additions: &world_additions,
        arch: &cli.arch(),
        format,
        verbose: cli.verbose(),
        empty: merge_flags.emptytree,
        autounmask_write: merge_flags.autounmask_write,
        autounmask_persist: if cli.pretend() {
            query::depgraph::AutounmaskPersist::Never
        } else if merge_flags.ask {
            query::depgraph::AutounmaskPersist::Ask
        } else {
            query::depgraph::AutounmaskPersist::Always
        },
        // `--pretend` pops `--ask` in real portage; matched here by simply
        // never treating it as interactive under `-p` — a `-pa` preview must
        // never prompt.
        ask: merge_flags.ask && !cli.pretend(),
        autosolve_use: merge_flags.autosolve_use,
        cycle_split: merge_flags.cycle_split(),
        autounmask_widen: autounmask_widen || cli.target().is_some() || cross_alias_targets,
        roots: &roots,
        host_merge_root: host_roots.merge_root(),
        onlydeps: merge_flags.onlydeps,
        with_bdeps: merge_flags.install_bdeps(),
        root_deps_rdeps: merge_flags.root_deps,
        deep: depgraph_flags.0,
        update: merge_flags.update,
        newuse: depgraph_flags.1,
        changed_use: depgraph_flags.2,
        resolver: depgraph_flags.3,
        selective: merge_flags.selective(),
        nodeps,
        extra_use_override,
        extra_package_use,
        pending_config,
        binpkg_index: binpkg_index.as_ref(),
        exclude: &merge_flags.exclude,
        // On `-r`, drop packages already finished in a prior attempt so the
        // `-p` preview and the merge plan agree (critical under `--emptytree`,
        // where VDB presence alone is not a completion marker).
        resume_completed: if is_resume {
            maint::resume::completed_keys(roots.merge_root())
        } else {
            std::collections::HashSet::new()
        },
        pending_rebuilds: if is_resume {
            maint::resume::pending_rebuilds(roots.merge_root())
        } else {
            std::collections::HashSet::new()
        },
        complete_graph: merge_flags.repair_broken_installed(),
        // A real run lists the plan only with -v (or --tree, as emerge does; --json is output a
        // caller asked for); the banners (or candy's bars) show the progress. A plan that cannot
        // be merged is shown regardless, ahead of its problems.
        quiet: !(cli.pretend()
            || merge_flags.ask
            || cli.verbose() > 0
            || merge_flags.tree
            || merge_flags.json),
    })
    .await?;

    // Shared by the `-p` preview below and the `-a` confirm prompt further
    // down — same "bind, write, flush" shape `activity/human.rs` uses for
    // every styled stdout write, so ANSI codes still strip cleanly on
    // non-tty output.
    let print_eta = |outcome: &query::depgraph::DepgraphOutcome| {
        let mut out = anstream::stdout();
        let _ = write!(out, "{}", eta_message(&roots, merge_flags, outcome));
        let _ = out.flush();
    };

    // Shown here (before the `ConfigChangesNeeded` bail-out below), not only
    // once the plan is fully clean: the plan preview itself (`Total:`/`Size
    // of downloads:`) is already printed by `depgraph()` above even when USE
    // changes are required, so a `--pretend` run with `--eta` on a plan that
    // needs config changes must still show it — previously it silently never
    // printed in that case, since the old call site was below this
    // early-return.
    if cli.pretend() && merge_flags.eta && !outcome.plan.is_empty() {
        print_eta(&outcome);
    }

    // Non-zero resolver exit: printed plan is not installable (USE/mask/license
    // or a PMS 8.3.2 hard blocker). The block was already printed; quiet exit 1.
    // Checked before `--pretend` so `-p`/`-a` match a real run.
    if outcome.exit_code != 0 {
        return Err(error::ConfigChangesNeeded(outcome.config_needs).into());
    }

    if outcome.plan.is_empty() {
        // Nothing needed building (already installed/up to date), but the
        // explicit atoms are still a real selection — matches real emerge
        // adding an already-satisfied `emerge foo` to world. A resume whose
        // remaining work is empty (everything completed last time) must also
        // clear the saved job so the next `-r` doesn't loop on an empty plan.
        if is_resume && update_world {
            maint::resume::clear(roots.merge_root());
        }
        maint::world::add_atoms(Some(roots.merge_root()), &world_atoms);
        maint::world::add_set_refs(Some(roots.merge_root()), &world_set_refs);
        return Ok(());
    }

    // Pre-flight: fail fast with a clear message if any plan entry's build
    // dependencies won't be present when it builds, rather than mid-build.
    // Run before the `--pretend` return, so `-p`/`-a` surface whether the
    // plan is preflight-clean, same as the merge plan itself under `-p` —
    // a preview could otherwise never reveal a plan that would fail
    // preflight during a real run.
    //
    // Skipped under `--nodeps` regardless of `--pretend`: that flag already
    // means "no dependency expansion or verification" (matching emerge's
    // own `--nodeps`) — the guard-rail would otherwise still block on real
    // BDEPEND that `--nodeps` opted out of (a genuine bootstrap cycle with
    // no valid dependency order that must be seeded out of order somewhere).
    let broot_snapshot = outcome
        .broot_snapshot
        .take()
        .expect("depgraph outcome missing BROOT snapshot");
    let vdb_snapshots = outcome
        .vdb_snapshots
        .take()
        .expect("depgraph outcome missing VDB snapshot cache");
    if !nodeps {
        preflight::check_with_snapshot_and_cache(
            &outcome.plan,
            &roots,
            &broot_snapshot,
            &vdb_snapshots,
            &outcome.provided,
            &outcome.hard_cycle_edges,
        )?;
    }
    drop(broot_snapshot);
    drop(vdb_snapshots);

    if cli.pretend() {
        return Ok(());
    }

    // --prefix/--local relocates distfiles and work trees under the outer
    // prefix (eprefix), not under a --target sysroot — see Roots::relocate_root.
    let relocate = roots.relocate_root();
    let distdir = relocate.map(|p| p.join("var/cache/distfiles"));
    let work_base = ebuild::default_work_base(relocate);

    // Ask about what will actually happen (`-f`/`-F`/`-B` don't install).
    let run_mode = merge_flags.run_mode();
    let verb = match run_mode {
        crate::cli::RunMode::Fetch { .. } => "fetch",
        crate::cli::RunMode::BuildPkgOnly => "build",
        crate::cli::RunMode::Merge => "merge",
    };
    // PMS 8.3.2: strong `!!` must not overlap; weak `!` may overlap until later
    // unmerge. `-f`/`-F`/`-B` never install, so they never unmerge either — the
    // `--ask` prompt below must not promise a removal that skip_unmerge means
    // never actually happens.
    let skip_unmerge = !run_mode.installs();
    if !skip_unmerge {
        crate::merge::check_merge_roots_writable(&outcome.plan, &roots, cli)?;
    }
    if merge_flags.ask {
        if merge_flags.eta {
            print_eta(&outcome);
        }
        if !confirm_merge(verb, &outcome, skip_unmerge)? {
            println!(">>> Quitting.");
            return Ok(());
        }
    }

    // Persist enough to replay this invocation via `-r`/`--resume` if it
    // gets interrupted or fails — only for the genuine top-level user
    // selection (`update_world`, same gate the world-file write below
    // uses), never for an internal staged-build step. Saved *after* the
    // pretend/ask early-returns above, so a declined or previewed run
    // never touches this. See `maint::resume`'s module doc for why this
    // persists the invocation (atoms + flags) rather than a pinned package
    // list the way real portage's own `mtimedb["resume"]` does.
    //
    // `job_id` names the on-disk marker tree for per-package completion
    // (independent files under `em-resume.done/<job_id>/…` — not a locked
    // JSON rewrite on every package).
    let resume_job_id = if update_world {
        Some(maint::resume::save(
            roots.merge_root(),
            maint::resume::ResumeState::new(
                raw_atoms.to_vec(),
                merge_flags.clone(),
                cli::DepgraphFlags {
                    deep: depgraph_flags.0,
                    newuse: depgraph_flags.1,
                    changed_use: depgraph_flags.2,
                    resolver: depgraph_flags.3,
                },
                nodeps,
            ),
            is_resume,
        )?)
    } else {
        None
    };

    // Activity bus: caller-supplied or default live-FS + history under this root.
    let activity =
        activity_override.unwrap_or_else(|| crate::activity::default_cli_bus(roots.merge_root()));
    bus_attached.store(true, std::sync::atomic::Ordering::Relaxed);
    // Terminal banners render from the bus (one verbosity decision point); the
    // `quiet` here is the user's `-q`, NOT the jobs-derived phase-log quiet —
    // `-j>1` keeps banners while still sending build output to build.log.
    let candy = crate::settings::load(cli)
        .await?
        .is_some_and(|s| crate::settings::feature_on(&s, "candy"));
    let builds_log_only =
        crate::activity::attach_terminal(&activity, cli.quiet(), cli.verbose(), candy);
    let activity_args = cli.effective_activity();
    crate::activity::attach_jsonl_outputs(
        &activity,
        activity_args.activity_fd,
        activity_args.activity_jsonl.as_deref(),
    )?;
    if activity_args.emergelog {
        crate::activity::attach_emergelog(&activity, roots.merge_root());
    }
    // Prefer resume job_id so markers and activity share one correlation key.
    let job_id = crate::activity::resolve_job_id(&activity_session, resume_job_id.as_deref());
    // Surface tracing diagnostics (warn/error/info from libraries) onto this
    // session's bus as ActivityEvent::Diagnostic for the duration of the merge.
    crate::activity::set_session(activity.clone(), &job_id);
    let parent_job_id = activity_session.parent_job_id.clone();
    let live_root = roots.merge_root().to_owned();
    let session_started = crate::activity::ActivityEvent::now();
    let mode = match run_mode {
        crate::cli::RunMode::Fetch { .. } => crate::activity::ActivityMode::FetchOnly,
        crate::cli::RunMode::BuildPkgOnly => crate::activity::ActivityMode::BuildpkgOnly,
        crate::cli::RunMode::Merge => crate::activity::ActivityMode::Merge,
    };
    let mut argv: Vec<String> = std::env::args().collect();
    if argv.is_empty() {
        argv.push("em".into());
    }
    let activity_plan: Vec<crate::activity::ActivityPlanPkg> = outcome
        .plan
        .iter()
        .map(|p| crate::activity::ActivityPlanPkg {
            cpn: p.cpv.cpn,
            cpv: std::sync::Arc::new(p.cpv.clone()),
            merge_root: p.merge_root.into(),
        })
        .collect();
    activity.emit(crate::activity::ActivityEvent::SessionStart {
        v: crate::activity::ACTIVITY_EVENT_VERSION,
        job_id: job_id.as_str().into(),
        parent_job_id: parent_job_id.as_deref().map(Into::into),
        pid: std::process::id(),
        started_at: session_started,
        argv,
        merge_root: live_root.as_str().into(),
        host_root: cli.host_roots().merge_root().as_str().into(),
        base_root: cli
            .sysroot_roots()
            .map(|r| r.merge_root().as_str().into())
            .unwrap_or_default(),
        mode,
        plan_total: outcome.plan.len() as u32,
        flags: crate::activity::SessionFlags {
            jobs: merge_flags.jobs,
            emptytree: merge_flags.emptytree,
            update: merge_flags.update,
            deep: depgraph_flags.0,
            keep_going: merge_flags.keep_going,
            fetchonly: matches!(run_mode, crate::cli::RunMode::Fetch { .. }),
            buildpkgonly: merge_flags.buildpkgonly,
        },
        plan: activity_plan,
        blockers: outcome.build_blockers.clone(),
    });

    // Only an unmerge whose owner(s) can't be located in `outcome.plan` at
    // all (should not happen in practice — owners always come from the same
    // solve's `proposed` set that produced `plan`) falls back to the coarse
    // before/after-the-whole-plan batches below; every other unmerge is
    // scheduled inline at its owner's actual position by `run_merge_plan`
    // itself (see `merge::splice_points`/`merge::extend_blockers_with_unmerges`).
    // `-f`/`-B` never install, so they must never unmerge either — same
    // contract `skip_unmerge` already enforces for the orphan-fallback
    // batches below (see this fn's own doc comment).
    let (positioned_unmerges, orphaned_unmerges) = if skip_unmerge {
        (Vec::new(), Vec::new())
    } else {
        crate::merge::partition_positioned_unmerges(&outcome.plan, &outcome.unmerges)
    };

    let plan_result: Result<()> = async {
        if !skip_unmerge {
            unmerge_blocker_victims(
                cli,
                &roots,
                &orphaned_unmerges,
                portage_resolve::conflicts::UnmergeOrder::BeforeBlocker,
                None,
            )
            .await?;
        }
        run_merge_plan(crate::merge::MergePlanRequest {
            plan: &outcome.plan,
            blockers: &outcome.build_blockers,
            unmerges: &positioned_unmerges,
            roots: &roots,
            work_base: &work_base,
            distdir: distdir.as_deref(),
            merge_flags,
            globals: cli,
            extra_path,
            resume_job: resume_job_id.as_deref().map(|id| crate::merge::ResumeJob {
                root: roots.merge_root(),
                job_id: id,
            }),
            activity: Some(crate::merge::ActivityTrack {
                bus: activity.clone(),
                job_id: job_id.clone(),
                parent_job_id: parent_job_id.clone(),
                live_root: live_root.clone(),
                builds_log_only,
            }),
        })
        .await
    }
    .await;

    // Runs regardless of `plan_result`: a weak blocker's victim is safe to
    // remove once its specific triggering owner(s) actually merged, not
    // once the *whole* run's Result is Ok — an unrelated later package
    // failing must not silently, permanently drop a pending unmerge whose
    // real trigger already succeeded. Checked against `DurationStore`
    // (what actually completed this job_id), not `plan_result`.
    let after_unmerge_result = if skip_unmerge || !needs_after_blocker_history(&orphaned_unmerges) {
        Ok(())
    } else {
        let done = crate::activity::DurationStore::load(roots.merge_root()).successful_set(&job_id);
        unmerge_blocker_victims(
            cli,
            &roots,
            &orphaned_unmerges,
            portage_resolve::conflicts::UnmergeOrder::AfterBlocker,
            Some(&done),
        )
        .await
    };
    let merge_result = plan_result.and(after_unmerge_result);

    let ok = merge_result.is_ok();
    // SessionEnd counters: best-effort zeros here; merge loop emits per-pkg.
    // Live projection/disk already tracked completed/failed via PkgEnd.
    activity.emit(crate::activity::ActivityEvent::SessionEnd {
        v: crate::activity::ACTIVITY_EVENT_VERSION,
        job_id: job_id.into(),
        parent_job_id: parent_job_id.map(Into::into),
        at: crate::activity::ActivityEvent::now(),
        ok,
        completed: 0,
        failed: 0,
        seconds: crate::activity::ActivityEvent::now() - session_started,
    });
    // Stop mirroring tracing diagnostics onto this (now-ending) session.
    crate::activity::clear_session();

    merge_result?;

    if update_world {
        maint::resume::clear(roots.merge_root());
    }
    maint::world::add_atoms(Some(roots.merge_root()), &world_atoms);
    maint::world::add_set_refs(Some(roots.merge_root()), &world_set_refs);
    Ok(())
}

/// Run `Applet::Emerge` (real emerge workalike), including the bare `em <atoms>`
/// path after the emerge retry.
pub(crate) async fn run_emerge(cli: &cli::Cli) -> Result<()> {
    let mode = cli.mode();
    let atoms = cli.atoms();
    match mode.action() {
        cli::EmergeAction::Resume => return resume_atoms(cli).await,
        cli::EmergeAction::Unmerge => return unmerge_atoms(cli, &atoms).await,
        cli::EmergeAction::Depclean => {
            let merge_flags = cli.merge_flags();
            return crate::depclean::run_with_targets(cli, &atoms, &merge_flags).await;
        }
        cli::EmergeAction::Prune => return prune_atoms(cli, &atoms).await,
        cli::EmergeAction::Deselect => return deselect_atoms(cli, &atoms),
        cli::EmergeAction::Search { descriptions } => {
            return search_emerge_style(cli, &mode, &atoms, descriptions).await;
        }
        cli::EmergeAction::Merge => {}
    }
    if atoms.is_empty() {
        crate::style::error_line!("no atoms or applet specified. Use --help for usage.");
        std::process::exit(1);
    }
    emerge_atoms(
        cli,
        &atoms,
        EmergeOpts {
            use_override: &[],
            nodeps: mode.nodeps,
            depgraph_flags: None,
            merge_flags: None,
            use_outer_eroot: false,
            target_only_installed_view: false,
            update_world: true,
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

/// `-s`/`-S`: the arguments are search patterns, not atoms.
async fn search_emerge_style(
    cli: &cli::Cli,
    mode: &cli::EmergeModeArgs,
    patterns: &[String],
    descriptions: bool,
) -> Result<()> {
    let index = mode.search_index != Some(cli::YesNo::N);
    let defaults = crate::search_key::KeyOptions::default();
    let similarity = mode.search_similarity.unwrap_or(defaults.similarity);
    if !(0.0..=100.0).contains(&similarity) {
        bail!("invalid --search-similarity parameter (not between 0 and 100): '{similarity}'");
    }
    let key = crate::search_key::KeyOptions {
        fuzzy: mode.fuzzy_search != Some(cli::YesNo::N),
        similarity,
        regex_auto: mode.regex_search_auto != Some(cli::YesNo::N),
    };
    let policy = search_policy(cli).await;
    let roots = cli.roots();
    let env = search::SearchEnv {
        policy: policy.as_ref(),
        verbose: cli.verbose() > 0,
        config_root: roots.config(),
    };
    search::run_emerge_style(
        &cli.search_repos(),
        patterns,
        descriptions,
        index,
        key,
        &env,
    )
    .await
}

/// `-r`/`--resume`: replay the last saved merge (`maint::resume`)
///
/// Atoms are not accepted alongside this flag — the package list comes from the saved
/// state, matching real emerge (`--resume`'s favorites/mergelist come only from `mtimedb`,
/// never the command line).
///
/// Flag overlay is [`maint::resume::merge_resume_flags`] (not the
/// subcommand-vs-global OR helper): job-shape flags start from the saved
/// job and the current CLI can only *add* bools (e.g. `-r --keep-going`);
/// ephemeral UI (`-a`/`--tree`/`--json`) comes only from this invocation;
/// `-X` unions into the saved exclude list. See that function's doc for
/// why a bool flag cannot express "turn a saved flag off" on `-r`.
async fn resume_atoms(cli: &cli::Cli) -> Result<()> {
    if !cli.atoms().is_empty() {
        bail!("-r/--resume replays the last saved merge; atoms are not accepted together with it");
    }

    let roots = cli.roots();
    let Some(state) = maint::resume::take_for_resume(roots.merge_root())? else {
        bail!("-r/--resume: nothing to resume");
    };

    let overlayed = cli.merge_flags();
    let merge_flags = maint::resume::merge_resume_flags(&state.merge_flags, &overlayed);
    let overlayed_depgraph = cli.depgraph_flags();
    let depgraph_flags =
        crate::crossdev::merge_depgraph_flags_fields(&state.depgraph_flags, &overlayed_depgraph);
    let nodeps = state.nodeps || cli.mode().nodeps;

    emerge_atoms(
        cli,
        &state.atoms,
        EmergeOpts {
            use_override: &[],
            nodeps,
            depgraph_flags: Some(depgraph_flags),
            merge_flags: Some(merge_flags),
            use_outer_eroot: false,
            target_only_installed_view: false,
            update_world: true,
            is_resume: true,
            activity: None,
            activity_session: crate::activity::ActivitySessionOpts {
                job_id: Some(state.job_id.clone()).filter(|s| !s.is_empty()),
                parent_job_id: None,
            },
            extra_aliases: &[],
            extra_path: &[],
            autounmask_widen: false,
            extra_package_use: &[],
            pending_config: None,
        },
    )
    .await
}

/// Match `atoms` against `vdb`, deduping by Cpv identity (the same installed
/// package can match two atoms given on the command line, e.g. "foo" and
/// "cat/foo" — Hash + Eq already, preserving natural match order instead of
/// scrambling it with a sort+dedup by Display). `label` prefixes the "no
/// atom matched anything" error (e.g. "-C/--unmerge", "-P/--prune").
///
/// Shared by both: their match set differs downstream (`-C` keeps every
/// match, `-P` drops each Cpn's highest), but "find installed packages for
/// these atoms, report unmatched ones, bail if nothing matched" is identical.
fn match_installed_atoms(
    vdb: &portage_vdb::Vdb,
    atoms: &[String],
    label: &str,
) -> Result<Vec<portage_vdb::InstalledPackage>> {
    if atoms.is_empty() {
        bail!("{label} needs at least one atom");
    }

    let mut seen = std::collections::HashSet::new();
    let mut matched: Vec<portage_vdb::InstalledPackage> = Vec::new();
    let mut unmatched: Vec<&str> = Vec::new();
    for raw in atoms {
        let pkgs = crate::vdb::find_packages(vdb, raw);
        if pkgs.is_empty() {
            crate::style::warn_line!("no installed package matches '{raw}'");
            unmatched.push(raw.as_str());
            continue;
        }
        for pkg in pkgs {
            if seen.insert(pkg.cpv().clone()) {
                matched.push(pkg);
            }
        }
    }

    if matched.is_empty() {
        bail!(
            "{label}: no installed package matched ({})",
            unmatched.join(", ")
        );
    }
    Ok(matched)
}

/// `-C`/`--unmerge`: remove the installed packages matching `atoms`
/// directly, without any dependency graph at all — matches real emerge's
/// `-C` semantics (a dangerous removal with zero dependency checking;
/// `depclean` is the safe alternative). Every installed slot/version
/// matching any given atom is removed; there is no plan to preview beyond
/// the match list, so `--pretend` prints it and `--ask` confirms against it.
async fn unmerge_atoms(cli: &cli::Cli, atoms: &[String]) -> Result<()> {
    let vdb = open_cli_vdb(cli)?;
    let matched = match_installed_atoms(&vdb, atoms, "-C/--unmerge")?;
    remove_matched_packages(cli, vdb, matched, "unmerge", "unmerged").await
}

/// `-P`/`--prune`: like `-C`, except each matched package's *highest*
/// installed version is always kept — only the older versions among the
/// matched set are removal candidates. No dependency graph at all, same
/// caveat as `-C` (real emerge recommends `--depclean` for a
/// dependency-aware clean instead). Requires at least one atom, same as
/// `-C` — there is no "prune everything" bare form.
async fn prune_atoms(cli: &cli::Cli, atoms: &[String]) -> Result<()> {
    let vdb = open_cli_vdb(cli)?;
    let candidates = match_installed_atoms(&vdb, atoms, "-P/--prune")?;
    let matched = drop_highest_version_per_cpn(candidates);

    if matched.is_empty() {
        println!(">>> Nothing to prune (only one installed version per matched package).");
        return Ok(());
    }

    remove_matched_packages(cli, vdb, matched, "prune", "pruned").await
}

/// From `candidates` (already matched installed packages, possibly several
/// versions per `Cpn`), drop each `Cpn`'s single highest version — real
/// emerge's `--prune` rule ("removes all but the highest installed version
/// of a package"). Relative order of the survivors is otherwise unchanged.
fn drop_highest_version_per_cpn(
    candidates: Vec<portage_vdb::InstalledPackage>,
) -> Vec<portage_vdb::InstalledPackage> {
    let mut highest: std::collections::HashMap<portage_atom::Cpn, portage_atom::Cpv> =
        std::collections::HashMap::new();
    for pkg in &candidates {
        highest
            .entry(pkg.cpv().cpn)
            .and_modify(|best| {
                if pkg.cpv() > best {
                    *best = pkg.cpv().clone();
                }
            })
            .or_insert_with(|| pkg.cpv().clone());
    }
    candidates
        .into_iter()
        .filter(|pkg| highest.get(&pkg.cpv().cpn) != Some(pkg.cpv()))
        .collect()
}

/// Real emerge's world-atom selection (`_world_atom`): only the literal,
/// explicitly-named atoms make it onto the world set, never `@set`
/// expansions. Takes the already-*resolved* `atoms` — disambiguated via
/// `query::resolve_atom` upstream.
fn select_world_atoms(atoms: &[TargetAtom]) -> Vec<portage_atom::Dep> {
    atoms
        .iter()
        .filter(|t| t.origin == TargetOrigin::Explicit)
        .filter_map(|t| match portage_atom::Dep::parse(&t.atom) {
            Ok(d) => Some(d),
            Err(e) => {
                crate::style::warn_line!("skipping invalid world atom '{}': {e}", t.atom);
                None
            }
        })
        .collect()
}

/// The other half of real emerge's world selection: a `@name` set typed
/// directly on the command line, when `name` is a `world-candidate` set
/// (real portage's `usersets` only). Recorded as the literal `@name`
/// reference, never its expanded members — those are exactly what
/// `select_world_atoms` above excludes. Deduplicated: several members of
/// the same set all carry the same `Set(name)` origin.
fn select_world_set_refs(atoms: &[TargetAtom]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    atoms
        .iter()
        .filter_map(|t| match &t.origin {
            TargetOrigin::Set(name) if portage_repo::is_world_candidate(name) => Some(name.clone()),
            _ => None,
        })
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

/// `-W`/`--deselect`: remove `atoms` (or `@set` names) from the world file
/// only — no removal, no dependency graph, no VDB access at all beyond the
/// world file itself. Matches real emerge's own `--deselect` action.
fn deselect_atoms(cli: &cli::Cli, atoms: &[String]) -> Result<()> {
    if atoms.is_empty() {
        bail!("-W/--deselect needs at least one atom or @set");
    }
    let roots = cli.roots();
    let removed = maint::world::remove_atoms(Some(roots.merge_root()), atoms)?;
    println!(
        ">>> Removed {removed} entr{} from the world file",
        if removed == 1 { "y" } else { "ies" }
    );
    Ok(())
}

/// Shared removal core for `-C`/`--unmerge` and `-P`/`--prune`: given an
/// already-computed, non-empty set of installed packages to remove, run the
/// identical preview / `--pretend` / `--ask` / preserve-libs / removal /
/// env-update sequence. `verb`/`past` name the action in user-facing
/// output — the only thing that differs between the two callers. Both end
/// in "e" ("unmerge"/"prune"), so the gerund is derived, not passed.
async fn remove_matched_packages(
    cli: &cli::Cli,
    vdb: portage_vdb::Vdb,
    matched: Vec<portage_vdb::InstalledPackage>,
    verb: &str,
    past: &str,
) -> Result<()> {
    let stem = verb.strip_suffix('e').unwrap_or(verb);
    let gerund = format!("{stem}ing");
    // Every cpv this invocation is committed to removing — not just the one
    // being processed at a time — so a multi-atom `em -C a b` where `a`
    // needs a lib only `b` provides doesn't falsely think `b` still
    // provides it. See `preserve_libs::find_libs_to_preserve`'s doc.
    let exclude: std::collections::HashSet<portage_atom::Cpv> =
        matched.iter().map(|p| p.cpv().clone()).collect();

    println!("\n>>> These are the packages that would be {past}:\n");
    for pkg in &matched {
        println!(" {pkg}");
    }
    println!();

    run_unmerge_batch(cli, &cli.roots(), &vdb, &matched, &exclude, verb, &gerund).await
}

/// The removal core shared by `-C`/`-P` ([`remove_matched_packages`]) and
/// `-c`/`--depclean` (`depclean::run_with_targets`): `--pretend` preview,
/// `--ask`, the profile-env'd shell, the one-graph-per-batch preserve-libs
/// registry, the per-package removal loop, and the final `env-update`.
/// `verb`/`gerund` name the action in user-facing output — `gerund` verbatim
/// in the per-package progress line, lower-cased in the no-profile warning.
///
/// `roots` is where the packages are installed: `cli.roots()` for an ordinary removal, the
/// outer root for a cross target's host-side packages. BDEPEND-class tooling stays on
/// `cli.host_roots()`.
pub(crate) async fn run_unmerge_batch(
    cli: &cli::Cli,
    roots: &portage_resolve::Roots,
    vdb: &portage_vdb::Vdb,
    packages: &[portage_vdb::InstalledPackage],
    exclude: &std::collections::HashSet<portage_atom::Cpv>,
    verb: &str,
    gerund: &str,
) -> Result<()> {
    // Before the `--pretend` return: `-p` previews preserve-libs findings under it too.
    let root = roots.merge_root().to_owned();

    if cli.pretend() {
        // Preview what preserve-libs would keep, without registering or
        // touching disk (read-only load, no store). One shared graph for
        // the whole batch — see `preserve_libs::build_link_graph`'s doc.
        let registry = preserve_libs::PreservedLibsRegistry::load(&root);
        let graph = preserve_libs::build_link_graph(vdb, exclude, &registry, &root);
        for pkg in packages {
            if let Ok(old_contents) = pkg.contents() {
                let preserved = preserve_libs::find_libs_to_preserve(&graph, pkg, &old_contents);
                preserve_libs::report_preserved(pkg.cpv(), &preserved, vdb);
            }
        }
        return Ok(());
    }

    if cli.merge_flags().ask
        && !confirm_action(&format!("{verb} these {} package(s)", packages.len()))?
    {
        println!(">>> Quitting.");
        return Ok(());
    }
    let result = execute_unmerge_batch(cli, roots, vdb, packages, exclude, verb, gerund).await;
    if cli.mode().clean_world() {
        match maint::world::forget_removed(roots.merge_root(), vdb, packages) {
            Ok(0) => {}
            Ok(n) => tracing::info!("removed {n} entries from the world file"),
            Err(e) => crate::style::warn_line!("{verb}: could not update the world file: {e:#}"),
        }
    }
    result
}

/// A shell with the profile and settings loaded, for phases of installed packages.
pub(crate) async fn installed_phase_shell(
    cli: &cli::Cli,
    roots: &portage_resolve::Roots,
    doing: &str,
) -> Result<portage_repo::EbuildShell> {
    let broot = cli.host_roots();
    let repo = crate::crossdev::main_repo(cli)?;
    let mut shell = repo.shell().await.context("creating shell")?;
    let ld_library_path =
        ebuild::build_ld_library_path(roots.build_eprefix(), roots.build_sysroot());
    shell.set_build_roots(
        roots.config(),
        roots.build_sysroot(),
        roots.build_eprefix(),
        Some(broot.merge_root()),
        ld_library_path.as_deref(),
    );
    shell.set_terminal(crate::style::terminal_config());
    if !ebuild::apply_profile_env(&mut shell, roots.config(), roots.config_overlay()).await? {
        crate::style::warn_line!(
            "no usable profile at {}/etc/portage/make.profile — {} without profile defaults",
            roots.config().unwrap_or(Utf8Path::new("/")),
            doing.to_lowercase()
        );
    }
    let settings = crate::settings::load_at(cli, roots).await?;
    if let Some(settings) = &settings {
        crate::settings::seed_build_shell(&mut shell, settings).await?;
    }
    crate::settings::export_provided_features(&mut shell, settings.as_deref()).await?;
    // Each removal restores this, so one package's functions do not run for the next.
    shell.save_profile_session();

    Ok(shell)
}

/// Disk-mutating half of [`run_unmerge_batch`]: profile-env'd shell, one
/// preserve-libs graph for the batch, per-package removal, `env-update`.
///
/// No `--pretend`/`--ask` — callers that already confirmed (blocker unmerge
/// during a real merge) use this directly.
pub(crate) async fn execute_unmerge_batch(
    cli: &cli::Cli,
    roots: &portage_resolve::Roots,
    vdb: &portage_vdb::Vdb,
    packages: &[portage_vdb::InstalledPackage],
    exclude: &std::collections::HashSet<portage_atom::Cpv>,
    verb: &str,
    gerund: &str,
) -> Result<()> {
    let root = roots.merge_root().to_owned();
    // Scratch trees for pkg_prerm/postrm land where builds would
    // (`emerge_atoms_inner`'s relocation rule).
    let work_base = ebuild::default_work_base(roots.relocate_root());
    let mut shell = installed_phase_shell(cli, roots, gerund).await?;

    // One shared graph + registry for the whole batch, not rebuilt per
    // package — see `preserve_libs::build_link_graph`'s doc.
    let mut registry = preserve_libs::PreservedLibsRegistry::load(&root);
    let graph = preserve_libs::build_link_graph(vdb, exclude, &registry, &root);

    let mut failures = 0usize;
    for pkg in packages {
        // Removal is the destructive half of `em`, and `will_build` arms the
        // interrupt handler for `-C`/`--depclean` too — without this check the
        // handler announces "starting no new ones" while this loop keeps
        // deleting packages at full speed.
        if crate::interrupt::requested() {
            crate::style::warn_line!("interrupted — stopping before {pkg}");
            break;
        }
        println!(">>> {gerund} {pkg}...");
        if let Err(e) = ebuild::unmerge_standalone(
            &mut shell,
            pkg,
            &work_base,
            &root,
            vdb,
            &graph,
            &mut registry,
        )
        .await
        {
            crate::style::error_line!("failed to {verb} {pkg}: {e:#}");
            failures += 1;
            continue;
        }
        println!(">>> {verb} success: {pkg}");
    }
    registry.reclaim(vdb, &root);
    registry.store();

    // `pkg_prerm`/`pkg_postrm` queue their messages in this process (there is
    // no worker seam on a removal), so this is what prints them.
    crate::elog::finalize_echo();

    // Refresh ld.so.cache / profile.env after removals — same as merge does
    // after each package, so libraries just deleted don't linger in the
    // dynamic linker cache until the next unrelated install.
    if let Err(e) = maint::env::env_update(&root) {
        crate::style::warn_line!("env-update after {verb} failed: {e:#}");
    }

    if failures > 0 {
        bail!(
            "{failures} of {} package(s) failed to {verb}",
            packages.len()
        );
    }
    Ok(())
}

fn needs_after_blocker_history(unmerges: &[portage_resolve::conflicts::PlannedUnmerge]) -> bool {
    unmerges
        .iter()
        .any(|u| u.order == portage_resolve::conflicts::UnmergeOrder::AfterBlocker)
}

/// PMS 8.3.2 auto-unmerge of classified WouldUnmerge victims at `order`
///
/// Already-gone packages (resume, a prior run) are skipped. Empty at this
/// order is a no-op — no VDB open.
///
/// `done`, when given, additionally requires every owner that triggered a
/// victim's removal to appear in it (cpvs that finished successfully this
/// run) — used for `AfterBlocker` so an unrelated later package failing
/// doesn't drop a pending unmerge whose real trigger already succeeded.
/// `None` for `BeforeBlocker`, which runs before anything in the plan has
/// merged, so there's nothing yet to check.
async fn unmerge_blocker_victims(
    cli: &cli::Cli,
    roots: &portage_resolve::Roots,
    unmerges: &[portage_resolve::conflicts::PlannedUnmerge],
    order: portage_resolve::conflicts::UnmergeOrder,
    done: Option<&std::collections::HashSet<portage_atom::Cpv>>,
) -> Result<()> {
    let cpvs: Vec<&portage_atom::Cpv> = unmerges
        .iter()
        .filter(|u| u.order == order)
        .filter(|u| match done {
            Some(done) => u.owners.iter().all(|o| done.contains(o)),
            None => true,
        })
        .map(|u| &u.cpv)
        .collect();
    if cpvs.is_empty() {
        return Ok(());
    }
    let vdb = crate::vdb::open_roots_vdb(cli, roots)?;
    let packages = packages_for_unmerge(&vdb, &cpvs);
    if packages.is_empty() {
        return Ok(());
    }
    let exclude: std::collections::HashSet<portage_atom::Cpv> =
        packages.iter().map(|p| p.cpv().clone()).collect();
    execute_unmerge_batch(
        cli,
        roots,
        &vdb,
        &packages,
        &exclude,
        "unmerge",
        "Unmerging",
    )
    .await
}

/// Unmerge one blocker victim at its computed position in the merge order
/// (see `merge::splice_points`/`merge::extend_blockers_with_unmerges`) —
/// called from inside `run_merge_plan`'s own sequential/parallel loops,
/// interleaved with the packages that trigger it, rather than batched
/// before/after the whole run. Already-gone is a silent no-op (resume-safe),
/// same as [`unmerge_blocker_victims`].
pub(crate) async fn unmerge_blocker_victim(
    cli: &cli::Cli,
    roots: &portage_resolve::Roots,
    cpv: &portage_atom::Cpv,
) -> Result<()> {
    let vdb = crate::vdb::open_roots_vdb(cli, roots)?;
    let packages = packages_for_unmerge(&vdb, std::slice::from_ref(&cpv));
    if packages.is_empty() {
        return Ok(());
    }
    let exclude: std::collections::HashSet<portage_atom::Cpv> =
        packages.iter().map(|p| p.cpv().clone()).collect();
    execute_unmerge_batch(
        cli,
        roots,
        &vdb,
        &packages,
        &exclude,
        "unmerge",
        "Unmerging",
    )
    .await
}

/// Resolve classified unmerge CPVs against the VDB. Missing entries are
/// skipped (already gone), not an error.
fn packages_for_unmerge(
    vdb: &portage_vdb::Vdb,
    cpvs: &[&portage_atom::Cpv],
) -> Vec<portage_vdb::InstalledPackage> {
    let mut packages = Vec::new();
    for cpv in cpvs {
        let pf = format!("{}-{}", cpv.cpn.package, cpv.version);
        match vdb
            .category(cpv.cpn.category.as_str())
            .and_then(|c| c.package(&pf))
        {
            Some(pkg) => packages.push(pkg),
            None => {
                tracing::info!("blocker unmerge skipped, not installed: {cpv}");
            }
        }
    }
    packages
}

/// The keyword, mask and USE policy of the configured profile, which `-s` shows versions and
/// sizes by; `None` when the profile does not resolve
async fn search_policy(cli: &cli::Cli) -> Option<portage_resolve::repo::ResolvedPolicy> {
    let repo = crate::crossdev::main_repo(cli).ok()?;
    let roots = cli.roots();
    let env = portage_resolve::use_env::build_use_env(
        &repo,
        roots.config(),
        roots.config_overlay(),
        None,
        None,
    )
    .await
    .map_err(|e| tracing::debug!("search shows versions by keywords alone: {e:#}"))
    .ok()?;
    Some(portage_resolve::repo::ResolvedPolicy::from_use_env(env, &cli.arch()).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_failure_is_classified_through_a_step_context() {
        use crate::activity::PlanFailure;
        let wrapped = |e: anyhow::Error| e.context("crossdev --setup step 3 (gcc)");
        let cases = [
            (
                anyhow::Error::from(error::ResolveFailed("x".into())),
                PlanFailure::Unresolvable,
            ),
            (
                error::UnsatisfiableTarget("x".into()).into(),
                PlanFailure::UnsatisfiableTarget,
            ),
            (
                error::ConfigChangesNeeded(Default::default()).into(),
                PlanFailure::ConfigChangesNeeded,
            ),
            (error::NoValidAtoms.into(), PlanFailure::NoValidAtoms),
            (
                anyhow::anyhow!("cannot resolve make.profile"),
                PlanFailure::Other,
            ),
        ];
        for (e, reason) in cases {
            assert_eq!(plan_failure(&wrapped(e)), reason);
        }
    }

    fn write_pkg(vdb_root: &std::path::Path, cat: &str, pf: &str) {
        let dir = vdb_root.join(cat).join(pf);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SLOT"), "0").unwrap();
        std::fs::write(dir.join("EAPI"), "8").unwrap();
    }

    fn open_vdb(dir: &std::path::Path) -> portage_vdb::Vdb {
        let root = camino::Utf8PathBuf::try_from(dir.to_owned()).unwrap();
        portage_vdb::Vdb::open(root.join("var/db/pkg")).unwrap()
    }

    // Same skip-if-absent precedent as `elfscan.rs`'s own tests: a real
    // system `.so`, so `@preserved-rebuild` wiring can be exercised without
    // hand-synthesizing an ELF file.
    fn real_system_lib() -> Option<(camino::Utf8PathBuf, crate::elfscan::ElfInfo)> {
        for candidate in ["/usr/lib64/libz.so.1", "/lib64/libz.so.1"] {
            let path = camino::Utf8PathBuf::from(candidate);
            if let Some(info) = crate::elfscan::scan_file(path.as_std_path())
                && info.soname.is_some()
            {
                return Some((path, info));
            }
        }
        None
    }

    #[test]
    fn expand_sets_resolves_preserved_rebuild_via_the_vdb() {
        let Some((lib_path, info)) = real_system_lib() else {
            return;
        };
        let soname = info.soname.unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let eroot = camino::Utf8PathBuf::try_from(tmp.path().to_owned()).unwrap();
        let vdb_root = eroot.join("var/db/pkg");
        let pkg_dir = vdb_root.join("app-misc").join("consumer-1.0");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::write(pkg_dir.join("SLOT"), "0").unwrap();
        std::fs::write(pkg_dir.join("CONTENTS"), "obj /usr/bin/consumer bbbb 0\n").unwrap();
        std::fs::write(
            pkg_dir.join("NEEDED.ELF.2"),
            format!("X86_64;/usr/bin/consumer;;;{soname};{}\n", info.category),
        )
        .unwrap();

        // Registry paths resolve against `eroot` in production (real root ==
        // real VDB root); copy the real lib into the tempdir at the same
        // relative location so that join still finds a real, parseable ELF.
        let staged_lib = eroot.join(lib_path.as_str().trim_start_matches('/'));
        std::fs::create_dir_all(staged_lib.parent().unwrap()).unwrap();
        std::fs::copy(lib_path.as_std_path(), staged_lib.as_std_path()).unwrap();

        let mut reg = preserve_libs::PreservedLibsRegistry::load(&eroot);
        reg.register(
            &portage_atom::Cpv::parse("sys-libs/libfoo-1.0").unwrap(),
            "0",
            1,
            vec![lib_path],
        );
        reg.store();

        let expanded = expand_sets(
            &["@preserved-rebuild".to_string()],
            &portage_resolve::Roots::for_test(eroot.as_str()),
        );
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0].atom, "app-misc/consumer:0");
        assert_eq!(
            expanded[0].origin,
            TargetOrigin::Set("preserved-rebuild".to_string())
        );
    }

    #[test]
    fn expand_sets_preserved_rebuild_is_empty_with_no_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let eroot = camino::Utf8PathBuf::try_from(tmp.path().to_owned()).unwrap();
        std::fs::create_dir_all(eroot.join("var/db/pkg")).unwrap();

        let expanded = expand_sets(
            &["@preserved-rebuild".to_string()],
            &portage_resolve::Roots::for_test(eroot.as_str()),
        );
        assert!(expanded.is_empty());
    }

    #[test]
    fn drop_highest_version_per_cpn_keeps_only_the_newest() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_pkg(&vdb_root, "app-misc", "foo-1.0");
        write_pkg(&vdb_root, "app-misc", "foo-2.0");
        write_pkg(&vdb_root, "app-misc", "foo-1.5");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<_> = vdb.packages().into_iter().collect();

        let removable = drop_highest_version_per_cpn(installed);

        let versions: Vec<String> = removable.iter().map(|p| p.cpv().to_string()).collect();
        assert_eq!(versions.len(), 2);
        assert!(versions.contains(&"app-misc/foo-1.0".to_string()));
        assert!(versions.contains(&"app-misc/foo-1.5".to_string()));
        assert!(!versions.contains(&"app-misc/foo-2.0".to_string()));
    }

    #[test]
    fn drop_highest_version_per_cpn_is_a_noop_with_a_single_version() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_pkg(&vdb_root, "app-misc", "foo-1.0");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<_> = vdb.packages().into_iter().collect();

        assert!(drop_highest_version_per_cpn(installed).is_empty());
    }

    #[test]
    fn drop_highest_version_per_cpn_treats_each_cpn_independently() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_pkg(&vdb_root, "app-misc", "foo-1.0");
        write_pkg(&vdb_root, "app-misc", "foo-2.0");
        write_pkg(&vdb_root, "app-misc", "bar-1.0");

        let vdb = open_vdb(tmp.path());
        let installed: Vec<_> = vdb.packages().into_iter().collect();

        let removable = drop_highest_version_per_cpn(installed);

        let versions: Vec<String> = removable.iter().map(|p| p.cpv().to_string()).collect();
        assert_eq!(versions, vec!["app-misc/foo-1.0".to_string()]);
    }

    #[test]
    fn select_world_atoms_accepts_an_already_resolved_bare_name() {
        // Regression test for the 2026-08-04 bug: `atoms` here holds the
        // *resolved* form (what `query::resolve_atom` turned bare "gcc"
        // into), not the raw command-line string — selection must use that,
        // not re-parse "gcc" on its own and reject it as an invalid cpn.
        let atoms = vec![TargetAtom::explicit("sys-devel/gcc")];
        let world = select_world_atoms(&atoms);
        assert_eq!(world.len(), 1);
        assert_eq!(world[0].to_string(), "sys-devel/gcc");
    }

    #[test]
    fn select_world_atoms_drops_set_expansions() {
        let atoms = vec![TargetAtom {
            atom: "sys-devel/gcc".to_string(),
            origin: TargetOrigin::Set("world".to_string()),
        }];
        assert!(select_world_atoms(&atoms).is_empty());
    }

    #[test]
    fn select_world_set_refs_keeps_a_world_candidate_set_once() {
        let atoms = vec![
            TargetAtom {
                atom: "app-misc/foo".to_string(),
                origin: TargetOrigin::Set("myset".to_string()),
            },
            TargetAtom {
                atom: "app-misc/bar".to_string(),
                origin: TargetOrigin::Set("myset".to_string()),
            },
        ];
        assert_eq!(select_world_set_refs(&atoms), vec!["myset".to_string()]);
    }

    #[test]
    fn select_world_set_refs_drops_non_candidate_builtins_and_explicit_atoms() {
        let atoms = vec![
            TargetAtom::explicit("sys-devel/gcc"),
            TargetAtom {
                atom: "app-misc/foo".to_string(),
                origin: TargetOrigin::Set("world".to_string()),
            },
            TargetAtom {
                atom: "app-misc/bar".to_string(),
                origin: TargetOrigin::Set("system".to_string()),
            },
        ];
        assert!(select_world_set_refs(&atoms).is_empty());
    }

    #[test]
    fn match_installed_atoms_bails_on_empty_input() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("var/db/pkg")).unwrap();
        let vdb = open_vdb(tmp.path());
        assert!(match_installed_atoms(&vdb, &[], "-P/--prune").is_err());
    }

    #[test]
    fn match_installed_atoms_bails_when_nothing_matches() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("var/db/pkg")).unwrap();
        let vdb = open_vdb(tmp.path());
        let err =
            match_installed_atoms(&vdb, &["app-misc/foo".to_string()], "-P/--prune").unwrap_err();
        assert!(err.to_string().contains("-P/--prune"));
    }

    #[test]
    fn history_is_needed_only_for_orphaned_after_blocker_unmerges() {
        let cpv = portage_atom::Cpv::parse("sys-apps/victim-1.0").unwrap();
        let before = portage_resolve::conflicts::PlannedUnmerge {
            cpv: cpv.clone(),
            order: portage_resolve::conflicts::UnmergeOrder::BeforeBlocker,
            owners: vec![],
        };
        let after = portage_resolve::conflicts::PlannedUnmerge {
            cpv: cpv.clone(),
            order: portage_resolve::conflicts::UnmergeOrder::AfterBlocker,
            owners: vec![],
        };

        assert!(!needs_after_blocker_history(&[]));
        assert!(!needs_after_blocker_history(std::slice::from_ref(&before)));
        assert!(needs_after_blocker_history(&[before, after]));
    }

    #[test]
    fn packages_for_unmerge_finds_installed_and_skips_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let vdb_root = tmp.path().join("var/db/pkg");
        write_pkg(&vdb_root, "net-dns", "openresolv-3.17.4");
        let vdb = open_vdb(tmp.path());
        let present = portage_atom::Cpv::parse("net-dns/openresolv-3.17.4").unwrap();
        let missing = portage_atom::Cpv::parse("sys-apps/systemd-260.2").unwrap();
        let pkgs = packages_for_unmerge(&vdb, &[&present, &missing]);
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].cpv(), &present);
    }

    // The lookup a host-side `-T` step's victims get: the outer root's VDB, not the sysroot's.
    // Covers `open_roots_vdb`, not the unmerge call sites, which run package phases.
    #[test]
    fn open_roots_vdb_reads_the_given_roots_not_the_sysroot() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let cli = crate::cli::parse_cli(&[
            "em",
            "crossdev",
            "--prefix",
            prefix.as_str(),
            "--target",
            "riscv64-unknown-linux-gnu",
            "--show-target-cfg",
        ]);
        let outer = cli.outer_roots();
        assert_ne!(outer.merge_root(), cli.roots().merge_root());
        write_pkg(
            &outer.merge_root().join("var/db/pkg").into_std_path_buf(),
            "sys-devel",
            "clang-crossdev-wrappers-22",
        );
        let victim = portage_atom::Cpv::parse("sys-devel/clang-crossdev-wrappers-22").unwrap();
        let vdb = crate::vdb::open_roots_vdb(&cli, &outer).unwrap();
        assert_eq!(packages_for_unmerge(&vdb, &[&victim]).len(), 1);
    }
}
