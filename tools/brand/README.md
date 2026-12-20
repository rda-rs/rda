# tools/brand

Generates every file in [`assets/brand`](../../assets/brand): the logo, the
mascot and its poses, lockups, avatars, favicons and the social card. The
artwork is drawn in code, so changes are reviewable and every file stays
consistent.

## Rebuild

From the repository root:

```sh
python -I tools/brand/build.py --font path/to/Geist-SemiBold.ttf --png
```

- `--font` is Geist SemiBold from
  [vercel/geist-font](https://github.com/vercel/geist-font)
  (`fonts/Geist/ttf/Geist-SemiBold.ttf`, SIL Open Font License). It is used
  only to convert text to outlines; the font is not stored in this repository.
- `--png` also writes the raster copies. It needs Microsoft Edge or Google
  Chrome; set `RDA_BRAND_BROWSER` to the browser executable if it is not found.
- Python 3.10 or newer; no third-party packages.

## Files

| File | Contents |
|---|---|
| `axolotl.py` | Palette, geometry helpers, every body part, the logo variants, the mascot, props and the pose table |
| `glyphs.py` | A small TrueType reader that turns text into SVG paths |
| `build.py` | Writes the SVG files and, with `--png`, rasterises them in a headless browser |

## How the drawing works

All shapes live on a 400 × 300 canvas with the head centred at x = 200.

- **Head** (`HEAD`): one rounded loaf path. Shade shapes (a side crescent,
  the chin band, speckles) are clipped to it, so there are no outlines.
- **Gills** (`GILLS`): three spline points lists per side, mirrored. Each is a
  tapered tube (`tube`) with frond strokes along it; the top gill is the
  longest. The flat and one-colour logos use plain tubes without fronds.
- **Horns** (`HORN_LEFT`): a tapered tube with a lit band, five growth rings
  and a darker base, all clipped to the horn.
- **Face**: `eyes(kind)` and `mouth(kind)` hold every expression.
- **Mascot**: `mascot()` adds feet, a ground shadow, a pale chin patch and two
  arms. Arm poses (`ARM_POSES`) are defined for the left side and mirrored;
  poses listed in `FRONT_POSES` are drawn in front of the head.

Round badges (`round_badge` in `build.py`) scale the mascot so its farthest
points, the top gill tips and the feet, stay inside the circle.

## Adding a pose

1. If needed, add an arm pose to `ARM_POSES`, a face to `eyes`/`mouth`, or a
   prop function (drawn with `back=` behind the mascot or `front=` in front).
2. Add an entry to `POSES`: file name, title, where it is used, and the
   keyword arguments for `mascot()`.
3. Rebuild, check the PNG in `assets/brand/png/poses/`, and add the pose to
   the table in `assets/brand/README.md`.

## Design rules

- Flat fills and hard-edged shade shapes only: no outlines, gradients or
  glow.
- Use the palette constants; don't introduce new colours for the character.
  Props may use the neutral `PROP` greys.
- Keep the head identical everywhere. Poses change the arms, face and props,
  never the head shape, gills or horns.
- The 16 px favicon must stay recognisable: check `png/favicon-16.png`
  after changing the head or gills.

## Licensing

This code is under the repository's MIT or Apache-2.0 licence. The mascot
artwork it produces is CC BY 4.0; the logo, wordmark and name are not under an
open licence. See `assets/brand/LICENSE`.
