# site

The source of [rda.rs](https://rda.rs): a hand-written landing page and the
guide, built with [mdBook](https://github.com/rust-lang/mdBook) from
[`docs/guide`](../docs/guide).

| Path | What it is |
|---|---|
| `landing/` | `index.html`, `404.html` and `style.css` for the site root |
| `theme/` | Guide styling on top of mdBook's light and coal themes, and a script that links the title home |
| `fonts/` | Geist and Geist Mono (SIL Open Font License, see `fonts/OFL.txt`), served by the site itself |
| `book.toml` | mdBook configuration |
| `build.py` | Builds everything into `site/build/dist` |

## Build

Needs Python 3.10+ and mdBook 0.5
([prebuilt binaries](https://github.com/rust-lang/mdBook/releases)).

```sh
python -I site/build.py --mdbook path/to/mdbook
python -I -m http.server 8765 --bind 127.0.0.1 --directory site/build/dist
```

`build.py`:

- copies `docs/guide` and turns links to repository files (`../../examples/...`)
  into GitHub links, because the site only contains the guide;
- writes `SUMMARY.md` from the chapter and reference lists in
  `docs/guide/README.md`, and fails if a guide page is not listed there;
- builds the guide into `/guide/`, copies the landing page, the fonts and
  `assets/brand` (served under `/brand/`);
- writes Cloudflare Pages' `_redirects` (`/api` goes to docs.rs) and
  `_headers`.

The guide stays readable on GitHub as plain Markdown; the site build does
not change `docs/guide`.

## Deploying on Cloudflare Pages

Create a Pages project connected to this repository with:

| Setting | Value |
|---|---|
| Production branch | `main` |
| Build command | `curl -sSfL https://github.com/rust-lang/mdBook/releases/download/v0.5.4/mdbook-v0.5.4-x86_64-unknown-linux-gnu.tar.gz \| tar -xz && python3 site/build.py --mdbook ./mdbook` |
| Build output directory | `site/build/dist` |
| Root directory | (empty: the repository root) |

Then add `rda.rs` as a custom domain of the project. While the site should
not be public, protect it with Cloudflare Access (Zero Trust → Access →
Applications → Self-hosted, domain `rda.rs`, policy: allow your own email).
