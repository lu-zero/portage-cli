# Progress and ETA

Every merge reports what it is doing as a stream of events: a session starts, a package starts, a phase
starts and ends. The terminal display, `em log`, the ETA and `--activity-fd` all read that one stream.

## The terminal

A real run prints the plan only with `-v` or `--tree`. `-p` and `-a` always show it, and so does a run whose
plan needs configuration changes, ahead of the problems, as emerge does.

| Flags | Terminal | Build output |
|---|---|---|
| default | `>>> Emerging (N of M)` and a `===` line per phase | terminal and `build.log` |
| `-v` | the plan, then the same, with each phase's time | terminal and `build.log` |
| `--jobs` above 1 | one line per package | `build.log` only |
| `-q` | failures only | `build.log` only |
| `FEATURES=candy` | live progress bars | `build.log` only |

With `candy` in `FEATURES` and a terminal, a merge draws one bar for the plan, with an ETA, and one per
running package, with its phase, its time against its usual build time, and the last line of its log.
Failures and warnings print above the bars.

On a terminal a build runs on a pseudo-terminal, so tools such as `gcc-config` colour their output as they
would under Portage; `build.log` then holds those colour codes too. Piped, quiet or parallel runs do not use one.

`-vv` and `-vvv` add `em`'s own debug and trace logs. `RUST_LOG` replaces the filter for more detail, for
example `RUST_LOG=expansion=debug` for the ebuild shell.

## `em log`

| Command | Shows |
|---|---|
| `em log current` | running merges: progress through the plan, and each package's phase and time |
| `em log list [-n N]` | recently finished packages, 20 by default |
| `em log time [atom]` | last, median and mean build time of a package, or the overall median |
| `em log predict` | when a running merge will finish |

`em -p --eta` adds an estimate to a plan. Both estimates use each package's median recent build time and
schedule the plan over `--jobs`; a package never built before shows as `unknown`.

Each takes the root flags. The data lives under the merge root, so a `--root` or `--prefix` keeps its own:

```
<root>/var/cache/edb/em-activity/
  live/<job>/          the running merge: session.json, progress.json, inflight/
  history/merges.jsonl one line per finished package
```

## Events for other programs

A program running `em` reads the events as JSON lines from a file descriptor or a file:

```bash
em -uDN @world --activity-fd=3 3> events.jsonl
em -uDN @world --activity-jsonl=events.jsonl
```

```json
{"v":1,"event":"session_start","job_id":"19b3…-12345","pid":12345,"plan_total":40,…}
{"v":1,"event":"pkg_start","job_id":"…","cpv":"sys-devel/gcc-14.2.1","index":13,"of":40,"log":"…",…}
{"v":1,"event":"phase_enter","job_id":"…","cpv":"sys-devel/gcc-14.2.1","phase":"compile",…}
{"v":1,"event":"phase_leave","job_id":"…","phase":"compile","seconds":812.4,…}
{"v":1,"event":"pkg_end","job_id":"…","ok":true,"seconds":901.2,…}
{"v":1,"event":"session_end","job_id":"…","ok":true,…}
```

Readers should skip event types they do not know. Standard output is refused as the descriptor, since it
carries the human output.

A failed build's `pkg_end` has `"ok":false`, the `error`, the `failed_phase` and the `log` path. A merge that
fails before it starts sends `plan_failed` with a `reason` and the `message` printed:

| `reason` | Meaning |
|---|---|
| `unresolvable` | no installable plan exists |
| `unsatisfiable_target` | a requested atom has no ebuild, or all its versions are masked |
| `config_changes_needed` | the plan needs USE, keyword, mask or licence changes, or has a hard blocker |
| `no_valid_atoms` | no requested atom names a package |
| `other` | anything else |

`config_changes_needed` also lists the changes: `changes` has one entry per line to add (`file`, `atom`,
`tokens`), and `problems` what no line settles (`kind` is `use_conflict`, `required_use` or `blocker`, with
`cpv` and `detail`).

```json
{"v":1,"event":"plan_failed","reason":"config_changes_needed","changes":[{"file":"package.use","atom":">=app-misc/boom-1:0","tokens":["foo"]}],…}
```

`crossdev --setup`, `toolchain --setup` and `stages` run several merges. They add `step_start`, `step_end`
and `step_skipped` events (for a step an earlier run finished) under their own `job_id`, which each merge's
`session_start` carries as `parent_job_id`.

## emerge.log

`--emergelog`, or `EM_EMERGELOG=1`, also writes Portage's `emerge.log` under the merge root, for `qlop`,
`genlop` and `emlop`. It is off by default.
