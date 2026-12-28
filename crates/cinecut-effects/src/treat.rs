//! Operations on the pixels of one layer (P12.6): `transform`, `mask`, `blend`, `blur`,
//! `sharpen`, `pixelate`, `vignette`, `grain` and `shift`.
//!
//! Buffers are premultiplied RGBA, 8 bits, at the output size; lengths come in output pixels
//! (the painter scales the frame's). The bytes are the same on every machine: integers, or
//! `f32`/`f64` with only `+ - * /` and `sqrt` in a fixed order (Rust never fuses a multiply and
//! an add by itself), and `libm` for the sine and cosine of a rotation.
//!
//! Edges. A layer that has not been moved or masked covers a rect of whole pixels (`inside` for
//! the clip's picture, the frame for drawings and fills): filters repeat the samples at its
//! edges and keep their result inside it, so a picture blurred to its edges stays opaque and
//! does not darken there. After `transform` or `mask` the layer is a shape like any other, and
//! its edges blur into transparency. The border of the canvas always repeats: what lies beyond
//! it is not known, which is not the same as transparent.

use crate::yuv::Rect;
use cinecut_lang::fx::{Blend, Move};

/// An affine map: `x' = a x + b y + e`, `y' = c x + d y + f`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn apply(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [
            self.a * x + self.b * y + self.e,
            self.c * x + self.d * y + self.f,
        ]
    }

    fn linear(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [self.a * x + self.b * y, self.c * x + self.d * y]
    }

    pub fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    pub fn invert(&self) -> Option<Affine> {
        let det = self.det();
        if !(det.is_finite() && det.abs() > 1e-12) {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Affine {
            a,
            b,
            c,
            d,
            e: -(a * self.e + b * self.f),
            f: -(c * self.e + d * self.f),
        })
    }

    /// `self`, then `next`.
    pub fn then(&self, n: &Affine) -> Affine {
        Affine {
            a: n.a * self.a + n.b * self.c,
            b: n.a * self.b + n.b * self.d,
            c: n.c * self.a + n.d * self.c,
            d: n.c * self.b + n.d * self.d,
            e: n.a * self.e + n.b * self.f + n.e,
            f: n.c * self.e + n.d * self.f + n.f,
        }
    }

    /// Each axis maps onto itself (mirrored or not): no rotation, no skew.
    pub fn is_axis_aligned(&self) -> bool {
        self.b == 0.0 && self.c == 0.0
    }
}

fn hypot([x, y]: [f64; 2]) -> f64 {
    (x * x + y * y).sqrt()
}

/// Where the picture of a layer lies: a parallelogram given by its centre and half edges (for a
/// rect that has not been turned, `u` across and `v` down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Quad {
    pub c: [f64; 2],
    pub u: [f64; 2],
    pub v: [f64; 2],
}

impl Quad {
    pub fn of(r: Rect) -> Quad {
        let (w, h) = (f64::from(r.w) / 2.0, f64::from(r.h) / 2.0);
        Quad {
            c: [f64::from(r.x) + w, f64::from(r.y) + h],
            u: [w, 0.0],
            v: [0.0, h],
        }
    }

    /// The rect `[x0, y0, x1, y1]`.
    pub fn of_box([x0, y0, x1, y1]: [f64; 4]) -> Quad {
        let (w, h) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        Quad {
            c: [x0 + w, y0 + h],
            u: [w, 0.0],
            v: [0.0, h],
        }
    }

    /// What is left after cutting the fractions `[left, top, right, bottom]` of its sides.
    pub fn cropped(&self, [l, t, r, b]: [f64; 4]) -> Quad {
        let (ks, kt) = (l - r, t - b);
        let (fu, fv) = ((1.0 - l - r).max(0.0), (1.0 - t - b).max(0.0));
        Quad {
            c: [
                self.c[0] + ks * self.u[0] + kt * self.v[0],
                self.c[1] + ks * self.u[1] + kt * self.v[1],
            ],
            u: [self.u[0] * fu, self.u[1] * fu],
            v: [self.v[0] * fv, self.v[1] * fv],
        }
    }

    pub fn mapped(&self, m: &Affine) -> Quad {
        Quad {
            c: m.apply(self.c),
            u: m.linear(self.u),
            v: m.linear(self.v),
        }
    }

    /// From a point to the quad's own coordinates: -1..1 from edge to edge.
    pub fn local(&self) -> Option<Affine> {
        Affine {
            a: self.u[0],
            b: self.v[0],
            c: self.u[1],
            d: self.v[1],
            e: self.c[0],
            f: self.c[1],
        }
        .invert()
    }

    pub fn corners(&self) -> [[f64; 2]; 4] {
        let [cx, cy] = self.c;
        let [ux, uy] = self.u;
        let [vx, vy] = self.v;
        [
            [cx - ux - vx, cy - uy - vy],
            [cx + ux - vx, cy + uy - vy],
            [cx + ux + vx, cy + uy + vy],
            [cx - ux + vx, cy - uy + vy],
        ]
    }

    /// `[x0, y0, x1, y1]` around it.
    pub fn bounds(&self) -> [f64; 4] {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for [x, y] in self.corners() {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        b
    }

    /// The lengths of its half edges.
    pub fn half(&self) -> (f64, f64) {
        (hypot(self.u), hypot(self.v))
    }

    /// True when it has no area.
    pub fn is_empty(&self) -> bool {
        let area = (self.u[0] * self.v[1] - self.u[1] * self.v[0]).abs();
        area.is_nan() || area <= 1e-9
    }

    /// Whether it meets the rect `[x0, y0, x1, y1]` (by their boxes).
    pub fn meets(&self, [x0, y0, x1, y1]: [f64; 4]) -> bool {
        let [a, b, c, d] = self.bounds();
        !self.is_empty() && a < x1 && c > x0 && b < y1 && d > y0
    }
}

/// Where a layer is, and how filters treat its edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shape {
    pub quad: Quad,
    /// The rect of whole pixels a layer that has not been moved or masked covers: filters
    /// repeat its edge samples and stay inside it.
    pub hard: Option<Rect>,
}

impl Shape {
    pub fn of(r: Rect) -> Shape {
        Shape {
            quad: Quad::of(r),
            hard: Some(r),
        }
    }

    /// Where filters read and write: the hard rect, else the whole canvas.
    pub fn domain(&self, (w, h): (u32, u32)) -> Rect {
        self.hard.unwrap_or(Rect::full(w, h))
    }
}

/// Columns and rows `[x0, x1) x [y0, y1)` of `r` inside a `w` x `h` canvas.
fn span(r: Rect, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let x0 = (r.x as usize).min(w);
    let y0 = (r.y as usize).min(h);
    let x1 = (r.x as usize + r.w as usize).min(w);
    let y1 = (r.y as usize + r.h as usize).min(h);
    (x0, x1.max(x0), y0, y1.max(y0))
}

/// Sine and cosine of an angle in degrees, exact at quarter turns.
fn sin_cos(deg: f64) -> (f64, f64) {
    let d = deg.rem_euclid(360.0);
    if d == 0.0 {
        (0.0, 1.0)
    } else if d == 90.0 {
        (1.0, 0.0)
    } else if d == 180.0 {
        (0.0, -1.0)
    } else if d == 270.0 {
        (-1.0, 0.0)
    } else {
        let r = d * (std::f64::consts::PI / 180.0);
        (libm::sin(r), libm::cos(r))
    }
}

/// The map of `transform` for a layer at `quad`, in pixels of an output of `size`: the quad cut
/// by the crop, and where its points go (scaled and turned clockwise about its centre, which
/// moves to `pos`, fractions of the output, or stays).
pub(crate) fn transform_map(m: &Move, quad: &Quad, size: (f64, f64)) -> (Quad, Affine) {
    let cut = quad.cropped(m.crop);
    let [cx, cy] = cut.c;
    let [px, py] = match m.pos {
        Some([x, y]) => [x * size.0, y * size.1],
        None => cut.c,
    };
    let (sin, cos) = sin_cos(m.rotate);
    let [sx, sy] = m.scale;
    let (a, b, c, d) = (cos * sx, -sin * sy, sin * sx, cos * sy);
    let map = Affine {
        a,
        b,
        c,
        d,
        e: px - (a * cx + b * cy),
        f: py - (c * cx + d * cy),
    };
    (cut, map)
}

/// Buffers of the filters, reused from frame to frame.
#[derive(Default)]
pub(crate) struct Scratch {
    pub floats: Floats,
    /// A copy of a layer, or a second layer to resample into.
    pub copy: Vec<u8>,
    taps_x: Taps,
    taps_y: Taps,
    wide: Vec<u16>,
}

/// Rows of floating-point pixels.
#[derive(Default)]
pub(crate) struct Floats {
    /// The picture being blurred.
    img: Vec<[f32; 4]>,
    /// A strip of rows turned so that each row is a lane (across), the result of a pass down.
    a: Vec<[f32; 4]>,
    b: Vec<[f32; 4]>,
    /// A line and the two first passes of a box along it, or the rows of those passes that the
    /// next one still needs; the running sums; a row of results.
    line: Vec<[f32; 4]>,
    rings: [Vec<[f32; 4]>; 2],
    sums: [Vec<[f32; 4]>; 3],
    row: Vec<[f32; 4]>,
}

/// `v` holding at least `n` elements, the first `n` of them: what was there is overwritten
/// anyway, so it is not cleared.
fn room(v: &mut Vec<[f32; 4]>, n: usize) -> &mut [[f32; 4]] {
    if v.len() < n {
        v.resize(n, [0.0; 4]);
    }
    &mut v[..n]
}

/// `c * k / 256`, rounded; `k` is at most 256.
#[inline]
fn times(c: u8, k: u32) -> u8 {
    ((u32::from(c) * k + 128) >> 8) as u8
}

/// Keeps `px` inside `quad` with its corners rounded by `radius` (outside it, with `invert`):
/// each pixel times how much of it lies inside, from the distance of its centre to the edge (a
/// ramp of one pixel), so edges are smooth and move smoothly.
pub(crate) fn mask_quad(px: &mut [u8], (w, h): (u32, u32), quad: &Quad, radius: f64, invert: bool) {
    let (w, h) = (w as usize, h as usize);
    let (hu, hv) = quad.half();
    let local = quad.local().filter(|_| hu > 0.0 && hv > 0.0);
    let Some(local) = local else {
        if !invert {
            px.fill(0);
        }
        return;
    };
    let r = radius.clamp(0.0, hu.min(hv));
    let [bx0, by0, bx1, by1] = quad.bounds();
    let lo = |v: f64, n: usize| ((v - 1.0).floor().max(0.0) as usize).min(n);
    let hi = |v: f64, n: usize| ((v + 1.0).ceil().max(0.0) as usize).min(n);
    let (x0, x1, y0, y1) = (lo(bx0, w), hi(bx1, w), lo(by0, h), hi(by1, h));
    let straight = quad.u[1] == 0.0 && quad.v[0] == 0.0;
    // For a rect that is not turned: how much of each column and row lies inside its edges.
    let ramp = |d: f64| (0.5 - d).clamp(0.0, 1.0);
    let cols: Vec<f64> = (x0..x1)
        .map(|x| ramp((x as f64 + 0.5 - quad.c[0]).abs() - hu))
        .collect();
    let corner = |p: [f64; 2]| {
        let [s, t] = local.apply(p);
        let (a, b) = (s.abs() * hu, t.abs() * hv);
        let (qx, qy) = (a - (hu - r), b - (hv - r));
        let out = hypot([qx.max(0.0), qy.max(0.0)]);
        ramp(out + qx.max(qy).min(0.0) - r)
    };
    for (y, row) in px.chunks_exact_mut(w * 4).enumerate() {
        if y < y0 || y >= y1 {
            if !invert {
                row.fill(0);
            }
            continue;
        }
        let py = y as f64 + 0.5;
        // Rows of a rect that is not turned, away from its round corners: columns decide.
        let by = (py - quad.c[1]).abs();
        let rows = straight && by <= hv - r;
        let row_k = ramp(by - hv);
        for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let cover = if x < x0 || x >= x1 {
                0.0
            } else if rows {
                cols[x - x0] * row_k
            } else if straight && (x as f64 + 0.5 - quad.c[0]).abs() <= hu - r {
                // Between the corners of the top and bottom rows.
                cols[x - x0] * row_k
            } else {
                corner([x as f64 + 0.5, py])
            };
            let k = if invert { 1.0 - cover } else { cover };
            let k = (k * 256.0).round() as u32;
            if k >= 256 {
                continue;
            }
            *p = if k == 0 {
                [0; 4]
            } else {
                p.map(|c| times(c, k))
            };
        }
    }
}

/// Keeps `px` where `mask` (premultiplied RGBA of the same size) is opaque, or where it is not
/// with `invert`.
pub(crate) fn mask_alpha(px: &mut [u8], mask: &[u8], invert: bool) {
    for (p, m) in px
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(mask.as_chunks::<4>().0)
    {
        let a = if invert { 255 - m[3] } else { m[3] };
        match a {
            255 => {}
            0 => *p = [0; 4],
            a => {
                let k = u32::from(a);
                *p = p.map(|c| ((u32::from(c) * k + 127) / 255) as u8);
            }
        }
    }
}

/// For each output index: its taps into the source, with weights in 1/16384 that add up to 16384
/// over the whole tent. Taps outside the source are left out: it is transparent there.
#[derive(Default)]
struct Taps {
    /// Per output index: the first source index and the range of `weights`.
    first: Vec<usize>,
    range: Vec<(u32, u32)>,
    weights: Vec<u32>,
}

impl Taps {
    /// The output's pixel `o` shows source position `(o + 0.5 - shift) / scale - 0.5` (pixel
    /// centres at whole numbers), through a tent of half-width `max(1, 1 / |scale|)`. With
    /// `repeat`, taps outside the source take its edge's sample instead of being left out (the
    /// source goes on beyond its edges as it is there).
    fn build(&mut self, n_out: usize, n_src: usize, scale: f64, shift: f64, repeat: bool) {
        self.first.clear();
        self.range.clear();
        self.weights.clear();
        let r = (1.0 / scale.abs()).max(1.0);
        let mut w: Vec<f64> = Vec::new();
        for o in 0..n_out {
            let s = (o as f64 + 0.5 - shift) / scale - 0.5;
            let lo = (s - r).floor() as i64 + 1;
            let hi = (s + r).ceil() as i64 - 1;
            let start = self.weights.len() as u32;
            if (!repeat && (hi < 0 || lo >= n_src as i64)) || hi < lo || n_src == 0 {
                self.first.push(0);
                self.range.push((start, start));
                continue;
            }
            w.clear();
            let mut total = 0.0;
            for i in lo..=hi {
                let t = 1.0 - (i as f64 - s).abs() / r;
                let t = t.max(0.0);
                w.push(t);
                total += t;
            }
            let mut fixed: Vec<u32> = w
                .iter()
                .map(|t| (t / total * 16_384.0).round() as u32)
                .collect();
            let sum: u32 = fixed.iter().sum();
            if let Some(big) = (0..fixed.len()).max_by_key(|&k| (fixed[k], usize::MAX - k)) {
                fixed[big] = (fixed[big] + 16_384).saturating_sub(sum);
            }
            let from = lo.max(0);
            let to = hi.min(n_src as i64 - 1);
            if repeat {
                // Every tap counts, at the edge sample nearest to it.
                let (from, to) = (from.min(n_src as i64 - 1), to.max(0));
                for i in from..=to {
                    let w: u32 = (lo..=hi)
                        .filter(|&j| j.clamp(0, n_src as i64 - 1) == i)
                        .map(|j| fixed[(j - lo) as usize])
                        .sum();
                    self.weights.push(w);
                }
                self.first.push(from as usize);
                self.range.push((start, self.weights.len() as u32));
                continue;
            }
            for i in from..=to {
                self.weights.push(fixed[(i - lo) as usize]);
            }
            self.first.push(from as usize);
            self.range.push((start, self.weights.len() as u32));
        }
    }
}

/// Draws `src` moved by `m` (where a source point lands) into `out`, both premultiplied RGBA of
/// `size`. Each output pixel is the mean of the source around the point it comes from, weighted
/// by a tent as wide as an output pixel is in the source and at least one source pixel: a
/// picture made smaller is not aliased, one made larger is interpolated bilinearly, positions
/// are not rounded to whole pixels (no shimmer in a slow move), transparent samples weigh in
/// premultiplied (no dark edges), and a move by whole pixels copies them as they are.
pub(crate) fn resample(px: &mut Vec<u8>, size: (u32, u32), m: &Affine, s: &mut Scratch) {
    let mut copy = std::mem::take(&mut s.copy);
    resample_from(px, size, &mut copy, size, m, s, false);
    std::mem::swap(px, &mut copy);
    s.copy = copy;
}

/// [`resample`] from `src` of `from` pixels into `out` of `size` (overwritten): a picture larger
/// than the frame (a photo) drawn moved by `m` in one resampling, so a zoom shows its own detail.
/// With `repeat` the source goes on beyond its edges as it is there (the caller cuts it), so its
/// edges are not lighter.
pub(crate) fn resample_from(
    src: &[u8],
    from: (u32, u32),
    out: &mut Vec<u8>,
    size: (u32, u32),
    m: &Affine,
    s: &mut Scratch,
    repeat: bool,
) {
    let Scratch {
        taps_x,
        taps_y,
        wide,
        ..
    } = s;
    out.clear();
    out.resize(size.0 as usize * size.1 as usize * 4, 0);
    if let Some(inv) = m.invert() {
        if m.is_axis_aligned() {
            taps_x.build(size.0 as usize, from.0 as usize, m.a, m.e, repeat);
            taps_y.build(size.1 as usize, from.1 as usize, m.d, m.f, repeat);
            let widths = (from.0 as usize, size.0 as usize);
            separable(src, widths, (taps_x, taps_y), out, wide);
        } else {
            turned(src, from, &inv, out, size, repeat);
        }
    }
}

/// [`resample_from`] without rotation: across, then down, by taps computed once per column and
/// row. `(sw, w)`: the widths of the source and the output.
fn separable(
    src: &[u8],
    (sw, w): (usize, usize),
    (tx, ty): (&Taps, &Taps),
    out: &mut [u8],
    wide: &mut Vec<u16>,
) {
    // A move by whole pixels: each output pixel is one source pixel, as the arithmetic below
    // would give it, only sooner.
    let copies = |t: &Taps| {
        (t.range.iter()).all(|&(a, b)| a == b || (b == a + 1 && t.weights[a as usize] == 16_384))
    };
    if copies(tx) && copies(ty) {
        for (y, line) in out.chunks_exact_mut(w * 4).enumerate() {
            let (a, b) = ty.range[y];
            if a == b {
                continue;
            }
            let row = &src[ty.first[y] * sw * 4..(ty.first[y] + 1) * sw * 4]
                .as_chunks::<4>()
                .0;
            for (x, o) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (a, b) = tx.range[x];
                if a < b {
                    *o = row[tx.first[x]];
                }
            }
        }
        return;
    }
    // The source rows any output row reads.
    let (mut lo, mut hi) = (usize::MAX, 0);
    for (y, &(a, b)) in ty.range.iter().enumerate() {
        if a < b {
            lo = lo.min(ty.first[y]);
            hi = hi.max(ty.first[y] + (b - a) as usize);
        }
    }
    if lo >= hi {
        return;
    }
    // Across: rows lo..hi into `wide`, 256 times the value.
    wide.clear();
    wide.resize((hi - lo) * w * 4, 0);
    for (r, line) in wide.chunks_exact_mut(w * 4).enumerate() {
        let row = &src[(lo + r) * sw * 4..(lo + r + 1) * sw * 4];
        for (x, o) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (a, b) = tx.range[x];
            if a == b {
                continue;
            }
            let mut acc = [0u32; 4];
            let first = tx.first[x];
            for (k, &wt) in tx.weights[a as usize..b as usize].iter().enumerate() {
                let p = &row[(first + k) * 4..(first + k) * 4 + 4];
                for c in 0..4 {
                    acc[c] += wt * u32::from(p[c]);
                }
            }
            *o = acc.map(|v| ((v + 32) >> 6) as u16);
        }
    }
    // Down.
    let mut acc = vec![0u32; w * 4];
    for (y, line) in out.chunks_exact_mut(w * 4).enumerate() {
        let (a, b) = ty.range[y];
        if a == b {
            continue;
        }
        acc.fill(0);
        let first = ty.first[y];
        for (k, &wt) in ty.weights[a as usize..b as usize].iter().enumerate() {
            let r = first + k - lo;
            let src = &wide[r * w * 4..(r + 1) * w * 4];
            for (o, &v) in acc.iter_mut().zip(src) {
                *o += wt * u32::from(v);
            }
        }
        for (o, &v) in line.iter_mut().zip(&acc) {
            *o = ((v + (1 << 21)) >> 22) as u8;
        }
    }
}

/// [`resample_from`] with a rotation or skew: each output pixel from the point it comes from
/// (`inv`), bilinear in 1/256 of a pixel, or by a tent when the picture is made smaller.
fn turned(
    src: &[u8],
    (w, h): (u32, u32),
    inv: &Affine,
    out: &mut [u8],
    (ow, oh): (u32, u32),
    repeat: bool,
) {
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = (ow as usize, oh as usize);
    let rx = hypot([inv.a, inv.b]).max(1.0);
    let ry = hypot([inv.c, inv.d]).max(1.0);
    // Output pixels that can see the source: the box around the source canvas, mapped.
    let Some(m) = inv.invert() else { return };
    let q = Quad {
        c: m.apply([w as f64 / 2.0, h as f64 / 2.0]),
        u: m.linear([w as f64 / 2.0 + rx, 0.0]),
        v: m.linear([0.0, h as f64 / 2.0 + ry]),
    };
    let [bx0, by0, bx1, by1] = q.bounds();
    let clampu = |v: f64, n: usize| (v.max(0.0) as usize).min(n);
    let (x0, x1) = (clampu(bx0.floor() - 1.0, ow), clampu(bx1.ceil() + 1.0, ow));
    let (y0, y1) = (clampu(by0.floor() - 1.0, oh), clampu(by1.ceil() + 1.0, oh));
    let px = |x: i64, y: i64| -> [u32; 4] {
        let (x, y) = match repeat {
            true => (x.clamp(0, w as i64 - 1), y.clamp(0, h as i64 - 1)),
            false => (x, y),
        };
        if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
            return [0; 4];
        }
        let i = (y as usize * w + x as usize) * 4;
        [
            u32::from(src[i]),
            u32::from(src[i + 1]),
            u32::from(src[i + 2]),
            u32::from(src[i + 3]),
        ]
    };
    for y in y0..y1 {
        for x in x0..x1 {
            let [sx, sy] = inv.apply([x as f64 + 0.5, y as f64 + 0.5]);
            let (sx, sy) = (sx - 0.5, sy - 0.5);
            let o = &mut out[(y * ow + x) * 4..(y * ow + x) * 4 + 4];
            if rx == 1.0 && ry == 1.0 {
                let (fx, fy) = (sx.floor(), sy.floor());
                if fx < -1.0 || fy < -1.0 || fx >= w as f64 || fy >= h as f64 {
                    continue;
                }
                let (ix, iy) = (fx as i64, fy as i64);
                let ax = ((sx - fx) * 256.0).round() as u32;
                let ay = ((sy - fy) * 256.0).round() as u32;
                let (p00, p10, p01, p11) = (
                    px(ix, iy),
                    px(ix + 1, iy),
                    px(ix, iy + 1),
                    px(ix + 1, iy + 1),
                );
                for c in 0..4 {
                    let top = p00[c] * (256 - ax) + p10[c] * ax;
                    let bottom = p01[c] * (256 - ax) + p11[c] * ax;
                    o[c] = ((top * (256 - ay) + bottom * ay + 32_768) >> 16) as u8;
                }
            } else {
                let tent = |d: f64, r: f64| (1.0 - d.abs() / r).max(0.0);
                let (xl, xh) = ((sx - rx).floor() as i64 + 1, (sx + rx).ceil() as i64 - 1);
                let (yl, yh) = ((sy - ry).floor() as i64 + 1, (sy + ry).ceil() as i64 - 1);
                let (mut tx, mut ty) = (0.0, 0.0);
                for i in xl..=xh {
                    tx += tent(i as f64 - sx, rx);
                }
                for j in yl..=yh {
                    ty += tent(j as f64 - sy, ry);
                }
                if !(tx > 0.0 && ty > 0.0) {
                    continue;
                }
                let mut acc = [0.0f64; 4];
                for j in yl.max(0)..=yh.min(h as i64 - 1) {
                    let wy = tent(j as f64 - sy, ry);
                    for i in xl.max(0)..=xh.min(w as i64 - 1) {
                        let wt = tent(i as f64 - sx, rx) * wy;
                        let p = px(i, j);
                        for c in 0..4 {
                            acc[c] += wt * f64::from(p[c]);
                        }
                    }
                }
                let a = (acc[3] / (tx * ty) + 0.5).floor().clamp(0.0, 255.0);
                o[3] = a as u8;
                for c in 0..3 {
                    o[c] = (acc[c] / (tx * ty) + 0.5).floor().clamp(0.0, a) as u8;
                }
            }
        }
    }
}

/// The two numbers of one pass of an extended box (Gwosdek et al., 2011): a box of radius `r`
/// with the next sample on each side weighed `alpha`, whose variance is `v`. Three passes make
/// a Gaussian of variance `3 v`, and the variance follows `v` without steps.
fn extended_box(v: f64) -> (usize, f32) {
    let v = v.max(0.0);
    let r = (((1.0 + 12.0 * v).sqrt() - 1.0) / 2.0).floor().max(0.0);
    let rr = r * (r + 1.0) / 3.0;
    let alpha = (2.0 * r + 1.0) * (v - rr) / (2.0 * ((r + 1.0) * (r + 1.0) - v));
    (r as usize, alpha.clamp(0.0, 1.0) as f32)
}

/// Rows of a picture turned into lanes at once, for the taps of a Gaussian across.
const STRIP: usize = 64;

/// The arithmetic of a pass of an extended box (radius, weight of the two ends, one over the
/// total weight): one output `o` from the first sample of its window `lo` and the last `hi`,
/// then the running sum `s` moved on by one (`old` leaves it).
#[inline(always)]
fn box_step(
    o: &mut [f32; 4],
    s: &mut [f32; 4],
    (lo, old, hi): ([f32; 4], [f32; 4], [f32; 4]),
    alpha: f32,
    inv: f32,
) {
    for c in 0..4 {
        o[c] = (s[c] + alpha * (lo[c] + hi[c])) * inv;
        s[c] += hi[c] - old[c];
    }
}

/// The sum of `v`, in order.
fn sum_of<'v>(s: &mut [[f32; 4]], v: impl Iterator<Item = &'v [[f32; 4]]>) {
    s.fill([0.0; 4]);
    for line in v {
        for (s, p) in s.iter_mut().zip(line) {
            for c in 0..4 {
                s[c] += p[c];
            }
        }
    }
}

/// Three passes of an extended box of radius `r` along one line: `src` is the line lengthened
/// by `3 (r + 1)` samples at each end, each pass shortens it by `r + 1` at each end, and the
/// third lands in `out`. One sweep: the three running sums are independent, so their additions
/// overlap; each pass adds and takes in the same order as it would alone.
fn box3_line(
    src: &[[f32; 4]],
    (r, alpha, inv): (usize, f32, f32),
    out: &mut [[f32; 4]],
    [p1, p2]: &mut [Vec<[f32; 4]>; 2],
) {
    let (reach, len) = (r + 1, out.len());
    let span = 2 * reach;
    let (p1, p2) = (room(p1, len + 4 * reach), room(p2, len + 2 * reach));
    let mut sums = [[0.0f32; 4]; 3];
    sum_of(&mut sums[..1], src[1..=2 * r + 1].chunks(1));
    let [mut s1, mut s2, mut s3] = sums;
    for i in 0..len + 4 * reach {
        box_step(
            &mut p1[i],
            &mut s1,
            (src[i], src[i + 1], src[i + span]),
            alpha,
            inv,
        );
        if i == 2 * r + 1 {
            let mut s = [[0.0f32; 4]];
            sum_of(&mut s, p1[1..=2 * r + 1].chunks(1));
            s2 = s[0];
        }
        let Some(j) = i.checked_sub(span) else {
            continue;
        };
        box_step(&mut p2[j], &mut s2, (p1[j], p1[j + 1], p1[i]), alpha, inv);
        if j == 2 * r + 1 {
            let mut s = [[0.0f32; 4]];
            sum_of(&mut s, p2[1..=2 * r + 1].chunks(1));
            s3 = s[0];
        }
        let Some(k) = j.checked_sub(span) else {
            continue;
        };
        box_step(&mut out[k], &mut s3, (p2[k], p2[k + 1], p2[j]), alpha, inv);
    }
}

/// The rows of a pass down: row `i` of the source lengthened at both ends, and where each row
/// of the result goes.
type Rows<'s> = &'s dyn Fn(usize) -> &'s [[f32; 4]];
type Sink<'s> = &'s mut dyn FnMut(usize, &[[f32; 4]]);
/// The pass across of a blur (from the picture into the floats), and the pass down.
type Across<'p> = &'p dyn Fn(&mut [[f32; 4]], &Ends, &mut Floats);
type Down<'p> = &'p dyn Fn(Rows, Sink, &mut Floats);

/// [`box3_line`] down `len` rows of `lanes` lanes at once; only the rows of the first two passes
/// that the next pass still needs are kept.
fn box3_rows(
    src: Rows,
    (lanes, len): (usize, usize),
    k: (usize, f32, f32),
    out: Sink,
    f: &mut Floats,
) {
    let (r, alpha, inv) = k;
    let reach = r + 1;
    let span = 2 * reach;
    let cap = span + 1;
    let [r1, r2] = &mut f.rings;
    let (r1, r2) = (room(r1, cap * lanes), room(r2, cap * lanes));
    let [s1, s2, s3] = &mut f.sums;
    let (s1, s2, s3) = (room(s1, lanes), room(s2, lanes), room(s3, lanes));
    let tmp = room(&mut f.row, lanes);
    let ring = |i: usize| (i % cap) * lanes..(i % cap + 1) * lanes;
    let step = |o: &mut [[f32; 4]],
                s: &mut [[f32; 4]],
                lo: &[[f32; 4]],
                old: &[[f32; 4]],
                hi: &[[f32; 4]]| {
        for ((((o, s), lo), old), hi) in o.iter_mut().zip(s.iter_mut()).zip(lo).zip(old).zip(hi) {
            box_step(o, s, (*lo, *old, *hi), alpha, inv);
        }
    };
    let inner = 1..=2 * r + 1;
    sum_of(s1, inner.clone().map(src));
    for i in 0..len + 4 * reach {
        step(&mut r1[ring(i)], s1, src(i), src(i + 1), src(i + span));
        if i == 2 * r + 1 {
            sum_of(s2, inner.clone().map(|k| &r1[ring(k)]));
        }
        let Some(j) = i.checked_sub(span) else {
            continue;
        };
        step(
            &mut r2[ring(j)],
            s2,
            &r1[ring(j)],
            &r1[ring(j + 1)],
            &r1[ring(i)],
        );
        if j == 2 * r + 1 {
            sum_of(s3, inner.clone().map(|k| &r2[ring(k)]));
        }
        let Some(k) = j.checked_sub(span) else {
            continue;
        };
        step(tmp, s3, &r2[ring(k)], &r2[ring(k + 1)], &r2[ring(j)]);
        out(k, tmp);
    }
}

/// A sampled Gaussian (weights `wt` from the middle out) down `len` rows of `lanes` lanes.
fn taps_rows(
    src: Rows,
    (lanes, len): (usize, usize),
    wt: &[f32],
    out: Sink,
    row: &mut Vec<[f32; 4]>,
) {
    let r = wt.len() - 1;
    let o = room(row, lanes);
    for j in 0..len {
        for (o, p) in o.iter_mut().zip(src(j + r)) {
            *o = p.map(|v| v * wt[0]);
        }
        for (k, &wk) in wt.iter().enumerate().skip(1) {
            for ((o, x), y) in o.iter_mut().zip(src(j + r - k)).zip(src(j + r + k)) {
                for c in 0..4 {
                    o[c] += wk * (x[c] + y[c]);
                }
            }
        }
        out(j, o);
    }
}

/// Where a blur reads the picture and leaves the result: in the floats themselves, or in the
/// bytes of the layer (`at` the corner of the floats' area, in a frame `w` wide).
enum Ends<'a> {
    Floats,
    Bytes {
        px: &'a mut [u8],
        w: usize,
        at: (usize, usize),
    },
}

impl Ends<'_> {
    /// Row `y` of the picture (`out.len()` wide) as floats.
    fn read(&self, img: &[[f32; 4]], y: usize, out: &mut [[f32; 4]]) {
        let n = out.len();
        match self {
            Ends::Floats => out.copy_from_slice(&img[y * n..(y + 1) * n]),
            Ends::Bytes { px, w, at } => {
                let from = ((at.1 + y) * w + at.0) * 4;
                for (o, p) in out
                    .iter_mut()
                    .zip(px[from..from + n * 4].as_chunks::<4>().0)
                {
                    *o = p.map(f32::from);
                }
            }
        }
    }
}

/// The two directions of a blur on `img` (`n` x `m`): `across` makes each row of the result
/// from the picture (read through `ends`) into `img`; then each column goes down through `down`
/// (padded by `pad` rows at each end), and the result lands where `ends` says.
fn both_ways(
    img: &mut [[f32; 4]],
    (n, m): (usize, usize),
    pad: usize,
    f: &mut Floats,
    across: Across,
    down: Down,
    mut ends: Ends,
) {
    across(img, &ends, f);
    let floats = matches!(ends, Ends::Floats);
    {
        let img = &*img;
        let src = |i: usize| {
            let y = i.saturating_sub(pad).min(m - 1);
            &img[y * n..(y + 1) * n]
        };
        match &mut ends {
            Ends::Floats => {
                let mut b = std::mem::take(&mut f.b);
                let res = room(&mut b, n * m);
                down(
                    &src,
                    &mut |y, row| res[y * n..(y + 1) * n].copy_from_slice(row),
                    f,
                );
                f.b = b;
            }
            Ends::Bytes { px, w, at } => {
                let (w, at) = (*w, *at);
                let mut put = |y: usize, row: &[[f32; 4]]| {
                    let from = ((at.1 + y) * w + at.0) * 4;
                    let bytes = px[from..from + n * 4].as_chunks_mut::<4>().0;
                    for (o, v) in bytes.iter_mut().zip(row) {
                        *o = to_bytes(*v);
                    }
                };
                down(&src, &mut put, f);
            }
        }
    }
    if floats {
        img.copy_from_slice(&f.b[..n * m]);
    }
}

/// Three passes of an extended box across each row and down each column of `img` (`n` x `m`),
/// as if its edge samples went on without end: each line is lengthened by what the three passes
/// reach before them, so that every pass sees what it would see on an endless picture.
fn box3(img: &mut [[f32; 4]], n: usize, m: usize, sigma: f64, f: &mut Floats, ends: Ends) {
    let (r, alpha) = extended_box(sigma * sigma / 3.0);
    if r == 0 && alpha <= 0.0 {
        return;
    }
    let inv = 1.0 / (2.0 * r as f32 + 1.0 + 2.0 * alpha);
    let k = (r, alpha, inv);
    let pad = 3 * (r + 1);
    let across = |img: &mut [[f32; 4]], ends: &Ends, f: &mut Floats| {
        let mut line = std::mem::take(&mut f.line);
        let padded = room(&mut line, n + 2 * pad);
        for y in 0..m {
            ends.read(img, y, &mut padded[pad..pad + n]);
            let (first, last) = (padded[pad], padded[pad + n - 1]);
            padded[..pad].fill(first);
            padded[pad + n..].fill(last);
            box3_line(padded, k, &mut img[y * n..(y + 1) * n], &mut f.rings);
        }
        f.line = line;
    };
    let down = |src: Rows, out: Sink, f: &mut Floats| box3_rows(src, (n, m), k, out, f);
    both_ways(img, (n, m), pad, f, &across, &down, ends);
}

/// A float pixel to bytes: rounded, colour at most alpha.
#[inline]
fn to_bytes(v: [f32; 4]) -> [u8; 4] {
    let a = (v[3] + 0.5).clamp(0.0, 255.0) as u8;
    let c = |x: f32| ((x + 0.5).clamp(0.0, 255.0) as u8).min(a);
    [c(v[0]), c(v[1]), c(v[2]), a]
}

/// A blur of up to this standard deviation (output pixels) is a sampled Gaussian, tap by tap.
const TAPS_UP_TO: f64 = 2.0;
/// From this one on it is three extended boxes, whose cost does not grow with the radius. In
/// between, the two are mixed, so that a radius that changes changes the picture smoothly.
const BOXES_FROM: f64 = 3.0;
/// The boxes work on the picture halved as often as keeps the deviation at least this many of
/// its pixels: each halving costs a quarter, and what it changes stays below what 8 bits show.
const LOW_SIGMA: f64 = 4.0;

/// The floats of the pixels of `x0..x1` x `y0..y1`.
fn floats_of(
    px: &[u8],
    w: usize,
    (x0, x1, y0, y1): (usize, usize, usize, usize),
    img: &mut Vec<[f32; 4]>,
) {
    img.clear();
    img.reserve((x1 - x0) * (y1 - y0));
    for y in y0..y1 {
        let row = &px[(y * w + x0) * 4..(y * w + x1) * 4];
        img.extend(row.as_chunks::<4>().0.iter().map(|p| p.map(f32::from)));
    }
}

/// Floats back into the pixels of `x0..x1` x `y0..y1`.
fn bytes_of(
    img: &[[f32; 4]],
    px: &mut [u8],
    w: usize,
    (x0, x1, y0, y1): (usize, usize, usize, usize),
) {
    for (y, line) in (y0..y1).zip(img.chunks_exact(x1 - x0)) {
        let row = &mut px[(y * w + x0) * 4..(y * w + x1) * 4];
        for (o, v) in row.as_chunks_mut::<4>().0.iter_mut().zip(line) {
            *o = to_bytes(*v);
        }
    }
}

/// A sampled Gaussian of `sigma` across the rows and down the columns of `img` (`n` x `m`),
/// samples beyond the edges repeating them. Across, the rows of a strip are turned into lanes,
/// so that each tap is one sweep over them.
fn gauss(img: &mut [[f32; 4]], n: usize, m: usize, sigma: f64, f: &mut Floats, ends: Ends) {
    let r = (3.5 * sigma).ceil() as usize;
    let raw: Vec<f64> = (0..=r)
        .map(|k| libm::exp(-((k * k) as f64) / (2.0 * sigma * sigma)))
        .collect();
    let total = raw[0] + 2.0 * raw[1..].iter().sum::<f64>();
    let wt: Vec<f32> = raw.iter().map(|v| (v / total) as f32).collect();
    let across = |img: &mut [[f32; 4]], ends: &Ends, f: &mut Floats| {
        let (mut a, mut line) = (std::mem::take(&mut f.a), std::mem::take(&mut f.line));
        for y0 in (0..m).step_by(STRIP) {
            let lanes = STRIP.min(m - y0);
            let a = room(&mut a, (n + 2 * r) * lanes);
            let line = room(&mut line, n);
            for l in 0..lanes {
                ends.read(img, y0 + l, line);
                let at = |x: usize| x * lanes + l;
                for x in 0..r {
                    a[at(x)] = line[0];
                    a[at(r + n + x)] = line[n - 1];
                }
                for (x, v) in line.iter().enumerate() {
                    a[at(r + x)] = *v;
                }
            }
            let a = &*a;
            let src = |i: usize| &a[i * lanes..(i + 1) * lanes];
            let mut put = |x: usize, row: &[[f32; 4]]| {
                for (l, v) in row.iter().enumerate() {
                    img[(y0 + l) * n + x] = *v;
                }
            };
            taps_rows(&src, (lanes, n), &wt, &mut put, &mut f.row);
        }
        f.a = a;
        f.line = line;
    };
    let down = |src: Rows, out: Sink, f: &mut Floats| taps_rows(src, (n, m), &wt, out, &mut f.row);
    both_ways(img, (n, m), r, f, &across, &down, ends);
}

/// Gaussian blur of standard deviation `sigma` (output pixels) inside `d`: samples beyond its
/// edges repeat them, and what lies outside it stays as it is.
pub(crate) fn blur(px: &mut [u8], (w, h): (u32, u32), sigma: f64, d: Rect, f: &mut Floats) {
    if sigma.is_nan() || sigma <= 0.0 {
        return;
    }
    let (wu, hu) = (w as usize, h as usize);
    let area = span(d, wu, hu);
    let (x0, x1, y0, y1) = area;
    let (dw, dh) = (x1 - x0, y1 - y0);
    if dw == 0 || dh == 0 {
        return;
    }
    let mut k = 0u32;
    while k < 12 && sigma / f64::from(1u32 << (k + 1)) >= LOW_SIGMA {
        k += 1;
    }
    let mut img = std::mem::take(&mut f.img);
    if k == 0 {
        let bytes = Ends::Bytes {
            px,
            w: wu,
            at: (x0, y0),
        };
        if sigma <= TAPS_UP_TO {
            gauss(room(&mut img, dw * dh), dw, dh, sigma, f, bytes);
        } else if sigma >= BOXES_FROM {
            box3(room(&mut img, dw * dh), dw, dh, sigma, f, bytes);
        } else {
            floats_of(px, wu, area, &mut img);
            let mut boxed = img.clone();
            box3(&mut boxed, dw, dh, sigma, f, Ends::Floats);
            gauss(&mut img, dw, dh, sigma, f, Ends::Floats);
            let t = ((sigma - TAPS_UP_TO) / (BOXES_FROM - TAPS_UP_TO)) as f32;
            for (a, b) in img.iter_mut().zip(&boxed) {
                for c in 0..4 {
                    a[c] += (b[c] - a[c]) * t;
                }
            }
            bytes_of(&img, px, wu, area);
        }
        f.img = img;
        return;
    }
    let step = 1usize << k;
    let (lw, lh) = (dw.div_ceil(step), dh.div_ceil(step));
    // Blocks of step x step pixels, and around them one block more on each side: the picture's
    // edges repeated, as the boxes at full size see them.
    let (pw, ph) = (lw + 2, lh + 2);
    img.clear();
    img.resize(pw * ph, [0.0; 4]);
    // Sums of at most 4096 x 4096 samples of 255 fit in 32 bits.
    let pixel = |x: usize, y: usize| {
        let i = (y * wu + x) * 4;
        [px[i], px[i + 1], px[i + 2], px[i + 3]].map(u32::from)
    };
    let add = |a: &mut [u32; 4], p: [u32; 4], n: u32| {
        for c in 0..4 {
            a[c] += n * p[c];
        }
    };
    let mean = |a: [u32; 4], n: usize| a.map(|v| v as f32 / n as f32);
    let missing = (lw * step - dw) as u32;
    let mut acc = vec![[0u32; 4]; lw];
    for by in 0..lh {
        acc.fill([0; 4]);
        let (mut left, mut right) = ([0u32; 4], [0u32; 4]);
        for i in 0..step {
            let y = (y0 + by * step + i).min(y1 - 1);
            let row = &px[(y * wu + x0) * 4..(y * wu + x1) * 4];
            for (a, block) in acc.iter_mut().zip(row.as_chunks::<4>().0.chunks(step)) {
                let mut s = [0u32; 4];
                for p in block {
                    for c in 0..4 {
                        s[c] += u32::from(p[c]);
                    }
                }
                add(a, s, 1);
            }
            add(&mut acc[lw - 1], pixel(x1 - 1, y), missing);
            add(&mut left, pixel(x0, y), 1);
            add(&mut right, pixel(x1 - 1, y), 1);
        }
        let line = &mut img[(by + 1) * pw..(by + 2) * pw];
        for (o, a) in line[1..=lw].iter_mut().zip(&acc) {
            *o = mean(*a, step * step);
        }
        line[0] = mean(left, step);
        line[pw - 1] = mean(right, step);
    }
    for bx in 0..lw {
        let (mut top, mut bottom) = ([0u32; 4], [0u32; 4]);
        for i in 0..step {
            let x = (x0 + bx * step + i).min(x1 - 1);
            add(&mut top, pixel(x, y0), 1);
            add(&mut bottom, pixel(x, y1 - 1), 1);
        }
        img[bx + 1] = mean(top, step);
        img[(ph - 1) * pw + bx + 1] = mean(bottom, step);
    }
    img[0] = mean(pixel(x0, y0), 1);
    img[pw - 1] = mean(pixel(x1 - 1, y0), 1);
    img[(ph - 1) * pw] = mean(pixel(x0, y1 - 1), 1);
    img[ph * pw - 1] = mean(pixel(x1 - 1, y1 - 1), 1);
    // The blur this size needs: the halving (a box of `step`) and the way back (a tent of
    // half-width `step`) blur too.
    let q = (step * step) as f64;
    let var = (sigma * sigma - (q - 1.0) / 12.0) / q - 1.0 / 6.0;
    if var > 0.0 {
        box3(&mut img, pw, ph, var.sqrt(), f, Ends::Floats);
    }
    // Up: bilinear from the centres of the blocks (the first is the margin).
    let at = |i: usize| {
        let v = (i as f64 + 0.5) / step as f64 + 0.5;
        let lo = v.floor() as usize;
        (lo, lo + 1, (v - lo as f64) as f32)
    };
    let cols: Vec<(usize, usize, f32)> = (0..dw).map(at).collect();
    let mut line = vec![[0.0f32; 4]; pw];
    for y in 0..dh {
        let (j0, j1, g) = at(y);
        let (r0, r1) = (&img[j0 * pw..(j0 + 1) * pw], &img[j1 * pw..(j1 + 1) * pw]);
        for (o, (a, b)) in line.iter_mut().zip(r0.iter().zip(r1)) {
            for c in 0..4 {
                o[c] = a[c] + (b[c] - a[c]) * g;
            }
        }
        let row = &mut px[((y0 + y) * wu + x0) * 4..((y0 + y) * wu + x1) * 4];
        for (o, &(i0, i1, t)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            let (a, b) = (line[i0], line[i1]);
            let mut v = [0.0f32; 4];
            for c in 0..4 {
                v[c] = a[c] + (b[c] - a[c]) * t;
            }
            *o = to_bytes(v);
        }
    }
    f.img = img;
}

/// Unsharp mask: each pixel plus `amount` times its difference from a blur of `sigma`, inside
/// `d` (edges as for [`blur`]). `copy` is a buffer of the layer's size.
pub(crate) fn sharpen(
    px: &mut [u8],
    size: (u32, u32),
    amount: f64,
    sigma: f64,
    d: Rect,
    copy: &mut Vec<u8>,
    f: &mut Floats,
) {
    if !(amount > 0.0 && sigma > 0.0) {
        return;
    }
    copy.clear();
    copy.extend_from_slice(px);
    blur(copy, size, sigma, d, f);
    let (w, h) = (size.0 as usize, size.1 as usize);
    let (x0, x1, y0, y1) = span(d, w, h);
    let k = amount as f32;
    for y in y0..y1 {
        let at = (y * w + x0) * 4..(y * w + x1) * 4;
        let soft = &copy[at.clone()];
        let row = &mut px[at];
        for (p, s) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(soft.as_chunks::<4>().0)
        {
            let mut v = [0.0f32; 4];
            for c in 0..4 {
                let (a, b) = (f32::from(p[c]), f32::from(s[c]));
                v[c] = a + k * (a - b);
            }
            *p = to_bytes(v);
        }
    }
}

/// Moves the red, green and blue of `px` by `offsets` (output pixels, bilinear in 1/256 of a
/// pixel), each with its own alpha; the result is as opaque as the most opaque of the three.
/// Inside `d` only, samples beyond its edges repeating them.
pub(crate) fn shift(
    px: &mut [u8],
    (w, h): (u32, u32),
    offsets: [[f64; 2]; 3],
    d: Rect,
    copy: &mut Vec<u8>,
) {
    let (w, h) = (w as usize, h as usize);
    let (x0, x1, y0, y1) = span(d, w, h);
    if x0 >= x1 || y0 >= y1 || offsets.iter().all(|o| *o == [0.0, 0.0]) {
        return;
    }
    copy.clear();
    copy.extend_from_slice(px);
    // For each channel and index: the two samples and the weight of the second, in 1/256.
    let taps = |o: f64, n0: usize, n1: usize| -> Vec<(usize, usize, u32)> {
        (n0..n1)
            .map(|i| {
                let s = (i as f64 - o).clamp(n0 as f64, (n1 - 1) as f64);
                let lo = s.floor();
                let t = ((s - lo) * 256.0).round() as u32;
                let lo = lo as usize;
                (lo, (lo + 1).min(n1 - 1), t)
            })
            .collect()
    };
    let cols: Vec<_> = offsets.iter().map(|o| taps(o[0], x0, x1)).collect();
    let rows: Vec<_> = offsets.iter().map(|o| taps(o[1], y0, y1)).collect();
    let row = |y: usize| &copy[y * w * 4..(y + 1) * w * 4];
    // An opaque picture stays opaque: its alpha need not be sampled.
    let opaque = (y0..y1).all(|y| {
        row(y)[x0 * 4..x1 * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[3] == 255)
    });
    let mut line = vec![[0u32; 4]; x1 - x0];
    for y in y0..y1 {
        for o in &mut line {
            o[3] = if opaque { 255 } else { 0 };
        }
        for ch in 0..3 {
            let (j0, j1, ty) = rows[ch][y - y0];
            let (r0, r1) = (row(j0), row(j1));
            for (o, &(i0, i1, tx)) in line.iter_mut().zip(&cols[ch]) {
                let across = |r: &[u8], c: usize| {
                    u32::from(r[i0 * 4 + c]) * (256 - tx) + u32::from(r[i1 * 4 + c]) * tx
                };
                // Bilinear in 1/256; on a whole row (ty = 0) the second row weighs nothing.
                let sample = |c: usize| {
                    if ty == 0 {
                        (across(r0, c) + 128) >> 8
                    } else {
                        (across(r0, c) * (256 - ty) + across(r1, c) * ty + 32_768) >> 16
                    }
                };
                o[ch] = sample(ch);
                if !opaque {
                    o[3] = o[3].max(sample(3));
                }
            }
        }
        let out = &mut px[(y * w + x0) * 4..(y * w + x1) * 4];
        for (p, o) in out.as_chunks_mut::<4>().0.iter_mut().zip(&line) {
            let a = o[3];
            *p = [o[0].min(a), o[1].min(a), o[2].min(a), a].map(|v| v as u8);
        }
    }
}

/// The mean of square blocks of side `size` (output pixels) inside `d`, one block centred on
/// `centre`, so that a size that grows does not slide the blocks.
pub(crate) fn pixelate(px: &mut [u8], (w, h): (u32, u32), size: f64, centre: [f64; 2], d: Rect) {
    if size.is_nan() || size <= 1.0 {
        return;
    }
    let (w, h) = (w as usize, h as usize);
    let (x0, x1, y0, y1) = span(d, w, h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // Blocks of each column and row, as runs.
    let block = |i: usize, c: f64| ((i as f64 + 0.5 - c) / size + 0.5).floor() as i64;
    let runs = |n0: usize, n1: usize, c: f64| {
        let mut out: Vec<(usize, usize)> = Vec::new();
        let mut start = n0;
        for i in n0 + 1..=n1 {
            if i == n1 || block(i, c) != block(start, c) {
                out.push((start, i));
                start = i;
            }
        }
        out
    };
    let cols = runs(x0, x1, centre[0]);
    let rows = runs(y0, y1, centre[1]);
    let mut sums = vec![[0u32; 4]; cols.len()];
    for &(r0, r1) in &rows {
        sums.fill([0; 4]);
        for y in r0..r1 {
            for (s, &(c0, c1)) in sums.iter_mut().zip(&cols) {
                for p in px[(y * w + c0) * 4..(y * w + c1) * 4].as_chunks::<4>().0 {
                    for c in 0..4 {
                        s[c] += u32::from(p[c]);
                    }
                }
            }
        }
        for (s, &(c0, c1)) in sums.iter().zip(&cols) {
            let n = ((c1 - c0) * (r1 - r0)) as u32;
            let mean = s.map(|v| ((v + n / 2) / n) as u8);
            for y in r0..r1 {
                for p in px[(y * w + c0) * 4..(y * w + c1) * 4]
                    .as_chunks_mut::<4>()
                    .0
                {
                    *p = mean;
                }
            }
        }
    }
}

/// Darker towards the corners of `quad`: by `amount` at the corners, from nothing inside `size`
/// (a fraction of the way from the centre to a corner), along a smooth curve.
pub(crate) fn vignette(px: &mut [u8], (w, _): (u32, u32), amount: f64, size: f64, quad: &Quad) {
    let Some(local) = quad.local() else { return };
    if amount.is_nan() || amount <= 0.0 {
        return;
    }
    let w = w as usize;
    let edge = (1.0 - size).max(1e-6) as f32;
    let (size, amount) = (size as f32, amount as f32);
    for (y, row) in px.chunks_exact_mut(w * 4).enumerate() {
        for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if p[3] == 0 {
                continue;
            }
            let [s, t] = local.apply([x as f64 + 0.5, y as f64 + 0.5]);
            let d = (((s * s + t * t) / 2.0) as f32).sqrt();
            if d <= size {
                continue;
            }
            let k = ((d - size) / edge).min(1.0);
            let k = 1.0 - amount * k * k * (3.0 - 2.0 * k);
            for v in &mut p[..3] {
                *v = (f32::from(*v) * k + 0.5) as u8;
            }
        }
    }
}

/// A hash of three numbers (SplitMix64's mixing, twice).
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Noise of one cell, -65535..=65535, more often near 0 (the sum of two uniform numbers).
fn cell_noise(seed: u64, x: i64, y: i64) -> i32 {
    let h = mix(seed ^ mix((x as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ mix(y as u64)));
    (h & 0xffff) as i32 + ((h >> 16) & 0xffff) as i32 - 65_535
}

/// Luminance noise inside `d`: each pixel of the frame lies in a cell of side `cell` frame
/// pixels whose noise comes from a hash of `seed` and the cell; a pixel of a smaller picture
/// takes the mean of the frame's pixels it covers (`k`: output pixels per frame pixel). Red,
/// green and blue move together, by up to `amount` times half the range.
#[allow(clippy::too_many_arguments)]
pub(crate) fn grain(
    px: &mut [u8],
    (w, h): (u32, u32),
    amount: f64,
    cell: f64,
    seed: f64,
    k: (f64, f64),
    d: Rect,
) {
    if amount.is_nan() || amount <= 0.0 {
        return;
    }
    let (w, h) = (w as usize, h as usize);
    let (x0, x1, y0, y1) = span(d, w, h);
    let seed = (seed + 0.0).to_bits();
    let cell = cell.max(1.0);
    // The frame's pixels each output pixel covers, as their cells.
    let cells = |i: usize, k: f64| -> Vec<i64> {
        let lo = ((i as f64) / k - 0.5).ceil() as i64;
        let hi = ((i as f64 + 1.0) / k - 0.5).ceil() as i64;
        let (lo, hi) = (lo, hi.max(lo + 1));
        (lo..hi).map(|f| (f as f64 / cell).floor() as i64).collect()
    };
    let cols: Vec<Vec<i64>> = (x0..x1).map(|x| cells(x, k.0)).collect();
    let rows: Vec<Vec<i64>> = (y0..y1).map(|y| cells(y, k.1)).collect();
    let scale = (amount * 128.0 / 65_535.0) as f32;
    for (y, ry) in (y0..y1).zip(&rows) {
        let row = &mut px[(y * w + x0) * 4..(y * w + x1) * 4];
        for (p, cx) in row.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            if p[3] == 0 {
                continue;
            }
            let mut sum = 0i64;
            for &j in ry {
                for &i in cx {
                    sum += i64::from(cell_noise(seed, i, j));
                }
            }
            let n = (ry.len() * cx.len()) as f32;
            let a = f32::from(p[3]);
            let delta = sum as f32 / n * scale * a / 255.0;
            for v in &mut p[..3] {
                *v = (f32::from(*v) + delta + 0.5).clamp(0.0, a) as u8;
            }
        }
    }
}

/// `B(Cb, Cs)` of a separable blend mode, on straight values 0..1.
fn mode(m: Blend, b: f32, s: f32) -> f32 {
    let multiply = |b: f32, s: f32| b * s;
    let screen = |b: f32, s: f32| b + s - b * s;
    let hard = |b: f32, s: f32| {
        if s <= 0.5 {
            multiply(b, 2.0 * s)
        } else {
            screen(b, 2.0 * s - 1.0)
        }
    };
    match m {
        Blend::Normal => s,
        Blend::Multiply => multiply(b, s),
        Blend::Screen => screen(b, s),
        Blend::Overlay => hard(s, b),
        Blend::Darken => b.min(s),
        Blend::Lighten => b.max(s),
        Blend::Add => (b + s).min(1.0),
        Blend::SoftLight => {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }
        Blend::HardLight => hard(b, s),
        Blend::Difference => (b - s).abs(),
        Blend::Exclusion => b + s - 2.0 * b * s,
        Blend::ColorDodge => {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }
        Blend::ColorBurn => {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }
    }
}

/// Lays premultiplied `src`, times `k` / 65536, over `dst` in the blend mode `m`, by the general
/// formula of the W3C's Compositing and Blending: `co = cs (1 - ab) + cb (1 - as) + as ab
/// B(Cb, Cs)`, `ao = as + ab (1 - as)`. `first`: `dst` is empty.
pub(crate) fn blend(dst: &mut [u8], src: &[u8], k: u32, m: Blend, first: bool) {
    let pairs = dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0);
    for (d, s) in pairs {
        let s = s.map(|c| ((u32::from(c) * k + 32_768) >> 16) as u8);
        if first {
            *d = s;
            continue;
        }
        if s[3] == 0 {
            continue;
        }
        if d[3] == 0 {
            *d = s;
            continue;
        }
        let (sa, ba) = (f32::from(s[3]) / 255.0, f32::from(d[3]) / 255.0);
        let mut v = [0.0f32; 4];
        for c in 0..3 {
            let (cs, cb) = (f32::from(s[c]) / 255.0, f32::from(d[c]) / 255.0);
            let b = mode(m, (cb / ba).min(1.0), (cs / sa).min(1.0));
            v[c] = (cs * (1.0 - ba) + cb * (1.0 - sa) + sa * ba * b) * 255.0;
        }
        v[3] = (sa + ba - sa * ba) * 255.0;
        *d = to_bytes(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extended_box_has_the_variance_asked_for() {
        for v in [0.0, 0.1, 0.33, 0.5, 1.0, 2.0, 2.7, 5.0, 11.3] {
            let (r, a) = extended_box(v);
            let (r, a) = (r as f64, f64::from(a));
            let got = (r * (r + 1.0) * (2.0 * r + 1.0) / 3.0 + 2.0 * a * (r + 1.0) * (r + 1.0))
                / (2.0 * r + 1.0 + 2.0 * a);
            assert!((got - v).abs() < 1e-5, "{v}: {got}");
        }
    }

    #[test]
    fn taps_of_a_whole_pixel_move_copy() {
        let mut t = Taps::default();
        t.build(8, 8, 1.0, 3.0, false);
        for o in 3..8 {
            let (a, b) = t.range[o];
            assert_eq!(&t.weights[a as usize..b as usize], &[16_384], "{o}");
            assert_eq!(t.first[o], o - 3);
        }
        // Halfway: two halves.
        t.build(4, 4, 1.0, 0.5, false);
        let (a, b) = t.range[1];
        assert_eq!(&t.weights[a as usize..b as usize], &[8_192, 8_192]);
    }

    #[test]
    fn quarter_turns_are_exact() {
        assert_eq!(sin_cos(90.0), (1.0, 0.0));
        assert_eq!(sin_cos(-90.0), (-1.0, 0.0));
        assert_eq!(sin_cos(720.0), (0.0, 1.0));
    }

    #[test]
    fn blend_modes_meet_the_w3c_values() {
        // Opaque grey 0.5 over opaque 0.25: multiply 0.125, screen 0.625, difference 0.25.
        for (m, want) in [
            (Blend::Multiply, 32u8),
            (Blend::Screen, 159),
            (Blend::Difference, 64),
            (Blend::Lighten, 128),
            (Blend::Darken, 64),
            (Blend::Add, 191),
        ] {
            let mut d = [64u8, 64, 64, 255];
            blend(&mut d, &[128, 128, 128, 255], 65_536, m, false);
            assert!(
                (i32::from(d[0]) - i32::from(want)).abs() <= 1,
                "{m:?}: {d:?}"
            );
            assert_eq!(d[3], 255);
        }
        // Over nothing every mode is the source.
        let mut d = [0u8; 4];
        blend(&mut d, &[100, 50, 25, 200], 65_536, Blend::Multiply, false);
        assert_eq!(d, [100, 50, 25, 200]);
    }

    /// A canvas of `w` x `h` from a function of the pixel.
    fn canvas(w: usize, h: usize, f: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&f(x, y));
            }
        }
        out
    }

    fn at(px: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * w + x) * 4;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    }

    /// Opaque pseudo-random pixels.
    fn noise(w: usize, h: usize, seed: u64) -> Vec<u8> {
        canvas(w, h, |x, y| {
            let v = mix(seed ^ mix((x * 7919 + y * 104_729) as u64));
            [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255]
        })
    }

    fn translate(x: f64, y: f64) -> Affine {
        Affine {
            e: x,
            f: y,
            ..Affine::IDENTITY
        }
    }

    /// About the point `(cx, cy)`: scale, then a turn clockwise in degrees.
    fn about(cx: f64, cy: f64, sx: f64, sy: f64, deg: f64) -> Affine {
        let m = Move {
            scale: [sx, sy],
            rotate: deg,
            ..Move::default()
        };
        let q = Quad {
            c: [cx, cy],
            u: [1.0, 0.0],
            v: [0.0, 1.0],
        };
        transform_map(&m, &q, (1.0, 1.0)).1
    }

    fn moved(src: &[u8], size: (u32, u32), m: &Affine) -> Vec<u8> {
        let mut px = src.to_vec();
        resample(&mut px, size, m, &mut Scratch::default());
        px
    }

    #[test]
    fn a_move_by_whole_pixels_copies_them() {
        let (w, h) = (23, 17);
        let src = noise(w, h, 1);
        let out = moved(&src, (w as u32, h as u32), &translate(3.0, -2.0));
        for y in 0..h {
            for x in 0..w {
                let want = if x >= 3 && y + 2 < h {
                    at(&src, w, x - 3, y + 2)
                } else {
                    [0; 4]
                };
                assert_eq!(at(&out, w, x, y), want, "{x},{y}");
            }
        }
        // The identity copies everything.
        assert_eq!(moved(&src, (w as u32, h as u32), &Affine::IDENTITY), src);
    }

    #[test]
    fn a_move_by_part_of_a_pixel_mixes_neighbours_smoothly() {
        // Columns of 0 and 200: moving by a quarter pixel at a time changes values by quarters.
        let (w, h) = (16, 4);
        let src = canvas(w, h, |x, _| {
            if x < 8 {
                [0, 0, 0, 255]
            } else {
                [200, 200, 200, 255]
            }
        });
        for (dx, want) in [(0.25, 150), (0.5, 100), (0.75, 50)] {
            let out = moved(&src, (w as u32, h as u32), &translate(dx, 0.0));
            assert_eq!(at(&out, w, 8, 1), [want, want, want, 255], "{dx}");
            assert_eq!(at(&out, w, 9, 1)[0], 200);
            assert_eq!(at(&out, w, 7, 1)[0], 0);
        }
    }

    #[test]
    fn a_picture_made_smaller_is_not_aliased() {
        // A checkerboard of single pixels, a third of its size: grey, not black or white.
        let (w, h) = (96, 96);
        let src = canvas(w, h, |x, y| {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            [v, v, v, 255]
        });
        for m in [
            about(48.0, 48.0, 1.0 / 3.0, 1.0 / 3.0, 0.0),
            about(48.0, 48.0, 0.3, 0.3, 30.0),
        ] {
            let out = moved(&src, (w as u32, h as u32), &m);
            for y in 40..56 {
                for x in 40..56 {
                    let p = at(&out, w, x, y);
                    assert!((110..=146).contains(&p[0]) && p[3] == 255, "{x},{y}: {p:?}");
                }
            }
        }
    }

    #[test]
    fn quarter_turns_and_mirrors_move_pixels_exactly() {
        let (w, h) = (20, 20);
        let src = noise(w, h, 2);
        let out = moved(
            &src,
            (w as u32, h as u32),
            &about(10.0, 10.0, 1.0, 1.0, 90.0),
        );
        for y in 0..h {
            for x in 0..w {
                // Clockwise: the pixel at (x, y) comes from (y, w - 1 - x).
                assert_eq!(at(&out, w, x, y), at(&src, w, y, w - 1 - x), "{x},{y}");
            }
        }
        let out = moved(
            &src,
            (w as u32, h as u32),
            &about(10.0, 10.0, -1.0, 1.0, 0.0),
        );
        for y in 0..h {
            for x in 0..w {
                assert_eq!(at(&out, w, x, y), at(&src, w, w - 1 - x, y), "{x},{y}");
            }
        }
    }

    #[test]
    fn edges_of_a_moved_picture_do_not_darken() {
        // White on nothing, made smaller and turned: every pixel stays white, only less opaque.
        let (w, h) = (64, 64);
        let src = canvas(w, h, |x, y| {
            if (10..50).contains(&x) && (12..44).contains(&y) {
                [255; 4]
            } else {
                [0; 4]
            }
        });
        for m in [
            about(31.3, 29.8, 0.61, 0.43, 0.0),
            about(31.3, 29.8, 0.61, 0.43, 17.0),
            about(31.3, 29.8, 1.7, 1.3, 17.0),
        ] {
            let out = moved(&src, (w as u32, h as u32), &m);
            let mut partial = 0;
            for p in out.as_chunks::<4>().0 {
                assert!(p[0] == p[3] && p[1] == p[3] && p[2] == p[3], "{p:?}");
                partial += usize::from(p[3] > 0 && p[3] < 255);
            }
            assert!(partial > 10, "soft edges: {partial}");
        }
    }

    #[test]
    fn blur_is_a_gaussian_of_the_radius() {
        // A step from 0 to 255 blurred by the sampled Gaussian of the radius (which tends to
        // 255 Φ(x / σ)), on every path: taps, both mixed, boxes, boxes at half and smaller sizes.
        let (w, h) = (900usize, 6usize);
        let edge = 450usize;
        let src = canvas(
            w,
            h,
            |x, _| if x < edge { [0, 0, 0, 255] } else { [255; 4] },
        );
        let mut f = Floats::default();
        for sigma in [0.6, 1.0, 2.0, 2.5, 3.0, 5.0, 8.0, 12.5, 40.0, 100.0] {
            let mut px = src.clone();
            blur(
                &mut px,
                (w as u32, h as u32),
                sigma,
                Rect::full(w as u32, h as u32),
                &mut f,
            );
            let r = (6.0 * sigma).ceil() as i64;
            let g: Vec<f64> = (-r..=r)
                .map(|k| (-((k * k) as f64) / (2.0 * sigma * sigma)).exp())
                .collect();
            let total: f64 = g.iter().sum();
            let mut worst = 0.0f64;
            for x in 0..w {
                // The part of the kernel that falls on the bright side.
                let want: f64 = (-r..=r)
                    .filter(|k| x as i64 - k >= edge as i64)
                    .map(|k| g[(k + r) as usize])
                    .sum::<f64>()
                    * 255.0
                    / total;
                let got = f64::from(at(&px, w, x, 3)[0]);
                worst = worst.max((got - want).abs());
                assert_eq!(at(&px, w, x, 3)[3], 255);
            }
            let allowed = if sigma <= TAPS_UP_TO { 0.51 } else { 3.0 };
            assert!(worst <= allowed, "sigma {sigma}: off by {worst}");
        }
    }

    #[test]
    fn blur_follows_the_radius_without_steps() {
        // Across each change of method: taps to mixed to boxes, full size to half size.
        let (w, h) = (96usize, 96usize);
        let src = noise(w, h, 3);
        let mut f = Floats::default();
        for from in [1.95, 2.95, 7.95, 15.95] {
            let mut last: Option<Vec<u8>> = None;
            for i in 0..11 {
                let sigma = from + f64::from(i) * 0.01;
                let mut px = src.clone();
                blur(
                    &mut px,
                    (w as u32, h as u32),
                    sigma,
                    Rect::full(w as u32, h as u32),
                    &mut f,
                );
                if let Some(b) = &last {
                    let most = px.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
                    assert!(most <= Some(1), "{sigma}: {most:?}");
                }
                last = Some(px);
            }
        }
    }

    #[test]
    fn a_blurred_rect_stays_opaque_and_keeps_its_colour_to_the_edges() {
        let (w, h) = (80usize, 60usize);
        let inside = Rect {
            x: 8,
            y: 10,
            w: 64,
            h: 40,
        };
        let src = canvas(w, h, |x, y| {
            if (8..72).contains(&x) && (10..50).contains(&y) {
                [200, 100, 50, 255]
            } else {
                [0; 4]
            }
        });
        let mut f = Floats::default();
        for sigma in [1.5, 6.0, 25.0] {
            let mut px = src.clone();
            blur(&mut px, (w as u32, h as u32), sigma, inside, &mut f);
            assert_eq!(px, src, "a flat rect stays as it is at {sigma}");
            // The same rect as a shape: its edges soften into what lies around.
            let mut px = src.clone();
            blur(
                &mut px,
                (w as u32, h as u32),
                sigma,
                Rect::full(w as u32, h as u32),
                &mut f,
            );
            assert!(at(&px, w, 8, 30)[3] < 255 && at(&px, w, 7, 30)[3] > 0);
            // Premultiplied: what is half transparent keeps its colour.
            let p = at(&px, w, 8, 30);
            let straight = f64::from(p[0]) * 255.0 / f64::from(p[3]);
            assert!((straight - 200.0).abs() < 4.0, "{p:?}");
        }
    }

    #[test]
    fn sharpen_adds_contrast_at_edges_only() {
        let (w, h) = (40usize, 8usize);
        let src = canvas(w, h, |x, _| {
            if x < 20 {
                [100, 100, 100, 255]
            } else {
                [150, 150, 150, 255]
            }
        });
        let mut px = src.clone();
        let (mut copy, mut f) = (Vec::new(), Floats::default());
        sharpen(
            &mut px,
            (w as u32, h as u32),
            1.0,
            2.0,
            Rect::full(w as u32, h as u32),
            &mut copy,
            &mut f,
        );
        assert!(
            at(&px, w, 19, 4)[0] < 95 && at(&px, w, 20, 4)[0] > 155,
            "{:?}",
            &px[64 * 4..]
        );
        assert_eq!(at(&px, w, 2, 4), [100, 100, 100, 255]);
        assert_eq!(at(&px, w, 37, 4), [150, 150, 150, 255]);
        // Twice the amount, twice the overshoot.
        let mut px2 = src.clone();
        sharpen(
            &mut px2,
            (w as u32, h as u32),
            2.0,
            2.0,
            Rect::full(w as u32, h as u32),
            &mut copy,
            &mut f,
        );
        let over = |p: &[u8]| i32::from(at(p, w, 20, 4)[0]) - 150;
        assert!(
            (over(&px2) - 2 * over(&px)).abs() <= 1,
            "{} {}",
            over(&px),
            over(&px2)
        );
    }

    #[test]
    fn shift_moves_each_channel_by_its_offset() {
        let (w, h) = (30usize, 20usize);
        let src = noise(w, h, 4);
        let mut px = src.clone();
        let mut copy = Vec::new();
        shift(
            &mut px,
            (w as u32, h as u32),
            [[3.0, 0.0], [0.0, 0.0], [0.0, -2.0]],
            Rect::full(w as u32, h as u32),
            &mut copy,
        );
        for y in 0..h {
            for x in 0..w {
                let p = at(&px, w, x, y);
                // Red from 3 to the left (the edge repeats), blue from 2 below.
                assert_eq!(p[0], at(&src, w, x.saturating_sub(3), y)[0], "{x},{y}");
                assert_eq!(p[1], at(&src, w, x, y)[1]);
                assert_eq!(p[2], at(&src, w, x, (y + 2).min(h - 1))[2]);
                assert_eq!(p[3], 255);
            }
        }
        // Half a pixel: the mean of two neighbours.
        let src = canvas(w, h, |x, _| {
            if x < 15 {
                [0, 0, 0, 255]
            } else {
                [200, 0, 0, 255]
            }
        });
        let mut px = src.clone();
        shift(
            &mut px,
            (w as u32, h as u32),
            [[0.5, 0.0], [0.0; 2], [0.0; 2]],
            Rect::full(w as u32, h as u32),
            &mut copy,
        );
        assert_eq!(at(&px, w, 15, 5)[0], 100);
    }

    #[test]
    fn round_masks_cut_corners_smoothly() {
        let (w, h) = (100usize, 60usize);
        let src = canvas(w, h, |_, _| [255; 4]);
        let q = Quad::of(Rect {
            x: 10,
            y: 10,
            w: 80,
            h: 40,
        });
        let mut px = src.clone();
        mask_quad(&mut px, (w as u32, h as u32), &q, 12.0, false);
        let a = |px: &[u8], x, y| at(px, w, x, y)[3];
        assert_eq!(
            (a(&px, 50, 30), a(&px, 10, 30), a(&px, 50, 10)),
            (255, 255, 255)
        );
        assert_eq!((a(&px, 9, 30), a(&px, 10, 10), a(&px, 12, 12)), (0, 0, 0));
        // On the arc: about half. The corner's centre is (22, 22), the radius 12.
        let d = 12.0 / std::f64::consts::SQRT_2;
        let (x, y) = ((22.0 - d) as usize, (22.0 - d) as usize);
        assert!((60..200).contains(&a(&px, x, y)), "{}", a(&px, x, y));
        // Inverted: the rest, so that both add up to the whole.
        let mut inv = src.clone();
        mask_quad(&mut inv, (w as u32, h as u32), &q, 12.0, true);
        for (p, i) in px.iter().zip(&inv) {
            assert!((i32::from(*p) + i32::from(*i) - 255).abs() <= 1);
        }
        // A rect that ends inside a pixel covers part of it.
        let q = Quad::of_box([10.25, 10.0, 90.0, 50.0]);
        let mut px = src.clone();
        mask_quad(&mut px, (w as u32, h as u32), &q, 0.0, false);
        assert_eq!(a(&px, 10, 30), 191);
        assert_eq!(a(&px, 11, 30), 255);
    }

    #[test]
    fn drawn_masks_keep_what_is_under_their_opaque_parts() {
        let mut px = vec![200, 100, 50, 255, 200, 100, 50, 255, 200, 100, 50, 255];
        let mask = [0, 0, 0, 255, 0, 0, 0, 128, 0, 0, 0, 0];
        mask_alpha(&mut px, &mask, false);
        assert_eq!(px, [200, 100, 50, 255, 100, 50, 25, 128, 0, 0, 0, 0]);
        let mut px = vec![200, 100, 50, 255, 200, 100, 50, 255, 200, 100, 50, 255];
        mask_alpha(&mut px, &mask, true);
        assert_eq!(px, [0, 0, 0, 0, 100, 50, 25, 127, 200, 100, 50, 255]);
    }

    #[test]
    fn blend_follows_the_w3c_formula_with_transparency() {
        let cases = [
            Blend::Multiply,
            Blend::Screen,
            Blend::Overlay,
            Blend::SoftLight,
            Blend::HardLight,
            Blend::ColorDodge,
            Blend::ColorBurn,
            Blend::Exclusion,
        ];
        for m in cases {
            for (s, b) in [
                ([90u8, 40, 10, 120], [30u8, 150, 200, 220]),
                ([120, 120, 120, 255], [10, 250, 128, 255]),
            ] {
                let mut d = b;
                blend(&mut d, &s, 65_536, m, false);
                let (sa, ba) = (f64::from(s[3]) / 255.0, f64::from(b[3]) / 255.0);
                for c in 0..3 {
                    let (cs, cb) = (f64::from(s[c]) / 255.0, f64::from(b[c]) / 255.0);
                    let mixed = f64::from(mode(m, (cb / ba) as f32, (cs / sa) as f32));
                    let want = (cs * (1.0 - ba) + cb * (1.0 - sa) + sa * ba * mixed) * 255.0;
                    assert!(
                        (f64::from(d[c]) - want).abs() <= 1.0,
                        "{m:?} {c}: {d:?} {want}"
                    );
                }
                let want_a = (sa + ba - sa * ba) * 255.0;
                assert!((f64::from(d[3]) - want_a).abs() <= 1.0);
            }
        }
    }

    #[test]
    fn pixelate_takes_the_mean_of_blocks_centred_on_the_rect() {
        let (w, h) = (31usize, 21usize);
        let src = noise(w, h, 5);
        let d = Rect::full(w as u32, h as u32);
        let c = [15.5, 10.5];
        for size in [3.0, 4.0, 6.5, 7.0, 10.0] {
            let mut px = src.clone();
            pixelate(&mut px, (w as u32, h as u32), size, c, d);
            // The centre pixel is in the block around the centre, whose ends lie as far from it.
            let row: Vec<[u8; 4]> = (0..w).map(|x| at(&px, w, x, 10)).collect();
            let centre = row[15];
            let left = (0..=15).rev().take_while(|&x| row[x] == centre).count();
            let right = (15..w).take_while(|&x| row[x] == centre).count();
            assert!(left.abs_diff(right) <= 1, "{size}: {left} {right}");
            // A block is the mean of its pixels.
            let (x0, x1) = (16 - left, 15 + right);
            let col: Vec<[u8; 4]> = (0..h).map(|y| at(&px, w, 15, y)).collect();
            let up = (0..=10).rev().take_while(|&y| col[y] == centre).count();
            let down = (10..h).take_while(|&y| col[y] == centre).count();
            let (y0, y1) = (11 - up, 10 + down);
            let mut sum = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += u32::from(at(&src, w, x, y)[0]);
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u32;
            assert_eq!(u32::from(centre[0]), (sum + n / 2) / n, "{size}");
        }
    }

    #[test]
    fn vignette_darkens_towards_the_corners_only() {
        let (w, h) = (64usize, 36usize);
        let src = canvas(w, h, |_, _| [200, 200, 200, 255]);
        let q = Quad::of(Rect::full(w as u32, h as u32));
        let mut px = src.clone();
        vignette(&mut px, (w as u32, h as u32), 0.5, 0.5, &q);
        assert_eq!(at(&px, w, 32, 18), [200, 200, 200, 255]);
        assert!(
            (i32::from(at(&px, w, 0, 0)[0]) - 101).abs() <= 2,
            "{:?}",
            at(&px, w, 0, 0)
        );
        // Symmetric, and darker all the way along the diagonal.
        for y in 0..h {
            for x in 0..w {
                assert_eq!(at(&px, w, x, y), at(&px, w, w - 1 - x, h - 1 - y));
            }
        }
        let diag: Vec<u8> = (0..18)
            .map(|i| at(&px, w, 32 - i * 32 / 18, 18 - i)[0])
            .collect();
        assert!(diag.windows(2).all(|p| p[1] <= p[0]), "{diag:?}");
    }

    #[test]
    fn grain_is_luminance_noise_of_the_frame_and_its_seed() {
        let (w, h) = (128usize, 96usize);
        let src = canvas(w, h, |_, _| [128, 128, 128, 255]);
        let d = Rect::full(w as u32, h as u32);
        let grained = |seed: f64, cell: f64| {
            let mut px = src.clone();
            grain(
                &mut px,
                (w as u32, h as u32),
                0.2,
                cell,
                seed,
                (1.0, 1.0),
                d,
            );
            px
        };
        let a = grained(7.0, 1.0);
        let values: Vec<f64> = a
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                assert!(p[0] == p[1] && p[1] == p[2] && p[3] == 255, "{p:?}");
                f64::from(p[0])
            })
            .collect();
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let sd = (values.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>()
            / values.len() as f64)
            .sqrt();
        assert!((mean - 128.0).abs() < 0.5, "{mean}");
        // Triangular noise of half-width 0.2 * 128: deviation 0.2 * 128 / √6.
        assert!((sd - 10.45).abs() < 0.6, "{sd}");
        assert_eq!(grained(7.0, 1.0), a);
        assert_ne!(grained(8.0, 1.0), a);
        // Cells of 4 pixels.
        let b = grained(7.0, 4.0);
        assert_eq!(at(&b, w, 4, 8), at(&b, w, 7, 11));
        assert_ne!(at(&b, w, 4, 8), at(&b, w, 8, 8));
        // A picture of half the size shows the mean of the frame's grain.
        let (hw, hh) = (w / 2, h / 2);
        let mut small = canvas(hw, hh, |_, _| [128, 128, 128, 255]);
        grain(
            &mut small,
            (hw as u32, hh as u32),
            0.2,
            1.0,
            7.0,
            (0.5, 0.5),
            Rect::full(hw as u32, hh as u32),
        );
        for y in 0..hh {
            for x in 0..hw {
                let sum: f64 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .iter()
                    .map(|(i, j)| f64::from(at(&a, w, 2 * x + i, 2 * y + j)[0]))
                    .sum();
                let got = f64::from(at(&small, hw, x, y)[0]);
                assert!(
                    (got - sum / 4.0).abs() <= 1.0,
                    "{x},{y}: {got} {}",
                    sum / 4.0
                );
            }
        }
    }
}
