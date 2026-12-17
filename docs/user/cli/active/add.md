<!-- @generated from em's command line; do not edit -->
# em active add

Add a new entry without activating it

Examples:
  `em active add --prefix /home/me/prefix my-prefix`
  `em active add --local /home/me/.gentoo my-gentoo`
  `em active add --local=`  # adds ~/.gentoo with auto-generated name

## Usage

```
em active add [OPTIONS] [NAME]
```

## Arguments

* `[NAME]` — Name for the entry (default: the directory's name)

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
