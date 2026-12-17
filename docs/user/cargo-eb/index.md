<!-- @generated from cargo eb's command line; do not edit -->
# cargo eb

Write a Gentoo ebuild and a `cargo.eclass` vendor tarball for a Rust crate.

## Usage

```
cargo eb [OPTIONS] [PATH]
```

## Arguments

* `[PATH]` — Package directory (Cargo.lock or Cargo.toml) \[default: .\]

## Options

* `--update <FILE>` — Rewrite generated bits of an existing ebuild
* `-o, --output <FILE>` — Write a new ebuild here (default ${P}.ebuild)
* `--tarball <FILE>` — Vendor tarball path (default DISTDIR/${P}-crates.tar.xz)
* `--no-tarball` — Emit CRATES=/GIT\_CRATES= instead of a vendor tarball
* `-d, --distdir <DIR>` — DISTDIR (make.conf, then /var/cache/distfiles)
* `-l, --license-mapping <FILE>` — SPDX → Gentoo mapping (default: main repo license-mapping.conf)
* `-f, --force` — Overwrite existing ebuild/tarballs (also warns on unmapped licenses)
* `--snapshot` — Pack a source snapshot DISTDIR/${P}.tar.xz (default when the crate is not a release)
* `--no-snapshot` — Do not pack a source snapshot, even for unpublished/pre-release crates
* `-w, --warn-unmapped-licenses` — Warn instead of failing when a license has no Gentoo mapping
* `-h, --help` — Print help (see a summary with '-h')
* `-V, --version` — Print version
