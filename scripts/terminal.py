#!/usr/bin/env python3
"""Draw captured terminal output as a figure: scripts/terminal.py IN.ansi OUT.svg

IN holds `em --color always` output. Lines wrap at the last space before 110 columns.
scripts/data/cycle-split.ansi is lines of `em --color always --root <empty dir> -p @system`, with the
" to <root>/" suffix removed and an ellipsis for the lines left out."""
import re
import sys
from svg_theme import MONO, TERMINAL, escape, svg

COLS, CHAR, LINE, PAD, SIZE = 110, 7.2, 18, 14, 12


def spans(line):
    """Split one line into (text, colour, bold, dim) runs."""
    colour, bold, dim, out = None, False, False, []
    for part in re.split(r"(\x1b\[[0-9;]*m)", line):
        m = re.fullmatch(r"\x1b\[([0-9;]*)m", part)
        if not m:
            if part:
                out.append((part, colour, bold, dim))
            continue
        for code in [int(c) for c in m.group(1).split(";") if c] or [0]:
            if code == 0:
                colour, bold, dim = None, False, False
            elif code == 1:
                bold = True
            elif code == 2:
                dim = True
            elif code in TERMINAL:
                colour = code
    return out


def wrap(runs):
    """Cut a line's runs into rows of at most COLS characters, at a space when the row has one."""
    chars = [(c, *style) for text, *style in runs for c in text]
    rows = []
    while len(chars) > COLS:
        cut = max((i + 1 for i in range(COLS) if chars[i][0] == " "), default=COLS)
        rows.append(chars[:cut])
        chars = chars[cut:]
    rows.append(chars)
    return [merge(row) for row in rows]


def merge(chars):
    """Join adjacent characters of the same style back into runs."""
    runs = []
    for c, *style in chars:
        if runs and runs[-1][1:] == tuple(style):
            runs[-1] = (runs[-1][0] + c, *style)
        else:
            runs.append((c, *style))
    return runs


lines = open(sys.argv[1], encoding="utf-8").read().splitlines()
rows = [r for line in lines for r in wrap(spans(line))]
width, height = COLS * CHAR + 2 * PAD, len(rows) * LINE + 2 * PAD - 4
out = [f'<rect width="{width:.0f}" height="{height}" rx="6" fill="{TERMINAL["bg"]}"/>']
for i, row in enumerate(rows):
    tspans = "".join(
        f'<tspan fill="{TERMINAL[colour] if colour else TERMINAL["fg"]}"'
        + (' font-weight="700"' if bold else "") + (' fill-opacity="0.6"' if dim else "") + f">{escape(text)}</tspan>"
        for text, colour, bold, dim in row
    )
    out.append(f'<text x="{PAD}" y="{PAD + 9 + i * LINE}" font-family="{MONO}" font-size="{SIZE}" xml:space="preserve">{tspans}</text>')
label = "\n".join(re.sub(r"\x1b\[[0-9;]*m", "", line) for line in lines)
open(sys.argv[2], "w").write(svg(round(width), height, label, out))
