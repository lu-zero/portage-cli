# Testing

How correctness is established: what CI runs, what must be run by hand, and
why a comparison against real `emerge` catches what unit tests miss.

## Unit and integration tests

Tests live in a `#[cfg(test)] mod tests` block beside the code they cover. The
workspace runs about 2,800 of them.

Integration tests under `tests/`:

- `portage-repo/tests/ver_functions.rs` runs Gentoo's own
  `eclass/tests/version-funcs.sh` data through the brush-backed `EbuildShell`.
- `portage-repo/tests/brush_compat.rs` holds bash taken from real eclasses,
  because brush's gaps show up on that code and rarely on hand-written
  snippets.
- `portage-binpkg/tests/write.rs` round-trips GPKG packages.
- `portage-cli/tests/comparison.rs` compares `em query` with `qfile`, `qlist`,
  `qsize` and `equery`. It needs a live Gentoo host, so its tests are
  `#[ignore]`: run them with `cargo test -p portage-cli -- --ignored`.
- `portage-cli/tests/cli_docs.rs` checks the generated CLI reference.

`cargo nextest run --workspace --exclude portage-bench` is the fast local run,
but it skips doctests; add `cargo test --workspace --exclude portage-bench --doc`
before calling a change green.

## Comparing against emerge

`benchmarks/bench-em-vs-emerge.sh` solves a fixed basket of targets (qtbase,
texlive-core, firefox, qtwebengine, thunderbird, libreoffice, qemu and a
crossdev target) with `em -p` and `emerge -p` and diffs the package sets.
`SKIP_TIMING=1` skips the timing and takes seconds.

Most of the bugs that mattered were found this way, not by a failing unit test:
a `--root` plan that differed from `ROOT=<dir> emerge -vp`, a `USE="-* build"`
plan that enabled a flag emerge left off, a phantom `virtual/libintl` in the gcc
plan. Unit tests cover what their author already thought of; emerge covers the
rest.

When checking a fix live, read the whole `-p` or `-pv` output, not only the
lines expected to change. Rendering, USE display, `REQUIRED_USE` and download
sizes each have their own code path, and a fix in the solver has more than once
left one of them wrong.

## Building for real

Privilege handling, VDB writes, `--root`, `--prefix` and `--local` only show
their bugs in a real build. Run these before and after a change to build
execution, privileges or root mapping:

- **A real stage3.** Copy the release `em` into a stage3 and `sudo chroot` in;
  driving a host `em` with `--root <dir>` does not cross the same boundaries.
- **A whole closure in a throwaway root**: the toolchain bootstrap or the
  firefox closure under `--local` or `--prefix`.

[`stages-and-testing.md`](../user/stages-and-testing.md) walks through the
toolchain, stage1 and stage3 flow, and [`test-scripts/`](../../test-scripts/README.md)
automates the sandbox below.

### A sandbox from crossdev-stages

`crossdev-stages`, a sibling project, unpacks a clean stage3 in seconds. Only
its `sandbox setup` is used here; `em` is then copied in and run under chroot.

```sh
cd ~/Sources/crossdev-stages
./target/release/crossdev-stages sandbox setup --arch aarch64 --name em-test-1
# --dry-run on `sandbox setup` still unpacks the stage3.

cd ~/Sources/portage-cli
cargo build --release -p portage-cli
SB=~/.cache/crossdev-stages/sandboxes/em-test-1
sudo mkdir -p "$SB/usr/local/bin"
sudo cp target/release/em "$SB/usr/local/bin/em"

# The stage3 has no repository, no resolv.conf and no distfiles: bind them in.
sudo mkdir -p "$SB/var/db/repos/gentoo" "$SB/proc" "$SB/dev" "$SB/sys" "$SB/var/cache/distfiles"
sudo mount --bind "$(pwd)/portage-repo/gentoo" "$SB/var/db/repos/gentoo"
sudo mount --bind /proc "$SB/proc"
sudo mount --rbind /dev "$SB/dev"
sudo mount --bind /sys "$SB/sys"
sudo cp /etc/resolv.conf "$SB/etc/resolv.conf"
sudo mount --bind /var/cache/distfiles "$SB/var/cache/distfiles"

sudo chroot "$SB" /usr/local/bin/em --help
```

Use one sandbox per scenario, so each finding has one cause. Try the `-p` form
first, for example `em toolchain --setup --root /root/x -p`, then the real run.
A populated VDB matters: this recipe found an autosolve skip under `--prefix` and
a missed `PATH` host tool under `--local`, both invisible to `-p` against an
empty system.

To clean up, `sudo umount -R` the five mounts, then
`./target/release/crossdev-stages sandbox destroy --name em-test-1`.

## Gaps

- No property-based or fuzz tests. A USE fold change deserves a committed test
  against a hand-derived oracle, not a throwaway script.
- Coverage is uploaded to Codecov but gates nothing.
- CI builds `portage-cli` without the `resolvo` feature, so the `--resolver=resolvo`
  path is checked only locally.

## CI

`.github/workflows/ci.yml`, on stable and on the MSRV (1.95) where a matrix
applies:

| Job | Command |
|---|---|
| `test` | `cargo test --workspace --exclude portage-bench`, then `portage-repo` and `portage-cli` with `redb` and `sync-gix` |
| `msrv` | `cargo msrv verify --rust-version 1.95 --path portage-cli` |
| `clippy` | `cargo clippy --workspace --exclude portage-bench --all-targets -- -D warnings`, and again with `redb` and `sync-gix` |
| `fmt` | `cargo fmt --all -- --check` |
| `bench-smoke` | `cargo check -p portage-bench --benches --features pkgcraft-compare` |
| `coverage` | `cargo llvm-cov --workspace --exclude portage-bench --all-features --lcov` |
| `doc` | `cargo doc --workspace --exclude portage-bench --no-deps` with `RUSTDOCFLAGS=-D warnings` |
| `cli-docs` | `cargo test -p portage-cli --test cli_docs` against the generated spec |

`portage-bench` stays out of most jobs because its `pkgcraft` git dependency
does not always resolve in CI; `bench-smoke` keeps it compiling.

The `test` job runs on a runner with no git identity. Plain `git` falls back to
`user@host`, but `gix` refuses to write a reflog, so tests that drive gix
directly set one with `test_support::set_git_identity`. The `sync-gix` backend
sets its own fallback (see [sync-backends.md](./sync-backends.md)).

## Before finishing a change

1. `cargo nextest run --workspace --exclude portage-bench`, plus
   `cargo test --workspace --exclude portage-bench --doc`.
2. `cargo clippy --workspace --exclude portage-bench --all-targets -- -D warnings`;
   for resolver changes, also with `-p portage-cli --features resolvo`.
3. `cargo fmt --all -- --check`.
4. `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --exclude portage-bench --no-deps`.
5. For resolution, USE or root changes: `SKIP_TIMING=1 ./benchmarks/bench-em-vs-emerge.sh`,
   and a live `-pv` comparison with emerge for the case at hand.
6. For performance changes: a paired A/B of two release builds, as in
   [benchmarks.md](./benchmarks.md).
7. For changes to `../brush`: [Bumping brush](#bumping-brush).

## Bumping brush

[`AGENTS.md`](../../AGENTS.md) has the steps. What tends to go wrong:

| Thing | What it is |
|-------|------------|
| Path patch in `.cargo/config.toml` | Local only; it overrides the `rev` in `Cargo.toml` |
| `rev = "…"` in `Cargo.toml` | What CI and every other clone builds; it must exist on `mine/for-portage-repo` |
| A rev from before a rebase | May no longer be an ancestor of the branch: pin the new tip |
| `origin` and `mine` in `../brush` | `origin` is reubeno/brush upstream, `mine` is the lu-zero/brush fork |

Validate with the path patch active (`cargo nextest run -p portage-repo`, at
least `--test brush_compat`), then again against the pushed rev with the patch
removed.
