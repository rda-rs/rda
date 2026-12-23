# site

The source of [rda.rs](https://rda.rs): a hand-written landing page and the
guide, built with [mdBook](https://github.com/rust-lang/mdBook) from
[`docs/guide`](../docs/guide).

| Path | What it is |
|---|---|
| `landing/` | `index.html`, `404.html` and `style.css` for the site root |
| `theme/` | Guide styling on top of mdBook's light and coal themes, and a script that links the title home and adds the version menu and banners |
| `fonts/` | Geist and Geist Mono (SIL Open Font License, see `fonts/OFL.txt`), served by the site itself |
| `book.toml` | mdBook configuration |
| `build.py` | Builds everything into `site/build/dist` |

## Addresses

Everything is generated from the repository: no page lists versions,
chapters or error codes by hand.

| Address | Content |
|---|---|
| `/` | landing page |
| `/guide/`, `/e/<code>` | the latest release (before the first release: `main`) |
| `/v/X.Y/guide/`, `/v/X.Y/e/<code>` | release line X.Y, from its `release/X.Y` branch, else its newest `vX.Y.*` tag |
| `/dev/guide/`, `/dev/e/<code>` | `main` |
| `/dev/api/` | the API reference of `main` (rustdoc) |
| `/api` | docs.rs after the first release, `/dev/api/` before |
| `/changelog` | `CHANGELOG.md` of the latest release |
| `/versions.json` | the release lines with the newest release of each, read by the version menu and banners |

The links in error messages (`Error::docs_url()`) point at
`/v/X.Y/e/<code>` of the release that produced them. The line of
`Cargo.toml`'s version is built from `main` until it is tagged. Unknown
error codes and pages of lines that are not built are sent on by
`404.html`.

## Build

Needs Python 3.12+, git and mdBook 0.5
([prebuilt binaries](https://github.com/rust-lang/mdBook/releases)).

```sh
python -I site/build.py --mdbook path/to/mdbook               # every line
python -I site/build.py --mdbook path/to/mdbook --worktree-only # main only
python -I -m http.server 8765 --bind 127.0.0.1 --directory site/build/dist
```

`--api-dir target/doc` adds the API reference of `main`.

For each guide, `build.py`:

- exports `docs/guide` and `CHANGELOG.md` from the source (the working tree
  for `main`) and turns links to repository files (`../../examples/...`)
  into GitHub links at that source;
- writes `SUMMARY.md` from the menu in `docs/guide/guide.toml` (releases
  before it existed: from the lists in `docs/guide/README.md`), and fails if
  a guide page is not listed there;
- writes a page at every old address in the `moved` table of `guide.toml`
  that sends the reader on, and `moved.json` for sections that left a page
  that still exists (`site/theme/rda.js` reads it);
- generates the error index and its sidebar entries from the pages in
  `docs/guide/errors` and a redirect page `/e/<code>` per page.

Pages that are not the latest release's get `noindex` and a canonical link
to the latest one; `sitemap.xml` and `robots.txt` cover the rest. Finally
every internal link and anchor of the result is checked (a broken one fails
the build; on release lines older than the latest it is only reported,
since their sources no longer change), and the build warns when the site
grows past 800 MB.

The guide stays readable on GitHub as plain Markdown; the site build does
not change `docs/guide`.

## Deploying

The site is deployed to **GitHub Pages** by
[`.github/workflows/pages.yml`](../.github/workflows/pages.yml) on every push
to `main` or a `release/*` branch, on every `v*` tag, and by hand from the
Actions tab; it always runs `main`'s `build.py`. Pull requests that touch the
site or the guide build and check it without deploying. The workflow builds
the API reference, downloads a pinned mdBook release, checks its SHA-256 and
runs `build.py`.

One-time setup:

1. Repository Settings → Pages → Build and deployment → Source:
   **GitHub Actions**.
2. Organization Settings → Pages → Verified domains: verify `rda.rs` (a TXT
   record), so no other account can use the domain on GitHub Pages.
3. DNS at the domain's provider, for the apex `rda.rs`:
   - `A` records: `185.199.108.153`, `185.199.109.153`, `185.199.110.153`,
     `185.199.111.153`
   - `AAAA` records: `2606:50c0:8000::153`, `2606:50c0:8001::153`,
     `2606:50c0:8002::153`, `2606:50c0:8003::153`
   - `CNAME` `www` → `rda-rs.github.io`
   On Cloudflare, keep these records **DNS only** (grey cloud) so GitHub can
   issue the HTTPS certificate.
4. Repository Settings → Pages → Custom domain: `rda.rs`, then tick
   **Enforce HTTPS** once the certificate is ready.

GitHub Pages ignores `_redirects` and `_headers`; `/api` works there through
`api/index.html`, a redirect page. The same build output also
deploys unchanged to Cloudflare Pages (build command: download mdBook as in
the workflow, then `python3 site/build.py --mdbook ./mdbook` in a full clone; output
directory `site/build/dist`).
