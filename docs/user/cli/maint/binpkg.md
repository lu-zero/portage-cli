<!-- @generated from em's command line; do not edit -->
# em maint binpkg

Inspect, verify and prune the local binary packages

## Usage

```
em maint binpkg [OPTIONS] <COMMAND>
```

## Commands

* [`verify`](binpkg/verify.md) — Check each indexed package's size and checksums against its file
* [`list`](binpkg/list.md) — List indexed binary packages (cpv, build-id, size, path)
* [`prune`](binpkg/prune.md) — Keep only the newest BUILD\_ID per package, deleting older ones
* [`fingerprint`](binpkg/fingerprint.md) — Print the key that identifies this configuration's binary packages
* [`gpg-import`](binpkg/gpg-import.md) — Import an armored OpenPGP public key into the GPG verify keyring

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
* `--root <PATH>` — Install into this root, and read its installed packages
* `--sysroot <PATH>` — Build against the libraries and headers in this root

  Defaults to the `SYSROOT` environment variable. Does not move `--root` or `--config-root`.
* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `-q, --quiet` — Suppress non-error output
* `--arch <ARCH>` — Architecture to work for \[default: current system architecture\]
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
* `-p, --pretend` — Show what would be done, without doing it
* `--vdb <PATH>` — Installed-package database to read (default: the root's `/var/db/pkg`)
