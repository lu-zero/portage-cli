<!-- @generated from em's command line; do not edit -->
# em pkg use

Edit per-package USE flags in package.use

## Usage

```
em pkg use [OPTIONS] <ATOM>
```

## Arguments

* `<ATOM>` — Package atom (e.g. sys-boot/grub or \>=dev-libs/foo-1.0)

## Options

* `-E, -a, --add <FLAG>...` — Enable flags
* `-D, -s, --subtract <FLAG>...` — Disable flags, writing each as `-flag`
* `-R, -P, -d, --drop <FLAG>...` — Remove flags entirely, both `flag` and `-flag`
* `-n, --dry-run` — Preview the resulting entry without writing package.use
* `-i, --info <FLAG>...` — Show descriptions for the given USE flags on this package (metadata.xml/use.local.desc first, falling back to the global profiles/use.desc)
* `--path <FILE>` — Target file inside package.use/ (default: `<cat>-<pkg>`)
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
* `--root <PATH>` — Install into this root, and read its installed packages
* `--sysroot <PATH>` — Build against the libraries and headers in this root

  Defaults to the `SYSROOT` environment variable. Does not move `--root` or `--config-root`.
* `--arch <ARCH>` — Architecture to work for \[default: current system architecture\]
