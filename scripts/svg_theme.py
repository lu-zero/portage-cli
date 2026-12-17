"""Palette for the generated figures, scoped to the figure so it works inline or as an image.

The same values as winnow-args' figures. Light values hold 4.5:1 (text) and 3:1
(marks) on white; dark values the same on a near-black canvas. The background
stays transparent: the embedding page supplies it."""

FONT = "ui-sans-serif,system-ui,Segoe UI,Helvetica,Arial,sans-serif"
MONO = "ui-monospace,SFMono-Regular,Menlo,Consolas,monospace"

# A dark terminal for captured output, the same in either colour scheme; each colour holds 4.5:1 on it.
TERMINAL = {"bg": "#1e1f22", "fg": "#d4d4d4", 31: "#f28b82", 32: "#81c995", 33: "#fdd663", 34: "#8ab4f8",
            35: "#d7aefb", 36: "#78d9ec", 37: "#e8eaed"}

STYLE = """<style>
.em-figure {
    --ink: #17181a;
    --muted: #6b6b6b;
    --accent: #2f8f8f;
    --green: #3e8e41;
    --partial: #5f8787;
    --bad: #c95050;
    --warn: #c46a6a;
}
@media (prefers-color-scheme: dark) {
    .em-figure {
        --ink: #e6e6e6;
        --muted: #a8a8a8;
        --accent: #7fd1d1;
        --green: #7fd17f;
        --partial: #afd0d0;
        --bad: #ef7f7f;
        --warn: #e7a0a0;
    }
}
.em-ink { fill: var(--ink); }
.em-muted { fill: var(--muted); }
.em-accent { fill: var(--accent); }
.em-green { fill: var(--green); }
.em-partial { fill: var(--partial); }
.em-bad { fill: var(--bad); }
.em-warn { fill: var(--warn); }
.em-box-accent { fill: var(--accent); fill-opacity: 0.08; stroke: var(--accent); }
.em-box-green { fill: var(--green); fill-opacity: 0.08; stroke: var(--green); }
.em-box-partial { fill: var(--partial); fill-opacity: 0.08; stroke: var(--partial); }
.em-box-muted { fill: var(--muted); fill-opacity: 0.06; stroke: var(--muted); }
.em-line-muted { fill: none; stroke: var(--muted); }
.em-grid { stroke: var(--muted); stroke-opacity: 0.35; }
.em-arrow-muted { fill: var(--muted); }
</style>"""


def escape(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace('"', "&quot;")


def svg(width, height, label, body):
    """Wrap the figure's elements, drawn at `width` units, in a 1024-pixel-wide SVG."""
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" class="em-figure" width="1024" '
        f'height="{round(height * 1024 / width)}" viewBox="0 0 {width} {height}" role="img" '
        f'aria-label="{escape(label)}">\n{STYLE}\n'
        f'<rect width="{width}" height="{height}" fill="none"/>\n' + "\n".join(body) + "\n</svg>\n"
    )
