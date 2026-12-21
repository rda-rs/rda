"""Build the rda.rs website into site/build/dist.

Usage (from the repository root):

    python -I site/build.py [--mdbook path/to/mdbook]

The site has three parts:

- the landing page and 404 page from site/landing/;
- the guide, built with mdBook from docs/guide/ (copied, with links to
  repository files turned into GitHub links and SUMMARY.md generated from the
  chapter list in docs/guide/README.md);
- the brand files from assets/brand/ and the fonts from site/fonts/.

It also writes the files the hosts need: CNAME and api/index.html (a
redirect page to docs.rs) for GitHub Pages, and _redirects and _headers for
Cloudflare Pages, which GitHub Pages simply serves as ignored files.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys

SITE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SITE)
GUIDE = os.path.join(ROOT, "docs", "guide")
BUILD = os.path.join(SITE, "build")
SRC = os.path.join(BUILD, "guide-src")
DIST = os.path.join(BUILD, "dist")
REPO = "https://github.com/rda-rs/rda"

REDIRECTS = """\
/api        https://docs.rs/rda  302
/api/*      https://docs.rs/rda  302
"""

API_PAGE = """\
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>rda API reference</title>
<meta http-equiv="refresh" content="0; url=https://docs.rs/rda">
<link rel="canonical" href="https://docs.rs/rda">
</head>
<body><p>The API reference is on <a href="https://docs.rs/rda">docs.rs</a>.</p></body>
</html>
"""

HEADERS = """\
/*
  X-Content-Type-Options: nosniff
  Referrer-Policy: strict-origin-when-cross-origin
  X-Frame-Options: DENY
  Permissions-Policy: camera=(), microphone=(), geolocation=()

/fonts/*
  Cache-Control: public, max-age=31536000, immutable
"""


def repo_link(target):
    """Turn a link to a repository file (relative to docs/guide) into a GitHub URL."""
    path, _, anchor = target.partition("#")
    full = os.path.normpath(os.path.join(GUIDE, path))
    rel = os.path.relpath(full, ROOT).replace(os.sep, "/")
    kind = "tree" if os.path.isdir(full) else "blob"
    return f"{REPO}/{kind}/main/{rel}" + (f"#{anchor}" if anchor else "")


def rewrite_links(text):
    def fix(match):
        label, target = match.group(1), match.group(2)
        if target.startswith("../"):
            return f"[{label}]({repo_link(target)})"
        return match.group(0)
    return re.sub(r"\[([^\]]*)\]\((\.\./[^)\s]+)\)", fix, text)


def summary(readme):
    """SUMMARY.md from the numbered chapter list and the Reference list in README.md."""
    chapters = re.findall(r"^\s*\d+\.\s+\[([^\]]+)\]\(([^)]+\.md)\)", readme, re.M)
    ref_block = readme.split("Reference:", 1)[1].split("\n## ", 1)[0] if "Reference:" in readme else ""
    reference = re.findall(r"^-\s+\[([^\]]+)\]\(([^)]+\.md)\)", ref_block, re.M)
    lines = ["# Summary", "", "[Introduction](README.md)", "", "# Chapters", ""]
    lines += [f"- [{t}]({f})" for t, f in chapters]
    lines += ["", "# Reference", ""]
    lines += [f"- [{t}]({f})" for t, f in reference]
    listed = {f for _, f in chapters + reference}
    return "\n".join(lines) + "\n", listed


def build_guide(mdbook):
    theme = os.path.join(BUILD, "theme")
    os.makedirs(theme)
    shutil.copy2(os.path.join(ROOT, "assets", "brand", "favicon.svg"), theme)
    shutil.copy2(os.path.join(ROOT, "assets", "brand", "png", "favicon-32.png"), os.path.join(theme, "favicon.png"))
    shutil.copytree(GUIDE, SRC)
    for name in os.listdir(SRC):
        if name.endswith(".md"):
            p = os.path.join(SRC, name)
            with open(p, encoding="utf-8") as f:
                text = f.read()
            with open(p, "w", encoding="utf-8", newline="\n") as f:
                f.write(rewrite_links(text))
    with open(os.path.join(SRC, "README.md"), encoding="utf-8") as f:
        text, listed = summary(f.read())
    pages = {n for n in os.listdir(SRC) if n.endswith(".md")} - {"README.md", "SUMMARY.md"}
    missing = sorted(pages - listed)
    if missing:
        sys.exit(f"docs/guide pages not listed in docs/guide/README.md: {', '.join(missing)}")
    with open(os.path.join(SRC, "SUMMARY.md"), "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    subprocess.run([mdbook, "build", SITE], check=True)


def copy_static():
    for name in os.listdir(os.path.join(SITE, "landing")):
        shutil.copy2(os.path.join(SITE, "landing", name), DIST)
    shutil.copytree(os.path.join(SITE, "fonts"), os.path.join(DIST, "fonts"))
    shutil.copytree(os.path.join(ROOT, "assets", "brand"), os.path.join(DIST, "brand"),
                    ignore=shutil.ignore_patterns("README.md", "LICENSE"))
    with open(os.path.join(DIST, "_redirects"), "w", newline="\n") as f:
        f.write(REDIRECTS)
    with open(os.path.join(DIST, "_headers"), "w", newline="\n") as f:
        f.write(HEADERS)
    with open(os.path.join(DIST, "CNAME"), "w", newline="\n") as f:
        f.write("rda.rs\n")
    os.makedirs(os.path.join(DIST, "api"))
    with open(os.path.join(DIST, "api", "index.html"), "w", newline="\n") as f:
        f.write(API_PAGE)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--mdbook", default=shutil.which("mdbook") or "mdbook", help="mdbook executable")
    args = p.parse_args()
    shutil.rmtree(BUILD, ignore_errors=True)
    os.makedirs(DIST)
    build_guide(args.mdbook)
    copy_static()
    print(f"site written to {DIST}")


if __name__ == "__main__":
    main()
