"""Build the rda.rs website into site/build/dist.

Usage (from the repository root):

    python -I site/build.py [--mdbook PATH] [--api-dir PATH] [--worktree-only]

The site is generated from the repository; nothing in it is kept by hand.

    /                     landing page (site/landing/)
    /guide/, /e/<code>    the latest release (before the first release: main)
    /v/X.Y/guide/         every release line X.Y: its maintenance branch
    /v/X.Y/e/<code>         release/X.Y if there is one, else its newest tag
    /dev/guide/, /dev/e/  main (the working tree)
    /dev/api/             rustdoc of main, when --api-dir is given
    /api                  docs.rs after the first release, /dev/api/ before
    /changelog            CHANGELOG.md of the latest release
    /versions.json        the lines, read by the version menu and banners

A line whose version (from Cargo.toml) has no vX.Y.* tag yet is built from
main and marked unreleased. Each guide is built with mdBook from docs/guide
at its source: links to repository files become GitHub links at that
source, the menu comes from docs/guide/guide.toml (which also says where
moved pages went, so old addresses keep working), and the error index and its sidebar entries come from the pages in
docs/guide/errors. /e/<code> is a redirect page to the guide's page for the
code.

Every page that is not the latest release's gets `noindex` and a canonical
link to the latest page; sitemap.xml lists the latest release. Internal
links of the result are checked: a broken one fails the build, except on
release lines older than the latest, whose sources no longer change (they
are reported). The build prints the site's size and warns above 800 MB
(GitHub Pages allows 1 GB).

--worktree-only skips tags and branches: a quick local build of main.
"""
import argparse
import html.parser
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.parse

SITE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SITE)
GUIDE = os.path.join(ROOT, "docs", "guide")
BUILD = os.path.join(SITE, "build")
DIST = os.path.join(BUILD, "dist")
REPO = "https://github.com/rda-rs/rda"
HOST = "https://rda.rs"
SIZE_WARNING = 800 * 1024 * 1024

HEADERS = """\
/*
  X-Content-Type-Options: nosniff
  Referrer-Policy: strict-origin-when-cross-origin
  X-Frame-Options: DENY
  Permissions-Policy: camera=(), microphone=(), geolocation=()

/fonts/*
  Cache-Control: public, max-age=31536000, immutable
"""

REDIRECT_PAGE = """\
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{title}</title>
<meta name="robots" content="noindex">
<meta http-equiv="refresh" content="0; url={target}">
<link rel="canonical" href="{canonical}">
</head>
<body><p><a href="{target}">{title}</a></p></body>
</html>
"""

MOVED_PAGE = """\
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>This page moved</title>
<meta name="robots" content="noindex">
<link rel="canonical" href="{canonical}">
<script>
var moved = {anchors};
var section = decodeURIComponent(location.hash.slice(1));
location.replace(Object.hasOwn(moved, section) ? moved[section] : "{target}");
</script>
<noscript><meta http-equiv="refresh" content="5; url={target}"></noscript>
</head>
<body>
<p>This page moved: <a href="{target}">go to its new place</a>.</p>
<ul>
{links}</ul>
</body>
</html>
"""

ERROR_GROUPS = ["Errors in handlers", "Errors that stop the bot or a shard"]


# ---------------------------------------------------------------- sources


def git(*args, binary=False):
    """Runs git in the repository and returns its output."""
    result = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, check=True)
    return result.stdout if binary else result.stdout.decode("utf-8")


def ref_exists(ref):
    return subprocess.run(["git", "rev-parse", "--verify", "--quiet", ref], cwd=ROOT,
                          capture_output=True).returncode == 0


def workspace_line():
    """The release line (major, minor) of the workspace version in Cargo.toml."""
    with open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8") as f:
        text = f.read()
    package = text.split("[workspace.package]", 1)[1]
    major, minor = re.search(r'^version\s*=\s*"(\d+)\.(\d+)\.\d+', package, re.M).groups()
    return int(major), int(minor)


class Line:
    """A release line and where its documentation comes from."""

    def __init__(self, line, ref, patch=None):
        self.line = line          # (major, minor)
        self.ref = ref            # a git ref, or None for the working tree
        self.patch = patch        # of the newest vX.Y.* tag, or None without one

    @property
    def name(self):
        return f"{self.line[0]}.{self.line[1]}"

    @property
    def released(self):
        return self.patch is not None

    @property
    def version(self):
        """The newest release of the line, such as 0.1.2, or None before the first."""
        return f"{self.name}.{self.patch}" if self.released else None

    @property
    def link_ref(self):
        """The ref GitHub links to repository files at."""
        if self.ref is None:
            return "main"
        return self.ref.removeprefix("refs/remotes/origin/").removeprefix("refs/heads/")


def plan(worktree_only):
    """The lines to build (oldest first), the latest released line or None, and main's line."""
    main_line = workspace_line()
    newest = {}
    if not worktree_only:
        for tag in git("tag", "--list", "v*").split():
            match = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", tag)
            if match:
                major, minor, patch = map(int, match.groups())
                if (major, minor) not in newest or patch > newest[(major, minor)][0]:
                    newest[(major, minor)] = (patch, tag)
    lines = {}
    for line, (patch, tag) in newest.items():
        ref = tag
        for branch in (f"refs/remotes/origin/release/{line[0]}.{line[1]}",
                       f"refs/heads/release/{line[0]}.{line[1]}"):
            if ref_exists(branch):
                ref = branch
                break
        lines[line] = Line(line, ref, patch)
    if main_line not in lines:
        lines[main_line] = Line(main_line, None)
    released = [line for line in lines.values() if line.released]
    latest = max(released, key=lambda line: line.line) if released else None
    return [lines[key] for key in sorted(lines)], latest, lines[main_line]


def export(ref, dest):
    """docs/guide and CHANGELOG.md of `ref` (None: the working tree) into `dest`."""
    os.makedirs(dest)
    if ref is None:
        shutil.copytree(GUIDE, os.path.join(dest, "docs", "guide"))
        shutil.copy2(os.path.join(ROOT, "CHANGELOG.md"), dest)
        return
    archive = git("archive", "--format=tar", ref, "docs/guide", "CHANGELOG.md", binary=True)
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        tar.extractall(dest, filter="data")


# ---------------------------------------------------------------- one guide


def rewrite_links(text, page_dir, guide_dir, link_ref):
    """Links from a page in `page_dir` to repository files outside `guide_dir`
    become GitHub links at `link_ref`."""
    repo_root = os.path.dirname(os.path.dirname(guide_dir))

    def fix(match):
        label, target = match.group(1), match.group(2)
        path, _, anchor = target.partition("#")
        full = os.path.normpath(os.path.join(page_dir, path))
        if os.path.commonpath([full, guide_dir]) == guide_dir:
            return match.group(0)
        rel = os.path.relpath(full, repo_root).replace(os.sep, "/")
        kind = "blob" if os.path.splitext(rel)[1] else "tree"
        return f"[{label}]({REPO}/{kind}/{link_ref}/{rel}" + (f"#{anchor}" if anchor else "") + ")"

    return re.sub(r"\[([^\]]*)\]\((\.\./[^)\s]+)\)", fix, text)


def error_pages(errors_dir):
    """The error pages of a folder: (group, code, title), sorted by group and title.

    The group comes from the page's `Code:` line: errors of `ErrorKind` happen in
    handlers, errors of `FatalReason` and a page that says so stop the bot or a shard.
    """
    found = []
    if not os.path.isdir(errors_dir):
        return found
    for name in sorted(os.listdir(errors_dir)):
        if not name.endswith(".md") or name.startswith("_") or name == "README.md":
            continue
        with open(os.path.join(errors_dir, name), encoding="utf-8") as f:
            text = f.read()
        title = text.split("\n", 1)[0].removeprefix("# ").strip()
        code_line = next((l for l in text.splitlines() if l.startswith("Code: ")), "")
        stops = "`FatalReason::" in code_line or "the bot does not start" in code_line
        group = 1 if stops else 0
        found.append((group, name[:-3], title))
    return sorted(found, key=lambda page: (page[0], page[2].lower()))


def error_index(readme, pages):
    """errors/README.md for the site: its introduction, then the pages by group."""
    intro = readme.split("\nThe site lists", 1)[0].rstrip()
    lines = [intro, ""]
    for number, heading in enumerate(ERROR_GROUPS):
        lines += [f"## {heading}", ""]
        lines += [f"- [{title}]({code}.md) (`{code}`)" for group, code, title in pages if group == number]
        lines.append("")
    return "\n".join(lines)


def page_title(src, page):
    """The title of a page: its first line."""
    with open(os.path.join(src, page), encoding="utf-8") as f:
        return f.readline().removeprefix("# ").strip()


def menu(guide, src, pages, changelog):
    """SUMMARY.md from guide.toml, the menu of the guide.

    A part is a heading; its groups fold. The error index gets every error
    page nested under it, and the changelog closes the last part.
    """
    listed = set()

    def entry(page, indent=""):
        page = re.sub(r"(^|/)README\.md$", r"\1index.md", page)
        listed.add(page)
        found = [f"{indent}- [{page_title(src, page)}]({page})"]
        if page == "errors/index.md":
            found += [f"{indent}  - [{title}](errors/{code}.md)" for _, code, title in pages]
        return found

    lines = ["# Summary", "", "[Introduction](index.md)", ""]
    for part in guide["part"]:
        lines += [f"# {part['title']}", ""]
        for page in part.get("pages", []):
            lines += entry(page)
        for group in part.get("group", []):
            lines.append(f"- [{group['title']}]()")
            for page in group["pages"]:
                lines += entry(page, "  ")
        lines.append("")
    if changelog:
        lines[-1:] = ["- [Changelog](changelog.md)", ""]
    return "\n".join(lines), listed


def moved_target(target):
    """The address of a page (and section) of guide.toml's `moved` table."""
    page, hash_, anchor = target.partition("#")
    return page.removesuffix(".md") + ".html" + hash_ + anchor


def write_moves(moved, out):
    """Keeps old addresses of the guide working.

    A page that is gone becomes a page that sends the reader on, by the
    section in the address if there is one. For sections that left a page
    that still exists, moved.json tells rda.js where they went.
    """
    sections = {}
    for page, entry in moved.items():
        name = page.removesuffix(".md") + ".html"
        anchors = {a: moved_target(t) for a, t in entry.get("anchors", {}).items()}
        if "to" not in entry:
            sections[name] = anchors
            continue
        target = moved_target(entry["to"])
        links = "".join(f'<li><a href="{t}">{a}</a></li>\n' for a, t in anchors.items())
        write(os.path.join(out, name), MOVED_PAGE.format(
            target=target, canonical=f"{HOST}/guide/{target}", links=links,
            anchors=json.dumps(anchors)))
    write(os.path.join(out, "moved.json"), json.dumps(sections, indent=1) + "\n")


def summary(readme, pages, changelog):
    """SUMMARY.md of a release without guide.toml, from the chapter list and
    the Reference list of README.md (index.md by then).

    The error index (errors/index.md) gets every error page nested under it,
    and the changelog closes the Reference part.
    """
    chapters = re.findall(r"^\s*\d+\.\s+\[([^\]]+)\]\(([^)]+\.md)\)", readme, re.M)
    ref_block = readme.split("Reference:", 1)[1].split("\n## ", 1)[0] if "Reference:" in readme else ""
    reference = re.findall(r"^-\s+\[([^\]]+)\]\(([^)]+\.md)\)", ref_block, re.M)
    lines = ["# Summary", "", "[Introduction](index.md)", "", "# Chapters", ""]
    lines += [f"- [{t}]({f})" for t, f in chapters]
    lines += ["", "# Reference", ""]
    for t, f in reference:
        lines.append(f"- [{t}]({f})")
        if f == "errors/index.md":
            lines += [f"  - [{title}](errors/{code}.md)" for _, code, title in pages]
    if changelog:
        lines.append("- [Changelog](changelog.md)")
    listed = {f for _, f in chapters + reference}
    return "\n".join(lines) + "\n", listed


def book_toml(site_url, link_ref):
    """site/book.toml for a book built in a scratch folder, served at `site_url`,
    whose "edit this page" links point at `link_ref`."""
    with open(os.path.join(SITE, "book.toml"), encoding="utf-8") as f:
        text = f.read()
    settings = {"src": '"src"', "build-dir": '"out"', "theme": '"theme"', "site-url": f'"{site_url}"'}
    for key, value in settings.items():
        text, count = re.subn(rf"^{re.escape(key)}\s*=.*$", f"{key} = {value}", text, flags=re.M)
        if count != 1:
            sys.exit(f"site/book.toml: expected exactly one `{key}` setting")
    text, count = re.subn(r"/edit/main/", f"/edit/{link_ref}/", text)
    if count != 1:
        sys.exit("site/book.toml: expected one edit-url-template on main")
    return text


def prepare_source(guide, src, link_ref):
    """Copies a docs/guide folder to `src` and prepares it for mdBook.

    mdBook writes a folder's README.md as index.html but leaves links to it
    as README.html, so every README.md becomes index.md and links follow.

    Returns the error pages, as error_pages() gives them.
    """
    shutil.copytree(guide, src)
    for folder, _, names in os.walk(src):
        page_dir = os.path.normpath(os.path.join(guide, os.path.relpath(folder, src)))
        for name in names:
            if name.endswith(".md"):
                path = os.path.join(folder, name)
                with open(path, encoding="utf-8") as f:
                    text = f.read()
                text = rewrite_links(text, page_dir, guide, link_ref)
                text = re.sub(r"\]\(((?:[^)\s#:]*/)?)README\.md", r"](\1index.md", text)
                with open(path, "w", encoding="utf-8", newline="\n") as f:
                    f.write(text)
    errors = os.path.join(src, "errors")
    pages = error_pages(errors)
    index = os.path.join(errors, "README.md")
    if os.path.isfile(index):
        with open(index, encoding="utf-8") as f:
            readme = f.read()
        with open(index, "w", encoding="utf-8", newline="\n") as f:
            f.write(error_index(readme, pages))
    template = os.path.join(errors, "_template.md")
    if os.path.exists(template):
        os.remove(template)
    for folder, _, names in os.walk(src):
        if "README.md" in names:
            os.replace(os.path.join(folder, "README.md"), os.path.join(folder, "index.md"))
    return pages


def fix_edit_links(out):
    """mdBook builds from a scratch folder, so its "edit this page" links name
    that folder's `src/` and the index.md files that are README.md in the
    repository."""
    for folder, _, names in os.walk(out):
        for name in names:
            if not name.endswith(".html"):
                continue
            path = os.path.join(folder, name)
            with open(path, encoding="utf-8") as f:
                text = f.read()
            fixed = re.sub(r"(/edit/[^\"\s]*?/docs/guide/)src/([^\"\s]*)",
                           lambda m: m[1] + re.sub(r"(^|/)index\.md$", r"\1README.md", m[2]), text)
            fixed = fixed.replace("/docs/guide/changelog.md", "/CHANGELOG.md")
            if fixed != text:
                with open(path, "w", encoding="utf-8", newline="\n") as f:
                    f.write(fixed)


def build_guide(mdbook, source, out, site_url, link_ref):
    """Builds docs/guide of the exported `source` folder into `out`; returns its error codes."""
    guide = os.path.join(source, "docs", "guide")
    with tempfile.TemporaryDirectory(dir=BUILD) as work:
        src = os.path.join(work, "src")
        pages = prepare_source(guide, src, link_ref)
        changelog = os.path.join(source, "CHANGELOG.md")
        if os.path.isfile(changelog):
            shutil.copy2(changelog, os.path.join(src, "changelog.md"))
        has_changelog = os.path.isfile(changelog)
        config = os.path.join(src, "guide.toml")
        moved = {}
        if os.path.isfile(config):
            with open(config, "rb") as f:
                settings = tomllib.load(f)
            os.remove(config)
            moved = settings.get("moved", {})
            text, listed = menu(settings, src, pages, has_changelog)
        else:
            with open(os.path.join(src, "index.md"), encoding="utf-8") as f:
                text, listed = summary(f.read(), pages, has_changelog)
        top = {n for n in os.listdir(src) if n.endswith(".md")} - {"index.md", "SUMMARY.md", "changelog.md"}
        missing = sorted(top - listed)
        if missing:
            sys.exit(f"docs/guide pages not in the menu (docs/guide/guide.toml): {', '.join(missing)}")
        with open(os.path.join(src, "SUMMARY.md"), "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        theme = os.path.join(work, "theme")
        shutil.copytree(os.path.join(SITE, "theme"), theme)
        shutil.copy2(os.path.join(ROOT, "assets", "brand", "favicon.svg"), theme)
        shutil.copy2(os.path.join(ROOT, "assets", "brand", "png", "favicon-32.png"),
                     os.path.join(theme, "favicon.png"))
        with open(os.path.join(work, "book.toml"), "w", encoding="utf-8", newline="\n") as f:
            f.write(book_toml(site_url, link_ref))
        subprocess.run([mdbook, "build", work], check=True)
        shutil.copytree(os.path.join(work, "out"), out)
        fix_edit_links(out)
        write_moves(moved, out)
    return [code for _, code, _ in pages]


# ---------------------------------------------------------------- site


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


def redirect(path, target, title, canonical):
    write(path, REDIRECT_PAGE.format(target=target, title=title, canonical=canonical))


def error_redirects(prefix, codes):
    """/<prefix>e/<code> to the guide's page for the code, /<prefix>e/ to the index.

    Nothing for a guide without error pages (releases before they existed).
    """
    if not codes:
        return
    redirect(os.path.join(DIST, prefix, "e", "index.html"), f"/{prefix}guide/errors/",
             "Error index", f"{HOST}/guide/errors/")
    for code in codes:
        redirect(os.path.join(DIST, prefix, "e", code, "index.html"),
                 f"/{prefix}guide/errors/{code}.html", f"Error code {code}",
                 f"{HOST}/guide/errors/{code}.html")


def mark_copy(folder):
    """Gives every page of a guide that is not the latest release's `noindex`
    and a canonical link to the same page of the latest release."""
    for current, _, names in os.walk(folder):
        for name in names:
            if not name.endswith(".html"):
                continue
            path = os.path.join(current, name)
            rel = os.path.relpath(path, folder).replace(os.sep, "/")
            with open(path, encoding="utf-8") as f:
                text = f.read()
            if "<head>" not in text:
                continue
            head = ('<head>\n<meta name="robots" content="noindex">\n'
                    f'<link rel="canonical" href="{HOST}/guide/{rel}">')
            with open(path, "w", encoding="utf-8", newline="\n") as f:
                f.write(text.replace("<head>", head, 1))


def copy_static(latest, api_built):
    for name in os.listdir(os.path.join(SITE, "landing")):
        shutil.copy2(os.path.join(SITE, "landing", name), DIST)
    shutil.copytree(os.path.join(SITE, "fonts"), os.path.join(DIST, "fonts"))
    shutil.copytree(os.path.join(ROOT, "assets", "brand"), os.path.join(DIST, "brand"),
                    ignore=shutil.ignore_patterns("README.md", "LICENSE"))
    if latest is not None:
        api = "https://docs.rs/rda/latest/rda/"
    elif api_built:
        api = "/dev/api/rda/index.html"
    else:
        api = "https://docs.rs/rda"
    redirect(os.path.join(DIST, "api", "index.html"), api, "rda API reference",
             api if api.startswith("http") else HOST + api)
    redirect(os.path.join(DIST, "changelog", "index.html"), "/guide/changelog.html",
             "rda changelog", f"{HOST}/guide/changelog.html")
    # Cloudflare Pages reads these; GitHub Pages serves them as plain files.
    write(os.path.join(DIST, "_redirects"), f"/api        {api}  302\n/api/*      {api}  302\n")
    write(os.path.join(DIST, "_headers"), HEADERS)
    write(os.path.join(DIST, "CNAME"), "rda.rs\n")
    write(os.path.join(DIST, "robots.txt"), f"User-agent: *\nDisallow: /dev/\nSitemap: {HOST}/sitemap.xml\n")


def sitemap():
    """sitemap.xml: the landing page and the latest release's guide."""
    urls = [f"{HOST}/"]
    guide = os.path.join(DIST, "guide")
    for current, _, names in os.walk(guide):
        for name in names:
            if name.endswith(".html") and name not in ("print.html", "404.html", "toc.html"):
                rel = os.path.relpath(os.path.join(current, name), guide).replace(os.sep, "/")
                urls.append(f"{HOST}/guide/{rel}")
    body = "\n".join(f"  <url><loc>{url}</loc></url>" for url in sorted(urls))
    write(os.path.join(DIST, "sitemap.xml"),
          '<?xml version="1.0" encoding="UTF-8"?>\n'
          '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n' + body + "\n</urlset>\n")


# ---------------------------------------------------------------- checks


class Links(html.parser.HTMLParser):
    """The links and the element IDs of one HTML page."""

    def __init__(self):
        super().__init__()
        self.links = []
        self.ids = set()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        for key in ("id", "name"):
            if attrs.get(key):
                self.ids.add(attrs[key])
        if tag == "link" and attrs.get("rel") == "canonical":
            return
        for key in ("href", "src"):
            if attrs.get(key):
                self.links.append(attrs[key])


def check_links(lenient_prefixes):
    """The broken internal links of the site, as "page: link (problem)": the
    ones that fail the build, and the ones in `lenient_prefixes` (reported)."""
    parsed = {}

    def page(path):
        if path not in parsed:
            parser = Links()
            with open(path, encoding="utf-8", errors="replace") as f:
                parser.feed(f.read())
            parsed[path] = parser
        return parsed[path]

    api = os.path.isdir(os.path.join(DIST, "dev", "api"))
    errors, warnings = [], []
    for current, dirs, names in os.walk(DIST):
        rel_dir = os.path.relpath(current, DIST).replace(os.sep, "/")
        if rel_dir == "dev/api":
            dirs[:] = []
            continue
        for name in names:
            if not name.endswith(".html") or name == "404.html":
                continue
            path = os.path.join(current, name)
            rel = os.path.relpath(path, DIST).replace(os.sep, "/")
            for link in page(path).links:
                parts = urllib.parse.urlsplit(link)
                if parts.scheme or link.startswith("//"):
                    continue
                target = urllib.parse.unquote(parts.path)
                if target.startswith("/dev/api/") and not api:
                    continue
                if not target:
                    resolved = path
                elif target.startswith("/"):
                    resolved = os.path.join(DIST, target.lstrip("/"))
                else:
                    resolved = os.path.normpath(os.path.join(current, target))
                if os.path.isdir(resolved):
                    resolved = os.path.join(resolved, "index.html")
                problem = None
                if not os.path.exists(resolved):
                    problem = "missing"
                elif parts.fragment and resolved.endswith(".html"):
                    if urllib.parse.unquote(parts.fragment) not in page(resolved).ids:
                        problem = "missing anchor"
                if problem:
                    entry = f"{rel}: {link} ({problem})"
                    lenient = any(rel.startswith(prefix) for prefix in lenient_prefixes)
                    (warnings if lenient else errors).append(entry)
    return errors, warnings


def site_size():
    total = 0
    for current, _, names in os.walk(DIST):
        total += sum(os.path.getsize(os.path.join(current, name)) for name in names)
    return total


# ---------------------------------------------------------------- main


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--mdbook", default=shutil.which("mdbook") or "mdbook", help="mdbook executable")
    p.add_argument("--api-dir", help="rustdoc output of main (target/doc), served at /dev/api/")
    p.add_argument("--worktree-only", action="store_true", help="build main only, without tags and branches")
    args = p.parse_args()

    shutil.rmtree(BUILD, ignore_errors=True)
    os.makedirs(DIST)
    lines, latest, main_line = plan(args.worktree_only)
    sources = os.path.join(BUILD, "sources")

    def source_of(ref):
        folder = os.path.join(sources, re.sub(r"[^A-Za-z0-9.]+", "-", ref or "worktree"))
        if not os.path.isdir(folder):
            export(ref, folder)
        return folder

    lenient = []
    for line in lines:
        prefix = f"v/{line.name}/"
        codes = build_guide(args.mdbook, source_of(line.ref), os.path.join(DIST, prefix, "guide"),
                            f"/{prefix}guide/", line.link_ref)
        error_redirects(prefix, codes)
        mark_copy(os.path.join(DIST, prefix, "guide"))
        if latest is not None and line.line < latest.line:
            lenient.append(prefix)

    current = latest or main_line
    codes = build_guide(args.mdbook, source_of(current.ref), os.path.join(DIST, "guide"), "/guide/",
                        current.link_ref)
    error_redirects("", codes)

    codes = build_guide(args.mdbook, source_of(None), os.path.join(DIST, "dev", "guide"), "/dev/guide/",
                        "main")
    error_redirects("dev/", codes)
    mark_copy(os.path.join(DIST, "dev", "guide"))

    api_built = bool(args.api_dir)
    if api_built:
        shutil.copytree(args.api_dir, os.path.join(DIST, "dev", "api"), ignore=shutil.ignore_patterns(".lock"))
        redirect(os.path.join(DIST, "dev", "api", "index.html"), "/dev/api/rda/index.html",
                 "rda API reference (main)", "https://docs.rs/rda")

    write(os.path.join(DIST, "versions.json"), json.dumps({
        "latest": latest.name if latest else None,
        "dev": f"{workspace_line()[0]}.{workspace_line()[1]}",
        "lines": [{"line": line.name, "version": line.version, "released": line.released,
                   "source": line.link_ref}
                  for line in reversed(lines)],
    }, indent=2) + "\n")
    copy_static(latest, api_built)
    sitemap()

    errors, warnings = check_links(lenient)
    for entry in warnings:
        print(f"broken link in an old release line (its source no longer changes): {entry}")
    if errors:
        for entry in errors:
            print(f"broken link: {entry}", file=sys.stderr)
        sys.exit(f"{len(errors)} broken internal link(s)")

    size = site_size()
    print(f"site written to {DIST}: {size / 1024 / 1024:.1f} MB")
    if size > SIZE_WARNING:
        print(f"::warning::the site is {size / 1024 / 1024:.0f} MB; GitHub Pages allows 1 GB")


if __name__ == "__main__":
    main()
