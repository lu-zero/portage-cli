# Binary packages

`em` builds and reuses GLEP 78 binary packages (`.gpkg.tar`): `-b` and `-B` build them, `-k` and `-K` use
them from `PKGDIR`, and `-g` and `-G` fetch them from binhosts in `binrepos.conf` or `PORTAGE_BINHOST`. This
page covers when a binary package can stand in for a build, and how to share them across boards and targets.

## When a binary package matches

| Field | Must |
|---|---|
| version | be the one planned |
| USE, within `IUSE` | be equal |
| `CHOST` | be equal; an entry without one takes the index's, and an empty one matches anything |
| build-environment key | be equal; a package recorded without one matches anything, but a build that has a key never takes a package without one |

`CHOST` separates the host's tools from a cross target's packages. The build-environment key separates boards
that share a `CHOST` but not an instruction set, say two `riscv64-unknown-linux-gnu` boards built with
`-march=rv64gcv_zvl256b` and `-march=rva23u64`.

The key is a hash of the flags that change the machine code: every `-m` option in `CFLAGS`, `CXXFLAGS` and
`LDFLAGS`, and `-C target-cpu=` and `-C target-feature=` in `RUSTFLAGS`. `-O2`, `-pipe`, `-g`, warnings and
paths do not count. `-march=native` gives the key `native`, since it means a different machine on each host.
Its short form, shown by `em maint binpkg list` and `fingerprint`, is `generic` with no such flags, `native`,
or 12 hex digits.

A file named in `package.env` that changes those flags gives the package its own key. Only plain assignments
there are read, and a `package.env` atom with a slot is not matched when checking for reuse; either way the
worst outcome is a rebuild, never the wrong machine's package.

## Layout

`em` writes Portage's `binpkg-multi-instance` layout, `PKGDIR/<category>/<PN>/<PF>-<BUILD_ID>.gpkg.tar`,
and records the `BUILD_ID` in the package. Older versions of `em` wrote `PKGDIR/<category>/<PF>-<BUILD_ID>.gpkg.tar`;
`em` still reads those, but Portage's `emaint binhost --fix` skips them, so rebuild them before handing the
`PKGDIR` to Portage.

## One PKGDIR per board

The simplest layout, and the one to use for stage builds: no two boards ever see each other's packages.

```bash
export PKGDIR=/var/cache/em-binpkgs/${CHOST}/$(em maint binpkg fingerprint --target "$T")
em --target "$T" -b -k @system
```

## A shared PKGDIR

One `PKGDIR` can hold several boards' builds of the same version; `-k` takes the newest one whose `CHOST` and
key match. Boards may build into it at the same time: `em` takes a lock while it numbers a package and updates
`Packages`. Portage uses a different lock, so do not run `emerge -b` into it at the same time.

```bash
export PKGDIR=/var/cache/em-binpkgs/shared
em --target riscv64-unknown-linux-gnu --root /boards/k1 -b -k @system
em --target riscv64-unknown-linux-gnu --root /boards/k3 -b -k @system
em maint binpkg list     # both boards' packages, told apart by CHOST and key
em maint binpkg prune    # keeps the newest per version, CHOST and key
```

```text
sys-libs/glibc-2.42   3   18.2 MiB  riscv64-unknown-linux-gnu  a1b2c3d4e5f6  -O2 -march=rv64gcv_zvl256b  sys-libs/glibc/glibc-2.42-3.gpkg.tar
sys-libs/glibc-2.42   2   18.1 MiB  riscv64-unknown-linux-gnu  9f8e7d6c5b4a  -O2 -march=rva23u64         sys-libs/glibc/glibc-2.42-2.gpkg.tar
```

## Build tools under `--target`

A cross plan may install build tools such as `cmake` on the host. Those come from, and go to, the host's
`PKGDIR` with the host's `CHOST`, whatever the target board:

```bash
em -b -k dev-build/cmake
em --target "$T" -k -e @system     # reuses the host's cmake package
```

## Binhosts

A `binrepos.conf` can list one binhost per board, picked by priority, or one binhost whose `Packages` index
holds several boards' builds; `em` matches either the same way as a local `PKGDIR`.

```ini
[riscv64-rvv]
sync-uri = https://binhost.example/riscv64/rv64gcv
priority = 10

[riscv64-generic]
sync-uri = https://binhost.example/riscv64/rv64gc
priority = 5
```

## `em maint binpkg`

| Subcommand | Does |
|---|---|
| `verify [--fix]` | check each package's size and checksums; `--fix` moves bad ones aside and reindexes |
| `list` | version, build id, size, `CHOST`, key, `CFLAGS`, path |
| `prune [--dry-run]` | keep the newest build per version, `CHOST` and key |
| `fingerprint [--full] [--host]` | print the key for the current configuration; `--full` shows the flags, `--host` uses the build root |
| `gpg-import` | import the keys used to check signed packages |
