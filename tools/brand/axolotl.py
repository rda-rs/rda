"""The rda axolotl, drawn in code.

Everything is plain SVG built from a few shapes on a 400 x 300 canvas:

- the head (a rounded loaf), which is also the whole body;
- six gills, three per side, tapered tubes with frond strokes;
- two ringed horns;
- short arms and two feet under the head.

There are no outlines: shapes are flat fills, with hard-edged shade shapes
clipped to the head. The logo is the head alone; the mascot is the head with
arms and feet. Poses change only the arms, the face and an optional prop.
"""
import math

# Palette ("deep rust"). Keep in sync with assets/brand/README.md.
BODY = "#E8622A"
SHADE = "#C94E1C"
BELLY = "#F6B58C"
GILL = "#B5301E"
FROND = "#F2825C"
ARM = "#D9561F"
HORN = "#EDC197"
HORN_LIGHT = "#FBE2C6"
HORN_RING = "#CF9A70"
HORN_BASE = "#D99063"
INK = "#1B1C21"
LIGHT = "#F4F4F2"
PROP = "#2A2C33"
PROP_LIGHT = "#3A3D46"

HEAD = "M84 174C84 112 138 90 200 90C262 90 316 112 316 174C316 230 268 252 200 252C132 252 84 230 84 174Z"
GILLS = [
    [(118, 118), (92, 90), (70, 56), (60, 40)],   # top, longest
    [(98, 142), (66, 130), (34, 116)],
    [(94, 168), (66, 174), (44, 184)],            # bottom, shortest
]
HORN_LEFT = [(178, 118), (170, 92), (156, 70), (138, 58), (122, 58)]
HORN_RIGHT = [(400 - x, y) for x, y in HORN_LEFT]


# --- geometry ---------------------------------------------------------------

def catmull(points, samples=16):
    """Catmull-Rom spline through `points`."""
    pts = [points[0]] + points + [points[-1]]
    out = []
    for i in range(1, len(pts) - 2):
        p0, p1, p2, p3 = pts[i - 1], pts[i], pts[i + 1], pts[i + 2]
        for s in range(samples):
            t = s / samples
            t2, t3 = t * t, t * t * t
            out.append(tuple(
                0.5 * (2 * p1[k] + (-p0[k] + p2[k]) * t + (2 * p0[k] - 5 * p1[k] + 4 * p2[k] - p3[k]) * t2
                       + (-p0[k] + 3 * p1[k] - 3 * p2[k] + p3[k]) * t3) for k in (0, 1)))
    out.append(points[-1])
    return out


def _frame(points, w0, w1, samples=16, power=0.8):
    line = catmull(points, samples)
    n = len(line)
    left, right, normals, widths = [], [], [], []
    for i, (x, y) in enumerate(line):
        a, b = line[max(i - 1, 0)], line[min(i + 1, n - 1)]
        dx, dy = b[0] - a[0], b[1] - a[1]
        length = math.hypot(dx, dy) or 1
        nx, ny = -dy / length, dx / length
        w = w0 + (w1 - w0) * ((i / (n - 1)) ** power)
        normals.append((nx, ny))
        widths.append(w)
        left.append((x + nx * w / 2, y + ny * w / 2))
        right.append((x - nx * w / 2, y - ny * w / 2))
    tx, ty = line[-1]
    r = widths[-1] / 2
    nx, ny = normals[-1]
    fx, fy = ny, -nx
    cap = [(tx + (math.cos(math.pi * k / 12) * nx + math.sin(math.pi * k / 12) * fx) * r,
            ty + (math.cos(math.pi * k / 12) * ny + math.sin(math.pi * k / 12) * fy) * r) for k in range(1, 12)]
    return line, left, right, normals, widths, cap


def _poly(points):
    return "M" + " L".join(f"{x:.1f} {y:.1f}" for x, y in points) + "Z"


def tube(points, w0, w1, fill):
    """A tapered tube along a spline, with a round cap at the end."""
    _, left, right, _, _, cap = _frame(points, w0, w1)
    return f'<path d="{_poly(left + cap + list(reversed(right)))}" fill="{fill}"/>'


def mirror(points):
    return [(400 - x, y) for x, y in points]


# --- parts ------------------------------------------------------------------

def gill(points, w0=20, w1=11, fronds=5, length=17):
    line = catmull(points, 20)
    count = len(line)
    out = ""
    for k in range(fronds):
        i = min(int(count * (0.22 + 0.72 * k / (fronds - 1))), count - 2)
        x, y = line[i]
        a, b = line[i - 1], line[i + 1]
        dx, dy = b[0] - a[0], b[1] - a[1]
        n = math.hypot(dx, dy) or 1
        nx, ny, tx, ty = -dy / n, dx / n, dx / n, dy / n
        ln = length * (1 - 0.35 * k / (fronds - 1))
        for side in (1, -1):
            ex = x + (nx * side * 0.8 + tx * 0.6) * ln
            ey = y + (ny * side * 0.8 + ty * 0.6) * ln
            out += f'<path d="M{x:.1f} {y:.1f}L{ex:.1f} {ey:.1f}" stroke="{FROND}" stroke-width="6.5" stroke-linecap="round"/>'
    return out + tube(points, w0, w1, GILL)


def gills(detail=True, color=GILL):
    out = ""
    for pts in GILLS:
        if detail:
            out += gill(pts) + gill(mirror(pts))
        else:
            out += tube(pts, 30, 20, color) + tube(mirror(pts), 30, 20, color)
    return out


def horn(points, uid, w0=34, w1=7):
    """A curved horn: bone tones, a lit edge, growth rings and a shaded base."""
    line, left, right, normals, widths, cap = _frame(points, w0, w1, samples=24, power=1.15)
    n = len(line)
    outline = _poly(left + cap + list(reversed(right)))
    lit = [(x + nx * w * 0.16, y + ny * w * 0.16) for (x, y), (nx, ny), w in zip(line, normals, widths)]
    band = _poly(left + cap[:6] + list(reversed(lit)))
    rings = ""
    for t in (0.16, 0.3, 0.44, 0.57, 0.69):
        i = int(t * (n - 1))
        (lx, ly), (rx, ry) = left[i], right[i]
        x, y = line[i]
        a, b = line[max(i - 1, 0)], line[min(i + 1, n - 1)]
        dx, dy = b[0] - a[0], b[1] - a[1]
        length = math.hypot(dx, dy) or 1
        bow = widths[i] * 0.28
        rings += (f'<path d="M{lx:.1f} {ly:.1f}Q{x + dx / length * bow:.1f} {y + dy / length * bow:.1f} {rx:.1f} {ry:.1f}" '
                  f'fill="none" stroke="{HORN_RING}" stroke-width="2.6" stroke-linecap="round"/>')
    return (f'<clipPath id="{uid}"><path d="{outline}"/></clipPath><path d="{outline}" fill="{HORN}"/>'
            f'<g clip-path="url(#{uid})"><path d="{band}" fill="{HORN_LIGHT}"/>{rings}'
            f'<circle cx="{line[0][0]:.1f}" cy="{line[0][1]:.1f}" r="{w0 * 0.75:.1f}" fill="{HORN_BASE}"/></g>')


def horns(uid, detail=True, color=HORN):
    if detail:
        return horn(HORN_LEFT, f"{uid}-hl") + horn(HORN_RIGHT, f"{uid}-hr")
    return tube(HORN_LEFT, 32, 12, color) + tube(HORN_RIGHT, 32, 12, color)


def eyes(kind="open"):
    xs = (148, 252)
    if kind == "happy":
        return "".join(f'<path d="M{x - 13} 172Q{x} 156 {x + 13} 172" fill="none" stroke="{INK}" stroke-width="6.5" stroke-linecap="round"/>' for x in xs)
    if kind == "closed":
        return "".join(f'<path d="M{x - 13} 166Q{x} 178 {x + 13} 166" fill="none" stroke="{INK}" stroke-width="6" stroke-linecap="round"/>' for x in xs)
    if kind == "wide":
        return "".join(f'<circle cx="{x}" cy="166" r="15" fill="{INK}"/><circle cx="{x + 5}" cy="160" r="5" fill="#FFFFFF"/>'
                       f'<circle cx="{x - 5}" cy="172" r="2.2" fill="#FFFFFF"/>' for x in xs)
    if kind == "focus":
        return "".join(f'<circle cx="{x}" cy="172" r="12" fill="{INK}"/><circle cx="{x + 4}" cy="168" r="3.6" fill="#FFFFFF"/>'
                       f'<path d="M{x - 14} 150L{x + 12} 154" stroke="{SHADE}" stroke-width="5" stroke-linecap="round"/>' for x in xs)
    if kind == "side":
        return "".join(f'<circle cx="{x + 6}" cy="164" r="13" fill="{INK}"/><circle cx="{x + 10}" cy="159" r="4" fill="#FFFFFF"/>' for x in xs)
    return "".join(f'<circle cx="{x}" cy="168" r="13.5" fill="{INK}"/><circle cx="{x + 5}" cy="163" r="4.2" fill="#FFFFFF"/>' for x in xs)


def mouth(kind="smile"):
    if kind == "open":
        return (f'<path d="M180 200Q200 230 220 200Z" fill="{INK}"/>'
                f'<path d="M190 214Q200 222 210 214" fill="none" stroke="#E86A6A" stroke-width="5" stroke-linecap="round"/>')
    if kind == "o":
        return f'<ellipse cx="200" cy="210" rx="8" ry="10" fill="{INK}"/>'
    if kind == "flat":
        return f'<path d="M184 206Q200 210 216 206" fill="none" stroke="{INK}" stroke-width="5.5" stroke-linecap="round"/>'
    if kind == "small":
        return f'<path d="M190 206Q200 212 210 206" fill="none" stroke="{INK}" stroke-width="5" stroke-linecap="round"/>'
    return f'<path d="M172 202Q200 220 228 202" fill="none" stroke="{INK}" stroke-width="5.5" stroke-linecap="round"/>'


SPECKLES = ((182, 112, 4), (214, 104, 3), (236, 120, 3.5), (166, 128, 2.6), (258, 134, 2.6))


def head(uid, eye="open", mth="smile", belly=False):
    """The full-detail head. With `belly`, a pale chin patch for the mascot."""
    return (gills() + horns(uid)
            + f'<clipPath id="{uid}-h"><path d="{HEAD}"/></clipPath><path d="{HEAD}" fill="{BODY}"/>'
            + f'<g clip-path="url(#{uid}-h)">'
            + f'<path d="M300 80C330 140 318 214 250 256H330V80Z" fill="{SHADE}" opacity="0.55"/>'
            + f'<ellipse cx="200" cy="262" rx="150" ry="48" fill="{SHADE}"/>'
            + (f'<ellipse cx="200" cy="246" rx="62" ry="22" fill="{BELLY}" opacity="0.9"/>' if belly else "")
            + "".join(f'<circle cx="{x}" cy="{y}" r="{r}" fill="{SHADE}"/>' for x, y, r in SPECKLES)
            + "</g>" + eyes(eye) + mouth(mth))


def head_flat(uid):
    """Three-tone head without rings, fronds or speckles: reads at 16 px."""
    return (gills(detail=False) + horns(uid, detail=False) + f'<path d="{HEAD}" fill="{BODY}"/>'
            + f'<clipPath id="{uid}"><path d="{HEAD}"/></clipPath>'
            + f'<g clip-path="url(#{uid})"><ellipse cx="200" cy="262" rx="150" ry="48" fill="{SHADE}"/></g>'
            + eyes() + mouth())


def head_mono(uid, color):
    """One colour; the face is knocked out and a gap separates gills and horns from the head."""
    knock = (f'<circle cx="148" cy="168" r="13.5" fill="#000000"/><circle cx="252" cy="168" r="13.5" fill="#000000"/>'
             f'<path d="M172 202Q200 220 228 202" fill="none" stroke="#000000" stroke-width="6" stroke-linecap="round"/>')
    return (f'<mask id="{uid}-o" maskUnits="userSpaceOnUse" x="0" y="0" width="400" height="300">'
            f'<rect width="400" height="300" fill="#FFFFFF"/><path d="{HEAD}" fill="#000000" stroke="#000000" stroke-width="16"/></mask>'
            f'<mask id="{uid}-f" maskUnits="userSpaceOnUse" x="0" y="0" width="400" height="300">'
            f'<rect width="400" height="300" fill="#FFFFFF"/>{knock}</mask>'
            f'<g mask="url(#{uid}-o)">{gills(False, color)}{horns(uid, False, color)}</g>'
            f'<path d="{HEAD}" fill="{color}" mask="url(#{uid}-f)"/>')


# --- the mascot: head as body, small arms and feet ----------------------------

def hand(x, y, spread=(-130, -90, -50)):
    return (f'<circle cx="{x}" cy="{y}" r="11" fill="{ARM}"/>'
            + "".join(f'<circle cx="{x + math.cos(math.radians(t)) * 11:.1f}" cy="{y + math.sin(math.radians(t)) * 11:.1f}" r="5.4" fill="{ARM}"/>' for t in spread))


ARM_POSES = {
    # name: (spline points on the left side, hand centre, finger angles)
    "out": ([(104, 218), (80, 234), (68, 252)], (66, 258), (-130, -90, -50)),
    "wave": ([(104, 220), (70, 226), (44, 216)], (36, 212), (-150, -115, -80)),
    "up": ([(104, 220), (72, 222), (46, 208)], (40, 202), (-150, -115, -80)),
    "hold": ([(108, 222), (102, 246), (128, 258)], (136, 258), (-130, -90, -50)),
    "down": ([(106, 222), (98, 238), (96, 248)], (98, 254), (60, 90, 120)),
}
FRONT_POSES = {"hold"}


def arm(side, pose):
    """side: -1 is the viewer's right, 1 the viewer's left (mirrored)."""
    pts, (hx, hy), spread = ARM_POSES[pose]
    if side < 0:
        pts = mirror(pts)
        hx = 400 - hx
        spread = tuple(180 - t for t in spread)
    return tube(pts, 24, 19, ARM) + hand(hx, hy, spread)


def feet(hop=False):
    y = 246 if hop else 252
    out = ""
    for x in (164, 236):
        out += f'<ellipse cx="{x}" cy="{y + 8}" rx="24" ry="15" fill="{SHADE}"/>'
        out += "".join(f'<circle cx="{x + dx}" cy="{y + 19}" r="6.5" fill="{SHADE}"/>' for dx in (-14, -4, 6, 15))
    return out


def shadow(hop=False):
    return f'<ellipse cx="200" cy="284" rx="{96 if hop else 110}" ry="9" fill="#000000" opacity="0.08"/>'


def mascot(uid, arms=("out", "out"), eye="open", mth="smile", hop=False, back="", front="", ground=True):
    behind, before = "", ""
    for side, pose in zip((1, -1), arms):
        if pose in FRONT_POSES:
            before += arm(side, pose)
        else:
            behind += arm(side, pose)
    return ((shadow(hop) if ground else "") + back + feet(hop) + behind
            + head(uid, eye, mth, belly=True) + front + before)


# --- props --------------------------------------------------------------------

def laptop():
    return (f'<path d="M128 226H272L282 270H118Z" fill="{PROP}"/>'
            f'<rect x="108" y="268" width="184" height="12" rx="6" fill="{PROP_LIGHT}"/>'
            f'<circle cx="200" cy="248" r="7" fill="{BODY}"/>')


def unplugged():
    return (f'<path d="M60 262C40 282 70 300 110 292S170 300 186 290" fill="none" stroke="{PROP_LIGHT}" stroke-width="7" stroke-linecap="round"/>'
            '<rect x="44" y="236" width="26" height="22" rx="5" fill="#5A5E69"/>'
            '<rect x="49" y="226" width="5" height="12" rx="2" fill="#9AA0AA"/><rect x="60" y="226" width="5" height="12" rx="2" fill="#9AA0AA"/>'
            '<path d="M186 290l8-6M186 290l9 3M186 290l3 9" stroke="#E8B04A" stroke-width="3.5" stroke-linecap="round"/>')


def question():
    return (f'<path d="M300 66Q300 46 318 46Q336 46 336 62Q336 74 322 80Q318 82 318 90" fill="none" stroke="{GILL}" stroke-width="8" stroke-linecap="round"/>'
            f'<circle cx="318" cy="104" r="5.5" fill="{GILL}"/>')


def confetti():
    bits = [(70, 70, FROND, 20), (330, 60, HORN, -30), (30, 150, HORN, 40), (372, 140, FROND, 10),
            (100, 30, GILL, -15), (300, 24, GILL, 30), (24, 240, FROND, -40), (376, 236, HORN, 60)]
    return "".join(f'<rect x="{x - 6}" y="{y - 3}" width="12" height="6" rx="3" fill="{c}" transform="rotate({r} {x} {y})"/>' for x, y, c, r in bits)


def wave_lines():
    return f'<path d="M378 192Q384 208 378 224M390 186Q398 208 390 230" fill="none" stroke="{FROND}" stroke-width="4" stroke-linecap="round"/>'


def magnifier():
    """Held in the right hand of the "hold" arm pose (hand at 264, 258)."""
    return (f'<path d="M282 238L262 260" stroke="{PROP}" stroke-width="10" stroke-linecap="round"/>'
            f'<circle cx="300" cy="218" r="28" fill="#FFFFFF" fill-opacity="0.35" stroke="{PROP_LIGHT}" stroke-width="8"/>'
            f'<path d="M286 208Q292 198 304 196" fill="none" stroke="#FFFFFF" stroke-width="4" stroke-linecap="round"/>')


def hourglass():
    return (f'<rect x="300" y="196" width="44" height="8" rx="4" fill="{PROP_LIGHT}"/><rect x="300" y="276" width="44" height="8" rx="4" fill="{PROP_LIGHT}"/>'
            f'<path d="M306 204H338C338 226 326 232 322 240C326 248 338 254 338 276H306C306 254 318 248 322 240C318 232 306 226 306 204Z" fill="#FFFFFF" fill-opacity="0.6" stroke="{PROP_LIGHT}" stroke-width="4"/>'
            f'<path d="M312 212H332C330 222 324 226 322 232C320 226 314 222 312 212Z" fill="{HORN}"/>'
            f'<path d="M310 274H334C334 262 326 258 322 256C318 258 310 262 310 274Z" fill="{HORN}"/>')


def sleep_marks():
    return (f'<path d="M318 70H338L318 92H338" fill="none" stroke="{GILL}" stroke-width="6" stroke-linecap="round" stroke-linejoin="round"/>'
            f'<path d="M346 38H360L346 54H360" fill="none" stroke="{GILL}" stroke-width="5" stroke-linecap="round" stroke-linejoin="round" opacity="0.7"/>')


# name: (title, where it is used, mascot keyword arguments)
POSES = {
    "default": ("Default", "Docs, stickers, about pages",
                dict()),
    "wave": ("Wave", "Landing page, welcome messages",
             dict(arms=("out", "wave"), front=wave_lines())),
    "coding": ("Coding", "Guide and tutorials",
               dict(arms=("hold", "hold"), eye="focus", mth="flat", front=laptop())),
    "lost-connection": ("Lost connection", "404 and error pages",
                        dict(eye="wide", mth="o", back=unplugged(), front=question())),
    "reconnected": ("Reconnected", "Release notes, success states",
                    dict(arms=("up", "up"), eye="happy", mth="open", hop=True, back=confetti())),
    "debugging": ("Debugging", "Troubleshooting and FAQ",
                  dict(arms=("out", "hold"), eye="side", mth="small", front=magnifier())),
    "rate-limited": ("Rate limited", "Rate-limit and retry docs",
                     dict(arms=("down", "down"), eye="open", mth="flat", back=hourglass())),
    "sleeping": ("Sleeping", "Shutdown, idle, maintenance",
                 dict(arms=("down", "down"), eye="closed", mth="small", front=sleep_marks())),
}
