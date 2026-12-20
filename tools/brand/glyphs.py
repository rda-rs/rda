"""Minimal TrueType outline reader.

Turns a string into one SVG path using a .ttf file's `glyf` outlines, so the
wordmark and other text in the brand files render without the font installed.
Supports simple and composite glyphs (offsets and an optional uniform scale),
format 4 `cmap` and both `loca` formats. Kerning is not applied.
"""
import struct


class Font:
    def __init__(self, path):
        d = self.d = open(path, "rb").read()
        count = struct.unpack(">H", d[4:6])[0]
        self.tables = {}
        for i in range(count):
            tag, _, off, length = struct.unpack(">4sIII", d[12 + 16 * i:28 + 16 * i])
            self.tables[tag.decode()] = (off, length)
        head = self.tables["head"][0]
        self.units_per_em = self._u16(head + 18)
        self.long_loca = struct.unpack(">h", d[head + 50:head + 52])[0] == 1
        self.metrics = self._u16(self.tables["hhea"][0] + 34)
        self._find_cmap()

    def _u16(self, o):
        return struct.unpack(">H", self.d[o:o + 2])[0]

    def _i16(self, o):
        return struct.unpack(">h", self.d[o:o + 2])[0]

    def _find_cmap(self):
        c = self.tables["cmap"][0]
        for i in range(self._u16(c + 2)):
            _, _, off = struct.unpack(">HHI", self.d[c + 4 + 8 * i:c + 12 + 8 * i])
            if self._u16(c + off) == 4:
                self.cmap = c + off
                return
        raise ValueError("the font has no format 4 cmap subtable")

    def glyph_id(self, ch):
        o = self.cmap
        segments = self._u16(o + 6) // 2
        ends = o + 14
        starts = ends + segments * 2 + 2
        deltas = starts + segments * 2
        ranges = deltas + segments * 2
        code = ord(ch)
        for j in range(segments):
            if code <= self._u16(ends + 2 * j):
                start = self._u16(starts + 2 * j)
                if code < start:
                    return 0
                delta = self._i16(deltas + 2 * j)
                offset = self._u16(ranges + 2 * j)
                if offset == 0:
                    return (code + delta) & 0xFFFF
                glyph = self._u16(ranges + 2 * j + offset + 2 * (code - start))
                return (glyph + delta) & 0xFFFF if glyph else 0
        return 0

    def advance(self, glyph):
        return self._u16(self.tables["hmtx"][0] + 4 * min(glyph, self.metrics - 1))

    def _glyph_range(self, glyph):
        loca = self.tables["loca"][0]
        if self.long_loca:
            a, b = struct.unpack(">II", self.d[loca + 4 * glyph:loca + 4 * glyph + 8])
        else:
            a, b = (v * 2 for v in struct.unpack(">HH", self.d[loca + 2 * glyph:loca + 2 * glyph + 4]))
        return self.tables["glyf"][0] + a, b - a

    def contours(self, glyph, dx=0.0, dy=0.0, scale=1.0):
        """Contours as lists of (x, y, on_curve) in font units."""
        o, length = self._glyph_range(glyph)
        if length == 0:
            return []
        d = self.d
        count = self._i16(o)
        if count < 0:
            return self._composite(o + 10, dx, dy, scale)
        ends = struct.unpack(f">{count}H", d[o + 10:o + 10 + 2 * count])
        p = o + 10 + 2 * count
        p += 2 + self._u16(p)
        points = ends[-1] + 1
        flags = []
        while len(flags) < points:
            f = d[p]; p += 1
            flags.append(f)
            if f & 8:
                flags += [f] * d[p]; p += 1

        def axis(short, same):
            nonlocal p
            v, out = 0, []
            for f in flags:
                if f & short:
                    step = d[p]; p += 1
                    v += step if f & same else -step
                elif not f & same:
                    v += self._i16(p); p += 2
                out.append(v)
            return out

        xs, ys = axis(2, 16), axis(4, 32)
        result, s = [], 0
        for e in ends:
            result.append([(dx + xs[i] * scale, dy + ys[i] * scale, bool(flags[i] & 1)) for i in range(s, e + 1)])
            s = e + 1
        return result

    def _composite(self, p, dx, dy, scale):
        out = []
        while True:
            flags, glyph = struct.unpack(">HH", self.d[p:p + 4]); p += 4
            if flags & 1:
                ax, ay = struct.unpack(">hh", self.d[p:p + 4]); p += 4
            else:
                ax, ay = struct.unpack(">bb", self.d[p:p + 2]); p += 2
            s = 1.0
            if flags & 8:
                s = self._i16(p) / 16384; p += 2
            elif flags & 0x40:
                s = self._i16(p) / 16384; p += 4
            elif flags & 0x80:
                s = self._i16(p) / 16384; p += 8
            out += self.contours(glyph, dx + ax * scale, dy + ay * scale, scale * s)
            if not flags & 0x20:
                return out


def _contour_path(points, x0, scale, baseline):
    X = lambda x: x0 + x * scale
    Y = lambda y: baseline - y * scale
    start = next((i for i, pt in enumerate(points) if pt[2]), None)
    if start is None:
        mx = (points[0][0] + points[1][0]) / 2
        my = (points[0][1] + points[1][1]) / 2
        points = [(mx, my, True)] + points[1:] + [points[0]]
        start = 0
    seq = points[start:] + points[:start]
    seq.append(seq[0])
    out = [f"M{X(seq[0][0]):.1f} {Y(seq[0][1]):.1f}"]
    pending = None
    for x, y, on in seq[1:]:
        if on:
            out.append(f"Q{X(pending[0]):.1f} {Y(pending[1]):.1f} {X(x):.1f} {Y(y):.1f}" if pending else f"L{X(x):.1f} {Y(y):.1f}")
            pending = None
        else:
            if pending:
                mx, my = (pending[0] + x) / 2, (pending[1] + y) / 2
                out.append(f"Q{X(pending[0]):.1f} {Y(pending[1]):.1f} {X(mx):.1f} {Y(my):.1f}")
            pending = (x, y)
    return "".join(out) + "Z"


def text_path(font, text, size, x=0.0, baseline=0.0, tracking=0.0):
    """Return (svg path data, x after the last glyph). `tracking` is in em."""
    scale = size / font.units_per_em
    d = ""
    for ch in text:
        g = font.glyph_id(ch)
        for c in font.contours(g):
            d += _contour_path(c, x, scale, baseline)
        x += font.advance(g) * scale + tracking * size
    return d, x
