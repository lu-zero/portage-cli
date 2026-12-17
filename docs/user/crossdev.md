# Cross-compiling

`em crossdev` does what Gentoo's `crossdev` does: it sets up a target tuple such as
`riscv64-unknown-linux-gnu`, builds a cross toolchain for it, and lets the ordinary `em` commands build
packages for it. It needs no `crossdev` install and writes no overlay to disk.

## How it works

- **One flag, `--target T`**, both sets a target up (`em crossdev --target T --setup`) and uses it
  (`em --target T foo`).
- **The `cross-T` category is a view of `::gentoo`.** `--init-target` adds a `repos.conf` entry that maps
  `cross-T/gcc` onto `sys-devel/gcc` and so on. The toolchain eclasses see the category name and build a
  cross compiler; `em` only supplies the environment.
- **The toolchain runs on the build machine.** `binutils`, `gcc` and the extras install on the host (or the
  prefix) and produce code for `T`. Kernel headers, the libc and LLVM's runtimes go into the sysroot.
- **The sysroot** is `/usr/T`, or `DIR/usr/T` under `--prefix DIR` or `--local DIR`. `crossdev` does not
  take `--root`.

[crossdev package roles](../design/bash-crossdev-matrix.md)
compares each package's treatment with `crossdev`'s.

## Options

| Option | Does |
|---|---|
| `--target T`, `-T T` | the tuple, or a [spec file](#spec-files) |
| `--show-target-cfg` | print the category, sysroot and packages; writes nothing |
| `--print-spec` | print the target's spec as TOML; writes nothing |
| `--init-target` | write the configuration, build nothing |
| `--setup` | build the toolchain into the sysroot; implies `--init-target` |
| `-r`, `--resume` | with `--setup`, skip the steps an earlier run finished |
| `--stage N` | stop after `crossdev`'s stage `N`; implies `--setup` |
| `--ex-pkg CAT/PN` | add an [extra package](#extra-packages), repeatable |
| `--ex-only` | build only the extras on a finished target |
| `-L`, `--llvm` | use clang; see [LLVM](#llvm) |
| `-C`, `--clean` | remove the target |

`-p` previews and `-a` asks before writing, as for emerge.

The tuple's suffix picks the libc: `gnu`, `gnueabi` and `gnueabihf` use glibc, `musl` uses musl, and `elf`,
`eabi` and `newlib` are bare metal with newlib and no kernel headers.

## Set up a target

```bash
em crossdev --target riscv64-unknown-linux-gnu --show-target-cfg
em crossdev -p --target riscv64-unknown-linux-gnu --setup
em crossdev --target riscv64-unknown-linux-gnu --setup
```

`--setup` builds binutils, gcc stage 1, the kernel headers, the libc and the full gcc through the normal merge
path. `--stage N` stops early, and `--setup -r` carries on later:

| Stage | gcc | LLVM |
|---|---|---|
| 0 | baselayout, binutils | baselayout, clang wrappers |
| 1 | gcc stage 1 | kernel and libc headers, compiler-rt |
| 2 | kernel headers | |
| 3 | libc | libc |
| 4 | full gcc, then the extras | libunwind, libc++abi, libc++, then the extras |

Unprivileged, everything moves under the prefix:

```bash
em crossdev --prefix /opt/xp --target riscv64-unknown-linux-gnu --setup
```

Re-running `--init-target` or `--setup` writes only what changed; with `-p` or `-a` it lists the files first.
`em` owns the files it generates (the sysroot's `make.conf`, the `package.*` and `env` files for the
category) and rewrites them on each run, as `crossdev` does. A `[crossdev]` repository it did not write is
left alone.

## Build for the target

```bash
em --target riscv64-unknown-linux-gnu sys-apps/coreutils
em --target riscv64-unknown-linux-gnu --emptytree @system
em stages --target riscv64-unknown-linux-gnu --stage1
```

These install into the sysroot with its `make.conf`. A package needs only its own dependencies there: the
libc and headers from `--setup` satisfy them, so building `@system` first is optional. Run `--init-target` at
least once before using `--target` this way, or nothing resolves.

`sys-devel/gcc` built for the target is a different package from `cross-T/gcc`, the compiler on the host;
upgrading one does not upgrade the other. A `cross-T/...` atom names its target itself, so it needs no
`--target`: `em --prefix /opt/xp -p cross-riscv64-unknown-linux-gnu/gcc`.

## Extra packages

`--ex-pkg` adds a host tool for the target after the toolchain, such as `dev-debug/gdb` or
`sys-devel/rust-std` (the Rust standard library for the tuple):

```bash
em crossdev --target riscv64-unknown-linux-gnu --init-target --ex-pkg dev-debug/gdb --ex-pkg sys-devel/rust-std
em crossdev --target riscv64-unknown-linux-gnu --setup
```

`--init-target` replaces the recorded list each time, so an extra left off a later `--init-target` is dropped,
as in `crossdev`. `--setup` builds what is recorded; on an initialised target it refuses an extra that is not.
An extra must exist in `::gentoo`, and it takes the host's installed version or the newest keyworded one.
Pick a tool nothing in the toolchain already pulls in, or it is hard to tell what the extra added.

## Remove a target

```bash
em crossdev -p --target riscv64-unknown-linux-gnu -C
em crossdev --target riscv64-unknown-linux-gnu -C
```

This unmerges the `cross-T` packages and removes the `T-*` links, the `env.d` entries, the generated
configuration, `usr/lib/gcc/T` and the sysroot. Files shared with other toolchains stay.

## Spec files

`--print-spec` prints what a tuple builds. Edit a copy and pass its path as `--target`; a value containing
`/` or ending in `.toml` is read as a file:

```bash
em crossdev --target riscv64-unknown-linux-gnu --print-spec > k3.toml
$EDITOR k3.toml                 # e.g. cflags = "-O3 -march=rva23u64 -pipe"
em crossdev --target ./k3.toml --setup
```

`--setup` with a spec file applies all of it, replacing what it generated before. With just the tuple it
reads the saved spec and fills only gaps, so hand edits survive. The sysroot gets its own profile, inheriting
the spec's `profile` from `::gentoo` and keeping the spec beside it.

What a spec can say:

- a version or slot on a toolchain package pins it (`compiler = "sys-devel/gcc:15"`), for the sysroot and
  the cross toolchain alike;
- two toolchains: `[system] built-by = "clang"` with `exceptions.gcc = [...]` builds with clang except the
  listed packages, and `--setup` builds gcc and the libc first;
- several `profile` parents, such as the arch profile plus `features/llvm`;
- `[package-use]` flags, `[toolchain.<name>.env]` overrides, and `[make-conf]` variables, which may not set
  `ARCH`, `CBUILD`, `CFLAGS`, `CHOST` or `ROOT`.

A spec is refused if it names other toolchain packages than the tuple's, has gcc and clang without gcc
building the libc, names an undefined toolchain, or pins with a blocker, USE dependency, repository or slot
operator. [Cross sysroot specs](../design/cross-sysroot-spec.md)
maps each part to Portage files.

## LLVM

```bash
em crossdev --target aarch64-unknown-linux-musl -L --setup
em crossdev --target riscv64-unknown-linux-gnu -L --setup
```

The host's clang targets the tuple through per-target wrappers, and the target gets LLVM's runtimes:
`compiler-rt`, `libunwind`, `libcxxabi` and `libcxx`.

- **musl and bare metal** use no gcc at all; the category is `cross_llvm-T`.
- **glibc** needs gcc to build glibc, so the target keeps a gcc toolchain for it and clang builds the rest.
  The category stays `cross-T`, and the sysroot profile adds `features/llvm`. This is a built-in two-toolchain
  spec; `--print-spec` shows it.

`em` writes the `T-clang`, `T-clang++` and `T-clang-cpp` wrappers into the prefix itself, each reading
`etc/clang/cross/T.cfg` there. A spec may use `sys-devel/clang-crossdev-wrappers` instead; under `--prefix`
or `--local`, `em` warns that its scripts read the host's `/etc/clang/cross`.

## Differences from crossdev

- Not implemented: the per-component version selectors (`--b`, `--g`, `--k`, `--l`) and `-S`, the
  per-component overrides, `--ex-gcc`, `--ex-gdb` (use `--ex-pkg dev-debug/gdb`), `-A`, `--host-abi`, `-f`,
  `-P`, `--show-fail-log` and the overlay options. A spec file can pin versions.
- `b`, `g`, `k`, `r`, `u`, `a`, `p`, `t` and `f` are emerge's letters in `em`, so `crossdev` command lines do
  not carry over.
- `--show-target-cfg` prints a table, not `key=value` lines.
- `em` writes no per-target `T-emerge` wrapper; use `em --target T`.
- A `--local` prefix needs its host tools in `package.provided` before `--setup`; see
  [Building stages](stages.md).
