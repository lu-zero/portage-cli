# crossdev package roles

Which cross toolchain packages build as host tools and which as target
libraries, in Gentoo's `crossdev` and in `em crossdev`. This covers the
`cross-<tuple>/*` and `cross_llvm-<tuple>/*` packages built on the host; an
ordinary package built into a sysroot with `--target` is a different job.

## One authority: package.env

`crossdev` decides a package's role when it writes the package's
`package.env` entry, by the letter of the step that selected it: the kernel
headers (K) and the libc (L) get the target's ABI, everything else the host's
ABI plus `TARGET_ABI` and the `TARGET_*` variables. `em` writes the same files
(`cross_env_entries`, `multilib::env_block`) into the outer config root.

| | crossdev | `em crossdev` |
|---|---|---|
| Which packages | step letters | `packages()` and the stages |
| The overlay | a symlink tree on disk | a virtual `Location::Alias` in `repos.conf` |
| Each package's environment | `package.env` and `env/*` | the same files |
| Building | host emerge of `cross-<tuple>/<pn>` | `em` merge on the outer roots (`use_outer_eroot`) |

When a phase runs, the shell reads the role back from the sourced environment:
`TARGET_ABI` set means a host tool; `CTARGET` set, no `TARGET_ABI` and `CTARGET`
other than `CHOST` means a target package. The eclasses still derive `CTARGET`
from the category. A few compilers also need `PATH`, `EPREFIX`, `ESYSROOT` and
`-idirafter` adjusted for host code generation; those are named in
`EbuildShell::is_cross_host_codegen`. A planner-stamped build class used to sit
beside `package.env` and was removed, so there is one source of truth.

## GCC model (`cross-<tuple>/…`)

| Package | Letter | Environment | Host codegen adjustments |
|---------|--------|-------------|--------------------------|
| binutils | B | host, `TARGET_*` | yes |
| gcc | G | host, `TARGET_*` | yes |
| gdb (extra) | D | host, `TARGET_*` | when built as a cross gdb |
| linux-headers | K | target | no |
| glibc, musl, newlib | L | target | no |

## LLVM model (`cross_llvm-<tuple>/…`)

| Package | Letter | Environment | Host codegen adjustments |
|---------|--------|-------------|--------------------------|
| clang-crossdev-wrappers | C | host, `TARGET_*` | yes |
| linux-headers | K | target | no |
| musl, newlib | L | target | no |
| compiler-rt | R | host, `TARGET_*` | no |
| libunwind | U | host | no |
| libcxxabi | A | host | no |
| libcxx | P | host | no |

The LLVM runtimes take the host environment although they install target code
under `/usr/${CTARGET}`: the ebuilds handle that with the host clang and
`CTARGET`, not through the `package.env` ABI. Extras from `--ex-pkg` (X) take
the host environment.

## Checking against crossdev

The letters and their environments come from the host's `/usr/bin/crossdev`.
To recheck: search it for `set_env` and `pkglist`, and compare a target it set
up, under `/etc/portage/env/cross-*` (a host package has `TARGET_ABI=`, a K or L
package a target `ABI=` and no `TARGET_ABI=`), with what `em crossdev` writes
for the same tuple.

See also [`em crossdev`](../user/crossdev.md) and [root topology](./root-topology.md).
