<!-- @generated from em's command line; do not edit -->
# em active

Set a default `--prefix` or `--local` for commands that name neither

## Usage

```
em active [OPTIONS] [COMMAND]
```

## Commands

* [`show`](active/show.md) — Show the registered active prefix/local
* [`set`](active/set.md) — Register --prefix/--local as active or activate an existing entry
* [`clear`](active/clear.md) — Clear the active context (or all entries with --all)
* [`env`](active/env.md) — Print shell exports for the active context
* [`list`](active/list.md) — List all registered prefix/local entries
* [`add`](active/add.md) — Add a new prefix/local entry
* [`remove`](active/remove.md) — Remove a registered entry

## Options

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

## Global options

* `--color <WHEN>` — When to colour the output \[default: auto\]
  * `auto`: Colour when stdout is a terminal.
  * `always`: Always colour.
  * `never`: Never colour.

## Examples

**Register ~/.gentoo**

```
$ em active set --local=
```

**Flags may precede set**

```
$ em active --local= set
```
