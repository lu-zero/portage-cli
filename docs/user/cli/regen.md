<!-- @generated from em's command line; do not edit -->
# em regen

Regenerate the metadata cache

## Usage

```
em regen [OPTIONS] [REPOS]...
```

## Arguments

* `[REPOS]...` — Repositories to regenerate, by name or path

  The default is all but the main repository, whose cache comes with it.

## Options

* `-o, --output <DIR>` — Write cache files to this directory instead of metadata/md5-cache, keeping its other entries unless `--replace` is given
* `--merge` — Keep the cache's entries this run does not write (the default with `--output`)
* `--replace` — Make the run's entries the whole cache, dropping those of removed ebuilds (the default without `--output`)
* `--only <CAT/PKG>...` — Regenerate only these packages: their entries are replaced, removed versions included, and the rest of the cache is kept
* `--repos-dir <DIR>` — Where the repositories an overlay builds on are
* `-j, --jobs <JOBS>` — Parallel jobs
* `--dedup` — Drop repeated top-level dependency entries before writing
* `-v, --verbose...` — More output: `-v` labels each build phase, `-vv` and `-vvv` add debug and trace logs

  `RUST_LOG` selects logs in more detail.
* `-q, --quiet` — Suppress non-error output
* `-h, --help` — Print help (see a summary with '-h')

## Activity

Where live progress is written.

* `--activity-fd <N>` — Write progress events as JSON lines to file descriptor N

  For a program running `em`; the descriptor is duplicated, so the caller keeps it open.
* `--activity-jsonl <PATH>` — Append progress events as JSON lines to PATH

  For a pipe, use `--activity-fd`.
* `--emergelog` — Also log merges to `var/log/emerge.log` in the root, in Portage's format

  Tools that read Portage's log, such as `qlop`, can then follow `em` merges too.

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
