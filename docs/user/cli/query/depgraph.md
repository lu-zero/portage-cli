<!-- @generated from em's command line; do not edit -->
# em query depgraph

Display full dependency tree

## Usage

```
em query depgraph [OPTIONS] <ATOM>...
```

## Arguments

* `<ATOM>...` — Atom(s) to resolve and display the dependency tree for

## Options

* `--autosolve-use` — Let the solver change USE flags to satisfy REQUIRED\_USE
* `-e, --emptytree` — Rebuild the whole dependency tree, as if nothing were installed
* `-o, --onlydeps` — Only show dependencies, excluding the given atoms themselves from the tree
* `--with-bdeps` — With `--deep`, also follow the build-time deps of installed packages that are kept
* `--root-deps` — Require only RDEPEND, not DEPEND, to be met in the target root
* `-f, --format <FORMAT>` — Output format \[default: pretty\]
  * `pretty`: The plan, as `-p` prints it
  * `json`: Machine-parsable JSON
  * `tree`: An indented dependency tree
* `-h, --help` — Print help (see a summary with '-h')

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

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.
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
* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `--arch <ARCH>` — Architecture to work for \[default: current system architecture\]
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
* `--vdb <PATH>` — Installed-package database to read (default: the root's `/var/db/pkg`)

## Output formats

* `pretty` — The plan, as `-p` prints it. The default.
* `json` — JSON. Framing: `json`.
* `tree` — An indented dependency tree

## Examples

```
$ em query depgraph zlib
```
