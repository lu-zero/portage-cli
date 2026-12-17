# Introduction

`em` is one binary that does the work of Portage's command-line tools. Each tool becomes an applet:

| Gentoo tool | `em` |
|---|---|
| `emerge` | `em` (the default applet) |
| `equery`, `qlist`, `qfile` | `em query` |
| `euse` | `em use` |
| `emaint` | `em maint` |
| `dispatch-conf`, `etc-update` | `em etc` |
| `eclean` | `em clean` |
| `genlop` | `em log` |

[Applets](applets.md) has what each one covers and what it still lacks. `em` is pre-release; for a mature Rust
take on Gentoo package management, see [pkgcraft](https://pkgcraft.github.io/).

## Install

```bash
cargo install --path portage-cli     # from a checkout of this repository
eval "$(em completion bash)"         # or zsh; fish: em completion fish | source
```

`em` is not on crates.io: it depends on a fork of `brush` fetched from git.

## Everyday use

```bash
em -s firefox                 # search names (-S also searches descriptions)
em -p firefox                 # show the plan without building
em firefox                    # build and install, with dependencies
em -uD @world                 # upgrade everything
em -1 foo                     # install without adding to the world file
em -c                         # remove what @world does not need
em query belongs /usr/bin/python
em use -a png                 # enable a flag in make.conf
em sync
```

A leading flag such as `-p` or `-uD` makes the rest of the line an emerge command line. To reach an applet,
name it first: `em toolchain -p`, not `em -p toolchain`, which plans a package called `toolchain`.

`-v` labels each build phase; `-vv` and `-vvv` add `em`'s debug and trace logs.

## Where `em` installs

By default `em` installs into `/`, like `emerge` run as root. Four flags move it:

| Flag | Installs into | Reads configuration from |
|---|---|---|
| `--root DIR` | `DIR`, using the host's build tools | the host, unless `--config-root` |
| `--prefix DIR` | `DIR`, treating the host's packages as installed | the host |
| `--local [DIR]` | a self-contained prefix, `~/.gentoo` by default | the prefix |
| `--target TUPLE` | a cross sysroot for `TUPLE` | the target's configuration |

[System-wide and per-user installs](root-model.md) explains each one; [Cross-compiling](crossdev.md) covers `--target`.

## Dependency cycles

Some build-time cycles have no valid order, typically when bootstrapping a new root. When a USE flag closes
the cycle, `em` builds that package twice: first with the flag off, then with it on once the rest of the cycle
is built.

```text
[ebuild  N     ] sys-apps/util-linux-2.42.3  USE="… -nls -pam -su …" (built again below)
[ebuild  N     ] app-text/build-docbook-catalog-2.4
…
[ebuild  N     ] app-text/po4a-0.74-r1
[ebuild   R    ] sys-apps/util-linux-2.42.3  USE="… nls pam su …"
```

Flags that `REQUIRED_USE` ties to the first one go off with it (`su? ( pam )` above); a flag the profile forces
stays on. If a run stops between the two builds, `em -r` does the rebuild. `--cycle-split=n` turns this off.

## Configuration

`em` reads `make.conf`, `repos.conf`, `package.*` and the profile from the configuration root, which is `/`
unless `--config-root` or `--local` moves it. `--root` and `--prefix` leave it on the host, as `ROOT=` does
for `emerge`. There is no per-user `make.conf`.

A build sees only the `FEATURES` `em` implements: `test`, `keepwork`, `keeptemp`, `noclean`, `nostrip`,
`binpkg-signing`, `binpkg-request-signature`, `binpkg-multi-instance`, `preserve-libs` (on unless
`-preserve-libs`) and `userpriv` when not building as root. There is no sandbox, `ccache` or `distcc` yet.

## Repositories in redb

An `em` built with the `redb` and `sync-gix` features can keep a repository in a database file,
`<location>.redb`, instead of a checkout: set `sync-type = git-redb` in its `repos.conf` entry and run
`em sync`. Only `em` can sync it, and the format may still change; deleting the file and syncing again
imports it afresh. [Repository storage](../design/tree-storage.md) has the design.

## Reporting problems

Include the command, its full output with `-v`, `em --version`, and the relevant parts of `make.conf` and the
profile. The same plan from `emerge -p` helps tell an `em` bug from a tree problem.
