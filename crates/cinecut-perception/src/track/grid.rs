//! What the tracker reads: grey planes, their pyramid, grids sampled from it at any spacing
//! and normalized correlation between grids.
//!
//! The same numbers on every platform: planes and correlation sums are integers; positions
//! and weights use plain f32/f64 additions, multiplications, divisions and square roots, which
//! IEEE 754 rounds the same way everywhere (Rust never fuses a multiply and an add on its own),
//! and nothing calls `exp`, `ln`, `pow` or trigonometry.

/// An 8-bit grey picture.
#[derive(Debug, Clone)]
pub(crate) struct Plane {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Plane {
    /// Half size by 2x2 means (rounded); an odd last row or column is dropped.
    fn half(&self) -> Plane {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            let r0 = &self.px[2 * y * self.w..(2 * y + 1) * self.w];
            let r1 = &self.px[(2 * y + 1) * self.w..(2 * y + 2) * self.w];
            for x in 0..w {
                let s = r0[2 * x] as u32
                    + r0[2 * x + 1] as u32
                    + r1[2 * x] as u32
                    + r1[2 * x + 1] as u32;
                px.push(((s + 2) / 4) as u8);
            }
        }
        Plane { w, h, px }
    }

    /// Bilinear value at (`u`, `v`) in this plane's pixel coordinates (pixel `i` is at `i`),
    /// held at the edges.
    #[inline]
    fn at(&self, u: f32, v: f32) -> f32 {
        let u = u.clamp(0.0, (self.w - 1) as f32);
        let v = v.clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (u as usize, v as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (u - x0 as f32, v - y0 as f32);
        let p = |x: usize, y: usize| self.px[y * self.w + x] as f32;
        let top = p(x0, y0) + (p(x1, y0) - p(x0, y0)) * fx;
        let bottom = p(x0, y1) + (p(x1, y1) - p(x0, y1)) * fx;
        top + (bottom - top) * fy
    }
}

/// A frame and its halvings down to about 8 pixels.
#[derive(Debug, Clone)]
pub(crate) struct Pyramid {
    pub levels: Vec<Plane>,
}

impl Pyramid {
    pub fn new(w: usize, h: usize, px: &[u8]) -> Pyramid {
        let mut levels = vec![Plane {
            w,
            h,
            px: px[..w * h].to_vec(),
        }];
        while let Some(last) = levels.last()
            && last.w >= 16
            && last.h >= 16
            && levels.len() < 10
        {
            let next = last.half();
            levels.push(next);
        }
        Pyramid { levels }
    }

    pub fn w(&self) -> usize {
        self.levels[0].w
    }

    pub fn h(&self) -> usize {
        self.levels[0].h
    }

    /// The level whose pixels are the largest not larger than `g` frame pixels.
    pub fn level_for(&self, g: f64) -> usize {
        let mut l = 0;
        while l + 1 < self.levels.len() && (1u64 << (l + 1)) as f64 <= g * (1.0 + 1e-9) {
            l += 1;
        }
        l
    }
}

/// A grid of samples and the part of it that lies inside the frame: columns `x0..x1`, rows
/// `y0..y1`. Samples outside it hold the nearest edge's value and are never correlated.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Grid {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Grid {
    pub fn full(&self) -> bool {
        self.x0 == 0 && self.y0 == 0 && self.x1 == self.w && self.y1 == self.h
    }

    /// Mean and standard deviation of the part inside.
    pub fn stats(&self) -> (f64, f64) {
        let (mut s, mut q, mut n) = (0u64, 0u64, 0u64);
        for y in self.y0..self.y1 {
            for &p in &self.px[y * self.w + self.x0..y * self.w + self.x1] {
                s += p as u64;
                q += p as u64 * p as u64;
                n += 1;
            }
        }
        if n == 0 {
            return (0.0, 0.0);
        }
        let n = n as f64;
        let mean = s as f64 / n;
        (mean, (q as f64 / n - mean * mean).max(0.0).sqrt())
    }
}

/// Sample a `gw` x `gh` grid centred at (`cx`, `cy`) (frame pixels; pixel `i` spans `i..i+1`)
/// with `g` frame pixels between samples, bilinearly from the level whose pixels are closest
/// to `g` without being larger.
pub(crate) fn sample(pyr: &Pyramid, cx: f64, cy: f64, g: f64, gw: usize, gh: usize) -> Grid {
    let l = pyr.level_for(g);
    let plane = &pyr.levels[l];
    let k = (1u64 << l) as f64;
    let (fw, fh) = (pyr.w() as f64, pyr.h() as f64);
    let pos = |i: usize, c: f64, n: usize| c + (i as f64 + 0.5 - n as f64 / 2.0) * g;
    let inside = |i: usize, c: f64, n: usize, size: f64| {
        let p = pos(i, c, n);
        (0.0..size).contains(&p)
    };
    let x0 = (0..gw).find(|&i| inside(i, cx, gw, fw)).unwrap_or(gw);
    let x1 = (x0..gw).find(|&i| !inside(i, cx, gw, fw)).unwrap_or(gw);
    let y0 = (0..gh).find(|&j| inside(j, cy, gh, fh)).unwrap_or(gh);
    let y1 = (y0..gh).find(|&j| !inside(j, cy, gh, fh)).unwrap_or(gh);
    let us: Vec<f32> = (0..gw).map(|i| (pos(i, cx, gw) / k - 0.5) as f32).collect();
    let mut px = Vec::with_capacity(gw * gh);
    for j in 0..gh {
        let v = (pos(j, cy, gh) / k - 0.5) as f32;
        for &u in &us {
            px.push((plane.at(u, v) + 0.5) as u8);
        }
    }
    let (x1, y1) = if x0 >= x1 || y0 >= y1 {
        (x0, y0)
    } else {
        (x1, y1)
    };
    Grid {
        w: gw,
        h: gh,
        px,
        x0,
        y0,
        x1,
        y1,
    }
}

/// Correlation of a template with every shift inside a window.
#[derive(Debug, Clone)]
pub(crate) struct Map {
    /// Shifts along x and y: `0..nx`, `0..ny`.
    pub nx: usize,
    pub ny: usize,
    /// Normalized correlation (-1..1); `NONE` where too little of the template overlaps the
    /// inside of the window or either side is flat.
    pub v: Vec<f32>,
}

pub(crate) const NONE: f32 = -2.0;

impl Map {
    pub fn get(&self, x: usize, y: usize) -> f32 {
        self.v[y * self.nx + x]
    }

    /// The best shift (the first in reading order on ties) and its value.
    pub fn best(&self) -> Option<(usize, usize, f32)> {
        let mut best: Option<(usize, usize, f32)> = None;
        for y in 0..self.ny {
            for x in 0..self.nx {
                let v = self.get(x, y);
                if v > NONE && best.is_none_or(|b| v > b.2) {
                    best = Some((x, y, v));
                }
            }
        }
        best
    }

    /// The best value at least `r` shifts away (Chebyshev) from (`x`, `y`): another peak.
    pub fn best_away(&self, x: usize, y: usize, r: usize) -> f32 {
        let mut best = NONE;
        for yy in 0..self.ny {
            for xx in 0..self.nx {
                if xx.abs_diff(x) >= r || yy.abs_diff(y) >= r {
                    best = best.max(self.get(xx, yy));
                }
            }
        }
        best
    }

    /// Local maxima at least `min` and at least `r` apart, best first (at most `n`).
    pub fn peaks(&self, min: f32, r: usize, n: usize) -> Vec<(usize, usize, f32)> {
        let mut all = Vec::new();
        for y in 0..self.ny {
            for x in 0..self.nx {
                let v = self.get(x, y);
                if v < min {
                    continue;
                }
                let mut top = true;
                'n: for yy in y.saturating_sub(1)..(y + 2).min(self.ny) {
                    for xx in x.saturating_sub(1)..(x + 2).min(self.nx) {
                        let o = self.get(xx, yy);
                        if o > v || (o == v && (yy, xx) < (y, x)) {
                            top = false;
                            break 'n;
                        }
                    }
                }
                if top {
                    all.push((x, y, v));
                }
            }
        }
        all.sort_by(|a, b| b.2.total_cmp(&a.2).then((a.1, a.0).cmp(&(b.1, b.0))));
        let mut out: Vec<(usize, usize, f32)> = Vec::new();
        for p in all {
            if out
                .iter()
                .all(|q| q.0.abs_diff(p.0) >= r || q.1.abs_diff(p.1) >= r)
            {
                out.push(p);
                if out.len() == n {
                    break;
                }
            }
        }
        out
    }

    /// Sub-shift offset of a peak along x and y by a parabola through it and its neighbours,
    /// within half a shift.
    pub fn refine(&self, x: usize, y: usize) -> (f64, f64) {
        let c = self.get(x, y) as f64;
        let side = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (Some(a), Some(b)) if a > NONE && b > NONE => {
                let (a, b) = (a as f64, b as f64);
                let d = a - 2.0 * c + b;
                if d < 0.0 {
                    (0.5 * (a - b) / d).clamp(-0.5, 0.5)
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        let l = x.checked_sub(1).map(|xx| self.get(xx, y));
        let r = (x + 1 < self.nx).then(|| self.get(x + 1, y));
        let u = y.checked_sub(1).map(|yy| self.get(x, yy));
        let d = (y + 1 < self.ny).then(|| self.get(x, y + 1));
        (side(l, r), side(u, d))
    }
}

/// Weights of a template's samples: 16 within 60 % of the radius of the oval inscribed in the
/// box, falling to 1 at the oval and 0 outside it. A box holds some background around most
/// objects, in its corners above all, and the background does not move with the object.
pub(crate) fn weights(w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let u = (2.0 * x as f64 + 1.0) / w as f64 - 1.0;
            let v = (2.0 * y as f64 + 1.0) / h as f64 - 1.0;
            let r = (u * u + v * v).sqrt();
            let k = ((1.0 - r) / 0.4).clamp(0.0, 1.0);
            out.push(if r > 1.0 {
                0
            } else {
                (1.0 + 15.0 * k).round() as u8
            });
        }
    }
    out
}

/// Weighted normalized correlation of template `t` (its inside part, weights `wt`) with window
/// `win` (its inside part) at every shift that keeps the template within the window. A shift
/// scores only when the overlap covers at least `min_frac` of the template's inside. Sums are
/// exact integers.
pub(crate) fn correlate(t: &Grid, wt: &[u8], win: &Grid, min_frac: f64) -> Map {
    let nx = win.w + 1 - t.w.min(win.w);
    let ny = win.h + 1 - t.h.min(win.h);
    let mut v = vec![NONE; nx * ny];
    if t.w > win.w || t.h > win.h || wt.len() != t.w * t.h {
        return Map { nx: 0, ny: 0, v };
    }
    // Weighted template values and the window's squares, once.
    let wtp: Vec<u32> =
        t.px.iter()
            .zip(wt)
            .map(|(p, w)| *p as u32 * *w as u32)
            .collect();
    let sq: Vec<u32> = win.px.iter().map(|p| *p as u32 * *p as u32).collect();
    // Sums of the template over its whole inside (the usual overlap).
    let tsums = |x0: usize, y0: usize, x1: usize, y1: usize| {
        let (mut sw, mut st, mut stt) = (0u64, 0u64, 0u64);
        for y in y0..y1 {
            for x in x0..x1 {
                let k = y * t.w + x;
                sw += wt[k] as u64;
                st += wtp[k] as u64;
                stt += wtp[k] as u64 * t.px[k] as u64;
            }
        }
        (sw, st, stt)
    };
    let whole = tsums(t.x0, t.y0, t.x1, t.y1);
    let t_area = ((t.x1 - t.x0) * (t.y1 - t.y0)) as f64;
    for dy in 0..ny {
        for dx in 0..nx {
            // The overlap in template coordinates: the template's inside and the window's.
            let ox0 = t.x0.max(win.x0.saturating_sub(dx));
            let oy0 = t.y0.max(win.y0.saturating_sub(dy));
            let ox1 = t.x1.min(win.x1.saturating_sub(dx));
            let oy1 = t.y1.min(win.y1.saturating_sub(dy));
            if ox1 <= ox0 || oy1 <= oy0 {
                continue;
            }
            let n = (ox1 - ox0) * (oy1 - oy0);
            if (n as f64) < min_frac * t_area {
                continue;
            }
            let (sw, st, stt) = if (ox0, oy0, ox1, oy1) == (t.x0, t.y0, t.x1, t.y1) {
                whole
            } else {
                tsums(ox0, oy0, ox1, oy1)
            };
            let (mut sti, mut si, mut sii) = (0u64, 0u64, 0u64);
            for y in oy0..oy1 {
                let k = y * t.w;
                let r = (y + dy) * win.w + dx;
                // Equal lengths, so a release build drops the bounds checks and vectorizes;
                // plain indexing also keeps debug builds (the tests) fast.
                let tr = &wtp[k + ox0..k + ox1];
                let n = tr.len();
                let (wr, ir, qr) = (
                    &wt[k + ox0..][..n],
                    &win.px[r + ox0..][..n],
                    &sq[r + ox0..][..n],
                );
                // Row sums fit in u32: 16 * 255 * 255 * 32 and 16 * 65025 * 32 < 2^32.
                let (mut a, mut b, mut c) = (0u32, 0u32, 0u32);
                for j in 0..n {
                    let i = ir[j] as u32;
                    let w = wr[j] as u32;
                    a += tr[j] * i;
                    b += w * i;
                    c += w * qr[j];
                }
                sti += a as u64;
                si += b as u64;
                sii += c as u64;
            }
            let (sw, st, stt) = (sw as i128, st as i128, stt as i128);
            let (sti, si, sii) = (sti as i128, si as i128, sii as i128);
            let num = sw * sti - st * si;
            let vt = sw * stt - st * st;
            let vw = sw * sii - si * si;
            // Flat on either side (standard deviation under one level) means nothing.
            if vt < sw * sw || vw < sw * sw {
                continue;
            }
            let r = num as f64 / ((vt as f64) * (vw as f64)).sqrt();
            v[dy * nx + dx] = r.clamp(-1.0, 1.0) as f32;
        }
    }
    Map { nx, ny, v }
}

/// Weighted normalized correlation of two grids of the same size over each of `n` x `n`
/// cells: how evenly they agree. A cover makes some cells disagree while the others still
/// agree; a change of light or a turn changes all of them alike. A cell with under a quarter
/// of the mean weight of a cell (the box's corners, mostly background) or a flat one is `NONE`.
pub(crate) fn cells(a: &Grid, b: &Grid, wt: &[u8], n: usize) -> Vec<f32> {
    let total: i64 = wt.iter().map(|&w| w as i64).sum();
    let mut out = Vec::with_capacity(n * n);
    for cy in 0..n {
        for cx in 0..n {
            let (x0, x1) = (a.w * cx / n, a.w * (cx + 1) / n);
            let (y0, y1) = (a.h * cy / n, a.h * (cy + 1) / n);
            let (mut sw, mut sa, mut sb, mut saa, mut sbb, mut sab) =
                (0i64, 0i64, 0i64, 0i64, 0i64, 0i64);
            for y in y0..y1 {
                for x in x0..x1 {
                    let inside = |g: &Grid| x >= g.x0 && x < g.x1 && y >= g.y0 && y < g.y1;
                    let k = y * a.w + x;
                    if !inside(a) || !inside(b) || k >= wt.len() {
                        continue;
                    }
                    let w = wt[k] as i64;
                    let (p, q) = (a.px[k] as i64, b.px[k] as i64);
                    sw += w;
                    sa += w * p;
                    sb += w * q;
                    saa += w * p * p;
                    sbb += w * q * q;
                    sab += w * p * q;
                }
            }
            let va = sw * saa - sa * sa;
            let vb = sw * sbb - sb * sb;
            let light = sw * (n * n) as i64 * 4 < total;
            out.push(if sw == 0 || light || va < sw * sw || vb < sw * sw {
                NONE
            } else {
                ((sw * sab - sa * sb) as f64 / ((va as f64) * (vb as f64)).sqrt()) as f32
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut s = seed.wrapping_mul(2_654_435_761).max(1);
        (0..w * h)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn a_grid_found_in_its_own_frame_scores_one_at_its_place() {
        let (w, h) = (64, 48);
        let pyr = Pyramid::new(w, h, &noise(w, h, 3));
        // An odd grid centred on a pixel's centre takes the pixels as they are.
        let t = sample(&pyr, 30.5, 20.5, 1.0, 9, 7);
        assert!(t.full());
        assert_eq!(t.px[0], pyr.levels[0].px[17 * w + 26]);
        let win = sample(&pyr, 32.5, 19.5, 1.0, 9 + 10, 7 + 10);
        let m = correlate(&t, &[1; 63], &win, 0.5);
        let (x, y, v) = m.best().unwrap();
        // The window starts at pixel (23, 11).
        assert_eq!((x, y), (26 - 23, 17 - 11));
        assert!((v - 1.0).abs() < 1e-6, "{v}");
        assert!(m.best_away(x, y, 2) < 0.6);
    }

    #[test]
    fn grids_outside_the_frame_keep_what_is_inside() {
        let (w, h) = (40, 30);
        let pyr = Pyramid::new(w, h, &noise(w, h, 5));
        let g = sample(&pyr, 2.0, 29.0, 1.0, 10, 6);
        assert_eq!((g.x0, g.x1, g.y0, g.y1), (3, 10, 0, 4));
        let none = sample(&pyr, -20.0, 10.0, 1.0, 10, 6);
        assert_eq!(none.x0, none.x1);
        // Half of the template outside still finds its place with 40 % required.
        let t = sample(&pyr, 3.0, 15.0, 1.0, 10, 10);
        let win = sample(&pyr, 3.0, 15.0, 1.0, 16, 16);
        let m = correlate(&t, &[1; 100], &win, 0.4);
        let (x, y, v) = m.best().unwrap();
        assert_eq!((x, y), (3, 3));
        assert!(v > 0.999);
    }

    #[test]
    fn flat_pictures_do_not_correlate() {
        let pyr = Pyramid::new(32, 32, &[90u8; 32 * 32]);
        let t = sample(&pyr, 16.0, 16.0, 1.0, 8, 8);
        let win = sample(&pyr, 16.0, 16.0, 1.0, 12, 12);
        assert!(correlate(&t, &[1; 64], &win, 0.5).best().is_none());
    }

    #[test]
    fn levels_follow_the_spacing() {
        let pyr = Pyramid::new(640, 360, &vec![0u8; 640 * 360]);
        assert_eq!(pyr.levels.len(), 6);
        assert_eq!((pyr.levels[5].w, pyr.levels[5].h), (20, 11));
        assert_eq!(pyr.level_for(0.7), 0);
        assert_eq!(pyr.level_for(1.99), 0);
        assert_eq!(pyr.level_for(2.0), 1);
        assert_eq!(pyr.level_for(5.0), 2);
        assert_eq!(pyr.level_for(1000.0), 5);
    }
}
