<!-- @generated from em's command line; do not edit -->
# em maint

System maintenance and health checks

## Usage

```
em maint [OPTIONS] <COMMAND>
```

## Commands

* [`binhost`](maint/binhost.md) — Generate binary package metadata index
* [`binpkg`](maint/binpkg.md) — Inspect, verify and prune the local binary packages
* [`cleanconfmem`](maint/cleanconfmem.md) — Does nothing: em keeps no configuration-memory file
* [`cleanresume`](maint/cleanresume.md) — Discard saved resume lists
* [`logs`](maint/logs.md) — Prune the build.log files finished merges leave in the build tree
* [`merges`](maint/merges.md) — Unavailable: em keeps no failed-merge registry
* [`movebin`](maint/movebin.md) — Apply package moves to binary packages
* [`moveinst`](maint/moveinst.md) — Apply package moves to installed packages
* [`regen-use`](maint/regen-use.md) — Regenerate profiles/use.local.desc from metadata.xml
* [`revisions`](maint/revisions.md) — Clear the recorded repository revisions
* [`sync`](maint/sync.md) — Sync repositories with git or rsync
* [`world`](maint/world.md) — Check (and optionally fix) problems in the world file

## Options

* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `-q, --quiet` — Suppress non-error output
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
