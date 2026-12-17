# Dependency resolver

What `em` had to model to reach emerge's plans, and how its two resolvers,
pubgrub and resolvo, compare. The pipeline around the solve is in
[architecture.md](./architecture.md#the-em--p-pipeline).

## What matching emerge takes

Each item below was once a large difference between `em -p` and `emerge -p`
on the same target. They are listed because each is easy to undo by accident.

### Installed packages stay unless something needs them to move

Every VDB entry is registered with the solver under `InstalledPolicy::Favor`:
the installed version is kept while it satisfies every constraint, and an
explicit target or `-uD` asks for the newest instead.

- An installed version the repository no longer offers, such as one a revbump
  replaced, is registered from its VDB entry with its recorded dependencies
  (`PackageRepository::installed_for`), or with none, so the solver can keep it
  instead of moving to the newest version in the tree.
- A package kept at its installed version lists only its runtime dependencies
  (RDEPEND, PDEPEND, IDEPEND). It is already built, so its DEPEND and BDEPEND
  are irrelevant, and following them pulls old toolchain slots into the plan.
  `--with-bdeps` together with `--deep` lists them again
  (`set_kept_build_deps`), as in emerge.
- A build dependency already installed on BROOT is satisfied there and not
  built again.

### Profile USE adds up layer by layer

`USE=` in a `make.defaults` is a delta on top of its parents, not a shell
assignment, and so is `USE=` in `make.conf`. `ProfileStack::profile_env` sources
each file through the same brush shell but empties `USE` and every `USE_EXPAND`
variable first, then merges what the file set into the running total
(`source_incremental`). Sourcing the chain as one shell script lets a later file
silently drop the base profile's flags, such as `unicode`. The rest of the fold
is in [USE stacking](./architecture.md#use-stacking).

### `||` branches with USE dependencies

A branch of `|| ( … )` can demand USE on its packages:
`|| ( (dev-lang/python:3.14 dev-python/docutils[python_targets_python3_14(-)]) … )`.
Each branch keeps its own USE dependencies, and the choice among branches that
are already installed prefers one whose demands the installed USE meets, then
one that needs no new slot (`use_dep_branch_satisfied`,
`first_branch_needing_no_new_slot`). After the solve,
`compute_use_flag_requirements` lists every `[flag]` demand the plan leaves
unmet. `cosolve_use_deps` turns each demanded flag into a synthetic
`package.use` entry and solves again until no new flag is forced, as emerge's
autounmask preview does; a flag the user's own `package.use` sets is never
overridden, and that demand stays a warning.

### Bootstrap cycles

`app-portage/elt-patches` and `app-arch/xz-utils` each BDEPEND on the other
through the libtool eclass. Ordering such a cycle needs one of them installed
already. `install_order` condenses cycles into strongly connected components and
breaks them on runtime edges; a cycle closed only by build-time edges is opened
by a [cycle split](./architecture.md#the-em--p-pipeline) instead of being
dropped from the plan.

### Still open

Portage satisfies some old-slot build dependencies through wrapper packages:
`autoconf-wrapper`, `automake-wrapper`, `gcc-config`, `binutils-config`. `em`
does not model them, so a dependency on `autoconf:2.69` can pull that slot in
where emerge uses the installed wrapper.

## Two resolvers

`--resolver` chooses the backend for one run. Both implement
`portage_solver::Solver` and receive the same facts and the same desired USE.

- **pubgrub** is the default and the reference: everything above runs on it.
- **resolvo** is built only with the `resolvo` Cargo feature. Its path runs the
  same USE co-solve loop, widened retry and cycle splitting as pubgrub's.

![Wall clock: em with pubgrub and with resolvo against emerge](../img/performance.svg)

Measured on thalia (AmpereOne, one NUMA node), 2026-12-16, `em` at `821880aa`
built with the `resolvo` feature, Portage 3.0.83. Each command ran
seven times after one warm-up, interleaved, and the figure shows the median.
The two `em` columns are the same binary.

Packages in each plan:

| Command | emerge | em, pubgrub | em, resolvo |
|---|---|---|---|
| `-p dev-qt/qtbase` | 27 | 27 | 27 |
| `-p www-client/firefox` | 64 | 64 | 63 |
| `-p app-office/libreoffice` | 114 | 112 | 114 |
| `-p -uDN @world` | 6, then stops | 413 | 413 |
| `-p -e @system` | 428, then stops | 319 | 303 |

On both sets emerge stops on a `dev-lang/perl` 5.42 to 5.44 slot conflict and
prints what it had, so its time is the time it takes to give up on this host,
and its plan cannot be compared. `em -s gcc` and `emerge -s gcc` find the same
13 packages.

Each USE co-solve pass changes `package.use`, so both resolvers build a new view
of the repository for it, at about the same cost (90–100 ms on these commands).
resolvo's own solve is the slower part: 25–35 ms a pass where pubgrub takes
1–7 ms. On `-e @system` its view also costs more, about 190 ms against 60 ms. The plans still
differ in a few choices: resolvo takes an older `mesa` for firefox and leaves
the llvm/clang 23 toolchain out of `-e @system`.

`scripts/performance.py` draws the figure; its numbers are copied from this
page.
