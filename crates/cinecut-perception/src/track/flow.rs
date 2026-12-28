//! How much the object grew from one frame to the next, by the optical flow of points inside it
//! (Lucas-Kanade over the pyramid, forward and backward). Correlation finds the place; on smooth
//! objects it measures the scale badly (it leans to the smaller scale), the flow does not.
//!
//! The flow takes light as constant. Taking a gain and an offset out of each window, or one
//! gain for the whole frame, followed a change of light in made films well but followed real
//! footage worse (measured, D67); correlation, which ignores light, keeps the place there.

use super::Follower;
use super::grid::{Plane, Pyramid};

/// Half the side of the window each point is followed with, in pixels of its level.
const HALF: i32 = 4;

/// Follow `pts` (frame pixels) from `a` to `b`; `None` for a point whose window is flat or
/// that does not settle.
fn lk(a: &Pyramid, b: &Pyramid, pts: &[(f64, f64)], top: usize) -> Vec<Option<(f64, f64)>> {
    pts.iter()
        .map(|&(x, y)| {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            let mut gx = 0.0f64;
            let mut gy = 0.0f64;
            for l in (0..=top).rev() {
                let k = (1u64 << l) as f64;
                let (pa, pb) = (&a.levels[l], &b.levels[l]);
                // Pixel coordinates of the point at this level.
                let (u, v) = (x / k - 0.5, y / k - 0.5);
                let (d, ok) = solve(pa, pb, u, v, gx, gy);
                if !ok {
                    return None;
                }
                if l == 0 {
                    return Some((x + gx + d.0, y + gy + d.1));
                }
                gx = 2.0 * (gx + d.0);
                gy = 2.0 * (gy + d.1);
            }
            None
        })
        .collect()
}

/// Bilinear samples of `p` on an `n` x `n` grid of unit spacing whose first sample is at
/// (`u`, `v`) (pixels of `p`), held at the edges. All samples share the fractions of `u` and `v`,
/// so the weights are worked out once.
fn window(p: &Plane, u: f64, v: f64, n: usize, out: &mut Vec<f64>) {
    out.clear();
    let (fu, fv) = (u.floor(), v.floor());
    let (ax, ay) = (u - fu, v - fv);
    let (x0, y0) = (fu as i64, fv as i64);
    let (wmax, hmax) = (p.w as i64 - 1, p.h as i64 - 1);
    let xs: Vec<(usize, usize)> = (0..n as i64)
        .map(|i| {
            let x = x0.saturating_add(i);
            (
                x.clamp(0, wmax) as usize,
                x.saturating_add(1).clamp(0, wmax) as usize,
            )
        })
        .collect();
    for j in 0..n as i64 {
        let y = y0.saturating_add(j);
        let ra = y.clamp(0, hmax) as usize * p.w;
        let rb = y.saturating_add(1).clamp(0, hmax) as usize * p.w;
        for &(xa, xb) in &xs {
            let (p00, p10) = (p.px[ra + xa] as f64, p.px[ra + xb] as f64);
            let (p01, p11) = (p.px[rb + xa] as f64, p.px[rb + xb] as f64);
            let top = p00 + (p10 - p00) * ax;
            let bottom = p01 + (p11 - p01) * ax;
            out.push(top + (bottom - top) * ay);
        }
    }
}

/// The shift of the window around (`u`, `v`) of `a` in `b`, starting at (`gx`, `gy`) (pixels of
/// this level).
fn solve(a: &Plane, b: &Plane, u: f64, v: f64, gx: f64, gy: f64) -> ((f64, f64), bool) {
    let n = (2 * HALF + 1) as usize;
    let m = n + 2;
    // The window with a ring around it, for the gradients.
    let mut big = Vec::with_capacity(m * m);
    window(a, u - HALF as f64 - 1.0, v - HALF as f64 - 1.0, m, &mut big);
    let mut ia = Vec::with_capacity(n * n);
    let mut ix = Vec::with_capacity(n * n);
    let mut iy = Vec::with_capacity(n * n);
    let (mut gxx, mut gxy, mut gyy) = (0.0f64, 0.0f64, 0.0f64);
    for j in 0..n {
        for i in 0..n {
            let k = (j + 1) * m + i + 1;
            let dx = 0.5 * (big[k + 1] - big[k - 1]);
            let dy = 0.5 * (big[k + m] - big[k - m]);
            gxx += dx * dx;
            gxy += dx * dy;
            gyy += dy * dy;
            ia.push(big[k]);
            ix.push(dx);
            iy.push(dy);
        }
    }
    let det = gxx * gyy - gxy * gxy;
    let area = (n * n) as f64;
    if det <= 1e-2 * area * area {
        return ((0.0, 0.0), false);
    }
    let (mut dx, mut dy) = (0.0f64, 0.0f64);
    let mut wb = Vec::with_capacity(n * n);
    for _ in 0..12 {
        window(
            b,
            u - HALF as f64 + gx + dx,
            v - HALF as f64 + gy + dy,
            n,
            &mut wb,
        );
        let (mut bx, mut by) = (0.0f64, 0.0f64);
        for k in 0..n * n {
            let it = ia[k] - wb[k];
            bx += it * ix[k];
            by += it * iy[k];
        }
        let ex = (gyy * bx - gxy * by) / det;
        let ey = (gxx * by - gxy * bx) / det;
        dx += ex;
        dy += ey;
        if ex * ex + ey * ey < 1e-4 {
            break;
        }
    }
    ((dx, dy), dx.is_finite() && dy.is_finite())
}

fn hyp(x: f64, y: f64) -> f64 {
    (x * x + y * y).sqrt()
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

impl Follower {
    /// How much the object grew since the previous frame, by the flow of points inside its oval
    /// (the box's corners are mostly background): points followed forward and back to within
    /// the median error of where they started vote with the change of their distances. `None`
    /// when too few points can be followed or the change is not plausible for one frame.
    pub(super) fn flow_scale(&self, prev: &Pyramid, pyr: &Pyramid) -> Option<f64> {
        let (bw, bh) = (self.bw * self.s, self.bh * self.s);
        let mut pts = Vec::with_capacity(100);
        for j in 0..10 {
            for i in 0..10 {
                let (u, v) = ((i as f64 + 0.5) / 5.0 - 1.0, (j as f64 + 0.5) / 5.0 - 1.0);
                if u * u + v * v <= 0.81 {
                    pts.push((self.cx + u * bw / 2.0, self.cy + v * bh / 2.0));
                }
            }
        }
        let size = bw.min(bh);
        let mut top = 0;
        while top + 1 < pyr.levels.len().min(prev.levels.len())
            && ((1u64 << (top + 1)) as f64) * (2 * HALF + 1) as f64 <= size.max(16.0)
        {
            top += 1;
        }
        let ahead = lk(prev, pyr, &pts, top);
        let found: Vec<(f64, f64)> = ahead
            .iter()
            .map(|p| p.unwrap_or((f64::NAN, f64::NAN)))
            .collect();
        let back = lk(pyr, prev, &found, top);
        let mut good: Vec<(usize, f64)> = Vec::new();
        for k in 0..pts.len() {
            if let (Some(f), Some(b)) = (ahead[k], back[k])
                && f.0.is_finite()
            {
                good.push((k, hyp(b.0 - pts[k].0, b.1 - pts[k].1)));
            }
        }
        if good.len() < 10 {
            return None;
        }
        let mut errs: Vec<f64> = good.iter().map(|g| g.1).collect();
        let med = median(&mut errs);
        if med > 0.1 * size + 1.0 {
            return None;
        }
        let kept: Vec<usize> = good.iter().filter(|g| g.1 <= med).map(|g| g.0).collect();
        let mut ratios = Vec::new();
        for (a, &i) in kept.iter().enumerate() {
            for &j in &kept[a + 1..] {
                let d0 = hyp(pts[i].0 - pts[j].0, pts[i].1 - pts[j].1);
                let d1 = hyp(found[i].0 - found[j].0, found[i].1 - found[j].1);
                if d0 > 0.5 * size {
                    ratios.push(d1 / d0);
                }
            }
        }
        if ratios.len() < 10 {
            return None;
        }
        let ratio = median(&mut ratios);
        (0.8..=1.25).contains(&ratio).then_some(ratio)
    }
}
