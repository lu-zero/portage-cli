#!/usr/bin/env python3
"""Write the crate graph: scripts/crates.py docs/design/img/crates.svg

Edges come from each crate's [dependencies]; an edge a longer path already
implies is left out. Positions are placed by hand in POS."""
import pathlib, sys, tomllib
from svg_theme import FONT, escape, svg

ROOT = pathlib.Path(__file__).resolve().parent.parent
W, H, BW, BH = 720, 580, 160, 34
ROW = [24, 104, 184, 264, 344, 424, 504]
# crate: (centre x, row)
POS = {
    "portage-cli": (265, 0), "cargo-eb": (520, 0),
    "portage-atom-resolvo": (95, 1), "portage-resolve": (265, 1), "portage-distfiles": (435, 1), "portage-binpkg": (610, 1),
    "portage-atom-pubgrub": (185, 2), "portage-repo": (365, 2),
    "portage-vdb": (365, 3),
    "portage-solver": (95, 4), "portage-metadata": (285, 4), "gentoo-stages": (610, 4),
    "portage-atom": (190, 5), "gentoo-core": (435, 5),
    "gentoo-interner": (310, 6),
}


def deps(crate):
    path = ROOT / ("benchmarks" if crate == "portage-bench" else crate) / "Cargo.toml"
    manifest = tomllib.loads(path.read_text())
    return {d for d in manifest.get("dependencies", {}) if d in POS}, manifest["package"].get("publish", True)


graph, published = {}, {}
for crate in POS:
    graph[crate], published[crate] = deps(crate)


def reaches(a, b, skip):
    stack, seen = [n for n in graph[a] if (a, n) != skip], set()
    while stack:
        n = stack.pop()
        if n == b:
            return True
        if n not in seen:
            seen.add(n)
            stack.extend(graph[n])
    return False


edges = sorted((a, b) for a in graph for b in graph[a] if not reaches(a, b, (a, b)))
out = []


def text(x, y, s, size=12.5, colour="muted", weight=None, anchor="middle"):
    w = f' font-weight="{weight}"' if weight else ""
    out.append(f'<text x="{x}" y="{y}" font-family="{FONT}" font-size="{size}" class="em-{colour}" text-anchor="{anchor}"{w}>{escape(s)}</text>')


out.append('<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">'
           '<path d="M0 0 L10 5 L0 10 z" class="em-arrow-muted"/></marker></defs>')


def spread(ends, other):
    """Offsets along a box edge for its edges, ordered by the x of the far end so they do not cross."""
    offsets = {}
    for crate, group in ends.items():
        group.sort(key=lambda e: POS[e[other]][0])
        for i, e in enumerate(group):
            offsets[e, crate] = (i - (len(group) - 1) / 2) * min(24, (BW - 30) / max(1, len(group) - 1))
    return offsets


outgoing, incoming = {}, {}
for e in edges:
    outgoing.setdefault(e[0], []).append(e)
    incoming.setdefault(e[1], []).append(e)
start, end = spread(outgoing, 1), spread(incoming, 0)
for a, b in edges:
    (ax, ar), (bx, br) = POS[a], POS[b]
    x1, x2 = ax + start[(a, b), a], bx + end[(a, b), b]
    out.append(f'<path d="M{x1:.1f} {ROW[ar] + BH} L{x2:.1f} {ROW[br] - 2}" class="em-line-muted" stroke-width="1.3" marker-end="url(#arrow)"/>')
for crate, (x, r) in POS.items():
    colour = "accent" if published[crate] else "muted"
    dash = "" if published[crate] else ' stroke-dasharray="5 3"'
    out.append(f'<rect x="{x - BW / 2}" y="{ROW[r]}" width="{BW}" height="{BH}" rx="6" class="em-box-{colour}" stroke-width="1.5"{dash}/>')
    text(x, ROW[r] + BH / 2 + 4.5, crate, 13, "ink" if published[crate] else "muted", 600)

ly = H - 14
out.append(f'<rect x="20" y="{ly - 11}" width="22" height="14" rx="3" class="em-box-accent" stroke-width="1.5"/>')
text(48, ly, "published on crates.io", anchor="start")
out.append(f'<rect x="220" y="{ly - 11}" width="22" height="14" rx="3" class="em-box-muted" stroke-width="1.5" stroke-dasharray="5 3"/>')
text(248, ly, "unpublished: needs brush, or a binary", anchor="start")
text(W - 20, ly, "arrow: depends on", anchor="end")
open(sys.argv[1], "w").write(svg(W, H, "Workspace crates and the crates each depends on.", out))
