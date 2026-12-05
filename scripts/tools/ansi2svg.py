#!/usr/bin/env python3
"""Render a captured terminal session (ANSI colours) as a terminal-window SVG.

Used to produce the console screenshots in README.md from *real* tool output:

    script -qfc "amd-pcm-iio -width=120 -i=10" cap.typescript   # capture with colour
    scripts/tools/ansi2svg.py cap.typescript out.svg --last-frame --title "amd-pcm-iio"

Every text run is placed on an exact character grid (x = column × cell width, with
textLength), so box-drawing and block glyphs line up even if the viewer's font differs.
If fontTools is importable, a subset of DejaVu Sans Mono covering the captured characters is
embedded in the SVG, so it renders identically on GitHub (images cannot load web fonts).
"""
import argparse, base64, html, os, re, sys

CELL_W, LINE_H, FONT = 8.43, 17.0, 14.0
PAD_X, PAD_TOP, PAD_BOTTOM = 16, 44, 16
BG, FG, DIMFG = "#0d1117", "#d7dde3", "#7d8590"
BASIC = ["#484f58", "#ff7b72", "#3fb950", "#d29922", "#58a6ff", "#bc8cff", "#39c5cf", "#b1bac4",
         "#6e7681", "#ffa198", "#56d364", "#e3b341", "#79c0ff", "#d2a8ff", "#56d4dd", "#f0f6fc"]


def xterm256(n):
    if n < 16:
        return BASIC[n]
    if n < 232:
        n -= 16
        r, g, b = n // 36, (n // 6) % 6, n % 6
        c = lambda v: 0 if v == 0 else 55 + v * 40
        return f"#{c(r):02x}{c(g):02x}{c(b):02x}"
    v = 8 + (n - 232) * 10
    return f"#{v:02x}{v:02x}{v:02x}"


def last_frame(raw):
    """Keep what follows the last cursor-home (full-screen redraw tools)."""
    parts = re.split(r"\x1b\[(?:1;1)?H", raw)
    frames = [p for p in parts if p.strip()]
    return frames[-1] if frames else raw


def clean(raw):
    raw = re.sub(r"\x1b\[[0-9;?]*[JKhlABCDEFGsu]", "", raw)  # erase / cursor / modes
    raw = re.sub(r"\x1b\][^\x07]*\x07", "", raw)              # OSC titles
    raw = raw.replace("\r\n", "\n").replace("\r", "")
    raw = re.sub(r"\nScript (started|done).*", "", raw)
    return raw.strip("\n")


def parse(text):
    """→ list of lines, each a list of (text, fg, bold, dim)."""
    lines, cur = [], []
    fg, bold, dim = None, False, False
    for tok in re.split(r"(\x1b\[[0-9;]*m|\n)", text):
        if tok == "\n":
            lines.append(cur); cur = []
            continue
        m = re.fullmatch(r"\x1b\[([0-9;]*)m", tok)
        if m:
            codes = [int(c) if c else 0 for c in m.group(1).split(";")] if m.group(1) else [0]
            i = 0
            while i < len(codes):
                c = codes[i]
                if c == 0:
                    fg, bold, dim = None, False, False
                elif c == 1:
                    bold = True
                elif c == 2:
                    dim = True
                elif c == 22:
                    bold = dim = False
                elif 30 <= c <= 37:
                    fg = BASIC[c - 30]
                elif 90 <= c <= 97:
                    fg = BASIC[c - 90 + 8]
                elif c == 39:
                    fg = None
                elif c == 38 and i + 2 < len(codes) and codes[i + 1] == 5:
                    fg = xterm256(codes[i + 2]); i += 2
                elif c == 38 and i + 4 < len(codes) and codes[i + 1] == 2:
                    fg = "#%02x%02x%02x" % tuple(codes[i + 2:i + 5]); i += 4
                i += 1
            continue
        if tok:
            cur.append((tok, fg, bold, dim))
    if cur:
        lines.append(cur)
    while lines and not "".join(t for t, *_ in lines[-1]).strip():
        lines.pop()
    return lines


def font_css(chars):
    try:
        from fontTools import subset
        from fontTools.ttLib import TTFont
    except ImportError:
        return ""
    import io
    css = []
    for weight, path in ((400, "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"),
                         (700, "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf")):
        if not os.path.exists(path):
            return ""
        font = TTFont(path)
        opts = subset.Options(); opts.flavor = "woff2"
        s = subset.Subsetter(opts); s.populate(text=chars); s.subset(font)
        buf = io.BytesIO(); font.flavor = "woff2"; font.save(buf)
        b64 = base64.b64encode(buf.getvalue()).decode()
        css.append(f"@font-face{{font-family:'TermMono';font-weight:{weight};"
                   f"src:url(data:font/woff2;base64,{b64}) format('woff2')}}")
    return "".join(css)


def render(lines, title, cols=None):
    width_cols = cols or max((sum(len(t) for t, *_ in l) for l in lines), default=80)
    w = PAD_X * 2 + width_cols * CELL_W
    h = PAD_TOP + len(lines) * LINE_H + PAD_BOTTOM
    chars = "".join(sorted({c for l in lines for t, *_ in l for c in t} | set(title)))
    o = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w:.0f} {h:.0f}" width="{w:.0f}" '
         f'role="img" aria-label="{html.escape(title)} terminal output">',
         f"<style>{font_css(chars)}text{{font-family:'TermMono','DejaVu Sans Mono',Menlo,Consolas,monospace;"
         f"font-size:{FONT}px;white-space:pre}}</style>",
         f'<rect width="{w:.0f}" height="{h:.0f}" rx="10" fill="{BG}"/>',
         f'<rect width="{w:.0f}" height="30" rx="10" fill="#161b22"/><rect y="20" width="{w:.0f}" height="10" fill="#161b22"/>',
         '<circle cx="18" cy="15" r="5.5" fill="#ff5f57"/><circle cx="36" cy="15" r="5.5" fill="#febc2e"/>'
         '<circle cx="54" cy="15" r="5.5" fill="#28c840"/>',
         f'<text x="{w/2:.0f}" y="19.5" text-anchor="middle" fill="#8b949e" style="font-size:12px">{html.escape(title)}</text>']
    for row, line in enumerate(lines):
        y = PAD_TOP + row * LINE_H + FONT * 0.8
        col = 0
        for t0, fg, bold, dim in line:
            # light-shade cells (░) are drawn as faint solid cells: the glyph's dither
            # pattern turns into colour noise when an <img> is downscaled
            for t in re.split(r"(░+)", t0):
                if not t:
                    continue
                color = fg or (DIMFG if dim else FG)
                if t[0] == "░":
                    o.append(f'<rect x="{PAD_X + col * CELL_W + 0.5:.2f}" y="{y - FONT * 0.78:.1f}" '
                             f'width="{len(t) * CELL_W - 1:.2f}" height="{FONT * 0.95:.1f}" rx="1.5" '
                             f'fill="{color}" opacity="0.22"/>')
                elif t.strip():
                    attrs = ' font-weight="bold"' if bold else ""
                    if dim and fg:
                        attrs += ' opacity="0.65"'
                    o.append(f'<text x="{PAD_X + col * CELL_W:.2f}" y="{y:.1f}" fill="{color}"{attrs} '
                             f'textLength="{len(t) * CELL_W:.2f}" lengthAdjust="spacingAndGlyphs" '
                             f'xml:space="preserve">{html.escape(t)}</text>')
                col += len(t)
    o.append("</svg>")
    return "\n".join(o)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("input"); ap.add_argument("output")
    ap.add_argument("--title", default="terminal")
    ap.add_argument("--last-frame", action="store_true", help="keep only the last full-screen redraw")
    ap.add_argument("--cols", type=int, help="fixed width in columns")
    ap.add_argument("--max-lines", type=int)
    a = ap.parse_args()
    raw = open(a.input, "rb").read().decode("utf-8", "replace")
    if a.last_frame:
        raw = last_frame(raw)
    lines = parse(clean(raw))
    if a.max_lines:
        lines = lines[:a.max_lines]
    open(a.output, "w").write(render(lines, a.title, a.cols))
    print(f"{a.output}: {len(lines)} lines", file=sys.stderr)


if __name__ == "__main__":
    main()
