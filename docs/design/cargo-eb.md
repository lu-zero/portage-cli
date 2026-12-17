# Packaging a crate with `cargo eb`

`cargo eb` writes a Gentoo ebuild and a vendor tarball for a Rust crate, both in the form `cargo.eclass`
expects. It is a Cargo subcommand of its own, not an `em` applet; the [option reference](../user/cargo-eb/index.md)
lists its flags.

```bash
cargo eb                          # in the crate's directory: ${P}.ebuild, and the tarball in DISTDIR
cargo eb --update foo-1.2.ebuild  # refresh the generated parts of an existing ebuild
```

The distfiles land in `DISTDIR`, where `ebuild … manifest` and `pkgdev manifest` look for them. Both tarballs
are reproducible: sorted entries, fixed metadata.

## What it writes

For `gentoo-interner`, a crate of this workspace:

```bash
EAPI=8

RUST_MIN_VER="1.95"
inherit cargo

DESCRIPTION="String interning for Gentoo-related crates"

# Crate tarball
SRC_URI+=" gentoo-interner-0.4.1-crates.tar.xz"

LICENSE="MIT"
# Dependent crate licenses
LICENSE+=" Apache-2.0 MIT ZLIB Unicode-3.0"

SLOT="0"
KEYWORDS="~amd64"
# Cargo features
IUSE+=" +interner lasso serde symbol-table"

src_configure() {
	local myfeatures=(
		$(usev interner)
		$(usev lasso)
		$(usev serde)
		$(usev symbol-table)
	)
	cargo_src_configure --no-default-features
}
```

- The vendor tarball unpacks as `cargo_home/gentoo/…`, the `ECARGO_VENDOR` the eclass reads. `--no-tarball`
  writes `CRATES=` and `GIT_CRATES=` before `inherit cargo` instead, with one URI per crate.
- `RUST_MIN_VER` comes from the crate's `rust-version`.
- `DESCRIPTION`, `LICENSE` and, when the crate sets `homepage`, `HOMEPAGE` come from `cargo metadata`, so
  `field.workspace = true` is resolved. That call writes `Cargo.lock` when there is none.
- `SRC_URI` for a released crate's own source is left to you. A crate that is not a release (`publish = false`,
  or a semver pre-release) gets a snapshot of its source packed as `DISTDIR/${P}.tar.xz`, under a
  `# Source snapshot` marker.

## Updating an ebuild

`--update` finds the generated parts by their marker comments: `# Crate tarball`, `# Source snapshot`,
`# Workspace member`, `# Dependent crate licenses`, `# Cargo features`. It rewrites those, the `myfeatures`
list and the `cargo_src_configure` call, and `RUST_MIN_VER` unless yours is higher. Everything else stays,
your own `LICENSE=` and `IUSE=` included. A Cargo feature without its marker is an error instead of a guess.

`--update` with `-o` reads one ebuild and writes another.

## Versions

`${P}` is the crate name and its version in Gentoo form: `-alpha.N`, `-beta.N` and `-rc.N` become `_alphaN`,
`_betaN` and `_rcN`, any other pre-release becomes `_pre` (`0.1.0-dev` → `0.1.0_pre`), and build metadata is
dropped.

## Workspace members

For a member of a workspace, the tarball holds only what the member builds against, not the whole repository.
`cargo eb` builds an isolated workspace from the member's path dependencies:

- members are symlinked at their original relative paths, so `path =` dependencies still resolve;
- the upstream `Cargo.lock` is copied and trimmed, not resolved again;
- relative `[patch]` paths are made absolute, and patches the lock marks as unused are dropped, since an offline
  build would try to fetch them;
- cargo runs from the real workspace root, so its `.cargo/config.toml` applies.

The ebuild then sets `S="${WORKDIR}/${P}/<member>"` under a `# Workspace member` marker, so
`cargo_src_install` installs the member rather than the workspace root.

## Git and other registries

`cargo vendor` puts git and alternate-registry crates next to the crates.io ones, but the eclass only redirects
crates.io. The tarball also carries `cargo_home/sources.toml` with the other sources, and the ebuild appends it
to `${ECARGO_HOME}/config.toml` in `src_unpack`. It has to go there: `cargo install` ignores project-level
configuration.

## Cargo features

Every feature whose name is a valid USE flag becomes one, `+flag` when it is in `default`. `src_configure`
passes each through `$(usev …)` with `--no-default-features`, so turning off a default flag turns off the
feature. `default` entries that are not flags, such as `dep/feature`, are always passed. A `dep:` entry in
`default` cannot be given as `--features`, so then the default features stay on.

## Licenses

Each crate's SPDX expression maps to Gentoo names through the main repository's
`metadata/license-mapping.conf`, keeping the AND/OR grouping. SPDX is read leniently, as crates.io accepts
`GPL-3.0+`. A license with no mapping is an error; `-w` warns instead and keeps the SPDX id as a token
(`MIT WITH LLVM-exception` → `MIT-WITH-LLVM-exception`), and `-f` implies `-w`. A crate with only a
`license-file` is reported for you to add by hand.

## Not handled

`pycargoebuild.toml` license overrides, and running the manifest step.
