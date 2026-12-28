//! Synthetic films whose truth is known, for the tracker's tests and measurements: a textured
//! object over a textured background, moved, scaled and turned along a path, with motion blur,
//! noise, changing light, covers, a second object, a cut. Everything is computed with plain
//! arithmetic and integer hashes, so the frames are the same on every platform.

/// Where a thing is at a moment: centre (fractions of the frame's width and height), scale,
/// turn in degrees.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pose {
    pub x: f64,
    pub y: f64,
    pub s: f64,
    pub a: f64,
}

pub(crate) fn pose(x: f64, y: f64) -> Pose {
    Pose {
        x,
        y,
        s: 1.0,
        a: 0.0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Look {
    /// Blotches of strong contrast with sharp edges at the border.
    Texture(u32),
    /// An oval with soft edges and little contrast: two faint eyes, a mouth, shading.
    Face,
}

pub(crate) struct Thing {
    pub look: Look,
    /// Size at scale 1 as fractions of the frame's width (both sides, so the aspect is in pixels).
    pub w: f64,
    pub h: f64,
    pub path: Box<dyn Fn(f64) -> Pose + Send + Sync>,
}

/// What is true of the followed object in one frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Truth {
    /// Centre and size in frame pixels (the object's own size, also when turned).
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    /// Share of the object that is seen (inside the frame, not covered).
    pub seen: f64,
    /// After a cut: whatever is there belongs to another shot.
    pub cut: bool,
}

pub(crate) struct Film {
    pub w: usize,
    pub h: usize,
    pub frames: usize,
    pub bg: u32,
    /// Shift of the background (fractions of the frame's width) at a moment.
    pub pan: Box<dyn Fn(f64) -> (f64, f64) + Send + Sync>,
    pub target: Thing,
    /// Drawn in front of the target.
    pub others: Vec<Thing>,
    /// Frames `a..b` fully covered by a block that slides in over the 4 frames before and away
    /// over the 4 after.
    pub cover: Option<(usize, usize)>,
    /// Light: a factor on every pixel at a moment.
    pub gain: Box<dyn Fn(f64) -> f64 + Send + Sync>,
    /// Standard deviation of the noise, levels.
    pub noise: f64,
    /// Moments averaged per frame (motion blur over half a frame's time); 1 for none.
    pub blur: usize,
    /// From this frame on another shot: another background, the object elsewhere.
    pub cut: Option<usize>,
}

impl Film {
    pub fn new(w: usize, h: usize, frames: usize, target: Thing) -> Film {
        Film {
            w,
            h,
            frames,
            bg: 1,
            pan: Box::new(|_| (0.0, 0.0)),
            target,
            others: Vec::new(),
            cover: None,
            gain: Box::new(|_| 1.0),
            noise: 2.0,
            blur: 1,
            cut: None,
        }
    }

    /// The truth of frame `k`.
    pub fn truth(&self, k: usize) -> Truth {
        let p = (self.target.path)(k as f64);
        let fw = self.w as f64;
        Truth {
            cx: p.x * fw,
            cy: p.y * self.h as f64,
            w: self.target.w * p.s * fw,
            h: self.target.h * p.s * fw,
            seen: 0.0,
            cut: self.cut.is_some_and(|c| k >= c),
        }
    }

    /// The box an agent would give at frame `k`: the object's own box.
    pub fn rect(&self, k: usize) -> super::Rect {
        let t = self.truth(k);
        super::Rect {
            x: (t.cx / self.w as f64) as f32,
            y: (t.cy / self.h as f64) as f32,
            w: (t.w / self.w as f64) as f32,
            h: (t.h / self.h as f64) as f32,
        }
    }

    /// Every frame (grey) and its truth.
    pub fn render(&self) -> (Vec<Vec<u8>>, Vec<Truth>) {
        let r = Renderer::new(self);
        (0..self.frames).map(|k| r.frame(self, k)).unzip()
    }
}

/// Textures made once per film.
struct Renderer {
    bg: Tex,
    bg2: Tex,
    block: Tex,
    looks: Vec<(Look, Tex)>,
    /// Mean opacity of each look over its box (its area as a share of the box).
    fill: Vec<f64>,
}

/// Values on a regular grid, read bilinearly.
struct Tex {
    w: usize,
    h: usize,
    x0: f64,
    y0: f64,
    step: f64,
    v: Vec<f32>,
}

impl Tex {
    fn new(x0: f64, y0: f64, x1: f64, y1: f64, step: f64, f: impl Fn(f64, f64) -> f64) -> Tex {
        let w = ((x1 - x0) / step).ceil() as usize + 2;
        let h = ((y1 - y0) / step).ceil() as usize + 2;
        let mut v = Vec::with_capacity(w * h);
        for j in 0..h {
            for i in 0..w {
                v.push(f(x0 + i as f64 * step, y0 + j as f64 * step) as f32);
            }
        }
        Tex {
            w,
            h,
            x0,
            y0,
            step,
            v,
        }
    }

    fn at(&self, x: f64, y: f64) -> f64 {
        let u = ((x - self.x0) / self.step).clamp(0.0, (self.w - 1) as f64);
        let v = ((y - self.y0) / self.step).clamp(0.0, (self.h - 1) as f64);
        let (i, j) = (u as usize, v as usize);
        let (i1, j1) = ((i + 1).min(self.w - 1), (j + 1).min(self.h - 1));
        let (fx, fy) = (u - i as f64, v - j as f64);
        let g = |i: usize, j: usize| self.v[j * self.w + i] as f64;
        let top = g(i, j) + (g(i1, j) - g(i, j)) * fx;
        let bottom = g(i, j1) + (g(i1, j1) - g(i, j1)) * fx;
        top + (bottom - top) * fy
    }
}

fn hash(x: i64, y: i64, seed: u64) -> u64 {
    let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ seed.wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 32;
    h
}

fn unit(h: u64) -> f64 {
    (h >> 11) as f64 / (1u64 << 53) as f64
}

fn smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Value noise in 0..1 with cells of `cell`.
fn value(x: f64, y: f64, cell: f64, seed: u64) -> f64 {
    let (u, v) = (x / cell, y / cell);
    let (i, j) = (u.floor(), v.floor());
    let (sx, sy) = (smooth(u - i), smooth(v - j));
    let (i, j) = (i as i64, j as i64);
    let g = |a: i64, b: i64| unit(hash(a, b, seed));
    let top = g(i, j) + (g(i + 1, j) - g(i, j)) * sx;
    let bottom = g(i, j + 1) + (g(i + 1, j + 1) - g(i, j + 1)) * sx;
    top + (bottom - top) * sy
}

/// Three octaves of value noise, 0..1.
fn octaves(x: f64, y: f64, cell: f64, seed: u64) -> f64 {
    (value(x, y, cell, seed)
        + 0.5 * value(x, y, cell / 2.0, seed + 1)
        + 0.25 * value(x, y, cell / 4.0, seed + 2))
        / 1.75
}

/// Sine and cosine of `deg` degrees by their series after reducing to -45..45: the same
/// everywhere.
pub(crate) fn sin_cos(deg: f64) -> (f64, f64) {
    let q = (deg / 90.0).round();
    let x = (deg - q * 90.0) * std::f64::consts::PI / 180.0;
    let x2 = x * x;
    let (mut s, mut c) = (0.0, 0.0);
    let (mut ts, mut tc) = (x, 1.0);
    for n in 0..10 {
        s += ts;
        c += tc;
        let k = (2 * n + 2) as f64;
        ts = -ts * x2 / (k * (k + 1.0));
        tc = -tc * x2 / ((k - 1.0) * k);
    }
    match (q as i64).rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

impl Renderer {
    fn new(film: &Film) -> Renderer {
        let (fw, fh) = (film.w as f64, film.h as f64);
        // The background over every place the pan brings into view.
        let (mut x0, mut y0, mut x1, mut y1) = (0.0f64, 0.0f64, fw, fh);
        for k in 0..film.frames * 2 {
            let (dx, dy) = (film.pan)(k as f64 / 2.0);
            x0 = x0.min(dx * fw);
            y0 = y0.min(dy * fw);
            x1 = x1.max(fw + dx * fw);
            y1 = y1.max(fh + dy * fw);
        }
        let cell = fw / 12.0;
        let bgf = |seed: u64| move |x: f64, y: f64| 40.0 + 150.0 * octaves(x, y, cell, seed);
        let step = (fw / 640.0).max(0.5);
        let bg = Tex::new(
            x0 - 2.0,
            y0 - 2.0,
            x1 + 2.0,
            y1 + 2.0,
            step,
            bgf(film.bg as u64 * 10),
        );
        let bg2 = Tex::new(
            -2.0,
            -2.0,
            fw + 2.0,
            fh + 2.0,
            step,
            bgf(film.bg as u64 * 10 + 5),
        );
        let block = Tex::new(-2.0, -2.0, fw + 2.0, fh + 2.0, step, |x, y| {
            60.0 + 120.0 * octaves(x, y, fw / 20.0, 777)
        });
        let mut looks = Vec::new();
        let mut fill = Vec::new();
        for t in std::iter::once(&film.target).chain(&film.others) {
            if looks.iter().any(|(l, _)| *l == t.look) {
                continue;
            }
            // Object coordinates -0.5..0.5 on both sides, 256 samples a side.
            let tex = match t.look {
                Look::Texture(seed) => Tex::new(-0.5, -0.5, 0.5, 0.5, 1.0 / 256.0, |u, v| {
                    let n = octaves(u, v, 0.25, seed as u64 * 31 + 7);
                    // Sharper blotches, and a dark rim 6 % wide: edges as objects have.
                    let c = ((n - 0.5) * 3.0 + 0.5).clamp(0.0, 1.0);
                    let rim = 0.5 - u.abs().max(v.abs()) < 0.06;
                    if rim { 25.0 } else { 40.0 + 190.0 * c }
                }),
                Look::Face => Tex::new(-0.5, -0.5, 0.5, 0.5, 1.0 / 256.0, |u, v| {
                    let blob = |cx: f64, cy: f64, rx: f64, ry: f64| {
                        let d = (((u - cx) / rx) * ((u - cx) / rx)
                            + ((v - cy) / ry) * ((v - cy) / ry))
                            .sqrt();
                        1.0 - smooth((d - 0.5) / 0.5)
                    };
                    let r = (4.0 * (u * u + v * v)).sqrt();
                    let mut l = 150.0 - 18.0 * smooth((r - 0.3) / 0.7);
                    l -= 14.0 * blob(-0.17, -0.08, 0.09, 0.05);
                    l -= 14.0 * blob(0.17, -0.08, 0.09, 0.05);
                    l -= 10.0 * blob(0.0, 0.22, 0.14, 0.04);
                    l
                }),
            };
            let n = 64;
            let mut a = 0.0;
            for j in 0..n {
                for i in 0..n {
                    let (u, v) = (
                        (i as f64 + 0.5) / n as f64 - 0.5,
                        (j as f64 + 0.5) / n as f64 - 0.5,
                    );
                    a += alpha(t.look, u, v, 1e9, 1e9);
                }
            }
            fill.push(a / (n * n) as f64);
            looks.push((t.look, tex));
        }
        Renderer {
            bg,
            bg2,
            block,
            looks,
            fill,
        }
    }

    fn look(&self, l: Look) -> (&Tex, f64) {
        let k = self.looks.iter().position(|(x, _)| *x == l).unwrap_or(0);
        (&self.looks[k].1, self.fill[k])
    }

    /// Covered share of the target's box from the left at frame `k`: (from, to) in 0..1.
    fn covered(film: &Film, k: usize) -> Option<(f64, f64)> {
        let (a, b) = film.cover?;
        let k = k as f64;
        let (a, b) = (a as f64, b as f64);
        if k < a - 4.0 || k >= b + 4.0 {
            return None;
        }
        Some(if k < a {
            (0.0, (k - (a - 4.0) + 1.0) / 5.0)
        } else if k < b {
            (0.0, 1.0)
        } else {
            ((k - b + 1.0) / 5.0, 1.0)
        })
    }

    fn frame(&self, film: &Film, k: usize) -> (Vec<u8>, Truth) {
        let (w, h) = (film.w, film.h);
        let (fw, fh) = (w as f64, h as f64);
        let subs = film.blur.max(1);
        let mut acc = vec![0.0f64; w * h];
        let mut seen = 0.0;
        let cut = film.cut.is_some_and(|c| k >= c);
        for i in 0..subs {
            let t = if subs > 1 {
                k as f64 + ((i as f64 + 0.5) / subs as f64 - 0.5) * 0.5
            } else {
                k as f64
            };
            let (dx, dy) = (film.pan)(t);
            let bg = if cut { &self.bg2 } else { &self.bg };
            let mut px: Vec<f64> = Vec::with_capacity(w * h);
            for y in 0..h {
                for x in 0..w {
                    let (xx, yy) = (x as f64 + 0.5, y as f64 + 0.5);
                    px.push(if cut {
                        bg.at(xx, yy)
                    } else {
                        bg.at(xx + dx * fw, yy + dy * fw)
                    });
                }
            }
            // The target (after a cut: somewhere else in the other shot), then the others.
            let mut vis = vec![0.0f64; w * h];
            let mut tp = (film.target.path)(t);
            if cut {
                tp.x = (tp.x + 0.35) % 1.0;
                tp.y = (tp.y + 0.2) % 1.0;
            }
            self.draw(&film.target, tp, film, &mut px, Some(&mut vis));
            for o in &film.others {
                let op = (o.path)(t);
                let mut a = vec![0.0f64; w * h];
                self.draw(o, op, film, &mut px, Some(&mut a));
                for (v, a) in vis.iter_mut().zip(&a) {
                    *v *= 1.0 - a;
                }
            }
            if let Some((from, to)) = Self::covered(film, k) {
                // The block covers the target's turned box widened by a tenth on every side.
                let p = (film.target.path)(k as f64);
                let (s, c) = sin_cos(p.a);
                let (hw, hh) = (
                    0.5 * film.target.w * p.s * fw,
                    0.5 * film.target.h * p.s * fw,
                );
                let ex = (hw * c.abs() + hh * s.abs()) * 1.2;
                let ey = (hw * s.abs() + hh * c.abs()) * 1.2;
                let (cx, cy) = (p.x * fw, p.y * fh);
                let (l, r) = (cx - ex + 2.0 * ex * from, cx - ex + 2.0 * ex * to);
                for y in 0..h {
                    let yy = y as f64 + 0.5;
                    if yy < cy - ey || yy > cy + ey {
                        continue;
                    }
                    for x in 0..w {
                        let xx = x as f64 + 0.5;
                        if xx >= l && xx <= r {
                            px[y * w + x] = self.block.at(xx, yy);
                            vis[y * w + x] = 0.0;
                        }
                    }
                }
            }
            let (_, fill) = self.look(film.target.look);
            let area = fill * film.target.w * film.target.h * tp.s * tp.s * fw * fw;
            seen += vis.iter().sum::<f64>() / area.max(1e-9) / subs as f64;
            let g = (film.gain)(t);
            for (a, p) in acc.iter_mut().zip(&px) {
                *a += p * g / subs as f64;
            }
        }
        let mut out = Vec::with_capacity(w * h);
        for (n, a) in acc.iter().enumerate() {
            let mut v = *a;
            if film.noise > 0.0 {
                let r = hash(n as i64, k as i64, 0xA5A5 + film.bg as u64);
                let u = |s: u32| ((r >> s) & 0xFFFF) as f64 / 32768.0 - 1.0;
                v += film.noise * (u(0) + u(16) + u(32));
            }
            out.push(v.round().clamp(0.0, 255.0) as u8);
        }
        let mut truth = film.truth(k);
        truth.seen = if cut { 0.0 } else { seen.min(1.0) };
        (out, truth)
    }

    /// Draw `thing` at `p` over `px`; its opacity goes to `cover` where given.
    fn draw(
        &self,
        thing: &Thing,
        p: Pose,
        film: &Film,
        px: &mut [f64],
        mut cover: Option<&mut Vec<f64>>,
    ) {
        let (w, h) = (film.w, film.h);
        let fw = w as f64;
        let (cx, cy) = (p.x * fw, p.y * h as f64);
        let (bw, bh) = (thing.w * p.s * fw, thing.h * p.s * fw);
        let reach = 0.5 * (bw * bw + bh * bh).sqrt() + 2.0;
        let (s, c) = sin_cos(p.a);
        let (tex, _) = self.look(thing.look);
        let x0 = ((cx - reach).floor().max(0.0)) as usize;
        let x1 = ((cx + reach).ceil().min(fw)) as usize;
        let y0 = ((cy - reach).floor().max(0.0)) as usize;
        let y1 = ((cy + reach).ceil().min(h as f64)) as usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
                // Into the thing's own frame: turn back by its angle.
                let (ru, rv) = (dx * c + dy * s, -dx * s + dy * c);
                let (u, v) = (ru / bw, rv / bh);
                let a = alpha(thing.look, u, v, bw, bh);
                if a <= 0.0 {
                    continue;
                }
                let i = y * w + x;
                px[i] = px[i] * (1.0 - a) + tex.at(u, v) * a;
                if let Some(cv) = cover.as_deref_mut() {
                    cv[i] = a;
                }
            }
        }
    }
}

/// Opacity of a look at object coordinates (`u`, `v`) (-0.5..0.5) for a box of `bw` x `bh`
/// pixels: a box with edges smoothed over one pixel, or an oval fading over its outer fifth.
fn alpha(look: Look, u: f64, v: f64, bw: f64, bh: f64) -> f64 {
    match look {
        Look::Texture(_) => {
            let d = ((0.5 - u.abs()) * bw).min((0.5 - v.abs()) * bh);
            (d + 0.5).clamp(0.0, 1.0)
        }
        Look::Face => {
            let r = (4.0 * (u * u + v * v)).sqrt();
            1.0 - smooth((r - 0.8) / 0.2)
        }
    }
}
