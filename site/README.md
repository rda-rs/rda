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

## Deploying

The site is deployed to **GitHub Pages** by
[`.github/workflows/pages.yml`](../.github/workflows/pages.yml) on every push
to `main` that touches `site/`, `docs/guide/` or `assets/brand/`, and by hand
from the Actions tab. The workflow downloads a pinned mdBook release, checks
its SHA-256 and runs `build.py`.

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
`api/index.html`, a redirect page to docs.rs. The same build output also
deploys unchanged to Cloudflare Pages (build command: download mdBook as in
the workflow, then `python3 site/build.py --mdbook ./mdbook`; output
directory `site/build/dist`).
