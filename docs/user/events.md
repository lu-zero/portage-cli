# Following a merge from another program

A front end, a dashboard or a build farm can follow what `em` does without parsing its terminal output. Every
merge reports a stream of typed events (a session starts, a package starts, a phase starts and ends), and the
terminal display and `em log` are drawn from the same stream.

## The event stream

Ask for the events on a file descriptor or in a file; each line is one JSON object:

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

## Files on disk

The same information is kept under the merge root, so it can be read while a merge runs or after it:

```text
<root>/var/cache/edb/em-activity/
  live/<job>/session.json      the running merge's command line, pid and plan
  live/<job>/progress.json     packages done and failed so far
  live/<job>/inflight/         one file per package building, with its phase
  history/merges.jsonl         one line per finished package, kept across runs
```

`em log current` and `em log predict` read `live/`; `em log list`, `time` and the ETA read `history/`. The
`job_id` in the events names the `live/` directory and appears in each history line.

