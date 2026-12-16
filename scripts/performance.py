#!/usr/bin/env python3
"""Write the performance graph: scripts/performance.py docs/performance.svg

The times are medians from docs/design/benchmarks.md; update PANELS after a new
measurement. Each panel has its own linear scale, in milliseconds."""
import sys
from svg_theme import FONT, svg

TOOLS = [("emerge", "warn"), ("em, pubgrub", "green"), ("em, resolvo", "accent")]
PANELS = [
    ("Pretend, one package", "", 4000, 1000, [
        ("qtbase", [2372, 714, 836]),
        ("firefox", [3337, 913, 882]),
        ("libreoffice", [3341, 969, 892]),
    ]),
    ("Pretend, a set", "emerge stops on a perl slot conflict here: its bar is the time it takes to give up", 18000, 3000, [
        ("-uDN @world", [17138, 1166, 1249]),
        ("-e @system", [12858, 379, 543]),
    ]),
    ("Search, -s gcc", "", 10000, 2000, [
        ("emerge", [("warn", 9196)]),
        ("em", [("partial", 64)]),
    ]),
]
W, X0, BAR, ROW, BAR_H, GAP, SIZE = 720, 130, 500, 17, 13, 10, 12.5
out = []


def text(x, y, s, anchor="start", colour="muted", weight=None):
    w = f' font-weight="{weight}"' if weight else ""
    out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-family="{FONT}" font-size="{SIZE}" class="em-{colour}" '
               f'text-anchor="{anchor}" dominant-baseline="central"{w}>{s}</text>')


def seconds(ms):
    if ms < 100:
        return f"{ms} ms"
    return f"{ms / 1000:.2f} s" if ms < 10000 else f"{ms / 1000:.1f} s"


def tick_label(ms):
    return "0" if ms == 0 else f"{ms // 1000} s"


lx = X0
for name, colour in TOOLS:
    out.append(f'<rect x="{lx}" y="8" width="12" height="12" rx="2" class="em-{colour}"/>')
    text(lx + 17, 14.5, name)
    lx += 30 + len(name) * 7
y = 34
for title, note, maximum, step, groups in PANELS:
    text(10, y + 8, title, colour="accent", weight=600)
    if note:
        y += 18
        text(10, y + 8, note)
    top = y + 22
    groups = [(label, bars if isinstance(bars[0], tuple) else [(c, ms) for (_, c), ms in zip(TOOLS, bars)])
              for label, bars in groups]
    rows = sum(len(bars) for _, bars in groups)
    bottom = top + rows * ROW + (len(groups) - 1) * GAP
    tick = 0
    while tick <= maximum:
        x = X0 + tick / maximum * BAR
        out.append(f'<line x1="{x:.1f}" y1="{top - 4}" x2="{x:.1f}" y2="{bottom + 2}" class="em-grid" stroke-width="1"/>')
        text(x, bottom + 14, tick_label(tick), "middle")
        tick += step
    ry = top
    for label, bars in groups:
        text(X0 - 10, ry + len(bars) * ROW / 2 - 2, label, "end", "ink", 600)
        for colour, ms in bars:
            width = ms / maximum * BAR
            out.append(f'<rect x="{X0}" y="{ry}" width="{width:.1f}" height="{BAR_H}" rx="2" class="em-{colour}"/>')
            text(X0 + width + 6, ry + BAR_H / 2, seconds(ms), colour="ink")
            ry += ROW
        ry += GAP
    y = bottom + 34
text(X0 + BAR / 2, y - 6, "wall clock, median, linear scale per panel", "middle")
text(10, y + 16, "Both em resolvers run the same steps; resolvo builds its view of the repository afresh on every")
text(10, y + 33, "USE co-solve pass, where pubgrub reuses the views it built before.")
H = y + 46
open(sys.argv[1], "w").write(svg(W, H, "Wall clock: em with pubgrub and with resolvo against emerge, and em against pkgcraft.", out))
