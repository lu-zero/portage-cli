#!/usr/bin/env python3
"""Write what each crate does along em's pipeline: scripts/components.py docs/design/img/components.svg

The jobs are the crate table of docs/design/architecture.md, shortened; a crate
that serves two steps appears in both, dashed the second time."""
import sys
from svg_theme import FONT, escape, svg

W, M, GAP, TOP, BH, VGAP = 720, 16, 14, 122, 52, 10
CW = (W - 2 * M - 3 * GAP) / 4
# (step, [(crate, job line 1, job line 2, again)])
STEPS = [
    ("read", [
        ("portage-repo", "repositories, profiles,", "make.conf, package.*", False),
        ("portage-metadata", "md5-cache entries: IUSE,", "KEYWORDS, dependencies", False),
        ("portage-atom", "atoms, versions,", "dependency trees", False),
        ("portage-vdb", "what is installed:", "/var/db/pkg", False),
    ]),
    ("decide", [
        ("portage-resolve", "USE, keywords, masks,", "roots, post-solve checks", False),
        ("portage-atom-pubgrub", "PubGrub bridge,", "the default resolver", False),
        ("portage-atom-resolvo", "resolvo (SAT) bridge,", "behind a Cargo feature", False),
        ("portage-solver", "the trait and vocabulary", "both bridges share", False),
    ]),
    ("fetch", [
        ("portage-distfiles", "SRC_URI from mirrors,", "checked against Manifest", False),
        ("portage-binpkg", "GPKG binary packages", "from a binhost", False),
        ("gentoo-stages", "stage3 tarballs:", "download and cache", False),
    ]),
    ("build and install", [
        ("portage-repo", "ebuild phases in brush,", "a bash inside em", True),
        ("portage-cli", "the build worker,", "sandboxed or privileged", True),
        ("portage-vdb", "merge, register,", "file collisions", True),
        ("portage-binpkg", "write a GPKG of", "what was built", True),
    ]),
]
out = []


def text(x, y, s, size=11.5, colour="muted", weight=None, anchor="start"):
    w = f' font-weight="{weight}"' if weight else ""
    out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-family="{FONT}" font-size="{size}" class="em-{colour}" text-anchor="{anchor}"{w}>{escape(s)}</text>')


out.append('<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">'
           '<path d="M0 0 L10 5 L0 10 z" class="em-arrow-muted"/></marker></defs>')

out.append(f'<rect x="{M}" y="14" width="{W - 2 * M}" height="48" rx="6" class="em-box-accent" stroke-width="1.5"/>')
text(W / 2, 35, "em  (portage-cli)", 14, "ink", 600, "middle")
text(W / 2, 53, "the command line, the applets, the plan display and the merge loop", 11.5, "muted", None, "middle")

for i, (step, crates) in enumerate(STEPS):
    x = M + i * (CW + GAP)
    out.append(f'<path d="M{x + CW / 2:.1f} 62 L{x + CW / 2:.1f} 84" class="em-line-muted" stroke-width="1.3" marker-end="url(#arrow)"/>')
    text(x + CW / 2, 102, step, 13, "accent", 600, "middle")
    if i:
        out.append(f'<path d="M{x - GAP + 2:.1f} 98 L{x - 2:.1f} 98" class="em-line-muted" stroke-width="1.3" marker-end="url(#arrow)"/>')
    for j, (crate, a, b, again) in enumerate(crates):
        y = TOP + j * (BH + VGAP)
        colour, dash = ("muted", ' stroke-dasharray="5 3"') if again else ("accent", "")
        out.append(f'<rect x="{x:.1f}" y="{y}" width="{CW:.1f}" height="{BH}" rx="6" class="em-box-{colour}" stroke-width="1.5"{dash}/>')
        text(x + 10, y + 18, crate, 12, "ink" if not again else "muted", 600)
        text(x + 10, y + 33, a)
        text(x + 10, y + 46, b)

fy = TOP + 4 * (BH + VGAP) + 8
half = (W - 2 * M - GAP) / 2
for k, (crate, job) in enumerate([("gentoo-core", "architectures, variants, USE tokens"), ("gentoo-interner", "string interning")]):
    x = M + k * (half + GAP)
    out.append(f'<rect x="{x:.1f}" y="{fy}" width="{half:.1f}" height="34" rx="6" class="em-box-accent" stroke-width="1.5"/>')
    text(x + 10, fy + 21.5, crate, 12, "ink", 600)
    text(x + 118, fy + 21.5, job)
text(W / 2, fy + 52, "used by every step", 11, "muted", None, "middle")

ly = fy + 78
out.append(f'<rect x="{M}" y="{ly - 11}" width="22" height="14" rx="3" class="em-box-muted" stroke-width="1.5" stroke-dasharray="5 3"/>')
text(M + 30, ly, "a crate already shown, doing a second job")
open(sys.argv[1], "w").write(svg(W, ly + 14, "What each crate does, from reading the tree to installing a package.", out))
