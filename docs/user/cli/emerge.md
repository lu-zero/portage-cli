<!-- @generated from em's command line; do not edit -->
# em emerge

Install, update and remove packages

**Effect:** modifies state.

## Usage

```
em emerge [OPTIONS] [ATOM]...
```

## Arguments

* `[ATOM]...` — Atoms, package sets (`@world`), or ebuild paths to act on

## Options

* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `-q, --quiet` — Suppress non-error output
* `--arch <ARCH>` — Architecture to work for \[default: current system architecture\]
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
* `-p, --pretend` — Show what would be done, without doing it
* `--vdb <PATH>` — Installed-package database to read (default: the root's `/var/db/pkg`)
* `-h, --help` — Print help (see a summary with '-h')

## Merge

How the solver and build scheduler behave.

* `--privilege <PRIVILEGE>` — Privilege backend for this merge \[default: auto\]
  * `auto`: The best fake root available when unprivileged, real root when already root (default)
  * `pseudoroot`: Fake root through LD\_PRELOAD (`pseudoroot`)
  * `hakoniwa`: A user-namespace sandbox that maps the build user to root
  * `sudo`: Re-run under `sudo` as real root
  * `none`: Run unprivileged; ownership changes may not stick
* `-a, --ask` — Ask for confirmation before performing actions
* `-u, --update` — Update installed packages to newest available versions
* `--autounmask-write` — Write the USE changes the plan needs to /etc/portage/package.use/
* `-1, --oneshot` — Build and install packages but do not add them to the world file
* `-f, --fetchonly` — Only fetch distfiles, do not build or install
* `-F, --fetch-all-uri` — Fetch every SRC\_URI file of the planned packages, whatever their USE, instead of building
* `-b, --buildpkg` — Build binary packages for all merged packages
* `-B, --buildpkgonly` — Build binary packages without installing them

  Build-time dependencies must already be installed: none are planned.
* `-k, --usepkg` — Use binary packages if available, otherwise fall back to source
* `-K, --usepkgonly` — Only use binary packages, fail if none available
* `-g, --getbinpkg` — Fetch binary packages for all requested packages
* `-G, --getbinpkgonly` — Only fetch binary packages, do not install
* `-e, --emptytree` — Rebuild the whole dependency tree, as if nothing were installed
* `-t, --tree` — Show the plan as a tree, each package under the one that pulled it in
* `--json` — Print the plan as JSON instead of text

  Takes precedence over `--tree`.
* `-o, --onlydeps` — Only merge dependencies, not the specified packages themselves
* `-n, --noreplace` — Do not replace installed packages that are already the same version
* `--selective[=<y|n>]` — Leave a named package alone when an installed version satisfies it, like `-n`

  `-u`, `-N` and `-U` imply it; `--selective=n` turns it off whatever else is given.
  * `y`: Yes
  * `n`: No
* `-j, --jobs <N>` — Build up to N packages at once, in dependency order

  Packages are still installed one at a time. The default is 1.
* `-l, --load-average <LOAD>` — Start no further parallel build while the 1-minute load average is above LOAD

  The first build always starts. The load is shown on the `Jobs:` status line.
* `--ignore-default-opts` — Skip `EMERGE_DEFAULT_OPTS` and `EM_DEFAULT_OPTS`
* `--keep-going` — Keep merging the rest of the plan after a package fails. Warning: The run carries on past failures and lists them at the end.
* `--autounmask` — Accepted and ignored

  `--autounmask-write` decides whether the changes a plan needs are written.
* `--autosolve-use` — Let the solver change USE flags to satisfy REQUIRED\_USE

  Off by default, when violations are only reported. Each change it makes is reported.
* `--cycle-split[=<y|n>]` — Break a dependency cycle no install order satisfies by building one package twice

  First with the USE flags that close the cycle off, then with them on once the rest of the cycle is built. On unless `--cycle-split=n`.
  * `y`: Yes
  * `n`: No
* `--eta` — With `-p` or `-a`, print when the plan is expected to finish

  Each package takes the median of its recent successful merges; the total accounts for `--jobs` where the build order allows. Shown even when the plan needs USE or mask changes.
* `--complete-graph` — Re-solve with the installed packages whose dependencies the plan breaks

  The default; this flag also overrides `--complete-graph-if-new-ver n`. A broken package, such as `clang` pinned to the `llvm` being upgraded, is updated with it, or holds the update back.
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
* `--root-deps` — Require only RDEPEND, not DEPEND, to be met in the target root

  For bootstrapping a cross target, whose empty sysroot cannot provide DEPEND such as `virtual/os-headers` yet. `em crossdev --setup` always applies it.

## Actions

Pick a different operation than a merge.

* `-s, --search` — Search package names, each argument a pattern

  Prints a full entry per package; `em search` prints one line each.
* `-S, --searchdesc` — Search package names and descriptions
* `--search-index <y|n>` — `n`: match descriptions from the md5-cache, not `metadata/pkg_desc_index`
  * `y`: Yes
  * `n`: No
* `--fuzzy-search <y|n>` — `n`: a name matches only by its text, not also by similarity
  * `y`: Yes
  * `n`: No
* `--search-similarity <PERCENT>` — How similar, from 0 to 100 percent, a name must be to match (default 80)
* `--regex-search-auto <y|n>` — `n`: a key is a regular expression only after `%`, not when it looks like one
  * `y`: Yes
  * `n`: No
* `-O, --nodeps` — Merge only the named packages, without resolving their dependencies
* `-C, --unmerge` — Remove the matching installed packages completely, without regard to dependencies

  Every installed slot and version of each atom goes; `-c` removes only what nothing needs.
  Effect: destructive (may delete or irreversibly overwrite).
* `-c, --depclean` — Remove installed packages that @world does not need

  With atoms, only those are candidates and everything else is kept. The same as `em depclean`.
  Effect: destructive (may delete or irreversibly overwrite).
* `-P, --prune` — Remove all but the highest installed version of each atom, ignoring dependencies

  Nothing checks whether another package needs a removed version; `-c` does.
  Effect: destructive (may delete or irreversibly overwrite).
* `-W, --deselect[=<y|n>]` — Remove atoms and `@set`s from the world file, without uninstalling anything

  `n`: removals (`-C`, `-P`, `-c`) leave the world file alone. Otherwise they drop the entries left matching nothing installed, and a targeted `-c` does not keep a target for its world entry.
  * `y`: Yes
  * `n`: No
* `-r, --resume` — Resume the last saved merge

  Takes no atoms: the packages come from the saved merge. Other flags adjust the run, such as `-r -X cat/pkg` to skip one. `em maint cleanresume` discards the saved merge.
* `--info` — Print the system's build configuration, and how the given packages were built

  The profile, CHOST, CFLAGS, FEATURES, USE with its USE\_EXPAND groups, ACCEPT\_KEYWORDS, ACCEPT\_LICENSE and the repositories. For each installed package named, how it was built and its `pkg_info` output, run without network on read-only trees. Never installs anything; `--json` gives JSON, `-v` adds every `@set` and its atoms.

## Depgraph

How far to re-examine installed dependencies.

* `-D, --deep` — Re-examine transitive dependencies

  With `-u`, every installed package in the plan's tree moves to its newest version in its slot. Alone, a dependency on any slot (`:*`) takes the newest slot over an installed one.
* `-N, --newuse` — Reinstall packages whose USE or IUSE would change

  Only packages in the plan are checked; add `-D` to check the whole tree.
* `-U, --changed-use` — Like `-N`, but only when a flag in both the installed and the current IUSE changes

  Flags added to or dropped from IUSE do not count.
* `--resolver <pubgrub|resolvo>` — Solver backend to resolve with \[default: pubgrub\]
  * `pubgrub`: The default PubGrub backend
  * `resolvo`: The resolvo backend (requires the `resolvo` Cargo feature)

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

* `--prefix <DIR>` — Install into DIR without root privileges, counting the host's packages as installed

  The configuration still comes from the host.
* `--local [<DIR>]` — Install into a self-contained prefix with its own packages and configuration

  `--local=` uses `~/.gentoo`; a bare `--local` takes the next word as DIR.
* `--config-root <PATH>` — Read the configuration (profile, make.conf) from this root instead of `--root`
* `-T, --target <TARGET>` — Build for a cross target: a tuple, or a spec file describing one

  A value containing `/` or ending in `.toml` is a spec file, as `em crossdev --print-spec` prints it. Packages go into the target's sysroot, `<EROOT>/usr/<TUPLE>`, configured by its own make.conf; `em crossdev --target T --init-target` sets it up.
* `--root <PATH>` — Install into this root, and read its installed packages
* `--sysroot <PATH>` — Build against the libraries and headers in this root

  Defaults to the `SYSROOT` environment variable. Does not move `--root` or `--config-root`.

## Activity

Where live progress is written.

* `--activity-fd <N>` — Write progress events as JSON lines to file descriptor N

  For a program running `em`; the descriptor is duplicated, so the caller keeps it open.
* `--activity-jsonl <PATH>` — Append progress events as JSON lines to PATH

  For a pipe, use `--activity-fd`.
* `--emergelog` — Also log merges to `var/log/emerge.log` in the root, in Portage's format

  Tools that read Portage's log, such as `qlop`, can then follow `em` merges too.

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.

## Output formats

* `json` — JSON, with `--json` and `-p` or `--info`. Framing: `json`.

## Examples

```
$ em emerge firefox
```
