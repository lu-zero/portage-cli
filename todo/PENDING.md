# Pending — stage-building arc (roadmap)

Open items from the toolchain → stage → binhost work, grouped. Each links to the
file with the detail. Status: 🔴 not started · 🟡 partial/decided · ✅ done (kept
here briefly for context). Updated **2026-11-25**.

**How to use this file:** start from the open queue below; jump to the linked
note for design. Long historical narrative for the 2026-07-05 riscv shakeout
and the full binhost/migration log remains below the `---` (do not delete — it
is the audit trail). Fully closed design notes live under `todo/done/`;
`[[name]]` links still resolve by filename there. Milestone-level build
progress (M0 → M4, each with its gate command) lives in [[build-roadmap]].

**2026-11-20 prune:** archived [[activity-status]], [[regression-matrix-run-2026-09-02]],
[[crossdev-local-python-sysroot-doubling]], and
[[crossdev-prefix-spurious-os-headers-blocker]]. BF-511's `depgraph()` split
is on master (`prepare` / `resolve` / `assemble`). PubGrub phases 4 and 5
landed in `5e1098df`; only the phase 3 benchmark gate is partial. The CLI is
winnow-args; the usage-rs migration note stays in `todo/done/`.

**2026-11-21:** [[default-opts-and-set-search]] landed and moved to
`todo/done/`. `--sysroot` is accepted. Local master is ahead of origin again.

**2026-11-25 prune:** archived [[em-crossdev-stages-and-clean]], [[em-activity-weave]],
[[repo-overlay-abstraction-redesign]], [[local-setup-prereq]],
[[installed-masked-version-kept-as-candidate]], [[autounmask-cascading-fresh-slot-vs-version-pin]] and
[[distfile-fetch-reliability]]; their open leftovers are the rows below.

## Leftovers of notes archived 2026-11-25

| Item | Status | Detail |
|------|--------|--------|
| crossdev-stages output: a step row with ETA from the duration history, a failure panel seen live; the same step row, skipped-step line and per-package summary in em's own candy; the `[n/N]` step headers ignore `-q` (moot once em's stdout goes to a log) | 🟡 | [[em-activity-weave]] |
| Overlay follow-ups: `DepgraphOpts { repos: &RepoSet }` (one repo set per merge, not two), `Repository::masters` deep-owned per overlay, `RepoData.repo_of` still a string map instead of an index into the set, sequential `load_repos`, `search.rs`, `Location::Alias` in `RepoSet::find_cpns`, overlays in `keywords`/`meta`/`uses`/`list`/`hasuse` (as of 2026-08-18) | 🔴 | [[repo-overlay-abstraction-redesign]] §5–6 |
| `--local` `package.provided`: `pick_version` can pick a live `9999` version; prerequisites not re-checked at `toolchain --setup`; macOS half unexercised; the XDG farm dir sits outside the hakoniwa bind set (recorded, not to solve) | 🔴 | [[local-setup-prereq]] |
| A downgrade shows `D` where emerge shows `UD` (`portage_resolve::installed::action_tag`) | 🔴 | [[installed-masked-version-kept-as-candidate]] |
| Masked installed version: not compared with emerge under `-e`, `-N`/`-U`, keyword-rejected versions, multi-slot, ebuild gone; unmeasured: a masked installed dependency with USE drift under `-N` now moves to a visible version instead of rebuilding in place, and a widened (autounmask) solve can still keep a masked root; no real merge | 🟡 | [[installed-masked-version-kept-as-candidate]] |
| Autounmask: the `cross-<tuple>/*` alias dodges `package.mask` by accident; no `# required by` provenance; no `--autounmask-keep-masks`; widened-vs-normal bench; root-target phase 2 | 🔴 | [[autounmask-cascading-fresh-slot-vs-version-pin]] open questions |
| Fetch parity: remote `layout.conf`, `/etc/portage/mirrors`, `/`-prefixed filesystem mirrors, `RESTRICT=primaryuri`/`fetch`, `FEATURES=mirror`/`force-mirror`/`lmirror`; per-file fetch lock idea | 🔴 | [[distfile-fetch-reliability]] §E, §F |

## CLI parity (2026-11-19)

| Item | Status | Detail |
|------|--------|--------|
| emerge/crossdev gaps and em-only additions, tracked in both directions | 🔴 backlog | [[em-crossdev-parity]] |
| `em crossdev --stage N`, `--ex-only`, `-C/--clean`; blocker victims unmerged from the merge's root (c4e66a2a) | ✅ 2026-11-25, archived | [[em-crossdev-stages-and-clean]] |
| `em --info <atom>` package section: installed packages landed, `pkg_info` and uninstalled open | 🟡 | [[info-package-section]] |

## Latest (2026-11-15) — repository storage, sync verification, search

Not part of the stage arc, but where the work went 2026-10-28…11-15.

| Item | Status | Detail |
|------|--------|--------|
| Storage split: every reader goes through `Repository`'s `TreeSource`/`EntrySource`; flat on the default path (1.14 s `-uDN @world`, identical output) | 🟡 on branch | `tree-source` (pushed 2026-11-15, rebased on master; default 2509 tests, redb + sync-gix 2542), `docs/design/tree-storage.md` |
| redb backend + `sync-type = git-redb` (schema 3: symlinks, fail-closed open, cache catch-up, import lock); experimental behind `redb`/`sync-gix` | 🟡 experimental | `docs/design/tree-storage.md`, results in `docs/design/tree-storage-experiment.md` |
| redb open work: md5-cache layout (split tables, field-wise; would make `pkg_desc_index` redundant), compression (zstd dictionary), vacuum policy, concurrency, staleness warning, import peak memory | 🔴 | `docs/design/tree-storage.md` § Open |
| Merge `tree-source` into master | 🔴 decide | ready: rebased 2026-11-15 |
| git sync verifies the fetched tip's OpenPGP signature before the checkout moves (e5f385ec); a rejected or interrupted clone is checked out once verification passes (12f64743) | ✅ | `docs/design/sync-backends.md` |
| OpenPGP policy gaps (code reading, Lyra followup6 P3): expiry from key-ID-only self-signatures, signing-subkey flags, signature time vs key creation, newest vs primary-UID self-signature | 🔴 | Lyra review dfb31b28 |
| No key refresh (WKD/keyserver, how revocations arrive) and no maximum commit age | 🔴 | Lyra review dfb31b28 |
| gix as the default git backend | 🟡 | `docs/design/sync-backends.md` § Status |
| Portage sync module that syncs a redb repository with em and writes the changed files into a checkout | 🔴 later | `docs/design/tree-storage.md` § Sync and interop |
| `em -S`/`em search -S` read `metadata/pkg_desc_index` (`--search-index n` scans); emerge-style blocks name the right repository | ✅ 864e156c | — |
| Emerge-style search checked the whole tree on every run (b2770b0b); only the shown packages of a cached repository are checked now (3a88cdf2): `-s python-magic` 210 → 36 ms, output identical. make.conf statements sharing a line are written once (930d90d7). Lyra followup10 landed | ✅ | review followup10 |
| `em search` wall time vs CPU (was ~67 ms wall for ~30 ms CPU): re-measure; now 36–67 ms wall | 🟡 | found 2026-11-07 |
| `em search` matches `qsearch` for names, `-S`, `-H`, `-N`, regular expressions and `-R` (`--show-repo`) and `-v` (full versions); still differs: no `-F` (format), `-s`, packages in several repos are listed once (qsearch once per repo), order is by name | 🟡 | `qsearch` |
| `em -s` matches emerge on 11 keys, sizes by enabled USE and the latest version by keywords and package.mask (`-v` adds the all-USE size and the newer masked version). Still differs: license masks are not applied | 🟡 | emerge `search.py` |
| `EMERGE_DEFAULT_OPTS`/`EM_DEFAULT_OPTS` and `--ignore-default-opts` on emerge runs | ✅ 2026-11-21 | [[default-opts-and-set-search]] |
| A real run prints the plan only with `-p`/`-a`/`-v`; candy or banners show progress (2ab5fcc2). Output of a real merge not checked live | 🟡 | `docs/user/activity.md` |
| USE layers as `UseToken`s (e7312ec1…671f3488), nested prefix globs (26eb640c) | ✅ | — |

## RESUME HERE (2026-10-27) — em as the crossdev-stages backend

Next arc: crossdev-stages calls `em` as a library instead of driving real
crossdev/emerge. Requirements R0–R9 and the 12-phase plan are in
[[crossdev-stages-backend-api]]; the toolchain description is
[[cross-sysroot-spec]] (type, `--print-spec` and consumers landed; loading a
file, version atoms and `package.env` per toolchain open).

| Item | Status | Detail |
|------|--------|--------|
| Spec: file `--target`, derived profile, pins, exceptions, mixed gcc+clang (clang-main riscv64 stage1 live ✅ 2026-10-22); built-in via `em crossdev -L` on glibc, setup/`-r`/`-C` live ✅ 2026-11-25; `--setup -r` resumes from milestones (2026-10-22); cross/target gcc snapshot alignment open | 🟡 | [[cross-sysroot-spec]] |
| R4: baselayout before any `acct-*` in a sysroot populate — em's bootstrap steps already order it; nothing to change (decided 2026-10-21) | ✅ | [[crossdev-stages-backend-api]] |
| R1: board-root merges and `em stages --target T --root R` verified 2026-10-22. R8: `em portageq envvar` done 2026-10-22 | ✅ | [[crossdev-stages-backend-api]], [[portageq-workalike-plan]] |
| Execution shape: decided 2026-10-25 — first crossdev-stages runs the em binary inside its own hakoniwa box (closure spike: fine single-threaded, breaks tokio's signal driver from a threaded caller); `em stages` for R3 | 🟡 decided | [[crossdev-stages-backend-api]] "Direction" |
| em side of that step: `plan_failed` events and `pkg_end` `failed_phase`/`log` (R5/R9), `--activity-fd` duplicated per step (2026-10-25); crossdev-stages builds with em since `1a2cc7e` (a backend switch, not the phase 7 trait) and draws em's events under `--output quiet|fancy` (`d14f350`); phases 5–8, 10, 12 open | 🟡 | [[crossdev-stages-backend-api]] |
| Binpkgs for boards (k1/k3): PKGDIR lock + atomic writes, Portage's `<cat>/<pn>/<pf>-<id>` layout, `em clean pkg` keeps integer versions and reindexes (2026-10-26); live two-config check of the key gate not run | 🟡 | [[binpkg-subtargets]], `docs/user/binhost.md` |
| Release: portage-atom 0.12.0 and the rest published 2026-10-27 (cf2e7825) | ✅ | `release.sh` |
| Merge path residuals: more of `run_phase`, the missing-profile policy | 🟡 | [[merge-path-tidy-up]] |
| Tests for spec pins: newest keyworded version in the pin, host mask/unmask of the cross category | 🔴 later | review 2026-10-22 |
| `env_lines` writes `KEY="value"` unescaped (spec values with `"`/`$`): think it through | 🔴 | review 2026-10-22 |
| `ProfileStack::build_in` parses repos.conf for every profile (malformed one now fails all): think it through | 🔴 | review 2026-10-22 |
| One resolved Portage config: `Settings` landed 2026-10-23 (envvar, --info, resolver, merge protection); build env seeding waits on FEATURES parity | 🟡 | [[portage-config-layering]], [[features-parity]] |
| `config_changes_needed` events carry no change list; a failed build renders three times on stderr | 🔴 later | review 2026-10-25 |
| `FEATURES=candy`: a progress-bar build display (indicatif) as an activity-bus sink, landed 2026-11-01 | ✅ | [[features-parity]] |
| `for-portage-repo` is rebased on upstream main c7748ddd; master pins c506eaba (2026-11-24, upstream jiff + nested-word quoting, winnow pattern fixes) | ✅ | — |
| Parity: a target atom's USE requirement was ignored (`sys-libs/zlib[minizip]`); fixed 2026-10-27, with emerge's `Missing IUSE` and version narrowing | ✅ | — |
| Parity: `texlive-core` pulls a perl stack via `virtual/perl-File-Temp`; firefox misses `python-3.15` | 🔴 | found 2026-10-14 by `bench-em-vs-emerge.sh`, not yet filed |

Done 2026-10-23…26, no note of their own: `--with-bdeps` y/n/auto with kept packages' build deps (08eacc48);
metadata fixes from Lyra's regen diff (LICENSE groups, dependency leading zeros, SRC_URI parentheses);
the gap index and secondary-cache fixes; `em regen --merge/--replace/--only` and partial publishing;
PMS package-name and versioned-atom rules in portage-atom; hakoniwa 1.8 from crates.io, pgp 0.21, pkgcraft pin.

Closed since 2026-09-25 and archived under `todo/done/`: the phase order audit
([[phase-order-and-binpkg]]), the binpkg stage-test defects
([[binpkg-stage-test-defects]], [[binpkg-build-env-key-from-final-flags]]),
saved environments ([[saved-environment-functions]],
[[brush-heredoc-line-continuation]]), stage-root links
([[stage-root-links-carry-the-build-path]], [[root-variables-trailing-slash]]),
[[gcc-wrappers-outlive-a-reduced-rebuild]], [[ld-cache-refresh-symlink-race]],
the clang-main experiment ([[clang-main-glibc-experiment]]), and the CLI parser,
which moved to winnow-args rather than usage-rs ([[usage-rs-cli-migration]]).

## Earlier queue (2026-07-30)

### Suggested order (value for stages + host parity)

| Pri | Item | Status | Detail |
|-----|------|--------|--------|
| **1** | **Stage production** — `--stage1` + first-class `--stage3` (emptytree `@system`) 2026-07-30; stage4 / per-arch binhost assembly still open | 🟡 | [[em-stages-and-binhosts]], [[em-stages-scenario-matrix]] |
| **2** | **Binpkg multi-instance / build-env identity residual** — phases 1–2 landed; live S1 verify + dual PKGDIR/header harden open | 🟡 | [[binpkg-subtargets]] |
| **3** | **Activity residual** — bus/`em log`/ETA done; load-avg display + `--load-average` throttle ✅ 2026-07-30; `PkgKind::Binpkg` at `PkgStart` ✅ 2026-07-30; `emerge.log` timestamp now real local time via `%b %d, %Y %H:%M:%S` ✅ 2026-09-02 (`ee977f8`) — verified against the host's own log, and it is `%d` not ctime's `%e`. Suspend-time skew in the duration history moved to [[signal-handling]] | ✅ | [[activity-status]] |
| **4** | **Distfile fetch** — GENTOO_MIRRORS parity residual (no remote `layout.conf`, no `/etc/portage/mirrors`, etc.); 2026-08-29 concurrent-write races fixed; fetch-consolidation idea filed | 🟡 | [[distfile-fetch-reliability]] |
| **5** | **Privilege residual** — in-session binpkg/stage tar as real `root:root`; hakoniwa wall-test | 🟡 | [[fakeroot-privilege-backends]] |
| **6** | **Blocker Tier-1 auto-unmerge** — Step 1 (classification) done 2026-08-01; PMS 8.3.2 unmerge 2026-08-20 | ✅ | [[blocker-enforcement]] |
| **7** | **Large design (not near-term)** — full root topology cleanup; availability-walk dedup; M3 sandbox | 🔴 | [[root-topology-refactor]], [[dedup-availability-walks]] |
| **8** | **Drop `BuildClass` for cross-*** — package.env + HostCodegen allowlist; type removed 2026-08-07; live verify open | 🟡 | [[drop-buildclass]], matrix: [`docs/bash-crossdev-matrix.md`](../docs/design/bash-crossdev-matrix.md) |
| **9** | **`--local` bootstrap** — setup ladder done (repo/profile/provided); `toolchain --setup -p` resolves cleanly on Debian 12 and, confirmed 2026-08-23, on this Gentoo/arm64 host too (all 6 steps, `EXIT=0`, no cycle, ends at `sys-devel/gcc`). `package.provided`'s libc-step no-op bug fixed at the root the same day (`InstalledPolicy::Provided` — see `portage-atom-pubgrub`) — the libc step now plans and, live-verified via a real non-pretend `--nodeps sys-libs/glibc` merge, actually builds a real glibc; every other step's plan is byte-for-byte unchanged. A full end-to-end non-pretend run through all 6 steps is still unconfirmed (glibc is a live/git ebuild, too slow to finish in-session) | 🟡 | [[local-bootstrap-provided]], [`local-bootstrap.md`](./local-bootstrap.md), [`local-setup-prereq.md`](./done/local-setup-prereq.md), [[meson-zstd-python-hard-cycle]] (resolved — real hard cycle, not an em bug) |
| **10** | **Workdir dual-root race** — per-root builddirs + builddir flock + parallel schedule barrier landed 2026-08-06; only multi-`em` plan awareness (pause/error on overlapping critical path) still future | 🟡 | [[workdir-dual-root]], clang findings #3/#4 |
| **11** | **Factor `UseEnv` → `ResolvePolicy` construction** — `ResolvedPolicy::from_use_env`/`as_policy` landed 2026-08-21 (`5951b21`), confirmed flat vs pre-refactor across firefox/qtbase/texlive | ✅ | [[applet-policy-factoring]] |
| **12** | **`UseExpandTable` (group/value/flag triple) for USE_EXPAND flag composition** — closed 2026-08-23, no code needed: the decompose-for-display need this was meant to serve is already met by `UseExpand::split`/`group` (`portage-repo/src/repo/use_expand.rs`, already used by `em use`/`em pkg use`/`--info -v`); the four originally-cited `format!` sites are all forward composition, never had the ambiguity a triple would fix | ✅ | [[use-expand-triple-table]] |

### PMS 9 compliance (audit 2026-08-20)

Full pass against [PMS 9](https://projects.gentoo.org/pms/9/pms.html). User
config (PMS 1.1) is not scored. 5.2.10 / 5.2.12 already match.
Index: [[pms-compliance]].

| Pri | Item | Status | Detail |
|-----|------|--------|--------|
| 1 | `IUSE_EFFECTIVE` never built | ✅ | [[pms-iuse-effective]] |
| 2 | Empty `\|\|`/`^^` after USE strip is EAPI 0–6 on every EAPI | ✅ | [[pms-empty-dep-groups]] |
| 3 | `fetch+` inverted on merge fetch | ✅ merge path | [[pms-fetch-plus]] |
| 4 | Strong blockers still produce an installable plan | ✅ unmerge | [[blocker-enforcement]] |
| 5 | `REQUIRED_USE` advisory, not a mask | ✅ refuses the merge now, `-p` advisory kept | [[pms-required-use-mask]] |
| 6 | IDEPEND native root is `merge_root`, not BROOT | ✅ | [[pms-idepend-broot]] |
| 7 | No `D`-symlink rewrite on EAPI 0–8 | ✅ | [[pms-symlink-rewrite]] |
| 8 | `CONFIG_PROTECT` longest-prefix vs PMS ancestor-mask | ✅ kept Portage-identical, documented | [[pms-config-protect]] |

Letter-of-PMS, empty on current gentoo: [[pms-profile-stack]],
[[pms-env-unset]], [[use-stable-in-defaults]], [[pms-rdepend-fallback]].
Parser/docs: [[pms-parser-lenient]], [[pms-einstalldocs]],
[[pms-doc-citations]].

### Solver correctness (found 2026-08-17)

- ✅ **Widen when hard deps are dropped by acceptance filtering** —
  landed and live-verified 2026-08-25/26 (this entry was stale; the
  fuller writeup lives under "Stage building" below and in
  [[widening-on-dropped-hard-deps]], including a 2026-08-26 review
  addendum — 4 implementation bugs found and fixed, design unchanged).

- 🟡 **`@system`/`@world` plans could silently pick stale versions — Phases
  1+2 landed and review-hardened.** pubgrub's `prioritize` decided packages
  in fewest-in-range-versions order with no Portage-aware tiering, so an
  under-constrained installed dep (`virtual/acl`) could get committed
  before a stricter dependent (`net-misc/rsync`) was even examined; both
  silently held back a version, no error. A root-target priority tier
  (Phase 1) plus an advisory `check_held_back_targets` detector (Phase 2)
  fixed the live `rsync`/`virtual/acl` case. A same-day review pass then
  found and fixed two false-positive classes in the Phase 2 detector
  itself (spurious reports on `-n`/`-N`/`Lock`-policy resolves and on
  version-capped atoms — 68 spurious lines on a real `@world` down to 0)
  and a VDB-fallback correctness bug in `effective_flag_new`. Phases 4 and 5
  landed in `5e1098df` (follower tier, then one-pin re-solve). Phase 4 grows
  `@world` by the perl 5.44 cascade. Phase 3's benchmark gate is only a
  partial hyperfine. [[pubgrub-version-choice-heuristic]]

### Smaller / polish (pick opportunistically)

**2026-08-18 verification pass**: read the current code (not just the notes
below) for every item still open at the time — two turned out stale, one
downgraded to unreachable dead code, the rest confirmed accurate and now
carry an effort estimate.

- ~~Shallow `-p` package-set can still differ slightly from emerge on some hosts~~ —
  **stale, removed**: both cited gap-docs (`todo/done/nonemptytree-bdeps-gap.md`,
  `todo/done/deep-in-slot-upgrades.md`) show every concrete diff they tracked
  fixed (0-3 diff counts); no live repro exists for the residual "some hosts"
  claim as written. Re-add with a fresh, specific repro if one turns up.
- Residual provider choice on deep plans (`rust` vs `rust-bin`) — **mostly
  addressed**: `newest_installed_choice_branch`/`branch_best_installed`
  (provider/mod.rs) explicitly implement emerge's `dep_zapdeps` tie-break for
  exactly this `|| ( rust-bin:* rust:* )` shape, doc-commented with this
  example. Falls back to first-listed only when *no* branch is installed at
  all — that narrow residual case may still diverge; not otherwise a live gap.
- Numeric `--deep=N` (`DepgraphFlags::deep` is still a plain `bool`,
  `cli/depgraph_flags.rs`) — needs design: pubgrub isn't depth-limited the
  way portage's recursive dep walk is, so "numeric deep" doesn't map onto
  the current solve model directly.
- ~~Resolvo `set_prefer_update` still trait default no-op~~ — **downgraded,
  not a live gap**: pubgrub (the backend `em` actually uses) already has a
  real `set_prefer_update` impl; resolvo isn't wired into the CLI at all
  (only appears in `Cargo.toml`/benchmarks), so its no-op is unreachable.
- Slot-operator `r` rebuilds under `@world` still under-detected vs emerge —
  **confirmed open, root cause pinpointed**: `subslot::find_rebuilds`'s
  `planned_slots` (`depgraph/mod.rs`) never gets a trigger because a plain
  `-pu` plan doesn't include the triggering package (e.g. `dev-lang/perl`)
  at all, so the ~60-pkg cascade real emerge runs never starts. Same
  structure as documented 2026-07-26 in [[selective-resolution]]; unfixed.
- Cross stage3 file-tree/version diff vs real stage3 tarball never done
  (VDB package-set only, confirmed still true) — a verification/tooling
  task, not a code bug; no diff tooling exists in `test-scripts/` yet —
  `todo/done/stage3-vs-real-comparison.md`
- `PORTAGE_CHECKSUM_FILTER` still unimplemented (orthogonal to ACCEPT_PROPERTIES/RESTRICT, which are done)
- Two real, pre-existing `--local` bootstrap bugs found 2026-08-23 by the first genuine full real (non-pretend, `--jobs 48`) toolchain run, blocking it partway through the `python` step (unrelated to the `package.provided` fix): stable `app-arch/unzip-6.0_p29-r2` fails under this host's real `gcc-16.1.1` seed compiler (a genuine upstream/Gentoo gap — the `~arch` `6.0_p31` fixes it, confirmed live, just not reachable from a fresh prefix's default stable keywords), still open ([[local-bootstrap-unzip-gcc16-prototype]]); a genuine irreducible bootstrap cycle (`meson-format-array` ↔ `python` ↔ `zstd`, RDEPEND/RDEPEND/BDEPEND) plus a real soft-cycle-repair starvation defect and a `dependency_graph()` display-graph inconsistency, all fixed 2026-08-24 (`InstalledPolicy::Provided` extended to `python`/`meson-format-array`, `repair_soft_inversions` promotion priority, `--json` gained `order_ok`/`hard_cycle_edges`) ([[jobs-rdepend-backwards-edge-race]]) — confirmed live 2026-08-24 via a real, non-pretend build: `sys-apps/gentoo-functions` (the originally-failing package) now completes successfully. A full real end-to-end bootstrap through all 6 steps still hasn't completed in one run — the unzip bug is still open, and a third, separate, newly-found bug blocks further: `dev-lang/perl` is `TIER1`-provided (borrowed, non-Prefix-aware host perl), so `dev-perl/*` packages under `--local` install their real files under plain `${D}` (host perl's own `Config.pm` paths) instead of the real `${ED}`, leaving `${ED}` never created and `perl_fix_permissions`'s `fperms -R u+w /` dying — precisely root-caused, not yet fixed, needs the same kind of real-EPREFIX-build treatment `dev-lang/python` got today ([[local-perl-installs-outside-eprefix]]). A related, unconfirmed docbook-catalog ordering finding is tracked separately ([[docbook-catalog-rdepend-order]])
- **Systemic bug, ✅ fixed 2026-08-23, architecture reworked same day**: `eapply` had a metadata-extraction-only bash stub that was never unshadowed for real builds — every ebuild's `PATCHES` array silently applied nothing, in every `--local`/`--root`/`--prefix` build all session, with no error. Found while investigating a fresh bug report: real `em --root DIR unzip` failing on `app-arch/bzip2` (unpatched `Makefile-libbz2_so` breaking under `multilib-minimal`'s per-ABI `BUILD_DIR`). First fix was one line (add `eapply` to `init_build_env`'s `unset -f` list); a mechanical audit + a live-confirmed *reverse*-direction bug (a reused shell doing metadata-only work after a real build kept the real, unshadowed `eapply`) led to a full rework: `commands/dual_mode.rs` now registers, per dual-mode name, either the real builtin or a small Rust stub via plain `register_builtin` overwrites — no bash function ever defined for these names, so the shadowing bug class can't recur. Live-reverified: real `--root` unzip merge completes end to end. [[eapply-stub-shadows-real-builtin]]
- Review sweep log: [[review-findings-2026-07-24]]; structural cross notes: [[cross-support-self-review]]
- Whether `history/merges.jsonl`'s unbounded growth (full-file-parse-per-query on the ETA hot path) needs rotation or a different format — not measured yet: [[activity-storage-format]]
- Cross-emerge `llvm-core/clang` for riscv64 under both `--prefix` and `--local`, `-b`/buildpkg correctness included — plan drafted; Scenario A blocked on workdir race, B on local bootstrap: [[clang-crossbuild-prefix-local-test-plan]]
- `check_held_back_targets`'s `blocked_by` reads a version's full unfiltered
  `vd.merged`, not what `get_dependencies` actually fed the solver for that
  target (`--nodeps`, cross `MergeRoot`-stamped keys, or `broot_filtered`
  host-satisfied edges dropped) — can name an edge that never constrained
  the solve, or silently return `None` in cross mode; best-effort field,
  **confirmed still accurate 2026-08-18** (untouched by the same-day
  `f5686e8`/coloring fixes), not yet a bug in practice
- **Later:** multi-`em` plan awareness (pause/error on overlapping critical path) — sketched under [[workdir-dual-root]] “Future”, not near-term
- Raw `eprintln!`/`println!` still used throughout `merge/mod.rs`, `emerge.rs`
  and elsewhere for stopping/failure banners, instead of going through the
  `style`/`tracing` machinery the rest of the console output was moved onto
  (see the "Later — normal-verbosity log output is ugly" section above,
  `diag::CompactFormatter`). Noted 2026-08-30 while adding the blocker
  auto-unmerge interleaving (`merge::run_due_unmerges`'s own new stop
  message included) — pre-existing pattern in the file, not something to
  spot-fix piecemeal; wants one pass across the whole crate.
- USE fold residuals after the 2026-08-19 defaults/conf split (no live
  canary on stock gentoo — both file types are empty in gentoo/guru/pentoo
  today): `use.stable`/`package.use.stable` inside defaults
  ([[use-stable-in-defaults]]); `repo` USE_ORDER layer
  ([[use-order-repo-layer]]). Folded into the 2026-08-20 PMS queue
  ([[pms-compliance]]).
- **Unimplemented surface** (survey 2026-09-02, updated 2026-11-20): no
  `bail!("not implemented")` left. `em etc`, `em clean`, and `em grep`
  landed. `portageq` still lacks metadata/contents/owners
  ([[portageq-workalike-plan]]). `emaint merges` explains the missing
  failed-merge registry. [[unimplemented-surface]]
- ✅ **`regression-matrix.sh --full` run 2026-09-02** — historical. The
  `--prefix` failures it filed were later fixed (prefix-guest, the
  os-headers block, cycle split, `toolchain --prefix --setup`). The record
  is [[regression-matrix-run-2026-09-02]]. The script's stage1 `--prefix`
  legs still pass only `--prefix` and want `--prefix P --root B --target T`.
- ✅ **Under `--prefix`, baselayout's VDB entry claimed `/sbin/openrc-run`**
  (found 2026-09-02): baselayout installs a stub there under `prefix-guest`,
  which `em setup --prefix` forced; 46695cb6 (2026-09-27) stopped forcing it.
  Not re-run live: [[prefix-baselayout-claims-openrc-run]]
- ✅ **`crossdev --setup --prefix` os-headers blocker** — caused by forced
  `prefix-guest`, removed in 46695cb6. A later prefix setup exited 0.
  [[crossdev-prefix-spurious-os-headers-blocker]]
- ✅ **Hard dependency cycles open with a split build** (flag off, build, flag on), on by default (`--cycle-split=n` to opt out). The live
  docbook case (`util-linux` `-nls -pam -su`) merged 98/98 on a fresh `--local` root, 2026-11-18: [[cycle-break-use-split]]
- ✅ **`toolchain --prefix --setup` passes** (2026-11-18, `EXIT=0`, 44-package perl closure then binutils, glibc, gcc). Two fixes: native kernel
  headers merge right after baselayout (a gcc in the python/perl closure is configured `--with-sysroot=${EPREFIX}` and sees no host headers), and
  `sys-apps/portage` is built `USE=build` in `native_toolchain_package_use()` (its `pkg_preinst` upgrade scripts need an installed prefix).
  gcc is still built twice, in the perl closure and at step 7.
- `gentoo-stages` keeps `variant` as a `String` while `gentoo_core::Variant`
  sits in a crate it already depends on. Postponed deliberately: the crate is
  consumed by `crossdev-stages`, so this is semver-visible and wants a
  consumer survey first — and it is *not* the orphan a dependency audit makes
  it look like: [[gentoo-stages-workspace-types]]
- ✅ **usage-rs CLI migration — dropped.** The CLI is winnow-args. `e0c517cc`
  removed the plan. Do not rebase `~/Sources/portage-cli-usage-rs`.
  [[usage-rs-cli-migration]]
- **Dropped the `fakeroost` privilege backend — 2026-09-04 (`31c90e42`).**
  Fork-pinned (no crates.io release upstream with the bad-path
  mknod/chown/chmod fix) and superseded in practice: `auto` has picked
  pseudoroot over it since 2026-07-05 anyway, and hakoniwa covers full
  user-namespace segregation. Removed the feature/dependency, `Backend::
  Fakeroost`/`Privilege::Fakeroost`, and the `mod fakeroost` wrapper from
  `privilege.rs`. `--privilege fakeroost` / `EM_PRIVILEGE=fakeroost` no
  longer parse. [[fakeroot-privilege-backends]]
- **Signal handling** (reported 2026-09-02, phase-stdin half fixed in
  `0018023`) — the remaining items are the current systematic queue, in
  order: (1) `Vdb::register`'s in-place field writes ✅ 2026-09-02 — staged
  through `-MERGING-<pf>` and renamed into place, reusing regen's dir-swap
  dance; not yet live-verified on a real merge; (2) suspend time inflates a
  recorded duration, but the ETA already takes a median so only
  merged-once packages are exposed — folded into (4); (3) lock waits ✅ 2026-09-02 —
  a wait over 10s now names the holder pid from `/proc/locks`; (4) SIGINT/SIGTERM ✅ 2026-09-02 —
  a graceful stop that finishes in-flight packages and starts no new ones,
  armed only for merges; orphaned children on a *direct* signal and the
  SIGTSTP suspend accounting are what remain: [[signal-handling]]
- Library DEPEND identity in a cross sysroot: `crossdev --setup` registers
  the libc as `cross-<tuple>/glibc`, but ordinary ebuilds DEPEND on the real
  Cpn (`sys-libs/glibc`, `virtual/libcrypt` → libxcrypt), so Favor never
  matches and providers stall — the "libxcrypt never scheduled" class.
  Reframed 2026-08-07 (not "must always stage1"): [[libcrypt-never-scheduled]]

### Recently closed (2026-07-18 → 2026-08-01) — notes in `todo/done/`

| Item | When | Notes |
|------|------|--------|
| Per-applet `Topology`/`RootArg`, `Applet::Emerge`, `parse_cli_from` | 2026-08-30 | Topology flags after the applet; `--root`+`crossdev` is a clap error; bare `em <atoms>` ≡ `em emerge`. `dfb6a2e`/`1fe178b`/`960fda6`/`47979fb`. [[crossdev-remove-root-flag]] |
| `em -p`/`-t` reported wrong USE_EXPAND flags (e.g. `L10N`) for a package whose ebuild `+`-defaults every possible value (`chromium-2.eclass`'s vscode-style `IUSE="+l10n_${lang}"`) | 2026-08-19 | First pass (`9d0ef32`) suppressed a `+`-default whenever the flag matched *any* declared USE_EXPAND group — wrong: PMS itself is silent on layer-wipe semantics (only mandates incremental *profile* stacking), and real portage (`config.py` `regenerate()`) only wipes a group when the variable is *explicitly assigned* at a non-`defaults` config layer (`cur_use_expand = [x for x in use_expand if x in curdb]`); an unassigned `L10N` leaves every `+l10n_*` default enabled. Superseded by `da1f3f9`: `UseLayer` gained `group_clears`, fed from `ResolvedUse::conf_expand_assigned`/`env_expand_assigned`. Live-verified byte-for-byte against `emerge -pv app-editors/vscode` on portage 3.0.81.2 across 4 scenarios (unassigned, make.conf+package.use, env override, empty assignment). |
| `em pkg use`'s Active USE summary applied no use.force/use.mask/REQUIRED_USE/`*.stable.*` | 2026-08-18 | Turned out cheap to do properly: `build_use_env`+`ResolvePolicy`+`effective_use` (portage-resolve) already bundle every policy input in one call, the same one `TreeView` uses outside a full depgraph — no custom plumbing needed. Live-verified: use.mask still beats package.use (`dev-debug/rr`/`multilib`), and `package.use` enabling `app-misc/ddcutil`'s `drm` without `X` reports "REQUIRED_USE not satisfied". `1d82526`/`84cc408`. |
| `report_held_back_targets` colored only `pkg:slot`, leaving `-version` outside the span unlike every sibling report | 2026-08-18 | `68a6df6` |
| `effective_flag_new`'s VDB fallback only fired when the tree IUSE was fully empty; an in-place IUSE edit (same cpv, flag just dropped, no revbump) still fell through to the dep's own default | 2026-08-18 | Same false-positive blocker class `2802c1b` fixed, different metadata path — confirmed with a failing test first. `f5686e8`. |
| `masters =` only in `repos.conf` (no `metadata/layout.conf` of its own) was silently ignored, resolving zero masters; separately, legacy `PORTDIR_OVERLAY` (make.conf) had zero support at all | 2026-08-18 | Root cause of a reported "repo priority" discrepancy — the overlay couldn't see a category it didn't duplicate in its own `profiles/categories`, so a locally-overridden package vanished entirely rather than shadowing main. `1ceea7d`/`6e9ace1` (history rewritten/squashed same day; see memory `repos-conf-masters-fallback-bug-fixed`). |
| Full-codebase review sweep (unwrap/panic/dup-block audit) | 2026-07-24 | 4 real bugs fixed, dup clusters consolidated or deliberately left (documented); `[[review-findings-2026-07-24]]` |
| `zstd ↔ meson ↔ python` hard-cycle investigation | 2026-08-07 | Not an `em` bug — genuine irreducible `::gentoo` cycle; root cause was a missing host `meson` probe target, not `toolchain_plan`; `[[meson-zstd-python-hard-cycle]]` |
| `em use`/`em pkg use` reworked into an euse-compatible USE/USE_EXPAND editor | 2026-08-16 | `em use` gained `-e`/`--expand VAR` (any USE_EXPAND var, not just `USE`), `-L`/`--list-expand`, `-i`/`--info`, euse's own `-E`/`-D`/-`R`/`-P` short letters, `--dry-run` with colorized diff; `em pkg use` matched with the same `-n`/`--dry-run`/`-i`/`--info`, plus a best-effort "Active USE" summary for a bare `em pkg use <atom>` (approximation only — no use.force/use.mask/REQUIRED_USE, fails soft on unresolvable repo/profile). `f096c89`/`3671d26`. |
| `matches_cpv` takes a typed `Slot`, fixing two live slot-matching bugs (`:0` matched nothing for 104/723 subslotted packages; a wrong sub-slot like `:0/2` still matched an installed `0/1`) | 2026-08-16 | `InstalledPackage::slot()` now returns `Slot`, not raw text; `ea68f85`/`2ee93d7`/`2bc6f59`, memory: `slot-matching-bugs-typed-refactor` |
| VDB/set read-path perf pass — CONTENTS out of `field_cache`, needle-seek instead of full-line parse, SIMD `memmem`, GLSA prefilter, interned slot/USE/IUSE/KEYWORDS/repository | 2026-08-15–16 | `em --info -v` 7.90x faster / 16x leaner RSS, solver paths flat; bench anchor `559b644`; memory: `benchmark-vdb-set-perf-2026-08-16` |
| Package-set (`@name`) coverage — `@selected-*`, `@live-rebuild`, `@deprecated-live-rebuild`, `@module-rebuild`, `@x11-module-rebuild`, `@profile` bug, `@security` | 2026-08-13 | whole 2026-08-12 audit closed; `@security` last, via `em glsa`'s GLSA machinery; [[package-sets-support]] [[for_opencode]] |
| `cede_required_use` awk-4/stage1 REQUIRED_USE-reconsideration bug | 2026-08-01 | `Adapter::rebuilding_cpvs`, Fable-designed, [[em-stages-scenario-matrix]] |
| Blocker Tier-1 Step 1 (classify_blockers advisory verdicts) | 2026-08-01 | [[blocker-enforcement]] |
| Blocker PMS 8.3.2 auto-unmerge | 2026-08-20 | [[blocker-enforcement]] |
| Build-dir clean FEATURES parity (`keepwork`/`keeptemp`/`noclean`) | 2026-07-30 | [[build-clean-env]] |
| brush `PIPESTATUS`/`declare -a` on Dynamic — fixed independently on `for-portage-repo` (`64b38e16`), not the never-merged `pipestatus-dynamic-freeze` branch; live-verified | 2026-08-01 | [[brush-pipestatus-not-reset]] |
| `ACCEPT_PROPERTIES` / `ACCEPT_RESTRICT` + `-arch` vs `*` | 2026-07-29 | [[accept-properties-restrict]] |
| Explicit-target reinstall default | 2026-07-29 (follow-up) | [[reinstall-default]] |
| `--complete-graph` slot-chain completion | 2026-07-27 | [[slot-chain-completion]] |
| `--tree` plan annotations | 2026-07-27 | [[tree-output-parity]] |
| Selective resolution / `@world` / `--noreplace` | 2026-07-26 | [[selective-resolution]] |
| md5-cache blind spot | 2026-07-26 | [[md5-cache-blind-spot]] |
| `em active` + prefix/local toolchain prefer | 2026-07-23–25 | [[select-toolchain]] |
| Binhost GPG verify/sign | 2026-07-23 | [[em-stages-and-binhosts]] |
| Parser audit | 2026-07-21 | [[parser-audit]] |
| CLI short-flag remnants (`-P`/`-W`/`-F`/`-r`) | 2026-07-21–22 | [[cli-flag-parity]] |
| `package.env` USE at plan time | 2026-07-20 | [[package-env]] |
| `-uD` in-slot upgrades | 2026-07-18 | [[deep-in-slot-upgrades]] |
| `-N`/`-U` USE-drift rebuilds | 2026-07-18 | [[newuse]] |
| Target derivation (slot/version-qualified) | 2026-06-19 | [[target-derivation]] |
| `portage-resolve` extraction | 2026-07-16 | stages 1–7 done |
| inherit / `E_IUSE` (#36) | verified 2026-07-18 | brush_compat `inherit_*` |
| `em quickpkg`, `-f`/`--fetchonly` | 2026-07-18 | |

**2026-11-20 prune pass:** moved to `todo/done/`: `activity-status` (bus, `em log`,
ETA, and the bounded activity queue all landed), `regression-matrix-run-2026-09-02`
(the run's `--prefix` failures were fixed later), `crossdev-local-python-sysroot-doubling`
(fixed in addb6cbc), `crossdev-prefix-spurious-os-headers-blocker` (46695cb6,
later prefix setup exited 0). Marked BF-511 done in [[bunny-findings]]. Left
[[autounmask-cascading-fresh-slot-vs-version-pin]] in place: widening landed,
and the alias `package.mask` dodge plus `# required by` provenance are still open.

**2026-08-23 prune pass:** moved four closed/orphaned files to `todo/done/`:
`for-sonnet.md` (live-verification handoff log — its headline open bug, the
`EPREFIX` field-overload at old `cli.rs:282`, is fixed: `Roots::build_eprefix()`
now exists and is wired through `dispatch.rs`/`merge/mod.rs`/`emerge.rs` exactly
as the file's own proposed fix specified; the rest of the log's tracked bugs
also show later in-file fixes), `for_maki.md` (order-driven `--tree` rework —
implemented + live-verified 2026-08-10), `em-emptytree.md` ("PARITY REACHED"
since 2026-06-19, was never moved), `for_vibe.md` (CLI subcommand/option audit
— nearly every finding already annotated "Resolved" inline; residual items are
UX questions for Luca, not bugs). None were linked from this file, so none of
this doc's own text changes.

**2026-08-18 prune pass:** moved fully-closed notes to `todo/done/`:
`meson-zstd-python-hard-cycle` (resolved — genuine `::gentoo` hard cycle, not
an `em` bug), `review-findings-2026-07-24` (full audit sweep, all findings
fixed or explicitly decided/left). Left in place despite looking tempting:
`repo-overlay-abstraction-redesign` (still has real, code-verified follow-ups
— `masters: Vec<Repository>` is still deep-owned/duplicated per overlay,
`RepoData.repo_of` is still a string-keyed second encoding of what `RepoSet`
already knows) and `local-setup-prereq` (macOS half unexercised, two
follow-ups recorded, one known limitation).

**2026-07-30 prune pass:** moved fully-closed notes to `todo/done/`:
`accept-properties-restrict`, `deep-in-slot-upgrades`, `md5-cache-blind-spot`,
`parser-audit`, `select-toolchain`, `selective-resolution`,
`slot-chain-completion`, `tree-output-parity`, `reinstall-default`,
`target-derivation`. (Earlier 2026-07-23 prune moved 16 more — see git history
of `todo/done/`.)

**2026-07-23 prune pass:** `autounmask-convergence`, `broad-basket-gaps`,
`broot-filter-use-dep`, `cli-flag-parity`, `cross-derive-on-the-fly`,
`deep-slot-bump`, `installed-revbump-update-on-prune`,
`license-use-conditional-bug`, `newuse`, `nonemptytree-bdeps-gap`,
`package-env`, `session-status-2026-07-05-needs-review`,
`stage-build-shakeout`, `stage3-vs-real-comparison`, `unslop_plan`,
`useconfig-clone-elimination`.

---

**2026-07-09 (later)**: the global `--cross <tuple>` flag is now
**`--target <tuple>`/`-T`** (no clash), and `em crossdev` no longer has its
own `-t`/`--target` — one flag drives both "set up a target"
and "use one". Also fixed: `crossdev`'s own setup
helpers were using the already-`--cross`-substituted `roots()`, so a
redundant global flag doubly-nested the sysroot — see
[[root-topology-refactor]] for the full story (same `Roots`-accessor-
confusion class as the `--root` BROOT fix above, one level up: flags, not
just methods).

**2026-08-30**: `--target` (and `--root`/`--prefix`/`--local`/`--config-root`/
`--vdb`) are no longer global on `Cli`. They flatten per applet
(`Topology`/`RootArg`); the word `emerge` is optional (`em <atoms>` ≡
`em emerge <atoms>`). Write them after a non-emerge applet:
`em crossdev --target T --init-target`, `em stages --target T --stage1`.
Flags before a sibling applet (`em --target T crossdev …`) are a clap
error. `--root` + `crossdev` is a clap error in any position.
[[crossdev-remove-root-flag]]

**Since 2026-06-27**: the cross overlay was retired —
[[cross-derive-on-the-fly]] landed ✅ (2026-07-08, `d7ac770`+`b3df565`+
`363e9aa`+`42d9903`): `cross-<tuple>/<pkg>` is now derived from `::gentoo`
at resolve time via `Location::Alias`, no on-disk symlink overlay, `--prefix`
crossdev setup runs unprivileged end-to-end. [[crossdev-target]] reflects
the same landing. Unrelated to this: `portage_cli` was split into a lib
crate + `main.rs` thinned to 62 lines, inline tests extracted to sibling
`tests.rs` files, and `#![warn(missing_docs)]` enabled on `portage-repo`
(commits through `27de5af`) — pure code-health work, no behaviour change,
verified clean (`fmt`/clippy/full test suite) independently of this arc.

## RESUME HERE (2026-07-05) — historical; independent-review checklist

> **Superseded for prioritization** by the 2026-07-18 next-pending queue at
> the top of this file. Keep this section as the riscv64 task #17 /
> findings #22–37 audit trail.

**⚠️ Before trusting anything below: read
[[session-status-2026-07-05-needs-review]] first.** That file lists
claims that rest on indirect evidence (VDB spot-checks, log
greps) rather than clean re-runs, plus one confirmed methodology mistake
(a task-notification "exit code 0" that didn't actually reflect `em`'s
own exit status, caused by an `echo` masking it — worked around later by
writing the exit code into the log file directly, but any earlier
exit-code reasoning in this arc should be treated as suspect until
re-checked).

Riscv64 stage3 (`--emptytree @system`) shakeout, [[stage-build-shakeout]]
findings #22-37 — full detail there, this is the compressed pointer.

Five Host/Target root-conflation bugs (#28/#30/#31/#32/#33), a genuine
gawk↔bison↔gettext↔libxml2↔meson↔python bootstrap cycle (#34, broken by
hand with `--nodeps`), a `--nodeps`/`preflight` bug, and an `unpack`
fatal-die-on-unrecognized-suffix bug are all committed with regression
tests (`13bb26d`, `fa27567`, `bc236f7`). Task #20 (`em stages --stage1`
complete on `base_roots()`) was marked done based on a VDB-presence spot
check of the 4 packages a run reported as "failed" — **not yet
independently re-verified**, see the review file.

One more real, deferred bug (#36): `app-alternatives/gpg`'s VDB-written
`IUSE` drops eclass-injected flags (`ebuild.rs`'s `iuse: env.iuse`
sources from live post-execution shell state, not the metadata cache).
Unblocked via a **manual, hand-edited VDB file patch** (not a code fix).
**2026-07-09: root cause now precisely nailed down** (not just "needs a
design pass") — read real Portage's own `inherit()` in `ebuild.sh`
(`/usr/lib/portage/python3.13/ebuild.sh:284-344`): before sourcing each
eclass it stashes any pre-existing `IUSE`/`*DEPEND` into `B_IUSE` etc. and
unsets the live var, sources the eclass, appends whatever the eclass set to
an `E_IUSE` accumulator, then **rolls the live var back** to its pre-inherit
value — so an ebuild's own later plain `IUSE=` assignment never stomps on
what an eclass contributed. At the end, `IUSE+="${IUSE:+ }${E_IUSE}"`
appends the accumulated eclass contribution to the ebuild's own final value.
Verified against real portage's md5-cache for this exact ebuild:
`IUSE=nls ssl +reference freepg sequoia` (ebuild's own tokens first, eclass
tokens appended — reproduces exactly). em's `collect_env`/`EbuildEnv` has no
equivalent stash/accumulate/rollback around `inherit`, hence the drop. Fix
is well-specified now (mirror this for IUSE/REQUIRED_USE/*DEPEND/PROPERTIES/
RESTRICT around em's `inherit` implementation) but touches the core shell
interpreter, not attempted yet — **keep the manual VDB patch until it
lands**, don't revert it prematurely.

**Task #17 — re-verified 2026-07-09 (fresh `em` build, clean run, not a VDB
spot check), root-caused for real, and fixed.**
`--autosolve-use --privilege pseudoroot --root /var/tmp/cross-stage1-riscv64
--cross riscv64-unknown-linux-gnu --emptytree sys-apps/systemd-utils
--with-bdeps --keep-going --jobs 16 --buildpkg` → `docbook-xml-dtd-4.2-r3`
merges, `systemd-utils` dies: `Program python3 (jinja2) found: NO`. First
pass here blamed "this EROOT needs a full native stage1" — wrong. Real
cause, found after the user corrected the framing: real `ROOT=`/
`{target}-emerge` always resolve `BDEPEND` against the **host `/`**, only
the install target moves; `cli.rs::base_roots()` had `--root R` set
`base: R, target: R`, so every BDEPEND check (`preflight`,
`bdepend_avail::initial_bdepend`, `load_host_installed`) read the *offset's*
VDB instead of the host's — which already has jinja2 for python3.13,
exactly what the host's own `meson` needs. **Fixed**, in two passes (see
[[root-topology-refactor]] for the full story — the first pass changed
`base_roots()` directly and broke crossdev's own unprivileged toolchain
install path; landed as a new, separate `Cli::broot()` instead, leaving
`base_roots()` untouched): `--root`'s BROOT is now always the host via
`broot()`; `--local` is now parameterized (`--local DIR`, was a bare bool
hardcoded to `~/.gentoo`) so the old self-contained-BROOT-in-an-offset
workflow (what this sysroot was actually doing) stays expressible under its
own name. Unit-tested (`root_broot_is_host_not_offset`,
`local_with_path_uses_dir_directly`); full workspace test suite green.
**Re-verified live**: `em --root R --cross riscv64-unknown-linux-gnu
crossdev -t riscv64-unknown-linux-gnu --init-target` now completes cleanly
and unprivileged (this exact command hit a real, self-inflicted permission
wall during the first pass — fixed, see [[root-topology-refactor]]).
**Not yet re-verified against a full rebuilt riscv64 sysroot through
`sys-apps/systemd-utils`** (the old one was wiped per the user's
instruction) — that's a long real build, left as a follow-up. **`app-text/
opensp` is unrelated** — it isn't in `sys-apps/systemd-utils`'s dependency
closure at all; the 2026-07-05 "2 failures" pairing was a broader run's
artifact, not this target's. See [[stage-build-shakeout]] finding #28's
2026-07-09 addendum and [[root-topology-refactor]].

**Next**: re-run the full task #17 target end-to-end against a freshly
bootstrapped riscv64 cross sysroot to confirm the fix closes it completely
(the fast pretend-mode check already confirms jinja2 is seen as
host-satisfied). The rest of the 2026-07-05 review checklist (re-derive
"stage1 is clean" from a fresh run; spot-check the 4 committed fixes) is
still open.

**2026-07-17: task #17 finally run for real (not pretend) against a complete
riscv64 cross toolchain** (`regress-crossdev-root` from `regression-matrix.sh`,
`gcc-stage2` activated, real host-native `riscv64-unknown-linux-gnu-gcc`
confirmed working). `em --root <dir> --target riscv64-unknown-linux-gnu
sys-apps/systemd-utils --emptytree --with-bdeps --autounmask-write --jobs 8
--buildpkg` (no `--keep-going`, see [[no-keep-going-flag]]):

- **The core task #17 fix is confirmed**: `-p` resolution succeeds cleanly
  (46 packages, correct `Root-aware cross plan: CHOST=riscv64-unknown-linux-gnu
  CBUILD=aarch64-unknown-linux-gnu` banner), and the real build genuinely
  cross-compiles and merges packages (glibc's own dependency chain, zlib,
  ncurses, xz-utils, etc. — 21+ packages merged with real
  `riscv64-unknown-linux-gnu-gcc` output) into the sysroot before hitting
  unrelated failures below. This is the first real (non-pretend) confirmation
  since the 2026-07-05/07-09 BROOT fix landed.
- **Blocker found and fixed first**: the fixture's own sysroot make.conf had
  `ACCEPT_KEYWORDS="~arm64"` (the *host's* arch) instead of `"riscv ~riscv"` —
  traced to `regression-matrix.sh`'s `run_crossdev` running a redundant
  `em --target $T $dir_flag $dir setup` pre-step before `crossdev --setup`.
  With `--target` set, that hits `Applet::Setup => setup::bootstrap(&globals
  .roots())` (the sysroot-substituted view, not the outer root), writing the
  generic self-contained-root make.conf template directly into the cross
  sysroot; `crossdev --setup`'s own correct write was then silently skipped by
  `FillGapsOnly` (`config_plan.rs`'s `ConfigEntry::File` treats "exists" as
  "done" regardless of content). `init_target` already bootstraps the outer
  root correctly itself (`setup::bootstrap(&globals.outer_roots())`) — the
  pre-step was never needed. Fixed by removing it from the script; the two
  already-contaminated fixture sysroots were repaired via `crossdev
  --init-target` (`Sync` policy, force-regenerates). Not an `em` correctness
  bug — a test-script mistake — but a real trap for anyone reaching for
  `em setup` manually before `crossdev --setup` with `--target` already set.
- **Three genuine, independent findings surfaced by this being the first real
  from-scratch closure test**, none blocking the actual task #17 fix:
  1. `sys-apps/acl-2.4.0`'s configure hard-fails on a missing
     `attr/error_context.h` even though its own `DEPEND`/`RDEPEND` never
     mentions `sys-apps/attr` at all — a real, pre-existing Gentoo ebuild gap
     (undeclared implicit dependency) that's dormant in virtually all real
     installs because `sys-apps/attr` is already present from `@system`.
  2. `sys-auth/pambase`'s `dopamd -r stack/.` forwards `-r` as a positional
     arg to `cleanpamd()` (`pam.eclass`), which blindly iterates every arg as
     a filename with no flag-stripping — a real, pre-existing `pam.eclass`
     bug, dormant because its guarding `sed` only runs when `sys-libs/pam`
     ISN'T already installed (true almost nowhere in practice, but true here
     in a genuine from-scratch closure where pam/pambase can build in
     parallel).
  3. ✅ **FIXED, 2026-07-17 (`80e0fd9`) — not a brush bug after all.**
     `sys-libs/readline`'s `src_prepare` (real portage's own "we don't have
     pkg-config yet" bootstrap guess path is scoped to `use prefix &&
     [[ -n ${STAGE} ]]`, which doesn't apply to `em`'s cross/native bootstrap)
     falls through to a real `$(tc-getPKG_CONFIG)` call, which died with
     "command not found" against the absolute path
     `/usr/bin/riscv64-unknown-linux-gnu-pkg-config` — a file confirmed via
     `readlink`/`ls`/`command -v` to not exist anywhere. Initially looked like
     a `brush` PATH-resolution bug (`type -p` returning a false positive);
     **root-caused instead by instrumenting the ebuild directly** (a debug
     build printing `PKG_CONFIG` right before `tc-getPKG_CONFIG` ran):
     `PKG_CONFIG` was **already set** to that dead path *before* the ebuild's
     own logic ever touched it, so real `_tc-getPROG`'s "already set, trust
     it" fast path fired and its own `type -p` PATH-search/bare-name fallback
     never ran at all — `type -p` itself was correct the whole time.
     Traced to `portage-repo/src/build/shell.rs`'s cross-toolchain-selection
     block: it gates all 12 tool vars (`CC`/`CXX`/…/`PKG_CONFIG`) on a single
     check that `${chost}-gcc` exists, then set every var unconditionally
     from that same assumption. The other 11 are built by crossdev's own
     toolchain steps alongside gcc, so they genuinely exist whenever gcc
     does — but nothing `em` builds ever creates a `${chost}-pkg-config`
     wrapper (real crossdev relies on a separately-installed
     `cross-pkg-config` this project doesn't reproduce), so `em` was setting
     `PKG_CONFIG` to a promise it never keeps. Fixed by verifying each tool's
     own existence instead of trusting the gcc-only gate (new test:
     `cross_toolchain_selection_skips_pkg_config_when_wrapper_missing`).
     **Verified live**: `sys-libs/readline` now merges cleanly, and a full
     `sys-apps/systemd-utils --emptytree` re-run gets all the way through
     `sys-libs/glibc`'s own rebuild with no new pkg-config failures anywhere
     — only the two already-documented acl/pambase bugs above remain.
     **Closed the underlying gap for real, same session (`5a11f13`,
     corrected `6df928e`)**: `80e0fd9` only stopped `em` from lying about
     `PKG_CONFIG` — packages that genuinely need a working
     `${CTARGET}-pkg-config` still had nothing. Added **`em select
     pkgconf`**, a new select module creating the `<CTARGET>-pkg-config`
     wrapper real crossdev provides. First cut (`5a11f13`) was just a
     symlink to the chosen backend — **caught as insufficient**: real
     crossdev's own `cross-pkg-config` script does real work beyond
     forwarding the call (self-derives `PKG_CONFIG_SYSROOT_DIR` from
     `ROOT`/`SYSROOT`/`ESYSROOT` at invocation time; probes the ABI-correct
     `libdir` instead of hardcoding `lib64`/`lib`; sets
     `PKG_CONFIG_SYSTEM_LIBRARY_PATH`/`_INCLUDE_PATH` +
     `PKG_CONFIG_FDO_SYSROOT_RULES` so pkgconf suppresses redundant `-I`/
     `-L` for paths the cross-compiler already searches by default;
     sanitizes an inherited `PKG_CONFIG_PATH`; sanity-checks the output for
     leaked host `-I`/`-L` paths — the exact bug class already documented
     for `net-libs/libtirpc`). `6df928e` replaced the symlink with
     `WRAPPER_TEMPLATE`, a close adaptation of that real script, with only
     the resolved backend path baked in per target — the one piece
     genuinely specific to this wrapper. Still no env.d/versioned-profile
     state needed (unlike `compiler`/`binutils`): the script itself carries
     all the state, read back by `show`/`list` via its own
     `REAL_PKG_CONFIG=` line. Wired into the existing gcc-activation
     `post_step` (`activate_toolchain`/`activate_native_toolchain`) so a
     plain `crossdev --setup`/`toolchain --setup` leaves a working wrapper
     behind with no extra manual step; idempotent (never clobbers a
     deliberate `em select pkgconf set` choice). **Verified live
     end-to-end**: the generated script correctly suppresses redundant
     `-I`/`-L` for a real riscv64 sysroot's `zlib.pc` (matching real
     crossdev's own behavior exactly, confirmed by reading the real
     `/usr/bin/cross-pkg-config` script on this host), and works invoked
     *standalone* (just `SYSROOT`/`ESYSROOT`/`CHOST` set, no `em`-managed
     phase environment needed) — plus a plain `crossdev --setup` re-run
     recreates the wrapper automatically after it was removed.
     **Second correction, same session (`8b080a9`)**: `6df928e` still
     wrote a full rendered copy of the script per target — real crossdev
     instead ships *one* `cross-pkg-config`, symlinked per target, deriving
     `CHOST` from `${0##*/}`. Matched that shape: `em-cross-pkg-config` is
     now written once per root, `<CTARGET>-pkg-config` is a plain symlink
     to it, and the backend choice is shared across every target under
     that root (a host-tool decision with no reason to vary per target) —
     `select pkgconf set` deliberately always rewrites the shared script
     (affecting every configured target's symlink), while auto-activation
     only creates the symlink + shared script if missing. Verified live:
     both manual `set` and `crossdev --setup`'s automatic activation
     produce the shared script + symlink correctly; new test confirms a
     second target reuses the first's backend choice instead of re-picking
     a default.

**Net**: task #17 (the BROOT/VDB conflation bug) stays ✅ closed — today's run
is the first real proof it holds under an actual from-scratch cross build,
not just `-p`/preflight. Full `sys-apps/systemd-utils` completion is now
blocked by the three independent findings above, tracked separately.

## Stage building (the active goal: a real stage3)

- ⚪ **`em crossdev` needs a GCC version/slot pin flag** (superseded by the cross-sysroot spec: 9164f462, 4a8da4a9) (real crossdev's
  `--gcc VERSION`) — found 2026-08-24 auditing whether `em` can replace
  real `crossdev`/`emerge` in `~/Sources/crossdev-stages` (bootable board
  images, separate project). Everything else in that audit (`--ex-pkg`
  host-branch placement, target-profile-aware `stages --stage1`, no
  merge-usr gap since that's ebuild/profile-driven either way) already
  matches or beats the status quo — this is the one real `em`-side gap.
  [[crossdev-gcc-version-flag]]
- 🟡 **`PKG_CONFIG_SYSROOT_DIR`/`PKG_CONFIG_LIBDIR` leaked from the
  sysroot make.conf into `econf_build`'s native sub-configure**, breaking
  any cross build of `dev-lang/python` — found and fixed for bare
  `--target` 2026-08-26 (live-verified); `--prefix`/`--local` still
  blocked on two unrelated bugs found testing this fix's topology impact.
  [[crossdev-pkg-config-sysroot-leak]]
- 🔴 **`cross-*/gcc` can't find target libc headers under `--prefix`**
  (gcc stage2's own `--with-sysroot`/native-system-header-dir
  configuration, unrelated to pkg-config) — found 2026-08-26 testing the
  above. [[crossdev-prefix-gcc-header-dir]]
- ✅ **`dev-perl/Module-Build` fperms failed under `--local`** during
  crossdev toolchain bootstrap (perl-module.eclass installed to bare
  `${D}`, `fperms` resolves against `${ED}`) — an upstream Gentoo eclass gap,
  closed upstream: `perl-module.eclass` now passes `--prefix "${EPREFIX}"/usr`
  (tree of 2026-11-06). No `em` fix needed.
  [[crossdev-local-perl-module-eprefix]]
- ✅ **`dev-python/flit-core` sysroot path doubling under `--local`** —
  `root_vars` exported SYSROOT equal to EPREFIX; fixed in addb6cbc with a
  unit test, not re-run live. [[crossdev-local-python-sysroot-doubling]]
- ✅ **`stages --stage1` into a disposable board `--root` couldn't find
  the crossdev toolchain's own libc headers — fixed and live-verified
  2026-08-27.** Root cause: the board-root decoupling (re-landed
  properly this time) had set `Roots::base` to the board root instead
  of the toolchain sysroot, so `build_sysroot()` (`None` when `base ==
  target`) silently dropped the toolchain from the compiler's build
  context. Fixed by keeping `base` as the sysroot unconditionally and
  solving the installed-view VDB-union problem this could reopen via
  `Roots::with_target_only_installed_view()` instead (the same
  mechanism already used for native toolchain bootstrap under
  `--local`/`--prefix`) — not by corrupting `base`. Live-verified: the
  exact `sys-libs/zlib` objects that failed before now compile clean;
  the board `stage1` run got 12 packages further (15/97, up from a
  dead stop at 2/97) before hitting an unrelated new bug.
  [[crossdev-stage1-board-root-header-search]]
- 🟢 **`sys-libs/readline` can't find `ncursesw` in a board `--root`
  stage1 — fully fixed and live-verified 2026-08-27.** Found continuing
  that same board `stage1` run once unblocked. The pkg-config-layer fix
  (`em-cross-pkg-config` unions `PKG_CONFIG_LIBDIR` across `ROOT` and
  the toolchain sysroot) landed first but was defense-in-depth, not the
  real fix — the actual cause was one level down: real Portage
  double-plans a `DEPEND` provider into the toolchain sysroot as a
  second merge-list entry (PMS table 8.2), confirmed against a real
  `crossdev`/`cross-emerge` control run; `em`'s solver never did this.
  Fixed with a new `MergeRoot::Base` + `portage_resolve::base_copies`
  (sibling to the existing `host_copies`), wired through both plan
  generation and merge execution (`ee8339c`/`48e0fb3`). Live-verified:
  `libncursesw.so`/`libtinfow.so` now land in the toolchain sysroot and
  `readline` links successfully. [[crossdev-stage1-readline-ncursesw-pkgconfig]]
- 🟡 **`em`'s autounmask never discovers a masked candidate buried
  multiple hops deep in a compound solve failure** — found and root
  caused 2026-08-24, same audit, testing `--ex-pkg
  sys-devel/clang-crossdev-wrappers`. `em crossdev` correctly reaches
  for the newest version and writes an unmask for it (intended — matches
  real crossdev). The real gap: a transitive dependency 3 hops down
  (`llvm-core/clang-common`, on the exact pre-release point version
  `clang:23` needs) genuinely ships with no `KEYWORDS=` at all upstream,
  and `em` hard-fails with zero autounmask suggestion, verified
  byte-identical across 5 repeated `--autounmask-write` passes. Traced
  to two disconnected mechanisms: `PubGrub`'s `choose_version`
  (`portage-atom-pubgrub/src/provider/solve.rs`) returns `None` when the
  keyword/mask-*accepted* candidate set for a requested range is empty
  (candidates are pre-filtered upstream in `Adapter::versions_for`,
  `portage-resolve/src/repo.rs`) — a hard PubGrub failure with no
  autounmask hook at all; the only existing autounmask-discovery
  mechanism, `find_autounmask_candidates`, only ever inspects
  `DroppedDep` entries (softly-dropped optional deps), never a hard
  solve failure.   **Fix implemented + live-verified 2026-08-25** (after Opus review +
  Luca's design decisions): widened candidate supply at
  provider-construction, tiering accepted > tagged-release > tagged-live
  in `choose_version`, `Choice`/`SlotChoice` branch demotion via tag
  propagation, two-phase solve (strict first; widened retry only on
  failure), post-solve scan of tagged selections merged into the
  autounmask report. Widening arms on crossdev flows: an active
  `--target` or any requested `cross-*` atom — deliberately not the
  user-facing `--autounmask` flag. Persistence is invocation-mode-gated,
  every subcommand alike (`DepgraphOpts::autounmask_persist`): `-p`
  never writes, `-a` writes on confirm, real runs write unconditionally;
  widened entries persist slot-scoped (`cat/pkg:SLOT **`) and never
  block the merge or the exit code. **Live-verified end to end
  2026-08-25**: full `crossdev --setup` (6 steps, real gcc/glibc builds)
  plus `--ex-pkg clang-crossdev-wrappers` — wrapper merged, 38/46 ok,
  all 8 failures are separate bugs ([[i586-full-run-findings]]: brush
  `declare -I` gap breaking git → cascading live-git ebuilds; upstream
  libjpeg distfile rot). Related: [[mask-consolidation-maint-tool]]
  (cleanup tool + override warning — a widened write silently cancelled
  crossdev-stages' own llvmgold workaround mask).
  [[autounmask-cascading-fresh-slot-vs-version-pin]]

- ✅ **`toolchain_plan`'s libc-headers-before-gcc-stage1 order broke x86
  glibc configure — fixed 2026-08-24** (`b8c7ea9`, local, **not yet
  pushed**). Found same audit, live Phase 1 pilot (i586/`pentium-mmx`):
  `em --target i586-pc-linux-gnu crossdev --setup` died at the
  libc-headers step (`sysdeps/x86`'s `-Os inlines trunc` check, run
  against the wrong-arch host CC since gcc-stage1 hadn't built yet).
  riscv64 was unaffected (its sysdeps tree never hits that check) but
  the wrong-CC issue was arch-general. Cross branch of `toolchain_plan`
  reordered to match real crossdev's own step order (gcc-stage1 right
  after binutils, headers/libc after that, no separate `--nodeps`
  headers-only pass) — verified with real compiler builds on both i586
  and riscv64. [[crossdev-libc-headers-before-gcc-stage1]]

- 🟡 **Privilege / fakeroot for stage builds.** `sys-apps/util-linux`'s own
  Makefile `chown root:root .../bin/mount` fails unprivileged → blocks
  `sys-apps/portage` → no self-extending base. **v1 landed**: an unprivileged
  building invocation re-execs once under a fakeroost (ptrace+seccomp) umbrella
  session, so chown/setuid succeed and the merge records ownership; the three
  EPERM workarounds are now inert (fakeroost fakes getuid→0). **Validated**:
  `sys-apps/util-linux` merges unprivileged into `stage1-base` (the setuid-`mount`
  chown wall is cleared). ✅ Facet 2 — `fowners` resolves owner names to numeric
  uid:gid against the target passwd/group. ✅ `EM_PRIVILEGE=sudo` backend (real
  root, opt-in). ✅ `EM_PRIVILEGE=hakoniwa` umbrella sketch (userns mapped root,
  `hakoniwa` 1.7.1; not wall-tested yet). ✅ **Per-package `__worker` scoping
  (2026-07-01)**: fakeroost/sudo no longer umbrella the run — the un-wrapped
  parent runs `pretend..compile`, then a wrapped `em __worker` child runs
  install+qmerge(+binpkg) per package (Q6: the ptrace tax stays off the
  compile). Env crosses the process boundary via a variables-only `worker-env`
  dump (needed a brush `$'...'` parser fix, fork `6038e073`); qmerge is
  serialised across workers by an flock on `work_base/.merge.lock`; hakoniwa
  stays an umbrella; `em ebuild … install` keeps the umbrella (no worker seam).
  Validated: baselayout source build, `-b` producer and `-k` binpkg merge all
  through the worker. ✅ **Scoping confirmed live + fakeroost wrap fixed
  (2026-07-02, `f3201cb`)**: a uid/chown probe ebuild caught the worker wrap
  discarding `fakeroot()`'s returned command (silent degrade to `none`);
  full backend matrix now verified (uid/chown/gpkg ownership per phase).
  ✅ **pseudoroot backend (2026-07-02, `37e8d49` + `c6b0ae9`)**:
  `--privilege pseudoroot` = LD_PRELOAD fake root, worker-scoped like
  fakeroost, no ptrace tax; phase env passes `LD_PRELOAD`/`PSEUDOROOT_*`
  through exported. The two blocking pseudoroot bugs (supervise-marker env
  leak into the child + uid/gid default clobber) shipped fixed in the
  v0.2.0 release. **2026-07-03**: the util-linux gpkg sweep caught a third
  pseudoroot gap — the interposer missed the LFS `stat64` family, so
  bzip2 (ownership-preserving, binds `lstat64`) recorded the real build
  user on every compressed doc/man page (189/588 files); fixed in
  pseudoroot `f3997ea` (fakeroost verified immune — ptrace is
  symbol-agnostic). After that: 0/588 leaks, setuid mount/umount/su 0/0.
  Shipped as **pseudoroot v0.2.1**; workspace pins the tag (`5acb4ce`),
  path patch dropped, doc/man repro green from the plain git dep. Remaining: the
  binpkg/stage tar
  in-session (real `root:root` artifacts — next), fakeroot (system) backend.
  ✅ **`auto` now defaults to pseudoroot over fakeroost (2026-07-05,
  `42d001e`)** — a real riscv64 stage3 `--buildpkg` run hit a rare,
  non-reproducible-in-isolation fakeroost ptrace-supervisor crash
  (`fakeroost: syscall failed: ENOENT`) that silently killed ~1/3 of
  packages' install workers *after* qmerge had already succeeded; switched
  the priority order in `Backend::auto_backend()`. See
  [[stage-build-shakeout]] finding #25.
  **2026-07-03**: resumed the `stage-build-shakeout` @system run under pseudoroot
  — the util-linux wall is confirmed cleared. Found (a) a stale-VDB trap: any
  acct-group/acct-user package merged before a privilege backend existed lies
  about group/user creation (silent eclass no-op, not a failure) — needs
  re-merging, not a code fix; (b) ✅ **hang FIXED**: a `brush` scheduling
  deadlock — any read-side process substitution inside a command substitution
  (`old_groups=$(egetgroups …)` → `while read … done < <(…)` in
  `acct-user.eclass pkg_postinst`) strands the procsub body in a tokio worker's
  non-stealable LIFO slot while the parent blocks on a synchronous pipe read,
  so it never gets its first poll. Fixed with a `yield_now().await` after the
  procsub spawn (`setup_process_substitution`, `brush-core/src/interp.rs`);
  verified end-to-end (`@system` resumed clean, 50/50, 0 failures, no hangs).
  Patch sits **uncommitted** in the `~/Sources/brush` working tree
  (`for-portage-repo` branch) — needs Luca to review/commit/push + bump the
  `Cargo.toml` rev pin. [[stage-build-shakeout]] **Benchmark fakeroost vs hakoniwa
  vs sudo** — the 2026-06-27 stage3 smoke showed fakeroost (ptrace+seccomp, 2 ctx
  switches per `stat`/chown/…) much slower on the gcc bootstrap; if hakoniwa
  (userns, ~no per-syscall cost) lands near sudo it should become the default
  unprivileged backend. **2026-06-28 update**: fakeroost issue #7 fixed on PR #8
  (stat via a seccomp `USER_NOTIF` pool lifts the ceiling ~2.7×, and beats upstream
  `fakeroot` which goes backwards under load) — but a per-syscall tax remains, so
  the plan is to scope fake-root to `src_install`/archive only, not the compile.
  [[fakeroot-privilege-backends]] § Open Q6
  [[stage-build-shakeout]]
- 🟡 **`em stages`** — stage1 (`baselayout` + `packages.build`) → stage3
  (`--emptytree @system`). No stage2 (em builds a fresh toolchain, crossdev
  model). **`packages.build` ingestion + the CLI are done** (2026-07-16 check:
  `ProfileStack::packages_build`/`stage1_packages`, `portage-repo/src/repo/
  profile.rs`, wired into `em stages --stage1` — this line was stale since
  2026-06-26). **The full native pipeline now runs clean end-to-end**
  (2026-07-16, `em-native-0716` sandbox): `toolchain --setup` → `stages
  --stage1` (82 pkgs) → `--emptytree --with-bdeps @system` (140 more,
  including a full `gcc`/`binutils` self-rebuild) — 201 packages, zero real
  failures. See [[stage3-vs-real-comparison]]'s 2026-07-16 entry for the
  exact commands (needs `--autosolve-use` for `app-alternatives` REQUIRED_USE
  picks under `USE="-* build"`, and `--autounmask-write` + a second identical
  run for the `virtual/dev-manager`→busybox[mdev] advisory — both match real
  emerge's own behaviour). What's still genuinely open: building *with the
  ROOT's own `<chost>-gcc` + SYSROOT=ROOT* rather than the host's compiler
  (confirmed still missing both at the `em select` layer and one level deeper
  in the build shell — see [[select-toolchain]]'s 2026-07-16 addendum — this
  run used the host's gcc — matching catalyst's seed-compiler model for
  plain `--root`, which is intentional; `--prefix`/`--local` prefer their own
  toolchain once activated — see `todo/done/select-toolchain.md`); the riscv64
  *cross* stage3 target (`sys-apps/systemd-utils --cross`, "task #17") is
  untested by this run (native only). [[em-stages-and-binhosts]]
- ✅ **`USE="-*"` clear-all** — now honoured across the USE/USE_EXPAND
  incremental merge (profile→globals→conf→env layers) and the shell-state read,
  so catalyst's `USE="-* build"` collapses the closure as expected.
- ✅ **`ACCEPT_LICENSE`/`ACCEPT_KEYWORDS` `-*`** — clear-all now honoured
  (`AcceptLicense::from_tokens` clears allow_all+allowed+denied;
  `AcceptToken::ClearAll` resets the accept decision, global and per-package).
- ✅ **`-*` / ACCEPT_* gaps that were open here are closed** (keep this
  bullet so the historical “remaining gaps” list is not re-opened by mistake):
  - ✅ `package.use` USE_EXPAND colon form (`L10N: -* en`, …)
  - ✅ `ACCEPT_KEYWORDS` `-arch` vs wildcards — Portage-literal token set
    (`43dbd07`); see `todo/done/accept-properties-restrict.md`
  - ✅ `ACCEPT_PROPERTIES` / `ACCEPT_RESTRICT` — done 2026-07-29
  - 🔴 `PORTAGE_CHECKSUM_FILTER` still unimplemented (unrelated)
  - `use.mask`/`use.force` correctly take only per-flag `-` (no `-*`, portage(5))
  [[em-root-characterization]]
- ✅ **Native toolchain activation via `em select` — wrapper fixed 2026-07-17;
  prefix/local PATH prefer + `em active` closed 2026-07-23–25** (see
  `todo/done/select-toolchain.md`). `--root` still uses the host seed
  compiler by design (catalyst model).
- ✅ **`em select` used `roots()` instead of `outer_roots()` everywhere —
  FIXED 2026-07-17 (`75067f1`).** Found live verifying the new `pkgconf`
  wrapper across `--root`/`--prefix`/`--local` (per Luca: "what is important
  is that `--local`/`--prefix`/`--root` work as intended"): a bare `--prefix
  DIR select pkgconf show --target T` reported "not set" even though
  `crossdev --setup` had *just* created the wrapper. Root cause, confirmed
  by debug-printing the resolved `Roots`: clap's derive macro applies a
  `select` subcommand's own `--target` value to *both* that local field
  and the global `Cli::target` (same long name "target", even though only
  the global one has the `-T` short alias) — so `em select <module> ...
  --target T` was silently also setting `Cli::target`, and `roots()`
  treats a non-`None` `Cli::target` as "substitute the sysroot in", which
  `select` never wants (it only means "which target's own config-root
  state", never "merge into this sysroot"). Affected every `select`
  subcommand with its own `--target` option — **`compiler`/`binutils`/
  `linker` had this bug too**, pre-existing since 2026-06-24, not something
  introduced this session; a "control" test against `compiler show`
  happened to report a plausible-looking answer only because this exact
  host has stray real system crossdev artifacts (`/etc/env.d/gcc/config-
  riscv64-unknown-linux-gnu`) that coincidentally matched. Fixed by
  switching every `select::*::run()`/helper from `globals.roots()` to
  `globals.outer_roots()` (which never consults `Cli::target` at all, so
  it's immune regardless of whether the flag-name collision itself gets
  addressed) — `env_d.rs`'s `run_list`/`run_show`/`run_set`, `select/
  mod.rs`'s `config_portage_dir`/`is_prefix_context`, `repos.rs`/`clang.rs`
  (no `--target` of their own, but fixed for the same underlying reason),
  and `pkgconf.rs`. Verified live across all three topologies: `--root`
  unaffected (still correctly requires `--config-root` for a bare
  invocation, matching real eselect), `--prefix` now resolves correctly
  without `--config-root` (the broken case), `--local` verified end-to-end
  including a real wrapper execution.
- ✅ **`em stages --stage1 --cross` install-order/preflight bugs — FIXED
  2026-07-03.** Confirmed with real portage (`qdepends`) that the apparent
  `util-linux` ↔ `python` cycle was never real: util-linux's `python? (
  ${PYTHON_DEPS} )` doesn't apply with `python` off. Root cause: Level-C
  `--autosolve-use` ceding (`cede_required_use`,
  `portage-cli/src/query/depgraph/repo.rs`) scanned the *whole*
  `REQUIRED_USE` tree for flags to cede whenever *any* clause was violated,
  instead of just the violated clause(s) — util-linux's independently-satisfied
  `python? (...)` got ceded as a side effect of its unrelated, genuinely-violated
  `su? ( pam )` clause, fabricating a phantom `util-linux -> python` DEPEND
  edge that corrupted install order for the whole cluster (which is also
  what produced the "USE-dep conditional-default syntax" symptom below —
  once ordering is fixed, those self-resolve). Fixed by scanning only
  `ru.unsatisfied(&enabled)`'s clauses. Verified: phantom edge gone, order
  correct, real (non-pretend) `em stages --stage1 --cross riscv64...` now
  passes `preflight::check` clean and starts building (gcc underway).
  [[stage-build-shakeout]] finding #15.
- ✅ **Profile/USE vs the releng stage profile — understood, not pursuing.**
  Root-caused: the 5 em-only packages come from an ephemeral,
  catalyst-internal USE override in releng's own private stage spec, not
  from anything in the publicly shipped `::gentoo` profile tree — no profile
  em could point at reproduces it. Not a resolvable em bug. See
  `todo/done/stage3-vs-real-comparison.md`.
- 🔵 cosmetic: glibc post-install `failed to redirect to <root>/etc/hosts` (no
  /etc/hosts in a fresh ROOT). [[em-root-characterization]]
- ✅ **Two concurrent same-filename `Distfile` write races — both fixed
  2026-08-29.** Found during a from-scratch riscv64 `em stages --stage1`
  run: (1) within one `resolve()` call, multiple `SRC_URI` entries for one
  filename (`4fdc0b2`); (2) across independent package-merge tasks sharing
  a `DISTDIR` (a real per-distfile flock, matching portage's
  `FEATURES=distlocks`). A follow-up consolidation idea (fetch the whole
  plan's distfiles once up front instead of per-package) is filed but not
  started. [[distfile-fetch-reliability]] §F.
- ✅ **`--target` sysroot-missing error hints a dead CLI flag — fixed
  2026-08-29** (`7789b34`). [[crossdev-init-target-stale-flag-hint]]
- ✅ **`crossdev --setup -p` can't preview a never-initialized target —
  fixed 2026-08-29** (`51784c8`), via a `SysrootOverride` letting policy
  resolution use the real (soon-to-exist) profile dir + in-memory
  make.conf instead of disk. [[crossdev-setup-pretend-cold-target-gap]]
- ✅ **`crossdev --setup -a` declined still ran the full build — fixed
  2026-08-29** (`0b5a901`), found investigating the item above.
  [[crossdev-setup-declined-ask-builds-anyway]]
- ✅ **`--root` under `--prefix`/`--local` + `--target` — both halves
  fixed 2026-08-29.** `Cli::roots()` in `a427f42` (after `8207e0f` made
  `crossdev --setup`/`--init-target` reject `--root` outright);
  `Cli::outer_roots()` in `36efe05`, implementing an Opus-reviewed plan
  in full — it was 3 broken topologies (`--prefix`, `--local`, and an
  active-local under `--target`), not 1, and the live consequence was
  the woven-in cross-gcc-refresh step re-polluting the board root on
  every stage1 run. Live-verified via a deterministic trigger (fake a
  stale `CURRENT=` slot) — the refresh now correctly plans into the
  prefix. Still open: `regression-matrix.sh`/
  `docs/user/stages-and-testing.md`'s bare `--setup --root` recipe
  needs updating to `--prefix` since it now errors.
  [[crossdev-root-prefix-target-toolchain-anchor]]
- ✅ **`require_root_distinct_from_host` dead under `--target` — fixed
  2026-08-29** (`c309302`). `--prefix P --root P --target T stages
  --stage1` sailed past the degenerate-root check; now correctly
  rejected, live-verified. [[require-root-distinct-from-host-dead-under-target]]
- ✅ **`env_d_dir` host-fallback can double-register a host profile as a
  prefix profile — fixed 2026-08-29** (`11f585e`). Found in the same
  review. [[env-d-host-fallback-double-registration]]
- ✅ **`has_version` piggybacks `cross-*` atoms off the host, but the
  consumer only ever looks under `EPREFIX`** — real `toolchain.eclass`'s
  `--with-sysroot` is always `${PREFIX}/${CTARGET}`, so a host-side
  `has_version` match for a `cross-*` atom (genuine or, as reproduced
  today via stale sandbox VDB state, stale) can never be safely
  consumed. Confirmed root cause + fix identified; a clean sandbox
  confirms the trigger (riscv64 `crossdev --setup --prefix` now
  completes all 6 steps). Pre-existing, unrelated to the `--root`/
  `--prefix` work above. [[crossdev-gcc-stage1-missing-without-headers]] (✅ 2026-09-02)
- ⚪ **package-level profile rules don't follow the crossdev alias
  mapping** (disproven: portage parity, 88c36d4b) — root cause of the ABI_X86 stage1 mismatch below:
  `real_cpn_of` is populated but never consulted, so `package.use`/
  `.force`/`.mask` entries written against the real package (e.g. real
  Gentoo's `features/multilib/package.use.force: sys-libs/glibc
  multilib`) silently don't apply to `cross-*` aliased packages.
  Confirmed live by comparing forced/masked flags on the identical
  package under both identities. Resolve-engine bug, not crossdev- or
  multilib-specific. [[crossdev-stage1-abi-x86-32-multilib-mismatch]]
- ✅ **`CONFIG_SITE` is never exported — board-destined native packages
  can't find `config.site` at all — fixed 2026-08-29.** Two-part fix:
  export `CONFIG_SITE=<build_broot>/usr/share/config.site` in
  `shell.rs`'s per-phase env, *and* add it to `run_phase`'s explicit
  subprocess-export whitelist (setting a shell var isn't enough — the
  first implementation attempt missed the export list, caught by a
  live rerun before landing). Live-verified: riscv64 real `stages
  --stage1` in a fresh sandbox, full 102-package run, `EXIT=0`.
  [[crossdev-config-site-not-found-by-board-packages]]
- ✅ **Remove `--root` from `em crossdev` at the CLI level** — per-applet
  `Topology`/`RootArg` mixins + `Applet::Emerge` + `parse_cli_from`
  (`dfb6a2e`/`960fda6`/`47979fb`); `--root` + `crossdev` is a clap parse
  error in any position; old runtime `bail!` deleted. [[crossdev-remove-root-flag]]

## Merge / build robustness (found in the @system shakeout)

- ✅ **CBUILD=CHOST** (`50081f2`) — python configure "cross" on native `--root`.
- ✅ **fowners non-fatal unprivileged** (`efdeb37`) — pam/eselect.
- ✅ **Merge unlink-before-overwrite** (2026-06-28). Re-merging over an existing
  read-only file (`bash` → `usr/bin/bashbug`, mode 0555) used to `Permission
  denied`: `walk_image` did a bare `std::fs::copy`, which opens the dest
  `O_WRONLY|O_TRUNC` → EACCES. Now unlinks the dest first (portage's behaviour),
  so the copy creates a fresh file (needs only directory write perm). Validated
  e2e: re-merge over `-r-xr-xr-x` files succeeds. [[stage-build-shakeout]]

## Distfile fetcher [[distfile-fetch-reliability]]

- ✅ **GENTOO_MIRRORS from make.globals** (`e0bae58`) — mirror fallback existed but
  the list was empty (never read make.globals).
- ✅ **Mirror filename-hash layout** (`distfile-fetch-reliability` C.4) — modern
  hashed-layout mirrors (`distfiles/<blake2b>/...`) honoured; flat path kept as a
  legacy fallback.
- ✅ **sourceforge HTML body rejected** (C.5) — a 2xx with `Content-Type: text/html`
  is treated as a fetch failure and the next URL is tried.
- ✅ **Corrupt partial refetched** (C.3) — resume only a size-plausible partial; on
  any verify failure discard + one fresh non-Range download.
- ✅ **Success-after-fallback registered** (C.2) — the per-distfile URL loop
  early-returns `Ok(Downloaded)` on the first success.
- ✅ **Computed `SRC_URI` (facet A) — DONE** (`2965fa2`, 2026-06-15). Global-scope
  loop/array-join construction (bash's `${my_urls[*]}`, the `bash53-001..015`
  patch loop) is evaluated correctly: the fetch phase reads `SRC_URI` from the
  already-sourced live shell via `is_phase_sourced`, not by re-sourcing. The
  original bug was re-sourcing no-op'ing eclasses (their include guards fire on
  the second pass) and dropping global-scope effects — leaving SRC_URI stale/empty.
  Verified: `em ebuild bash-5.3_p15.ebuild fetch` computes the full SRC_URI
  (tarball + 15 patches). Empty SRC_URI remains a legitimate state (84 meta/virtual
  ebuilds have `SRC_URI=""`), so no fail-fast on empty.
  - **The same gap turned up again in `run_merge` 2026-08-05, fixed in
    `0a1f6b4`.** `run_merge` (unlike `run_fetch`) called `source_ebuild`
    unconditionally, without checking `is_phase_sourced` first — re-emerging
    `sys-devel/binutils` wrote a VDB `IUSE` file missing `verify-sig` (from
    `inherit verify-sig`'s plain `IUSE="verify-sig"` assignment), even
    though the pre-merge dependency plan and `em regen`'s own md5-cache both
    correctly include it. Fixed the same way `run_fetch` already was: check
    `is_phase_sourced` first. New regression test in
    `portage-repo/src/build/shell/tests.rs`.
- ✅ **`em select mirrors` — DONE.** `list`/`show`/`set` with `--country`/`--region`
  filters; mirror list from Gentoo's XML API (`portage_distfiles::MirrorList`),
  writes `GENTOO_MIRRORS` to make.conf. `select/mirrors.rs`.

## Binhosts (fast stage3/stage4) [[em-stages-and-binhosts]]

- ✅ Producer: **`em -b` GPKG writer — DONE** (2026-06-28). New **`portage-binpkg`**
  crate (published `0.1.0` on crates.io) with the GLEP 78 writer (`write_gpkg`):
  container = plain tar `<PF>/gpkg-1` → `metadata.tar.zst` → `image.tar.zst` →
  `Manifest`, image via `tar --xattrs` pax (caps/devnodes), metadata = the VDB dir,
  `DATA … SHA512 … BLAKE2B` Manifest. `-b/--buildpkg` wired after qmerge (in the
  privilege session). **Validated: host portage reads, Manifest-verifies, and
  decompresses em's gpkg.** VDB enrichment 16→30 fields (PF, CHOST/C*FLAGS, FEATURES,
  INHERITED, DEFINED_PHASES, repository, NEEDED/NEEDED.ELF.2/REQUIRES/PROVIDES via
  the `object` ELF scan, the `.ebuild`). Format spec in
  [[fakeroot-privilege-backends]].
  - *VDB field follow-ups (down-scoped after investigating portage source):*
    `REPO_REVISIONS` is **not** a per-package VDB field — it is the repo
    git-revision-at-build-time, needs sync-history infra em lacks (the global
    `/var/lib/portage/repo_revisions`, which `emaint revisions` purges) → deferred.
    `IUSE_EFFECTIVE` is real but needs profile USE_EXPAND/arch plumbing the merge
    path doesn't thread → follow-up, not blocking.
- ✅ **GPKG metadata reader (`read_metadata`) + `em maint binhost` `Packages`
  index — DONE** (2026-06-28). `read_metadata` extracts a container's inner
  `metadata.tar.<c>` and returns the flat VDB field map (skips
  `environment.bz2`/the copied `<PF>.ebuild`). `em maint binhost` walks `PKGDIR`
  for `*.gpkg.tar`, reads each, and writes the `Packages` index in portage's
  `binarytree` format (sorted header + sorted per-CPV entries, `DESC`/`REPO`
  translations, `BUILD_ID`, container `MD5`+`SHA1`+`SIZE`+`MTIME`). **Validated
  against host portage: `binarytree.populate()` parses em's `Packages`, indexes
  the cpv, resolves SLOT/DESC/REPO/USE, zero invalids.** Commits `1b46a62`
  `413364f`.
- ✅ **`-k`/`--usepkg` local binpkg reuse — DONE & validated e2e.** The validity
  check (version matches by cpv lookup; USE restricted to the package's IUSE must
  match the desired USE — portage's `_match_use` bug-#453400 rule, so a stale-USE
  binpkg is rebuilt) + `BinpkgIndex` (reads the `Packages` index, scans PKGDIR as
  fallback) + `merge_binpkg` (extracts the image post-clean, runs only `qmerge`).
  `portage_binpkg::extract_image` added. **Validated end-to-end**:
  `em -b sys-apps/gentoo-functions` (build) → `em -k` into a fresh root merges
  byte-identical payload (matching md5sums, populated CONTENTS, no compilation).
  Commits `434ab22` + `5c74a01` (the latter fixed run_inner's clean wiping the
  pre-extracted image). [[em-stages-and-binhosts]]
- ✅ **`-g`/`--getbinpkg` remote consumer — DONE & validated e2e.** Transport
  (`portage_distfiles::fetch_index` — `Packages.gz` then `Packages`, gzip) +
  `fetch_binpkg` (streamed download via `.partial` rename). `RemoteBinpkgIndex`
  (same `use_compatible` rule, resolves to a download URL). `portage_binhosts`
  reads `PORTAGE_BINHOST`. Merge loop: `-g` implies `-k` (local overrides
  remote), `-G` is binpkg-only (no source fallback). **Validated**: served
  `Packages`+gpkg over http, `em -g` merged byte-identical payload; `-G` with no
  matching binpkg refuses to build. Commit `311d0f1`.
  - ✅ **`binrepos.conf`** (modern format) — DONE (2026-07-15). `portage_binhosts`
    now reads `binrepos.conf` (global defaults, then
    `${PORTAGE_CONFIGROOT}/etc/portage/binrepos.conf`, either a file or a
    directory of `*.conf` files) and combines it with legacy `PORTAGE_BINHOST`
    in real portage's own priority order (`BinRepoConfigLoader`/`bintree.py`:
    ascending sort by `(priority, name)`, then reversed for consumption —
    verified against the real source, not assumed; for a plain
    `PORTAGE_BINHOST` list with no `binrepos.conf` the double-reversal cancels
    out to the original left-to-right order). New `BinRepoEntry` type
    (`name`/`sync_uri`/`frozen`/`verify_signature`); `frozen`/
    `verify_signature` are parsed and carried but not yet *enforced* (need the
    still-open local-index-cache and GPG-verify items below, respectively).
    Shared a generic single-level INI-section parser
    (`portage_repo::ini::{collect_conf_files, merge_sections}`) out of
    `ReposConf`'s own implementation rather than duplicating it. 8 new unit
    tests (the priority/reversal algorithm, dedup against an explicit
    section's `sync-uri`, missing-`sync-uri` skip, case-insensitive
    `frozen`/`verify-signature`, plus one real-file-on-disk integration test
    through the actual `portage_binhosts` entry point, not just the pure
    combining core). No `%(VAR)s` interpolation and no `[DEFAULT]`-section
    inheritance — same simplification `ReposConf` already makes for
    `repos.conf`, no configured value observed in practice needs either.
  - ✅ **`URI` header BASE_URI override** — DONE 2026-07-18.
    `RemoteBinpkgIndex::new` prefers the index header `URI` over the configured
    `sync-uri` (Portage `bintree.py`: `header.get("URI", base_url)`).
  - ✅ **Auto-reindex after `-b`/`-B`** — DONE 2026-07-18. `write_binpkg` calls
    `index_pkgdir` after each GPKG so `-k`/`-g` see new containers without a
    separate `em maint binhost`.
  - ✅ **`em stages` default `--buildpkg`** — DONE 2026-07-18.
    `with_buildpkg(args.merge_flags.clone())` on the stage1 path so
    each stage run seeds PKGDIR (catalyst/crossdev-stages model).
    (The old dual-copy `merge_merge_flags_with` wrapper was deleted 2026-08-30.)
  - ✅ **CHOST gate on reuse** — DONE 2026-07-18. `find_reusable` rejects a
    binpkg whose `CHOST` differs from make.conf/env CHOST (either side empty
    skips the gate). Not full ABI/PROVIDES matching.
  - ✅ **Remote-index freshness** — DONE. `portage_distfiles::fetch_index` now
    takes an `if_modified_since: Option<&str>` and returns an `IndexFetch`
    enum (`NotModified` | `Fresh { text, last_modified }`), sending
    `If-Modified-Since` and recognizing HTTP 304 on both the `.gz` and plain
    `Packages` code paths. `portage-distfiles`'s `binhost_cache` module
    (`fetch_index_cached`, **relocated from `portage-cli` 2026-07-15** —
    it only needed `sync_uri`/`frozen`/`eroot`, not `&Cli`, so it now lives
    next to the `fetch_index` it wraps) implements real portage's exact
    decision tree from
    `bintree.py::_populate_remote_repo`: a local cache at
    `${EROOT}/var/cache/edb/binhost/<host>/<url-sha256>/Packages` carries
    `TIMESTAMP` (server generation time, echoed back as the next
    `If-Modified-Since`), `DOWNLOAD_TIMESTAMP` (our last fetch/revalidation),
    and `TTL` (freshness window). `frozen` or a live `TTL` skips the network
    entirely; otherwise a conditional GET either revalidates (304, cache
    kept, `DOWNLOAD_TIMESTAMP` bumped) or returns fresh content (cached,
    `TIMESTAMP` backfilled from the response's `Last-Modified` if the index
    itself didn't carry one). A fetch failure with a stale local cache falls
    back to it with a warning rather than failing the whole `--getbinpkg`
    run. `merge/mod.rs`'s `-g`/`-G` fetch loop now calls
    `fetch_index_cached` per configured binhost instead of the raw
    unconditional fetch. Covered by unit tests (header parse/write, cache
    path derivation) plus a hand-rolled TCP mock-server integration test
    (`portage-distfiles/tests/conditional_fetch.rs`) proving a real
    `If-Modified-Since` round trip surfaces as `NotModified`.
  - ✅ **gpkg GPG signature verify — DONE 2026-07-23.** `FEATURES=binpkg-request-signature`
    / `binrepos.conf`'s `verify-signature=yes` now actually enforced (native
    `pgp`-crate OpenPGP, no gpg subprocess) — see `todo/fakeroot-privilege-backends.md`.
  - ✅ **`-K`/`--usepkgonly` enforcement** — local-only binpkg mode, no source
    (`merge/mod.rs`: `enforce_no_source = usepkgonly || getbinpkgonly`). Symmetric
    to `-G`.
  - 🟡 **Build-env / multi-march binpkg identity.** **Partial (vibe 2026-07-19):**
    multi-instance index (`cpv → Vec`), sokgi `build_env_key`
    (CFLAGS/CXX/LD/RUST), gate in `find_reusable`, prune by
    `(cpv, chost, key)`, per-entry CHOST/CFLAGS from entry make.conf.
    **Still open:** per-entry/host PKGDIR dual index (S1/S4), max-BUILD_ID
    among matches, header parse harden, RUSTFLAGS in VDB, key strictness
    (full hash vs ISA-subset). Design + residual: [[binpkg-subtargets]].
- ✅ **`em maint binpkg` tooling** — DONE. `em maint binpkg {verify,list,prune}`,
  an em-only extension (no real `emaint` module covers this; its own `emaint
  binhost` only regenerates the index). `verify [--fix]` recomputes each
  indexed container's size/MD5/SHA1 and compares against the `Packages`
  index's recorded values (the same size-then-digest order as
  `_emerge/BinpkgVerifier.py`), reporting ok/corrupt/missing counts; without
  `--fix` a corrupt/missing binpkg fails the run (script-checkable), with
  `--fix` corrupt containers are quarantined (renamed `<file>.corrupt`) and
  the index is regenerated so missing/corrupt entries drop out. `list` prints
  a cpv/build-id/size/path table over the index. `prune [--dry-run]` collapses
  leftover multi-`BUILD_ID` containers for the same cpv down to the newest one
  (em's own reuse model keeps at most one instance per cpv — see the
  `binpkg-multi-instance` note above) and reindexes; this is *not* a full
  `eclean-pkg` port (no installed-set/age/size pruning — gentoolkit isn't
  installed on this host to verify parity against, and no confirmed gap
  depends on it). `verify`/`list`/`prune`'s core logic takes `pkgdir`/`chost`
  directly (not `&Cli`), so all three are covered by real-gpkg-container
  integration tests seeding containers via `portage_binpkg::write_gpkg`,
  corrupting/duplicating/removing them, and asserting the reported outcome —
  this caught a real bug pre-merge (`Utf8Path::with_extension` only replaces
  the last `.tar` of `.gpkg.tar`, silently producing
  `foo.gpkg.gpkg.tar.corrupt`; fixed to a plain string-append).
  **Relocated (2026-07-15):** this logic, plus the `Packages` index
  parser/writer and `BinpkgIndex`/`RemoteBinpkgIndex` USE-reuse matching that
  used to live in `portage-cli/src/binpkg.rs`/`maint/{binhost,binpkg}.rs`,
  moved into the standalone `portage-binpkg` crate (`index`/`scan`/`regen`/
  `maint` modules) — it has no `&Cli`/fork dependency, so it belongs with the
  GPKG reader/writer it already builds on rather than in the CLI crate.
  `verify`/`list_index`/`prune` now return structured reports instead of
  printing; `portage-cli/src/maint/binpkg.rs` is a thin formatter over them.
  `portage-cli/src/binpkg.rs` keeps only what genuinely needs `&Cli`
  (`PKGDIR` resolution, `binrepos.conf`/`PORTAGE_BINHOST`).
- ✅ **Library-relocation pass, round 2 (2026-07-15):** a full survey of
  `portage-cli/src` for logic with no real `&Cli` dependency found a much
  bigger candidate (`query/depgraph/*`, 8.5k lines, effectively zero `Cli`
  coupling — see the dedicated `portage-resolve` entry below for where it
  actually belongs, corrected from an initial too-hasty "portage-solver"
  guess) plus the build/merge engine
  (`ebuild.rs`/`merge/mod.rs`/`postprocess.rs`/`elfscan.rs`) as future,
  larger-effort moves. This round did the small, mechanical ones:
  `use_flags.rs`'s USE add/remove algorithm → `MakeConf::apply_use_changes`
  (`portage-repo`, alongside the `MakeConf` it edits); `package_env.rs`
  (whole file, pure) → `portage_repo::env_files_for`; `binhost_cache.rs` →
  `portage_distfiles::fetch_index_cached` (decoupled from the CLI-only
  `BinRepoEntry` type — takes `sync_uri`/`frozen` directly now). All test
  coverage moved with the logic (portage-repo +9, portage-distfiles +6,
  portage-cli −12 tests), plus a live smoke test of `em use --add/--remove`
  against the real release binary. `search.rs` was surveyed too but turned
  out to be presentation logic (terminal color/formatting via `anstream`/
  `style.rs`) tightly interleaved with its matching logic, not a clean
  mechanical move — deferred, would need a real pure/display split first.
  `elfscan.rs` (~210 lines, zero `Cli`) was also considered for
  `portage-vdb` since its output fields map onto `MergeSpec`'s by name —
  rejected: that's just a shared naming convention, not a real code
  dependency (`elfscan.rs` doesn't use `portage-vdb` at all), and it would
  saddle an otherwise-lean crate with the `object` crate's ELF/COFF/PE
  parsing for no functional reason. Left in `portage-cli` pending a fuller
  audit of what else might want `object`-based binary parsing (QA checks,
  a `revdep-rebuild`/`scanelf` workalike, …) so the crate boundary can be
  decided once, not piecemeal.
  Also found live, and **fixed same session**: `em use`/`em pkg
  {use,keywords,mask,env} add` all panicked on `--help` or any invocation in
  debug builds — clap's own `-a`/`--add` short flag collided with the
  global `-a`/`--ask` flag (pre-existing, confirmed present 10+ commits
  back). Root cause wasn't the short-letter collision itself but that
  `--ask` was `global = true` on `Cli` at all: unlike `--pretend`/`--root`/
  `--privilege` (genuinely meaningful everywhere), `--ask` only means
  anything to a merge-shaped command, so `global` inherited it into every
  config-editing subcommand's argument set whether or not that subcommand
  read it. Fix: moved `ask` into the existing `MergeFlags` mixin (already
  flattened into merge-shaped applets, not `Cli`) instead of a bare `global`
  field — `use`/`pkg *` no longer
  advertise or accept `--ask` at all, and the real consumers
  (`emerge.rs`'s bare-atom flow, `crossdev/config_plan.rs`'s config-write
  confirm) read the already-merged value. `--pretend` stayed global
  (genuinely broad, no collision found). Verified live: `em use --help`/
  `em pkg use --help` no longer panic in a debug build, `-a`/`--ask` still
  parses both before and after `crossdev`, full workspace test suite green.
- ✅ **`query/depgraph/*` → `portage-resolve` (staged migration, complete 2026-07-16)**
  — a second opinion (Fable, 2026-07-15) on the round-2 survey's too-hasty
  "belongs in `portage-solver`" guess found that's structurally wrong:
  `portage-solver`/`portage-atom-pubgrub` are both published crates with
  deliberately lean, publishable dependency sets, but the depgraph code
  needs `portage-repo` (unpublishable — brush git fork), so folding it into
  either would make a published crate unpublishable. Verdict: a **new,
  currently-unpublished-in-practice crate `portage-resolve`** sitting
  between `portage-atom-pubgrub`/`portage-repo`/`portage-vdb` and
  `portage-cli` — the resolution/policy compute layer (repo-fact adaptation,
  USE/keyword/mask policy, root-aware post-solve trimming, plan assembly),
  no clap/anstream dependency enforced at the boundary. **The crate now
  exists** (`portage-resolve`, placeholder `v0.0.1`, published to
  crates.io to reserve the name — empty, nothing moved yet).
  Per-file disposition (full detail in session transcript/Fable's report,
  not duplicated here): moves — `repo.rs`, `force_mask.rs`,
  `effective_use.rs`, `use_env.rs`, `installed.rs`, `conflicts.rs`,
  `subslot.rs`, `root_aware.rs`, `bdepend_trim.rs`, `depend_trim.rs`,
  `host_copies.rs`, `required_use.rs`, `download_size.rs`, `c7.rs`, most of
  `package_use.rs`, plus (outside the directory) `bdepend_avail.rs` and
  **`cli::Roots` itself** (moved, not mirrored — it's already portable, and
  duplicating its correctness-sensitive `satisfaction_root` policy table
  across two types would repeat this project's own "near-identical concepts
  drift" failure mode). Stays in `portage-cli`: `output.rs` (pure anstyle
  rendering, same precedent as `search.rs`), `autounmask.rs`, `package_use
  .rs`'s `report()`, and `mod.rs` itself for now (genuinely command-shaped:
  prints, writes config, sets exit codes — splitting it further is optional,
  highest-risk, deferred). Surprise finding: `overlay.rs` (204 lines)
  belongs in neither place — it's `portage-repo` territory, and the
  designated first migration slice. Staged order (7 stages, each
  independently green/revertible, ~6-7 sessions total):
  **stage 1 DONE (2026-07-15)** — `overlay.rs` moved to `portage-repo`
  verbatim (`overlay_entries`, made `pub`; its two helpers stay private to
  the new module). Sole caller (`repo.rs`'s `load_repos`) updated to
  `portage_repo::overlay_entries`. No unit tests existed for this file, so
  live-verified against a real overlay on this host instead of a synthetic
  repro (`/var/db/repos/crossdev`, a real crossdev overlay with no
  `metadata/md5-cache`, symlinked package dirs into `::gentoo`): `em -p
  cross-riscv64-unknown-linux-gnu/gcc` resolved correctly through the moved
  `master_cache_entry` symlink-resolution path.
  **stage 2 DONE (2026-07-16)** — `Roots` (struct + impl) moved from
  `portage-cli/src/cli.rs` into `portage-resolve/src/roots.rs` verbatim,
  `pub(crate)` methods bumped to `pub` (`config_root_explicit`,
  `is_overlay`, `is_self_contained_root`,
  `with_own_config_root_if_self_contained`, `satisfaction_root`). Since
  its fields are private and construction now crosses a crate boundary,
  added `with_*` builder methods (one per field, `mut self -> Self`,
  matching the pre-existing `with_own_config_root_if_self_contained`
  idiom) plus two new getters (`broot()`, `is_cross_arch()`) that didn't
  exist before because the impl itself used to reach the fields directly.
  The 3 `#[cfg(test)]`-gated test constructors (`for_test`,
  `for_test_root_with_broot`, `for_test_overlay`, used by 7 other files'
  own tests) became `#[doc(hidden)] pub` instead — `#[cfg(test)]` doesn't
  survive a crate boundary (it's only `true` while *that* crate itself is
  under test). `portage-cli`'s 4 real construction call sites
  (`roots`/`outer_roots`/`base_roots`/`broot`) rewritten from struct
  literals to builder chains; ~15 consumer files across `portage-cli`
  updated from `use crate::cli::Roots` to `use portage_resolve::Roots`
  (mechanical). **Consequence surfaced, not previously concrete**: this is
  the point `portage-resolve` actually gained a `portage-repo` dependency
  (for `Roots::repos_conf`'s `Result`/`ReposConf`), so `publish = false`
  is now set — the placeholder `v0.0.1` on crates.io was the last
  publishable version, exactly as Fable's plan flagged as the eventual
  outcome. Live-verified against the real binary across all four root
  topologies (bare, `--root`, `--target` sysroot substitution against a
  real pre-built `/usr/riscv64-unknown-linux-gnu`, `--prefix`, `--local`)
  — all resolve and plan correctly. Full workspace check/clippy -D
  warnings/fmt/test clean, no tests lost (`portage-cli`'s own lib: 196).
  **stage 3 DONE (2026-07-16)** — `bdepend_avail.rs` (BROOT/within-run
  `BDEPEND` availability checks, `Avail` + its free functions) moved
  verbatim into `portage-resolve`. `entry_satisfied` (previously
  `pub(crate)` for no reason any consumer needed — grepped, only used
  within the file itself) demoted to private; everything else that was
  actually consumed cross-module (`broot_vdb_packages`, `entry_satisfied`
  was the one exception) bumped from `pub(crate)` to `pub`. 5 consumer
  files (`preflight.rs`, `query/depgraph/{bdepend_trim,depend_trim,
  host_copies,installed}.rs`) updated to `use portage_resolve::...`.
  All 18 tests moved with the logic (verified via a `git stash`
  before/after comparison of the exact `portage-cli`-lib + `portage-resolve`
  totals, not just "still green" — 196 before == 178 + 18 after). Live-
  verified `--with-bdeps` across bare/`--root`/`--prefix` topologies
  against the real binary. Full workspace check/clippy -D warnings/fmt/test
  clean.
  **stage 4 DONE (2026-07-16)** — the big one: `repo.rs` (1676 lines —
  `RepoData`/`Adapter`/`AcceptKeywords`/`AcceptLicenses`/`load_repos`/
  `target_package`/`find_autounmask_candidates`/`cpns_for`/`find_cache`/
  `mask_matches`/`is_masked`/…), `force_mask.rs` (`ForceMask`), and
  `effective_use.rs` (`effective_use`/`EvaluatedDeps`/`apply_ceded`) all
  moved verbatim into `portage-resolve`. Nearly every `pub(super)` item
  bumped to plain `pub` (fields too, on `RepoData`/`Adapter`/`ForceMask`)
  since `mod.rs`/`output.rs`/`autounmask.rs` — which stay in `portage-cli`
  and aren't moving until a possible future stage — construct `Adapter`
  via a bare struct literal and read `RepoData`'s fields directly; no
  invariant was being protected by the old `pub(super)`, so this cost
  nothing. `AcceptKeywords::from_global` (a `#[cfg(test)]` helper also
  called from `portage-cli`'s own `c7.rs`/`host_copies.rs` tests) got the
  same `#[doc(hidden)] pub` treatment `Roots`'s test constructors did in
  stage 2, for the same reason.
  **Key simplification that avoided touching ~10 other files' call
  sites**: rather than flat-re-exporting individual names at the crate
  root (the stage 2/3 pattern), `portage-resolve` exposes these as real
  `pub mod repo;`/`force_mask`/`effective_use` module paths. `query/
  depgraph/mod.rs`'s old `mod repo; mod force_mask; mod effective_use;`
  became one line, `use portage_resolve::{effective_use, force_mask,
  repo};` — kept deliberately non-`pub`, matching the old bare `mod`
  privacy level, so every existing `super::repo::X`/`super::force_mask::
  X`/`super::super::repo::X` reference throughout the *other*
  not-yet-moved files (`output.rs`, `autounmask.rs`, `package_use.rs`,
  `download_size.rs`, `required_use.rs`, `c7.rs`, `host_copies.rs`,
  `bdepend_trim.rs`, `depend_trim.rs`, `use_env.rs`) kept working
  completely unchanged — Rust's privacy rule (private item visible to its
  defining module and all descendants) applies transparently through a
  `use`-bound module alias exactly like it did through a real `mod`.
  Confirmed via a real compile, not just reasoning: zero of those files
  needed touching. Test-count accounting done precisely (not just "still
  green"): 178 (`portage-cli`) + 18 (`portage-resolve`) before → 160 + 36
  after — 18 tests moved, none lost (counted `#[test]`/`#[tokio::test]`
  in the 3 moved files directly: 11 + 5 + 2 = 18, exact match). Added
  `tokio` (`macros`, `rt-multi-thread`) as a dev-dependency for
  `#[tokio::test]` in the moved `load_repos` tests, plus `gentoo-core`/
  `portage-metadata` as real dependencies. Fixed ~30 new `missing_docs`
  warnings (`portage-resolve` has `#![warn(missing_docs)]`, `portage-cli`
  doesn't — every newly-`pub` item needed a real doc comment, not a
  rubber-stamp one). Live-verified against the real binary: plain
  resolve, a USE-flag-rich package, `--autosolve-use` (Level-C ceding),
  cross-`*` alias injection (`load_repos`'s in-memory crossdev-symlink
  equivalent), `--with-bdeps` full multi-package resolution, and
  `--autounmask` reporting — all correct. Full workspace check/clippy -D
  warnings/fmt/test clean.
  **stage 5 DONE (2026-07-16)** — `use_env.rs` (profile/`make.conf`/
  `package.*` reading into `UseEnv`), `installed.rs` (VDB-backed
  target/host/sysroot views + `action_tag`), `conflicts.rs` (post-solve
  reverse-dep conflict detection), `subslot.rs` (`:=` slot-operator
  rebuild detection) all moved verbatim. Same visibility-bump treatment
  as stage 4 (nearly every `pub(super)` item and its fields → `pub`,
  since `mod.rs`/`output.rs` — staying in `portage-cli` — construct
  `ProposedPkg`/read `Conflict`/`VdbEntry`/`SubslotRebuild` fields
  directly); one over-broad `pub(super) fn load_dep_list` (only ever
  called within its own file) demoted to private, matching the
  `entry_satisfied` precedent from stage 3. Same module-path trick as
  stage 4 (`use portage_resolve::{conflicts, effective_use, installed,
  repo, subslot, use_env};` in `mod.rs`, replacing 6 `mod X;`
  declarations) — again zero of the other not-yet-moved files
  (`output.rs`, `autounmask.rs`, `package_use.rs`, `download_size.rs`,
  `required_use.rs`, `c7.rs`, `host_copies.rs`, `bdepend_trim.rs`,
  `depend_trim.rs`) needed touching, **except** one `force_mask` binding:
  `mod.rs` itself never names `force_mask::` directly (only holds a
  `ForceMask` *value* from `use_env`), so the bare `use` was flagged
  unused by `mod.rs`'s own lint even though `c7.rs`/`host_copies.rs`
  still reach it via `super::force_mask`/`super::super::force_mask` —
  kept the binding alive with a documented `#[allow(unused_imports)]`
  rather than removing it and breaking those two files. Needed one new
  real dependency (`anyhow`, for `use_env.rs`'s error handling) plus
  `tokio` `macros`/`rt-multi-thread` were already present from stage 4.
  Fixed 18 new `missing_docs` warnings. Test-count accounting: 160 + 36
  before → 145 + 51 after (15 moved: 6+3+0+6 `#[test]`/`#[tokio::test]`
  counted in the 4 files, exact match). Live-verified against the real
  binary: plain resolve (R tag), `--deep` upgrade resolution (U tag),
  and confirmed a real `package.use` entry on this host
  (`cross-riscv64-unknown-linux-gnu/gcc`) is actually applied in the
  resolved USE flags — not just defaulting to empty. Full workspace
  check/clippy -D warnings/fmt/test clean.
  **stage 6 DONE (2026-07-16)** — `root_aware.rs` (`CrossContext`
  detection + `PlanEntry`/`build_plan`/`display_root`), `bdepend_trim.rs`
  (within-run BROOT `BDEPEND` trim, `TrimCtx`), `depend_trim.rs`
  (sysroot `DEPEND` trim), `host_copies.rs` (Tier-1 native-offset host
  build-copies closure walk) all moved verbatim — the `Roots`-consumer
  group. Same visibility-bump rationale as stages 4/5 (nearly every
  `pub(super)` item and its fields → `pub`, since `mod.rs`/`output.rs`/
  `autounmask.rs`/`package_use.rs` — staying in `portage-cli` — construct
  `CrossContext`/`PlanEntry`/`TrimCtx` via bare struct literals and read
  fields directly). Same module-path trick as stages 4/5: `mod.rs`'s
  `use portage_resolve::{...}` line grew `bdepend_trim, depend_trim,
  host_copies, root_aware`, replacing 4 more `mod X;` declarations, with
  zero of the other not-yet-moved files needing touching. New wrinkle
  this stage (first hit in stage 5's `installed.rs`, but affecting all
  4 files here): each of these 4 files, in its OLD home, referenced
  `portage_resolve::Roots`/`portage_resolve::Avail` etc. (correct from
  `portage-cli`'s perspective) — once the file itself moves INTO
  `portage-resolve`, that must become `crate::Roots`/`crate::Avail`;
  fixed on each file with `sed -i 's/portage_resolve::/crate::/g'`
  immediately after the `pub(super)`→`pub` bump, before compiling. Fixed
  9 new `missing_docs` warnings (mostly `TrimCtx`'s remaining
  undocumented fields in `bdepend_trim.rs`, and `PlanEntry`'s 3 fields
  in `root_aware.rs`). Test-count accounting: 145 + 51 before → 135 + 61
  after (10 moved: 3+2+3+2 `#[test]` counted in the 4 files, exact
  match). Live-verified against the real binary: a native `--root`
  offset resolve pulling host build-copies (`net-misc/curl` to a fresh
  `--root`, exercising `host_copies.rs`'s closure walk), a `--target
  riscv64-unknown-linux-gnu` cross resolve (confirming `root_aware.rs`'s
  `Root-aware cross plan: CHOST=... CBUILD=... sysroot=... target=...`
  banner and correct merge destination), and `--with-bdeps` under both
  a `--root` offset (BROOT-satisfied `BDEPEND` edges dropped by
  `bdepend_trim.rs`) and combined with `--target` (both `depend_trim.rs`
  sysroot-`DEPEND` and `bdepend_trim.rs` BROOT trims firing together) —
  all correct. Full workspace check/clippy -D warnings/fmt/test clean.
  **stage 7 DONE (2026-07-16) — final stage** — `required_use.rs`
  (`REQUIRED_USE` violation check) and `download_size.rs` (per-package
  distfile-size computation) moved verbatim, visibility bumped to `pub`
  (both were already fully doc-commented, so zero new `missing_docs`
  warnings this stage — the first stage with none). `package_use.rs`
  **split**: `PackageUseEntry`/`PackageUseLine`/`build_entries`/
  `cosolve_use_deps`/`CosolveOutcome`/`write` (plus their private
  helpers — `ver_str`/`req_targets`/`build_adjacency`/`parse_root_cpns`/
  `build_comments`/`merge_content`) moved into
  `portage-resolve::package_use`; `report()` stays in `portage-cli`'s
  now-much-smaller `package_use.rs`, since it's the one function in the
  file coupled to `anstream`/`output::C_*` (portage-resolve depends on
  neither, deliberately — see the crate doc). Unlike every prior stage,
  `portage-cli`'s `package_use.rs` isn't deleted, just shrunk: it
  re-exports the moved items (`pub(super) use portage_resolve::
  package_use::{PackageUseEntry, build_entries, cosolve_use_deps,
  write};`) so every existing call site in `mod.rs`
  (`package_use::cosolve_use_deps(...)`, `package_use::build_entries(...)`,
  `package_use::write(...)`, `package_use::report(...)`) kept working
  completely unchanged — this is why `package_use` was kept as its own
  local `mod package_use;` in `mod.rs` rather than folded into the
  `use portage_resolve::{...}` aliasing line the other three modules
  joined (a name collision between a local `mod package_use;` and a
  `use portage_resolve::package_use;` in the same scope isn't allowed;
  re-exporting through the local file sidesteps that instead of touching
  every call site). `c7.rs` (`#[cfg(test)]`-only cross-package `[flag]`
  co-solve corner-case spec, CC1-CC7) moved into `portage-resolve` as a
  `#[cfg(test)] mod c7;` in `lib.rs` — it directly exercises
  `cosolve_use_deps`, so it could only move once `package_use.rs`'s
  split (above) put that function in `portage-resolve` too; its own
  `super::force_mask`/`super::repo`/`super::package_use` references
  became `crate::force_mask`/`crate::repo`/`crate::package_use`. Fixed
  the same self-referential-path pattern as stage 6 in all four moved
  files (`super::repo::RepoData` → `crate::repo::RepoData` etc. in
  `package_use.rs`'s `cosolve_use_deps`/`req_targets` signatures).
  Test-count accounting: 135 + 61 before → 128 + 68 after (7 moved, all
  from `c7.rs`'s 7 `#[test]` fns — `required_use.rs`/`download_size.rs`/
  `package_use.rs` carried no tests of their own, exact match). Live-
  verified against the real binary: `-pv` on an already-installed
  package (0 KiB, confirming `download_size.rs`'s already-fetched
  short-circuit) and on an uninstalled one (correct non-zero per-package
  sizes and total), and `-p --autosolve-use www-client/firefox` — a real,
  large co-solve producing a correct multi-entry "USE changes are
  necessary" block with full required-by dependency chains, exercising
  the moved `build_entries`/`cosolve_use_deps`/`report` path end-to-end;
  `required_use::find_violations` runs unconditionally on every one of
  these real resolves (returning clean each time, as expected) and
  didn't crash or misbehave in any of them. Full workspace check/clippy
  -D warnings/fmt/test clean.
  **This closes Fable's 7-stage `query::depgraph` → `portage-resolve`
  migration plan.** Deliberately left in `portage-cli` (per that plan,
  not revisited this arc): `mod.rs` itself, `output.rs`, `autounmask.rs`
  — the optional `mod.rs` compute/render split is deferred until a
  non-CLI consumer of the resolve layer actually appears.
- ✅ `em stages`/`crossdev`/`toolchain --setup` force `--buildpkg` on
  regardless of the CLI (`with_buildpkg(args.merge_flags.clone())` in
  `crossdev/mod.rs`), so each staged run seeds `PKGDIR` for the
  next; `PKGDIR` resolution is itself `--target`-substituted-roots-aware
  (`resolve_pkgdir_for_roots`, `binpkg.rs`), so different arches don't
  share a cache. Stale entry, confirmed implemented on read 2026-08-26.
- ✅ **Signing/verify (`BINPKG_GPG_*`) — DONE 2026-07-23.** `pgp`/rpgp crate
  (native Rust OpenPGP, no gpg-agent); clearsigned Manifest + detached
  per-member `.sig`, matching real portage's own gpkg scheme exactly;
  round-trip interop verified live against the real `gpg` binary in both
  directions. `em maint binpkg gpg-import` + `verify --require-signature`;
  `binrepos.conf`'s `verify-signature=yes` now actually enforced (was parsed,
  never enforced — see the "🟡 Build-env / multi-march binpkg identity" note
  above for that prior gap). Full detail, deliberate simplifications
  (secret-key-as-file-path, flat keyring directory, primary-key-only
  signing), and the gemato-compatibility rationale in
  `todo/fakeroot-privilege-backends.md`'s "GPG signing/verification" section.

## Other open (pre-existing, related)

- 🟡 **Root topology refactor** — replace the flat `Roots` bag with a
  `RootTopology` enum (`Single`/`Dual`/`Overlayed` + `CrossArch`) whose
  variant answers `satisfaction_root(dep_class)`. Retires the `host_roots`
  positional threading across 9 files and the `host_aliases` invariant
  violation (`208c818`). Four behaviour changes come with it: `--root` stops
  moving config (portage `ROOT=` parity), `--local` becomes standalone (not
  overlay) so it works on a foreign host, host-python symlinks move from
  `--local` to `--prefix` (overlay borrows host tools; standalone must own
  its python), `--prefix` sets EPREFIX=P. Design: `docs/design/root-topology.md`
  + [[root-topology-refactor]] (tasks).
- 🟡 **`activate_pkgconf`'s `is_native` bool is a workaround that smells,
  needs further review (2026-08-03).** Found live testing a from-scratch
  `--prefix` cross-toolchain bootstrap: `em toolchain --setup`'s native
  post-step activates a `<host-CHOST>-pkg-config` wrapper
  (`em-cross-pkg-config`, `ESYSROOT`-only scoped) that shadows the real
  system's own `<chost>-pkg-config` symlink — the shadowed one can't see
  host-installed packages, breaking any later `--prefix` build (e.g.
  `sys-devel/binutils`'s optional `debuginfod` BDEPEND) that used to find
  them transparently. Root cause: `--prefix` and `--local` set `EPREFIX`
  identically in `cli.rs` (`base_roots()`), so the build-env layer can't
  tell apart `--local`'s genuine standalone closure (where `ESYSROOT`-only
  scoping is correct) from `--prefix`'s overlay (which is supposed to
  *borrow* the host, per this file's own "Root topology refactor" entry
  above — `--prefix` sets `EPREFIX=P` there too, so that refactor should
  subsume this). Patched narrowly for now: `activate_pkgconf(roots, target,
  is_native: bool)` — callers explicitly declare whether `target` is the
  host's own native CHOST, and the function no-ops when `is_native &&
  roots.is_overlay()` (commit pending this session). This is a call-site
  contract, not something the function enforces on its own from `roots`
  alone (`roots.is_overlay()` is *also* true for a genuine `--prefix
  --target T crossdev --setup`'s correct, `is_native: false` activation, so
  it can't be inferred from `roots` alone without the explicit flag) —
  revisit once the root topology refactor lands, since a real
  `RootTopology::Overlayed` variant would make this the type system's job,
  not a bool every caller has to remember to pass correctly.
- ✅ **`load_installed`'s VDB union dedup keyed by `(Cpn, version)` instead
  of `(Cpn, slot)` — FIXED 2026-08-03** (`ae20cd6`). `--prefix`'s "target
  shadows base" union never actually shadowed a package whose version
  differs between the two roots (a base-root entry at a different version
  from the target's own survived the union instead of being displaced).
  Found live: after a real `--prefix` merge landed a newer `sys-devel/
  binutils` in the prefix's own VDB, `-p` kept showing the host's older
  installed version as the base to "upgrade" from, forever.
- ✅ **Uniform `!!!` warning/error styling across the CLI — FIXED 2026-08-04.**
  ~55 call sites across 18 files were a mix of three conventions: colored
  `!!!` (only `maint/sync/mod.rs`, the intended style per `style.rs`'s own
  doc comments), plain uncolored `!!!` (9 sites), and bare `eprintln!("warning: …")`/
  `eprintln!("error: …")` with no `!!!` at all (~46 sites) — found live
  (`em -p clang --prefix …`'s ambiguous-atom warning had none of the three).
  Added `style::warn_line`/`style::error_line` (orange/red `!!!` via
  `anstream`, TTY-aware) and migrated every site, dropping the redundant
  "warning:"/"error:" word since the colored banner now carries it. Severity
  split: `warn_line` for a non-fatal problem where the caller carries on
  (an optional side effect failed, an item was skipped in a batch);
  `error_line` for an item's *requested* operation definitively failing
  (build/package/unmerge failed, digest mismatch, ambiguous PACKAGE.* entry),
  even when the overall command keeps going to the next item. `main.rs`'s
  top-level fatal-error sink now goes through the same styling via a new
  `portage_cli::print_fatal_error` (style itself stays `pub(crate)`). Also:
  `query::resolve_ambiguous`'s "'X' is ambiguous, matching: …" now bolds the
  term and colors each candidate atom — ANSI baked directly into the
  `anyhow::Error` string is safe here since `anstream`'s writer strips
  escapes from the byte stream itself regardless of where they were added,
  live-verified with `--color=always` vs. a plain pipe.
- ✅ **World-atom selection re-parsed raw atoms, rejecting bare names on a
  real merge but not under `-p` — FIXED 2026-08-04** (`cb7c508`). `em <atom>`
  resolves each target through `query::resolve_atom` (disambiguates a bare
  name like `gcc` to `sys-devel/gcc`) before building the depgraph — but the
  separate world-file-update step re-parsed the *raw* command-line strings
  from scratch via `Dep::parse`, which has no such disambiguation and
  rejects a bare name as an invalid cpn. Only fired on a real (non-`-p`)
  merge, since `-p` skips world-atom selection entirely — found live:
  `em -q gcc --prefix /var/tmp/prefix-t1/` failed with "invalid world atom
  'gcc'" while `em -p -q gcc --prefix …` resolved fine. Fixed by reusing the
  already-resolved atoms (filtered to `TargetOrigin::Explicit`) instead of
  re-parsing, extracted into a small pure `select_world_atoms` helper with
  regression tests (`portage-cli/src/emerge.rs`).
- ✅ **First-ever clean `--prefix` riscv64-unknown-linux-gnu crossdev
  bootstrap, from scratch, all 6 steps — DONE 2026-08-04.** `em --prefix P
  -T riscv64-unknown-linux-gnu crossdev --setup` now completes cleanly
  (binutils → kernel headers → glibc-headers-only → gcc-stage1 → glibc-full
  → gcc-stage2, cxx/fortran/openmp all enabled) and produces a genuinely
  working toolchain — live-verified compiling and linking real C *and* C++
  programs to a correct riscv64 ELF binary. Three real, independent bugs
  found and fixed getting here, all the same underlying class ("a `--prefix`
  overlay's host-borrowing machinery doesn't know a genuine cross-*target*
  package, unlike a host-arch toolchain-*tool* package, must never see the
  prefix's own native paths"):
  1. `dwarf.c`/`objdump.c`: `elfutils/debuginfod.h` not found despite
     `dev-libs/elfutils` being host-installed — the prefix's own native
     compiler has no knowledge of the real host's `/usr/include` (it was
     configured `--prefix=<prefix>`, so its own default system search is
     confined there). Fixed with a scoped `-idirafter /usr/include` CPPFLAGS
     fallback, gated on `cross_host_tool_tuple` (`portage-repo/src/build/
     shell.rs`).
  2. glibc's own `sanity_prechecks` → `get_kheader_version` →
     `tc-getCPP ${CTARGET}` resolved to the *host's* compiler
     (`aarch64-unknown-linux-gnu-gcc`, not `-mabi=lp64d`-aware), reading back
     as kernel version `0.0.0` and hard-erroring "linux-headers version too
     low!" — `em`'s own proactive `CC=${CHOST}-gcc` export (added in
     `9b9e77a`'s Phase 2, correct for same-arch `--prefix`/`--local` native
     builds) also fired for this genuine cross-*target* package, since
     `crossdev --setup`'s `bypass_cross_root` makes ambient `CHOST` equal
     `CBUILD` here for an unrelated reason — and once `$CC` is pre-set,
     `tc-getPROG`'s own `$CTARGET`-argument repair can't recover. Fixed by
     preferring `CTARGET` over ambient `CHOST` for a package whose
     `package.env` sets `CTARGET` without `TARGET_ABI` (the signal
     `multilib::env_block`'s `target_package: bool` already uses to
     distinguish `PackageArch::Target` from `::Host` — i.e. genuine target
     packages, not `binutils`/`gcc`/`gdb`), plus a matching `BUILD_CC`/
     `BUILD_CXX`/… export for real toolchain-funcs' own `tc-getBUILD_CC`
     family (confirmed genuinely consumed: `glibc-9999.ebuild`'s
     headers-only pass literally calls `tc-getBUILD_CC`).
  3. glibc's own `sysdeps/unix/sysv/linux/sysdep.h` (`#include <endian.h>`)
     resolved to the prefix's native aarch64 `/usr/include/endian.h` instead
     of its own riscv64 in-tree copy, tripping glibc's internal "_LIBC must
     not be defined by applications" guard — `setup.rs`'s `BASHRC_PREFIX`
     bashrc hook (an `em`-only invention; real crossdev has no `--prefix`
     overlay concept and needs nothing like it) unconditionally injects
     `-I${EPREFIX}/usr/include` etc. into `CPPFLAGS`/`LDFLAGS`/
     `PKG_CONFIG_*`/`CMAKE_PREFIX_PATH` for every package under the prefix.
     Fixed with the same `CTARGET`-without-`TARGET_ABI` guard as #2, this
     time in the bash recipe itself; `PATH`'s own prefix-bin-dir addition
     stays unconditional (still needed so `cross_host_tool_tuple` packages
     find `${CTARGET}-gcc`).
  All three confirmed via real, minimal regression tests (not just the live
  run) — `portage-repo/src/build/shell/tests.rs` (3 new),
  `portage-cli/src/setup.rs` (2 new).
- ✅ **`em -T riscv64-unknown-linux-gnu -b llvm-core/clang` cross-build test —
  2 more real bugs found+fixed, DONE 2026-08-04 (`ad59ed0`).** The three
  bugs above only covered `crossdev --setup`'s own steps; running an
  *ordinary* `--target`-substituted package build (not under `crossdev
  --setup` at all — `sys-libs/zlib`, `sys-apps/install-xattr`,
  `sys-apps/findutils`, `sys-apps/attr`, `sys-libs/ncurses`,
  `sys-libs/binutils-libs`, `net-libs/nghttp3`, `sys-apps/gentoo-functions`)
  hit the *same class* of "host-borrowing machinery doesn't know a genuine
  cross-target package" bug, twice more, in two different places:
  1. `setup.rs`'s `BASHRC_PREFIX` still injected the prefix's own native
     `CPPFLAGS`/`LDFLAGS`/`PKG_CONFIG_*` search paths for these packages —
     the existing `CTARGET`-without-`TARGET_ABI` guard only excludes
     `crossdev --setup`'s own target-class steps (`bypass_cross_root` keeps
     their `CHOST == CBUILD`); an *ordinary* `--target` package has
     `CBUILD != CHOST` (`CHOST` correctly resolves from the sysroot's own
     `make.conf`) but still fell through the guard, since it has no
     `CTARGET` set at all. Fixed by adding a `"${CBUILD}" == "${CHOST}"`
     condition — verified against real crossdev's own `doemerge` (plain
     `emerge` for every package, host `CHOST` throughout) and `cross-emerge`
     (never touches plain `CPPFLAGS`/`CFLAGS`/`LDFLAGS` for a target-package
     build at all, only the *scoped* `BUILD_CFLAGS`/etc.). Initially
     proposed removing the injection entirely; corrected mid-session — real
     crossdev's `cross-emerge` never mixes host-side and target-side
     package builds in one invocation the way `em`'s single `--prefix`
     merge run does, so plain native `--prefix` packages and `crossdev
     --setup`'s own `binutils`/`gcc` (also `CBUILD == CHOST`) still
     genuinely need it.
  2. `shell.rs`'s `ESYSROOT` computation doubled the outer prefix onto an
     *already-substituted* target sysroot: `Cli::roots()`'s `--target`
     branch sets `base == target == the sysroot`, so `Roots::build_sysroot()`
     returns `None` (its own doc: "`None` means same as the install
     target"), but `eprefix` still carries the *outer* prefix (deliberately
     — `relocate_root` anchors distfiles/work trees there). The existing
     `ESYSROOT = SYSROOT + EPREFIX` formula (correct for `crossdev
     --setup`'s own `glibc`/`linux-headers`, where `build_sysroot()` stays
     `Some` via a different code path) doubled it here instead. **Real
     Gentoo Prefix's own patched gcc reads `ESYSROOT` directly** to compute
     its runtime `-isysroot` (confirmed live: a bogus doubled `ESYSROOT` env
     var alone, no `--sysroot=` flag anywhere on the command line,
     reproduces `cc1`'s doubled `-isysroot` verbatim) — so this broke every
     ordinary target-arch package's own system header search, surfacing as
     an unrelated-looking `sys/types.h: No such file or directory` inside
     each package's own build (zlib's `zconf.h`, autoconf's own
     feature-test compiles, etc. — not a `CPPFLAGS`-pollution symptom this
     time, a `-isysroot` one). Fixed with a `self.build_sysroot.is_none()`
     addition to the existing `eprefix.is_empty()` branch.
  Debugging notes: the first live re-test after fix #1 alone showed *zero*
  improvement — traced to `setup.rs`'s `write_if_absent` never regenerating
  an already-bootstrapped sandbox's `bashrc` file; had to delete it and
  re-run `em setup` before the fix actually took effect. Bug #2 was found by
  wrapping the cross-`gcc` binary to capture its real runtime env and `-v`
  output during an actual `em ebuild` phase (a bare manual command-line
  reproduction outside `em` doesn't set `ESYSROOT` at all, so it never
  reproduced). Both confirmed via new regression tests
  (`overlay_bashrc_skips_host_paths_for_an_ordinary_target_package` in
  `setup.rs`, `esysroot_is_not_doubled_for_an_ordinary_target_package_under_prefix`
  in `shell/tests.rs`) and a real, from-scratch riscv64 clang cross-build:
  18/20 packages that previously failed almost immediately now build
  cleanly. **2 failures remain, both confirmed unrelated to `em`:**
  `llvm-core/llvm-common` hits a merged-usr/split-usr profile consistency
  check (a real sandbox setup gap, not investigated further this pass);
  `dev-libs/libgpg-error` hits a genuine upstream incompatibility between
  its own `GPGRT_LOCK_INITIALIZER` macro and GCC 16's stricter C
  flexible-array-member initialization rules (matches the known,
  already-documented "GCC version too new for this package" class of
  non-`em` issue — see [[gcc-bootstrap-compiler-version-mismatch]]). Not
  investigated further; task #29 (write up the recipe in `docs/`) is next,
  independent of these two.
- ✅ **`--local` spuriously engaging dual-root solver machinery — FIXED
  2026-07-16.** `CrossContext::detect()` treated any non-`/` target as
  needing dual-root bookkeeping, which wrongly included `--local` (whose
  BROOT is the *same* prefix as the target, not a genuinely different
  filesystem). `host_copies`'s Tier-1 walk then ran against `--local`'s own
  empty BROOT VDB and fabricated a parallel `@Host` copy of nearly the
  whole closure — dozens of spurious warnings, duplicate plan entries,
  preflight rejecting the order. Fixed by keying `active` off
  `broot != merge_root` instead of `target != "/"` (Fable-reviewed; see
  [[dedup-availability-walks]]'s 2026-07-16 entry for the full trace and
  fix detail). `--root`/`--prefix`/cross unaffected (broot genuinely
  differs there) — spot-checked live, no regression.
- ✅ **`install_order`'s SCC tie-break sweeping non-cyclic hard deps — FIXED
  2026-07-16** (`97e5f1b`, Fable-reviewed). The `--local` from-scratch
  ordering gap above traced to a real bug in `order_cycle`
  (`portage-atom-pubgrub/src/graph.rs`): one Tarjan pass over combined
  hard+soft edges can't tell "genuinely in an irreducible hard cycle" from
  "merely pulled into a bigger SCC by an unrelated RDEPEND cycle elsewhere"
  — an incidental RDEPEND cycle folded 114 of 229 packages into one SCC,
  and the flat `indeg_hard`/`indeg_all` tie-break inside it was a
  *preference*, not a *gate* (`sys-libs/gdbm` emitted before its own direct
  BDEPEND `app-portage/elt-patches`). Fixed with a local hard-only Tarjan
  restricted to each component's members, gating the heuristic so a hard
  predecessor outside a member's own hard-group is always respected. This
  exposed one further genuine hard cycle beyond `elt-patches`<->`xz-utils`
  (matches #34's already-known `gawk↔bison↔gettext↔libxml2↔meson↔python`
  pattern above): an 11-node `gcc`/`glibc`/`libgcrypt`/`libxslt`/`po4a`/
  `util-linux`/`python`/`meson`/`libxml2`/`gettext`/`texinfo` bootstrap
  cycle, confirmed against the real `::gentoo` ebuilds edge-by-edge. A true
  cycle has no valid total order — some edge is unavoidably violated,
  exactly like the existing `elt-patches`/`xz-utils` case. Not an `em` bug:
  it's the real reason Gentoo bootstraps from staged tarballs rather than
  absolute zero. See [[dedup-availability-walks]] for the full trace.
- ✅ **Native `--prefix` toolchain bootstrap — first-ever clean run,
  2026-07-16** (`087fdfb`/`2721574`/`c69919b`). The user's proposed
  recipe for setting up `--local` ("build a stage1 via `--prefix`, then
  use it as the starting point") had never actually been tested to
  completion (`todo/em-stages-scenario-matrix.md`: "`--prefix`/`--local`
  stage1 has never been end-to-end tested"). Running it surfaced two real
  bugs, both now fixed:
  1. `em toolchain --setup`'s installed-view incorrectly shared the
     host's VDB under `--prefix` (`Roots::base() == None` → `VDB(base) ∪
     VDB(target)`), so `virtual/os-headers` resolved as already-satisfied
     by the host's real kernel headers and `sys-kernel/linux-headers`
     never got merged into the prefix — glibc's own `--with-headers`
     pointed at an empty dir and failed to configure. Fixed with a
     dedicated `Roots::installed_view_target_only` flag (deliberately
     *not* reusing/mutating `base` itself — doing that first broke
     `build_sysroot()`/`ESYSROOT` for the same steps, doubling gcc's
     `--with-build-sysroot` path).
  2. Once glibc built, gcc's own self-build failed compiling
     `libiberty/obstack.c` against the just-installed target glibc's
     ABI-mismatched `obstack.h` — the *same* class of bug already fixed
     for `--root` on 2026-07-03 (`setup.rs`'s `BASHRC_PREFIX`/
     `self_contained` doc comment), now hit for `--prefix` because that
     topology's own `BASHRC_PREFIX` still unconditionally injects
     `CPPFLAGS="-I<prefix>/usr/include ..."` for every package, including
     the bootstrap's own gcc. Fixed by reusing the same self-contained-
     bootstrap signal to skip the config-overlay bashrc for just these
     steps (`ebuild::RootContext::self_contained_bootstrap`).
  Live-verified end to end: `em --prefix <dir> toolchain --setup` now
  builds baselayout → binutils → linux-headers/os-headers → glibc → gcc
  cleanly into a fresh `--prefix`, and the resulting
  `<prefix>/usr/bin/<chost>-gcc` runs. Real toolchain.eclass evidence
  (`! is_crosscompile && ! use prefix-guest && [[ -n ${EPREFIX} ]]`)
  confirms native+EPREFIX+non-guest is genuinely single-stage in real
  Portage too — an earlier "give Native the same phasing as Cross"
  hypothesis was checked against the eclass and found wrong, not pursued.

  **Also resolves the 2026-07-12 `crossdev --setup --local` open
  question** (`todo/em-stages-scenario-matrix.md`'s "`em crossdev --setup`
  across all three root-mode variants" entry, `99bcd06`): that entry asked
  why bare `--root` toolchain bootstrap got 30+ packages merged before
  failing while `--local` failed at preflight before merging *anything*,
  despite `broot` looking identically configured. Re-ran via
  `regression-matrix.sh` (below) — `--local`'s `crossdev --setup` still
  fails, but the failure list is now legible: it's exactly the
  already-known genuine hard-cycle members (`meson`, `gettext`,
  `elt-patches`/`xz-utils`, `glibc[cet]`, `python`) plus their downstream
  consumers (`cmake`, `elfutils`, `e2fsprogs`, …) — i.e. `--local`'s own
  *base* toolchain never finished (blocked by the same unavoidable cycle,
  see the `install_order` SCC entry above), so the cross toolchain built
  on top of it is missing the same things. Not a distinct `--local`-vs-
  `--root` inconsistency after all — a direct, expected consequence of
  the hard cycle, once the SCC/dual-root fixes made the failure legible
  instead of an opaque wall of unrelated-looking `DEPEND` entries.

  **New**: `test-scripts/regression-matrix.sh` automates this whole
  cross-topology matrix (native `toolchain --setup`, `stages --stage1
  -p`, `crossdev --setup`) as a live regression check — plain `-p`
  checks alone would **not** have caught either of today's two real bugs
  (both only manifested in a real build), so the toolchain-bootstrap leg
  runs for real by default. `--local`'s known-partial outcome is checked
  against its specific expected signature (gdbm still orders after
  elt-patches; only known cycle members remain unsatisfied), not treated
  as a plain pass/fail.
- ✅ **Parser audit pass — full pass complete 2026-07-21.** All 8 items
  (incremental `-*`, package.use/license/accept_keywords, @set expansion,
  USE-dep eval, IUSE defaults, make.conf sourcing, md5-cache) checked
  against the real Portage reference source. 2 real bugs found+fixed
  (inverted `!flag?` USE-dep semantics, package.* dir dotfile/backup
  leak); the rest confirmed correct or documented as known low-severity
  divergences. [[parser-audit]]
- ✅ clang linker config (Option B, `gentoo-linker.cfg`) — closed
  2026-07-29, note moved to `todo/done/select-toolchain.md`. Stale
  entry, confirmed on read 2026-08-26.
- See also [[nonemptytree-bdeps-gap]], [[em-emptytree]], [[build-clean-env]],
  [[crossdev-target]], [[cross-support-self-review]] for older open threads.

---

## Later — normal-verbosity log output is ugly (2026-08-03) — FIXED 2026-08-04, extended 2026-08-05

**FIXED 2026-08-04** (`4354742`): post-install stats and qmerge registration
downgraded `tracing::info!` → `tracing::debug!` (developer detail, matches
real portage showing neither interactively; the debug floor never fires by
default so the `phase{phase="qmerge"}:` span-label leak disappears with it).
The "Done" summary stays default-visible but as a plain `>>> Done — ...`
line gated on the same `quiet` flag as the rest of the merge output, not a
bare tracing event. Live-verified with a real `sys-libs/zlib` merge.

**Extended 2026-08-05** (`21c0c80`, `721657e`, `93d9be2`, `f30c69b`): the
narrow fix above only handled two call sites; the underlying rendering gap
(raw `tracing`-style output not matching real portage's own console
conventions) was systemic. Fully addressed via a custom
`diag::CompactFormatter`, in three commits:

1. `21c0c80` — drop `tracing_subscriber`'s default span-context prefix
   entirely (the `pkg{cpv=...}:phase{phase="..."}:` leak this section
   originally reported), and switch `WARN`/`ERROR` from a literal colored
   text tag to real portage's own `ewarn`/`eerror` convention: a colored
   `" * "` marker (`portage/output.py`'s `EOutput`), distinguished by color
   alone (yellow/red — already matched this codebase's existing colors).
2. `721657e` — `INFO` (the routine status channel) gets `einfo`'s `" * "`
   marker by default, *except* an event on the new
   `portage_repo::ACTION_TARGET` (a structured `tracing` target, not a
   sniffed-text heuristic — an earlier draft tried string-matching the
   rendered message for a `">>> "` prefix and was correctly rejected),
   which stays bare since it already wrote its own portage-style `">>> "`
   action-announcement line (`Emerging`, `Unpacking`).
3. `93d9be2` — `run_fetch`'s already-present/downloaded/restricted/failed
   reporting now renders via a new `style::estatus_line` helper, matching
   real portage's own `ebegin`/`eend` shape (`" * msg ..."` + a right-aligned
   `"[ ok ]"`/`"[ !! ]"`, colored `BRACKET`/`GOOD`/`BAD` per
   `portage/output.py`) — also fixed the *actual bug* this uncovered:
   `resolve`/`resolve_all` returned one `Distfile` per **URI**, not per
   filename, so a `SRC_URI` naming one file twice (binutils' own
   `mirror://gnu/...` + `https://sourceware.org/...`) printed "already
   present" twice (`b31e144`) and could race two concurrent fetches to the
   same destination path.
4. `f30c69b` — exports `COLUMNS` into the phase env (real portage's
   `doebuild.py` does this too, "to prevent unnecessary stty calls"). Does
   **not** by itself fix `binutils-config`'s own two-line wrapping (see
   [[binutils-config-tty-rendering-deferred]] for the full chain and why a
   real PTY was investigated and explicitly deferred after a critical
   review found real correctness risks for a narrow, purely cosmetic
   payoff) — kept anyway since it's free and matches real portage.

All three console-rendering commits + `COLUMNS` are covered by new
regression tests (`diag.rs`, `style.rs`, `shell/tests.rs`) and verified live
against a real `sys-devel/binutils` merge.

Original report below, kept for context:

Raw `tracing`-style lines leak into the default (non-`-v`) merge output,
mixed in with the clean `>>> Installing`/`>>> Completed` emerge-style lines
— visibly inconsistent, e.g.:

```
 INFO post-install: 155 file(s) compressed, 0 symlink(s) retargeted, 22 object(s) stripped
>>> Installing (1 of 1) sys-devel/binutils-2.46.1 to /var/tmp/prefix-t1/
 * Switching to aarch64-unknown-linux-gnu-2.46.1 ...
 INFO phase{phase="qmerge"}: merge: sys-devel/binutils-2.46.1 registered (counter=7)
>>> Completed (1 of 1) sys-devel/binutils-2.46.1 to /var/tmp/prefix-t1/
 INFO Done — 1 package(s) merged into /var/tmp/prefix-t1
```

These `tracing::info!` call sites (post-install stats, qmerge registration,
the final "Done" summary) should either be gated behind `-v` or reformatted
to match the surrounding `>>>`-style output, not printed as raw
`phase{phase="..."}: ...` span-labeled tracing output by default. Not
investigated further yet — just flagged live 2026-08-03.

Specifically: ` INFO phase{phase="qmerge"}: merge: sys-devel/binutils-2.46.1
registered (counter=7)` — the raw `phase{phase="qmerge"}: ` span-label
prefix is leaking straight from the `tracing` span into user-facing output
verbatim. Real portage doesn't print a qmerge-registration line like this
at all in normal mode; if `em` wants to keep the information, it needs its
own plain-text format (no span labels, no `phase="..."` internals), not the
tracing subscriber's default rendering.

## Later — progress UI (prodash vs indicatif)

- 📌 **`em sync` backends (2026-07-29):** default is shell **`git`** + **`rsync`**
  (`maint/sync/{git_cmd,rsync_cmd}.rs`). Pure **gix** is feature **`sync-gix`**
  only (5.4x build-time cost, confirmed, unaffected by the below). Progress UI
  notes for gix (prodash tree + indicatif poll / `rich` line renderer) live
  under `gix_ext/progress/` when that feature is on.
  **Runtime correction (same day):** benchmarked twice — first against
  `pentoo-overlay` only (small overlay, ~500 packages), concluded "not proven
  faster"; that conclusion does not hold. A depth-scaling test found gix's
  runtime crosses over from slower (small repos) to faster past roughly
  15k-65k objects, and a real clone of `::gentoo` (147k objects, just
  `--depth 1`) confirmed gix **~15% faster** there — the repo `em sync`
  actually matters most for. See
  `benchmarks/{sync-gix-vs-git,gix-vs-git-scale-crossover}-2026-07-29.md`.
  **Follow-up (same day):** warm re-sync and real-network-at-scale both
  tested. Picture is mixed, not a clean win either way: gix's fetch step
  is faster even on a small warm-resync increment, but git's `reset --hard`
  (the bigger cost, scaling with total tree size) has no measured gix
  equivalent yet; and over the *real network* at `::gentoo` scale git is
  ~9% faster again (transport overhead reasserts itself once network
  latency is back in the picture). Still not a default-flip decision —
  see `gix-vs-git-scale-crossover-2026-07-29.md`'s "Remaining gaps" for
  what would actually settle it (gix-side reset/checkout cost via `em`'s
  own code, warm resync over real network).
  **2026-11-05:** gaps and status per gix release now tracked in
  `docs/design/sync-backends.md`.

