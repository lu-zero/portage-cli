<!-- @generated from em's command line; do not edit -->
# em search

Search package names and descriptions

**Effect:** read-only.

## Usage

```
em search [OPTIONS] [PATTERN]
```

## Arguments

* `[PATTERN]` — Regular expression to look for, ignoring case (needed unless `--all`)

## Options

* `-a, --all` — List every package
* `-S, --desc` — Search package descriptions instead of names
* `-N, --name-only` — Show only package name, no description
* `-H, --homepage` — Show homepage instead of description
* `--search-index <y|n>` — `n`: match descriptions from the md5-cache, not `metadata/pkg_desc_index`
  * `y`: Yes
  * `n`: No
* `-R, --show-repo` — Show the repository each package comes from, as `category/name::repo`
* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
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
$ em search firefox
```
