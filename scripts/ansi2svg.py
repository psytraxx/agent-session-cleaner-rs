#!/usr/bin/env python3
"""Renders a terminal capture with ANSI colors (`tmux capture-pane -e -p`) as an SVG image.

Usage: tmux capture-pane -e -p -t <pane> | scripts/ansi2svg.py > screenshot.svg
"""

import html
import re
import sys

CW, CH, PAD, FONT = 8.4, 18, 14, 14
FG, BG = "#d8dee9", "#1e222a"
# xterm's first 16 colors, matching a dark theme.
BASE16 = [
    "#3b4252", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#d8dee9",
    "#5c6370", "#ff7a85", "#b5e890", "#ffd68a", "#7cc4ff", "#de98f0", "#7fd4df", "#ffffff",
]


def color256(n: int) -> str:
    if n < 16:
        return BASE16[n]
    if n < 232:
        n -= 16
        steps = [0, 95, 135, 175, 215, 255]
        return "#%02x%02x%02x" % (steps[n // 36], steps[n // 6 % 6], steps[n % 6])
    g = 8 + (n - 232) * 10
    return "#%02x%02x%02x" % (g, g, g)


def parse_sgr(params: list, st: dict) -> None:
    i = 0
    while i < len(params):
        p = params[i]
        if p == 0:
            st.clear()
        elif p == 1:
            st["bold"] = True
        elif p == 2:
            st["dim"] = True
        elif p == 3:
            st["italic"] = True
        elif p == 4:
            st["underline"] = True
        elif p == 7:
            st["reverse"] = True
        elif p == 22:
            st.pop("bold", None)
            st.pop("dim", None)
        elif p == 23:
            st.pop("italic", None)
        elif p == 24:
            st.pop("underline", None)
        elif p == 27:
            st.pop("reverse", None)
        elif 30 <= p <= 37:
            st["fg"] = BASE16[p - 30]
        elif 90 <= p <= 97:
            st["fg"] = BASE16[p - 90 + 8]
        elif 40 <= p <= 47:
            st["bg"] = BASE16[p - 40]
        elif 100 <= p <= 107:
            st["bg"] = BASE16[p - 100 + 8]
        elif p == 39:
            st.pop("fg", None)
        elif p == 49:
            st.pop("bg", None)
        elif p in (38, 48):
            key = "fg" if p == 38 else "bg"
            if params[i + 1 : i + 2] == [5]:
                st[key] = color256(params[i + 2])
                i += 2
            elif params[i + 1 : i + 2] == [2]:
                st[key] = "#%02x%02x%02x" % tuple(params[i + 2 : i + 5])
                i += 4
        i += 1


# Box-drawing and block characters, drawn as shapes so borders join regardless of the font.
# Each entry: segments from the cell center to (l)eft, (r)ight, (u)p, (d)own; or a special kind.
BOX = {
    "─": "lr", "│": "ud", "║": "ud", "┌": "rd", "╭": "rd", "┐": "ld", "╮": "ld",
    "└": "ru", "╰": "ru", "┘": "lu", "╯": "lu", "├": "udr", "┤": "udl", "┬": "lrd", "┴": "lru",
    "┼": "lrud", "█": "full", "▲": "up", "▼": "down",
}


def box_shape(c: str, px: float, py: float, color: str) -> str:
    kind = BOX[c]
    cx, cy = px + CW / 2, py + CH / 2
    if kind == "full":
        return f'<rect x="{px:.1f}" y="{py}" width="{CW + 0.3:.1f}" height="{CH + 0.3}" fill="{color}"/>'
    if kind in ("up", "down"):
        a, b = (py + CH * 0.3, py + CH * 0.7) if kind == "up" else (py + CH * 0.7, py + CH * 0.3)
        return (f'<path d="M{cx:.1f},{a:.1f} L{px + CW * 0.9:.1f},{b:.1f} '
                f'L{px + CW * 0.1:.1f},{b:.1f}Z" fill="{color}"/>')
    ends = {"l": (px, cy), "r": (px + CW, cy), "u": (cx, py), "d": (cx, py + CH)}
    d = " ".join(f"M{cx:.1f},{cy:.1f} L{ends[k][0]:.1f},{ends[k][1]:.1f}" for k in kind)
    return f'<path d="{d}" stroke="{color}" stroke-width="1.2" stroke-linecap="square" fill="none"/>'


def main() -> None:
    lines = sys.stdin.read().rstrip("\n").split("\n")
    rows = []  # each row: list of (char, style)
    st: dict = {}
    for line in lines:
        row = []
        for tok in re.split(r"(\x1b\[[0-9;:]*m)", line):
            m = re.fullmatch(r"\x1b\[([0-9;:]*)m", tok)
            if m:
                parse_sgr([int(x or 0) for x in re.split("[;:]", m.group(1))], st)
            else:
                row.extend((c, dict(st)) for c in tok)
        rows.append(row)

    cols = max(len(r) for r in rows)
    w, h = cols * CW + 2 * PAD, len(rows) * CH + 2 * PAD
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0f}" height="{h:.0f}" '
        f'viewBox="0 0 {w:.0f} {h:.0f}">',
        f'<rect width="100%" height="100%" rx="8" fill="{BG}"/>',
        f'<g font-family="ui-monospace,SFMono-Regular,Menlo,Consolas,monospace" '
        f'font-size="{FONT}" xml:space="preserve">',
    ]
    for y, row in enumerate(rows):
        # Group runs of cells with the same style.
        runs, x = [], 0
        for c, s in row:
            if c in BOX:
                runs.append([x, c, s])
                x += 1
                continue
            if runs and runs[-1][2] == s and runs[-1][1][-1] not in BOX:
                runs[-1][1] += c
            else:
                runs.append([x, c, s])
            x += 1
        for x0, text, s in runs:
            fg, bg = s.get("fg", FG), s.get("bg")
            if s.get("reverse"):
                fg, bg = bg or BG, fg
            px, py = PAD + x0 * CW, PAD + y * CH
            if bg:
                out.append(f'<rect x="{px:.1f}" y="{py}" width="{len(text) * CW:.1f}" '
                           f'height="{CH}" fill="{bg}"/>')
            if text in BOX:
                out.append(box_shape(text, px, py, fg))
                continue
            if not text.strip():
                continue
            attrs = f'fill="{fg}"'
            if s.get("bold"):
                attrs += ' font-weight="bold"'
            if s.get("dim"):
                attrs += ' opacity="0.6"'
            if s.get("italic"):
                attrs += ' font-style="italic"'
            if s.get("underline"):
                attrs += ' text-decoration="underline"'
            out.append(f'<text x="{px:.1f}" y="{py + CH * 0.75:.1f}" '
                       f'textLength="{len(text) * CW:.1f}" lengthAdjust="spacingAndGlyphs" '
                       f'{attrs}>{html.escape(text)}</text>')
    out.append("</g></svg>")
    print("\n".join(out))


if __name__ == "__main__":
    main()
