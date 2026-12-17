<!-- @generated from em's command line; do not edit -->
# em query

Query package information

**Effect:** read-only.

## Usage

```
em query [OPTIONS] <COMMAND>
```

## Commands

* [`belongs`](query/belongs.md) — Find which package owns a file
* [`check`](query/check.md) — Verify checksums of installed package
* [`depends`](query/depends.md) — List packages depending on an atom
* [`depgraph`](query/depgraph.md) — Display full dependency tree
* [`files`](query/files.md) — List files installed by a package
* [`has`](query/has.md) — List installed packages by the value of a recorded field
* [`hasuse`](query/hasuse.md) — List packages with a given USE flag in IUSE
* [`keywords`](query/keywords.md) — Display keyword status across architectures
* [`list`](query/list.md) — List installed/available packages matching a pattern
* [`meta`](query/meta.md) — Display package metadata (maintainer, homepage, etc.)
* [`size`](query/size.md) — Display total file size of a package
* [`uses`](query/uses.md) — Display USE flags for a package
* [`which`](query/which.md) — Print full path to the ebuild for a package

## Options

* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `--arch <ARCH>` — Architecture to work for \[default: current system architecture\]
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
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

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.

## Examples

```
$ em query depgraph zlib
```

```
$ em query belongs /usr/bin/python
```

```
$ em query list -I
```
