#!/usr/bin/env python3
"""Write the redb experiment's charts: scripts/tree_storage.py docs/design/img/tree-storage

The numbers are those of docs/design/tree-storage-experiment.md."""
import pathlib, sys
from svg_theme import FONT, escape, svg

# name: (title, series [(legend, colour)], groups [(label, note, values)], maximum, step, tick format, value format)
CHARTS = {
    "gentoo-tree-composition": ("What ::gentoo is made of, files per kind", [("files", "accent")], [
        ("Ebuilds", "", [33788]),
        ("md5-cache", "", [33788]),
        ("Package metadata.xml", "", [19460]),
        ("files/ (patches, configs)", "", [18375]),
        ("Manifest", "", [18220]),
        ("metadata/glsa", "", [3855]),
        ("profiles/", "", [3414]),
        ("licenses/", "", [645]),
        ("everything else", "", [716]),
    ], 35000, 5000, lambda v: f"{v // 1000}k" if v else "0", lambda v: f"{v:,}"),
    "redb-sync-time": ("Syncing ::gentoo", [("git fetch + reset --hard", "warn"), ("redb sync", "accent")], [
        ("1 day behind", "", [0.90, 0.54]),
        ("7 days behind", "", [1.47, 1.25]),
        ("12 days behind", "", [1.97, 1.41]),
    ], 2, 0.5, lambda v: f"{v:g} s", lambda v: f"{v:.2f} s"),
    "redb-disk-size": ("::gentoo on disk", [("checkout files", "warn"), ("redb tree + md5-cache", "accent")], [
        ("Plain filesystem", "", [593, 174]),
        ("btrfs with zstd", "", [112, 173]),
    ], 600, 100, lambda v: f"{v} MiB" if v else "0", lambda v: f"{v} MiB"),
    "redb-md5-cache-read": ("Reading all 33,977 md5-cache entries", [("directory", "warn"), ("redb", "accent")], [
        ("1 thread", "", [334, 336]),
        ("8 threads", "", [68, 70]),
        ("12 threads", "", [52, 39]),
        ("32 threads", "", [33, 21]),
    ], 400, 100, lambda v: f"{v} ms" if v else "0", lambda v: f"{v} ms"),
    "uncached-sourcing": ("Sourcing the ebuilds no cache covers", [("one at a time", "warn"), ("in parallel", "accent")], [
        ("Overlay without md5-cache", "3,909 ebuilds", [12.8, 1.50]),
        ("redb, cache lagging", "2,751 ebuilds", [10.3, 1.60]),
        ("redb, no cache database", "33,977 ebuilds", [73.1, 7.64]),
    ], 80, 20, lambda v: f"{v:g} s", lambda v: f"{v:.2f} s" if v < 10 else f"{v:.1f} s"),
}
W, X0, BAR, ROW, BAR_H, GAP, SIZE = 720, 200, 440, 17, 13, 10, 12.5


def chart(title, series, groups, maximum, step, tick, value):
    out = []

    def text(x, y, s, anchor="start", colour="muted", weight=None):
        w = f' font-weight="{weight}"' if weight else ""
        out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-family="{FONT}" font-size="{SIZE}" class="em-{colour}" '
                   f'text-anchor="{anchor}" dominant-baseline="central"{w}>{escape(s)}</text>')

    text(10, 14, title, colour="accent", weight=600)
    y = 30
    if len(series) > 1:
        lx = X0
        for name, colour in series:
            out.append(f'<rect x="{lx}" y="{y}" width="12" height="12" rx="2" class="em-{colour}"/>')
            text(lx + 17, y + 6.5, name)
            lx += 40 + len(name) * 7
        y += 24
    top = y + 4
    rows = len(groups) * len(series)
    bottom = top + rows * ROW + (len(groups) - 1) * GAP
    v = 0
    while v <= maximum + 1e-9:
        x = X0 + v / maximum * BAR
        out.append(f'<line x1="{x:.1f}" y1="{top - 4}" x2="{x:.1f}" y2="{bottom + 2}" class="em-grid" stroke-width="1"/>')
        text(x, bottom + 14, tick(v), "middle")
        v += step
    ry = top
    for label, note, values in groups:
        mid = ry + len(series) * ROW / 2 - 2
        if note:
            text(X0 - 10, mid - 7, label, "end", "ink", 600)
            text(X0 - 10, mid + 8, note, "end")
        else:
            text(X0 - 10, mid, label, "end", "ink", 600)
        for (name, colour), val in zip(series, values):
            width = val / maximum * BAR
            out.append(f'<rect x="{X0}" y="{ry}" width="{width:.1f}" height="{BAR_H}" rx="2" class="em-{colour}">'
                       f'<title>{escape(f"{label}, {name}: {value(val)}")}</title></rect>')
            text(X0 + width + 6, ry + BAR_H / 2, value(val), colour="ink")
            ry += ROW
        ry += GAP
    return svg(W, bottom + 26, title, out)


dest = pathlib.Path(sys.argv[1])
for name, spec in CHARTS.items():
    (dest / f"{name}.svg").write_text(chart(*spec))
