<!-- @generated from em's command line; do not edit -->
# em use

Enable, disable and look up USE flags in make.conf

## Usage

```
em use [OPTIONS]
```

## Options

* `-E, -a, --add <FLAG>...` — Enable flags
* `-D, -s, --subtract <FLAG>...` — Disable flags, writing each as `-flag`
* `-R, -P, -d, --drop <FLAG>...` — Remove flags entirely, both `flag` and `-flag`
* `-n, --dry-run` — Preview the resulting value without writing make.conf
* `-e, --expand <VAR>` — Edit a USE\_EXPAND variable, such as VIDEO\_CARDS, instead of USE
* `-L, --list-expand` — List the profile's USE\_EXPAND variables with their make.conf values
* `-i, --info <FLAG>...` — Describe these USE flags, or every flag when none is given

  Reads profiles/use.desc and use.local.desc, unless `-g` or `-l` picks one.
* `-g, --global` — With `-i`, only global flags (profiles/use.desc)
* `-l, --local-desc` — With `-i`, only per-package flags (profiles/use.local.desc)

  `em query uses <atom>` shows one package's flags.
* `--make-conf <PATH>` — make.conf to edit (default: the one `--config-root`, `--local` or `--prefix` selects)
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
