#!/usr/bin/env python3
"""Write which em command takes the place of each Gentoo tool: scripts/ecosystem.py [--intro] OUT.svg

The rows and their status follow the README's applet table; tools are grouped by the package
that ships them. --intro keeps only the everyday tools, for the introduction."""
import sys
from svg_theme import FONT, escape, svg

MONO = "ui-monospace,SFMono-Regular,Menlo,Consolas,monospace"
W, M, GAP, ROW, HEAD = 720, 16, 24, 22, 34
CW = (W - 2 * M - GAP) / 2
WORKING, PARTIAL, OWN = "green", "partial", "accent"
# column: [(package, [(tool, em command, status)])]
COLUMNS = [
    [
        ("sys-apps/portage", [
            ("emerge", "em", WORKING),
            ("emerge --sync", "em sync", WORKING),
            ("emerge --regen", "em regen", WORKING),
            ("emerge --search", "em search", WORKING),
            ("emerge --depclean", "em depclean", WORKING),
            ("ebuild", "em ebuild", WORKING),
            ("emaint", "em maint", PARTIAL),
            ("portageq", "em portageq", PARTIAL),
            ("quickpkg", "em quickpkg", WORKING),
            ("env-update", "em env", WORKING),
            ("etc-update, dispatch-conf", "em etc", WORKING),
            ("emirrordist", "em mirrordist", WORKING),
        ]),
        ("only in em", [
            ("", "em atom", OWN),
            ("", "em pkg", OWN),
            ("", "em setup", OWN),
            ("", "em toolchain", OWN),
            ("", "em active", OWN),
        ]),
    ],
    [
        ("app-portage/gentoolkit", [
            ("equery", "em query", PARTIAL),
            ("euse", "em use", PARTIAL),
            ("eclean", "em clean", WORKING),
            ("revdep-rebuild", "em revdep", WORKING),
            ("glsa-check", "em select glsa", PARTIAL),
        ]),
        ("app-admin/eselect", [("eselect", "em select", PARTIAL)]),
        ("app-portage/portage-utils", [("qgrep", "em grep", WORKING)]),
        ("app-portage/genlop", [("genlop", "em log", WORKING)]),
        ("app-portage/elogv", [("elogv", "em read", WORKING)]),
        ("sys-devel/crossdev", [("crossdev", "em crossdev", WORKING)]),
        ("dev-util/catalyst", [("catalyst stage1, stage3", "em stages", PARTIAL)]),
    ],
]
INTRO = {"emerge", "emerge --sync", "emerge --search", "emerge --depclean", "emaint", "etc-update, dispatch-conf",
         "equery", "euse", "eclean", "revdep-rebuild", "eselect", "genlop"}
intro = sys.argv[1] == "--intro"
if intro:
    COLUMNS = [[(pkg, kept) for pkg, rows in groups if (kept := [r for r in rows if r[0] in INTRO])]
               for groups in COLUMNS]
out = []


def text(x, y, s, size=11.5, colour="muted", weight=None, anchor="start", font=FONT):
    w = f' font-weight="{weight}"' if weight else ""
    out.append(f'<text x="{x:.1f}" y="{y:.1f}" font-family="{font}" font-size="{size}" class="em-{colour}" text-anchor="{anchor}"{w}>{escape(s)}</text>')


def pill(x, y, w, label, status):
    dash = ' stroke-dasharray="4 2.5"' if status == PARTIAL else ""
    out.append(f'<rect x="{x:.1f}" y="{y - 13:.1f}" width="{w}" height="18" rx="9" class="em-box-{status}" stroke-width="1.3"{dash}/>')
    text(x + w / 2, y, label, 11.5, "ink", 600, "middle", MONO)


out.append('<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">'
           '<path d="M0 0 L10 5 L0 10 z" class="em-arrow-muted"/></marker></defs>')
text(M, 22, "Gentoo tool", 12, "muted", 600)
text(M + CW, 22, "em", 12, "muted", 600, "end")
text(M + CW + GAP, 22, "Gentoo tool", 12, "muted", 600)
text(W - M, 22, "em", 12, "muted", 600, "end")

bottom = 0
for c, groups in enumerate(COLUMNS):
    x, y = M + c * (CW + GAP), 34
    for package, rows in groups:
        y += HEAD
        text(x, y - 10, package, 12, "accent", 600)
        out.append(f'<path d="M{x:.1f} {y - 5} L{x + CW:.1f} {y - 5}" class="em-grid" stroke-width="1"/>')
        y -= 6
        for tool, cmd, status in rows:
            y += ROW
            if tool:
                text(x + 8, y, tool, 11.5, "ink", None, "start", MONO)
                out.append(f'<path d="M{x + 194:.1f} {y - 4} L{x + 212:.1f} {y - 4}" class="em-line-muted" stroke-width="1.2" marker-end="url(#arrow)"/>')
            pill(x + CW - 116, y, 116, cmd, status)
    bottom = max(bottom, y)

ly = bottom + 34
legend = [(WORKING, "working"), (PARTIAL, "partial: see the applet notes"), (OWN, "no Gentoo counterpart")]
for i, (status, label) in enumerate(legend[:2] if intro else legend):
    lx = M + [0, 120, 370][i]
    dash = ' stroke-dasharray="4 2.5"' if status == PARTIAL else ""
    out.append(f'<rect x="{lx}" y="{ly - 11}" width="22" height="14" rx="7" class="em-box-{status}" stroke-width="1.3"{dash}/>')
    text(lx + 30, ly, label)
title = "Which em command takes the place of each everyday Gentoo tool." if intro else \
    "Which em command takes the place of each Gentoo tool, grouped by the package that ships it."
open(sys.argv[-1], "w").write(svg(W, ly + 12, title, out))
