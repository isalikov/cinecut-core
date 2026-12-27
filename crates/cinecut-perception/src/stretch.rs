//! Sound along a clip's time map, its pitch kept: speed ramps and freezes.
//!
//! WSOLA (waveform-similarity overlap-add). The output is made of windows of `2·hop` samples, one
//! every `hop`, each a piece of the source cross-faded into the one before (`3x² − 2x³`, whose two
//! halves sum to one). Every window takes its source position from the exact map (`Pace::src`) and
//! moves by at most `search` to the piece that continues the waveform best, so the pitch stays
//! and no drift builds up. Onsets (a sudden rise in loudness: a click, a plosive, a hit) are
//! played once and on time: the two windows that cover an onset's mapped time play the source in
//! step with it, the windows before end before the onset and the windows after start after it, so
//! slowed sound does not repeat its attack early (a slowed sound stretches what follows an onset
//! instead). Where the clip holds a frame the sound is silent, with short ramps outside the
//! silence.
//!
//! Everything is computed from the clip's first sample in plain `f32`/`f64` arithmetic, one clip
//! at a time: a range of a clip gets the samples the whole clip has there, on every machine and
//! however the source arrives in pieces. Memory stays bounded: source that no window can reach
//! any more is dropped.

use cinecut_model::pace::Pace;
use cinecut_model::time::Time;
use std::collections::VecDeque;

/// Half a window: 12 ms.
const HOP_MS: i64 = 12;
/// How far a window may move from its mapped position to continue the waveform: 8 ms, more than
/// half the period of a low voice.
const SEARCH_MS: i64 = 8;
/// Onset analysis frames: 2 ms.
const FRAME_MS: i64 = 2;
/// Fades of the sound at the edges of a silence (outside it): 5 ms.
const RAMP_MS: i64 = 5;
/// An onset is a frame at least this many times as loud (energy) as the loudest of the
/// `HISTORY` frames before it (10 dB in 2 ms after 20 ms without it).
const RISE: f64 = 10.0;
const HISTORY: usize = 10;
/// ... and louder than −50 dBFS (mean square).
const FLOOR: f64 = 1e-5;

fn ms(sr: u32, ms: i64) -> i64 {
    (sr as i64 * ms + 500) / 1000
}

/// `3x² − 2x³` on [0, 1]: rises from 0 to 1, and `smooth(x) + smooth(1 − x) = 1`.
fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// An onset that two windows play in step: source sample `c` at output sample `tau`, in windows
/// `q` and `q + 1` (the two whose spans contain `tau`).
#[derive(Debug, Clone, Copy)]
struct Onset {
    c: i64,
    tau: i64,
    q: i64,
}

/// The sound of one clip along its map: interleaved stereo `f32` source in, from the clip's in
/// point on, and interleaved stereo out, from the clip's first sample on, `total` samples.
pub struct Stretch<'a> {
    pace: &'a Pace,
    sr: u32,
    hop: i64,
    search: i64,
    frame: i64,
    ramp: i64,
    /// Weights of a window's rising half; its falling half is `1 − rise[j]`.
    rise: Vec<f32>,
    /// Source samples `[base, base + src.len() / 2)`, interleaved.
    src: Vec<f32>,
    base: i64,
    ended: bool,
    /// Onset analysis: frames below `scanned` are done; the energies of the last frames.
    scanned: i64,
    history: VecDeque<f64>,
    quiet_until: i64,
    /// Onsets played in step whose second window is not done; the last one whose is.
    onsets: VecDeque<Onset>,
    behind: Option<i64>,
    last_pair: i64,
    /// The next window, the source start of the one before, its falling half (weighted).
    m: i64,
    prev: i64,
    tail: Vec<f32>,
    /// Output samples written, of `total`.
    written: i64,
    total: i64,
    silences: Vec<(i64, i64)>,
    block: Vec<f32>,
    natural: Vec<f32>,
}

impl<'a> Stretch<'a> {
    /// The stretch of a clip with map `pace` at `sr` samples per second, `total` samples long.
    pub fn new(pace: &'a Pace, sr: u32, total: i64) -> Stretch<'a> {
        let hop = ms(sr, HOP_MS).max(8);
        let rise = (0..hop)
            .map(|j| smooth((j as f64 + 0.5) / hop as f64) as f32)
            .collect();
        let silences = (pace.silences().into_iter())
            .map(|(a, b)| (a.to_samples(sr), b.to_samples(sr)))
            .collect();
        Stretch {
            pace,
            sr,
            hop,
            search: ms(sr, SEARCH_MS).max(1),
            frame: ms(sr, FRAME_MS).max(1),
            ramp: ms(sr, RAMP_MS).max(1),
            rise,
            src: Vec::new(),
            base: 0,
            ended: false,
            scanned: 0,
            history: VecDeque::with_capacity(HISTORY + 1),
            quiet_until: 0,
            onsets: VecDeque::new(),
            behind: None,
            last_pair: i64::MIN / 2,
            m: 0,
            prev: 0,
            tail: vec![0.0; 2 * hop as usize],
            written: 0,
            total: total.max(0),
            silences,
            block: Vec::with_capacity(2 * hop as usize),
            natural: Vec::with_capacity(hop as usize),
        }
    }

    /// True when the whole output has been written.
    pub fn done(&self) -> bool {
        self.written >= self.total
    }

    /// Takes the next source samples (interleaved stereo; an odd tail is ignored) and writes the
    /// output they complete to `out`, in order. Returns false once the whole output is written:
    /// no more source is needed.
    pub fn push(&mut self, src: &[f32], out: &mut dyn FnMut(&[f32])) -> bool {
        if self.done() {
            return false;
        }
        self.src.extend_from_slice(&src[..src.len() / 2 * 2]);
        self.scan();
        self.run(out);
        !self.done()
    }

    /// The source has ended: writes the rest of the output, with silence where the source is
    /// missing.
    pub fn finish(&mut self, out: &mut dyn FnMut(&[f32])) {
        self.ended = true;
        self.run(out);
    }

    fn available(&self) -> i64 {
        self.base + (self.src.len() / 2) as i64
    }

    fn sample(&self, i: i64) -> (f32, f32) {
        if i < self.base || i >= self.available() {
            return (0.0, 0.0);
        }
        let k = 2 * (i - self.base) as usize;
        (self.src[k], self.src[k + 1])
    }

    fn mono(&self, i: i64) -> f32 {
        let (l, r) = self.sample(i);
        0.5 * (l + r)
    }

    /// The source sample heard at output sample `n` (both from the clip's start).
    fn src_at(&self, n: i64) -> i64 {
        let s = self.pace.src(Time::from_samples(n, self.sr));
        s.saturating_sub(self.pace.src_in).to_samples(self.sr)
    }

    /// The output sample where source sample `c` is heard, `None` under a frozen frame.
    fn heard(&self, c: i64) -> Option<i64> {
        let s = self
            .pace
            .src_in
            .saturating_add(Time::from_samples(c, self.sr));
        let (a, b) = (self.pace.heard(s, false), self.pace.heard(s, true));
        (a == b).then(|| a.to_samples(self.sr))
    }

    /// Finds the onsets in the frames that arrived.
    fn scan(&mut self) {
        let f = self.frame;
        while self.scanned + f <= self.available() {
            let k0 = self.scanned;
            let (mut e, mut peak) = (0.0f64, 0.0f32);
            for i in k0..k0 + f {
                let x = self.mono(i);
                e += x as f64 * x as f64;
                peak = peak.max(x.abs());
            }
            let before = self.history.iter().fold(0.0f64, |a, &b| a.max(b));
            if self.history.len() == HISTORY
                && e > RISE * before
                && e >= FLOOR * f as f64
                && k0 + f > self.quiet_until
            {
                // The onset: the first sample at a quarter of the frame's peak, from the frame
                // before on (a rise that starts late in it).
                let from = (k0 - f).max(self.quiet_until).max(0);
                let c = (from..k0 + f)
                    .find(|&i| self.mono(i).abs() >= 0.25 * peak)
                    .unwrap_or(k0);
                self.quiet_until = c + 2 * self.hop;
                self.onset(c);
            }
            self.history.push_back(e);
            if self.history.len() > HISTORY {
                self.history.pop_front();
            }
            self.scanned += f;
        }
    }

    /// An onset at source sample `c`: played in step by the two windows around its mapped time,
    /// unless one of them is done or belongs to the onset before.
    fn onset(&mut self, c: i64) {
        let Some(tau) = self.heard(c) else {
            return;
        };
        let q = tau.div_euclid(self.hop);
        if q >= self.m && q >= self.last_pair + 2 {
            self.onsets.push_back(Onset { c, tau, q });
            self.last_pair = q;
        }
    }

    /// Makes the windows the source allows and writes what they complete.
    fn run(&mut self, out: &mut dyn FnMut(&[f32])) {
        let (hop, search) = (self.hop, self.search);
        while !self.done() {
            let center = self.m * hop;
            let ideal = self.src_at(center) - hop;
            let need = (ideal + search)
                .max(self.behind.map_or(i64::MIN, |c| c + search))
                .max(self.src_at(center + hop))
                + 2 * hop
                + 2 * self.frame;
            if !self.ended && self.scanned < need {
                break;
            }
            let start = self.start(center, ideal);
            self.window(start, center - hop, out);
            self.prev = start;
            self.m += 1;
            while let Some(o) = self.onsets.front().copied().filter(|o| o.q + 2 <= self.m) {
                self.behind = Some(o.c);
                self.onsets.pop_front();
            }
            self.trim(ideal);
        }
    }

    /// The source start of window `m` (centred on output sample `center`).
    fn start(&self, center: i64, ideal: i64) -> i64 {
        let (hop, search) = (self.hop, self.search);
        if let Some(o) = (self.onsets.iter()).find(|o| o.q == self.m || o.q + 1 == self.m) {
            return o.c - o.tau + center - hop;
        }
        let (mut lo, mut hi) = (ideal - search, ideal + search);
        if let Some(c) = self.behind
            && lo < c
        {
            lo = c;
            hi = hi.max(c + search);
        }
        if let Some(o) = self.onsets.iter().find(|o| o.q > self.m) {
            let limit = o.c - 2 * hop;
            if hi > limit {
                hi = limit;
                lo = lo.min(hi - search);
            }
        }
        if self.m == 0 {
            return ideal.clamp(lo, hi);
        }
        self.best(lo, hi, ideal)
    }

    /// The start in `[lo, hi]` whose first half is most like the continuation of the window
    /// before (normalized cross-correlation of the mono sound), the nearest to `ideal` among
    /// equals: on every fourth sample first, then around the best on all.
    fn best(&self, lo: i64, hi: i64, ideal: i64) -> i64 {
        let hop = self.hop;
        let natural = &self.natural;
        let score = |t: i64, step: usize| {
            let (mut ab, mut bb) = (0.0f64, 0.0f64);
            for j in (0..hop as usize).step_by(step) {
                let b = self.mono(t + j as i64) as f64;
                ab += natural[j] as f64 * b;
                bb += b * b;
            }
            ab / (bb + 1e-12).sqrt()
        };
        let better = |(s, t): (f64, i64), (bs, bt): (f64, i64)| {
            s > bs || (s == bs && (t - ideal).abs() < (bt - ideal).abs())
        };
        let mut best = (f64::NEG_INFINITY, lo);
        let mut t = lo;
        while t <= hi {
            let s = (score(t, 4), t);
            if better(s, best) {
                best = s;
            }
            t = if t < hi { (t + 4).min(hi) } else { hi + 1 };
        }
        let coarse = best.1;
        let mut best = (f64::NEG_INFINITY, coarse);
        for t in (coarse - 3).max(lo)..=(coarse + 3).min(hi) {
            let s = (score(t, 1), t);
            if better(s, best) {
                best = s;
            }
        }
        best.1
    }

    /// Adds the window that starts at source sample `start` and writes the `hop` output samples
    /// from `first` it completes.
    fn window(&mut self, start: i64, first: i64, out: &mut dyn FnMut(&[f32])) {
        let hop = self.hop;
        self.block.clear();
        for j in 0..hop as usize {
            let (l, r) = self.sample(start + j as i64);
            let w = self.rise[j];
            self.block.push(self.tail[2 * j] + w * l);
            self.block.push(self.tail[2 * j + 1] + w * r);
        }
        self.natural.clear();
        for j in 0..hop as usize {
            let (l, r) = self.sample(start + hop + j as i64);
            let w = 1.0 - self.rise[j];
            self.tail[2 * j] = w * l;
            self.tail[2 * j + 1] = w * r;
            self.natural.push(0.5 * (l + r));
        }
        // Silences, with their ramps.
        for &(a, b) in &self.silences {
            let (lo, hi) = (a - self.ramp, b + self.ramp);
            if hi <= first || lo >= first + hop {
                continue;
            }
            for j in 0..hop as usize {
                let n = first + j as i64;
                let g = if n < lo || n >= hi {
                    1.0
                } else if n < a {
                    smooth((a - n) as f64 / self.ramp as f64 - 0.5 / self.ramp as f64)
                } else if n < b {
                    0.0
                } else {
                    smooth((n - b) as f64 / self.ramp as f64 + 0.5 / self.ramp as f64)
                } as f32;
                self.block[2 * j] *= g;
                self.block[2 * j + 1] *= g;
            }
        }
        let from = (self.written - first).clamp(0, hop) as usize;
        let to = (self.total - first).clamp(0, hop) as usize;
        if from < to {
            out(&self.block[2 * from..2 * to]);
            self.written = first + to as i64;
        }
    }

    /// Drops source no later window can reach.
    fn trim(&mut self, ideal: i64) {
        let keep = (self.prev.min(ideal - 4 * self.hop - 2 * self.search) - 2 * self.frame)
            .min(self.scanned - 2 * self.frame);
        let drop = keep - self.base;
        if drop > 1 << 16 {
            let n = (drop as usize).min(self.src.len() / 2);
            self.src.drain(..2 * n);
            self.base += n as i64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_model::pace::{Freeze, SpeedKey};
    use cinecut_model::time::{Rate, Speed};
    use std::f64::consts::PI;

    const SR: u32 = 48_000;

    fn secs(s: f64) -> Time {
        Time::from_millis((s * 1000.0).round() as i64)
    }

    fn pace(keys: &[(f64, f64)], freezes: &[(Option<f64>, f64)], len: f64) -> Pace {
        let keys: Vec<SpeedKey> = (keys.iter())
            .map(|&(at, v)| SpeedKey {
                at: secs(at),
                speed: Speed::new((v * 1000.0).round() as u64, 1000).unwrap(),
            })
            .collect();
        let freezes: Vec<Freeze> = (freezes.iter())
            .map(|&(at, dur)| Freeze {
                at: at.map(secs),
                dur: secs(dur),
            })
            .collect();
        Pace::new(
            Speed::ONE,
            &keys,
            &freezes,
            (Time(0), secs(len)),
            Rate::fps(30),
        )
    }

    /// Stretches `src` (mono, put on both channels) in pieces of `chunk` samples.
    fn stretch(p: &Pace, src: &[f32], total: i64, chunk: usize) -> Vec<f32> {
        let mut s = Stretch::new(p, SR, total);
        let mut out = Vec::new();
        let stereo: Vec<f32> = src.iter().flat_map(|&x| [x, x]).collect();
        for piece in stereo.chunks(2 * chunk) {
            if !s.push(piece, &mut |b| out.extend_from_slice(b)) {
                break;
            }
        }
        s.finish(&mut |b| out.extend_from_slice(b));
        assert_eq!(out.len() as i64, 2 * total);
        out.chunks(2).map(|c| c[0]).collect()
    }

    /// Clicks (2 ms bursts of 3 kHz) every 250 ms from 100 ms, over faint noise.
    fn clicks(len: f64) -> (Vec<f32>, Vec<i64>) {
        let n = (len * SR as f64) as usize;
        let mut x: Vec<f32> = (0..n)
            .map(|i| 0.001 * ((i as u64 * 2_654_435_761 % 1000) as f32 / 1000.0 - 0.5))
            .collect();
        let mut at = Vec::new();
        let mut c = 0.1;
        while c < len - 0.2 {
            let i0 = (c * SR as f64).round() as usize;
            for j in 0..96 {
                let w = 0.5 - 0.5 * (2.0 * PI * j as f64 / 95.0).cos();
                x[i0 + j] += (0.8 * w * (2.0 * PI * 3000.0 * j as f64 / SR as f64).sin()) as f32;
            }
            at.push(i0 as i64);
            c += 0.25;
        }
        (x, at)
    }

    /// Output samples where the sound first reaches 0.2 (then 50 ms of rest).
    fn found(y: &[f32]) -> Vec<i64> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < y.len() {
            if y[i].abs() > 0.2 {
                out.push(i as i64);
                i += SR as usize / 20;
            } else {
                i += 1;
            }
        }
        out
    }

    fn total(p: &Pace) -> i64 {
        p.fps.frames_to_time(p.frames()).to_samples(SR)
    }

    #[test]
    fn plain_speed_gives_the_source_back() {
        let p = pace(&[], &[], 2.0);
        let x: Vec<f32> = (0..96_000)
            .map(|i| 0.5 * (i as f32 * 0.0577).sin() + 0.2 * (i as f32 * 0.31).sin())
            .collect();
        let y = stretch(&p, &x, 96_000, 4096);
        let err = (x.iter().zip(&y)).fold(0.0f32, |a, (p, q)| a.max((p - q).abs()));
        assert!(err < 1e-5, "{err}");
    }

    #[test]
    fn clicks_come_out_once_at_their_mapped_time() {
        let (x, at) = clicks(10.0);
        let p = pace(
            &[(2.0, 1.0), (4.0, 0.25), (6.0, 0.25), (8.0, 1.0)],
            &[],
            10.0,
        );
        let n = total(&p);
        // 2 + 2·2/1.25 + 2/0.25 + 2·2/1.25 + 2 = 18.4 s.
        assert_eq!(n, 184 * SR as i64 / 10);
        let y = stretch(&p, &x, n, 1000);
        let want: Vec<i64> = at
            .iter()
            .map(|&c| Stretch::new(&p, SR, 0).heard(c).unwrap())
            .collect();
        let got = found(&y);
        assert_eq!(got.len(), want.len(), "{got:?}");
        // Within 2 ms of where the map puts the start of its burst (the onset is found a few
        // samples into it, and a slowed map spreads those).
        let err = (got.iter().zip(&want)).map(|(g, w)| (g - w).abs()).max();
        assert!(err.is_some_and(|e| e <= 96), "{err:?}: {got:?} {want:?}");
    }

    #[test]
    fn fast_ramps_keep_their_clicks() {
        let (x, at) = clicks(20.0);
        let p = pace(&[(2.0, 1.0), (6.0, 3.0)], &[], 20.0);
        let n = total(&p);
        let y = stretch(&p, &x, n, 777);
        let s = Stretch::new(&p, SR, 0);
        let want: Vec<i64> = at.iter().map(|&c| s.heard(c).unwrap()).collect();
        let got = found(&y);
        assert_eq!(got.len(), want.len(), "{got:?} {want:?}");
        // Within 2 ms of where the map puts the start of its burst (the onset is found a few
        // samples into it, and a slowed map spreads those).
        let err = (got.iter().zip(&want)).map(|(g, w)| (g - w).abs()).max();
        assert!(err.is_some_and(|e| e <= 96), "{err:?}: {got:?} {want:?}");
    }

    #[test]
    fn a_tone_stays_smooth_through_a_ramp() {
        // 220 Hz through 1x → 0.3x → 2x: no step larger than the tone's own (an unmatched joint
        // would make one), and the level stays within 2 dB.
        let p = pace(&[(1.0, 1.0), (2.0, 0.3), (3.0, 2.0)], &[], 6.0);
        let x: Vec<f32> = (0..6 * SR as usize)
            .map(|i| 0.5 * (2.0 * PI * 220.0 * i as f64 / SR as f64).sin() as f32)
            .collect();
        let n = total(&p);
        let y = stretch(&p, &x, n, 4096);
        let slope = 0.5 * 2.0 * PI as f32 * 220.0 / SR as f32;
        let step = y.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!(step < 1.3 * slope, "step {step} vs {slope}");
        for piece in y[..n as usize - 4800].chunks(4800) {
            let rms = (piece.iter().map(|&s| s as f64 * s as f64).sum::<f64>() / 4800.0).sqrt();
            let db = 20.0 * (rms / (0.5 / 2f64.sqrt())).log10();
            assert!(db.abs() < 2.0, "{db:.2} dB");
        }
    }

    #[test]
    fn the_pitch_stays() {
        // 440 Hz: as many zero crossings per second at 0.25x and at 2.5x.
        for v in [0.25, 2.5] {
            let p = pace(&[(0.0, v), (0.1, v)], &[], 4.0);
            let x: Vec<f32> = (0..4 * SR as usize)
                .map(|i| 0.5 * (2.0 * PI * 440.0 * i as f64 / SR as f64).sin() as f32)
                .collect();
            let n = total(&p).min(2 * SR as i64);
            let y = stretch(&p, &x, n, 4096);
            let mid = &y[SR as usize / 4..n as usize - SR as usize / 4];
            let crossings = mid
                .windows(2)
                .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                .count();
            let hz = crossings as f64 / 2.0 / (mid.len() as f64 / SR as f64);
            assert!((hz - 440.0).abs() < 4.0, "{v}x: {hz} Hz");
            let rms =
                (mid.iter().map(|&s| s as f64 * s as f64).sum::<f64>() / mid.len() as f64).sqrt();
            assert!((rms - 0.5 / 2f64.sqrt()).abs() < 0.03, "{v}x: rms {rms}");
        }
    }

    #[test]
    fn a_freeze_is_silent_with_ramps_outside() {
        let x: Vec<f32> = (0..3 * SR as usize)
            .map(|i| 0.5 * (2.0 * PI * 220.0 * i as f64 / SR as f64).sin() as f32)
            .collect();
        let p = pace(&[], &[(Some(1.0), 0.5)], 3.0);
        let (a, b) = p.silences()[0];
        let (a, b) = (a.to_samples(SR), b.to_samples(SR));
        // The frozen frame and 15 more: 16 frames.
        assert_eq!((a, b), (48_000, 48_000 + 16 * 1600));
        let n = total(&p);
        let y = stretch(&p, &x, n, 3000);
        assert!(y[a as usize..b as usize].iter().all(|&s| s == 0.0));
        let ramp = ms(SR, RAMP_MS) as usize;
        let peak = |r: std::ops::Range<usize>| y[r].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak(a as usize - 30..a as usize) < 0.05);
        assert!(peak(a as usize - ramp - 400..a as usize - ramp) > 0.45);
        assert!(peak(b as usize..b as usize + 30) < 0.05);
        assert!(peak(b as usize + ramp..b as usize + ramp + 400) > 0.45);
        // The sound goes on after the frozen frame: one frame of source is never heard.
        let gap =
            (p.src(Time::from_samples(b, SR))).saturating_sub(p.src(Time::from_samples(a - 1, SR)));
        assert_eq!(gap.to_samples(SR), 1601);
    }

    #[test]
    fn the_output_does_not_depend_on_the_pieces() {
        let (x, _) = clicks(6.0);
        let p = pace(
            &[(1.0, 1.0), (2.0, 0.4), (4.0, 2.0)],
            &[(Some(3.0), 0.3)],
            6.0,
        );
        let n = total(&p);
        let a = stretch(&p, &x, n, 4096);
        for chunk in [1, 97, 100_000] {
            assert!(a == stretch(&p, &x, n, chunk), "pieces of {chunk}");
        }
        // A shorter output is the start of the longer one.
        assert!(stretch(&p, &x, n / 3, 333)[..] == a[..(n / 3) as usize]);
    }

    #[test]
    fn memory_stays_bounded() {
        let p = pace(&[(1.0, 1.0), (5.0, 0.5)], &[], 600.0);
        let mut s = Stretch::new(&p, SR, 60 * SR as i64);
        let piece = vec![0.1f32; 2 * 4800];
        let mut peak = 0;
        while s.push(&piece, &mut |_| {}) {
            peak = peak.max(s.src.len());
        }
        assert!(peak < 2 * 200_000, "{peak}");
    }
}
