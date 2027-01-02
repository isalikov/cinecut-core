//! The steps of a render as its progress counts them (D64): for each part its painted pictures,
//! its picture run and its sound run, then the join and the check of the result, each with a
//! share of the render by its estimated cost. A run reports how far it is within its step; a step
//! that the part cache answers is passed over, and the next one starts where it ends.
//!
//! The costs are seconds of this machine's work as measured on an M2 Pro with FFmpeg 9.1 (see
//! D64): only their ratios matter, and they need not hold elsewhere exactly; a slower machine is
//! slower in every step.

use super::{Profile, output_size};
use crate::painted::Job;
use crate::process::{CancelToken, Progress};
use cinecut_model::plan::RenderPlan;

/// A picture run, per frame and output megapixel: `Final` (libx264 medium), `Preview`.
const PICTURE: [f64; 2] = [0.0044, 0.0010];
/// A picture run, per frame of each input it decodes (V1 segments, overlays).
const DECODE: f64 = 0.0012;
/// A picture run, per painted frame and megapixel it reads (a lossless intermediate).
const PAINTED_READ: f64 = 0.0026;
/// A picture or sound run, per input it opens.
const INPUT: [f64; 2] = [0.06, 0.036];
/// A painted picture, per frame and megapixel.
const PAINT: f64 = 0.0034;
/// A sound run, per second of sound.
const SOUND: f64 = 0.0066;
/// The join: per part, per frame copied, per second of sound encoded.
const JOIN_PART: f64 = 0.1;
const JOIN_FRAME: f64 = 0.00002;
const JOIN_SECOND: f64 = 0.004;
/// The check of the result (one probe).
const VERIFY: f64 = 0.05;
/// Measuring the loudness of a file, per second of sound.
const MEASURE: f64 = 0.0020;
/// Preparing a copy of a picture (`still::prepare`, D62): per copy, and per megapixel of the
/// picture read, by its kind (JPEG and PNG decoded here, HEIC and AVIF by FFmpeg's decoders and
/// put together here, WebP and TIFF by FFmpeg). The copy's size hardly counts: a 24 MP photo
/// took as long for a copy of 640, 3840 or 6000 pixels across (measured, 12 to 48 MP).
const STILL: f64 = 0.05;
/// Measuring flicker (`flicker::measure`, D79), per frame, and per frame and megapixel decoded.
const LIGHT: [f64; 2] = [0.0006, 0.0009];
const STILL_READ: [(&str, f64); 6] = [
    ("jpeg", 0.0095),
    ("png", 0.0185),
    ("heic", 0.009),
    ("avif", 0.0125),
    ("webp", 0.019),
    ("tiff", 0.019),
];

/// What rendering `parts` costs, in the unit of the steps (painted pictures left out): for
/// the share of a render among the other steps of a call.
pub fn estimate(parts: &[RenderPlan], profile: Profile) -> f64 {
    let frames: i64 = parts.iter().map(|p| p.total_frames.max(0)).sum();
    let secs: f64 = parts.iter().map(seconds).sum();
    parts
        .iter()
        .map(|part| picture(part, profile, 0.0) + mix(part))
        .sum::<f64>()
        + join(parts.len(), frames, secs)
        + VERIFY
}

/// What rendering `plan` costs with its painted pictures, about (their megapixels from
/// `painted::painted_bytes`): for the share of the steps before a render.
pub fn estimate_all(plan: &RenderPlan, profile: Profile) -> f64 {
    // Half of 1.5 bytes a pixel (4:2:0), as `painted_bytes` counts.
    let painted = crate::painted::painted_bytes(plan, profile) as f64 / 0.75 / 1e6;
    estimate(std::slice::from_ref(plan), profile) + painted * (PAINT + PAINTED_READ)
}

/// What preparing a copy of a picture of `kind` and `size` pixels costs (D62).
pub fn estimate_still(kind: &str, (w, h): (u32, u32)) -> f64 {
    let read = (STILL_READ.iter())
        .find(|(k, _)| *k == kind)
        .map_or(0.019, |(_, c)| *c);
    STILL + f64::from(w) * f64::from(h) / 1e6 * read
}

/// What measuring the flicker of a source of `frames` frames of `size` pixels costs (D79).
pub fn estimate_light(frames: f64, (w, h): (u32, u32)) -> f64 {
    frames.max(1.0) * (LIGHT[0] + LIGHT[1] * f64::from(w) * f64::from(h) / 1e6)
}

/// What measuring the mix of `parts` costs (their sound runs).
pub fn estimate_mix(parts: &[RenderPlan]) -> f64 {
    parts.iter().map(mix).sum()
}

/// What measuring the loudness of a rendered `plan` costs (decoding its sound).
pub fn estimate_measure(plan: &RenderPlan) -> f64 {
    seconds(plan) * MEASURE
}

fn seconds(part: &RenderPlan) -> f64 {
    part.total_samples.max(0) as f64 / f64::from(part.sample_rate.max(1))
}

/// A picture run of `part`, which reads `painted` megapixels of painted pictures.
fn picture(part: &RenderPlan, profile: Profile, painted: f64) -> f64 {
    let (w, h) = output_size(part, profile);
    let mpx = f64::from(w) * f64::from(h) / 1e6;
    let per = PICTURE[usize::from(profile == Profile::Preview)];
    let decoded: i64 = part.segments.iter().map(|s| s.frames.max(0)).sum::<i64>()
        + part.overlays.iter().map(|o| o.frames.max(0)).sum::<i64>();
    let inputs = part.segments.len() + part.overlays.len();
    part.total_frames.max(0) as f64 * mpx * per
        + decoded as f64 * DECODE
        + painted * PAINTED_READ
        + inputs as f64 * INPUT[0]
}

/// A sound run of `part`.
fn mix(part: &RenderPlan) -> f64 {
    let inputs = part.segments.len() + part.audio_layers.len() + part.overlays.len();
    seconds(part) * SOUND + inputs as f64 * INPUT[1]
}

/// The join of `parts` parts, `frames` frames and `secs` seconds of sound.
fn join(parts: usize, frames: i64, secs: f64) -> f64 {
    parts as f64 * JOIN_PART + frames as f64 * JOIN_FRAME + secs * JOIN_SECOND
}

/// The steps of one render, each a span of the call's progress.
pub(crate) struct Steps {
    picture: Vec<Progress>,
    sound: Vec<Progress>,
    painted: Vec<Vec<Progress>>,
    join: Progress,
    verify: Progress,
}

impl Steps {
    /// Without a listener nothing is estimated.
    pub(crate) fn new(
        cancel: &CancelToken,
        parts: &[RenderPlan],
        jobs: &[Vec<Job<'_>>],
        profile: Profile,
    ) -> Steps {
        let progress = cancel.progress();
        if !progress.is_on() || parts.is_empty() {
            return Steps {
                picture: vec![Progress::default(); parts.len()],
                sound: vec![Progress::default(); parts.len()],
                painted: jobs
                    .iter()
                    .map(|j| vec![Progress::default(); j.len()])
                    .collect(),
                join: Progress::default(),
                verify: Progress::default(),
            };
        }
        let n = parts.len();
        let of = |what: &str, i: usize| match n {
            1 => what.to_string(),
            _ => format!("{what} (part {} of {n})", i + 1),
        };
        let mut names: Vec<String> = Vec::new();
        let mut costs: Vec<f64> = Vec::new();
        let mut frames = 0i64;
        let mut secs = 0.0;
        for (i, part) in parts.iter().enumerate() {
            let mut painted = 0.0;
            for job in jobs.get(i).map_or(&[][..], |j| &j[..]) {
                let mpx =
                    job.count.max(0) as f64 * f64::from(job.size.0) * f64::from(job.size.1) / 1e6;
                names.push(of("painting", i));
                costs.push(mpx * PAINT);
                painted += mpx;
            }
            names.push(of("picture", i));
            costs.push(picture(part, profile, painted));
            names.push(of("sound", i));
            costs.push(mix(part));
            frames += part.total_frames.max(0);
            secs += seconds(part);
        }
        names.push("joining".into());
        costs.push(join(n, frames, secs));
        names.push("verifying".into());
        costs.push(VERIFY);
        let list: Vec<(&str, f64)> = names.iter().map(|s| s.as_str()).zip(costs).collect();
        let mut spans = progress.steps(&list).into_iter();
        let mut next = || spans.next().unwrap_or_default();
        let mut steps = Steps {
            picture: Vec::new(),
            sound: Vec::new(),
            painted: Vec::new(),
            join: Progress::default(),
            verify: Progress::default(),
        };
        for i in 0..n {
            steps.painted.push(
                (0..jobs.get(i).map_or(0, Vec::len))
                    .map(|_| next())
                    .collect(),
            );
            steps.picture.push(next());
            steps.sound.push(next());
        }
        steps.join = next();
        steps.verify = next();
        steps
    }

    fn token(cancel: &CancelToken, p: Option<&Progress>) -> CancelToken {
        cancel.reporting(p.cloned().unwrap_or_default())
    }

    pub(crate) fn painted(&self, cancel: &CancelToken, (i, j): (usize, usize)) -> CancelToken {
        Self::token(cancel, self.painted.get(i).and_then(|p| p.get(j)))
    }

    /// Run `n` of part `i`: 0 its picture, 1 its sound.
    pub(crate) fn run(&self, cancel: &CancelToken, i: usize, n: usize) -> CancelToken {
        let of = if n == 0 { &self.picture } else { &self.sound };
        Self::token(cancel, of.get(i))
    }

    pub(crate) fn join(&self, cancel: &CancelToken) -> CancelToken {
        Self::token(cancel, Some(&self.join))
    }

    pub(crate) fn verify(&self, cancel: &CancelToken) -> CancelToken {
        self.verify.start();
        Self::token(cancel, Some(&self.verify))
    }
}
