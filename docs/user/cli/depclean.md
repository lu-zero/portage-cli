<!-- @generated from em's command line; do not edit -->
# em depclean

Remove packages nothing needs

**Effect:** destructive (may delete or irreversibly overwrite).

## Usage

```
em depclean [OPTIONS] [ATOMS]...
```

## Arguments

* `[ATOMS]...` — Clean only these packages and their dependencies, keeping everything else

## Options

* `-p, --pretend` — Show what would be done, without doing it
* `--vdb <PATH>` — Installed-package database to read (default: the root's `/var/db/pkg`)
* `-h, --help` — Print help (see a summary with '-h')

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

## Merge

How the solver and build scheduler behave.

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

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.
