# Activity, progress, and ETA

`em` emits a structured stream of **activity events** (session / package /
phase transitions) that front-ends, dashboards, and ETA consume. The flat
`emerge.log` transcript is an **optional compatibility sink**, not the control
plane — live status and history live in typed on-disk state instead.

This page is the user-facing how-to.

## What is recorded, and where

Everything is rooted under each merge root's cache tree, so `--root`/`--prefix`
offsets are self-contained:

```
<merge_root>/var/cache/edb/em-activity/
  live/<job_id>/
    session.json           # static job meta: argv, pid, plan, blockers — written once, at SessionStart
    progress.json          # dynamic: completed, failed, heartbeat_at — rewritten per package (O(1))
    inflight/{host,target}/<cat>/<pf>.json   # packages in flight + current phase
  history/merges.jsonl    # one line per finished package action (ETA substrate)
```

`session.json` and `progress.json` are split because `plan`/`blockers` can be
large (one entry per planned package) but never change after `SessionStart`,
while `completed`/`failed`/`heartbeat_at` change on every package but never
grow. A single combined file rewritten on every `PkgStart`/`PkgEnd` was O(N)
per write — O(N²) over a session — and is what made `em regen` hang near the
end of a 32k-ebuild run. There is no `finished` list on disk at all anymore;
`em log predict` derives "already finished this session" from
`history/merges.jsonl` (filtered by `job_id`) instead.

Optional dual-write (off by default):

```
<merge_root>/var/log/emerge.log   # Portage line format; enable with --emergelog
```

Durable sinks (live FS, history, emerge.log) run on background threads, so
emitting phase events never blocks the async merge scheduler or the ebuild
phase loop. At session end the worker threads are joined, so the final
`SessionEnd`/history record reaches disk before `em` returns.

## Console output (verbosity)

The terminal is itself an activity sink (`HumanStdoutSink`) — the `>>> Emerging
(N of M) cpv` and `=== (N of M) <Phase> cpv` banners are *projections* of the
same `PkgStart` / `PhaseEnter` events that `--activity-fd` and `em log current`
consume, not parallel ad-hoc prints. A real run prints the plan only with `-v` or `--tree`; `-p` and `-a`
always show it, and so does a run whose plan cannot be merged as it stands (USE, keyword, mask or
license changes, blockers, slot conflicts, REQUIRED_USE), ahead of its problems, as emerge does. Verbosity is decided in one place:

| Flags | Console | Build/phase output |
|-------|---------|--------------------|
| default | `>>> Emerging (N of M)` + per-phase `===` banners | copied to terminal **and** `build.log` |
| `-j>1` | banners (one line/pkg; readable) | `build.log` only (no interleaving) |
| `-q` | nothing (failures still print) | `build.log` only |
| `-v` | the plan, then banners + per-phase elapsed time | copied to both |
| `FEATURES=candy` | live bars; failures and warnings above them (see below) | `build.log` only |

### `FEATURES=candy`

With `candy` in `FEATURES` (make.conf or the environment), a merge on a terminal draws live bars
instead of the banners: one for the plan, with an ETA, and one per running package with its phase,
its elapsed time against its usual build time, and the last line of its `build.log`. Failures and
warnings print above the bars; em's other narration is held back, as under `--jobs`. The ETA uses
the target root's build history, then the host's, and counts running packages by their time left.
Without a terminal, or with `-q`, the display is the usual one. Portage's `candy` is a spinner while dependencies resolve;
em's resolve is quick enough that the build is where the display goes.

### The phase's terminal

In the two rows that reach the terminal, the phase's stdout/stderr is a **pty**
(`portage-repo/src/build/pty.rs`, real portage's `portage/util/_pty.py`), read
by `em` and copied to the console and the log. It is not a nicety: the `e*`
implementation every *external* Gentoo tool uses (`gentoo-functions`, hence
`binutils-config`, `gcc-config`, and the `eltpatch` behind `elibtoolize`)
re-checks `[ -t 1 ]` on **every** call before it will colour anything or place
`eend`'s indicator with cursor motion. Through a pipe both fail, so those tools
rendered flat and line-wrapped no matter what `TERM`/`COLUMNS` said.

Consequences worth knowing:

- **`build.log` contains ANSI escapes** for anything that colours itself when
  attached to a terminal — the phase's own `e*` output, and also `gcc`,
  `cmake`, `ninja` and friends. Real portage's logs have the same property for
  the same reason. `OPOST` is turned off on the slave (as `_pty.py` does), so
  what does *not* get in is `\r\n`: line endings stay one byte.
- **No pty when there is no terminal** — piped output, `-q`, and `-j>1` all
  keep the previous `tee`, so CI logs and captured output are unchanged.
- The reader is a plain OS thread, not a `tokio` task, because the phase
  blocks on writing once the pty buffer fills and a starved reader would
  deadlock the merge. It stops when the last slave closes, with a bounded
  linger so a background process that inherited fd 1 cannot hold a merge open.

`-v` stops there: it is a display flag, so it does not raise the tracing floor.
`em`'s own debug/trace logs need `-vv`/`-vvv`, and those still leave dependency
targets at `WARN` — brush-core traces every word it expands (`expansion`,
`commands`, `parse`, … targets), which buries a build log. `RUST_LOG` replaces
the filter outright when that detail is what you want
(`RUST_LOG=expansion=debug em …`); see `portage-cli/src/diag.rs`.

Build-helper status (`>>> Unpacking …`) honours the same quiet state via the
activity bus above. `run_fetch`'s own `fetch: …` lines run outside `run_phase`'s
pty tee (fetch is native Rust, not a phase function), so they check
`EbuildShell::phase_output_quiet()` directly instead — same `--jobs N`/`-q`
rule, redirected to `build.log` rather than dropped when quiet. Library
callers that don't attach the sink get the events on the bus to render their own
UI (see `attach_terminal`).

## `em log` — history and live status

| Command | Reads | Output |
|---------|-------|--------|
| `em log current` | `live/` | Ongoing sessions: per-job plan progress + every in-flight package's phase and elapsed time |
| `em log list [-n N]` | tail of `history/merges.jsonl` | Recent finished actions (default 20) |
| `em log time [atom]` | `history/merges.jsonl` | Last/median/mean durations for a package (or global median with no atom) |
| `em log predict` | `live/` + `history/` | ETA for a **running** session's remainder (errors if nothing is active) |

`em log current` drops sessions whose pid is dead and there is nothing
in flight — `heartbeat_at` is recorded but not yet used as a staleness check.

## ETA

- `em -p ... --eta` — after building the plan (pretend path), prints a
  wall-time estimate from history. When the depgraph supplies build-order
  blockers it uses a **critical-path list-schedule** at `--jobs N`; otherwise a
  naive `sum / jobs`. Unknown packages (no history yet) are reported as
  `unknown` rather than fabricated.
- `em log predict` — same math, applied to whatever a live session has left.

Both share one pure helper, so library callers (e.g. `crossdev-stages`) can
estimate a plan slice the same way.

## Driving `em` as a subprocess: `--activity-fd` / `--activity-jsonl`

Front-ends that shell out to `em` (instead of embedding `portage_cli`) read the
same typed events over a side channel:

```bash
# Stream events on file descriptor 3 (preferred — stdout carries human output)
em -uDN @world --activity-fd=3  3> /tmp/em-events.jsonl

# …or append to a path
em -uDN @world --activity-jsonl=/tmp/em-events.jsonl
```

One JSON object per line, versioned for forward compatibility:

```json
{"v":1,"event":"session_start","job_id":"19b3…-12345","pid":12345,"plan_total":40,…}
{"v":1,"event":"pkg_start","job_id":"…","cpv":"sys-devel/gcc-14.2.1","index":13,"of":40,…}
{"v":1,"event":"phase_enter","job_id":"…","cpv":"sys-devel/gcc-14.2.1","phase":"compile",…}
{"v":1,"event":"phase_leave","job_id":"…","phase":"compile","seconds":812.4,…}
{"v":1,"event":"pkg_end","job_id":"…","ok":true,"seconds":901.2,…}
{"v":1,"event":"session_end","job_id":"…","ok":true,…}
```

A source build's `pkg_start` carries `log`, the path of its build log. A failed source build's
`pkg_end` has `"ok":false`, the rendered `error`, and
`failed_phase` and `log` (the build log's path). A merge that stops before its
session starts sends one `plan_failed` event instead, with a `reason` and the
`message` em printed:

```json
{"v":1,"event":"pkg_end","cpv":"cat/pkg-1","ok":false,"failed_phase":"compile","log":"/var/tmp/portage/…/build.log",…}
{"v":1,"event":"plan_failed","job_id":"…","reason":"unresolvable","message":"resolution failed:\n…","at":…}
```

| `reason` | Meaning |
|---|---|
| `unresolvable` | the solver found no installable plan |
| `unsatisfiable_target` | a requested atom has no ebuild, or every version is masked |
| `config_changes_needed` | the plan needs USE, keyword, mask or license changes, or has a hard blocker |
| `no_valid_atoms` | no requested atom parsed or named a package |
| `other` | any other error before the merge started |

A `config_changes_needed` event also lists the change block as data. `changes` holds one
entry per line it asks for (`file` is the `/etc/portage` file or directory, `tokens` what
follows the atom). `problems` holds what no line settles: `kind` is `use_conflict`,
`required_use` or `blocker`, with the package as `cpv` and the flag, the failing
`REQUIRED_USE` terms or the blocker atom as `detail`. Either is left out when empty:

```json
{"v":1,"event":"plan_failed","reason":"config_changes_needed","changes":[{"file":"package.use","atom":">=app-misc/boom-1:0","tokens":["foo"]},{"file":"package.accept_keywords","atom":"=app-misc/bang-1:0","tokens":["**"]}],…}
```

The fd is duplicated, not taken over: every merge of a multi-step run (`crossdev
--setup`, `toolchain --setup`, `stages`) writes to it. Such a run also reports its steps,
under a run `job_id` that each step's merge session carries as `parent_job_id`:

```json
{"v":1,"event":"step_skipped","job_id":"19b4…-777","index":1,"of":12,"label":"binutils",…}
{"v":1,"event":"step_start","job_id":"19b4…-777","index":2,"of":12,"label":"gcc-stage1",…}
{"v":1,"event":"session_start","job_id":"…","parent_job_id":"19b4…-777",…}
{"v":1,"event":"step_end","job_id":"19b4…-777","index":2,"of":12,"label":"gcc-stage1","ok":true,"seconds":184.0,…}
```

`step_skipped` marks a step an earlier run finished (`--setup -r`). `--activity-fd=-` (stdout) is rejected — it
collides with human output; use an FD. Unknown event types must be skipped by readers (forward compat). The
`job_id` is the same key resume markers use, so completion, live status,
history, and the bus all correlate.

## emerge.log compatibility

```bash
em -uDN @world --emergelog       # or: EM_EMERGELOG=1 em -uDN @world
```

Writes Portage's classic line format to `<merge_root>/var/log/emerge.log`, so
`qlop`/`genlop`/`emlop` keep working. Default is off; structured bus + live FS
+ history remain the real API.

## Manual test recipes

These assume an offset root so you do not touch the live system; drop
`--root` to run against `/`.

```bash
ROOT=/tmp/em-act

# 1. History + ETA need at least one prior build. Build something tiny:
em --root $ROOT -1 app-misc/foo 2>/dev/null || true

# 2. Pretend with an ETA (reads history written by step 1 / prior runs):
em --root $ROOT -p --eta app-misc/foo

# 3. While a build runs in one terminal, watch it from another:
em --root $ROOT -1v sys-apps/foo &
em log current --root $ROOT     # in-flight packages + phase + elapsed
em log predict --root $ROOT     # ETA for the running session

# 4. After it finishes:
em log list --root $ROOT -n 10
em log time --root $ROOT sys-apps/foo

# 5. Stream the typed event feed to a file and inspect it:
em --root $ROOT -1 app-misc/foo --activity-jsonl=/tmp/ev.jsonl
jq . /tmp/ev.jsonl | less
# or via FD:
em --root $ROOT -1 app-misc/foo --activity-fd=3 3>/tmp/ev.jsonl

# 6. emerge.log dual-write (then read with qlop if installed):
EM_EMERGELOG=1 em --root $ROOT -1 app-misc/foo
cat $ROOT/var/log/emerge.log
```

Inspecting the on-disk state directly is also useful:

```bash
find $ROOT/var/cache/edb/em-activity -type f
cat $ROOT/var/cache/edb/em-activity/live/*/session.json | jq .
cat $ROOT/var/cache/edb/em-activity/history/merges.jsonl | jq -s .
```

## Library use

`portage_cli` re-exports `ActivityBus`, `ActivityEvent`, `ActivitySink`,
`BackgroundSink`, `LiveProjection`, and `DurationStore`. Embedders and
`crossdev-stages` can `bus.subscribe()` for an in-process `broadcast::Receiver`
and/or attach their own sinks, sharing one event schema with the subprocess
wire form above.
