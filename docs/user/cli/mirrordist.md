<!-- @generated from em's command line; do not edit -->
# em mirrordist

Build or update a distfiles mirror

**Effect:** modifies state.

## Usage

```
em mirrordist [OPTIONS] [REPO]
```

## Arguments

* `[REPO]` — Repository, by `repos.conf` name or path (default: the main one)

## Options

* `--repos-dir <DIR>` — Where the repositories an overlay builds on are
* `--distfiles <DIR>` — Distfiles directory to populate
* `-j, --jobs <JOBS>` — Downloads to run at once
* `--delete` — Delete distfiles no longer referenced by any ebuild. Effect: destructive (may delete or irreversibly overwrite).
* `--deletion-delay <DURATION>` — Grace period before an orphaned file is deleted (e.g. `7d`, `72h`) \[default: 7d\]
* `--deletion-db <FILE>` — Deletion-grace state file (default: `$XDG_STATE_HOME/em/mirrordist/<repo>-*.json`)
* `--success-log <FILE>` — Tab-delimited log of fetched files (appended)
* `--failure-log <FILE>` — Tab-delimited log of fetch failures (appended)
* `--scheduled-deletion-log <FILE>` — Write the files scheduled for deletion, grouped by date, to FILE
* `--whitelist-from <FILE>...` — Files naming distfiles `--delete` must keep, one per line; `#` starts a comment
* `--verify-existing-digest` — Re-hash already-present files instead of trusting their size
* `--gentoo-mirrors-fallback` — Also try GENTOO\_MIRRORS when an ebuild's own URIs fail
* `--delete-allow-incomplete` — Allow --delete even when some ebuilds had no metadata cache entry
* `-p, --pretend` — Show what would be done, without doing it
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
