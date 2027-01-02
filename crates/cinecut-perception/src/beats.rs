//! Beat tracking for music: an onset-strength envelope (rises of energy in three bands,
//! 100 per second), the tempo from its autocorrelation (60..200 BPM, weighted towards 120 BPM
//! against octave errors), the phase that lines a beat grid up with the onsets, and each beat
//! moved to the strongest onset near its grid point. Audio without a clear periodic pulse
//! (speech, a steady tone) gets no tempo and no beats.
//!
//! Bars (D71): from the beats, the metre (3 or 4 beats a bar) and which beat starts a bar, by
//! three things that mark a downbeat in most music: an onset in the low band (a kick, a bass
//! note), the level of the bass over the beat, and a change of the spectrum between the bar
//! before and the bar after (a chord changes). Every hypothesis is scored by how much more of
//! these its downbeats have than its other beats; the loudest beat is not the downbeat (a snare
//! on 2 and 4 is often louder than the kick). A hypothesis that does not stand out clearly from
//! the next best, or whose downbeats do not stand out in most bars, gives none.

use cinecut_model::time::Time;

/// Onset envelope frames per second.
pub const ONSET_RATE: u32 = 100;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 200.0;
/// The autocorrelation peak must stand this far above the mean of the searched lags.
const MIN_PEAK_RATIO: f64 = 1.6;
/// Onsets weaker than this (a rise of log band energy) are not a pulse: a steady tone's
/// energy wobbles from frame to frame by far less.
const MIN_ONSET: f64 = 0.5;

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    /// RBJ cookbook low or high pass at `f0` Hz, Q 0.707.
    fn new(fs: f64, f0: f64, high: bool) -> Biquad {
        let w = 2.0 * std::f64::consts::PI * f0 / fs;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let (b0, b1) = if high {
            ((1.0 + cos) / 2.0, -(1.0 + cos))
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos)
        };
        Biquad {
            b: [b0 / a0, b1 / a0, b0 / a0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Bands of the spectrum that bars are read from: a third of an octave each, from 50 Hz up to
/// about 1.3 kHz, where bass notes and chords lie.
pub const BANDS: usize = 15;
/// Bands whose middle is at most 200 Hz: the bass, whose level marks a downbeat.
const BASS_BANDS: usize = 7;
/// Log band energy in steps of 1/20 (`ln(1 + 1e4 e)`, at most about 9.2 at full scale).
const SPECTRUM_SCALE: f64 = 20.0;
/// The spectrum is measured at about this rate after the sound is filtered and thinned out
/// (at most one sample in 12 of 48 kHz: the bands cost a fifth of what they would at full rate).
const SPECTRUM_RATE: u32 = 4000;

/// RBJ cookbook band pass (0 dB at its middle) at `f0` Hz with quality `q`.
fn band_pass(fs: f64, f0: f64, q: f64) -> Biquad {
    let w = 2.0 * std::f64::consts::PI * f0 / fs;
    let (sin, cos) = w.sin_cos();
    let alpha = sin / (2.0 * q);
    let a0 = 1.0 + alpha;
    Biquad {
        b: [alpha / a0, 0.0, -alpha / a0],
        a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
        z: [0.0; 2],
    }
}

/// Streams mono samples into the onset envelope, the rises of the low band, and the spectrum
/// that bars are read from.
pub struct Onsets {
    hop: usize,
    count: usize,
    low: Biquad,
    mid: (Biquad, Biquad),
    high: Biquad,
    acc: [f64; 3],
    prev: Option<[f64; 3]>,
    pub envelope: Vec<f32>,
    /// The rise of the low band (below 150 Hz) in each frame of the envelope.
    pub low_rise: Vec<f32>,
    /// Log energy of each third-octave band in each frame of the envelope (`SPECTRUM_SCALE`).
    pub spectrum: Vec<[u8; BANDS]>,
    /// Against aliasing: a low pass, then the mean of every `thin` samples goes to the bands (the
    /// mean is nought at the frequencies that would fold onto the lowest bands).
    guard: Biquad,
    thin: usize,
    thin_count: usize,
    thin_acc: f64,
    bands: Vec<Biquad>,
    band_acc: [f64; BANDS],
    band_n: usize,
}

impl Onsets {
    pub fn new(sample_rate: u32) -> Onsets {
        let fs = sample_rate.max(1000) as f64;
        let thin = (sample_rate / SPECTRUM_RATE).max(1) as usize;
        let thinned = fs / thin as f64;
        // A third of an octave: Q = sqrt(2^(1/3)) / (2^(1/3) - 1).
        let q = 2f64.powf(1.0 / 6.0) / (2f64.powf(1.0 / 3.0) - 1.0);
        let bands = (0..BANDS)
            .map(|k| {
                let f0 = 50.0 * 2f64.powf(k as f64 / 3.0);
                // A band at or above the thinned sound's Nyquist frequency stays silent.
                let mut b = band_pass(thinned, f0.min(thinned * 0.45), q);
                if f0 >= thinned * 0.45 {
                    b.b = [0.0; 3];
                }
                b
            })
            .collect();
        let guard_at = (thinned * 0.42).min(fs * 0.45);
        Onsets {
            hop: (sample_rate / ONSET_RATE).max(1) as usize,
            count: 0,
            low: Biquad::new(fs, 150.0, false),
            mid: (Biquad::new(fs, 150.0, true), Biquad::new(fs, 2000.0, false)),
            high: Biquad::new(fs, 2000.0, true),
            acc: [0.0; 3],
            prev: None,
            envelope: Vec::new(),
            low_rise: Vec::new(),
            spectrum: Vec::new(),
            guard: Biquad::new(fs, guard_at, false),
            thin,
            thin_count: 0,
            thin_acc: 0.0,
            bands,
            band_acc: [0.0; BANDS],
            band_n: 0,
        }
    }

    #[inline]
    pub fn push(&mut self, x: f64) {
        let l = self.low.run(x);
        let m = self.mid.1.run(self.mid.0.run(x));
        let h = self.high.run(x);
        self.acc[0] += l * l;
        self.acc[1] += m * m;
        self.acc[2] += h * h;
        self.thin_acc += self.guard.run(x);
        self.thin_count += 1;
        if self.thin_count == self.thin {
            let g = self.thin_acc / self.thin as f64;
            self.thin_acc = 0.0;
            self.thin_count = 0;
            for (b, acc) in self.bands.iter_mut().zip(self.band_acc.iter_mut()) {
                let y = b.run(g);
                *acc += y * y;
            }
            self.band_n += 1;
        }
        self.count += 1;
        if self.count == self.hop {
            let n = self.count as f64;
            let now = self.acc.map(|e| (1.0 + 1e4 * e / n).ln());
            let rise: f64 = match self.prev {
                Some(p) => now.iter().zip(p).map(|(a, b)| (a - b).max(0.0)).sum(),
                None => 0.0,
            };
            self.envelope.push(rise as f32);
            self.low_rise
                .push(self.prev.map_or(0.0, |p| (now[0] - p[0]).max(0.0)) as f32);
            let bn = self.band_n.max(1) as f64;
            self.spectrum.push(self.band_acc.map(|e| {
                ((1.0 + 1e4 * e / bn).ln() * SPECTRUM_SCALE)
                    .round()
                    .clamp(0.0, 255.0) as u8
            }));
            self.band_acc = [0.0; BANDS];
            self.band_n = 0;
            self.prev = Some(now);
            self.acc = [0.0; 3];
            self.count = 0;
        }
    }
}

/// Tempo (BPM) and beat times from an onset envelope at `ONSET_RATE`, or `None` without a
/// clear pulse.
pub fn track(envelope: &[f32]) -> Option<(f32, Vec<Time>)> {
    let p = pulse(envelope)?;
    Some((p.bpm(), p.times()))
}

/// A pulse: its period and its beats, in frames of the onset envelope.
#[derive(Debug, Clone)]
pub struct Pulse {
    pub period: f64,
    pub beats: Vec<usize>,
}

impl Pulse {
    pub fn bpm(&self) -> f32 {
        (ONSET_RATE as f64 * 60.0 / self.period) as f32
    }

    /// Beat times, to the millisecond.
    pub fn times(&self) -> Vec<Time> {
        let rate = ONSET_RATE as f64;
        self.beats
            .iter()
            .map(|&f| Time::from_millis((f as f64 * 1000.0 / rate).round() as i64))
            .collect()
    }
}

/// The pulse of an onset envelope at `ONSET_RATE`, or `None` without a clear one.
pub fn pulse(envelope: &[f32]) -> Option<Pulse> {
    let rate = ONSET_RATE as f64;
    let n = envelope.len();
    if n < (rate * 4.0) as usize {
        return None;
    }
    // Detrend: subtract the local mean (half a second around), keep what stands out.
    let half = (rate / 4.0) as usize;
    let mut prefix = vec![0.0f64; n + 1];
    for (i, &v) in envelope.iter().enumerate() {
        prefix[i + 1] = prefix[i] + v as f64;
    }
    let o: Vec<f64> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(n));
            (envelope[i] as f64 - (prefix[b] - prefix[a]) / (b - a) as f64).max(0.0)
        })
        .collect();
    if o.iter().copied().fold(0.0, f64::max) < MIN_ONSET {
        return None;
    }
    let (lo, hi) = (
        (rate * 60.0 / MAX_BPM).floor() as usize,
        (rate * 60.0 / MIN_BPM).ceil() as usize,
    );
    if hi + 1 >= n {
        return None;
    }
    let ac = |lag: usize| -> f64 {
        (0..n - lag).map(|i| o[i] * o[i + lag]).sum::<f64>() / (n - lag) as f64
    };
    let raw: Vec<(usize, f64)> = (lo..=hi).map(|l| (l, ac(l))).collect();
    let mean = raw.iter().map(|x| x.1).sum::<f64>() / raw.len() as f64;
    if mean <= 0.0 {
        return None;
    }
    let prior = |lag: f64| {
        let bpm = rate * 60.0 / lag;
        (-0.5 * ((bpm / 120.0).log2() / 1.0).powi(2)).exp()
    };
    let (best, peak) = raw
        .iter()
        .copied()
        .max_by(|a, b| (a.1 * prior(a.0 as f64)).total_cmp(&(b.1 * prior(b.0 as f64))))?;
    if peak < MIN_PEAK_RATIO * mean {
        return None;
    }
    // Sub-frame period from a parabola through the peak and its neighbours.
    let at = |l: usize| raw.iter().find(|x| x.0 == l).map(|x| x.1);
    let period = match (at(best - 1), at(best + 1)) {
        (Some(a), Some(c)) if a + c - 2.0 * peak < 0.0 => {
            best as f64 + 0.5 * (a - c) / (a - 2.0 * peak + c)
        }
        _ => best as f64,
    };
    // Phase: the grid offset collecting the most onset.
    let sample = |t: f64| -> f64 {
        let i = t.floor() as usize;
        if i + 1 >= n {
            return 0.0;
        }
        let f = t - i as f64;
        o[i] * (1.0 - f) + o[i + 1] * f
    };
    let steps = (period * 4.0).ceil() as usize;
    let phase = (0..steps)
        .map(|k| k as f64 * period / steps as f64)
        .max_by(|&a, &b| {
            let score = |p: f64| {
                let mut s = 0.0;
                let mut t = p;
                while t < n as f64 {
                    s += sample(t);
                    t += period;
                }
                s
            };
            score(a).total_cmp(&score(b))
        })?;
    // Each beat moves to the strongest onset within a tenth of a period of its grid point.
    let reach = (period / 10.0).max(1.0) as usize;
    let mut beats = Vec::new();
    let mut t = phase;
    while t < n as f64 {
        let c = t.round() as usize;
        let (a, b) = (c.saturating_sub(reach), (c + reach + 1).min(n));
        let i = (a..b)
            .max_by(|&x, &y| o[x].total_cmp(&o[y]))
            .unwrap_or(c.min(n - 1));
        let at = if o[i] > 0.0 { i } else { c.min(n - 1) };
        beats.push(at);
        t += period;
    }
    beats.dedup();
    Some(Pulse { period, beats })
}

/// Bars found in the beats: how many beats a bar holds and which beat starts the first.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Bars {
    /// 3 or 4.
    pub metre: u8,
    /// The index among the beats of the first downbeat (0 .. metre); the beats before it are a
    /// pick-up.
    pub first: usize,
    /// The share of whole bars whose first beat has more of the marks of a downbeat than any
    /// other beat of the bar, 0..1.
    pub confidence: f32,
}

impl Bars {
    /// The downbeats among `beats`.
    pub fn downbeats<T: Copy>(&self, beats: &[T]) -> Vec<T> {
        (beats.iter().skip(self.first))
            .step_by(self.metre.max(1) as usize)
            .copied()
            .collect()
    }
}

/// Bars are read from at least this many whole bars.
const MIN_BARS: usize = 4;
/// The best hypothesis must score this much (in standard deviations of the marks)...
const MIN_SCORE: f64 = 1.0;
/// ... this much more than the best of the other metre, as a share of its own score...
const MIN_MARGIN: f64 = 0.3;
/// ... its downbeats must lead every other beat of the bar by this paired t statistic...
const MIN_LEAD: f64 = 3.5;
/// ... in four, the change at the downbeat must lead the change at the third beat by this...
const MIN_HALF_LEAD: f64 = 2.0;
/// ... the marks must repeat from bar to bar (correlation at a lag of one bar)...
const MIN_REPEAT: f64 = 0.3;
/// ... and its downbeats must stand out in this share of the bars.
const MIN_CONSISTENCY: f64 = 0.6;

/// Each value's distance from the mean of the defined values in standard deviations; all zero
/// when they do not vary.
fn standardized(v: &[Option<f64>]) -> Vec<f64> {
    let known: Vec<f64> = v.iter().flatten().copied().collect();
    if known.len() < 2 {
        return vec![0.0; v.len()];
    }
    let mean = known.iter().sum::<f64>() / known.len() as f64;
    let var = known.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / known.len() as f64;
    let sd = var.sqrt();
    if sd < 1e-9 {
        return vec![0.0; v.len()];
    }
    v.iter()
        .map(|x| x.map_or(0.0, |x| (x - mean) / sd))
        .collect()
}

/// The spectrum's shape (log energies less their mean), so that a louder passage is no change.
fn shape(s: &[f64; BANDS]) -> [f64; BANDS] {
    let mean = s.iter().sum::<f64>() / BANDS as f64;
    s.map(|v| v - mean)
}

/// How far the mean of `d` stands above zero, in standard errors (a paired t statistic); 0
/// for fewer than two values.
fn paired_t(d: impl Iterator<Item = f64>) -> f64 {
    let d: Vec<f64> = d.collect();
    if d.len() < 2 {
        return 0.0;
    }
    let mean = d.iter().sum::<f64>() / d.len() as f64;
    let var = d.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (d.len() - 1) as f64;
    mean / (var.sqrt() / (d.len() as f64).sqrt()).max(1e-9)
}

/// For each beat, how much the spectrum's shape over the `w` beats from it differs from that
/// over the `w` beats before it; `None` where either runs past the ends.
fn novelty(spectra: &[[f64; BANDS]], w: usize) -> Vec<Option<f64>> {
    let n = spectra.len();
    let mean = |r: std::ops::Range<usize>| {
        let mut m = [0.0; BANDS];
        for s in &spectra[r] {
            for (a, v) in m.iter_mut().zip(s) {
                *a += v / w as f64;
            }
        }
        shape(&m)
    };
    (0..n)
        .map(|i| {
            (i >= w && i + w <= n).then(|| {
                let (before, after) = (mean(i - w..i), mean(i..i + w));
                (before.iter().zip(after))
                    .map(|(x, y)| (x - y).powi(2))
                    .sum::<f64>()
                    .sqrt()
            })
        })
        .collect()
}

/// The bars of `pulse`, from the low-band rises and the spectrum of [`Onsets`], or `None`
/// when the metre or the downbeat is not clear.
pub fn bars(pulse: &Pulse, low_rise: &[f32], spectrum: &[[u8; BANDS]]) -> Option<Bars> {
    let b = &pulse.beats;
    let n = b.len();
    let frames = low_rise.len().min(spectrum.len());
    if n < MIN_BARS * 3 + 3 || frames == 0 {
        return None;
    }
    let span = |i: usize| {
        let from = b[i].min(frames - 1);
        let to = match b.get(i + 1) {
            Some(&next) => next,
            None => b[i] + pulse.period.round() as usize,
        };
        (from, to.clamp(from + 1, frames))
    };
    // The spectrum over each beat, in log energy.
    let spectra: Vec<[f64; BANDS]> = (0..n)
        .map(|i| {
            let (from, to) = span(i);
            let mut acc = [0.0; BANDS];
            for f in &spectrum[from..to] {
                for (a, v) in acc.iter_mut().zip(f) {
                    *a += *v as f64 / SPECTRUM_SCALE;
                }
            }
            acc.map(|a| a / (to - from) as f64)
        })
        .collect();
    // An onset in the low band at the beat (within 20 ms), and the level of the bass over it.
    let low: Vec<Option<f64>> = (0..n)
        .map(|i| {
            let (a, z) = (b[i].saturating_sub(2), (b[i] + 3).min(frames));
            Some((a..z).map(|f| low_rise[f] as f64).fold(0.0, f64::max))
        })
        .collect();
    let bass: Vec<Option<f64>> = spectra
        .iter()
        .map(|s| Some(s[..BASS_BANDS].iter().sum::<f64>() / BASS_BANDS as f64))
        .collect();
    let (low, bass) = (standardized(&low), standardized(&bass));
    let half = novelty(&spectra, 2);
    let mut best: Option<(f64, u8, usize, Vec<f64>)> = None;
    let mut scores = Vec::new();
    for metre in [3usize, 4] {
        // How much the spectrum's shape changes from the bar before the beat to the bar after.
        let change = novelty(&spectra, metre);
        let mut change = standardized(&change);
        // In four, also from half a bar before to half a bar after: a chord that lasts a bar
        // changes on its first beat and not on its third.
        if metre == 4 {
            let half = standardized(&half);
            let sum: Vec<Option<f64>> = (0..n).map(|i| Some(change[i] + half[i])).collect();
            change = standardized(&sum);
        }
        let marks: Vec<f64> = (0..n).map(|i| low[i] + bass[i] + change[i]).collect();
        for first in 0..metre {
            let (mut on, mut off) = ((0.0, 0), (0.0, 0));
            for (i, m) in marks.iter().enumerate() {
                let acc = if i % metre == first {
                    &mut on
                } else {
                    &mut off
                };
                acc.0 += m;
                acc.1 += 1;
            }
            let score = on.0 / on.1.max(1) as f64 - off.0 / off.1.max(1) as f64;
            scores.push((score, metre as u8, first));
            if best.as_ref().is_none_or(|x| score > x.0) {
                best = Some((score, metre as u8, first, marks.clone()));
            }
        }
    }
    let (score, metre, first, marks) = best?;
    // The other metre must score clearly less.
    let other = (scores.iter())
        .filter(|s| s.1 != metre)
        .map(|s| s.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let m = metre as usize;
    let starts: Vec<usize> = (first..).step_by(m).take_while(|i| i + m <= n).collect();
    // Bar by bar, the downbeat against each other beat of the bar: how far its lead stands above
    // chance (a paired t statistic), the weakest of them.
    let lead = (1..m)
        .map(|k| paired_t(starts.iter().map(|&i| marks[i] - marks[i + k])))
        .fold(f64::INFINITY, f64::min);
    // In four, the spectrum must change more at the downbeat than at the third beat, half a bar
    // later. Where it changes as much at both, the beats found may be half as fast as the music
    // (a bar of four of them two bars), or the music changes every half bar: which beat starts
    // the bar is not clear.
    let halves = match m {
        4 => paired_t((starts.iter()).filter_map(|&i| Some(half[i]? - half[i + 2]?))),
        _ => f64::INFINITY,
    };
    // The marks repeat bar after bar.
    let corr = |lag: usize| {
        let (a, b) = (&marks[..n - lag], &marks[lag..]);
        let (ma, mb) = (
            a.iter().sum::<f64>() / a.len() as f64,
            b.iter().sum::<f64>() / b.len() as f64,
        );
        let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(b) {
            sab += (x - ma) * (y - mb);
            saa += (x - ma).powi(2);
            sbb += (y - mb).powi(2);
        }
        sab / (saa * sbb).sqrt().max(1e-9)
    };
    let repeat = corr(m);
    let whole: Vec<bool> = (starts.iter())
        .map(|&i| (1..m).all(|k| marks[i] > marks[i + k]))
        .collect();
    let consistency = whole.iter().filter(|&&x| x).count() as f64 / whole.len().max(1) as f64;
    if score < MIN_SCORE
        || other > (1.0 - MIN_MARGIN) * score
        || starts.len() < MIN_BARS
        || lead < MIN_LEAD
        || halves < MIN_HALF_LEAD
        || repeat < MIN_REPEAT
        || consistency < MIN_CONSISTENCY
    {
        return None;
    }
    Some(Bars {
        metre,
        first,
        confidence: ((consistency * 100.0).round() / 100.0) as f32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clicks (2 kHz, 15 ms) every `60/bpm` s from `start`, over `secs` s, plus a quiet tone.
    fn clicks(bpm: f64, start: f64, secs: f64) -> Vec<f32> {
        let sr = 48_000.0;
        (0..(secs * sr) as usize)
            .map(|i| {
                let t = i as f64 / sr;
                let since = (t - start).rem_euclid(60.0 / bpm);
                let click = if t >= start && since < 0.015 {
                    0.8 * (2.0 * std::f64::consts::PI * 2000.0 * t).sin()
                } else {
                    0.0
                };
                (click + 0.05 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()) as f32
            })
            .collect()
    }

    fn analyze(samples: &[f32]) -> Option<(f32, Vec<Time>)> {
        let mut o = Onsets::new(48_000);
        for &x in samples {
            o.push(x as f64);
        }
        track(&o.envelope)
    }

    #[test]
    fn click_tracks_give_their_tempo_and_beats() {
        for (bpm, start) in [(120.0, 0.25), (90.0, 0.1), (150.0, 0.0)] {
            let (tempo, beats) = analyze(&clicks(bpm, start, 12.0)).unwrap();
            assert!((tempo as f64 - bpm).abs() < 1.5, "{bpm}: tempo {tempo}");
            let period = 60.0 / bpm;
            for b in &beats {
                let t = b.as_secs_f64();
                let k = ((t - start) / period).round();
                assert!(
                    (t - (start + k * period)).abs() <= 0.02,
                    "{bpm}: beat at {t}"
                );
            }
            let expected = ((12.0 - start) / period).ceil() as usize;
            assert!(
                beats.len().abs_diff(expected) <= 1,
                "{bpm}: {} beats, want {expected}",
                beats.len()
            );
        }
        // A steady tone has no pulse.
        let tone: Vec<f32> = (0..48_000 * 8)
            .map(|i| {
                (0.3 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()) as f32
            })
            .collect();
        assert!(analyze(&tone).is_none());
    }

    /// A deterministic noise source, -1..1.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
        }
    }

    /// A synthetic song: drums and chords in bars of `metre` beats, `pickup` beats before the
    /// first bar.
    #[derive(Clone)]
    struct Song {
        bpm: f64,
        metre: usize,
        pickup: usize,
        secs: f64,
        /// Positions in the bar (0 = the downbeat) with a kick, and its level.
        kick: Vec<usize>,
        kick_gain: f64,
        /// Positions with a snare, and its level.
        snare: Vec<usize>,
        snare_gain: f64,
        /// A chord that changes every bar, its root in the bass.
        chords: bool,
        /// Short chords on these positions (a waltz's "pah").
        stabs: Vec<usize>,
        /// Hi-hats on every half beat, not only on the beats.
        eighths: bool,
        /// The chord changes every this many bars.
        chord_bars: usize,
    }

    const SR: u32 = 22_050;
    const START: f64 = 0.2;

    impl Song {
        fn rock(bpm: f64, pickup: usize) -> Song {
            // The usual trap: the snare on 2 and 4 is louder than the kick on 1 and 3.
            Song {
                bpm,
                metre: 4,
                pickup,
                secs: 40.0,
                kick: vec![0, 2],
                kick_gain: 0.45,
                snare: vec![1, 3],
                snare_gain: 0.9,
                chords: true,
                stabs: vec![],
                eighths: false,
                chord_bars: 1,
            }
        }

        fn waltz(bpm: f64, pickup: usize) -> Song {
            Song {
                bpm,
                metre: 3,
                pickup,
                secs: 40.0,
                kick: vec![0],
                kick_gain: 0.5,
                snare: vec![],
                snare_gain: 0.0,
                chords: true,
                stabs: vec![1, 2],
                eighths: false,
                chord_bars: 1,
            }
        }

        fn period(&self) -> f64 {
            60.0 / self.bpm
        }

        /// Where the bars start.
        fn downbeats(&self) -> Vec<f64> {
            let p = self.period();
            (0..)
                .map(|j| START + (self.pickup + j * self.metre) as f64 * p)
                .take_while(|t| *t < self.secs)
                .collect()
        }

        fn render(&self) -> Vec<f32> {
            let sr = SR as f64;
            let p = self.period();
            let mut out = vec![0.0f64; (self.secs * sr) as usize];
            let mut noise = Noise(7);
            let roots = [65.41, 87.31, 98.0, 110.0];
            let mut k = 0usize;
            loop {
                let t0 = START + k as f64 * p;
                if t0 >= self.secs {
                    break;
                }
                let pos = (k + self.metre * 8 - self.pickup) % self.metre;
                let bar = (k + self.metre * 8 - self.pickup) / self.metre;
                let root = roots[bar / self.chord_bars % 4];
                let minor = bar / self.chord_bars % 4 == 3;
                let i0 = (t0 * sr) as usize;
                let add = |out: &mut [f64], len: f64, f: &mut dyn FnMut(f64) -> f64| {
                    for i in i0..(i0 + (len * sr) as usize).min(out.len()) {
                        out[i] += f((i - i0) as f64 / sr);
                    }
                };
                if self.kick.contains(&pos) {
                    let g = self.kick_gain;
                    add(&mut out, 0.25, &mut |t| {
                        g * (-t / 0.07).exp()
                            * (2.0 * PI * (50.0 + 60.0 * (-t / 0.03).exp()) * t).sin()
                    });
                }
                if self.snare.contains(&pos) {
                    let g = self.snare_gain;
                    add(&mut out, 0.2, &mut |t| {
                        g * (-t / 0.05).exp()
                            * (0.8 * noise.next() + 0.3 * (2.0 * PI * 190.0 * t).sin())
                    });
                }
                // Hi-hats on the beats, or on every half beat.
                let halves: &[f64] = if self.eighths { &[0.0, 0.5] } else { &[0.0] };
                for &half in halves {
                    let j0 = ((t0 + half * p) * sr) as usize;
                    let mut last = 0.0;
                    for i in j0..(j0 + (0.03 * sr) as usize).min(out.len()) {
                        let x = noise.next();
                        out[i] += 0.12 * (-((i - j0) as f64 / sr) / 0.01).exp() * (x - last);
                        last = x;
                    }
                }
                if self.chords && pos == 0 && bar.is_multiple_of(self.chord_bars) {
                    let third = if minor { 1.2 } else { 1.25 };
                    let tones = [root, 2.0 * root, 2.0 * root * third, 3.0 * root, 4.0 * root];
                    let len = (self.metre * self.chord_bars) as f64 * p;
                    add(&mut out, len, &mut |t| {
                        let env = (t / 0.01).min(1.0) * (1.0 - 0.3 * t / len);
                        tones
                            .iter()
                            .map(|f| 0.07 * (2.0 * PI * f * t).sin())
                            .sum::<f64>()
                            * env
                    });
                }
                if self.stabs.contains(&pos) {
                    let third = if minor { 1.2 } else { 1.25 };
                    let tones = [4.0 * root, 4.0 * root * third, 6.0 * root];
                    add(&mut out, 0.15, &mut |t| {
                        (-t / 0.05).exp()
                            * tones
                                .iter()
                                .map(|f| 0.2 * (2.0 * PI * f * t).sin())
                                .sum::<f64>()
                    });
                }
                k += 1;
            }
            out.into_iter().map(|x| x as f32).collect()
        }
    }

    use std::f64::consts::PI;

    /// The pulse and the bars of `samples` at `SR`.
    fn listen(samples: &[f32]) -> (Option<Pulse>, Option<Bars>) {
        let mut o = Onsets::new(SR);
        for &x in samples {
            o.push(x as f64);
        }
        let Some(p) = pulse(&o.envelope) else {
            return (None, None);
        };
        let b = bars(&p, &o.low_rise, &o.spectrum);
        (Some(p), b)
    }

    /// The song's bars are found: its metre, and downbeats within 30 ms of where its bars
    /// start, from the first whole bar (a pick-up is not a bar).
    fn assert_bars(song: &Song) -> Bars {
        let (p, b) = listen(&song.render());
        let what = format!(
            "{} BPM in {}, pick-up {}",
            song.bpm, song.metre, song.pickup
        );
        let p = p.unwrap_or_else(|| panic!("{what}: no pulse"));
        assert!(
            (p.bpm() as f64 - song.bpm).abs() < 2.0,
            "{what}: tempo {}",
            p.bpm()
        );
        let b = b.unwrap_or_else(|| panic!("{what}: no bars"));
        assert_eq!(b.metre as usize, song.metre, "{what}: {b:?}");
        let got: Vec<f64> = b
            .downbeats(&p.times())
            .iter()
            .map(|t| t.as_secs_f64())
            .collect();
        let want = song.downbeats();
        assert!(
            got.len().abs_diff(want.len()) <= 1,
            "{what}: {got:?} against {want:?}"
        );
        // Beats are where the tracker puts them, near the grid but not on it (D33: a tempo a
        // little off drifts to a quarter of a beat by the ends): the beat of the song nearest to
        // each downbeat starts a bar, and the first is the first bar's.
        for g in &got {
            let k = ((g - START) / song.period()).round();
            assert!(
                (k as usize + song.metre * 8 - song.pickup).is_multiple_of(song.metre),
                "{what}: downbeat at {g}\n{got:?}\nwant {want:?}"
            );
        }
        assert!(
            (got[0] - want[0]).abs() < song.period() / 2.0,
            "{what}: {got:?}"
        );
        b
    }

    #[test]
    fn four_four_with_a_snare_louder_than_the_kick_has_its_downbeats() {
        for (bpm, pickup) in [(70.0, 0), (96.0, 1), (120.0, 2), (150.0, 3), (164.0, 1)] {
            let b = assert_bars(&Song::rock(bpm, pickup));
            assert!(b.confidence >= 0.8, "{bpm}: {b:?}");
        }
    }

    #[test]
    fn three_four_has_its_downbeats() {
        for (bpm, pickup) in [(84.0, 0), (132.0, 2), (150.0, 1)] {
            assert_bars(&Song::waltz(bpm, pickup));
        }
    }

    #[test]
    fn beats_found_at_half_the_tempo_give_no_bars() {
        // At 180 BPM the tracker hears kick and snare as one beat of 90 BPM (D33): two such
        // beats make a bar of four, which is no metre of 3 or 4.
        for song in [Song::rock(180.0, 1), Song::waltz(170.0, 1)] {
            let (p, b) = listen(&song.render());
            let p = p.unwrap();
            assert!((p.bpm() as f64 - song.bpm / 2.0).abs() < 2.0, "{}", p.bpm());
            assert_eq!(b, None, "{}", song.bpm);
        }
    }

    #[test]
    fn nothing_tells_the_downbeat_so_there_are_no_bars() {
        // Kick on 1 and 3, snare on 2 and 4, no chords: 1 and 3 look the same.
        let drums = Song {
            chords: false,
            ..Song::rock(120.0, 0)
        };
        let (p, b) = listen(&drums.render());
        assert!(p.is_some(), "the drums have a pulse");
        assert_eq!(b, None);
        // Four on the floor, every beat alike.
        let floor = Song {
            kick: vec![0, 1, 2, 3],
            snare: vec![],
            chords: false,
            ..Song::rock(124.0, 0)
        };
        let (p, b) = listen(&floor.render());
        assert!(p.is_some());
        assert_eq!(b, None);
    }

    #[test]
    fn noise_and_speech_have_no_bars() {
        let mut n = Noise(3);
        let noise: Vec<f32> = (0..SR as usize * 20)
            .map(|_| (0.3 * n.next()) as f32)
            .collect();
        assert_eq!(listen(&noise).1, None);
        // Syllables: bursts of voiced sound of uneven length and spacing.
        let mut speech = vec![0.0f32; SR as usize * 20];
        let mut t = 0.1;
        while t < 19.5 {
            let len = 0.08 + 0.2 * (n.next() + 1.0) / 2.0;
            let f0 = 110.0 + 40.0 * n.next();
            let i0 = (t * SR as f64) as usize;
            let end = i0 + (len * SR as f64) as usize;
            for (j, v) in speech[i0..end].iter_mut().enumerate() {
                let x = j as f64 / SR as f64;
                let env = (PI * x / len).sin();
                *v += (env
                    * (0.3 * (2.0 * PI * f0 * x).sin()
                        + 0.1 * (2.0 * PI * 3.0 * f0 * x).sin()
                        + 0.05 * n.next())) as f32;
            }
            t += len + 0.05 + 0.4 * (n.next() + 1.0) / 2.0;
        }
        assert_eq!(listen(&speech).1, None);
    }
}
