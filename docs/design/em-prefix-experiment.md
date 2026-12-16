# Paths across several roots

Why `--prefix`, EPREFIX handling, baselayout and the host tool links exist, and
which kind of bug each one answers. The root model itself is in
[root topology](./root-topology.md); how to use a prefix's own compiler is in
[prefix-toolchain.md](../user/prefix-toolchain.md).

## The problem

Portage and the ebuild tree assume that `ROOT`, `EPREFIX`, `SYSROOT`, `BROOT`
and `PATH` tell one consistent story for a run:

- ebuilds and eclasses hard-code tools under the prefix (`${EPREFIX}/bin/bash`,
  shebangs, `toolchain.eclass`'s `--prefix=${EPREFIX}/usr`);
- autoconf, meson, cmake and pkg-config probe whatever tree they are pointed at,
  or the host's default paths, and bake the result into the build;
- the filesystem layout, merged `/usr` or not, comes from `sys-apps/baselayout`,
  not from the package manager.

`em --prefix P --target T` uses three places at once: the host `/` (BROOT and
its tools), the overlay prefix `P`, and the sysroot `P/usr/<tuple>`. A plain
emerge on a Gentoo host rarely meets all three, so `em` hits these assumptions
more often.

## Failure modes

| Mode | What goes wrong |
|------|-----------------|
| Leaked path | a script or eclass bakes `${EPREFIX}/…`, or a host path, that is wrong for this layout |
| Wrong probe | the build finds the host's `gcc`, headers or `.pc` files, or a half-empty prefix |
| Layout | the profile is merged-usr, the disk has `usr/bin` but no `bin`, and `${EPREFIX}/bin/bash` is missing |
| Identity | files installed as `cross-T/glibc` while a dependency asks for `sys-libs/glibc` |
| Order | runtime cycles put an empty virtual before its provider |

They stack: fixing one does not fix the others.

## One mechanism per concern

- **Layout: merge baselayout.** `em setup` merges it, once, into the outer
  prefix, `crossdev --setup` and `toolchain_plan` into the sysroot, and
  `stages --stage1` into the stage root. Keep the merged-usr profile and make
  the disk match it; switching the profile to split-usr only hides a missing
  baselayout.
- **Tools the ebuilds expect under the prefix: link the host's.**
  `HOST_BASE_TOOLS` (`setup/mod.rs`) links host binaries and python into
  `${EPREFIX}/usr/bin`, so hard-coded paths resolve without building a Prefix
  userland. This works around leaked paths; it should not keep growing.
- **Host code generators: adjust the variables.** For the packages
  `EbuildShell::is_cross_host_codegen` names (cross binutils, gcc, gdb and the
  clang wrappers), the shell remaps `EPREFIX`, `ESYSROOT` and `PATH`. Their
  `./configure --prefix=${EPREFIX}/usr` also decides where `make install` puts
  files under `${D}`, so the flip is not cosmetic. Under a plain `--root` with no
  EPREFIX, the root becomes EPREFIX and `ROOT` becomes `/`, as under `--local`,
  reusing the EPREFIX merge path (`ed_image_dir`). `SYSROOT` and `ESYSROOT`
  stay on the root.
- **The EPREFIX a package bakes into its own files.** `Roots::build_eprefix` is
  `eprefix` only while `EROOT = ROOT + EPREFIX` holds, and empty when `--root`
  or a `--target` sysroot moved the merge root. Callers that fill a build's
  `EPREFIX` read `build_eprefix`, never `eprefix`: reading `eprefix` put the
  prefix into `libffi`'s and `zlib`'s `.pc` files.
- **Stage1 USE.** Stage1 runs with `USE="-* build"` plus the profile's
  `BOOTSTRAP_USE`, and with `--autosolve-use`, which restores the defaults an
  eclass needs (the first provider of an `app-alternatives` package) instead of
  hard-coding flags.
- **Order.** `install_order` repairs runtime cycles when moving an edge is
  legal. It does not reorder across a build-time path; that is a library
  identity problem.

## The intended sequence

1. `em setup` (`--prefix`, `--local` or `--root`): skeleton, configuration,
   host tool links for an overlay, baselayout.
2. `em crossdev --setup`: the toolchain into the sysroot.
3. `em stages --stage1`: the build set under the stage1 USE.
4. Ordinary packages with full USE.

Emerging a large set into an empty sysroot without steps 1 to 3 fails, and the
failure is not the solver's.

## Open

- **Library identity.** After `crossdev --setup`, the libc's files are in the
  sysroot but registered as `cross-T/*` on the outer tree, so a plan for an
  ordinary package can pull `sys-libs/glibc` again.
- **A bare `--root`'s repository overlay** is written but not always read.
- The host code generator list could become a general rule for host-side
  EPREFIX handling.
- Topology flags (`use_outer_eroot`, `into_sysroot`, …) could become one type.
