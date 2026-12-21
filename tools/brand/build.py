"""Regenerate every file in assets/brand from axolotl.py.

Usage (from the repository root):

    python -I tools/brand/build.py --font path/to/Geist-SemiBold.ttf [--png]

--font   Geist SemiBold (.ttf) from https://github.com/vercel/geist-font
         (fonts/Geist/ttf/Geist-SemiBold.ttf, SIL Open Font License). Used to
         turn the wordmark and the social card text into outlines.
--png    Also write the PNG copies. Needs Microsoft Edge or Google Chrome;
         set RDA_BRAND_BROWSER to the browser executable if it is not found.
"""
import argparse
import base64
import html
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import axolotl as ax  # noqa: E402
import glyphs  # noqa: E402

OUT = os.path.normpath(os.path.join(HERE, "..", "..", "assets", "brand"))
NS = 'xmlns="http://www.w3.org/2000/svg"'
HEAD_BOX = (12, 30, 376, 236)      # x, y, w, h of the head with gills and horns
MASCOT_BOX = (-10, 10, 420, 294)   # the mascot with its ground shadow and props
LOCKUP_BOX = (12, 30, 376, 260)    # the mascot without ground, for lockups


def tidy(svg):
    svg = re.sub(r"(\d+\.\d)\d+", r"\1", svg)
    return re.sub(r"(\d+)\.0(?!\d)", r"\1", svg)


def write(name, svg):
    with open(os.path.join(OUT, name), "w", newline="\n", encoding="utf-8") as f:
        f.write(tidy(svg) + "\n")


def svg(box, body, label="rda", width=None, height=None):
    x, y, w, h = box
    return (f'<svg {NS} viewBox="{x} {y} {w} {h}" width="{width or w}" height="{height or h}" '
            f'role="img" aria-label="{html.escape(label)}">{body}</svg>')


def square(body, background, radius=0, scale=1.12):
    bg = f'<rect width="512" height="512" rx="{radius}" fill="{background}"/>' if background else ""
    return svg((0, 0, 512, 512), bg + f'<g transform="translate(256 262) scale({scale}) translate(-200 -150)">{body}</g>')


def round_badge(body, background):
    """The mascot fitted inside a circle: every gill tip and foot stays within
    the circle, so the image survives a round crop (avatars, README badge)."""
    return svg((0, 0, 512, 512), f'<circle cx="256" cy="256" r="256" fill="{background}"/>'
               f'<g transform="translate(256 262) scale(1.22) translate(-200 -165)">{body}</g>')


def placed(box, body, x, y, height):
    bx, by, bw, bh = box
    s = height / bh
    return f'<g transform="translate({x:.1f} {y:.1f}) scale({s:.4f}) translate({-bx} {-by})">{body}</g>', bw * s


def lockup(font, uid, fg):
    h = 140
    mark, mw = placed(LOCKUP_BOX, ax.mascot(uid, ground=False), 0, 0, h)
    text, end = glyphs.text_path(font, "rda", 104, mw + 12, 104, -0.05)
    return svg((0, 0, round(end + 6), h), mark + f'<path d="{text}" fill="{fg}"/>')


TAGLINE = ("An easy, reliable", "Discord library for Rust.")


def social_card(font):
    w, h = 1280, 640
    cx, cy, r = 940, 320, 260
    # The mascot (without its ground shadow) is centred on the disc the same
    # way round_badge centres it: (200, 165) is the middle of its extent.
    scale = (r - 22) / 195
    body = (f'<rect width="{w}" height="{h}" fill="{ax.INK}"/><circle cx="{cx}" cy="{cy}" r="{r}" fill="#23242A"/>'
            f'<g transform="translate({cx} {cy + 6}) scale({scale:.4f}) translate(-200 -165)">'
            f'{ax.mascot("card", ground=False, **ax.POSES["default"][2])}</g>')
    lines = [("rda", 150, 268, ax.LIGHT, -0.05)]
    lines += [(t, 46, 352 + 58 * i, ax.LIGHT, -0.015) for i, t in enumerate(TAGLINE)]
    lines += [("rda.rs", 26, 482, "#9A9A94", 0.0)]
    for text, size, y, color, tracking in lines:
        d, _ = glyphs.text_path(font, text, size, 96, y, tracking)
        body += f'<path d="{d}" fill="{color}"/>'
    return svg((0, 0, w, h), body, label="rda: " + " ".join(TAGLINE))


def build_svgs(font):
    os.makedirs(os.path.join(OUT, "poses", "round"), exist_ok=True)
    write("mark.svg", svg(HEAD_BOX, ax.head("m")))
    write("mark-flat.svg", svg(HEAD_BOX, ax.head_flat("f")))
    write("mark-mono-dark.svg", svg(HEAD_BOX, ax.head_mono("d", ax.INK)))
    write("mark-mono-light.svg", svg(HEAD_BOX, ax.head_mono("l", ax.LIGHT)))
    write("avatar-dark.svg", round_badge(ax.mascot("ad", ground=False), ax.INK))
    write("avatar-light.svg", round_badge(ax.mascot("al", ground=False), "#F4E9DF"))
    for name, (_, _, kwargs) in ax.POSES.items():
        write(f"poses/round/{name}.svg", round_badge(ax.mascot(f"r{name}", ground=False, **kwargs), ax.INK))
    write("icon.svg", square(ax.head_flat("ic"), ax.INK, 112, 1.18))
    write("favicon.svg", square(ax.head_flat("fv"), ax.INK, 112, 1.25))
    write("mascot.svg", svg(MASCOT_BOX, ax.mascot("ms"), "The rda axolotl"))
    for name, (title, _, kwargs) in ax.POSES.items():
        write(f"poses/{name}.svg", svg(MASCOT_BOX, ax.mascot(name, **kwargs), f"The rda axolotl: {title.lower()}"))
    write("lockup-light.svg", lockup(font, "ll", ax.INK))
    write("lockup-dark.svg", lockup(font, "ld", ax.LIGHT))
    d, end = glyphs.text_path(font, "rda", 150, 2, 118, -0.05)
    for name, color in (("wordmark-dark.svg", ax.INK), ("wordmark-light.svg", ax.LIGHT)):
        write(name, svg((0, 0, round(end + 4), 150), f'<path d="{d}" fill="{color}"/>'))
    write("social-card.svg", social_card(font))


def find_browser():
    env = os.environ.get("RDA_BRAND_BROWSER")
    candidates = [env] if env else []
    candidates += [r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
                   r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
                   r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                   shutil.which("google-chrome") or "", shutil.which("chromium") or "",
                   shutil.which("microsoft-edge") or ""]
    return next((c for c in candidates if c and os.path.exists(c)), None)


PNGS = ([("favicon.svg", s, s, f"favicon-{s}.png") for s in (16, 32, 48, 180, 192, 512)]
        + [("avatar-dark.svg", 512, 512, "avatar-dark.png"), ("avatar-light.svg", 512, 512, "avatar-light.png"),
           ("mark.svg", 752, 472, "mark.png"), ("mark-flat.svg", 752, 472, "mark-flat.png"),
           ("mascot.svg", 840, 588, "mascot.png"), ("social-card.svg", 1280, 640, "social-card.png")]
        + [(f"poses/{n}.svg", 840, 588, f"poses/{n}.png") for n in ax.POSES]
        + [(f"poses/round/{n}.svg", 512, 512, f"poses/round/{n}.png") for n in ax.POSES])


def build_pngs():
    """Rasterise in a headless browser: each SVG is drawn to a canvas and read back as PNG."""
    browser = find_browser()
    if not browser:
        sys.exit("No Edge or Chrome found; set RDA_BRAND_BROWSER or run without --png.")
    sources = {}
    for src, *_ in PNGS:
        with open(os.path.join(OUT, src), "rb") as f:
            sources[src] = "data:image/svg+xml;base64," + base64.b64encode(f.read()).decode()
    page = ("<!doctype html><pre id=o></pre><script>const S=" + json.dumps(sources) + ",J=" + json.dumps(PNGS)
            + ";(async()=>{const r={};for(const[f,w,h,n]of J){const i=new Image();i.src=S[f];await i.decode();"
            "const c=document.createElement('canvas');c.width=w;c.height=h;const x=c.getContext('2d');"
            "x.imageSmoothingQuality='high';x.drawImage(i,0,0,w,h);r[n]=c.toDataURL('image/png')}"
            "document.getElementById('o').textContent='<<'+JSON.stringify(r)+'>>'})()</script>")
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "raster.html")
        with open(path, "w", encoding="utf-8") as f:
            f.write(page)
        dom = subprocess.run([browser, "--headless=new", "--disable-gpu", "--virtual-time-budget=20000",
                              "--dump-dom", "file:///" + path.replace("\\", "/")],
                             capture_output=True, text=True, encoding="utf-8", timeout=120).stdout
    found = re.search(r'<pre id="o">&lt;&lt;(.*?)&gt;&gt;</pre>', dom, re.S)
    if not found:
        sys.exit("The browser did not return the rendered images.")
    os.makedirs(os.path.join(OUT, "png", "poses", "round"), exist_ok=True)
    for name, url in json.loads(html.unescape(found.group(1))).items():
        with open(os.path.join(OUT, "png", name), "wb") as f:
            f.write(base64.b64decode(url.split(",", 1)[1]))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--font", required=True, help="path to Geist-SemiBold.ttf")
    p.add_argument("--png", action="store_true", help="also write PNG copies")
    args = p.parse_args()
    build_svgs(glyphs.Font(args.font))
    if args.png:
        build_pngs()
    print(f"wrote {OUT}")


if __name__ == "__main__":
    main()
