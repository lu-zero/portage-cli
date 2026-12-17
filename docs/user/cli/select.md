<!-- @generated from em's command line; do not edit -->
# em select

Choose the profile, repositories, compilers and other settings

## Usage

```
em select [OPTIONS] <COMMAND>
```

## Commands

* [`profile`](select/profile.md) — Select the profile
* [`repository`](select/repository.md), `repos` — Manage local repositories (overlays)
* [`compiler`](select/compiler.md), `gcc` — Select the active compiler profile
* [`binutils`](select/binutils.md) — Select the active binutils profile
* [`linker`](select/linker.md) — Select the active linker profile
* [`clang`](select/clang.md) — Select the active LLVM/clang slot
* [`pkgconf`](select/pkgconf.md) — Select the pkg-config backend and create the \<CTARGET\>-pkg-config wrapper
* [`mirrors`](select/mirrors.md), `mirror` — Choose the distfile mirrors
* [`news`](select/news.md) — Read and manage news items
* [`glsa`](select/glsa.md) — Check for and fix security advisories (GLSAs)

## Options

* `--arch <ARCH>` — Architecture to work for \[default: current system architecture\]
* `--repo <PATH>` — Read this repository only

  Otherwise the repositories come from `repos.conf`: searches read all of them, other commands the main one.
* `-p, --pretend` — Show what would be done, without doing it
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
