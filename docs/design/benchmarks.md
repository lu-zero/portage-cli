# Benchmarks

Where the benchmarks live, what each measures, and how to compare two builds.
Results are recorded in [`benchmarks/BENCHMARKS.md`](../../benchmarks/BENCHMARKS.md),
the machines in [`benchmarks/machines/`](../../benchmarks/machines/), and the
README figure's numbers in [dep-resolver.md](./dep-resolver.md#two-resolvers).

## Per-crate microbenchmarks

| Crate | Bench | Measures |
|---|---|---|
| `gentoo-interner` | `interner` | interning and lookup, per backend |
| `portage-atom` | `parsing` | atom and dependency string parsing, against pkgcraft |
| `portage-atom-resolvo` | `parsing` | the same, with the resolvo bridge's types |
| `portage-vdb` | `vdb` | opening and walking a real `/var/db/pkg` |
| `portage-vdb` | `ownership` | repeated `CONTENTS` collision scans against a reusable index |
| `portage-cli` | `elfscan` | the install-image ELF scan, serial and parallel |

```sh
cargo bench -p portage-atom --bench parsing
ELFSCAN_BENCH_DIR=/path/to/image cargo bench -p portage-cli --bench elfscan
cargo bench -p gentoo-interner --bench interner --no-default-features --features symbol-table
```

## The workspace harness

`benchmarks/` is the `portage-bench` crate: criterion benches that need a real
repository or several crates at once. `cargo bench -p portage-bench` runs them
all; `--bench <name>` runs one.

| Bench | Measures |
|---|---|
| `dep_parsing`, `realworld_dep_parsing`, `dep_parsing_pkgcraft`, `dedup` | dependency strings, synthetic and from the tree, and deduplicating the parsed trees |
| `repo_load`, `cache_workers`, `repo_cache_lookup` | repository discovery, cache reads by worker count, exact-CPV lookup |
| `gap_index` | finding the ebuilds the in-tree md5-cache does not cover, with and without a sync stamp |
| `avail_lookup` | indexed availability lookups |
| `policy_facts`, `policy_lists` | acceptance and USE facts, cached and uncached; keyword and mask lists |
| `provider_postprocess`, `resolve` | provider construction and the solve |
| `trim_scaling`, `graph_scaling`, `vdb_snapshot` | BDEPEND trims, ordering cyclic plans, BROOT and target VDB views |
| `source_reuse`, `eclass_memo`, `regen_reads`, `metadata_serialize` | sourcing and cache regeneration |

`resolve` and the wall-clock scripts need an ebuild tree; `benchmarks/README.md`
describes the shallow clone. `benchmarks/scripts/bench-sweep.sh` builds every
interner and allocator combination and `bench-eval.sh` turns a sweep into
tables.

## Against emerge

These run the `em` binary and real `emerge` on real targets, so they include
I/O, VDB reads and the whole solve:

```sh
cargo build --release -p portage-cli
./benchmarks/bench-em-vs-emerge.sh                # package sets and timing
SKIP_TIMING=1 ./benchmarks/bench-em-vs-emerge.sh  # package sets only, seconds
./benchmarks/bench-resolve-modes.sh               # -p, -up, -uNp, -uDp, -uNDp on PKG
./benchmarks/bench-bdepend-trim.sh
./benchmarks/bench-cross-emerge.sh
./benchmarks/bench-elfscan.sh [image]             # against scanelf
```

Cache regeneration has its own scripts beside the code they time:
`bench-regen.sh` at the root runs `em regen` at several job counts,
`benchmarks/scripts/compare-regen.sh` compares it with pkgcraft, and
`portage-repo/bench-regen.sh`, `bench-pk.sh` and `benchmark.sh` time the
library's `regen_only` example without the CLI.

## Comparing two builds

1. Build both sides the same way: two release binaries, from two worktrees, with
   the same features and `Cargo.lock`.
2. Pin to one NUMA node (`numactl -N <node> -m <node>`) on a shared machine,
   and run nothing else heavy, builds included.
3. Run each side against itself first. A difference smaller than that A/A
   spread is noise.
4. Alternate the two binaries, round by round, and compare medians.
   `hyperfine` runs all of one command before the other, so drift on a busy
   machine lands on one side.
5. Check that the output is identical (`diff` the plans) before reading the
   times.

Pick a target with a large closure, such as `app-office/libreoffice`
or `-uDN @world`. A small plan sits below the noise for most resolver changes.
`em -p` exits 1 whenever the plan needs a configuration change, so the
harness must not treat that as a failure.

For allocations, build with the `dhat-heap` feature and open `dhat-heap.json`
in [dh_view](https://nnethercote.github.io/dh_view/dh_view.html). The file is
written only when `em` exits normally, so pick a command that exits 0.

## Recording a result

- Add a dated section to `benchmarks/BENCHMARKS.md` naming the machine, the
  commits and the command; numbers from different machines do not compare.
- A new bench goes in its crate's `benches/` with a `[[bench]]` entry, and in a
  table above.
- After re-measuring the README comparison, update the table in
  [dep-resolver.md](./dep-resolver.md#two-resolvers) and `PANELS` in
  `scripts/performance.py`, then regenerate `docs/img/performance.svg`.
