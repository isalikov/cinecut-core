//! Flicker of artificial light in footage (D79). Lamps on mains power pulse 100 or 120 times a
//! second. A camera samples that once a frame, so the picture pulses or, as a sensor is read line
//! by line, bands roll through it. The light is a wave with one frequency and one phase for the
//! whole frame, shifted from line to line by the same amount: found as a peak in the spectrum over
//! time and lines, in step side by side across the frame, which moving things are not. Its
//! amplitude is then followed in time, for each part of the frame and each colour, and the gain
//! that undoes it is given for every frame. What is no such wave (a lamp switched on, a cloud,
//! the camera's own exposure, movement) is left as it is.

use std::f64::consts::TAU;

/// Frames come to the analysis as `SIDE` x `SIDE` means of R'G'B', 0..1.
pub const SIDE: usize = 64;
/// The frame is corrected in this many parts side by side across the lines.
pub const PARTS: usize = 4;
/// Gains of one frame: `SIDE` lines of `PARTS` parts of R, G, B.
pub const GAINS: usize = SIDE * PARTS * 3;

/// Footage is measured in stretches of about this many frames.
pub const STRETCH: usize = 18_000;
/// Fewer frames than this say nothing about a wave.
const MIN_FRAMES: usize = 24;
/// Frames of one spectrum, and how far apart spectra start.
const SPAN: usize = 256;
const HOP: usize = 128;
/// Waves of up to this many periods over the frame's lines are looked for, in quarters.
const MAX_K: i32 = 8;
const KS: usize = (MAX_K as usize * 2) * 4 + 1;
/// The slowest wave (Hz) told from changes of the scene.
const SLOWEST: f64 = 1.5;
/// A wave stands at least this far above its neighbourhood in the spectrum...
const CLEAR: f64 = 40.0;
/// ... and is in step across the frame: 1 when all its parts are, 1 / `PARTS` by chance.
const IN_STEP: f64 = 0.6;
/// The smallest wave worth a correction (of the encoded value, relative).
const SMALLEST: f64 = 0.0015;
const MOST_WAVES: usize = 5;
/// The most periods light of mains has over a frame: 120 pulses a second, lines read in 1/25 s.
const STEEPEST: f64 = 4.8;

/// Which way the sensor was read: line by line down the frame, or across it (upright footage
/// of a turned camera).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Down,
    Across,
}

/// A wave of light: its frequency as the frames show it and its periods over the frame's lines
/// (negative: it runs the other way).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wave {
    pub hz: f64,
    pub periods: f64,
    /// Its mean relative amplitude where it is seen.
    pub depth: f64,
}

/// The flicker of a source.
#[derive(Debug, Clone, PartialEq)]
pub struct Flicker {
    pub axis: Axis,
    pub waves: Vec<Wave>,
    /// What is added to an encoded value before the gain (and taken away after it): light that
    /// is multiplied multiplies `v + lift`, as tone curves are a power with an offset.
    pub lift: f64,
}

/// Collects the frames of a source and finds its flicker.
#[derive(Debug, Clone, Default)]
pub struct Analyzer {
    /// Each frame's time in seconds.
    times: Vec<f64>,
    /// Frames a second, and each frame's place on a regular clock (a frame left out leaves a
    /// hole); known at the end.
    rate: f64,
    at: Vec<usize>,
    /// Per axis: `SIDE` lines x `PARTS` x RGB, in 1/65535.
    strips: [Vec<u16>; 2],
}

type C = (f64, f64);

fn cis(a: f64) -> C {
    (a.cos(), a.sin())
}
fn mul(a: C, b: C) -> C {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}
fn norm2(a: C) -> f64 {
    a.0 * a.0 + a.1 * a.1
}

const LUMA: [f64; 3] = [0.25, 0.6, 0.15];

impl Analyzer {
    pub fn new() -> Analyzer {
        Analyzer {
            times: Vec::new(),
            rate: 0.0,
            at: Vec::new(),
            strips: [Vec::new(), Vec::new()],
        }
    }

    pub fn frames(&self) -> usize {
        self.times.len()
    }

    /// Puts the frames on a regular clock, as a camera takes them: its rate is the mean of the
    /// steps between frames, those over a frame left out aside.
    fn clock(&mut self) {
        let steps: Vec<f64> = self.times.windows(2).map(|w| w[1] - w[0]).collect();
        let mut sorted = steps.clone();
        sorted.sort_by(f64::total_cmp);
        let middle = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
        let regular = || steps.iter().filter(|s| (*s / middle - 1.0).abs() < 0.5);
        self.rate = regular().count() as f64 / regular().sum::<f64>();
        self.at.clear();
        if !self.rate.is_finite() {
            return;
        }
        let mut place = 0;
        self.at.push(place);
        for s in steps {
            place += (s * self.rate).round().clamp(1.0, 1e5) as usize;
            self.at.push(place);
        }
    }

    /// The next frame, shown from `t` seconds: `SIDE` x `SIDE` RGB, 16 bits a value.
    pub fn push(&mut self, t: f64, px: &[u16]) {
        self.times.push(t);
        let wide = SIDE / PARTS;
        for (axis, out) in self.strips.iter_mut().enumerate() {
            for line in 0..SIDE {
                for part in 0..PARTS {
                    let mut sum = [0u32; 3];
                    for k in part * wide..(part + 1) * wide {
                        let i = match axis {
                            0 => line * SIDE + k,
                            _ => k * SIDE + line,
                        };
                        for (s, v) in sum.iter_mut().zip(&px[i * 3..i * 3 + 3]) {
                            *s += u32::from(*v);
                        }
                    }
                    out.extend(sum.map(|s| (s / wide as u32) as u16));
                }
            }
        }
    }

    /// The flicker, or `None` when no wave of light is clear. `out` gets the gains of each
    /// frame in turn (`GAINS` values), only when there is one. `known`: the axis and the lift
    /// found in an earlier stretch of the same source.
    pub fn finish(
        mut self,
        known: Option<(Axis, f64)>,
        out: &mut dyn FnMut(usize, &[f32]),
    ) -> Option<Flicker> {
        self.clock();
        if self.at.len() < MIN_FRAMES || self.rate < 2.0 * SLOWEST {
            return None;
        }
        if let Some((axis, lift)) = known {
            let found = self.find(usize::from(axis == Axis::Across), lift);
            return (!found.is_empty()).then(|| self.even(axis, lift, &found, out));
        }
        let first = |axis| self.find(axis, 0.1);
        let (down, across) = (first(0), first(1));
        let total = |w: &[Found]| w.iter().map(|w| w.score).fold(0.0, f64::max);
        let (axis, mut found) = match total(&across) > 1.5 * total(&down) {
            true => (1, across),
            false => (0, down),
        };
        if found.is_empty() {
            return None;
        }
        let lift = self.lift(axis, &found);
        if lift != 0.1 {
            let again = self.find(axis, lift);
            if !again.is_empty() {
                found = again;
            }
        }
        let axis = if axis == 0 { Axis::Down } else { Axis::Across };
        Some(self.even(axis, lift, &found, out))
    }

    fn even(
        &self,
        axis: Axis,
        lift: f64,
        found: &[Found],
        out: &mut dyn FnMut(usize, &[f32]),
    ) -> Flicker {
        let depth = self.correct(usize::from(axis == Axis::Across), lift, found, out);
        Flicker {
            axis,
            waves: (found.iter().zip(depth))
                .map(|(w, depth)| Wave {
                    hz: w.nu * self.rate,
                    periods: w.k,
                    depth,
                })
                .collect(),
            lift,
        }
    }

    /// Log of `v + lift` of frames `from..to` on the clock, less its slow part, and the weight of
    /// each value (0 in holes, and where the picture is clipped).
    fn swing(&self, axis: usize, lift: f64, from: usize, to: usize) -> Swing {
        let sigma = 0.25 * self.rate;
        let pad = (3.0 * sigma).ceil() as usize;
        let (a, z) = (from.saturating_sub(pad), to + pad);
        let (i0, i1) = (
            self.at.partition_point(|&p| p < a),
            self.at.partition_point(|&p| p < z),
        );
        let strips = &self.strips[axis];
        let n = to - from;
        let kernel: Vec<f32> = (0..=pad)
            .map(|d| (-0.5 * (d as f64 / sigma).powi(2)).exp() as f32)
            .collect();
        let mut out = Swing {
            n,
            v: vec![0.0; n * GAINS],
            w: vec![0.0; n * GAINS],
        };
        let mut column = vec![(0.0f32, 0.0f32); z - a];
        for c in 0..GAINS {
            column.fill((0.0, 0.0));
            for i in i0..i1 {
                let v = f64::from(strips[i * GAINS + c]) / 65535.0;
                // Nothing is learnt from clipped or black picture.
                let w = ((0.97 - v) / 0.07).clamp(0.0, 1.0) * ((v - 0.01) / 0.03).clamp(0.0, 1.0);
                column[self.at[i] - a] = ((v + lift).ln() as f32, w as f32);
            }
            for k in 0..n {
                let at = from + k - a;
                let (v, w) = column[at];
                if w <= 0.0 {
                    continue;
                }
                let (mut s, mut t) = (0.0f32, 0.0f32);
                for (d, g) in kernel.iter().enumerate() {
                    for x in [at.checked_sub(d), (d > 0).then_some(at + d)] {
                        if let Some(&(y, u)) = x.and_then(|x| column.get(x)) {
                            s += y * u * g;
                            t += u * g;
                        }
                    }
                }
                let d = v - s / t;
                // A cut or something large passing is no flicker.
                if d.abs() < 0.7 {
                    out.v[k * GAINS + c] = d;
                    out.w[k * GAINS + c] = w;
                }
            }
        }
        out
    }

    fn spans(&self) -> Vec<(usize, usize)> {
        let len = self.at.last().map_or(0, |p| p + 1);
        if len <= SPAN {
            return vec![(0, len)];
        }
        let mut v: Vec<_> = (0..)
            .map(|i| i * HOP)
            .take_while(|s| s + SPAN <= len)
            .map(|s| (s, s + SPAN))
            .collect();
        if v.last().is_some_and(|x| x.1 < len) {
            v.push((len - SPAN, len));
        }
        v
    }

    /// The waves that stand out of the spectrum over time and lines, strongest first.
    fn find(&self, axis: usize, lift: f64) -> Vec<Found> {
        let half = SPAN / 2;
        let spans = self.spans();
        // A short span shows waves as broad peaks.
        let broad = SPAN as f64 / (spans[0].1 - spans[0].0) as f64;
        let (guard, reach) = (
            (3.0 * broad).ceil() as usize,
            (12.0 * broad).ceil() as usize,
        );
        let low = (SLOWEST / self.rate * SPAN as f64).ceil().max(3.0 * broad) as usize;
        let mut best = vec![(0.0f64, 0.0f64, 0.0f64); (half + 1) * KS];
        let mut seen = vec![0u32; (half + 1) * KS];
        for &(from, to) in &spans {
            let s = self.swing(axis, lift, from, to);
            let (power, step) = s.spectrum();
            for nu in low..=half {
                // The neighbourhood: near frequencies, all slopes.
                let mut near: Vec<f64> = (nu.saturating_sub(reach).max(low)
                    ..=(nu + reach).min(half))
                    .filter(|x| x.abs_diff(nu) > guard)
                    .flat_map(|x| power[x * KS..(x + 1) * KS].iter().copied())
                    .collect();
                let mid = near.len() / 2;
                let floor = near
                    .select_nth_unstable_by(mid, f64::total_cmp)
                    .1
                    .max(1e-12);
                for k in 0..KS {
                    let i = nu * KS + k;
                    // And the same slope: a sudden change is in all frequencies at once.
                    let mut along: Vec<f64> = (nu.saturating_sub(reach).max(low)
                        ..=(nu + reach).min(half))
                        .filter(|x| x.abs_diff(nu) > guard)
                        .map(|x| power[x * KS + k])
                        .collect();
                    let mid = along.len() * 3 / 4;
                    let along = *along.select_nth_unstable_by(mid, f64::total_cmp).1;
                    let score = power[i] / floor.max(along);
                    if score > CLEAR * 0.5 {
                        seen[i] += 1;
                    }
                    if score > best[i].0 {
                        best[i] = (score, step[i], power[i]);
                    }
                }
            }
        }
        let mut found: Vec<Found> = Vec::new();
        let mut order: Vec<usize> = (low * KS..(half + 1) * KS).collect();
        order.sort_by(|a, b| best[*b].2.total_cmp(&best[*a].2));
        for i in order {
            let (score, step, power) = best[i];
            let depth = 2.0 * (power / PARTS as f64).sqrt();
            if found.len() == MOST_WAVES || depth < SMALLEST {
                break;
            }
            let (nu, k) = (i / KS, i % KS);
            let w = Found {
                nu: nu as f64 / SPAN as f64,
                k: k as f64 * 0.25 - f64::from(MAX_K),
                score,
            };
            if score < CLEAR || step < IN_STEP || (spans.len() > 3 && seen[i] < 2) {
                continue;
            }
            // Light runs one way over the lines: what goes both ways alike is something that
            // shakes.
            let back = best[nu * KS + (KS - 1 - k)].2;
            if w.k.abs() >= 1.0 && back > 0.2 * power {
                continue;
            }
            let fits = match found.first() {
                None => self.mains(w.nu, broad) && w.k.abs() <= STEEPEST,
                Some(f) => {
                    let m = found.len() + 1;
                    (2..=MOST_WAVES + 1).any(|m| {
                        let (nu, k) = overtone(f, m);
                        let far = (1.5 + 0.5 * m as f64) * broad / SPAN as f64;
                        (nu - w.nu).abs() <= far && (k - w.k).abs() <= 0.2 + 0.13 * m as f64
                    }) && found[1..].iter().all(|o| {
                        (o.k - w.k).abs() > 1.0 || (o.nu - w.nu).abs() * SPAN as f64 > 5.0 * broad
                    }) && m <= MOST_WAVES
                }
            };
            if fits {
                found.push(w);
            }
        }
        for w in &mut found {
            self.refine(axis, lift, &spans, w);
        }
        found
    }

    /// The frequency and slope of `w` between the steps of the spectrum: where its power over the
    /// spans that show it best is greatest.
    fn refine(&self, axis: usize, lift: f64, spans: &[(usize, usize)], w: &mut Found) {
        let mut swings: Vec<(f64, Swing)> = Vec::new();
        for &(from, to) in spans.iter().step_by(spans.len().div_ceil(12)) {
            let s = self.swing(axis, lift, from, to);
            swings.push((s.power(w.nu, w.k), s));
        }
        swings.sort_by(|a, b| b.0.total_cmp(&a.0));
        swings.truncate(3);
        let power = |nu: f64, k: f64| swings.iter().map(|s| s.1.power(nu, k)).sum::<f64>();
        let (mut dn, mut dk) = (0.5 / swings[0].1.n as f64, 0.125);
        let mut best = power(w.nu, w.k);
        for _ in 0..7 {
            for (n, k) in [
                (dn, 0.0),
                (-dn, 0.0),
                (0.0, dk),
                (0.0, -dk),
                (dn, dk),
                (-dn, -dk),
                (dn, -dk),
                (-dn, dk),
            ] {
                let p = power(w.nu + n, w.k + k);
                if p > best {
                    best = p;
                    w.nu += n;
                    w.k += k;
                }
            }
            dn *= 0.6;
            dk *= 0.6;
        }
    }

    /// Whether frames show light of 100 or 120 pulses a second at `nu` periods a frame.
    fn mains(&self, nu: f64, broad: f64) -> bool {
        let near = 0.35 / self.rate + broad / SPAN as f64;
        [100.0f64, 120.0].iter().any(|hz| {
            let x = hz / self.rate;
            ((x - x.round()).abs() - nu).abs() <= near
        })
    }

    /// The offset of the tone curve for which the wave is equally deep in dark and light parts.
    fn lift(&self, axis: usize, found: &[Found]) -> f64 {
        let w = found[0];
        let mut spans = self.spans();
        let skip = spans.len().div_ceil(8);
        spans = spans.into_iter().step_by(skip).collect();
        let spread = |lift: f64| {
            let (mut sum, mut all) = (0.0, 0.0);
            for &(from, to) in &spans {
                let s = self.swing(axis, lift, from, to);
                for c in 0..3 {
                    let (mut z, mut p) = ((0.0, 0.0), 0.0);
                    let mut count = 0.0;
                    for cell in (c..GAINS).step_by(3) {
                        let line = cell / (PARTS * 3);
                        let (mut a, mut u) = ((0.0, 0.0), 0.0);
                        for n in 0..s.n {
                            let g = f64::from(s.w[n * GAINS + cell]);
                            let v = f64::from(s.v[n * GAINS + cell]) * g;
                            let e = cis(-TAU * (w.nu * n as f64 + w.k * line as f64 / SIDE as f64));
                            a = (a.0 + v * e.0, a.1 + v * e.1);
                            u += g;
                        }
                        if u > 0.5 * s.n as f64 {
                            a = (a.0 / u, a.1 / u);
                            z = (z.0 + a.0, z.1 + a.1);
                            p += norm2(a);
                            count += 1.0;
                        }
                    }
                    if count > 0.0 {
                        sum += norm2(z) / count;
                        all += p;
                    }
                }
            }
            1.0 - sum / f64::max(all, 1e-15)
        };
        let mut best = (spread(0.1) * 0.9, 0.1);
        for lift in [0.02, 0.05, 0.2, 0.5, 1.5] {
            let s = spread(lift);
            if s < best.0 {
                best = (s, lift);
            }
        }
        best.1
    }

    /// The gains of every frame, in blocks; gives each wave's mean depth.
    fn correct(
        &self,
        axis: usize,
        lift: f64,
        found: &[Found],
        out: &mut dyn FnMut(usize, &[f32]),
    ) -> Vec<f64> {
        const BLOCK: usize = 1024;
        let sigma = 0.35 * self.rate;
        let pad = (3.0 * sigma).ceil() as usize;
        let len = self.at.last().map_or(0, |p| p + 1);
        let mut depth = vec![(0.0, 0.0); found.len()];
        let mut i = 0;
        for start in (0..len).step_by(BLOCK) {
            let end = (start + BLOCK).min(len);
            let (from, to) = (start.saturating_sub(pad), (end + pad).min(len));
            let mut s = self.swing(axis, lift, from, to);
            let mut flicker = vec![0.0f32; s.v.len()];
            // Each wave is measured again once the others are taken away, and lines where
            // something else moves count less.
            let mut parts: Vec<Vec<f32>> = vec![Vec::new(); found.len()];
            for pass in 0..3 {
                for (j, w) in found.iter().enumerate() {
                    if pass > 0 {
                        for (x, y) in s.v.iter_mut().zip(&parts[j]) {
                            *x += y;
                        }
                    }
                    let (wave, d) = s.follow(w, from, self.rate, sigma);
                    for (x, y) in s.v.iter_mut().zip(&wave) {
                        *x -= y;
                    }
                    if pass == 2 {
                        depth[j].0 += d;
                        depth[j].1 += 1.0;
                    }
                    parts[j] = wave;
                }
                if pass == 0 {
                    s.calm();
                }
            }
            for p in &parts {
                for (x, y) in flicker.iter_mut().zip(p) {
                    *x += y;
                }
            }
            let mut gains = [0.0f32; GAINS];
            while i < self.at.len() && self.at[i] < end {
                let n = (self.at[i] - from) * GAINS;
                for (g, f) in gains.iter_mut().zip(&flicker[n..n + GAINS]) {
                    *g = (-f).exp().clamp(0.55, 1.8);
                }
                out(i, &gains);
                i += 1;
            }
        }
        depth
            .into_iter()
            .map(|(s, n)| s / f64::max(n, 1.0))
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
struct Found {
    /// Periods a frame, and over the lines of a frame.
    nu: f64,
    k: f64,
    score: f64,
}

/// Where frames show the `m`-th overtone of the wave `f` (its `m` times as fast part).
fn overtone(f: &Found, m: usize) -> (f64, f64) {
    let x = f.nu * m as f64;
    let (nu, k) = (x - x.round(), f.k * m as f64);
    if nu < 0.0 { (-nu, -k) } else { (nu, k) }
}

/// Values of `n` frames and their weights.
struct Swing {
    n: usize,
    v: Vec<f32>,
    w: Vec<f32>,
}

impl Swing {
    /// The power of one wave in step across the frame.
    fn power(&self, nu: f64, k: f64) -> f64 {
        let lines: Vec<C> = (0..SIDE)
            .map(|l| {
                let g = 1.0 - (TAU * (l as f64 + 0.5) / SIDE as f64).cos();
                let e = cis(-TAU * k * l as f64 / SIDE as f64);
                (g * e.0, g * e.1)
            })
            .collect();
        let mut z = (0.0, 0.0);
        for n in 0..self.n {
            let g = 1.0 - (TAU * (n as f64 + 0.5) / self.n as f64).cos();
            let mut row = (0.0, 0.0);
            for (l, e) in lines.iter().enumerate() {
                let i = (n * SIDE + l) * PARTS * 3;
                let v: f64 = (i..i + PARTS * 3)
                    .map(|i| f64::from(self.v[i] * self.w[i]) * LUMA[i % 3])
                    .sum();
                row = (row.0 + v * e.0, row.1 + v * e.1);
            }
            let t = mul(row, cis(-TAU * nu * n as f64));
            z = (z.0 + g * t.0, z.1 + g * t.1);
        }
        norm2(z) / (self.n as f64 * SIDE as f64).powi(2) / PARTS as f64
    }

    /// The power of waves in step across the frame (`[frequency][slope]`), and how far they are
    /// in step.
    fn spectrum(&self) -> (Vec<f64>, Vec<f64>) {
        let half = SPAN / 2;
        let turn: Vec<C> = (0..SPAN)
            .map(|i| cis(-TAU * i as f64 / SPAN as f64))
            .collect();
        let hann: Vec<f64> = (0..self.n)
            .map(|n| 1.0 - (TAU * (n as f64 + 0.5) / self.n as f64).cos())
            .collect();
        let slopes: Vec<C> = (0..KS * SIDE)
            .map(|i| {
                let k = (i / SIDE) as f64 * 0.25 - f64::from(MAX_K);
                cis(-TAU * k * (i % SIDE) as f64 / SIDE as f64)
            })
            .collect();
        let mut sums = vec![[(0.0, 0.0); PARTS]; (half + 1) * KS];
        for part in 0..PARTS {
            let mut lines = vec![(0.0, 0.0); (half + 1) * SIDE];
            for line in 0..SIDE {
                let mut buf = vec![(0.0, 0.0); SPAN];
                let cell = (line * PARTS + part) * 3;
                for (n, x) in buf.iter_mut().enumerate().take(self.n) {
                    let i = n * GAINS + cell;
                    let v: f64 = (0..3)
                        .map(|c| f64::from(self.v[i + c] * self.w[i + c]) * LUMA[c])
                        .sum();
                    x.0 = v * hann[n] / self.n as f64;
                }
                fft(&mut buf, &turn);
                for nu in 0..=half {
                    lines[nu * SIDE + line] = buf[nu];
                }
            }
            for (i, sum) in sums.iter_mut().enumerate() {
                let (nu, k) = (i / KS, i % KS);
                let mut z = (0.0, 0.0);
                for line in 0..SIDE {
                    let t = mul(lines[nu * SIDE + line], slopes[k * SIDE + line]);
                    let g = 1.0 - (TAU * (line as f64 + 0.5) / SIDE as f64).cos();
                    z = (z.0 + g * t.0, z.1 + g * t.1);
                }
                sum[part] = (z.0 / SIDE as f64, z.1 / SIDE as f64);
            }
        }
        sums.iter()
            .map(|p| {
                let z = p.iter().fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
                let all: f64 = p.iter().map(|x| norm2(*x)).sum();
                let sum = norm2(z) / PARTS as f64;
                (sum, sum / all.max(1e-30))
            })
            .unzip()
    }

    /// The wave `w` as it is in every value: its amplitude and phase followed in time for each
    /// part and colour, as far as they stand out of the noise around its frequency. Gives the
    /// wave and its mean depth.
    fn follow(&self, w: &Found, from: usize, rate: f64, sigma: f64) -> (Vec<f32>, f64) {
        const SETS: usize = PARTS * 3;
        let aside = (1.3 / rate).max(1.1 / (TAU * sigma) * 2.5);
        // What the slow part taken away took of the wave.
        let kept = 1.0 - (-0.5 * (TAU * w.nu * 0.25 * rate).powi(2)).exp();
        let lines: Vec<C> = (0..SIDE)
            .map(|l| cis(-TAU * w.k * l as f64 / SIDE as f64))
            .collect();
        let mut series = vec![[((0.0, 0.0), 0.0); SETS]; self.n];
        for (n, row) in series.iter_mut().enumerate() {
            for (l, e) in lines.iter().enumerate() {
                let i = (n * SIDE + l) * SETS;
                for (c, x) in row.iter_mut().enumerate() {
                    let u = f64::from(self.w[i + c]);
                    let v = f64::from(self.v[i + c]) * u;
                    x.0 = (x.0.0 + v * e.0, x.0.1 + v * e.1);
                    x.1 += u;
                }
            }
        }
        let pad = (3.0 * sigma).ceil() as usize;
        let kernel: Vec<f64> = (0..=pad)
            .map(|d| (-0.5 * (d as f64 / sigma).powi(2)).exp())
            .collect();
        let at = |nu: f64, n: usize| -> [C; SETS] {
            let mut z = [((0.0, 0.0), 0.0); SETS];
            for m in n.saturating_sub(pad)..(n + pad + 1).min(self.n) {
                let g = kernel[m.abs_diff(n)];
                let e = cis(-TAU * nu * (from + m) as f64);
                for (x, s) in z.iter_mut().zip(&series[m]) {
                    let t = mul(s.0, e);
                    x.0 = (x.0.0 + g * t.0, x.0.1 + g * t.1);
                    x.1 += g * s.1;
                }
            }
            z.map(|(a, u)| {
                let u = f64::max(u, 1e-9);
                (2.0 * a.0 / u / kept, 2.0 * a.1 / u / kept)
            })
        };
        let mut out = vec![0.0f32; self.v.len()];
        let mut depth = 0.0;
        // The amplitude changes slowly: a few values a second, straight lines between.
        let step = (rate * 0.1).floor().max(1.0) as usize;
        let knots: Vec<[C; SETS]> = (0..self.n.div_ceil(step) + 1)
            .map(|i| {
                let n = (i * step).min(self.n - 1);
                let a = at(w.nu, n);
                let sides: Vec<[C; SETS]> = [-1.5, -1.0, 1.0, 1.5]
                    .iter()
                    .map(|k| w.nu + k * aside)
                    .filter(|nu| (0.0..=0.5).contains(nu))
                    .map(|nu| at(nu, n))
                    .collect();
                let noise = |c: usize| {
                    sides.iter().map(|s| norm2(s[c])).sum::<f64>() / sides.len().max(1) as f64
                };
                let mut b = [(0.0, 0.0); SETS];
                for c in 0..3 {
                    // The frame as a whole, then each part's own difference from it.
                    let of = |f: &dyn Fn(usize) -> f64| {
                        (0..PARTS).map(|p| f(p * 3 + c)).sum::<f64>() / PARTS as f64
                    };
                    let mean = (of(&|i| a[i].0), of(&|i| a[i].1));
                    let n2 = of(&noise);
                    let whole = (1.0 - 2.0 * n2 / PARTS as f64 / norm2(mean).max(1e-15)).max(0.0);
                    for p in 0..PARTS {
                        let i = p * 3 + c;
                        let d = (a[i].0 - mean.0, a[i].1 - mean.1);
                        let own = (1.0 - 3.0 * noise(i) / norm2(d).max(1e-15)).max(0.0);
                        b[i] = (mean.0 * whole + d.0 * own, mean.1 * whole + d.1 * own);
                    }
                }
                b
            })
            .collect();
        for n in 0..self.n {
            let (i, f) = (n / step, (n % step) as f64 / step as f64);
            let turn = cis(TAU * w.nu * (from + n) as f64);
            let a: Vec<C> = (0..SETS)
                .map(|c| {
                    let (p, q) = (knots[i][c], knots[i + 1][c]);
                    (p.0 + (q.0 - p.0) * f, p.1 + (q.1 - p.1) * f)
                })
                .collect();
            depth += a.iter().map(|x| norm2(*x).sqrt()).sum::<f64>() / SETS as f64;
            for (l, e) in lines.iter().enumerate() {
                let t = mul(turn, (e.0, -e.1));
                let row = (n * SIDE + l) * SETS;
                for (c, x) in a.iter().enumerate() {
                    out[row + c] = (x.0 * t.0 - x.1 * t.1) as f32;
                }
            }
        }
        (out, depth / self.n as f64)
    }

    /// Lines where the picture still changes after the waves are gone count less, for about half
    /// a second around the change.
    fn calm(&mut self) {
        const RUN: usize = 15;
        for cell in 0..GAINS {
            let sq: Vec<f32> = (0..self.n)
                .map(|n| self.v[n * GAINS + cell].powi(2))
                .collect();
            for n in 0..self.n {
                let r = &sq[n.saturating_sub(RUN)..(n + RUN + 1).min(self.n)];
                let var = r.iter().sum::<f32>() / r.len() as f32;
                self.w[n * GAINS + cell] *= 1e-4 / (1e-4 + var);
            }
        }
    }
}

/// An in-place FFT of a power of two of values; `turn` holds the roots of one.
fn fft(x: &mut [C], turn: &[C]) {
    let n = x.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            x.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        for s in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let t = mul(x[s + k + len / 2], turn[k * n / len]);
                let u = x[s + k];
                x[s + k] = (u.0 + t.0, u.1 + t.1);
                x[s + k + len / 2] = (u.0 - t.0, u.1 - t.1);
            }
        }
        len *= 2;
    }
}

#[cfg(test)]
mod tests;
