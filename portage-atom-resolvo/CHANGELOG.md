# Changelog

## Unreleased

### Breaking changes

- `PortageDependencyProvider` implements `portage_solver::Solver`; the local
  vocabulary is replaced by `portage-solver` re-exports (`PackageDeps`,
  `UseConfig`, `InstalledPackage`, `PackageRepository`, `VersionFacts`, …).
- `new` / `with_installed` take the `PackageRepository` adapter; `Plan` output
  replaces the solver-local result types.

### Features

- Installed-package policies with kept and rebuild solvables, dropped-dep
  reporting, ceded USE flags and REQUIRED_USE, USE-flag requirements, blockers
  as post-solve violations, dual-root cross planning, and SCC install ordering.
- Differential suite against `portage-atom-pubgrub`.

### Documentation

- Feature checklist and known limitations in the README.

## 0.9.0

### Breaking changes

- Depends on `portage-atom` 0.12.

### Other

- Version operator matching uses `portage-atom`'s shared implementation.

## 0.8.1

### Other

- Bump `resolvo` to 0.12.
- Packaging hygiene: exclude local `Cargo.lock` from the crates.io tarball.

## 0.8.0

### Other

- Depend on `portage-atom` 0.11 (PMS-correct `Version` ordering).
- Inherit `rust-version` and `repository` from the workspace package metadata.
- Clippy cleanups.

## 0.7.1

### Other

- Bump `resolvo` to 0.11. The upstream `ArenaId` trait became `DenseIndex`
  (`from_usize`/`to_usize` → `from_index`/`to_index`), and `Interner` gained the
  `NameId`/`SolvableId` associated types. `portage-atom-resolvo` now uses
  resolvo's dense solvable-ID layout (a ~12% solve speedup upstream). The
  crate's own public API is unchanged; no MSRV change (resolvo 0.11 MSRV is
  1.85.1, below the workspace floor of 1.92).

## 0.7.0

### Breaking changes

- Depend on `portage-atom` 0.10; the major bump is propagated to dependents.

### Features

- Solver-decided USE flags via `virtual/USE_<flag>` solvables and conditions.
- Blocker handling through inverted version constraints.
- Improved autounmask `package.use` writing.

### Documentation

- Document all public items and enable `#![warn(missing_docs)]`.

### Other

- Point `repository` at the workspace and add `keywords`/`categories`.
- Raise MSRV to 1.92.
