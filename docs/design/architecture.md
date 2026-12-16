# Architecture

How the workspace is split into crates, how `em -p` turns a command line into a
plan, how USE is stacked, what is checked after the solve, and where `em`
differs from emerge on purpose.

The code is largely AI-generated. Check a claim here against the code before
relying on it, and fix this page when it drifts.

Related pages: [testing](./testing.md), [benchmarks](./benchmarks.md),
[cross sysroot spec](./cross-sysroot-spec.md), [sync backends](./sync-backends.md),
[tree storage](./tree-storage.md).

## Crates

![What each crate does, from reading the tree to installing a package](./img/components.svg)

Each step of `em`'s work belongs to a few crates; `scripts/components.py` draws the figure from the table below.

![Workspace crates and their dependencies](./img/crates.svg)

Lower crates know nothing of higher ones; the arrows are the `[dependencies]`
of each `Cargo.toml`. `scripts/crates.py` reads them and draws the figure.

| Crate | Version | Published | Purpose |
|-------|---------|-----------|---------|
| `gentoo-interner` | 0.4.1 | yes | String interning |
| `gentoo-core` | 0.6.2 | yes | Architectures, release variants, USE tokens |
| `portage-atom` | 0.12.0 | yes | PMS atoms, versions, dependency trees |
| `portage-metadata` | 0.11.0 | yes | md5-cache entries, EAPI, keywords, IUSE, REQUIRED_USE |
| `portage-solver` | 0.4.0 | yes | The `Solver` trait and the vocabulary both bridges share |
| `portage-atom-pubgrub` | 0.9.0 | yes | PubGrub bridge, `em`'s default resolver |
| `portage-atom-resolvo` | 0.9.0 | yes | resolvo (SAT) bridge, behind the `resolvo` feature |
| `portage-vdb` | 0.3.0 | yes | The installed package database, `/var/db/pkg` |
| `portage-binpkg` | 0.3.0 | yes | GPKG binary packages (GLEP 78) |
| `gentoo-stages` | 0.6.1 | yes | stage3 download and cache |
| `portage-repo` | 0.1.0 | no | Repository layout, profiles, ebuild sourcing through brush |
| `portage-resolve` | 0.0.1 | no | USE, keyword and mask policy, post-solve checks, plan assembly |
| `portage-distfiles` | 0.1.0 | no | `SRC_URI` resolution and fetching |
| `portage-cli` | 0.1.0 | no | The `em` binary |
| `cargo-eb` | 0.1.0 | no | `cargo eb`: an ebuild and vendor tarball from `Cargo.lock` |
| `portage-bench` | 0.1.0 | no | Benchmark harness in `benchmarks/` |

`portage-repo` embeds [brush](https://github.com/lu-zero/brush), a bash
interpreter, from the `for-portage-repo` branch of a fork that is not on
crates.io. Every crate that depends on it stays unpublished. The fork adds
comment spans to the parser, which `MakeConf` needs to edit `make.conf` in place.
[`AGENTS.md`](../../AGENTS.md) describes how to bump it.

### What each crate holds

The API itself is in rustdoc; this is where to look.

- **`portage-atom`**: `Cpn`, `Cpv`, `Dep`, `DepEntry` and `Version`. A
  `Version` is a 24-byte key whose byte order is version order, plus its
  spelling when it needs one.
- **`portage-metadata`**: `CacheEntry` and the expressions inside one
  (`LicenseExpr`, `RequiredUseExpr`, `RestrictExpr`, `SrcUriEntry`). Parse
  errors carry a `ParseDiagnostic`.
- **`portage-solver`**: the `Solver` trait, the facts handed to a solver
  (`PackageRepository`, `VersionFacts`, `PackageDeps`, `UseConfig`) and the
  answer (`Plan`, `Selection`, `DepEdge`, `Violation`). Its `install_order`
  and cycle-split search serve the resolvo bridge; pubgrub keeps its own in
  `graph.rs`.
- **`portage-atom-pubgrub`**: `PortageDependencyProvider` with
  `resolve_targets` and `resolve_with_repairs`, the post-solve queries `em`
  reads (dependency graph, blockers, slot-operator bindings, USE requirements),
  and `InstallOrderResult` with its cycle splits.
- **`portage-atom-resolvo`**: a `PortageDependencyProvider` that implements the
  same `Solver` trait. A differential suite checks its plans against pubgrub's.
- **`portage-repo`**: `Repository` with an abstract `MetadataCache` (the
  in-tree md5-cache first, then a writable secondary under the user's cache
  directory), profiles (`ProfileStack`), `make.conf`, `package.*`,
  `repos.conf`, manifests, and parallel sourcing and regeneration.
- **`portage-vdb`**: `Vdb` (open, ownership, collisions, register, unregister),
  `InstalledPackage`, and run-scoped caches: `FieldCache` for parsed fields,
  `VdbSnapshot` shared by the target, sysroot and BROOT views, and
  `OwnershipIndex` for `CONTENTS` collisions during a merge batch.
- **`portage-resolve`**: `Roots` (BROOT, config root, target, EPREFIX), the
  repository adapter with acceptance checks, the USE fold (`use_env`,
  `force_mask`, `effective_use`), installed-package views, root-aware trimming,
  `REQUIRED_USE` and the cycle-split flag check. Argument parsing and rendering
  stay in `portage-cli`.

## Default options

`EMERGE_DEFAULT_OPTS` and `EM_DEFAULT_OPTS` apply to emerge and to the other
applets that merge, unless `--ignore-default-opts` is on the command line.

The argv is parsed once to find the applet, then again with the defaults
inserted: the kept words of `EMERGE_DEFAULT_OPTS`, then `EM_DEFAULT_OPTS`, then
the user's own words, placed after the `emerge` applet word or at the front.
For another applet a group of words is kept only if emerge would read it the
same way and it changes nothing outside the option groups that applet shares,
so emerge's `-C` never becomes `em crossdev -C`.

Words are split by `winnow_args::response::split`. A flag takes the next word as
its value when parsing the flag alone fails for lack of one and the next word
does not start with `-`. `EMERGE_DEFAULT_OPTS` is lenient: Portage's `--flag y`,
`-a n`, `=True` and `=n` spellings are rewritten, and a group `em` does not know
is dropped. `EM_DEFAULT_OPTS` is strict, and any error in it is reported.

The environment wins over `make.conf`. The files are read in Portage's order
under the config root (`/` by default): `etc/make.conf`,
`etc/portage/make.conf`, `etc/portage/make.conf.d`, then a prefix or local
overlay's own copies, which win even under `--target`. `$VAR` and `${VAR}`
expand; `$(...)` is not run, as in Portage's reader. A dropped flag is a
`debug` line and an entry in `em info`.

A privilege re-exec forwards the original argv, so the child applies the
defaults exactly once.

## From argv to a request

The targets of a command become one **request**: a synthetic `Root` package
that depends on every target atom, plus a mode.

| Invocation        | Request                                            |
|-------------------|----------------------------------------------------|
| `em -p gcc`       | `Root([sys-devel/gcc], Default)`                   |
| `em -p gcc clang` | `Root([sys-devel/gcc, llvm-core/clang], Default)`  |
| `em -up …`        | `Root([…], Update)`                                |
| `em -ep …`        | `Root([…], EmptyTree)`                             |

The request is solved once, jointly, as emerge does, so two targets that
constrain a shared dependency differently are reconciled. Root's atoms go
through the same conversion as any ebuild dependency.

`portage-cli` expands `@sets` and turns each word into a `Dep` with category,
slot, version and USE. Then:

- An explicit target takes the best accepted version in its slot even without
  `-u`, and is reinstalled (`[R]`) when it already has it.
- A dependency keeps the installed version (`InstalledPolicy::Favor`) unless
  `-uD` is given; then every package in the solve takes its newest accepted
  in-slot version. `-u` alone does not update dependencies, and `-D` alone only
  moves `:*` slots.
- A bare name means its newest accepted slot: `em -p python` is
  `em -p python:3.14`. `:slot` and `=…-ver*` pin the slot they match.

### Ambiguous names and failed targets

Both differ from emerge on purpose.

- A short name that matches several categories (`clang`) is an error in emerge,
  whatever is installed. `em` decides by command (`ResolveMode` in
  `portage-cli/src/query/mod.rs`):
  - plain `em <name>` is an error that names the installed candidate and
    suggests `-u` when exactly one is installed;
  - `em -u <name>` takes the one installed candidate and says so on stderr;
  - `em -a <name>` asks, offering the installed candidate as the default.

  The `em query` commands always use the error.
- With several targets, `em` warns about one it cannot resolve and solves the
  rest; it fails only when none resolve. emerge aborts the command.

## The `em -p` pipeline

`em -p` and `em query depgraph` share `portage-cli/src/query/depgraph/`:
`prepare.rs` loads the inputs, `round.rs` and `round/` solve and order, and
`assemble.rs` builds the result.

1. **Load the repository** (`repo.rs`): parse the md5-cache into `RepoData`,
   filtered by keywords, masks and licenses, with an exact-CPV index.
2. **Build the USE environment** (`use_env.rs`): profile, `make.conf`,
   `package.use` and `USE_EXPAND`, folded as described in
   [USE stacking](#use-stacking).
3. **Load the installed set** (`installed.rs`): the VDB, for `InstalledPolicy`,
   the `N`/`R`/`U`/`D` tags and reverse-dependency checks. Under `--emptytree`
   the solver sees an empty set, so targets come back as rebuilds. The BROOT
   view is read once into a `BrootSnapshot` that later stages share.

   Steps 1 to 3 run concurrently (`tokio::join!` in `prepare.rs`).
4. **Build the provider.** The CLI's `Adapter` implements `PackageRepository`:
   it hands the solver each version's facts and its resolved, *desired* USE.
   A `PolicyFactsCache` keeps acceptance and the pre-cede USE per CPV across
   provider rebuilds in one run.
5. **Solve.** `--resolver` picks the backend: `pubgrub` (the default) or
   `resolvo`, when built with the `resolvo` feature. pubgrub's
   `resolve_with_repairs` models `||`, `^^` and `??` groups, slots and
   subslots, USE-conditional deps and USE dependencies, and re-solves when the
   post-solve pass pins an installed package to a newer version. The resolvo
   path does not yet run the USE co-solve loop, the widened retry or cycle
   splitting, and says so with a warning.
6. **Slot-operator rebuilds** (`subslot.rs`): an installed consumer whose `:=`
   dependency moves to another subslot is pulled in as a rebuild.
7. **Post-solve checks**, described [below](#post-solve-checks).
8. **Install order** (`install_order`): strongly connected components, then a
   lexicographic Kahn sort. Build-time edges (DEPEND, BDEPEND) come before
   runtime edges, and cycles are broken on runtime edges. A requested target is
   listed last when nothing depends on it, as in emerge.
9. **Cycle splits** (`round/plan.rs`, unless `--cycle-split=n`): a cycle that
   only a build-time edge closes has no valid order. `cycle_splits` names the
   packages whose USE-gated edges open it, `cycle_split::check` turns those
   flags off, and the package is listed twice: first with the flags off, then
   again as `[R]` with them on. At most eight splits per plan, each kept only
   while it lowers the cycle count. No re-solve is needed: the solve already
   holds everything the second build needs.
10. **BDEPEND trim** (`bdepend_trim.rs`): build dependencies already met on
    BROOT or by an earlier plan entry are dropped. Native `--emptytree` and
    `-uD` skip it, because there the solve returns the whole closure.
11. **Render** (`output.rs`): `pretty` (emerge's `-p` and `-pv`), `json` or
    `tree`. `-pv` adds download sizes from each `Manifest`, for the files
    `SRC_URI` needs under the effective USE and not yet in `DISTDIR`.
12. **Warnings** come after the plan, as in emerge.

## USE stacking

A package's effective USE is folded in Portage's order, lowest precedence first;
a later layer overrides an earlier one and `-flag` removes:

1. IUSE defaults (`+flag`, `-flag`) from the ebuild.
2. Profile defaults, parent first: each profile's `make.defaults`, then its
   `package.use`.
3. `make.conf`.
4. `/etc/portage/package.use` and `package.env`.
5. The `USE` environment variable and each `USE_EXPAND` variable from the
   environment: the environment beats `package.use`, as in Portage's
   `USE_ORDER`.
6. `use.force`, `use.mask`, `package.use.force`, `package.use.mask`, and their
   `*.stable.*` forms for a version accepted by a stable keyword. Force enables,
   mask disables, mask wins.
7. With `--autosolve-use`, the flags the solver chose to satisfy `REQUIRED_USE`.

`/etc/portage/profile/` is a last profile node on top of `make.profile`, as in
portage(5); its own `parent` file is not followed. Any profile file may be a
directory, whose files are read in name order (PMS 5.2.5).

A `USE_EXPAND` value becomes a USE token at the layer that set it
(`ELIBC="glibc"` gives `elibc_glibc`). A `USE_EXPAND` variable assigned in
`make.conf` or the environment, even to `""`, replaces its whole group from the
layers below, IUSE defaults included; an assignment in `make.defaults` adds to
it. A package that `+`-defaults its whole group, such as every bundled locale
in `chromium-2.eclass`, keeps them all until a user assignment says otherwise.
This matches `emerge -pv app-editors/vscode` with and without `L10N` set.

Each layer is a list of `gentoo_core::UseToken`s:

- Profile files use the PMS grammar: flag names, `-flag` and `-*`. A profile
  `package.use` has no `-*` or globs; emerge and `em` drop them with a warning.
- User files use Portage's grammar. `<prefix>_*` expands in place over IUSE, so
  a later `-l10n_de` still wins; only a trailing `_*` is a glob. In a user
  `package.use` line, `-*` drops every layer below for that package, and
  `KEY: -*` drops the group.
- In a `USE_EXPAND` variable from `make.conf` or the environment, `-value` and
  `+value` are ignored with a warning, and `*` enables every value IUSE has.

The fold runs in `resolve_effective_use` and `expand_globs`; force and mask in
`ForceMask::apply`. The solver adapter (`Adapter::desired_use`) and the display
(`effective_use`) call the same functions, so they cannot disagree. The solver
never folds USE itself; see the
[USE and solver boundary](../../portage-atom-pubgrub/docs/use-and-solver-boundary.md).

Layer 7 has no Portage counterpart. A flag the solver chose for `REQUIRED_USE`
is applied after the whole fold, `-*` included, because its purpose is to repair
a violation that such a `-*` caused (for example `USE="-* build"` in
`em stages --stage1`).

## ACCEPT_KEYWORDS

A package's `KEYWORDS` is PMS vocabulary
([PMS 7.3.3](https://projects.gentoo.org/pms/9/pms.html#keywords)), parsed into
`portage_metadata::Keyword`. What a user accepts is Portage policy:
`ACCEPT_KEYWORDS` is incremental (profile, globals, `make.conf`, environment,
defaulting to `$ARCH`), and `package.accept_keywords` adds to it per atom, with
the wildcards `*`, `~*` and `**`.

`portage-resolve::repo::AcceptToken` folds both into a flat set of literal
tokens, as Portage does: a version is visible when one of its keywords is in the
set. Each token sets or clears only itself:

- `-arch` and `-~arch` are independent, so `media-video/mplayer -~x86` withdraws
  `~x86` and leaves stable `x86` accepted;
- `~arch` does not accept `arch`, nor the reverse;
- foreign arches count, so `cross-…/pkg riscv ~riscv` accepts riscv keywords on
  an arm64 host;
- `-*` clears everything before it.

## Post-solve checks

The solver picks versions. These constraints are checked once a solution
exists and reported after the plan, as emerge does:

| Check | Where | Result |
|---|---|---|
| USE dependencies (`[flag]`, `[flag?]`, `[flag=]`) | solver crate, `check_use_deps` | warning |
| Blockers (`!foo`, `!!foo`) | solver crate, then `conflicts` | a hard conflict fails the run (PMS 8.3.2) |
| `::repo` constraints | solver crate, `check_repo_constraints` | warning |
| Reverse-dependency conflicts | `portage-resolve` `conflicts.rs` | repaired, else reported |
| `REQUIRED_USE` | `portage-resolve` `required_use.rs` | warning |

A reverse-dependency conflict is an installed package whose dependencies the
plan breaks. Each one is re-solved as a target, moving to the oldest offered
version at or above the installed one (the newest under `-uD`), so it is either
updated too or holds the update back. This runs for up to three rounds, unless
`--complete-graph-if-new-ver n`. What remains is reported as a "Dependency
constraint conflict".

Both installed-package checks read an installed package's dependencies the way
the solve did: from the current ebuild while the repository still has that
version, from the VDB otherwise. The `:=` rebuild check reads the VDB, whose
bindings are what it compares.

### REQUIRED_USE

- **Checked (default).** Each planned package's `REQUIRED_USE` is evaluated
  against its effective USE, and a violation is a warning, as in Portage. The
  check needs no solver state, so it lives in `portage-resolve`.
- **Solved (`--autosolve-use`).** A package whose `REQUIRED_USE` is violated
  hands its flags to the solver, which picks values that satisfy it, preferring
  the configured ones. A flag pinned by `package.use` or by any force or mask is
  never handed over. Each change is reported with the clause that caused it.
  It covers one package at a time. The encoding is described in
  [required-use-level-c.md](../../portage-atom-pubgrub/docs/required-use-level-c.md).

## Two resolvers

Both bridges take the same facts: dependencies, slots, versions and IUSE names,
plus the desired USE that policy has already resolved. Neither resolves policy.
`em` uses pubgrub unless `--resolver=resolvo` is given in a build with the
`resolvo` feature, and the differential suite runs both on the same scenarios.

## Differences from emerge

`em -p` matches `emerge -p`'s package set and versions on the test basket.
What is left, by how a constraint is handled:

- **Enforced by the solve:** version ranges, slots and subslots, `||`, `^^` and
  `??`, USE-conditional deps, `:=` subslot rebuilds, cross-package USE
  dependencies (`cosolve_use_deps`, which fails `-p` when USE must change), and
  `REQUIRED_USE` under `--autosolve-use`.
- **Checked and reported after the plan:** `::repo` constraints, `REQUIRED_USE`
  by default, and reverse-dependency conflicts, which a targeted `emerge -p`
  does not show.
- **Not detected:** old-slot wrapper packages such as `autoconf-wrapper` and
  `gcc-config`. These are the ones to fix first.

A hard blocker conflict fails with exit 1. A package a blocker would replace is
unmerged on a real merge: before the merge loop for `!!`, after it for `!`.
`-p` still exits 0.

Other differences:

- **`@world`** is `@selected ∪ @system`. Portage adds `@profile`, which is
  empty unless a profile declares the `profile-set` format; no Gentoo profile
  does. `em`'s `@profile` itself follows Portage.
- **`=V*` with a leading zero** matches component by component, as PMS 8.3.1
  describes: `=1.0*` matches `1.00`. Portage compares the text and does not. No
  atom in the Gentoo tree depends on the difference.
- **Cycle splits.** emerge reports a cycle and suggests the USE change; `em`
  builds the package twice unless `--cycle-split=n`.
- **Install order** differs in position but is a valid topological order, and
  autounmask `package.use` atoms carry a `:slot` suffix.

The per-item list is in the
[`portage-atom-pubgrub` README](../../portage-atom-pubgrub/README.md), under
"Known limitations".
