//! Following an object through frames.
//!
//! The agent gives a box on one frame (and may correct it on others); [`Track`] follows what
//! is inside it through the frames before and after and says for every frame where it is
//! (centre and size), how sure that is, or that it is lost or outside the frame. It never gives
//! a place it did not find: a covered object is lost, not guessed, and so is one too small to
//! tell from things alike. No model: what the object is stays unknown.
//!
//! How (chosen by measurement over correlation alone and optical flow alone):
//! - The place: normalized correlation of a template of the box (largest side 32 samples,
//!   weighted to an oval, since a box's corners hold mostly background) over a pyramid of the
//!   grey frame, first coarse around where the object is going, then fine. The template is
//!   renewed only while the object changes slowly as a whole; the first one corrects drift.
//! - The size: the median change of distances between points followed by optical flow
//!   (Lucas-Kanade, forward and backward) inside the oval. Correlation alone lets the size of
//!   smooth objects shrink frame after frame; it corrects the flow only where its answer is
//!   sharp. The box keeps its shape and does not turn.
//! - Not followed: the best correlation is under 0.5 or more than 0.35 under what is usual for
//!   the object lately, or less than half of the box is inside the frame. It is outside rather
//!   than lost when less than three quarters of the box would be inside where it was going. A
//!   sudden fall or parts that stop agreeing (a cover coming in) stop the template's renewal,
//!   so it does not learn the cover.
//! - Too small: a box under 6 pixels on its shorter side is not given (nor taken as the box to
//!   follow): at that size any blob alike matches.
//! - Found again: around the last place it looked as usual, wider every frame (up to four
//!   sizes); a place must correlate at least 0.75 and within 0.15 of what was usual with the
//!   template as it was last (the object looks now as it did when lost, not as long ago), at
//!   least 0.5 with the first, beat every other place by 0.1, and do so three frames in a row.
//!   A look-alike that is not clearly better than everything else is never taken.
//! - How sure: the lower of two correlations at the place, with the template as it is now and
//!   with the first one, the look of the box given. The current template can slide onto the
//!   background slowly and keep matching what it has become; the first cannot, so `sure` falls
//!   as the place stops looking like the box given. It falls as well where the object turns, is
//!   covered in part or leaves in part, and stays low where it looks unlike its box for long,
//!   though followed. It is not a probability. Between two boxes both directions' values are
//!   blended like the places, so the nearer box counts more.
//! - Cuts: a cut that is told ends the track in that direction; a change of the whole picture
//!   that is not told ends it too, unless the object is plainly still there.
//!
//! The same numbers on every platform: pixels and correlation sums are integers; other values
//! use only IEEE additions, multiplications, divisions and square roots (Rust never fuses them
//! on its own), sorts are total and nothing depends on hashing order. A test hashes the
//! results bit for bit.

mod flow;
mod grid;

#[cfg(test)]
mod film;
#[cfg(test)]
mod tests;

use grid::{Grid, NONE, Pyramid, cells, correlate, sample, weights};
use serde::{Deserialize, Serialize};

/// Version of the tracker's results: part of the key under which they are kept.
pub const TRACK_VERSION: u32 = 1;

/// A box: its centre and size as fractions of the frame's width and height.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Found in this frame: the sample has a box.
    Followed,
    /// Not found: covered, changed beyond recognition, or past a cut.
    Lost,
    /// Gone over the edge of the frame.
    Outside,
}

/// What the tracker says about one frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub state: State,
    /// The box, only when followed.
    pub rect: Option<Rect>,
    /// How well the object's look matches at that place (0..1); 0 when not followed.
    pub sure: f32,
}

impl Sample {
    const LOST: Sample = Sample {
        state: State::Lost,
        rect: None,
        sure: 0.0,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackError {
    /// The frames are under 16 pixels on a side, or a frame fed is not `w` x `h` bytes.
    FrameSize,
    /// No box, a box's frame is past the end, or two boxes share a frame.
    Anchor,
    /// The box given at `frame` cannot be followed.
    Box { frame: usize, why: BoxError },
    /// A frame fed out of order: forward frames must come one by one from the first box on,
    /// then backward frames one by one from the last box down.
    Order,
}

/// Why a box cannot be followed. A box reaching past the edge of the frame is cut to the frame
/// when at least half of it is inside (boxes drawn by eye often reach a little past it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxError {
    /// A coordinate is not a number, or a side is not positive.
    Invalid,
    /// Less than half of the box is inside the frame.
    Outside,
    /// Under 6 pixels on a side (after cutting it to the frame) at the size of the frames.
    Small,
    /// Nothing in it differs enough to follow (found when its frame is fed).
    Flat,
}

impl std::fmt::Display for TrackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrackError::FrameSize => f.write_str("frames of another size than the track's"),
            TrackError::Anchor => {
                f.write_str("no box, a box at a frame outside the range, or two boxes at one frame")
            }
            TrackError::Box { frame, why } => write!(f, "the box at frame {frame}: {why}"),
            TrackError::Order => f.write_str("a frame fed out of order"),
        }
    }
}

impl std::fmt::Display for BoxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BoxError::Invalid => "not a box (a coordinate is not a number or a side not positive)",
            BoxError::Outside => "less than half of it is inside the frame",
            BoxError::Small => "under 6 pixels on a side at the size of the frames",
            BoxError::Flat => "nothing in it differs enough to follow",
        })
    }
}

/// The box as it is followed: unchanged when it lies inside the frame, cut to the frame when at
/// least half of it does.
fn clip(r: Rect, w: usize, h: usize) -> Result<Rect, BoxError> {
    let (x, y, bw, bh) = (r.x as f64, r.y as f64, r.w as f64, r.h as f64);
    if ![x, y, bw, bh].iter().all(|v| v.is_finite()) || bw <= 0.0 || bh <= 0.0 {
        return Err(BoxError::Invalid);
    }
    let (l, rt) = (x - bw / 2.0, x + bw / 2.0);
    let (t, b) = (y - bh / 2.0, y + bh / 2.0);
    let out = if l >= 0.0 && rt <= 1.0 && t >= 0.0 && b <= 1.0 {
        r
    } else {
        let (l, rt, t, b) = (l.max(0.0), rt.min(1.0), t.max(0.0), b.min(1.0));
        let (cw, ch) = ((rt - l).max(0.0), (b - t).max(0.0));
        if cw * ch < 0.5 * bw * bh {
            return Err(BoxError::Outside);
        }
        Rect {
            x: ((l + rt) / 2.0) as f32,
            y: ((t + b) / 2.0) as f32,
            w: cw as f32,
            h: ch as f32,
        }
    };
    if (out.w as f64) * (w as f64) < MIN_SIDE || (out.h as f64) * (h as f64) < MIN_SIDE {
        return Err(BoxError::Small);
    }
    Ok(out)
}

impl std::error::Error for TrackError {}

/// Thresholds of the tracker. They are fixed, so results are kept under [`TRACK_VERSION`]
/// alone; a change of any of them is a new version.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Params {
    /// Largest side of the template in samples.
    pub template: usize,
    /// Scale step between the three scales tried in every frame.
    pub scale_step: f64,
    /// How far from the predicted place the object is looked for in a followed frame, in
    /// object sizes (plus 4 frame pixels).
    pub reach: f64,
    /// Correlation below which the object is lost (also when 0.35 under what is usual lately).
    pub keep: f32,
    /// Correlation with the current template a place must reach to be found again, and by how
    /// much it must beat any other place.
    pub again: f32,
    pub margin: f32,
    /// Frames in a row a place must be found in before it is followed again.
    pub confirm: usize,
    /// How fast the search for a lost object widens, in object sizes per frame.
    pub widen: f64,
    /// Correlation under which the template is renewed (if the change looks like the object's
    /// own, see `Follower::follow`).
    pub renew: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            template: 32,
            scale_step: 1.04,
            reach: 0.5,
            keep: 0.5,
            again: 0.75,
            margin: 0.1,
            confirm: 3,
            widen: 0.15,
            renew: 0.9,
        }
    }
}

/// Least share of the box that must lie inside the frame for a place to be given (and of a
/// template for a place to be scored): from less than half of an object its place is a guess.
const MIN_INSIDE: f64 = 0.5;

/// How much better than the middle scale a neighbouring one must correlate to move the scale
/// a whole step, and how peaked the three must be (second difference) to move it less. The flow
/// predicts the scale; correlation corrects it only where its answer is sharp.
const STEP_MARGIN: f32 = 0.03;
const PEAKED: f64 = 0.08;

/// The farthest a lost object is looked for from where it was last seen, in object sizes.
const FARTHEST: f64 = 4.0;

/// The shortest side of a box that is given or taken, frame pixels.
const MIN_SIDE: f64 = 6.0;

/// The least correlation with the first template at a place found again: the current one
/// alone could have learnt the background.
const AGAIN_FIRST: f32 = 0.5;

#[derive(Debug, Clone, Copy)]
struct Found {
    cx: f64,
    cy: f64,
    s: f64,
    v: f32,
}

#[derive(Debug, Clone)]
struct Templ {
    fine: Grid,
    coarse: Option<Grid>,
}

/// Weights of the fine and the coarse template's samples.
#[derive(Debug, Clone)]
struct Weights {
    fine: Vec<u8>,
    coarse: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Followed,
    Lost,
    Outside,
    /// Past a cut: nothing more in this direction.
    Ended,
}

/// Follows one object in one direction from the frame of its box.
pub(crate) struct Follower {
    p: Params,
    w: usize,
    h: usize,
    /// The box's size at scale 1, frame pixels.
    bw: f64,
    bh: f64,
    /// Frame pixels between template samples at scale 1, and the template's size.
    g0: f64,
    tw: usize,
    th: usize,
    first: Templ,
    current: Templ,
    wts: Weights,
    cx: f64,
    cy: f64,
    s: f64,
    vx: f64,
    vy: f64,
    mode: Mode,
    /// Frames since the object was last followed.
    missing: usize,
    /// Places found while lost, waiting for confirmation (one per frame, the last frames).
    pending: Vec<Found>,
    /// Correlations of the last followed frames: what is usual for this object now.
    scores: Vec<f32>,
    /// The last place whose correlation was usual (not covered in part).
    good: Found,
    cuts: CutWatch,
    /// The previous frame, for the flow.
    prev: Pyramid,
    pub out: Vec<Sample>,
}

impl Follower {
    /// Start at the frame of the box (that frame's sample is the box itself). `rect` is a box
    /// as [`clip`] gives it, and `frame` has `w` x `h` bytes.
    pub fn new(
        w: usize,
        h: usize,
        frame: &[u8],
        rect: Rect,
        p: Params,
    ) -> Result<Follower, BoxError> {
        let pyr = Pyramid::new(w, h, frame);
        let (cx, cy) = (rect.x as f64 * w as f64, rect.y as f64 * h as f64);
        let (bw, bh) = (rect.w as f64 * w as f64, rect.h as f64 * h as f64);
        let g0 = (bw.max(bh) / p.template as f64).max(1.0);
        // Rounded down, so the samples stay inside the box (and the frame, for a box at its edge).
        let even = |v: f64| (2.0 * (v / (2.0 * g0)).floor()).max(4.0) as usize;
        let (tw, th) = (even(bw), even(bh));
        let first = Self::take(&pyr, cx, cy, g0, tw, th);
        if !first.fine.full() {
            return Err(BoxError::Outside);
        }
        if first.fine.stats().1 < 2.0 {
            return Err(BoxError::Flat);
        }
        let mut cuts = CutWatch::default();
        cuts.strong(&pyr);
        let sample = Sample {
            state: State::Followed,
            rect: Some(rect),
            sure: 1.0,
        };
        Ok(Follower {
            p,
            w,
            h,
            bw,
            bh,
            g0,
            tw,
            th,
            current: first.clone(),
            first,
            wts: Weights {
                fine: weights(tw, th),
                coarse: weights(tw / 2, th / 2),
            },
            cx,
            cy,
            s: 1.0,
            vx: 0.0,
            vy: 0.0,
            mode: Mode::Followed,
            missing: 0,
            pending: Vec::new(),
            scores: Vec::new(),
            good: Found {
                cx,
                cy,
                s: 1.0,
                v: 1.0,
            },
            cuts,
            prev: pyr,
            out: vec![sample],
        })
    }

    fn take(pyr: &Pyramid, cx: f64, cy: f64, g: f64, tw: usize, th: usize) -> Templ {
        let fine = sample(pyr, cx, cy, g, tw, th);
        let coarse = (tw.min(th) >= 16).then(|| sample(pyr, cx, cy, 2.0 * g, tw / 2, th / 2));
        Templ { fine, coarse }
    }

    /// The object's size (geometric mean of the box's sides) at scale `s`, frame pixels.
    fn size(&self, s: f64) -> f64 {
        (self.bw * self.bh).sqrt() * s
    }

    /// The median correlation of the last followed frames (`None` until there are three).
    fn typical(&self) -> Option<f32> {
        if self.scores.len() < 3 {
            return None;
        }
        let mut v = self.scores.clone();
        v.sort_by(|a, b| a.total_cmp(b));
        Some(v[v.len() / 2])
    }

    /// The box at scale `s` is at least `MIN_SIDE` pixels on both sides.
    fn big(&self, s: f64) -> bool {
        self.bw.min(self.bh) * s >= MIN_SIDE
    }

    /// Share of the box at (`cx`, `cy`, `s`) inside the frame.
    fn inside(&self, cx: f64, cy: f64, s: f64) -> f64 {
        let (hw, hh) = (self.bw * s / 2.0, self.bh * s / 2.0);
        let ix = ((cx + hw).min(self.w as f64) - (cx - hw).max(0.0)).max(0.0);
        let iy = ((cy + hh).min(self.h as f64) - (cy - hh).max(0.0)).max(0.0);
        ix * iy / (4.0 * hw * hh)
    }

    fn rect(&self, f: &Found) -> Rect {
        Rect {
            x: (f.cx / self.w as f64) as f32,
            y: (f.cy / self.h as f64) as f32,
            w: (self.bw * f.s / self.w as f64) as f32,
            h: (self.bh * f.s / self.h as f64) as f32,
        }
    }

    /// The best place of `grid` (spacing `g`) in a window of `r` shifts around (`x`, `y`), with
    /// its sub-sample peak, and the best value of any other peak.
    #[allow(clippy::too_many_arguments)]
    fn search(
        pyr: &Pyramid,
        grid: &Grid,
        wt: &[u8],
        x: f64,
        y: f64,
        g: f64,
        r: usize,
    ) -> Option<(f64, f64, f32, f32)> {
        let win = sample(pyr, x, y, g, grid.w + 2 * r, grid.h + 2 * r);
        let m = correlate(grid, wt, &win, MIN_INSIDE);
        let (bx, by, v) = m.best()?;
        let (ox, oy) = m.refine(bx, by);
        let other = m.best_away(bx, by, (grid.w.min(grid.h) / 2).max(2));
        Some((
            x + (bx as f64 + ox - r as f64) * g,
            y + (by as f64 + oy - r as f64) * g,
            v,
            other,
        ))
    }

    /// The place of template `t` near (`x`, `y`) at about scale `s`: coarse over `reach`
    /// frame pixels, then fine at three scales.
    fn find(&self, pyr: &Pyramid, t: &Templ, x: f64, y: f64, s: f64, reach: f64) -> Option<Found> {
        let g = self.g0 * s;
        let (mut x, mut y, mut r) = (x, y, (reach / g).ceil().max(2.0) as usize);
        if let Some(c) = &t.coarse {
            let rc = (reach / (2.0 * g)).ceil().max(1.0) as usize;
            let (cx, cy, _, _) = Self::search(pyr, c, &self.wts.coarse, x, y, 2.0 * g, rc)?;
            (x, y, r) = (cx, cy, 2);
        }
        self.scales(pyr, t, x, y, s, r)
    }

    /// Fine search at scales `s / q`, `s` and `s * q`, `r` shifts around (`x`, `y`) at the
    /// middle one and two at the others. The scale moves only where the correlation shows it
    /// plainly: a whole step when a neighbour beats the middle by `STEP_MARGIN`, else to the top
    /// of a parabola through the three when it is peaked by at least `PEAKED`. A flat response
    /// (a smooth or soft object) keeps the scale: there noise alone would make it wander.
    fn scales(&self, pyr: &Pyramid, t: &Templ, x: f64, y: f64, s: f64, r: usize) -> Option<Found> {
        let q = self.p.scale_step;
        let g = self.g0 * s;
        let wf = &self.wts.fine;
        let (mx, my, mv, _) = Self::search(pyr, &t.fine, wf, x, y, g, r)?;
        let lo = Self::search(pyr, &t.fine, wf, mx, my, g / q, 2);
        let hi = Self::search(pyr, &t.fine, wf, mx, my, g * q, 2);
        let (lv, hv) = (lo.map_or(NONE, |f| f.2), hi.map_or(NONE, |f| f.2));
        let found = |(fx, fy, v, _): (f64, f64, f32, f32), s: f64| Found {
            cx: fx,
            cy: fy,
            s,
            v,
        };
        if let Some(h) = hi
            && hv >= mv + STEP_MARGIN
            && hv >= lv
        {
            return Some(found(h, s * q));
        }
        if let Some(l) = lo
            && lv >= mv + STEP_MARGIN
        {
            return Some(found(l, s / q));
        }
        let mut scale = s;
        if lv > NONE && hv > NONE {
            let (a, c, b) = (lv as f64, mv as f64, hv as f64);
            let d = a - 2.0 * c + b;
            if d < -PEAKED {
                let off = (0.5 * (a - b) / d).clamp(-0.5, 0.5);
                scale = if off >= 0.0 {
                    s * (1.0 + off * (q - 1.0))
                } else {
                    s * (1.0 + off * (1.0 - 1.0 / q))
                };
            }
        }
        Some(Found {
            cx: mx,
            cy: my,
            s: scale,
            v: mv,
        })
    }

    /// Places of either template within `radius` frame pixels of (`x`, `y`) that reach
    /// `min`, best first, one per place.
    fn scan(&self, pyr: &Pyramid, x: f64, y: f64, s: f64, radius: f64, min: f32) -> Vec<Found> {
        let g = self.g0 * s;
        let mut out: Vec<Found> = Vec::new();
        for t in [&self.first, &self.current] {
            let (grid, wt, gg) = match &t.coarse {
                Some(c) => (c, &self.wts.coarse, 2.0 * g),
                None => (&t.fine, &self.wts.fine, g),
            };
            // Only the part of the circle's square that can hold a place inside the frame.
            let r = (radius / gg).ceil().max(2.0) as usize;
            let win = sample(pyr, x, y, gg, grid.w + 2 * r, grid.h + 2 * r);
            let m = correlate(grid, wt, &win, MIN_INSIDE);
            let coarse_min = if t.coarse.is_some() {
                min - 0.25
            } else {
                min - 0.1
            };
            for (px, py, _) in m.peaks(coarse_min, (grid.w.min(grid.h) / 2).max(2), 4) {
                let cx = x + (px as f64 - r as f64) * gg;
                let cy = y + (py as f64 - r as f64) * gg;
                if let Some(f) = self.scales(pyr, t, cx, cy, s, 2) {
                    out.push(f);
                }
            }
        }
        out.sort_by(|a, b| b.v.total_cmp(&a.v));
        let mut kept: Vec<Found> = Vec::new();
        let near = 0.5 * self.size(s);
        for f in out {
            if kept
                .iter()
                .all(|k| (k.cx - f.cx).abs() > near || (k.cy - f.cy).abs() > near)
            {
                kept.push(f);
            }
        }
        kept
    }

    /// Follow into the next frame in the direction of travel. `cut`: a cut lies between the
    /// previous frame and this one.
    pub fn step(&mut self, frame: &[u8], cut: bool) {
        if self.mode == Mode::Ended {
            self.out.push(Sample::LOST);
            return;
        }
        let pyr = Pyramid::new(self.w, self.h, frame);
        let changed = self.cuts.strong(&pyr);
        if cut {
            self.end();
            return;
        }
        let sample = match self.mode {
            Mode::Followed => self.follow(&pyr),
            _ => self.look_again(&pyr),
        };
        // A cut no one told of: the whole picture changed and the object is not plainly
        // where it was.
        if changed && (sample.state != State::Followed || sample.sure < 0.8) {
            self.end();
            return;
        }
        self.out.push(sample);
        self.prev = pyr;
    }

    fn end(&mut self) {
        self.mode = Mode::Ended;
        self.pending.clear();
        self.out.push(Sample::LOST);
    }

    fn follow(&mut self, pyr: &Pyramid) -> Sample {
        // The flow says how much the object grew; correlation finds where it is.
        let s = self
            .flow_scale(&self.prev, pyr)
            .map_or(self.s, |r| (self.s * r).clamp(0.05, 20.0));
        let (px, py) = (self.cx + self.vx, self.cy + self.vy);
        let reach = self.p.reach * self.size(s) + 4.0;
        let found = self.find(pyr, &self.current, px, py, s, reach);
        // Far below what is usual for this object is not it, or not enough of it to place.
        let keep = self
            .typical()
            .map_or(self.p.keep, |t| self.p.keep.max(t - 0.35));
        // Found but too small: it is looked for again at that size, so it is not taken back at
        // the larger one it had.
        if let Some(f) = found
            && f.v >= keep
            && !self.big(f.s)
        {
            self.good = f;
        }
        let Some(mut f) = found
            .filter(|f| f.v >= keep && self.inside(f.cx, f.cy, f.s) >= MIN_INSIDE && self.big(f.s))
        else {
            self.mode = if self.inside(px, py, s) < 0.75 {
                Mode::Outside
            } else {
                Mode::Lost
            };
            self.missing = 1;
            return Sample {
                state: if self.mode == Mode::Outside {
                    State::Outside
                } else {
                    State::Lost
                },
                rect: None,
                sure: 0.0,
            };
        };
        let vc = f.v;
        // A cover coming in, not a change of the object: the correlation falls suddenly, or
        // some parts of the template stop agreeing while others still do (the cells are
        // weighted like the template, so the box's corners, mostly background, hardly count).
        // Then the template is not renewed and the correlation does not set the scale.
        let here = sample(pyr, f.cx, f.cy, self.g0 * f.s, self.tw, self.th);
        let c = cells(&self.current.fine, &here, &self.wts.fine, 3);
        let mean = |i: usize, d: usize| {
            let v = [c[i], c[i + d], c[i + 2 * d]];
            let (sum, n) = v
                .iter()
                .filter(|&&x| x > NONE)
                .fold((0.0, 0), |(s, n), &x| (s + x, n + 1));
            (n > 0).then_some(sum / n as f32)
        };
        let differ =
            |a: Option<f32>, b: Option<f32>| a.zip(b).is_some_and(|(a, b)| (a - b).abs() > 0.3);
        // Left against right, top against bottom: a turn changes opposite sides alike.
        let one_sided = differ(mean(0, 3), mean(2, 3)) || differ(mean(0, 1), mean(6, 1));
        let sudden = self.scores.last().is_some_and(|&p| vc < p - 0.08);
        let usual = !sudden && !one_sided;
        if sudden {
            // Something came over the object: neither the correlation's scale nor the flow's
            // (its points may be on the cover) is trusted.
            f.s = self.s;
        } else if one_sided {
            // Maybe a cover from one side, maybe the background behind the object: the flow's
            // prediction (or the last scale) is kept, not the correlation's.
            f.s = s;
        }
        // The first template, near where the current one went, corrects slow drift; when it
        // agrees the current one may be renewed from there.
        let mut agreed = false;
        // How much the place looks like the box given: the second look that `sure` keeps.
        let mut first = 0.0;
        if let Some(a) = self.scales(pyr, &self.first, f.cx, f.cy, f.s, 2) {
            first = a.v;
            let g = self.g0 * f.s;
            if a.v >= 0.4
                && (a.cx - f.cx).abs() <= g
                && (a.cy - f.cy).abs() <= g
                && (a.s / f.s - 1.0).abs() <= 0.03
            {
                agreed = true;
                f = Found {
                    v: f.v.max(a.v),
                    s: if usual { a.s } else { f.s },
                    ..a
                };
            }
        }
        f.s = f.s.clamp(0.05, 20.0);
        // Renew only where the object went as it was going, and looks about as much like
        // itself as lately, unless the first template confirms the place.
        let size = self.size(f.s);
        let steady =
            (f.cx - px).abs() <= 0.25 * size + 1.0 && (f.cy - py).abs() <= 0.25 * size + 1.0;
        let near_usual = self.typical().is_none_or(|t| vc >= t - 0.1);
        if usual
            && vc < self.p.renew
            && (agreed || (steady && near_usual && vc >= 0.75))
            && self.inside(f.cx, f.cy, f.s) >= 0.999
        {
            let t = Self::take(pyr, f.cx, f.cy, self.g0 * f.s, self.tw, self.th);
            if t.fine.full() && t.fine.stats().1 >= 2.0 {
                self.current = t;
            }
        }
        self.scores.push(vc);
        if self.scores.len() > 15 {
            self.scores.remove(0);
        }
        if usual {
            self.good = f;
        }
        self.vx = 0.5 * self.vx + 0.5 * (f.cx - self.cx);
        self.vy = 0.5 * self.vy + 0.5 * (f.cy - self.cy);
        (self.cx, self.cy, self.s) = (f.cx, f.cy, f.s);
        self.missing = 0;
        Sample {
            state: State::Followed,
            rect: Some(self.rect(&f)),
            sure: vc.min(first).clamp(0.0, 1.0),
        }
    }

    /// While lost or outside: look for the object around where it was, wider with every
    /// frame, and take it back only when one place stands out for `confirm` frames in a row.
    fn look_again(&mut self, pyr: &Pyramid) -> Sample {
        self.missing += 1;
        let state = if self.mode == Mode::Outside {
            State::Outside
        } else {
            State::Lost
        };
        let nothing = Sample {
            state,
            rect: None,
            sure: 0.0,
        };
        // Around the last place where the object looked as usual, at its scale there; a place
        // must look nearly as much like it as it did then, with the template as it was last.
        let g = self.good;
        let size = self.size(g.s);
        let radius = (self.p.reach + self.p.widen * self.missing as f64) * size + 4.0;
        let radius = radius.min(FARTHEST * size + 4.0);
        let again = self
            .typical()
            .map_or(self.p.again, |t| self.p.again.max(t - 0.15));
        // Only places mostly inside the frame: over the few samples of one that is not, the
        // correlation runs high by chance, and such a place would neither win nor be a rival.
        let found: Vec<Found> = self
            .scan(pyr, g.cx, g.cy, g.s, radius, again)
            .into_iter()
            .filter(|f| self.inside(f.cx, f.cy, f.s) >= 0.7 && self.big(f.s))
            .collect();
        let best = found.first().copied();
        let other = found.get(1).map_or(NONE, |f| f.v);
        // Both templates must agree on the best place: the first alone, a look from long
        // before, took a part of the object at a wrong size (measured, D67).
        let look = |t: &Templ, b: &Found| {
            self.scales(pyr, t, b.cx, b.cy, b.s, 2)
                .map_or(NONE, |a| a.v)
        };
        let Some((b, now, first)) = best
            .filter(|b| b.v >= again && b.v - other >= self.p.margin)
            .map(|b| (b, look(&self.current, &b), look(&self.first, &b)))
            .filter(|&(_, now, first)| now >= again && first >= AGAIN_FIRST)
        else {
            self.pending.clear();
            return nothing;
        };
        let steady = self.pending.last().is_none_or(|l| {
            let step = 0.25 * self.size(l.s);
            (b.cx - l.cx).abs() <= step
                && (b.cy - l.cy).abs() <= step
                && (b.s / l.s - 1.0).abs() <= 0.1
        });
        if !steady {
            self.pending.clear();
        }
        // `v` of a waiting place is its `sure`, made as in a followed frame.
        self.pending.push(Found {
            v: now.min(first),
            ..b
        });
        if self.pending.len() < self.p.confirm {
            return nothing;
        }
        // Found again: the waiting frames get their places too.
        let n = self.pending.len();
        let start = self.out.len() + 1 - n;
        for (k, f) in self.pending.clone().iter().enumerate().take(n - 1) {
            self.out[start + k] = Sample {
                state: State::Followed,
                rect: Some(self.rect(f)),
                sure: f.v,
            };
        }
        let last = self.pending[n - 1];
        let prev = if n >= 2 { self.pending[n - 2] } else { last };
        self.vx = last.cx - prev.cx;
        self.vy = last.cy - prev.cy;
        (self.cx, self.cy, self.s) = (last.cx, last.cy, last.s);
        self.good = last;
        self.pending.clear();
        self.mode = Mode::Followed;
        self.missing = 0;
        Sample {
            state: State::Followed,
            rect: Some(self.rect(&last)),
            sure: last.v,
        }
    }
}

/// A cut that the caller did not tell of, as the shot detection finds one (`video::detect_cuts`)
/// but from past frames only: the mean difference jumps far above its recent median and the
/// histogram changes.
#[derive(Default)]
struct CutWatch {
    prev: Option<Vec<u8>>,
    hist: [u32; 16],
    mads: Vec<f32>,
}

impl CutWatch {
    fn strong(&mut self, pyr: &Pyramid) -> bool {
        let plane = pyr
            .levels
            .iter()
            .find(|p| p.w <= 96)
            .unwrap_or(&pyr.levels[pyr.levels.len() - 1]);
        let n = plane.px.len().max(1);
        let mut hist = [0u32; 16];
        for &p in &plane.px {
            hist[(p >> 4) as usize] += 1;
        }
        let Some(prev) = self.prev.replace(plane.px.clone()) else {
            self.hist = hist;
            return false;
        };
        let d: u64 = plane
            .px
            .iter()
            .zip(&prev)
            .map(|(a, b)| a.abs_diff(*b) as u64)
            .sum();
        let mad = d as f32 / n as f32;
        let hd = hist
            .iter()
            .zip(&self.hist)
            .map(|(a, b)| a.abs_diff(*b))
            .sum::<u32>() as f32
            / n as f32;
        self.hist = hist;
        let mut recent = self.mads.clone();
        recent.sort_by(|a, b| a.total_cmp(b));
        let local = recent.get(recent.len() / 2).copied().unwrap_or(0.0);
        self.mads.push(mad);
        if self.mads.len() > 15 {
            self.mads.remove(0);
        }
        (mad >= 20.0 && mad >= 3.0 * local + 8.0 && hd >= 0.15) || (hd >= 0.8 && mad >= 8.0)
    }
}

/// Follows one object through `frames` frames from boxes at some of them, in both directions.
///
/// The caller feeds grey frames (`w` x `h` bytes, of any size: boxes are fractions) twice:
/// forward over [`Track::forward_range`] in increasing order, then backward over
/// [`Track::backward_range`] in decreasing order, then calls [`Track::finish`]. The tracker
/// keeps only the frame before the current one, so the backward pass may be decoded in blocks
/// read forward and fed reversed. Each box follows until the next one; between two boxes both
/// directions meet and are joined, and where they disagree the frame is lost.
///
/// A track made with [`Track::open`] learns its boxes and cuts as the frames come, each before
/// its frame is fed forward, and has as many frames as were fed: the same boxes and cuts give
/// the same samples as [`Track::new`].
pub struct Track {
    w: usize,
    h: usize,
    p: Params,
    anchors: Vec<(usize, Rect)>,
    cuts: Vec<usize>,
    /// Made by `open`: the frames are counted as they come.
    open: bool,
    /// The forward pass of an open track is over.
    done: bool,
    fwd: Vec<Option<Sample>>,
    bwd: Vec<Option<Sample>>,
    /// The follower at work: the frame it started at, and whether it goes backward.
    run: Option<(usize, bool, Follower)>,
    /// The backward pass has begun.
    back: bool,
    /// The frame fed last.
    last: Option<usize>,
}

impl Track {
    /// A track of `frames` frames of `w` x `h` grey pixels. `anchors`: frame indices and the
    /// boxes given there (the first box and any corrections); a box reaching past the edge is
    /// cut to the frame, and [`Track::finish`] gives it back so. `cuts`: indices of frames that
    /// start a new shot.
    pub fn new(
        w: usize,
        h: usize,
        frames: usize,
        anchors: &[(usize, Rect)],
        cuts: &[usize],
    ) -> Result<Track, TrackError> {
        Track::with(w, h, frames, anchors, cuts, Params::default())
    }

    pub(crate) fn with(
        w: usize,
        h: usize,
        frames: usize,
        anchors: &[(usize, Rect)],
        cuts: &[usize],
        p: Params,
    ) -> Result<Track, TrackError> {
        if w < 16 || h < 16 {
            return Err(TrackError::FrameSize);
        }
        let mut a = anchors.to_vec();
        a.sort_by_key(|x| x.0);
        if a.is_empty() || a.iter().any(|x| x.0 >= frames) || a.windows(2).any(|p| p[0].0 == p[1].0)
        {
            return Err(TrackError::Anchor);
        }
        for (frame, rect) in &mut a {
            *rect = clip(*rect, w, h).map_err(|why| TrackError::Box { frame: *frame, why })?;
        }
        let mut cuts = cuts.to_vec();
        cuts.sort_unstable();
        cuts.dedup();
        Ok(Track {
            w,
            h,
            p,
            anchors: a,
            cuts,
            open: false,
            done: false,
            fwd: vec![None; frames],
            bwd: vec![None; frames],
            run: None,
            back: false,
            last: None,
        })
    }

    /// A track of `w` x `h` grey frames whose boxes ([`Track::anchor`]) and cuts
    /// ([`Track::cut`]) are told as the frames come, and whose length is that of its passes.
    pub fn open(w: usize, h: usize) -> Result<Track, TrackError> {
        if w < 16 || h < 16 {
            return Err(TrackError::FrameSize);
        }
        Ok(Track {
            w,
            h,
            p: Params::default(),
            anchors: Vec::new(),
            cuts: Vec::new(),
            open: true,
            done: false,
            fwd: Vec::new(),
            bwd: Vec::new(),
            run: None,
            back: false,
            last: None,
        })
    }

    /// The box at frame `i` of an open track: after the boxes before it and before frame `i` is
    /// fed forward.
    pub fn anchor(&mut self, i: usize, rect: Rect) -> Result<(), TrackError> {
        let fed = self.last.is_some_and(|l| i <= l);
        let before = self.anchors.last().is_some_and(|a| i <= a.0);
        if !self.open || self.back || self.done || fed || before {
            return Err(TrackError::Anchor);
        }
        let rect = clip(rect, self.w, self.h).map_err(|why| TrackError::Box { frame: i, why })?;
        self.anchors.push((i, rect));
        Ok(())
    }

    /// Frame `i` of an open track starts a new shot: before frame `i` is fed forward, or after
    /// the forward pass (the backward one reads it), before the backward pass begins.
    pub fn cut(&mut self, i: usize) -> Result<(), TrackError> {
        let fed = self.last.is_some_and(|l| i <= l) && !self.done;
        if !self.open || self.back || fed {
            return Err(TrackError::Order);
        }
        if let Err(at) = self.cuts.binary_search(&i) {
            self.cuts.insert(at, i);
        }
        Ok(())
    }

    /// The forward pass of an open track is over: cuts before its last frame may still be told,
    /// for the backward pass.
    pub fn forward_done(&mut self) {
        self.done = true;
    }

    /// Frames the forward pass reads: from the first box to the end.
    pub fn forward_range(&self) -> std::ops::Range<usize> {
        self.anchors[0].0..self.fwd.len()
    }

    /// Frames the backward pass reads (fed from the last one down): up to the last box.
    pub fn backward_range(&self) -> std::ops::Range<usize> {
        0..self.anchors[self.anchors.len() - 1].0 + 1
    }

    fn anchor_at(&self, i: usize) -> Option<Rect> {
        self.anchors.iter().find(|a| a.0 == i).map(|a| a.1)
    }

    /// Frame `i` of the forward pass: every frame of [`Track::forward_range`] in increasing
    /// order.
    pub fn forward(&mut self, i: usize, frame: &[u8]) -> Result<(), TrackError> {
        if self.anchors.is_empty() {
            return Err(TrackError::Anchor);
        }
        let next = self.last.map_or(self.forward_range().start, |l| l + 1);
        if self.back || self.done || i != next {
            return Err(TrackError::Order);
        }
        let cut = self.cuts.binary_search(&i).is_ok();
        self.feed(i, frame, cut, false)
    }

    /// Frame `i` of the backward pass, after the forward one: every frame of
    /// [`Track::backward_range`] in decreasing order.
    pub fn backward(&mut self, i: usize, frame: &[u8]) -> Result<(), TrackError> {
        if self.anchors.is_empty() {
            return Err(TrackError::Anchor);
        }
        if !self.back {
            self.back = true;
            self.last = None;
            self.stop();
        }
        let next = match self.last {
            None => Some(self.backward_range().end - 1),
            Some(l) => l.checked_sub(1),
        };
        if next != Some(i) {
            return Err(TrackError::Order);
        }
        let cut = self.cuts.binary_search(&(i + 1)).is_ok();
        self.feed(i, frame, cut, true)
    }

    fn feed(&mut self, i: usize, frame: &[u8], cut: bool, back: bool) -> Result<(), TrackError> {
        if frame.len() != self.w * self.h {
            return Err(TrackError::FrameSize);
        }
        if let Some(rect) = self.anchor_at(i) {
            let f = Follower::new(self.w, self.h, frame, rect, self.p)
                .map_err(|why| TrackError::Box { frame: i, why })?;
            self.stop();
            self.run = Some((i, back, f));
        } else if let Some((_, _, f)) = &mut self.run {
            f.step(frame, cut);
        }
        self.last = Some(i);
        Ok(())
    }

    /// Put the running follower's samples in their places.
    fn stop(&mut self) {
        let Some((start, back, f)) = self.run.take() else {
            return;
        };
        let slots = if back { &mut self.bwd } else { &mut self.fwd };
        // An open track has the frames fed: forward up to the last, backward from its first.
        let end = if back { start + 1 } else { start + f.out.len() };
        if self.open && slots.len() < end {
            slots.resize(end, None);
        }
        for (k, s) in f.out.into_iter().enumerate() {
            let i = if back {
                start.checked_sub(k)
            } else {
                Some(start + k)
            };
            if let Some(slot) = i.and_then(|i| slots.get_mut(i)) {
                *slot = Some(s);
            }
        }
    }

    /// The frames between two boxes where following on from the box before and back from the
    /// box after found places too far apart to be one object: [`Track::finish`] gives them as
    /// lost, and one of the two boxes is likely wrong. In increasing order.
    pub fn apart(&mut self) -> Vec<usize> {
        self.stop();
        let (Some(first), Some(last)) = (self.anchors.first(), self.anchors.last()) else {
            return Vec::new();
        };
        let rect = |slots: &[Option<Sample>], i: usize| slots.get(i).copied().flatten()?.rect;
        (first.0 + 1..last.0)
            .filter(|&i| self.anchor_at(i).is_none())
            .filter(|&i| match (rect(&self.fwd, i), rect(&self.bwd, i)) {
                (Some(a), Some(c)) => !agree(a, c),
                _ => false,
            })
            .collect()
    }

    /// The sample of every frame.
    pub fn finish(mut self) -> Vec<Sample> {
        self.stop();
        let n = self.fwd.len().max(self.bwd.len());
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            if let Some(rect) = self.anchor_at(i) {
                out.push(Sample {
                    state: State::Followed,
                    rect: Some(rect),
                    sure: 1.0,
                });
                continue;
            }
            let after = self.anchors.iter().rev().find(|a| a.0 < i).map(|a| a.0);
            let before = self.anchors.iter().find(|a| a.0 > i).map(|a| a.0);
            let f = self.fwd.get(i).copied().flatten().unwrap_or(Sample::LOST);
            let b = self.bwd.get(i).copied().flatten().unwrap_or(Sample::LOST);
            out.push(match (after, before) {
                (Some(a), Some(c)) => join(f, b, (c - i) as f64 / (c - a) as f64),
                (Some(_), None) => f,
                _ => b,
            });
        }
        out
    }
}

/// Whether the places the two directions found in one frame can be one object: centres within
/// a quarter of its size, sizes within a quarter.
fn agree(a: Rect, c: Rect) -> bool {
    let size = a.w.max(a.h).max(c.w).max(c.h);
    (a.x - c.x).abs() <= 0.25 * size
        && (a.y - c.y).abs() <= 0.25 * size
        && (a.w / c.w - 1.0).abs() <= 0.25
}

/// One frame between two boxes: the forward sample `f` (weight `wf`) and the backward one.
fn join(f: Sample, b: Sample, wf: f64) -> Sample {
    match (f.rect, b.rect) {
        (Some(a), Some(c)) => {
            if !agree(a, c) {
                return Sample::LOST;
            }
            let (wf, wb) = (wf as f32, 1.0 - wf as f32);
            Sample {
                state: State::Followed,
                rect: Some(Rect {
                    x: a.x * wf + c.x * wb,
                    y: a.y * wf + c.y * wb,
                    w: a.w * wf + c.w * wb,
                    h: a.h * wf + c.h * wb,
                }),
                sure: f.sure * wf + b.sure * wb,
            }
        }
        (Some(_), None) => f,
        (None, Some(_)) => b,
        (None, None) => {
            if f.state == State::Outside || b.state == State::Outside {
                Sample {
                    state: State::Outside,
                    rect: None,
                    sure: 0.0,
                }
            } else {
                Sample::LOST
            }
        }
    }
}
