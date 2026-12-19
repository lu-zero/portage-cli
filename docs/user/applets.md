# Applets

What each applet covers and where it differs from the Gentoo tool it replaces. Every flag is in the
[command reference](cli/index.md), and `em <applet> --help` prints the same in the terminal.

![Which em command takes the place of each Gentoo tool](../img/ecosystem.svg)

Some applets have their own page: [`crossdev`](crossdev.md), [`toolchain`](prefix-toolchain.md),
[`stages`](stages.md), and [`maint binhost` and `maint binpkg`](binhost.md).

## `em emerge`

The default applet: `em <atoms>` is `em emerge <atoms>`. Planning, merging, unmerging and depclean follow
`emerge`, with binary packages, sets and the root flags.

### Default options

An emerge run reads `EMERGE_DEFAULT_OPTS`, then `EM_DEFAULT_OPTS`, then the command line; the last value of a
flag wins. `--ignore-default-opts` skips both variables. The applets that merge (`crossdev`, `toolchain`,
`stages`, `setup`, `revdep`, `depclean`) read them too, keeping only the words that mean the same to them,
such as `--jobs`, `--load-average`, `--ask` or `--with-bdeps`.

Each variable comes from the environment, or else from `make.conf` and `make.conf.d` under the configuration
root, then from a prefix's own `make.conf`. The files are not sourced: as in Portage, `$VAR` and `${VAR}`
expand from earlier assignments, `make.globals` and the profile, and `$(...)` is not run.

`EMERGE_DEFAULT_OPTS` accepts Portage's spellings (`--ask=y`, `-a n`, `--ask=True`) and drops flags `em`
lacks; `em --info` lists what it dropped. `EM_DEFAULT_OPTS` takes `em`'s own syntax, and an unknown flag
there is an error.

`--jobs` is how many packages build at once; merging stays one at a time. `MAKEOPTS` is separate.

### What a merge prints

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

On a terminal a build runs on a pseudo-terminal, so tools such as `gcc-config` colour their output as they
would under Portage, and `build.log` keeps those colour codes. `-vv` and `-vvv` add `em`'s own debug and trace
logs; `RUST_LOG` replaces the filter, for example `RUST_LOG=expansion=debug` for the ebuild shell.

### Differences from emerge

- `--autounmask` is accepted and ignored. A real merge writes the keyword, mask and license changes it
  needs without `--autounmask-write`, which only adds the USE changes. With `-a`, `em` asks before writing
  either, and offers the USE changes even without the flag. `-p` writes nothing.
- `--complete-graph` behaviour is the default: a plan that breaks an installed package's dependencies is
  solved again with that package in it.
- `-r/--resume` solves the saved atoms again instead of replaying the saved list.
- `--color` takes `auto`, `always` or `never`.
- `--info atom` covers installed packages only. Their `pkg_info` runs without network, on read-only trees.

Not implemented: `--clean` (`-P` keeps the highest version, not the newest per slot), the rest of the
autounmask family, `--changed-deps`, `--rebuilt-binaries`, `--newrepo`, `--dynamic-deps`, `--ignore-world`,
and the actions `--check-news`, `--list-sets`, `--metadata`, `--config` and `--rage-clean`. News, sync and
regen are applets of their own.

## `em query` (equery)

| Subcommand | Does |
|---|---|
| `belongs` (`b`) | the installed package owning a file |
| `check` (`k`) | verify an installed package's files against their recorded checksums |
| `depends` (`d`) | packages whose dependencies name an atom |
| `depgraph` (`g`) | the dependency tree |
| `files` (`f`) | files an installed package owns |
| `has` (`a`) | installed packages with a given VDB field value |
| `hasuse` (`h`) | packages with a flag in `IUSE` |
| `keywords` (`y`) | keywords across architectures |
| `list` (`l`) | available packages; `-I` for installed |
| `meta` (`m`) | maintainers, homepage, description |
| `size` (`s`) | installed size |
| `uses` (`u`) | a package's flags, with descriptions |
| `which` (`w`) | the ebuild that would be used |

There is no `stats`. Flag descriptions come from `use.desc` and `use.local.desc`, then `metadata.xml`.

## `em use` (euse) and `em pkg`

`em use` edits `USE` in `make.conf`: `-a` adds a flag, `-s` adds it negated, `-d` drops both forms, and `-e`
works on a `USE_EXPAND` variable such as `VIDEO_CARDS` instead. `-i` shows descriptions. With no flags it
prints the current value as written, without expanding references such as `${COMMON_FLAGS}`.

Per-package settings go through `em pkg`: `use`, `keyword`, `mask` and `env` edit `package.use`,
`package.accept_keywords`, `package.mask` and `package.env`.

## `em maint` (emaint)

| Subcommand | |
|---|---|
| `world` | check the world file and `world_sets`; `--fix` rewrites them |
| `revisions` | clear the recorded sync revisions |
| `moveinst`, `movebin` | report installed and binary packages that `profiles/updates/` renames; report only |
| `logs` | prune the `build.log` files finished merges leave behind; `-t 30d` limits by age |
| `binhost` | regenerate the `Packages` index |
| `binpkg` | `em`'s own: verify, list and prune binary packages, and import signing keys |
| `cleanresume` | show or discard the saved resume list |
| `sync`, `regen-use` | as `em sync`; regenerate `use.local.desc` |
| `cleanconfmem` | nothing to do: `em` keeps no config tracker |

`merges` is missing because `em` keeps no failed-merge registry, and there is no `all`: the cleaning worth
batching is `em clean all`. `world` checks that a `@set` exists, not what it contains. With no subcommand,
`em maint` lists them and exits 2.

## `em clean` (eclean)

`dist` removes distfiles no `Manifest` names, `pkg` removes binary packages with no ebuild left, and `all`
does both plus `em maint logs`. `--deep` keeps only what installed packages need; `--size-limit` and
`--time-limit` narrow the candidates; `-p` only reports.

`em clean` follows `--root`, `--prefix` and `--local`, where `eclean` sees only the host. It refuses to act
when it finds no `Manifest` at all, since that means the repositories were unreadable. `all` carries on past
a failed step and exits non-zero at the end. There is no interactive mode and no `--destructive`.

## `em revdep` (revdep-rebuild)

Rebuilds installed packages that need a shared library nothing installed provides. It reads what each
package needs from the installed-package database instead of scanning the filesystem, so a binary installed
by hand is invisible to it; `.la` files are not checked. `-L NAME` limits it to matching libraries.
`@preserved-rebuild` works anywhere a set does.

## `em mirrordist` (emirrordist)

The server side of a mirror: fetch every distfile any ebuild in a repository can need, under any USE
setting, and check it against the `Manifest`. It reads the metadata cache, so run `em regen` first on a
repository without one. Not to be confused with `em select mirrors`, which picks the mirrors this machine
fetches from.

`--delete` removes files no longer referenced after a grace period (`--deletion-delay`, default `7d`). It
refuses when the scan was incomplete, unless `--delete-allow-incomplete`, and always when it found nothing
referenced. Only the flat layout is supported: a `layout.conf` asking for the hashed layout is refused.
`GENTOO_MIRRORS` is not used unless `--gentoo-mirrors-fallback`.

## `em log` (genlop)

| Command | Shows |
|---|---|
| `em log current` | running merges: progress through the plan, and each package's phase and time |
| `em log list [-n N]` | recently finished packages, 20 by default |
| `em log time [atom]` | last, median and mean build time of a package, or the overall median |
| `em log predict` | when a running merge will finish |

`em -p --eta` adds an estimate to a plan. Estimates use each package's median recent build time and schedule
the plan over `--jobs`; a package never built before shows as `unknown`. The history lives under the merge
root, so a `--root` or `--prefix` keeps its own.

`--emergelog`, or `EM_EMERGELOG=1`, also writes Portage's `emerge.log` under the merge root, for `qlop`,
`genlop` and `emlop`. It is off by default.

## `em read` (elogv)

Messages from `elog`, `ewarn`, `eerror` and the like are kept per package, from failed phases too, and
handled after the merge as Portage does: `PORTAGE_ELOG_CLASSES`, `PORTAGE_ELOG_SYSTEM` (`save`,
`save_summary` and `echo`; `mail` and `syslog` are ignored) and `PORTAGE_LOGDIR`.

```console
$ em read -l                    # list
$ em read                       # the 10 most recent packages
$ em read dev-libs/ -n0         # every match
$ em read --delete              # show, then remove
```

The files are Portage's format, so `em read` shows logs Portage wrote, and the other way round. A log
directory `em` creates belongs to the user who ran it rather than to `portage`.

## `em etc` (etc-update, dispatch-conf)

Also `em config` and `em dispatch`.

| Invocation | Does |
|---|---|
| `em etc` | list pending `._cfgNNNN_` files |
| `em etc diff [PATH]` | show the differences |
| `em etc merge` | go through them one at a time |
| `em etc --auto` | resolve those that need no decision |
| `em etc --use-new`, `--use-old` | resolve all of them one way |

`--auto` discards a pending file identical to the installed one, installs one that differs only in comments
and blank lines, and leaves the rest. Several pending versions of one file come oldest first. `em etc`
follows the root flags, which `etc-update` cannot. There is no history of replaced versions.

## `em portageq`

The installed-package queries only: `has_version`, `best_version`, `match` and `mass_best_version`, with
`portageq`'s output and exit codes. The root is the first argument, as in `portageq`; the root flags are
ignored. `match` rejects glob atoms such as `cat/*`.

## `em grep` (qgrep)

Searches ebuilds, eclasses (`-E`) or the installed copies (`-J`) for a literal string, or a regular expression
with `-e`, taking `qgrep`'s flags. It exits 0 when something matched and 1 otherwise, where `qgrep` exits 1
whenever atoms are given.
