<!-- @generated from em's command line; do not edit -->
# em active set

Register the invocation's `--prefix` or `--local` as the active context

Without arguments, reads from `--prefix`/`--local` flags:
  `em active set --prefix /home/me/prefix`
  `em active set --local=`           (default `~/.gentoo`)
  `em active --local= set`           (same; flags may precede set)
  `em active set --local /other`

With a reference argument, activates an existing entry:
  `em active set my-name`     # by name
  `em active set 0`           # by index
  `em active set /path/to/dir` # by exact path

## Usage

```
em active set [OPTIONS] [REF]
```

## Arguments

* `[REF]` — Reference to an existing entry (name, index, or path) to activate

  If not provided, creates a new entry from --prefix/--local flags.

## Options

* `-h, --help` — Print help (see a summary with '-h')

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
