<!-- @generated from em's command line; do not edit -->
# em quickpkg

Create binary packages from installed files

## Usage

```
em quickpkg [OPTIONS] <ATOMS>...
```

## Arguments

* `<ATOMS>...` — Packages: atoms, sets such as `@system`, or `/var/db/pkg/cat/pf` paths

## Options

* `--include-config` — Include the configuration files CONFIG\_PROTECT covers
* `--include-unmodified-config` — Include the configuration files CONFIG\_PROTECT covers that are still as installed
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
