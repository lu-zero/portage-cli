# System-wide and per-user installs

`em` can be the package manager of the whole machine, or one that belongs to a single user.

- **For the whole host**, run as root, `em` takes Portage's place: it installs into `/` and reads
  `/etc/portage`, exactly as `emerge` does.
- **For one user**, `em` keeps its packages in a directory of that user's, the way Homebrew does, and needs no
  root privileges. On a Gentoo host, `--prefix` adds what the host lacks and uses everything the host already
  has. On any Linux distribution, `--local` sets up a Gentoo Prefix in `~/.gentoo` with its own packages and
  configuration; it borrows the host's compilers until it has built its own.
- **For another system**, `--root` builds a complete one into a directory: a stage, a chroot or an image.

```bash
em setup --local                                   # a per-user Gentoo in ~/.gentoo
em select profile set --local ~/.gentoo default/linux/amd64/23.0/no-multilib
em --local= app-editors/neovim                     # install into it
em active set --local= && eval "$(em active env)"  # put it on PATH
```

`--local=` means the default `~/.gentoo`; a bare `--local` would take the next word as the directory.

## The flags

A Portage install involves several locations, and `em` keeps them apart:

| Role | Portage variable | Holds |
|---|---|---|
| configuration root | `PORTAGE_CONFIGROOT` | the profile, `make.conf`, `package.*` |
| base | | the packages that count as already installed |
| target | `ROOT` | where new packages install, and their VDB |
| sysroot | `SYSROOT` | the headers and libraries a build compiles against |
| build root | `BROOT` | the tools a build runs |

For a plain `em firefox` all of them are `/`. Each flag moves some of them and leaves the rest;
[Root topology](../design/root-topology.md) has how the solver and the builder use them.

| Flag | Target | Base | Configuration | Build root | `EPREFIX` |
|---|---|---|---|---|---|
| none | `/` | `/` | `/` | `/` | |
| `--root DIR` | `DIR` | `DIR` | `/` | `/` | |
| `--prefix DIR` | `DIR` | `/` plus `DIR` | `/` | `/` | `DIR` |
| `--local [DIR]` | `DIR` | `DIR` | `DIR` once it has a profile, `/` before | `DIR` | `DIR` |

`DIR` for `--local` defaults to `~/.gentoo`. `--config-root DIR` moves the configuration on its own, and
`--vdb PATH` points at another installed-package database.

- **`--root`** builds a full system in `DIR`: nothing on the host counts as installed, so an empty `DIR`
  gets the whole dependency closure. This is how a stage or a chroot is built. The configuration still comes
  from the host, as `ROOT=` does for `emerge`.
- **`--prefix`** adds to the host: whatever the host has counts as installed, and only what is missing goes
  into `DIR`. Packages need no root privileges to land there.
- **`--local`** is a Gentoo Prefix of its own, on any Linux host: its own packages, configuration and,
  once built, its own tools. Until then it needs the host's tools listed in its `package.provided`.

`em --prefix B --root A` is the general case: base `A`, new packages into `B`.

Topology flags may come before an applet name (`em --prefix P toolchain`); any other leading flag starts an
emerge command line instead, so `em -p toolchain` plans a package named `toolchain`.

```bash
em --root /var/tmp/stage1 toolchain --setup     # or: em toolchain --root /var/tmp/stage1 --setup
em stages --root /var/tmp/stage1 --stage1

em setup --prefix ~/.gentoo-overlay
em --prefix ~/.gentoo-overlay app-misc/foo

em setup --local
em select profile set --local ~/.gentoo default/linux/amd64/23.0/no-multilib
em toolchain --local ~/.gentoo --setup
```

## `EPREFIX` and prefix-guest

`--prefix` and `--local` set `EPREFIX`, and that changes how ebuilds build: with a non-empty `EPREFIX`,
many take their Gentoo Prefix code paths. `clang`, for example, then defaults its sysroot and its ELF
interpreter to `EPREFIX`.

Those paths depend on the `prefix-guest` USE flag, which says whether the prefix uses the host's C library.
With it on, `virtual/os-headers` uses the host's kernel headers and `em toolchain --setup` builds no libc.
`em setup` leaves the flag to the profile, and a normal Gentoo profile masks it, which is right for `--local`
(it builds its own libc). Gentoo Prefix's rpath profiles force it on.

## Build dependencies

Each dependency class is looked for in its own root:

| Class | Looked for in |
|---|---|
| `BDEPEND`, `IDEPEND` | the build root |
| `DEPEND` | the build root on a native build; the sysroot when cross-compiling |
| `RDEPEND`, `PDEPEND` | the target |

A package can be needed twice: once as a tool on the build root and once at run time in the target. `em`
plans both copies when both are missing, as Portage does. Under `--prefix` the host is read-only, so a tool
the host lacks is installed into the prefix.

An installed package kept at its version brings only its run-time dependencies, unless `--deep` is given
with `--with-bdeps`, which is on by default for installs. `-k`, `-K`, `-g` and `-G` turn it off, as do
`--with-bdeps-auto n` and `--with-bdeps n`. `em depclean` keeps build dependencies unless `--with-bdeps n`.

## Cross-compiling into another directory

`em --target TUPLE` reads the target's configuration from `/usr/TUPLE` and installs there. Adding
`--root DIR` installs into `DIR` instead, keeping that configuration; build tools still run from the host.
`--sysroot DIR` sets what the build compiles against: equal to `--root`, builds use the install tree.

## Chains inside a `--prefix`

A build compiles against the host's `/`, not the prefix, so a package does not see another one installed
into the same prefix earlier in the run. Each build system finds its dependencies its own way, and `em`
does not add per-build-system search paths. Instead, set them in `/etc/portage/bashrc`, which `em` sources
before every phase, after each profile's `profile.bashrc`:

```bash
# /etc/portage/bashrc: let builds into an em --prefix see what is already there
if [[ -n ${ROOT} && ${ROOT%/} != "" && ${ROOT%/} != "${SYSROOT%/}" ]]; then
    _ov=${ROOT%/}; _ld=$(get_libdir)
    export PKG_CONFIG_PATH="${_ov}/usr/${_ld}/pkgconfig:${_ov}/usr/share/pkgconfig${PKG_CONFIG_PATH:+:${PKG_CONFIG_PATH}}"
    export CPPFLAGS="-I${_ov}/usr/include ${CPPFLAGS}"
    export LDFLAGS="-L${_ov}/usr/${_ld} -Wl,-rpath,${_ov}/usr/${_ld} ${LDFLAGS}"
    # CMake's find_package needs CMAKE_PREFIX_PATH=${_ov}/usr as well
fi
```

The hook sees `ROOT`, `SYSROOT`, `BROOT`, `EPREFIX`, `PORTAGE_CONFIGROOT` and the flag variables; files
that `package.env` names are applied too. `--root` needs none of this, since its builds find their
dependencies on the host, and neither does `--local`, which compiles against itself.

## Binary packages

Whether a package is built or taken from a binary package does not depend on the roots: both produce an
image that is merged the same way. [Binary packages](binhost.md) covers `-k`, `-K` and binhosts.
