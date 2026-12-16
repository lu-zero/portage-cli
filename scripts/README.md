# Scripts

The figures under `docs/` are generated. Edit the script, then run it:

```sh
scripts/performance.py docs/performance.svg
scripts/crates.py docs/design/img/crates.svg
```

- `performance.py`: the timing graph in the README and in
  [`docs/design/dep-resolver.md`](../docs/design/dep-resolver.md). The medians
  are copied from that page; update `PANELS` after a new measurement.
- `crates.py`: the crate graph in
  [`docs/design/architecture.md`](../docs/design/architecture.md). It reads the
  `[dependencies]` of each crate's `Cargo.toml`; a new crate needs a place in
  `POS`.

The colours for both themes live in `svg_theme.py`, the same palette as
winnow-args' figures, scoped to the figure's root so one SVG works as an image
and inlined in the site.

They need only Python 3.11 or later.
