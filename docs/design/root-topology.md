# Root topology

Which filesystem locations a build touches, how each command-line flag moves
them, and which location satisfies each kind of dependency. The user-facing
walk-through is [root-model.md](../user/root-model.md); why paths leak across
roots is in [paths across several roots](./em-prefix-experiment.md).

## Four roles and the config root

PMS fixes what each role means; only the paths change between runs.

| Role | Variable | What it holds |
|---|---|---|
| base | (the planner's installed view) | what counts as already installed, seeding the plan |
| target root | `ROOT`, `EROOT` | where packages are installed, and their VDB |
| sysroot | `SYSROOT`, `ESYSROOT` | the headers, libraries and `.pc` files `DEPEND` builds against |
| BROOT | `BROOT` | where `BDEPEND` tools run: the build host, native `${CBUILD}` |

The config root is not a fifth role but one global path:
`PORTAGE_CONFIGROOT`, where the profile and `make.conf` come from, `/` unless
`--config-root` says otherwise. `--root` does not move it, as `ROOT=R emerge`
does not. `--prefix` adds a `package.*` and `bashrc` overlay on top of the
host's profile; `--local` keeps its whole configuration inside the prefix.

In a cross build the two configurations really differ: the sysroot's
`make.conf` pins `CHOST` and `CBUILD` and carries the target's USE, while
BROOT's is the host's. `--target` therefore points the config root at the
sysroot, where crossdev writes the target profile.

## What each flag moves

The flags map onto Portage's knobs and override what those knobs override
(`base_roots` in `portage-cli/src/cli.rs`):

| Flags | Target | Base | Config | `package.*` overlay | EPREFIX |
|---|---|---|---|---|---|
| none | `/` | `/` | `/` | | |
| `--root R` | R | R | `/` | | |
| `--config-root C` | `/` | `/` | C | | |
| `--root R --config-root C` | R | R | C | | |
| `--prefix P` | P | `/` | `/` | `P/etc/portage` | P |
| `--local` | `~/.gentoo` | `~/.gentoo` | `~/.gentoo/etc/portage` | `~/.gentoo` | `~/.gentoo` |
| `--target T` | `EROOT/usr/T` | `EROOT/usr/T` | `EROOT/usr/T` | | |
| `--target T --config-root C` | `EROOT/usr/T` | `EROOT/usr/T` | C | | |

- **`--root` and `--prefix`** differ in base and EPREFIX. `--root` starts from an
  empty base, so the whole closure is planned (a stage build), and leaves EPREFIX
  unset. `--prefix` keeps the host as base, so only what the host lacks lands in
  P, and sets EPREFIX so the tree under P is relocatable. Both read the host's
  configuration unless `--config-root` is set; `--root R --config-root R` gives a
  self-contained root, which is what `em setup --root` writes a `make.conf` for.
- **`--local`** is a standalone Prefix in `~/.gentoo` with its own VDB,
  configuration and, once bootstrapped, its own toolchain. It does not need a
  Gentoo host. `--prefix` is the overlay for a Gentoo host; `--local` the full
  closure anywhere (`TopologySource::Local` and `Prefix`).
- **`--target`** points the config root at the sysroot. An explicit
  `--config-root` still wins, as `PORTAGE_CONFIGROOT` does with crossdev's
  `<tuple>-emerge`.
- **`--sysroot S`**, or `SYSROOT` without the flag, is the tree the compiler
  searches. With S equal to `ROOT` the build uses the install tree; with another
  S, `DEPEND` goes to S while `RDEPEND` stays on `ROOT`. S other than `/` is
  rejected when `ROOT` is `/`.

## Which root satisfies a dependency

`Roots::satisfaction_root` (`portage-resolve/src/roots.rs`) answers it, after PMS
table 8.2:

| Class | Satisfied on |
|---|---|
| `BDEPEND`, `IDEPEND` | BROOT |
| `RDEPEND`, `PDEPEND` | the target root |
| `DEPEND` | the base, when it is a merge root apart from the target (`--target T --root R`); otherwise the target on a foreign-arch `--target`, and BROOT on a native build |

Most hard bugs in the cross and stage work were one role standing in for
another: `CTARGET` leaking into the whole sysroot, `CHOST` invisible to
subprocesses, host and target roots confused, the build machine's pkg-config
searching the target sysroot.

Two layers have to agree on this map without sharing code, since one speaks
solver packages and the other CPVs and VDBs:

- the solver stamps `MergeRoot::Target` or `MergeRoot::Host` per dependency class
  (`broot_filtered` and its neighbours in
  `portage-atom-pubgrub/src/provider/solve.rs`); a host-routed package reads its
  data through `package_data()`, which follows `host_aliases`;
- after the solve, `preflight.rs` and `bdepend_avail.rs` check availability
  (`Avail::initial_bdepend`, `initial_depend`), and `portage_resolve::root_closure`
  adds the second plan entries: `host` for `BDEPEND` providers to install on
  BROOT, `base` for `DEPEND` providers to install into a separate sysroot, as
  Portage double-plans them. `merge/mod.rs`'s `entry_roots` routes each entry to
  its root (`Cli::host_roots`, `Cli::sysroot_roots`).

Under `--prefix` the host is read-only, so a `BDEPEND` the host lacks is installed
into the prefix (`Cli::host_roots` returns the outer roots), and availability
reads the host and prefix VDBs together.

## Scenarios

`C` config, `B` base, `T` target, `S` sysroot, `BR` BROOT.

| Scenario | Roots | Notes |
|---|---|---|
| Native stage1, as root | `C=/ B=T=<offset> S=T BR=/` | `em toolchain --root <offset> --setup`, then `em stages --root <offset> --stage1`; every BDEPEND is met on the host |
| Native, unprivileged, Gentoo host | the same, with `/` read-only | only reads of `/` are needed; for a delta into `~/.gentoo` use `--prefix` |
| `--local`, any host | `C=~/.gentoo/etc/portage B=T=S=EPREFIX=~/.gentoo` | BROOT starts as `/` and becomes `~/.gentoo` once its toolchain exists; an empty VDB needs host tools seeded through `package.provided` |
| Cross stage1, as root | `C=B=T=S=/usr/<T> BR=/` | `em crossdev --target <tuple> --setup`: binutils, headers, gcc stage 1, libc, gcc stage 2 |
| Cross stage1, unprivileged | `C=B=T=S=<offset>/usr/<T> BR=<offset>` | `--local` (or `--prefix` on a Gentoo host) first, then cross on top |
| Cross stage3 and stage4 | as either cross row | `@system`, then a custom set, built as target packages |

Whether BROOT holds working tools is a property of what is installed there, found
at run time, not part of the topology: `--local`'s BROOT moves from `/` to
`~/.gentoo` without any root changing.

Building a whole target system never runs a target binary on the host; the host
compiler produces target binaries. Each "this ebuild cannot cross-build" so far
was an environment bug (`BUILD_PKG_CONFIG_LIBDIR`, a leaked `CTARGET`, `CHOST`
missing in subprocesses). Real bootstrap cycles, such as
`gawk → bison → gettext → libxml2 → meson → python → gawk`, are broken by seeding
one member with `--nodeps`, as catalyst does.

## Setting a root up

### `em setup`

Writes the skeleton, `make.conf` and `bashrc`, and for a self-contained root
`repos.conf` and `make.profile` (`portage-cli/src/setup/mod.rs`). It never writes
to `/`.

| Target | What it writes |
|---|---|
| `--prefix P` | an overlay `make.conf` and `bashrc` (`BASHRC_PREFIX` adds `-I$P/usr/include` and the like so the compiler sees the delta), and links to the host's python and base tools in `P/usr/bin`, because ebuilds bake `${EPREFIX}/usr/bin/pythonX.Y` into shebangs |
| `--local` | a self-contained `make.conf` and `bashrc`, `make.profile` linked to the profile matching the host arch (an error when none is registered), and a `package.provided` block for the host tools; no python links, since the prefix builds its own |
| `--root R` | a self-contained `make.conf` with `MAKEOPTS` and `ACCEPT_KEYWORDS`, `repos.conf`, and `make.profile` linked to the host's profile |

A self-contained root must not get the overlay's include flags: the root's libc
headers then shadow a package's own (`gcc`'s `libiberty/obstack.c` against the
root's `obstack.h`).

Without `em setup --local`, a `--local` bootstrap has no profile and no
`package.provided`, so preflight reports the graph's real cycles as failures.

### `em toolchain --setup`

Builds `baselayout → os-headers → python → perl → binutils → glibc → gcc` into
`--root`, `--prefix` or `--local` in one pass (`BootstrapKind::Native`); the libc
step is skipped under `USE=prefix-guest`. It runs `ensure_self_contained_prefix`
first, so an empty destination becomes a toolchain in one command; `/` is
refused. Build-tool DEPEND and RDEPEND are checked against BROOT like BDEPEND, so
an empty `--root` does not pull the host's perl, portage and rsync into the plan.

Do not add `--config-root` to it: a bare `--root DIR` already reads `DIR`'s
configuration once it is set up, and an explicit `--config-root` keeps every
later command on the host's. A `-p` on a root not yet set up fails to find
`make.profile`; that is expected, since setup only runs for real.

### `em crossdev`

```sh
em crossdev --target <tuple> --init-target   # alias repos.conf, sysroot make.conf and profile
em crossdev --target <tuple> --setup         # binutils, headers, gcc 1, libc, gcc 2
em stages --target <tuple> --stage1          # the target's packages.build
em --target <tuple> --emptytree @system      # stage3
```

Add `--prefix <P>` to keep every write under P. `--init-target` writes the
`repos.conf` entry that derives `cross-<tuple>/*` from `::gentoo`
(`write_alias_repo_conf`, a `Location::Alias`, no symlink tree), the sysroot's
`make.conf` and profile (`write_sysroot_config`) and the per-target environment
(`write_cross_env`) into the config overlay. `--target` is the one flag both for
setting a target up and for using it later.

`em select` resolves its configuration with `config_portage_dir_for`: an explicit
`--config-root`, else the `--local` or `--prefix` overlay, else `/etc/portage`.
A bare `--root` does not count, as with `eselect`.

### Two kinds of stage1

Both are in `portage-cli/src/crossdev/stages.rs`:

1. **The toolchain** (`toolchain_plan`): the compiler's own bootstrap. Cross needs
   two gcc stages; native builds glibc and gcc in one pass, because the seed
   compiler already targets the arch.
2. **`packages.build`** (`stage1_plan`, like catalyst's stage1): with a toolchain
   in place, baselayout with `USE=build --nodeps`, then `packages.build` with
   `USE="-* build"`.

stage3 is `@system` in the root; stage4 is stage3 plus a custom set.

## Open

- A truly unprivileged bootstrap on a foreign host, where BROOT itself has to be
  built into writable space.
- A merged sysroot without configuration, through `fuse-overlayfs`.
