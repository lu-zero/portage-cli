<!-- @generated from em's command line; do not edit -->
# em emerge

`em emerge` — resolve and merge/unmerge packages (real emerge workalike)

**Effect:** modifies state.

## Usage

```
em emerge [OPTIONS] [ATOM]...
```

## Arguments

* `[ATOM]...` — Atoms, package sets (`@world`), or ebuild paths to act on

## Options

* `-v, --verbose...` — Increase verbosity: `-v` labels each build phase, `-vv`/`-vvv` add `em`'s own debug/trace logs (see also `RUST_LOG`).
* `-q, --quiet` — Suppress non-error output
* `--arch <ARCH>` — Target architecture for operations \[default: current system architecture\]
* `--repo <PATH>` — Pin search/query to a single repository

  When unset, repositories are auto-discovered from `repos.conf` (the main repo wins for single-repo applets; search walks all of them).
* `-p, --pretend` — Show what would be done without actually performing any actions
* `--vdb <PATH>` — Override VDB path (the default is the merge root's `/var/db/pkg`)
* `-h, --help` — Print help (see a summary with '-h')

## Merge

How the solver and build scheduler behave.

* `--privilege <PRIVILEGE>` — Privilege backend for this merge \[default: auto\]
  * `auto`: Best compiled-in fake root (pseudoroot, else none) when unprivileged, real chowns when already root (default).
  * `pseudoroot`: LD\_PRELOAD fake root (`pseudoroot`); ownership faked in-session, no per-syscall tax
  * `hakoniwa`: User-namespace sandbox with build-user→0 map; real chowns in-box
  * `sudo`: Re-exec under `sudo` for real root (root-owned tree, real setuid)
  * `none`: No wrapping; run unprivileged (chowns best-effort, may not stick)
* `-a, --ask` — Ask for confirmation before performing actions
* `-u, --update` — Update installed packages to newest available versions
* `--autounmask-write` — Write required USE changes to /etc/portage/package.use/
* `-1, --oneshot` — Build and install packages but do not add them to the world file
* `-f, --fetchonly` — Only fetch distfiles, do not build or install
* `-F, --fetch-all-uri` — Instead of building, just fetch every SRC\_URI file (regardless of USE setting) for the resolved packages.
* `-b, --buildpkg` — Build binary packages for all merged packages
* `-B, --buildpkgonly` — Build binary packages without merging/installing them

  All build-time dependencies must already be satisfied on the system -- this does not resolve or install anything to make that true.
* `-k, --usepkg` — Use binary packages if available, otherwise fall back to source
* `-K, --usepkgonly` — Only use binary packages, fail if none available
* `-g, --getbinpkg` — Fetch binary packages for all requested packages
* `-G, --getbinpkgonly` — Only fetch binary packages, do not install
* `-e, --emptytree` — Treat every atom as not-yet-installed, rebuilding the whole dependency tree from scratch rather than only what is missing or outdated.
* `-t, --tree` — Show the dependency tree, indenting each package under the one that pulled it in, before merging.
* `--json` — Emit the depgraph as machine-parsable JSON instead of pretend text

  Takes precedence over `--tree`. Works with `-p` (including `-e`).
* `-o, --onlydeps` — Only merge dependencies, not the specified packages themselves
* `-n, --noreplace` — Do not replace installed packages that are already the same version
* `--selective[=<y|n>]` — Leave a named package alone when an installed version satisfies it, like `-n`

  `-u`, `-N` and `-U` imply it; `--selective=n` turns it off whatever else is given.
  * `y`: Yes
  * `n`: No
* `-j, --jobs <N>` — Build up to N packages in parallel, respecting build-dependency order (merges are still serialised)

  Default 1 (sequential).
* `-l, --load-average <LOAD>` — Maximum 1-minute load average allowed when starting additional parallel builds (`--jobs` \> 1)

  Once at least one job is running, further starts wait until load drops below LOAD (matches real Portage's own load-average throttling). The first concurrent job is always allowed. Displayed on the `Jobs:` status line regardless.
* `--ignore-default-opts` — Skip `EMERGE_DEFAULT_OPTS` and `EM_DEFAULT_OPTS`
* `--keep-going` — Continue merging as much as possible even if some packages fail. Warning: Exists for portage parity; the run continues past failures.
* `--autounmask` — Accepted so existing command lines keep parsing. Config writes follow `--autounmask-write` and whether this run is pretend or `--ask`; this flag is not consulted.
* `--autosolve-use` — Let the solver choose USE flags to satisfy REQUIRED\_USE (Level C) rather than only reporting violations

  Off by default; flips are reported.
* `--cycle-split[=<y|n>]` — Open a dependency cycle no install order satisfies by building one package twice: first with the USE flags that close the cycle off, then again with them on once the cycle is built

  On unless `--cycle-split=n`.
  * `y`: Yes
  * `n`: No
* `--eta` — With `-p`/`--pretend` or `-a`/`--ask`, print an "Expected time of completion" for the plan alongside the merge list, estimated from activity history (median of recent successful merges per package; wall uses the build graph + `--jobs` when blockers are available). Shown even when the plan needs USE/mask changes to proceed.
* `--complete-graph` — Re-solve with the installed packages whose dependencies the plan breaks, even with `--complete-graph-if-new-ver n`

  A broken installed package (e.g. `clang` pinned to the `llvm` being upgraded) is updated along with it, or holds the update back when no version of it fits. This is the default.
* `--complete-graph-if-new-ver <y|n>` — `n`: do not re-solve a plan that breaks installed packages' dependencies, only report them
  * `y`: Yes
  * `n`: No
* `--with-bdeps <y|n>` — Follow the build-time dependencies (DEPEND, BDEPEND) of installed packages that are kept

  With `--deep`, their upgrades and missing build tools enter the plan; `em depclean` keeps them installed. Unset, it is on for depclean, and for installs unless binary packages are used or `--with-bdeps-auto n` is given.
  * `y`: Yes
  * `n`: No
* `--with-bdeps-auto <y|n>` — `n`: an install does not turn `--with-bdeps` on by itself
  * `y`: Yes
  * `n`: No
* `-X, --exclude <ATOM>...` — Exclude the specified atom from being merged
* `--root-deps` — Only require RDEPEND (not DEPEND) to be satisfied in the merge target. Work-around for cross-compilation bootstrap: a still-empty target sysroot cannot yet satisfy plain DEPEND (e.g. virtual/os-headers, acct-group/root) while its own toolchain is being built. `em crossdev --setup` always applies this unconditionally; elsewhere it defaults off.

## Actions

Pick a different operation than a merge.

* `-s, --search` — Search package names (each argument is a pattern)

  Deliberately separate from the `em search` applet: this is emerge's own `-s`, emerge-style output; `em search` is the equery-style applet (`--all`/`--desc`/`--name-only`/`--homepage`). Same split as real Portage's `emerge -s` vs `equery`, not accidental duplication.
* `-S, --searchdesc` — Search package names and descriptions

  Same split as `-s`/`em search` above: emerge-style output here, `em search --desc` is the equery-style applet.
* `--search-index <y|n>` — `n`: match descriptions from the md5-cache, not `metadata/pkg_desc_index`
  * `y`: Yes
  * `n`: No
* `--fuzzy-search <y|n>` — `n`: a name matches only by its text, not also by similarity
  * `y`: Yes
  * `n`: No
* `--search-similarity <PERCENT>` — The percentage of similarity, 0 to 100, at which a name matches (default 80)
* `--regex-search-auto <y|n>` — `n`: a key is a regular expression only after `%`, not when it looks like one
  * `y`: Yes
  * `n`: No
* `-O, --nodeps` — Skip dependency resolution and only merge specified packages
* `-C, --unmerge` — Remove the matching installed packages completely, without regard to dependencies

  Matches every installed slot/version of each atom. For removing unneeded dependencies too, use `depclean` instead.
  Effect: destructive (may delete or irreversibly overwrite).
* `-c, --depclean` — Remove installed packages that are not needed by @world (with no atoms, cleans everything unreachable; with atoms, only considers removing those, protecting everything else). Unlike `-C`, this walks the installed dependency graph first — matches real emerge's safe alternative to `-C`.

  Same behavior as the `em depclean [atoms]` applet — this flag exists for scripting convenience within a single `emerge`-style invocation.
  Effect: destructive (may delete or irreversibly overwrite).
* `-P, --prune` — Remove all but the highest installed version of each atom given, ignoring dependencies (real emerge's own historical caveat applies — prefer `--depclean` for a dependency-aware clean). Effect: destructive (may delete or irreversibly overwrite).
* `-W, --deselect[=<y|n>]` — Remove atoms and/or `@set`s from the world file, without unmerging anything

  `n`: removals (`-C`, `-P`, `-c`) leave the world file alone. Otherwise they drop the entries left matching nothing installed, and a targeted `-c` does not keep a target for its world entry.
  * `y`: Yes
  * `n`: No
* `-r, --resume` — Resume the last saved merge (see `em maint cleanresume` to discard it instead)

  Atoms are not accepted together with this flag — the package list comes from the saved state. Combine with other flags (e.g. `-r -X stuck/atom`) to adjust the resumed run.
* `--info` — `emerge --info` workalike. Never merges. Atoms add how each installed match was built and run its `pkg_info`, with no network, read-only trees and, under root, as `portage`. Print system/build info: profile, CHOST/CFLAGS/FEATURES/USE (with USE\_EXPAND groups like VIDEO\_CARDS broken out), ACCEPT\_KEYWORDS/ACCEPT\_LICENSE, and configured repositories. Combine with `--json` for structured output, or `-v` to also list every known `@name` set and its resolved atoms.

## Depgraph

How far to re-examine installed dependencies.

* `-D, --deep` — Re-examine transitive dependencies

  With `--update` (`-uD`), upgrades installed packages in the depgraph to the newest accepted in-slot version (emerge `-uD`). Alone, still bumps `:*` any-slot deps to the newest slot rather than keeping a satisfying installed slot.
* `-N, --newuse` — Reinstall installed packages when their planned USE or IUSE differs from the VDB (emerge `--newuse`)

  Applies to packages that appear in the depgraph; pairs with `--deep` for a full-tree USE recheck.
* `-U, --changed-use` — Like `--newuse`, but only rebuild when an *enabled* USE flag changed among flags present in both installed and current IUSE (ignore pure IUSE add/drop). Emerge's `--changed-use` / `-U`.

## Accepted, no effect

Output switches `emerge` has, which `em` takes and ignores.

* `--alphabetical` — Sort the enabled and disabled USE flags of the plan together
* `--columns` — Print the plan as columns
* `--nospinner` — Do not draw a progress spinner
* `--quiet-repo-display` — Do not show the repository of each package
* `--unordered-display` — Do not order the plan for display
* `--verbose-conflicts` — Explain every blocker in detail
* `--verbose-missing-ebuilds` — Report each missing ebuild, not only the first
* `--quiet-build[=<y|n>]` — Send build output to the log
  * `y`: Yes
  * `n`: No
* `--quiet-fail[=<y|n>]` — Print only the die message of a failed build
  * `y`: Yes
  * `n`: No
* `--verbose-slot-rebuilds[=<y|n>]` — Show the slot rebuilds a plan makes
  * `y`: Yes
  * `n`: No
* `--misspell-suggestions[=<y|n>]` — Suggest names for an atom that matches nothing
  * `y`: Yes
  * `n`: No

## Roots

Which tree this invocation reads and writes.

* `--prefix <DIR>` — Unprivileged offset: ROOT/VDB/distfiles/build trees under DIR; config still from the host (use --root for a config offset).
* `--local [<DIR>]` — Unprivileged, standalone Gentoo-Prefix: own VDB/BROOT/config, not overlaid on the host (see --prefix for the overlay). Defaults to ~/.gentoo (EPREFIX=~/.gentoo) when no DIR is given (`--local=`).

  A bare `--local` takes the next word as DIR.
* `--config-root <PATH>` — Read config (profile, make.conf) from this root instead of `--root`
* `-T, --target <TARGET>` — Cross-build/setup for a crossdev target tuple, or a spec file describing one

  A value containing `/` or ending in `.toml` is a spec file, in the form `em crossdev --print-spec` prints; its `tuple` is the target.

  The single source for "which tuple" everywhere: `em crossdev --target T --init-target` sets T up; `em stages --target T --stage1` (or any plain atom build) resolves/installs into the target sysroot `<EROOT>/usr/<TUPLE>` — sugar for `--config-root <sysroot> --root <sysroot>`.

  Cross context (CHOST/CBUILD, `--root-deps=rdeps`) is read from the sysroot make.conf.
* `--root <PATH>` — Installation root (the offset an applet installs into / queries)
* `--sysroot <PATH>` — Build-against tree (`SYSROOT`).

  Also read from the `SYSROOT` environment variable when this flag is absent. Does not move `--root` or `--config-root`.

## Activity

Where live progress is written.

* `--activity-fd <N>` — Write activity events as JSONL to file descriptor N (subprocess front-ends). The FD is duplicated, so the caller keeps it open.
* `--activity-jsonl <PATH>` — Append activity events as JSONL to PATH (not `-`; use `--activity-fd`)
* `--emergelog` — Dual-write Portage-compatible emerge.log lines (opt-in; qlop/genlop) Path defaults to `<merge-root>/var/log/emerge.log` (or `/var/log/emerge.log`).

## Global options

* `--color <WHEN>` — \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.

## Output formats

* `json` — Machine-parsable JSON (`--json` with `-p` or `--info`). Framing: `json`.

## Examples

```
$ em emerge firefox
```
