# Scripts

The figures under `docs/` are generated. Edit the script, then run it:

```sh
scripts/performance.py docs/img/performance.svg
scripts/crates.py docs/design/img/crates.svg
scripts/components.py docs/design/img/components.svg
scripts/ecosystem.py docs/img/ecosystem.svg
scripts/tree_storage.py docs/design/img/tree-storage
scripts/terminal.py scripts/data/cycle-split.ansi docs/img/cycle-split.svg
```

- `performance.py`: the timing graph in the README and in
  [`docs/design/dep-resolver.md`](../docs/design/dep-resolver.md). The medians
  are copied from that page; update `PANELS` after a new measurement.
- `crates.py`: the crate graph in
  [`docs/design/architecture.md`](../docs/design/architecture.md). It reads the
  `[dependencies]` of each crate's `Cargo.toml`; a new crate needs a place in
  `POS`.
- `components.py`: what each crate does along the pipeline, in
  [`docs/design/architecture.md`](../docs/design/architecture.md). The jobs
  are that page's crate table, shortened by hand.
- `ecosystem.py`: which `em` command replaces each Gentoo tool, in the README
  and [`docs/user/applets.md`](../docs/user/applets.md). Rows and status follow
  the README's applet table; update both together.
- `tree_storage.py`: the five charts of
  [`docs/design/tree-storage-experiment.md`](../docs/design/tree-storage-experiment.md),
  with the numbers from that page.
- `terminal.py`: captured `em --color always` output drawn as a terminal, in
  [`docs/user/intro.md`](../docs/user/intro.md). The script's docstring says
  how `data/cycle-split.ansi` was captured; recapture it after a display change.

The colours for both themes live in `svg_theme.py`, the same palette as
winnow-args' figures, scoped to the figure's root so one SVG works as an image
and inlined in the site.

They need only Python 3.11 or later.
