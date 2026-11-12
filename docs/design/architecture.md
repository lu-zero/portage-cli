# Architecture

The main architecture reference for this workspace. It describes the crate
ecosystem, the `em -p` resolution pipeline, USE stacking, post-solve
validation, and known divergences from emerge.

> **Slop warning.** This codebase is largely AI-generated. Verify a claim
> against the code before relying on it; update this file when it drifts.

Related: [`docs/design/testing.md`](./testing.md) (how correctness is established),
[`docs/design/benchmarks.md`](./benchmarks.md) (how performance is measured),
[`cross-sysroot-spec.md`](./cross-sysroot-spec.md) (how a cross target's spec becomes Portage config),
[`sync-backends.md`](./sync-backends.md) (`em sync`'s git and gix backends, and what gix still lacks),
[`tree-storage.md`](./tree-storage.md) (where a repository's files and metadata entries come from: a checkout, or redb).

## Crate layering

Lower crates know nothing of higher ones. The edges below are the real
`Cargo.toml` dependencies.

```
gentoo-interner ─┐
                 ├─ gentoo-core ──────────── gentoo-stages
portage-atom ────┤
   │             ├─ portage-metadata ─┐
   │             │                    ├─ portage-repo ───── portage-distfiles
   ├─ portage-solver ─┬─ portage-atom-pubgrub ──┐         │
   │                  └─ portage-atom-resolvo   │         │
   │                                            │         │
   │                  portage-binpkg ───────────┤         │
   │                  portage-vdb ──────────────┤         │
   │                                            v         v
   └──────────────────────────── portage-resolve ─── portage-cli (em)
```

`portage-resolve` sits between the solver bridges / repo / VDB and the CLI:
USE/keyword/mask policy, root-aware post-solve trimming, and plan assembly.
It depends on `portage-repo` (brush), so it is unpublishable.

`portage-bench` (in `benchmarks/`) depends on both solver bridges plus
`portage-repo` for benchmarking. See [`docs/design/benchmarks.md`](./benchmarks.md)
for how to run benchmarks across the workspace.

## Crate catalog

Versions below are the **workspace** package versions in each crate's
`Cargo.toml` (crates.io may lag until the next publish).

### Publishable (on crates.io when released)

| Crate | Version | Purpose |
|-------|---------|---------|
| `gentoo-interner` | 0.4.1 | String interning |
| `gentoo-core` | 0.6.2 | Architecture types, variants |
| `portage-atom` | 0.12.0 | PMS atom parsing |
| `portage-metadata` | 0.11.0 | md5-cache entry parsing, EAPI, keywords |
| `portage-atom-pubgrub` | 0.9.0 | PubGrub solver bridge (default in `em`) |
| `portage-atom-resolvo` | 0.9.0 | SAT dependency solver (resolvo bridge) |
| `portage-solver` | 0.4.0 | Solver-agnostic trait and shared vocabulary |
| `portage-vdb` | 0.3.0 | Installed package database (`/var/db/pkg`) |
| `portage-binpkg` | 0.3.0 | GPKG binary package read/write |
| `gentoo-stages` | 0.6.1 | Stage3 tarball fetch/cache |

### Local only (`publish = false` in workspace)

| Crate | Version | Purpose | Blocker |
|-------|---------|---------|---------|
| `portage-resolve` | 0.0.1 | Resolution policy / plan layer | Depends on `portage-repo` (brush) |
| `portage-repo` | 0.1.0 | Repo layout, ebuilds, profiles, manifests | Depends on `brush-*` (not on crates.io) |
| `portage-distfiles` | 0.1.0 | Source distfile fetching & resolution | Depends on `portage-repo` |
| `portage-bench` | 0.1.0 | Benchmark harness | Dev tool, not a library |
| `portage-cli` | 0.1.0 | The `em` binary | Unpublished binary crate |
| `cargo-eb` | 0.1.0 | `cargo eb` (Cargo.lock → ebuild + vendor tarball) | Unpublished; not an `em` applet |

## Per-crate public API

Versions are in the crate catalog above; the headings name the API only.

### `gentoo-interner`

String interning foundation. Default backend is **papaya** (concurrent
hash map); `lasso` and `symbol-table` backends available as feature flags.

- `trait Interner` — `get_or_intern(&str) -> Key`, `resolve(&Key) -> &str`
- `struct Interned<I>` — interned string key, `Deref<Target=str>`, `Display`
- `struct NoInterner` — non-interning fallback (Key = `Box<str>`)
- `struct GlobalInterner` *(feature: interner, default)* — process-global interner
- `type DefaultInterner` — alias: `GlobalInterner`

### `gentoo-core`

Architecture and release-variant types.

- `enum KnownArch` — 18 official Gentoo architectures: `as_keyword()`, `parse()`, `current()`
- `struct Arch<I>` — known or exotic architecture: `from_chost()`, `as_str()`
- `type ExoticKey<I>` — alias for `Interned<I>`
- `struct Variant<I>` — release media variant (`arch-flavor`): `parse()`, `flavor()`

### `portage-atom`

PMS atom parser — the vocabulary every other crate speaks.

- `struct Cpn` — Category/Package Name (`dev-lang/rust`)
- `struct Cpv` — Category/Package/Version (`dev-lang/rust-1.75.0`)
- `struct Pf` — Package-version string (`rust-1.75.0`)
- `struct Dep` — Full dependency atom with blocker, operator, version, slot, USE, repo
- `enum Blocker` — `Weak` (!) or `Strong` (!!)
- `enum DepEntry` — Dependency tree node: `Atom`, `UseConditional`, `AllOf`, `AnyOf`, `ExactlyOneOf`, `AtMostOneOf`
- `struct Version` — PMS version stored as a 24-byte order-preserving byte key (byte order is version order) plus its spelling when needed; read through accessors (`components()`, `letter()`, `suffixes()`, `revision()`): `glob_matches()`, `glob_bounds()`, `approximate_bounds()`, `matches_operator()`, `base()`
- `struct VersionParts` — the editable fields of a `Version` (`to_parts()`, `From<VersionParts>`)
- `struct Revision(u64)` — Package revision (`-rN`)
- `enum Operator` — `<`, `<=`, `=`, `~`, `>=`, `>`
- `struct Suffix` / `enum SuffixKind` — Version suffix segment (`Alpha`, `Beta`, `Pre`, `Rc`, `P`)
- `struct Slot` — Slot + optional subslot
- `enum SlotDep` / `enum SlotOperator` — `:=`, `:*`
- `struct UseDep` — USE flag constraint
- `enum UseDepKind` — `Enabled`, `Disabled`, `Conditional`, `Equal`, etc.
- `enum UseDefault` — `None`, `Enabled`, `Disabled`
- Builder types *(feature: `builder`)*: `CpnBuilder`, `CpvBuilder`, `DepBuilder`, `SlotBuilder`, `UseDepBuilder`, `SuffixBuilder`, `VersionBuilder`
- Re-exports `gentoo_interner as interner`

### `portage-metadata`

Ebuild metadata cache parser.

- `struct CacheEntry<I>` — Parsed md5-cache entry: `parse()`, `from_kv_pairs()`, `serialize()`
- `struct RawCacheEntry<I>` — Unparsed raw cache entry
- `struct EbuildMetadata<I>` — 21 metadata fields (eapi, description, slot, homepage, src_uri, license, keywords, iuse, required_use, restrict, properties, depend, rdepend, bdepend, pdepend, idepend, inherit, inherited, defined_phases)
- `enum Eapi` — EAPI 0–9 with feature-query methods
- `enum Phase` — 15 ebuild phase functions
- `struct Keyword<I>` / `enum Stability` — `Stable`, `Testing`, `Disabled`, `DisabledAll`
- `struct IUse<I>` / `enum IUseDefault` — USE flag with default (+/-)
- `struct LicenseExpr`, `struct RequiredUseExpr`, `struct RestrictExpr`, `struct SrcUriEntry`
- `struct ParseDiagnostic` — structured winnow parse failure (`miette::Diagnostic`); four grammar `Error` variants carry it
- Re-exports `portage_atom::interner`

### `portage-solver`

Solver-agnostic vocabulary for the PubGrub bridge, which `em` resolves through.

- `trait Solver` — post-construction surface `portage-atom-pubgrub` implements
- `trait PackageRepository`, `struct VersionFacts`, `struct PackageDeps` — facts fed to a solver
- `struct UseConfig`, `enum UseFlagState`, `struct UseLayer` — per-package resolved USE policy (computed by consumer, not solver)
- `struct SelectedPackage`, `struct DepEdge`, `struct TargetSpec` — solution/plan vocabulary in Portage terms
- `enum RequiredUse` — REQUIRED_USE encoding vocabulary
- Depends only on `portage-atom` and `thiserror`; no pubgrub or resolvo

### `portage-atom-resolvo`

SAT-based dependency solver bridge using resolvo.

- `struct PortageDependencyProvider` — Main solver bridge: `new()`, `with_installed()`, `dependency_graph()`, `install_order()`
- `struct PortagePool` — Arena storage for solver IDs
- `struct PackageMetadata` — Per-version metadata (cpv, slot, iuse, use_flags, repo, deps)
- `struct PackageDeps` — 5 dep classes: depend, rdepend, bdepend, pdepend, idepend
- `struct UseConfig` — USE flag evaluation: enabled, disabled, solver_decided
- `enum DepClass`, `struct DepEdge` — Dependency classification and graph edges
- `enum InstalledPolicy`, `struct InstalledSet` — Installed package handling
- `trait PackageRepository` — `all_packages()`, `versions_for()`
- `struct InMemoryRepository` — HashMap-backed test impl
- `fn version_matches()` — PMS version matching

### `portage-atom-pubgrub`

PubGrub-based dependency solver bridge — the solver `em` uses by default.

- `struct PortagePackage` — Solver package identity: `Unslotted`, `Slotted`
- `struct PortageVersionSet` — Wraps `Ranges<Version>` for pubgrub's `VersionSet` trait
- `struct PortageDependencyProvider` — Main solver bridge: `new_for_targets()`, `resolve_targets()`, `dependency_graph()`, `install_order()`, `set_selective_no_update()`
- `enum InstalledPolicy`, `struct InstalledPackage`, `struct DroppedDep` — Installed package handling
- `struct UseConfig`, `enum UseFlagState`, `struct UseLayer` — Per-package USE configuration
- `struct CededFlag`, `struct UseFlagRequirement` — Level-C autosolve state
- `struct PackageDeps`, `struct PackageVersions` — Per-version facts
- `trait PackageRepository` — `all_packages()`, `versions_for()`, `desired_use()`
- `struct InMemoryRepository` — HashMap-backed test impl
- `enum RequiredUse` — REQUIRED_USE expression for solver encoding
- `struct SlotOperatorBinding` — `:=` binding tracking for rebuild detection
- `struct BlockerHit`, `struct BlockerVictim` — detailed blocker reporting
- `enum DepClass`, `struct DepEdge` — Dependency classification and graph edges
- `struct InstallOrderResult` — `cycle_splits()`, `split()`; `struct CycleSplit`, `SplitCandidate`, `SplitBuild`, `SplitOrder` — cycle splits
- `fn resolve_effective_use()` — Per-package USE fold (re-export from `portage-solver`)
- Re-exports `DefaultInterner`, `Interned` from `portage_atom::interner`

### `portage-repo`

Repository layout reader — reads a Gentoo **ebuild tree** from disk (PMS §4).
The most complex library crate. Depends on `brush-*` (embedded bash shell)
via local paths for ebuild sourcing and `make.conf` parsing.

**Tree vs metadata cache:** the tree stays file-backed (`path()` is the root
escape hatch for shell/profiles). **md5-cache storage is abstract**
(`MetadataCache`): primary is usually in-tree `metadata/md5-cache`, secondary
is always present and writable (directory under the CLI's XDG cache root, or
in-memory in tests). Entry layout `<cat>/<PN>-<PVR>` lives only in
`DirMetadataCache`. XDG path policy is **CLI-only**
(`portage-cli::xdg`); open via `Repository::builder().secondary_under_root(...)`
or `.secondary_memory()`.

- `struct Repository` / `RepositoryBuilder` — `builder().user_cache_root(…)` or `.in_memory_cache()` then `.open()`; `cache_entry()` (primary then secondary), `put_secondary()`, `write_cache_entry()`, `has_primary_cache()`
- `trait MetadataCache`, `DirMetadataCache`, `MemoryMetadataCache`
- CLI opens via `portage-cli::repo_open` (XDG user-cache root); regen writes with `RegenWriteTarget::Repository` (no hand-built secondary paths)
- `struct Category`, `struct Package`, `struct Ebuild` — Directory hierarchy
- `struct Ebuilds` / `EbuildsIter` — Lazy ebuild discovery with filtering
- `struct LayoutConf` — `metadata/layout.conf` parser
- `struct Manifest` / `ManifestEntry` — `Manifest` file parser (BLAKE2/SHA256/MD5)
- `struct PkgMetadata` — `metadata/pkg_desc_index` + `metadata.xml` parsing
- `struct Profile` / `ProfileDesc` / `ProfileStack` / `ProfileStatus` — Profile resolution
- `struct ProfileEnv` / `ProfileEnvLayer` — Per-layer profile variable tracking
- `struct EbuildShell` — Embedded bash shell via brush for ebuild sourcing
- `struct UseExpand` / `struct UseFlags` — USE_EXPAND handling, effective flag set
- `struct MakeConf` — `make.conf` round-trip editing (byte-precise via comment spans)
- `struct PackageConf` / `PackageToken` — `package.use`/`package.keywords`/etc. parsing
- `struct ReposConf` / `RepoEntry` — `repos.conf` parsing
- Cache module: `regen_cache(…, Sender<RegenItem>)` → `RegenStats`, `cache_entries_parallel()`, `CacheReadOpts`, `RegenOpts`
- Source module: `source_single()`, `source_parallel()` → stream of `SourceItem`, `SourceContext`, `SourceOpts`
- Re-exports from `gentoo_core`: `Arch`, `KnownArch`, `ExoticKey`

**brush fork:** `portage-repo` embeds [brush](https://github.com/lu-zero/brush)
(the `for-portage-repo` fork branch) — a Rust bash interpreter — for ebuild
sourcing and `make.conf` parsing. Additions to the fork:

- `Program.comments: Vec<SourceSpan>` — comment spans from the winnow parser,
  used by `MakeConf` for byte-precise round-trip editing.
- `ParseContext.comments` accumulator and comment-tracking whitespace parsers
  (`spaces_tracking`, `linebreak_tracking`, `newline_list_tracking`).

See [`../AGENTS.md`](../../AGENTS.md) § "Bumping the brush fork" for the
patch/pin workflow.

### `portage-vdb`

Installed package database reader/writer for `/var/db/pkg`.

- `struct Vdb` — Main entry point: `open()`, `open_default()`, `owner()`, `find_collisions()`, `register()`, `unregister()`, `find_slot_occupant()`; owns the run-scoped field-cache handle
- `struct InstalledPackage` — Rich accessor: cpv, slot, eapi, USE flags, deps, contents, etc.; shares parsed field values with other live handles from the same VDB root
- `FieldCache` / `PackageFields` — Weak-root run cache for raw and typed fields; package registration/unregistration clears one package's values without a global cache scan. External writers are not observed while a live cache exists, matching the existing push-invalidation policy
- `VdbSnapshotCache` / `VdbSnapshot` — Invocation-scoped raw package snapshots shared by target, sysroot, and BROOT adapters; each adapter keeps its own root-selection and merge semantics
- `struct OwnershipIndex` — Run-scoped `CONTENTS` path-to-owner snapshot used by the merge batch; its metadata stamp invalidates the snapshot after normal external VDB changes
- `struct ContentsEntry` / `enum ContentsKind` — Parsed CONTENTS entries (obj/dir/sym/fifo/dev)
- `fn format_contents()` — Serialize contents back to VDB format
- `struct Collision` — File collision between planned and installed packages
- `struct MergeSpec` — Specification for registering a new installed package
- The CLI `MergeGate` shares one `OwnershipIndex` and one preserve-libs
  `LinkGraph`/registry per VDB root across in-process qmerges. The graph is
  updated as each old occupant is unregistered and its replacement is registered;
  reclamation and registry persistence run once after the merge batch. Scheduled
  unmerges serialize under the gate, flush preserve-libs state, and invalidate both
  snapshots. Cross-process normal register/unregister changes are detected by the
  ownership stamp after `.merge.lock`; in-place `CONTENTS` edits require a new batch.
  Plans below the indexed threshold, and privilege-worker children, use the one-shot
  paths.
- Directory iterators: `AllPackages`, `Category`, `Categories`, `Packages`

### `portage-binpkg`

Gentoo binary package (GPKG) read/write per [GLEP 78](https://www.gentoo.org/glep/glep-0078.html).

- `fn write_gpkg()` — GPKG container writer (GNU `tar` + `zstd`)
- `fn read_metadata()` — read GPKG metadata without full extraction
- `fn extract_image()` — extract installed image from a GPKG
- Read/verify paths stream file digests and decompression through fixed buffers;
  outer members needed for a check are staged in one `tar` pass. The detached
  OpenPGP API still requires a contiguous member buffer.
- `struct GpkgInput` — input specification for writing
- Used by `em` for `-b`/`--buildpkg`, `-k`/`--usepkg`, and `-g`/`--getbinpkg`

### `portage-distfiles`

Source distfile fetching and resolution.

- `struct DistfileResolver` — Resolves `SRC_URI` entries to `Distfile` structs with mirror expansion
- `struct Distfile` — A single distfile: filename, URLs, fetch restriction
- `fn collect_filenames()` — Extracts filenames from `SRC_URI` + USE flags
- `struct Fetcher` — Downloads distfiles (builtin HTTP or external command)
- `struct FetchConfig` / `enum FetchStrategy` / `enum FetchStatus` — Fetch configuration and result

### `gentoo-stages`

Stage3 tarball fetch and cache management.

- `struct Stage3` — Stage3 image info: `is_cached()`, `file_path()`
- `struct Client` / `ClientBuilder` — HTTP client for mirror listings
- `struct Cache` — Local filesystem cache

### `portage-resolve`

Resolution-policy and plan layer used by `em -p` / the merge path. Migrated
out of `portage-cli`'s former `query/depgraph/*` (2026-07-16). Depends on
`portage-repo` / `portage-vdb` / `portage-atom-pubgrub`; **no** winnow-args or
anstream dependency (argv parsing and rendering stay in `portage-cli`).

- `struct Roots` — multi-root topology (BROOT / config / target / EPREFIX)
- `mod repo` — `RepoData` / `Adapter`, keyword/mask/license/properties/restrict acceptance
- `mod use_env` / `force_mask` / `effective_use` — profile/`package.*` USE folding; the shared pre-cede fold feeds acceptance checks, solver ingestion, and the cede gate
- `mod installed` / `conflicts` / `subslot` / `use_reinstall` — VDB views and rebuilds
  `BrootSnapshot` captures ordered BROOT/prefix rows once per resolve.
- `mod root_aware` / `bdepend_trim` / `depend_trim` / `root_closure` — root-aware plan
- `mod package_use` / `required_use` / `download_size` / `bdepend_avail`
- `mod cycle_split` — whether a split package can be built with its flags off (`check`, `check_order`)

CLI-only pieces that stay in `portage-cli`: plan rendering (`output.rs`),
autounmask write UX, and the `em query depgraph` command shape.

## Default options

`parse_cli_or_exit` parses the argv, and for an emerge run or another merging applet that did not
pass `--ignore-default-opts` it parses again. The second argv is the kept words of
`EMERGE_DEFAULT_OPTS`, then `EM_DEFAULT_OPTS`, then the original words. The
words are inserted after the `emerge` applet word, wherever parent flags put
it, and at the front otherwise, so a leading flag still routes into emerge. `Cli::color`, quiet, verbose and
pretend are read from that second parse.

For another applet the words go after its name. A group is kept only if, parsed for emerge, it changes
nothing outside the option groups that applet also flattens (`MergeFlags`, `DepgraphFlags`, the
activity, verbosity, arch, repo, pretend, VDB and root groups, as each has them), and the applet parses it
into the same values. Otherwise it is dropped, so emerge's `-C` never becomes `em crossdev -C`.

Words come from `winnow_args::response::split` (whitespace, quotes, one-byte
escapes). `@file` is not read. An unclosed quote, a trailing `\`, or non-UTF-8
is an error that names the variable. A word containing `=` is one group.
Otherwise the flag is probed alone: success leaves the next word separate, and
`UnknownFlag` or `MissingValue` takes the following word when it does not
start with `-`. The group is then probed with `Cli::parse_from(["emerge", group])`.
`EMERGE_DEFAULT_OPTS` is `Policy::Lenient`: Portage's `--flag y`, `-a n`, `=True`
and `=n` forms and its optional `--jobs`/`--load-average` values are rewritten
first, and `UnknownFlag` or `MissingValue` drops the group. `EM_DEFAULT_OPTS` is `Policy::Strict`. Any other error is reported. `--ignore-default-opts` is decided on that first
parse, so a copy inside either variable does not skip them. `EM_DEFAULT_OPTS`
rejects that copy; `EMERGE_DEFAULT_OPTS` drops it.

The environment wins over `make.conf`. Files are read with
`MakeConf::expand_assignments`, sharing one variable map. A value holding `$`
also sees make.globals and the profile's `make.defaults`:
`etc/make.conf`, then `etc/portage/make.conf`, then `etc/portage/make.conf.d`,
under `roots().config()` (`/` when unset). A prefix or local overlay's
`make.conf` and `make.conf.d` are last, including under `--target`, so they
win over the sysroot file. No bash: `$VAR` and `${VAR}` expand, `+=` is ignored
and `$(...)` is not run, matching Portage's config reader.
Dropped flags are a `debug` line and an `em info` section, not a warning on
every run.

A privilege re-exec forwards the original argv. The child is a new process
and applies the defaults once. Forwarding the expanded argv as well would
apply them twice.

## Target derivation: argv → request

A command's targets are lowered to a single canonical **request**: a synthetic
`Root` package whose dependencies are the resolved target atoms, plus a **mode**.
A single target is just the one-element case:

| invocation        | request                                            |
|-------------------|----------------------------------------------------|
| `em -p gcc`       | `Root([sys-devel/gcc], Default)`                   |
| `em -p gcc clang` | `Root([sys-devel/gcc, llvm-core/clang], Default)`  |
| `em -up …`        | `Root([…], Update)`                                |
| `em -ep …`        | `Root([…], EmptyTree)`                             |

The request is resolved by **one joint solve** over Root's dependencies — not by
solving each target separately. For independent targets the plan is the union of
the per-target plans (verified for `-p` and `-up`); when targets share a dep with
conflicting constraints the joint solve reconciles them. This matches emerge.

Two stages produce and consume the request:

- **input → request** (portage-cli, `portage-atom` types): expand `@sets`,
  disambiguate each token to a canonical `Dep` (category + slot + version + USE),
  resolve it to a precise package identity, attach the mode and per-target
  disposition.
- **request → resolver query** (`portage-atom-pubgrub`): Root's atoms go through
  the *same* `convert_deps` as ebuild dependencies, so slot/version/USE-dep
  semantics are identical to any other edge.

Intended target semantics (all match emerge):

- An **explicit target pulls the best in-slot version** even without `-u`
  (`em -p gcc` → newest accepted `gcc:16`, listed `[U]`), and is reinstalled when
  already at best (`[R]`). A *dependency* on the same atom instead favours the
  installed version (**`InstalledPolicy::Favor`**), unless **`-uD`**
  (`prefer_update`): then every package in the solve takes the newest accepted
  in-slot version (emerge `--update --deep`). `-u` alone does **not** mass-upgrade
  transitive deps; `-D` alone still only bumps `:*` slots (`prefer_newest_slot`).
- A **bare command-line target denotes the best accepted version** of the matched
  set = its newest accepted slot (`em -p python` ≡ `em -p python:3.14`; `python:*`
  likewise). Multi-slot is not an ambiguity; it is a deterministic best-slot pick.

### Ambiguity and partial-failure policy (intentional divergences)

- **Category ambiguity** — a bare name matching several categories (e.g. `clang`
  → `dev-python/clang`, `llvm-core/clang`): **emerge always hard-errors** on an
  ambiguous short name, dumping the candidate list with no further help,
  regardless of what is installed or which flags were given (verified live
  against real `emerge -p clang` and `emerge -up clang` on a host with
  `llvm-core/clang` installed — both refuse identically). `ResolveMode`
  (`portage-cli/src/query/mod.rs`) is em's three-way, command-driven divergence:
  - `Error` — plain `em <name>` (a mutating command shouldn't silently guess).
    Still names the installed candidate and suggests `-u` when exactly one
    matches, unlike real emerge's bare list.
  - `PreferInstalled` — `em -u <name>`: takes the installed candidate when
    exactly one matches and says so on stderr (an ` * ` note, hidden by `-q`),
    same hard-error-with-hint otherwise. The note and the error are two
    renderings of one `Ambiguity` value, so they share wording and styling.
  - `Ask` — `em -a <name>` (takes precedence over `-u`): interactively prompts
    with a numbered list, installed candidate marked and offered as the
    empty-input default; falls through to `Error`'s hard-error-with-hint on
    EOF or an unrecognised answer. Real emerge has no equivalent of this at
    all — it never asks, it just refuses.
  Read-only `em query *` commands (`depends`/`keywords`/`meta`/`uses`/`which`/
  `depgraph`) stay on `Error` (still hint-augmented) — no `-u`/`-a` concept
  applies to them.
- **Multi-target with one unresolvable atom** — em drops the bad atom with a
  warning and proceeds with the rest, erroring only when *all* fail. **emerge
  aborts the whole command.**

Slot/version-qualified targets (`em -p python:3.13`, `=python-3.13*`) honour the
qualifier: `target_package` (`repo.rs`) resolves the target slot from the newest
accepted version that `matches_cpv` the atom, so a bare name / `:*` picks the
newest slot while `:slot` / `=…-ver*` pin the matching one.

## The `em -p` / `em query depgraph` pipeline

`em -p` and `em query depgraph` share one path (`query/depgraph/mod.rs`).
Stages, in order:

1. **Load facts** (`repo.rs`) — parse the repo's md5-cache into `RepoData`
   (CPN → versions → `CacheEntry`), filtered by keywords/mask/license. After
   duplicate-repo collapse, `RepoData` owns an exact-CPV → vector-position
   index for cache lookups; intentional version-range scans remain linear.
2. **Build the USE environment** (`use_env.rs` → `portage-repo`) — see
   [USE stacking](#use-stacking-precedence) below. Produces the global
   `UseConfig`, `package.use`, `USE_EXPAND` groups, masks, `ACCEPT_KEYWORDS`,
   `ACCEPT_LICENSE`.
3. **Load installed set** (`installed.rs`) — the VDB, used for `InstalledPolicy`
   (`Favor`/`Lock`, or `Rebuild` under native `--emptytree`), action tags
   (`N`/`R`/`U`/`D`), and reverse-dep checks. Under `--emptytree` the real VDB
   stays loaded (for tags/display) but the solver sees an empty installed set so
   target packages are re-selected as rebuilds. The host branch captures one
   `BrootSnapshot`; its ordered host-then-prefix rows feed host-installed state,
   BDEPEND availability, trims, root closure, and preflight without rescanning;
   preflight consumes the snapshot before any merge writes. Availability keeps
   the host/prefix union; keyed host insertion keeps the prefix row.
4. **Build the provider** (`PortageDependencyProvider::new_for_targets(adapter, seeds)`)
   — the cli `Adapter` implements `PackageRepository`, handing the solver each
   version's facts (`versions_for`) and its resolved **desired** USE (`desired_use`).
   The invocation shares a `PolicyFactsCache` across provider rebuilds. It keys
   acceptance, stable-keyword status, and the pre-cede effective USE by CPV and
   `package.use` generation; the raw `RepoData` remains immutable. Duplicate-repo
   collapse deliberately bypasses this cache until one entry per CPV remains.
   Level-C ceding is applied to a clone after the cached base is read. Final
   per-package keyword, accept-set, and mask lists are indexed by CPN while
   retaining their original matching-entry order; version/slot/repository
   predicates still run for each candidate. Provider post-processing first
    checks for missing constraints and skips OR-alternative/partition work when
    the constructed repository is complete.
5. **Resolve** (`resolve_targets`) — PubGrub selects one version per package,
   modelling OR/`^^`/`??` groups, slots/subslots, USE-conditional deps, and
   USE-dep constraints (the latter via virtual `UseDecision` packages). When the
   post-solve pass decides to upgrade an installed package to a newer version
   (`upgrade_to`), `resolve_targets` pins that version and re-solves to a
   (bounded) fixpoint.
6. **Slot-operator rebuild detection** (`subslot.rs`) — VDB-recorded `:=` bindings
   of installed consumers are checked against the plan; a dependency moving across
   a subslot boundary pulls the consumer in as a same-version rebuild.
7. **Post-solve checks** — see [Post-solve validation](#post-solve-validation).
8. **Install order** (`install_order`) — SCC condensation (iterative Tarjan) +
   lexicographic Kahn; hard (DEPEND/BDEPEND) edges before soft (RDEPEND); cycles
   broken on soft edges. The lexical key is cached once per selected node, while
   edge and repair lookups use typed node indices and reusable reachability marks.
   Explicitly-requested targets are listed last when nothing depends on them
   (emerge convention).
8a. **Cycle split** (on unless `--cycle-split=n`, `round/plan.rs`) — a cycle the
    order can only break across a build-time edge has no valid order.
    `InstallOrderResult::cycle_splits` names, per such cycle, the packages whose
    USE-gated edges on it would open it. `cycle_split::check` turns the flag off
    (plus any flag whose `x? ( … )` REQUIRED_USE group needs it, unless pinned).
    `InstallOrderResult::split` re-orders without those edges and lists the package
    again, flags on, after what the edges need; `check_order` rejects a `!flag?`
    dependency outside the solve or a `[flag]` demand between the two builds. Up to
    eight splits per plan, each kept only while the cycle count drops. No re-solve:
    the normal solve already holds every package the flag-on build needs.
    `PlanIndex` tells the two builds apart for `--jobs` blockers and `--json`; the
    first build's `PlannedMerge` drops the flags, the rebuild is a reinstall, and a
    finished first build leaves a pending-rebuild resume marker that `-r` solves as
    a USE rebuild.
8b. **Post-order rewrite** — for everything except native `--emptytree` and `-uD`,
    the within-run BDEPEND trim (`bdepend_trim.rs`) runs,
    dropping edges already satisfied on BROOT or by earlier plan entries. Native
    `--emptytree` skips the trim: the provider returns the full deep closure
    straight from the solve (`rebuild_tree` ⇒ un-pruned `vd.merged`), so there is
    no post-solve re-list.
9. **Render** (`output.rs`) — `pretty` (emerge `-p`/`-pv`), `json`, or `tree`.
   Verbose `-pv` also shows per-package download size and a "Size of downloads"
   total (`download_size.rs`): distfiles from each package's `Manifest`,
   restricted to what `SRC_URI` needs for the effective USE, minus those already
   in `DISTDIR`, deduplicated across the plan.
10. **Advisory warnings** — emitted *after* the plan (emerge lists issues at the
    bottom), see [Post-solve validation](#post-solve-validation).

Stages 1–3 run concurrently via `tokio::join!`.

## USE stacking precedence

This is the part most easily gotten wrong, so it is pinned here. `em` resolves a
package's effective USE in the same incremental order Portage does
(low → high precedence; later layers override earlier, `-flag` removes) —
matching Portage's `USE_ORDER` (`env` beats `pkg`):

1. IUSE defaults (`+flag` / `-flag` on the ebuild) — `pkginternal`
2. **defaults**, per profile node (parent first): that node's `make.defaults`
   (USE + translated `USE_EXPAND`) then matching profile `package.use`
3. **conf** — `make.conf` (and any in-process conf override)
4. **pkg** — `/etc/portage/package.use` and `package.env`
5. **the `USE` environment variable** (and each `USE_EXPAND` key from the
   process env, e.g. `PYTHON_TARGETS=...`) — env wins over package.use
6. **post-fold** `use.force` / `use.mask` and per-package
   `package.use.force` / `package.use.mask` (plus `*.stable.*` for
   stable-keyword merges) — unconditional, not smuggled through package.use
7. Level-C ceded flags under `--autosolve-use` (also post-fold)

Portage also appends **`/etc/portage/profile/`** as a *site-local profile layer*
on top of the resolved `make.profile` chain (portage(5),
`LocationsManager`'s `CUSTOM_PROFILE_PATH`) — a flat node whose own `parent` file
is not followed. `ProfileStack::with_user_profile` folds it in as the last
defaults node, so its `make.defaults`/`package.use` and `use.force`/`use.mask`
win over the `make.profile` chain. Per PMS 5.2.5 any of these profile files may
be a *directory* whose regular files are concatenated in filename order
(`/etc/portage/profile/package.use.mask/<name>` is the common case);
`read_lines` handles both forms.

`resolve_use_flags` (`portage-repo` `build/profile.rs`) snapshots folded
`make.defaults` as `defaults_use` and make.conf's own USE delta as `conf_use`.
Process-env `USE`/`USE_EXPAND` is applied later as layer 5 inside
`resolve_effective_use`, so `USE="-X" em -p www-client/firefox` enters the
stack, and force/mask (layer 6) can still pin a flag back on afterward.

`USE_EXPAND`/`USE_EXPAND_UNPREFIXED` values are translated into USE tokens
(`ELIBC="glibc"` → `elibc_glibc`, `ARCH="amd64"` → `amd64`) at the layer that
assigned them, exactly as Portage's `config.py` `regenerate()` does. This is
how the implicit `elibc_*`/`kernel_*` flags and profile defaults like
`python_targets_*` reach every per-package `resolve_effective_use` fold.

A `USE_EXPAND` variable *explicitly assigned* — even to `""` — by `make.conf`
or the process environment is **non-incremental**: Portage wipes every
accumulated flag carrying that group's prefix from the layers below the
assignment before the new values apply (`config.py` `regenerate()`'s
`is_not_incremental` branch). Profile `make.defaults` assignments are exempt —
they keep merging incrementally down the profile chain. The flat `USE` string
gets that treatment in `source_incremental`/`apply_env_layer`, but the ebuild's
own `+`-defaulted IUSE (layer 1) is only known per package, so `ResolvedUse`
also carries the assigned variable *names*
(`conf_expand_assigned`/`env_expand_assigned`) and each `UseLayer` applies them
as *group clears* inside `resolve_effective_use`. A variable that is never
assigned outside `make.defaults` clears nothing, so a package that
`+`-defaults its whole group (chromium-2.eclass sets `IUSE="+l10n_${lang}"`
for every bundled locale) keeps every flag on — which is exactly what real
`emerge` does. Verified against `emerge -pv app-editors/vscode` on portage
3.0.81.2 (2026-08-19): no `L10N` anywhere → all 55 locales enabled; make.conf
`L10N="en-GB"` plus `/etc/portage/package.use` `l10n_fr` → `en-GB fr`; env
`L10N=de` on top of both → `de` alone.

Each layer is a list of `gentoo_core::UseToken`s. PMS defines the profile grammar: flag names,
`-flag` and `-*` (`UseToken::profile`). A profile `package.use` takes no `-*` or wildcard;
emerge drops them with a warning, and so does `em`. User configuration is Portage's
(`UseToken::user`, `UseToken::assignment`), in each layer's order: unprefixed `USE_EXPAND`
values, then `USE`, then each `USE_EXPAND` variable assigned.

- A `<prefix>_*` token (USE=, user package.use, `L10N: *`) expands in place over IUSE, so a
  later `-l10n_de` in any layer keeps `de` off. Only a trailing `_*` is a glob: `l10n_pt*` is not.
- In a user `package.use` line, `-*` drops every layer below for that package, and `KEY: -*`
  drops the group (`ClearPrefix`).
- A make.conf or env `USE_EXPAND` variable replaces its group (`ClearPrefix`), including the
  layer's own earlier USE tokens. `-value` and `+value` are ignored with a warning, and `*` stays a
  literal that enables every IUSE value at the end (`LiteralPrefix`).

`resolve_effective_use` leaves the standing globs in `UseConfig::globs`, and `expand_globs`
expands them over the package's IUSE. Checked with emerge on sys-apps/man-pages in 26 cases.

Layers 2 (`profile package.use`) and 4 (`/etc/portage/package.use`) are applied
**per package** at solve/display time. Layer 6 force/mask is applied as a true
post-fold step by `force_mask.rs`
(`ForceMask::apply`): force enables, mask disables (mask wins), overriding
package.use and env. The `*.stable.*` sets apply only when the version is
"merged due to a stable keyword" (`AcceptKeywords::is_stable`). The same
`apply_force_mask` path is used by `Adapter::desired_use` (solver),
`effective_use::effective_use` (display / `PlannedMerge` / REQUIRED_USE /
download-size), so they cannot disagree. The solver itself never recomputes any
of this; it consumes the resolved `desired` set (see the
[USE/solver boundary doc](../../portage-atom-pubgrub/docs/use-and-solver-boundary.md)).

**Layer 7 (`em`-only, no PMS equivalent): `--autosolve-use` ceded flags.**
When a package's `REQUIRED_USE` is violated, `cede_required_use` hands its
flags to the solver as preferences (`UseFlagState::SolverDecided`); once the
solve picks a final value, `effective_use::apply_ceded` applies it as a
**final, unconditional override** — sitting above even layer 6, applied
*after* the whole layers-1–6 fold (including any `-*`) has already run, at
every place that needs the real post-solve USE (the merge plan, the
`REQUIRED_USE` check, download-size, and the `-p` display). This has to sit
above the fold rather than be folded in as a `package.use` entry (layer 4):
a ceded flag's entire purpose is to repair a violation an env-level `-*`
caused, so if it were subject to the same fold, that same `-*` would wipe it
right back out — which is exactly the bug this layer was added to fix
(`em stages --stage1`'s `USE="-* build"` silently defeated `--autosolve-use`
for every package it touched until this landed, 2026-07-12).

## ACCEPT_KEYWORDS accept-set folding

`portage-resolve::repo::AcceptToken` parses one `ACCEPT_KEYWORDS` /
`package.accept_keywords` token. **Package-side** `KEYWORDS` tokens
(`amd64 ~arm64 -mips`) are PMS vocabulary
([PMS 7.3.3](https://projects.gentoo.org/pms/9/pms.html#keywords)), parsed
into `portage_metadata::Keyword`. **User/profile-side** acceptance
(`ACCEPT_KEYWORDS`, `package.accept_keywords`) is Portage policy, not PMS:
`ACCEPT_KEYWORDS` is an incremental variable (profile → globals → make.conf →
env, default `$ARCH`); `package.accept_keywords` augments that set per atom,
with `*` / `~*` / `**` wildcards and the pin idiom
`media-video/mplayer -~x86`. Visibility is exact membership of a package
`KEYWORDS` token in the folded accept set (Portage
`KeywordsManager._getMissingKeywords`), not "host arch bits only".

Real Portage keeps `pgroups` as a flat set of literal strings (`arm64`,
`~arm64`, `riscv`, `*`, `**`, …); match is `token in set` plus wildcards.
Each token sets or clears **exactly its own** grant — never a lattice join.
That shape matters because of bugs already hit by folding it differently:

| Shortcut tried | What broke |
|---|---|
| Host-arch bools only | Crossdev foreign-arch grants ignored — a host-only bitfield drops `riscv`/`~riscv` as no-ops from `cross-…/pkg riscv ~riscv -arm64 -~arm64`, masking every version (canary: `cross-riscv64-unknown-linux-gnu/linux-headers`) |
| Join testing⇒stable at fold | `package.accept_keywords`'s `mplayer -~x86` pin idiom fully masked stable `x86` too, instead of only withdrawing `~x86` |
| Treat `-~arch` as `-arch` | Same pin idiom fully masked |

So: `-arch` and `-~arch` are independent negations; `~arch` does not accept
stable `arch` and vice versa at match time; `-*` is an incremental clear-all
(same family as make.conf(5) incremental clear-all for `USE`/`ACCEPT_*`).

## Post-solve validation

The solver decides *versions*; several constraints are intentionally **not**
modelled inside it and are checked after a solution exists. They are printed
*after* the merge list, so the plan reads first and the caveats follow — as
emerge does. Hard blocker conflicts then fail the run (PMS 8.3.2). Some live
in the solver crate (they read its `VersionData`), some in the cli (they need
only a package's own facts):

| Check | Where | Notes |
|---|---|---|
| USE-dep constraints (`[flag]`, `[flag?]`, `[flag=]`) | crate `validate.rs` | `check_use_deps` |
| Blockers (`!foo` / `!!foo`) | crate `validate.rs` + `conflicts` | classify; hard conflict → exit 1; WouldUnmerge on real merge |
| `::repo` constraints | crate `validate.rs` | `check_repo_constraints` |
| Reverse-dependency conflicts | resolve `conflicts.rs` | every installed pkg's deps vs the plan; each broken kept package is re-solved as a target (up to 3 rounds, off with `--complete-graph-if-new-ver n`) that moves to the oldest offered version at or above its installed one (newest under `-uD`), so it is updated too or holds the update back; what remains is reported as "Dependency constraint conflict" |
| `REQUIRED_USE` | cli `required_use.rs` | **Level A** — see below |

Both installed-package checks (reverse-dependency conflicts and blocker removal) read an installed
package's deps the way the solve did: the current ebuild's when the repository still offers that
version (emerge's dynamic deps), the VDB's otherwise. The `:=` rebuild pass keeps the VDB's, whose
bindings are what it compares.

### REQUIRED_USE: Level A vs Level C

`REQUIRED_USE` (`^^`/`??`/`||`/`flag? ( … )`) is handled at two possible levels:

- **Level A — validate & report (default).** `RequiredUseExpr::is_satisfied` /
  `unsatisfied` (in `portage-metadata`) evaluate each planned package's
  constraint against its effective USE; violations are reported as an advisory
  warning, matching Portage's default "fix your USE flags" behaviour. This is a
  purely local, post-solve check, so it lives in the cli (`required_use.rs`)
  beside `conflicts.rs` — it needs no solver state, and therefore the solver
  crate does **not** depend on `portage-metadata`.
- **Level C — solver auto-satisfaction (`--autosolve-use`, opt-in).** With the
  flag, `REQUIRED_USE` is encoded as relations between `UseDecision` packages so
  the solver *picks* satisfying flags (biased toward the configured value); the
  choices fold back into the displayed USE via synthetic `package.use`, and any
  flips are reported in a dedicated per-package report that cites the driving
  `REQUIRED_USE` clause (`output::report_autosolved_use`). Nested groups under a
  ceded guard (`a? ( ^^ ( b c ) )`) are encoded by gating, nested ceded-guard
  chains (`a? ( b? ( c ) )`) as escape clauses (`¬a ∨ ¬b ∨ c`), and choice branches are
  ordered toward the configured value so already-valid packages are left
  untouched. The cli cedes a package's flags **only when its `REQUIRED_USE` is
  actually violated**, and never cedes a flag pinned by `package.use` or by any
  force/mask (`ForceMask::pins`: `use.force`/`use.mask`, `package.use.force`/`mask`,
  and the `*.stable.*` variants) — so settled USE_EXPAND flags are not re-decided
  and profile-forced flags are never flipped. Intra-package only so far. It is
  **off by default**
  so default `em -p` keeps matching `emerge -p` (which does not auto-satisfy
  `REQUIRED_USE`). Concern split, the PubGrub encoding, and remaining phases are
  in [required-use-level-c.md](../../portage-atom-pubgrub/docs/required-use-level-c.md).

Keeping Level A in the cli is deliberate: the `portage-metadata → portage-atom-pubgrub`
dependency is a Level-C cost, not a Level-A one.

## Solvers are interchangeable

Both solver bridges expose a `PackageRepository` trait and a provider over the
same facts; `em` defaults to PubGrub. This lets a plan be cross-checked between
two independent algorithms. The boundary rule for both: **facts in (deps, slots,
versions, IUSE names) and resolved policy in (desired USE via `desired_use`);
the solver computes the *needed* set and never resolves policy.**

## Known divergences from emerge

The plan (package set + versions) matches `emerge -p` on the test basket. The
useful way to read the remaining gaps is by **handling tier** — the guarantee a
constraint gets — not by feature, since almost everything is "handled outside the
PubGrub core" in *some* way:

- **Tier 1 — solved (enforced).** The solution provably satisfies it: version
  ranges, slots/subslots, `||`/`^^`/`??` groups, USE-*conditional* deps
  (`flag? ( dep )`), slot-operator `:=` subslot-change rebuilds, Level-C
  `REQUIRED_USE` (opt-in, `--autosolve-use`), and cross-package `[flag]`
  USE-deps (`package_use::cosolve_use_deps` on every `-p`, exit 1 when USE
  must change).
- **Tier 2 — advisory.** Checked post-solve; the plan is still emitted even when
  violated, and the caveat is printed after it (as emerge does):
  - `::repo` constraints;
  - `REQUIRED_USE` Level-A (the default);
  - reverse-dependency conflicts — an *enrichment* a default targeted `emerge -p`
    hides (every installed package's constraints checked against the plan);
- **Tier 3 — invisible.** Not detected; the plan can silently differ from emerge
  with no warning:
  - old-slot wrapper/shim packages (`autoconf-wrapper`, `gcc-config`).

PMS 8.3.2: hard blocker conflicts (`PlannedCoexistence`, strong `StillNeeded`)
fail with exit 1 after classify. `WouldUnmerge` victims are unmerged on a real
merge — strong `!!` before the merge loop, weak `!` after. `-p` still exits 0.

**`@profile` / `profile-set` (package-set semantics).** Real portage's `@profile`
set (`ProfilePackageSet`) reads only the *non-`*`* `packages` entries, and only
from profiles that opt into the `profile-set` format via `profile_formats` in
`layout.conf`; its default `@world` is `@profile @selected @system`. em's
`@profile` (`ProfileStack::profile_set()`) implements this gate correctly —
only non-`*` lines, only from profiles whose enclosing repo (or the
hardcoded-`profile-set` site-local `/etc/portage/profile`) declares
`profile-set`. The one remaining, narrower gap: em's `@world` formula is still
`@selected ∪ @system` (`SetResolver::direct_members("world")`), omitting the
`@profile` union real portage's default `@world` has. For every standard
Gentoo profile these still coincide exactly — no shipped profile declares
`profile-set`, so `@profile` is empty on both sides and `@world` collapses to
`@selected ∪ @system` either way. The gap is only observable under the niche
`profile-set` profile format (or a site-local `/etc/portage/profile` with
plain `packages` lines) — documented here as a known low-severity divergence.

**`=V*` with zero-led components (intentional).** em matches a glob component
by component, as PMS 8.3.1 describes it, so a component written with a leading
zero compares by Algorithm 3.3: `=1.0*` matches `1.00` and `=1.01*` matches
`1.010.5`. Portage compares the written text and requires a non-digit after the
prefix, so it rejects both. Under PMS `1.0` and `1.00` are the same version, and
no atom in the Gentoo tree depends on the difference; only a hand-written
`package.*` glob with such a component can match more under em.

**Cycle split.** emerge never builds a package twice to open a dependency
cycle; it reports the cycle and suggests the USE change. em does it itself
unless `--cycle-split=n` (stage 8a): the plan lists the package once with the
flags off and again, as `[R]`, with them on.

Plus two **intentional** cosmetic divergences: install-*order* positions (valid
topological order, different scheduler — emerge: target-driven DFS; here: SCC
condensation + lexicographic Kahn) and the `:slot` suffix on autounmask
`package.use` atoms. Severity tracks the tier: Tier 3 (silent) is the priority to
fix, Tier 2 is a deliberate "report don't block" stance (some intentional like
reverse-deps).
The running per-item list lives in the
[`portage-atom-pubgrub` README](../../portage-atom-pubgrub/README.md) "Known
limitations" section and `docs/required-use-level-c.md` (§6, C7).
