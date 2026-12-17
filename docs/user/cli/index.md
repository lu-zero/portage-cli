<!-- @generated from em's command line; do not edit -->
# em

A package manager for Gentoo, reading Portage's configuration and repositories

## Usage

```
em [OPTIONS] [COMMAND]
```

## Commands

* [`ebuild`](ebuild.md) — Run the phases of one ebuild
* [`maint`](maint.md) — System maintenance and health checks
* [`portageq`](portageq.md) — Answer Portage's queries for scripts: installed versions, paths, variables
* [`sync`](sync.md) — Sync repositories with git or rsync
* [`depclean`](depclean.md) — Remove packages nothing needs
* [`regen`](regen.md) — Regenerate the metadata cache
* [`quickpkg`](quickpkg.md) — Create binary packages from installed files
* [`mirrordist`](mirrordist.md) — Build or update a distfiles mirror
* [`query`](query.md) — Query package information
* [`clean`](clean.md) — Remove distfiles and binary packages no longer needed
* [`use`](use.md) — Enable, disable and look up USE flags in make.conf
* [`pkg`](pkg.md) — Edit per-package configuration: package.use, .accept\_keywords, .mask and .env
* [`revdep`](revdep.md) — Rebuild packages linked against missing shared libraries
* [`read`](read.md) — Read the messages packages logged while building
* [`log`](log.md) — Show merge history and times, and what is merging now
* [`grep`](grep.md) — Search inside ebuilds and eclasses
* [`search`](search.md) — Search package names and descriptions
* [`atom`](atom.md) — Parse package atoms and print them normalized
* [`select`](select.md) — Choose the profile, repositories, compilers and other settings
* [`active`](active.md) — Set a default --prefix or --local for commands that name neither
* [`setup`](setup.md) — Create the layout of a --local or --prefix install
* [`crossdev`](crossdev.md) — Set up a cross-compilation target and build its toolchain
* [`toolchain`](toolchain.md) — Build a native compiler and C library into a new root
* [`stages`](stages.md) — Build a stage1 or stage3 system into --root
* [`etc`](etc.md) — Review and merge updated configuration files
* [`env`](env.md) — Regenerate /etc/profile.env and the ld.so cache
* [`completion`](completion.md) — Print a shell completion script
* [`emerge`](emerge.md) — Install, update and remove packages (default)

## Options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.
* `-h, --help` — Print help (see a summary with '-h')
* `-V, --version` — Print version

## Examples

**Update @world**

```
$ em -ua @world
```

**Find a file's owner**

```
$ em query belongs /usr/bin/python
```

**List profiles**

```
$ em select profile list
```
