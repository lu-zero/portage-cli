# portage-atom-resolvo

[![LICENSE](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE-MIT)
[![Build Status](https://github.com/lu-zero/portage-atom-resolvo/workflows/CI/badge.svg)](https://github.com/lu-zero/portage-atom-resolvo/actions?query=workflow:CI)
[![codecov](https://codecov.io/gh/lu-zero/portage-atom-resolvo/graph/badge.svg?token=T4QDNX4HYK)](https://codecov.io/gh/lu-zero/portage-atom-resolvo)
[![Crates.io](https://img.shields.io/crates/v/portage-atom-resolvo.svg)](https://crates.io/crates/portage-atom-resolvo)
[![dependency status](https://deps.rs/repo/github/lu-zero/portage-atom-resolvo/status.svg)](https://deps.rs/repo/github/lu-zero/portage-atom-resolvo)
[![docs.rs](https://docs.rs/portage-atom-resolvo/badge.svg)](https://docs.rs/portage-atom-resolvo)

Bridge between [portage-atom](https://crates.io/crates/portage-atom) and the
[resolvo](https://crates.io/crates/resolvo) SAT-based dependency solver.

> **Warning**: This codebase was largely AI-generated (slop-coded) and has not
> yet been thoroughly audited. It may contain bugs, incomplete PMS coverage, or
> surprising edge-case behaviour. Use at your own risk and please report issues.

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
portage-atom-resolvo = "0.9"
```

## Quick start

```bash
cargo run --example resolve
cargo run --example resolve_conflict
```

See [`examples/resolve.rs`](examples/resolve.rs) for a complete walkthrough
that builds an in-memory repository, declares transitive / any-of / slotted /
USE-conditional dependencies, and prints the solved package set.

See [`examples/resolve_conflicts.rs`](examples/resolve_conflicts.rs) for the
initial error reporting layout.

## Feature checklist

### Solver interface

- [x] `portage_solver::Solver`: `add_installed`, `set_with_bdeps`, `set_prefer_newest_slot`,
  `set_prefer_update`, `set_rebuild_tree`, `set_cross_active`, `set_root_deps_rdeps`,
  `add_host_installed`, `resolve_targets`
- [x] Shared vocabulary: `PackageRepository`/`VersionFacts`, `UseConfig`/`UseFlagState`,
  `InstalledPackage`/`InstalledPolicy`, `DepEdge`/`DepClass`, `MergeRoot`, `Plan`
- [x] `Plan` output: selected packages, labelled dependency graph, install order,
  dropped deps, ceded USE flags, USE-flag requirements, post-solve violations

### Dependency resolution

- [x] Version matching - all 7 PMS 8.3.1 operators (`<` `<=` `=` `>=` `>` `~` `=*`)
- [x] Transitive dependency resolution via resolvo's CDCL SAT solver
- [x] Newest-first version preference
- [x] `|| ( a b )` any-of groups -> `Requirement::Union`
- [x] USE-conditional deps (`use? ( ... )`, `!use? ( ... )`)
- [x] `DEPEND` / `RDEPEND` / `BDEPEND` / `PDEPEND` / `IDEPEND` separation, routed per merge root
- [x] Multi-slot coexistence, unslotted unions, `:SLOT`, `:*`, `:=` and `:SLOT/SUBSLOT`
- [x] Repository constraint (`::gentoo`)
- [x] USE dep constraints on atoms (`[ssl,-debug]`) - all six PMS 8.3.4 forms

### Installed packages, USE and REQUIRED_USE

- [x] Kept installed versions as a second solvable: runtime deps, plus build deps with `--with-bdeps`
- [x] Rebuilds from the repository solvable; `Favor`, `Lock` and `Rebuild` policies
- [x] `prefer_update`, `prefer_newest_slot` and `rebuild_tree`
- [x] REQUIRED_USE (`||`, `^^`, `??`, nested guards, ceded-guard chains) over per-package decision nodes
- [x] `SolverDecided` USE flags reported as ceded flags
- [x] USE-flag requirements reported for autounmask

### Blockers

- [x] Weak and strong blockers as post-solve `Violation::Blocker`
- [x] Blockers owned by installed packages, checked against the plan
- [x] Blockers bound to fixed USE, ceded USE and `^^`/`??` branches

### Cross builds

- [x] Dual-root planning keyed by `(package, MergeRoot)`: build deps to the host, runtime deps to the target
- [x] Host-installed packages satisfy build edges, including atom USE-dep checks
- [x] `--root-deps=rdeps` drops a target package's `DEPEND`
- [x] `--with-bdeps` and `prefer_update` routing

### Install order

- [x] SCC condensation with `PDEPEND` relaxation
- [x] Cycles unwound on `RDEPEND` first, then a deterministic hard-edge tie-break

### Testing

- [x] `InMemoryRepository`
- [x] Differential suite: the same scenarios driven through `&mut dyn Solver` on this bridge and `portage-atom-pubgrub`

### Known limitations

- [ ] `||` branch-bound blockers are not reported: a union records no selected alternative (0 in the Gentoo tree)
- [ ] No pass-2 ordering repair: an `RDEPEND` inside a mixed SCC can stay inverted where PubGrub's second pass would repair it
- [ ] `is_cross_arch` and `walk_satisfied_build_deps` are not on the `Solver` trait; a cross-active solve is treated as a foreign-arch build
- [ ] No cycle-split reporting: `Plan` carries a flat install order, not `CycleSplit` entries
- [ ] Human-readable conflict reports are resolvo's own

## Architecture

```
lib.rs               re-exports
version_match.rs     PMS version operator matching
pool.rs              PortagePool arena (resolvo IDs <-> portage-atom types)
repository.rs        InMemoryRepository
provider.rs          Interner + DependencyProvider + Solver impl
order.rs             SCC install ordering over the plan graph
```

## Running checks

```bash
cargo test                        # 164 tests
cargo clippy -- -D warnings       # clean
cargo fmt --check                 # formatted
cargo doc --no-deps               # no warnings
```

## Related Projects

- [PMS](https://projects.gentoo.org/pms/) - Package Manager Specification
- [Portage](https://wiki.gentoo.org/wiki/Portage) - Reference Gentoo package manager
- [pkgcraft](https://crates.io/crates/pkgcraft) - Full-featured Gentoo package manager library

## License

[MIT](LICENSE-MIT)

## Author

Luca Barbato <lu_zero@gentoo.org>
