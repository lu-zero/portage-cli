<!-- @generated from em's command line; do not edit -->
# em grep

Search inside ebuilds and eclasses

**Effect:** read-only.

## Usage

```
em grep [OPTIONS] <PATTERN> [TARGETS]...
```

## Arguments

* `<PATTERN>` — Text to search for, or a regular expression with `-e`
* `[TARGETS]...` — Packages to search: `cat/pkg`, `cat/`, a package name or an atom such as `>=cat/pkg-1.2`

  The default is every package.

## Options

* `-I, --invert-match` — Print the lines that do not match
* `-i, --ignore-case` — Ignore case
* `-N, --atom-name` — Label matches with `cat/pkg-ver` instead of the ebuild's path
* `-c, --count` — Print each matching file's label and match count instead of the lines
* `-l, --list` — Print only the labels of files that match
* `-L, --invert-list` — Print only the labels of files that do not match
* `-e, -x, --regexp` — Read PATTERN and `-S` as regular expressions
* `-J, --installed` — Search the ebuilds installed packages were built from, instead of the repository
* `-E, --eclass` — Search eclasses instead of ebuilds (targets are ignored)
* `-s, --skip-comments` — Skip lines that are comments (first non-blank character is `#`)
* `-R, --show-repo` — Label matches with `cat/pkg-ver::repo` instead of a path
* `-S, --skip <PATTERN>` — Also skip lines matching this pattern, read like PATTERN
* `-B, --before <N>` — Print N lines of context before each match
* `-A, --after <N>` — Print N lines of context after each match
* `-q, --no-filename` — Print bare matching lines with no label
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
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

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.

## Examples

```
$ em grep PYTHON_COMPAT dev-python/setuptools
```
