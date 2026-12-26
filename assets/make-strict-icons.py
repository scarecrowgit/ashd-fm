#!/usr/bin/env python3
"""Writes icons-1/ (tighter) and icons-2/ (strict) from icons/. Standard library only.
The shell's generator (nix-new, ashd/assets), cut to the icons of this app: a subject both have must look
the same in both.
1: same drawings, butt caps, miter joins, corner radii halved.
2: square caps, miter joins, corners of up to 3 units square, and the glyphs in REDRAWN drawn anew."""
import math, pathlib, re, xml.etree.ElementTree as ET
HERE = pathlib.Path(__file__).parent
P = lambda *d: "".join(f'<path d="{x}"/>' for x in d)
DOT = lambda x, y, s=2.4: f'<rect x="{x-s/2:g}" y="{y-s/2:g}" width="{s:g}" height="{s:g}" fill="#000" stroke="none"/>'
REDRAWN = {
 "folder": P("M3 5h7l2.5 3H21v11.5H3z"),
 "music": P("M9 14.5V4h11v13h-5v-5h5", "M9 14.5v5H4v-5z"),
 "home": P("M2.5 11.5L12 3l9.5 8.5", "M5 9.5V20.5h14V9.5", "M10 20.5V14h4v6.5"),
 "lock": P("M4 11h16v9.5H4z", "M7 11V5.5L9 3.5h6l2 2V11"),
 "eye": P("M2 12l5.5-6h9l5.5 6-5.5 6h-9z") + '<circle cx="12" cy="12" r="2.8"/>',
 "link": P("M10 7.5H3v9h7", "M14 7.5h7v9h-7", "M8 12h8"),
}
# strict only: a round point becomes a square one, a rounded triangle a plain one (not "redrawn")
SMALL = {
 "sliders": P("M4 7h2.5M11.5 7H20M4 17h8.5M17.5 17H20", "M7 5h4v4H7z", "M13 15h4v4h-4z"),
 "more": DOT(5, 12, 2.8) + DOT(12, 12, 2.8) + DOT(19, 12, 2.8),
}
num = lambda v: f"{v:.3f}".rstrip("0").rstrip(".").replace("-0", "-0") or "0"

def tokens(d):
    out = []
    for c, a in re.findall(r"([MmLlHhVvCcSsQqTtAaZz])([^MmLlHhVvCcSsQqTtAaZz]*)", d):
        n, i, v = {"M":2,"L":2,"H":1,"V":1,"C":6,"S":4,"A":7,"Z":0}[c.upper()], 0, []
        while i < len(a):
            if n == 7 and len(v) % 7 in (3, 4):
                m = re.compile(r"[\s,]*([01])").match(a, i)
            else:
                m = re.compile(r"[\s,]*([-+]?(?:\d+\.?\d*|\.\d+))").match(a, i)
            if not m: break
            v.append(float(m[1])); i = m.end()
        if n == 0: out.append((c, []))
        for k in range(0, len(v), n or 1):
            out.append((("l" if c == "m" else "L") if c in "mM" and k else c, v[k:k+n]))
    return out

def path(d, k):
    """absolute path; quarter-circle corners of radius <= 3 scaled by k (0: a plain corner)"""
    x = y = sx = sy = 0.0; out = []; pend = None
    for c, v in tokens(d):
        r = c.islower(); C = c.upper(); X, Y = (x, y) if r else (0, 0)
        if C == "M": x, y = X+v[0], Y+v[1]; sx, sy = x, y; out.append(["M", x, y])
        elif C == "L": x, y = X+v[0], Y+v[1]; out.append(["L", x, y])
        elif C == "H": x = X+v[0]; out.append(["L", x, y])
        elif C == "V": y = Y+v[0]; out.append(["L", x, y])
        elif C == "C": out.append(["C"]+[p+(X if i%2==0 else Y) for i, p in enumerate(v)]); x, y = out[-1][-2:]
        elif C == "S":
            px, py = (2*x-out[-1][-4], 2*y-out[-1][-3]) if out[-1][0] == "C" else (x, y)
            out.append(["C", px, py]+[p+(X if i%2==0 else Y) for i, p in enumerate(v)]); x, y = out[-1][-2:]
        elif C == "A":
            nx, ny = X+v[5], Y+v[6]; dx, dy = nx-x, ny-y; R = v[0]
            if R <= 3 and abs(abs(dx)-R) < .01 and abs(abs(dy)-R) < .01 and not v[3]:
                cx, cy = (nx, y) if (dx*dy > 0) == bool(v[4]) else (x, ny)
                ax, ay = cx+(x-cx)*k, cy+(y-cy)*k; bx, by = cx+(nx-cx)*k, cy+(ny-cy)*k
                if out[-1][0] == "M":
                    if k: out.append(["L", ax, ay])
                    else: out.append(["L", cx, cy])
                else: out.append(["L", ax, ay])
                if k: out.append(["A", R*k, R*k, 0, 0, v[4], bx, by])
                out.append(["L", nx, ny])
            else: out.append(["A", v[0], v[1], v[2], v[3], v[4], nx, ny])
            x, y = nx, ny
        elif C == "Z": out.append(["Z"]); x, y = sx, sy
    # drop points repeated in place
    res = []; pos = None
    for s in out:
        if s[0] == "L" and pos and abs(s[1]-pos[0]) < 1e-3 and abs(s[2]-pos[1]) < 1e-3: continue
        res.append(s); pos = s[-2:] if s[0] != "Z" else None
    return " ".join(s[0]+" ".join(num(a) for a in s[1:]) for s in res)

def convert(root, level):
    k = {1: .5, 2: 0}[level]; body = ""
    for e in root:
        tag, a = e.tag.split("}")[-1], dict(e.attrib)
        if tag == "rect" and "rx" in a:
            rx, w, h = float(a["rx"]), float(a["width"]), float(a["height"])
            if not (level == 1 and abs(rx-min(w, h)/2) < .01):
                a["rx"] = num(rx*k)
                if not rx*k: del a["rx"]
        dot = tag == "line" and abs(float(a["x1"])-float(a["x2"])) < .02 and a["y1"] == a["y2"]
        if dot and level == 1: a["stroke-linecap"] = "square"
        if tag == "path":
            pts = [m for m in re.split(r"(?=M)", a["d"]) if m]
            dots = [m for m in pts if m.endswith("h.01")]
            if dots and level == 1:
                body += f'<path d="{"".join(dots)}" stroke-linecap="square"/>'
                a["d"] = "".join(m for m in pts if m not in dots)
            a["d"] = path(a["d"], k)
        body += f"<{tag} " + " ".join(f'{x}="{y}"' for x, y in a.items()) + "/>"
    return body

if __name__ == "__main__":
    for level in (1, 2):
        out = HERE / f"icons-{level}"; out.mkdir(exist_ok=True)
        for f in sorted((HERE / "icons").glob("*.svg")):
            n = f.stem; src = f.read_text()
            root = ET.fromstring(src)
            body = REDRAWN.get(n) or SMALL.get(n) if level == 2 else None
            body = body or convert(root, level)
            sw = root.attrib["stroke-width"]
            (out / f.name).write_text(f'<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="{sw}" stroke-linecap="{"square" if level == 2 else "butt"}" stroke-linejoin="miter">{body}</svg>\n')
