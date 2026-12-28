//! Time inside a clip: where its source plays on the timeline (`Pace`).
//!
//! A clip plays its source at a constant speed (`Speed`, an exact ratio), or along speed keys, and
//! may hold frames (`Freeze`). Key and freeze times are source times, like `trim`'s: the agent finds
//! the moment in the footage, and a ramp stays on it when the clip is trimmed, rolled or slipped.
//!
//! **Keys.** Between two keys (s0, v0) and (s1, v1) the picture moves with constant acceleration:
//! the stretch lasts `2·(s1 − s0) / (v0 + v1)` of timeline and `v² = v0² + 2·a·(s − s0)`. Timeline to
//! source is a quadratic with rational coefficients, source to timeline its inverse (a square root).
//! Before the first key the first key's speed holds, after the last the last's. Key speeds are whole
//! thousandths (`KEY_STEPS`). Positions on the timeline are counted in thousandths of a flick from the
//! first key: each stretch's length rounded to one of them, a position inside a stretch the exact
//! curve between its rounded ends, rounded once. Everything is integer arithmetic (products of up to
//! 256 bits), so the map is the same on every machine; it is monotone, and source → timeline → source
//! lands within half a timeline flick's worth of source of where it started.
//!
//! **Freezes.** A freeze at source time `at` holds the frame that the clip without freezes shows at
//! the timeline frame nearest to `at`, for `dur` more frames (whole frames), then the clip goes on
//! with the next frame: nothing is skipped or shown twice besides the hold. At or past the last frame
//! it holds the last one shown (a freeze without `at` always does). A freeze whose `at` lies outside
//! the clip's source range does nothing (a later trim outward finds it again). The sound is silent
//! from the frozen frame until the picture moves on.
//!
//! A clip without keys and freezes takes the arithmetic of a constant `Speed` exactly as before.

use crate::time::{FLICKS, Rate, Speed, Time, div_round};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Key speeds are whole thousandths (`0.25` is 250).
pub const KEY_STEPS: i128 = 1000;
/// Timeline positions along keys are kept in thousandths of a flick.
const FINE: i128 = 1000;
/// Most speed keys and freezes on one clip (each becomes a step of the render's expressions).
pub const MAX_SPEED_KEYS: usize = 64;
pub const MAX_FREEZES: usize = 64;
/// The longest stretch between two speed keys: keeps every product within 256 bits.
pub const MAX_KEY_GAP: Time = Time(24 * 3600 * FLICKS);

/// A speed key: at source time `at` the clip plays at `speed`; between keys the speed changes with
/// constant acceleration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedKey {
    pub at: Time,
    pub speed: Speed,
}

impl SpeedKey {
    /// The speed in thousandths, when it is a positive whole number of them.
    pub fn steps(&self) -> Option<i128> {
        let (n, d) = (self.speed.num as i128, self.speed.den as i128);
        (n > 0 && d > 0 && KEY_STEPS % d == 0).then(|| n * (KEY_STEPS / d))
    }
}

/// A held frame: the frame shown at source time `at` (`None`: the clip's last frame) stays for
/// `dur` more of timeline (whole frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Freeze {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Time>,
    pub dur: Time,
}

/// A hold resolved to frames: motion frame `frame` (a frame of the clip without holds) is shown
/// `extra` more times right after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hold {
    pub frame: i64,
    pub extra: i64,
}

/// The time map of one clip: its motion (speed or keys) from `src_in`, and its holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pace {
    pub src_in: Time,
    pub src_out: Time,
    pub fps: Rate,
    motion: Motion,
    /// The keys the motion follows (empty at a constant speed).
    keys: Vec<SpeedKey>,
    /// Frames of the clip without holds.
    motion_frames: i64,
    /// Sorted by frame, one per frame (freezes of one frame add up).
    holds: Vec<Hold>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Motion {
    Speed(Speed),
    /// `origin`: the fine timeline position of `src_in` along the ramp.
    Ramp {
        ramp: Ramp,
        origin: i128,
    },
}

impl Pace {
    /// The map of a clip playing `[src_in, src_out)` at `speed`, or along `keys` when there are
    /// any, with `freezes`. Keys that cannot be used (validation reports them) count as none.
    pub fn new(
        speed: Speed,
        keys: &[SpeedKey],
        freezes: &[Freeze],
        (src_in, src_out): (Time, Time),
        fps: Rate,
    ) -> Pace {
        let (motion, keys) = match Ramp::new(keys) {
            Some(ramp) => (
                Motion::Ramp {
                    origin: ramp.phi(src_in.0 as i128),
                    ramp,
                },
                keys.to_vec(),
            ),
            None => (Motion::Speed(speed), Vec::new()),
        };
        let mut pace = Pace {
            src_in,
            src_out,
            fps,
            motion,
            keys,
            motion_frames: 0,
            holds: Vec::new(),
        };
        pace.motion_frames = pace.frames_to(src_out);
        let last = pace.motion_frames - 1;
        let mut holds: Vec<Hold> = Vec::new();
        for f in freezes.iter().filter(|_| last >= 0) {
            let frame = match f.at {
                None => last,
                Some(at) if at < src_in || at > src_out => continue,
                Some(at) => pace.frames_to(at).clamp(0, last),
            };
            let extra = fps.time_to_frames_round(f.dur).max(0);
            match holds.iter_mut().find(|h| h.frame == frame) {
                Some(h) => h.extra = h.extra.saturating_add(extra),
                None => holds.push(Hold { frame, extra }),
            }
        }
        holds.sort_by_key(|h| h.frame);
        pace.holds = holds;
        pace
    }

    /// True for a constant speed without holds: the arithmetic of `Speed` alone.
    pub fn is_plain(&self) -> bool {
        matches!(self.motion, Motion::Speed(_)) && self.holds.is_empty()
    }

    /// True when the speed changes along keys.
    pub fn is_ramp(&self) -> bool {
        matches!(self.motion, Motion::Ramp { .. })
    }

    /// The constant speed, when the clip has no keys.
    pub fn speed(&self) -> Option<Speed> {
        match self.motion {
            Motion::Speed(s) => Some(s),
            Motion::Ramp { .. } => None,
        }
    }

    /// Frames of the clip: those of its motion and of its holds.
    pub fn frames(&self) -> i64 {
        (self.holds.iter()).fold(self.motion_frames, |n, h| n.saturating_add(h.extra))
    }

    /// Frames of the clip without its holds.
    pub fn motion_frames(&self) -> i64 {
        self.motion_frames
    }

    pub fn holds(&self) -> &[Hold] {
        &self.holds
    }

    /// A ramp's keys for a renderer, from the clip's in point and first frame: each key's source
    /// time and timeline time in seconds, and its speed. `None` at a constant speed. Between two
    /// keys (k0, t0, v0) and (k1, t1, v1) the timeline time of source time x is
    /// `t0 + 2σ / (v0 + sqrt(v0² + c·σ))` with σ = x − k0 and c = (v1² − v0²) / (k1 − k0); before
    /// the first key and after the last, their speed holds.
    pub fn ramp_points(&self) -> Option<Vec<(f64, f64, f64)>> {
        let Motion::Ramp { ramp, origin } = &self.motion else {
            return None;
        };
        let secs = FLICKS as f64;
        let points = (ramp.keys.iter().zip(&ramp.at)).map(|(&(s, p), &y)| {
            (
                (s - self.src_in.0 as i128) as f64 / secs,
                (y - origin) as f64 / (FINE as f64 * secs),
                p as f64 / KEY_STEPS as f64,
            )
        });
        Some(points.collect())
    }

    /// The speed keys the motion follows (none at a constant speed).
    pub fn keys(&self) -> &[SpeedKey] {
        &self.keys
    }

    /// What decides the frames a clip shows besides its in point, speed and rate: its keys and
    /// holds (for cache keys).
    pub fn key(&self) -> Value {
        let holds: Vec<[i64; 2]> = self.holds.iter().map(|h| [h.frame, h.extra]).collect();
        json!({ "keys": self.keys, "holds": holds })
    }

    /// The motion frame nearest to source time `s`: `round(T(s) · fps)`, ties to even, from the
    /// exact position (not one rounded to a flick first).
    fn frames_to(&self, s: Time) -> i64 {
        let (num, den) = (self.fps.num as i128, self.fps.den as i128);
        match &self.motion {
            Motion::Speed(sp) => div_round(
                (s.0 as i128 - self.src_in.0 as i128) * sp.den as i128 * num,
                FLICKS as i128 * den * sp.num.max(1) as i128,
            ) as i64,
            Motion::Ramp { ramp, origin } => div_round(
                (ramp.phi(s.0 as i128) - origin) * num,
                FINE * FLICKS as i128 * den,
            ) as i64,
        }
    }

    /// Clip-local timeline time of source time `s` along the motion (holds not counted), nearest
    /// flick; negative before the in point.
    pub fn motion_timeline(&self, s: Time) -> Time {
        match &self.motion {
            Motion::Speed(sp) => sp.timeline(s.saturating_sub(self.src_in)),
            Motion::Ramp { ramp, origin } => {
                clamp_time(div_round(ramp.phi(s.0 as i128) - origin, FINE))
            }
        }
    }

    /// Source time at clip-local timeline time `t` along the motion (holds not counted), nearest
    /// flick; before the in point for negative `t`.
    pub fn motion_src(&self, t: Time) -> Time {
        self.shift_src(self.src_in, t)
    }

    /// The source time that plays `d` of timeline after source time `s` (before it for negative
    /// `d`), along the motion. Trims, rolls and slips move a clip's edges this way. At a constant
    /// speed it is `s + speed · d`, as it always was.
    pub fn shift_src(&self, s: Time, d: Time) -> Time {
        match &self.motion {
            Motion::Speed(sp) => s.saturating_add(sp.src(d)),
            Motion::Ramp { ramp, .. } => {
                let y = ramp.phi(s.0 as i128) + FINE * d.0 as i128;
                clamp_time(ramp.src(y))
            }
        }
    }

    /// The source length that plays during a timeline length `d` from source time `s`.
    pub fn src_len_from(&self, s: Time, d: Time) -> Time {
        self.shift_src(s, d).saturating_sub(s)
    }

    /// The motion frame clip frame `k` shows (a held frame inside a hold).
    pub fn motion_frame(&self, k: i64) -> i64 {
        let mut off = 0i64;
        for h in &self.holds {
            let a = h.frame + off;
            if k < a {
                break;
            }
            if k <= a + h.extra {
                return h.frame;
            }
            off += h.extra;
        }
        k - off
    }

    /// True when source time `s` lies before the middle of motion frame `m`, along the motion
    /// from the in point: a frame at `s` is shown at motion frame `m` or before. The renderer's
    /// `fps` rounds each frame's time to the nearest frame, the middle to the later one (D58).
    pub fn before_middle(&self, s: Time, m: i64) -> bool {
        let (num, den) = (self.fps.num as i128, self.fps.den as i128);
        let odd = 2 * m as i128 + 1;
        match &self.motion {
            Motion::Speed(sp) => {
                2 * (s.0 as i128 - self.src_in.0 as i128) * sp.den as i128 * num
                    < odd * sp.num.max(1) as i128 * den * FLICKS as i128
            }
            Motion::Ramp { ramp, origin } => {
                2 * (ramp.phi(s.0 as i128) - origin) * num < odd * FINE * FLICKS as i128 * den
            }
        }
    }

    /// The source frame clip frame `k` shows, of frames at the increasing source `times`: the
    /// last that lies before the middle of `k`'s motion frame (D58's rule; a held frame through
    /// its hold). `None` when none does: the renderer then shows the first frame it reads.
    pub fn shown(&self, times: &[Time], k: i64) -> Option<usize> {
        let m = self.motion_frame(k);
        times
            .partition_point(|&t| self.before_middle(t, m))
            .checked_sub(1)
    }

    /// The clip frames `[a, b)` that repeat a held frame: each hold's extra frames.
    pub fn held_frames(&self) -> Vec<(i64, i64)> {
        let mut off = 0i64;
        let mut out = Vec::new();
        for h in &self.holds {
            let a = h.frame + off + 1;
            if h.extra > 0 {
                out.push((a, a + h.extra));
            }
            off += h.extra;
        }
        out
    }

    /// The motion time of clip-local time `t`, the picture's map made continuous for formats
    /// that interpolate: standing still at a held frame's time while its extra frames last,
    /// moving on with the frame after it then.
    fn motion_time(&self, t: Time) -> Time {
        let f = |k: i64| self.fps.frames_to_time(k);
        let mut off = 0i64;
        for h in &self.holds {
            let a = f(h.frame + off);
            if t <= a {
                break;
            }
            if t <= f(h.frame + off + h.extra) {
                return f(h.frame);
            }
            off += h.extra;
        }
        t.saturating_sub(f(off))
    }

    /// Points of the picture's map over clip frames `[from, to)` for formats that interpolate
    /// linearly between points (FCPXML's `timeMap`): the timeline time from frame `from` and the
    /// source time there, at both ends, at each speed key, between two keys at as many points as
    /// keep the lines within a millisecond of source of the curve (a stretch of timeline length T
    /// between speeds v0 and v1 in n pieces is off by at most |v1 − v0|·T / 8n²; at most a point
    /// a frame), and at both ends of each hold, where the source stands still. At the start of
    /// every frame the map gives the source time of the frame shown.
    pub fn map_points(&self, from: i64, to: i64) -> Vec<(Time, Time)> {
        let f = |k: i64| self.fps.frames_to_time(k);
        let (t0, t1) = (f(from), f(to));
        let mut ts = vec![t0, t1];
        // Motion time → timeline time: plus the holds whose frozen frame starts before it.
        let at = |u: Time| {
            let extra: i64 = (self.holds.iter())
                .filter(|h| f(h.frame) < u)
                .map(|h| h.extra)
                .sum();
            u.saturating_add(f(extra))
        };
        let keys: Vec<Time> = (self.keys.iter())
            .map(|k| self.motion_timeline(k.at))
            .collect();
        for (i, &u) in keys.iter().enumerate() {
            ts.push(at(u));
            if let Some(&v) = keys.get(i + 1) {
                let dv = (self.keys[i + 1].speed.as_f64() - self.keys[i].speed.as_f64()).abs();
                let len = v.saturating_sub(u).as_secs_f64();
                let most = self.fps.time_to_frames_round(v.saturating_sub(u)).max(1);
                let n = ((dv * len / 0.008).sqrt().ceil() as i64).clamp(1, most);
                for j in 1..n {
                    ts.push(at(Time(u.0 + (v.0 - u.0) * j / n)));
                }
            }
        }
        let mut off = 0i64;
        for h in &self.holds {
            ts.push(f(h.frame + off));
            ts.push(f(h.frame + off + h.extra));
            off += h.extra;
        }
        ts.retain(|t| *t >= t0 && *t <= t1);
        ts.sort();
        ts.dedup();
        (ts.into_iter())
            .map(|t| (t.saturating_sub(t0), self.motion_src(self.motion_time(t))))
            .collect()
    }

    /// True when clip frame `k` repeats a held frame (one of a hold's extra frames).
    pub fn held(&self, k: i64) -> bool {
        let mut off = 0i64;
        for h in &self.holds {
            let a = h.frame + off;
            if k <= a {
                return false;
            }
            if k <= a + h.extra {
                return true;
            }
            off += h.extra;
        }
        false
    }

    /// The source position of clip frame `k`'s picture: that of its motion frame. The frame shown
    /// is the source frame the renderer picks for it (`setpts` and `fps`, nearest timestamp).
    pub fn frame_src(&self, k: i64) -> Time {
        self.motion_src(self.fps.frames_to_time(self.motion_frame(k)))
    }

    /// The source position of the picture at clip-local time `t`: along the motion, minus the
    /// holds before it; inside a hold (frozen frame included), the frozen frame's.
    pub fn picture_src(&self, t: Time) -> Time {
        let mut off = 0i64;
        for h in &self.holds {
            let a = h.frame + off;
            if self.before_frame(t, a) {
                break;
            }
            if self.before_frame(t, a + h.extra + 1) {
                return self.motion_src(self.fps.frames_to_time(h.frame));
            }
            off += h.extra;
        }
        self.motion_src(t.saturating_sub(self.fps.frames_to_time(off)))
    }

    /// True when clip-local time `t` lies before the start of clip frame `k`.
    fn before_frame(&self, t: Time, k: i64) -> bool {
        (t.0 as i128) * (self.fps.num as i128)
            < (k as i128) * (FLICKS as i128) * (self.fps.den as i128)
    }

    /// The source time heard at clip-local time `t`: along the motion, minus the holds before it;
    /// inside a hold (frozen frame included), where the sound goes on after it. Monotone.
    pub fn src(&self, t: Time) -> Time {
        let mut off = 0i64;
        for h in &self.holds {
            let a = h.frame + off;
            if self.before_frame(t, a) {
                break;
            }
            if self.before_frame(t, a + h.extra + 1) {
                return self.motion_src(self.fps.frames_to_time(h.frame + 1));
            }
            off += h.extra;
        }
        self.motion_src(t.saturating_sub(self.fps.frames_to_time(off)))
    }

    /// Clip-local timeline time of source time `s`: along the motion, plus the holds whose frozen
    /// frame ends before it. Monotone; a source time under a frozen frame lands in its hold.
    pub fn timeline(&self, s: Time) -> Time {
        let u = self.motion_timeline(s);
        let mut off = 0i64;
        for h in &self.holds {
            if self.before_frame(u, h.frame + 1) {
                break;
            }
            off += h.extra;
        }
        u.saturating_add(self.fps.frames_to_time(off))
    }

    /// Where the sound of source time `s` is heard on the clip's timeline: `timeline(s)`, except
    /// under a frozen frame, whose sound is never heard; there the start of a word or sound moves to
    /// where the sound resumes (`end` false), its end to where it stopped (`end` true).
    pub fn heard(&self, s: Time, end: bool) -> Time {
        let u = self.motion_timeline(s);
        let mut off = 0i64;
        for h in &self.holds {
            if self.before_frame(u, h.frame) {
                break;
            }
            if self.before_frame(u, h.frame + 1) {
                let a = h.frame + off;
                return self
                    .fps
                    .frames_to_time(if end { a } else { a + h.extra + 1 });
            }
            off += h.extra;
        }
        u.saturating_add(self.fps.frames_to_time(off))
    }

    /// Where the sound of source `[s0, s1)` is heard on the clip's timeline: one span, or several
    /// when freezes silence parts of it (none when it lies under a frozen frame).
    pub fn heard_spans(&self, s0: Time, s1: Time) -> Vec<(Time, Time)> {
        if self.holds.is_empty() {
            return vec![(self.motion_timeline(s0), self.motion_timeline(s1))];
        }
        let (mut a, b) = (self.heard(s0, false), self.heard(s1, true));
        let mut out = Vec::new();
        for (x, y) in self.silences() {
            if x >= b {
                break;
            }
            if y > a {
                if x > a {
                    out.push((a, x));
                }
                a = y;
            }
        }
        if b > a {
            out.push((a, b));
        }
        out
    }

    /// Clip-local spans where the sound is silent: each hold with its frozen frame.
    pub fn silences(&self) -> Vec<(Time, Time)> {
        let mut off = 0i64;
        let mut out = Vec::with_capacity(self.holds.len());
        for h in &self.holds {
            let a = h.frame + off;
            let f = |k: i64| self.fps.frames_to_time(k);
            out.push((f(a), f(a + h.extra + 1)));
            off += h.extra;
        }
        out
    }

    /// Where the clip is cut after `n` of its frames (`0 < n < frames()`): the first part's out
    /// point, the second's in point, and the freezes of each. Both parts play the motion the whole
    /// clip plays there, so the frames of the parts are the frames of the whole. A cut inside a hold
    /// gives each part its share: the first keeps the freeze with what it shows of the hold, the
    /// second starts on the frozen frame (one source frame of the parts overlaps) with a freeze at its
    /// in point for the rest; there `dur` may be 0, a frozen frame that is silent.
    pub fn split(&self, n: i64, freezes: &[Freeze]) -> Option<Split> {
        if n <= 0 || n >= self.frames() {
            return None;
        }
        let fps = self.fps;
        let mut off = 0i64;
        // The hold the cut falls into, and the motion frame of the second part's first frame.
        let mut inside = None;
        for h in &self.holds {
            let a = h.frame + off;
            if n <= a {
                break;
            }
            if n <= a + h.extra {
                inside = Some((*h, n - a - 1, a + h.extra - n));
                break;
            }
            off += h.extra;
        }
        // The motion frame each freeze holds (`None`: it does nothing here).
        let held = |f: &Freeze| -> Option<i64> {
            let last = self.motion_frames - 1;
            match f.at {
                None => Some(last),
                Some(at) if at < self.src_in || at > self.src_out => None,
                Some(at) => Some(self.frames_to(at).clamp(0, last)),
            }
        };
        let mut out = Split {
            a_out: self.src_out,
            b_in: self.src_in,
            a: Vec::new(),
            b: Vec::new(),
        };
        let at_frame = |k: i64| self.motion_src(fps.frames_to_time(k));
        match inside {
            None => {
                let m = n - off;
                let mid = at_frame(m);
                (out.a_out, out.b_in) = (mid, mid);
                for f in freezes {
                    match held(f) {
                        Some(k) if k < m => out.a.push(*f),
                        // A freeze on the second part's first frame may sit a little before its in
                        // point: it moves onto it.
                        Some(_) => out.b.push(Freeze {
                            at: f.at.map(|t| t.max(mid)),
                            dur: f.dur,
                        }),
                        None if f.at.is_some_and(|t| t < mid) => out.a.push(*f),
                        None => out.b.push(*f),
                    }
                }
            }
            Some((h, first, second)) => {
                // The first part ends on the frozen frame, the second starts on it.
                out.a_out = if h.frame + 1 >= self.motion_frames {
                    self.src_out
                } else {
                    at_frame(h.frame + 1)
                };
                out.b_in = at_frame(h.frame);
                let dur = |k: i64| fps.frames_to_time(k);
                let mut given = false;
                let mut end = false;
                for f in freezes {
                    match held(f) {
                        Some(k) if k < h.frame => out.a.push(*f),
                        Some(k) if k > h.frame => out.b.push(*f),
                        Some(_) => {
                            end |= f.at.is_none();
                            if !given {
                                out.a.push(Freeze {
                                    at: f.at,
                                    dur: dur(first),
                                });
                                given = true;
                            }
                        }
                        None if f.at.is_some_and(|t| t < out.b_in) => out.a.push(*f),
                        None => out.b.push(*f),
                    }
                }
                out.b.insert(
                    0,
                    Freeze {
                        at: if end { None } else { Some(out.b_in) },
                        dur: dur(second),
                    },
                );
            }
        }
        Some(out)
    }
}

/// The two parts of a split clip (`Pace::split`).
#[derive(Debug, Clone, PartialEq)]
pub struct Split {
    pub a_out: Time,
    pub b_in: Time,
    pub a: Vec<Freeze>,
    pub b: Vec<Freeze>,
}

fn clamp_time(v: i128) -> Time {
    Time(v.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

/// Speed keys resolved for arithmetic: source times, speeds in thousandths and the fine timeline
/// position of each key, counted from the first.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ramp {
    keys: Vec<(i128, i128)>,
    at: Vec<i128>,
}

impl Ramp {
    /// `None` without keys, or for keys that are not increasing, not in thousandths within
    /// 0.001..1000, or too far apart (validation reports them).
    fn new(keys: &[SpeedKey]) -> Option<Ramp> {
        let mut ks = Vec::with_capacity(keys.len());
        for k in keys {
            let p = k.steps().filter(|p| *p <= 1_000_000)?;
            ks.push((k.at.0 as i128, p));
        }
        if ks.is_empty()
            || ks
                .windows(2)
                .any(|w| w[1].0 <= w[0].0 || w[1].0 - w[0].0 > MAX_KEY_GAP.0 as i128)
        {
            return None;
        }
        let mut at = vec![0i128];
        let mut y = 0i128;
        for w in ks.windows(2) {
            let ((s0, p0), (s1, p1)) = (w[0], w[1]);
            y += div_round(2 * FINE * KEY_STEPS * (s1 - s0), p0 + p1);
            at.push(y);
        }
        Some(Ramp { keys: ks, at })
    }

    /// The constants of stretch `i`: σ(y) = (A·y + B·y²) / D for a fine timeline offset y.
    fn stretch(&self, i: usize) -> (u128, i128, u128, i128) {
        let ((s0, p0), (s1, p1)) = (self.keys[i], self.keys[i + 1]);
        let delta = s1 - s0;
        let a = 4 * delta * KEY_STEPS * FINE * p0;
        let b = p1 * p1 - p0 * p0;
        let d = 4 * delta * KEY_STEPS * KEY_STEPS * FINE * FINE;
        (a as u128, b, d as u128, delta)
    }

    /// The fine timeline position of source time `s` (flicks).
    fn phi(&self, s: i128) -> i128 {
        let (s0, p0) = self.keys[0];
        if s <= s0 {
            return div_round((s - s0) * FINE * KEY_STEPS, p0);
        }
        let last = self.keys.len() - 1;
        let (sl, pl) = self.keys[last];
        if s >= sl {
            return self.at[last] + div_round((s - sl) * FINE * KEY_STEPS, pl);
        }
        let i = self.keys.partition_point(|k| k.0 <= s) - 1;
        self.at[i] + self.stretch_inverse(i, s - self.keys[i].0)
    }

    /// The source time (flicks) at fine timeline position `y`.
    fn src(&self, y: i128) -> i128 {
        let (s0, p0) = self.keys[0];
        if y <= 0 {
            return s0 + div_round(y * p0, FINE * KEY_STEPS);
        }
        let last = self.keys.len() - 1;
        let (sl, pl) = self.keys[last];
        if y >= self.at[last] {
            return sl + div_round((y - self.at[last]) * pl, FINE * KEY_STEPS);
        }
        let i = self.at.partition_point(|a| *a <= y) - 1;
        let (a, b, d, delta) = self.stretch(i);
        let n = quadratic(a, b, (y - self.at[i]) as u128, 1);
        self.keys[i].0 + (div_wide_round(n, d) as i128).min(delta)
    }

    /// The nearest fine offset into stretch `i` where it reaches `sigma` flicks of source past its
    /// first key: the smallest m with σ(m + ½) > sigma.
    fn stretch_inverse(&self, i: usize, sigma: i128) -> i128 {
        let (a, b, d, _) = self.stretch(i);
        let target = mul_wide(4 * d, sigma.max(0) as u128);
        let (mut lo, mut hi) = (0i128, self.at[i + 1] - self.at[i]);
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            // 4·(A·h/2 + B·h²/4) at h = 2m + 1, against 4·D·sigma.
            if quadratic(a, b, (2 * m + 1) as u128, 2) > target {
                hi = m;
            } else {
                lo = m + 1;
            }
        }
        lo
    }
}

/// `k·A·y + B·y²` as 256 bits, for `y` within a stretch (where it is not negative).
fn quadratic(a: u128, b: i128, y: u128, k: u128) -> (u128, u128) {
    let ay = mul_wide(a * k, y);
    let by = mul_wide(b.unsigned_abs(), y * y);
    if b >= 0 {
        add_wide(ay, by)
    } else if by > ay {
        (0, 0)
    } else {
        sub_wide(ay, by)
    }
}

const LOW: u128 = u64::MAX as u128;

/// `a · b` as 256 bits (high, low).
fn mul_wide(a: u128, b: u128) -> (u128, u128) {
    let (a1, a0) = (a >> 64, a & LOW);
    let (b1, b0) = (b >> 64, b & LOW);
    let (p00, p01, p10, p11) = (a0 * b0, a0 * b1, a1 * b0, a1 * b1);
    let mid = (p00 >> 64) + (p01 & LOW) + (p10 & LOW);
    let low = (p00 & LOW) | (mid << 64);
    let high = p11 + (p01 >> 64) + (p10 >> 64) + (mid >> 64);
    (high, low)
}

fn add_wide(a: (u128, u128), b: (u128, u128)) -> (u128, u128) {
    let (low, carry) = a.1.overflowing_add(b.1);
    (a.0 + b.0 + carry as u128, low)
}

/// `a − b` for `a ≥ b`.
fn sub_wide(a: (u128, u128), b: (u128, u128)) -> (u128, u128) {
    let (low, borrow) = a.1.overflowing_sub(b.1);
    (a.0 - b.0 - borrow as u128, low)
}

/// `n / d` rounded to nearest, ties to even, for a quotient that fits 128 bits (`n.0 < d`).
fn div_wide_round((high, low): (u128, u128), d: u128) -> u128 {
    let mut r = high;
    let mut q = 0u128;
    for i in (0..128).rev() {
        let top = r >> 127;
        r = (r << 1) | ((low >> i) & 1);
        q <<= 1;
        if top == 1 || r >= d {
            r = r.wrapping_sub(d);
            q |= 1;
        }
    }
    let rest = d - r;
    if r > rest || (r == rest && q & 1 == 1) {
        q + 1
    } else {
        q
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Time {
        Time::parse_secs(text).unwrap()
    }

    fn key(at: &str, v: &str) -> SpeedKey {
        SpeedKey {
            at: s(at),
            speed: Speed::from_decimal(s(v)).unwrap(),
        }
    }

    fn fps(n: u32, d: u32) -> Rate {
        Rate::new(n, d).unwrap()
    }

    #[test]
    fn wide_arithmetic_is_exact() {
        let m = u128::MAX;
        assert_eq!(mul_wide(m, m), (m - 1, 1));
        assert_eq!(mul_wide(1 << 64, 1 << 64), (1, 0));
        assert_eq!(mul_wide(3, 5), (0, 15));
        let x = mul_wide(0x1234_5678_9abc_def0_1234_5678, 0xfedc_ba98_7654_3210_0f0f);
        assert_eq!(
            div_wide_round(x, 0xfedc_ba98_7654_3210_0f0f),
            0x1234_5678_9abc_def0_1234_5678
        );
        assert_eq!(div_wide_round((0, 7), 2), 4);
        assert_eq!(div_wide_round((0, 5), 2), 2);
        assert_eq!(div_wide_round((0, 6), 4), 2);
        assert_eq!(div_wide_round((1, 0), 3), (1u128 << 127) / 3 * 2 + 1);
        assert_eq!(sub_wide(add_wide((1, m), (0, 1)), (0, 1)), (1, m));
    }

    #[test]
    fn constant_speed_takes_the_old_arithmetic() {
        // Without keys and freezes every value is what `Speed` and `Clip::frames` gave.
        for (num, den) in [(1, 1), (2, 1), (1, 2), (3, 2), (5, 4), (1, 3), (333, 1000)] {
            let sp = Speed::new(num, den).unwrap();
            for r in [fps(30, 1), fps(30000, 1001), fps(25, 1), fps(24000, 1001)] {
                let (a, b) = (s("1.234"), s("7.891"));
                let p = Pace::new(sp, &[], &[], (a, b), r);
                assert!(p.is_plain());
                let old = div_round(
                    (b.0 - a.0) as i128 * den as i128 * r.num as i128,
                    FLICKS as i128 * r.den as i128 * num as i128,
                ) as i64;
                assert_eq!(p.frames(), old);
                for t in [0i64, 1, 1000, 123_456_789, -5_000_000] {
                    assert_eq!(p.motion_src(Time(t)), a.saturating_add(sp.src(Time(t))));
                    assert_eq!(p.src(Time(t)), a.saturating_add(sp.src(Time(t))));
                    let x = Time(a.0 + t);
                    assert_eq!(p.timeline(x), sp.timeline(Time(t)));
                }
            }
        }
    }

    #[test]
    fn a_ramp_lasts_twice_its_source_over_the_sum_of_its_speeds() {
        // 1x to 0.25x over 0.2 s of source: 2 · 0.2 / 1.25 = 0.32 s of timeline.
        let keys = [key("30.8", "1"), key("31", "0.25")];
        let p = Pace::new(Speed::ONE, &keys, &[], (s("30.8"), s("31")), fps(30, 1));
        assert_eq!(p.motion_timeline(s("31")), s("0.32"));
        assert_eq!(p.motion_src(s("0.32")), s("31"));
        assert_eq!(p.frames(), 10); // 0.32 s at 30 fps = 9.6 frames
        // Halfway in source the speed is sqrt((1 + 0.0625) / 2): v² is linear in source.
        let v2 = (1.0 + 0.0625) / 2.0;
        let t_half = 2.0 * 0.1 / (1.0 + f64::sqrt(v2));
        let got = p.motion_timeline(s("30.9")).as_secs_f64();
        assert!((got - t_half).abs() < 1e-9, "{got} {t_half}");
        // And the quadratic the other way: s(t) = v0 t + a t² / 2 with a = (v1 − v0) / T.
        let t = 0.2;
        let a = (0.25 - 1.0) / 0.32;
        let want = 30.8 + t + a * t * t / 2.0;
        let got = p.motion_src(s("0.2")).as_secs_f64();
        assert!((got - want).abs() < 1e-9, "{got} {want}");
        // Before the first key its speed holds, after the last the last's.
        let q = Pace::new(Speed::ONE, &keys, &[], (s("30"), s("32")), fps(30, 1));
        assert_eq!(q.motion_timeline(s("30.8")), s("0.8"));
        assert_eq!(
            q.motion_timeline(s("32")),
            Time(s("0.8").0 + s("0.32").0 + s("4").0)
        );
    }

    #[test]
    fn the_map_is_monotone_and_its_directions_agree() {
        let keys = [
            key("1", "1"),
            key("1.5", "0.1"),
            key("2", "10"),
            key("2.001", "0.123"),
            key("4", "2.5"),
            key("9", "0.4"),
        ];
        for (a, b) in [("0", "12"), ("1.3", "8.5"), ("2.0005", "2.5")] {
            let p = Pace::new(Speed::ONE, &keys, &[], (s(a), s(b)), fps(30000, 1001));
            assert_eq!(p.motion_src(Time::ZERO), s(a));
            assert_eq!(p.motion_timeline(s(a)), Time::ZERO);
            let end = p.motion_timeline(s(b));
            let (mut last_s, mut last_t) = (Time(i64::MIN), Time(i64::MIN));
            let n = 20_011;
            for i in -50..=n + 50 {
                let t = Time((end.0 as i128 * i as i128 / n as i128) as i64);
                let x = p.motion_src(t);
                assert!(x >= last_s, "src not monotone at {t:?}");
                last_s = x;
                // Timeline → source → timeline: within a flick, and a little more where the
                // speed is low (a flick of source is up to 10 of timeline there).
                let back = p.motion_timeline(x);
                assert!((back.0 - t.0).abs() <= 6, "{t:?} -> {x:?} -> {back:?}");
                let src = Time(s(a).0 + ((s(b).0 - s(a).0) as i128 * i as i128 / n as i128) as i64);
                let y = p.motion_timeline(src);
                assert!(y >= last_t, "timeline not monotone at {src:?}");
                last_t = y;
                // Source → timeline → source: within half a flick of timeline in source (10x: 5).
                let again = p.motion_src(y);
                assert!(
                    (again.0 - src.0).abs() <= 6,
                    "{src:?} -> {y:?} -> {again:?}"
                );
            }
        }
        // Every flick around a key and inside a fast stretch.
        let p = Pace::new(Speed::ONE, &keys, &[], (s("0"), s("12")), fps(25, 1));
        let k = s("2").0;
        let mut last = Time(i64::MIN);
        for x in k - 3000..k + 3000 {
            let y = p.motion_timeline(Time(x));
            assert!(y >= last);
            last = y;
            assert!((p.motion_src(y).0 - x).abs() <= 6);
        }
    }

    #[test]
    fn equal_keys_are_a_constant_speed() {
        for v in ["0.5", "1", "1.5", "2.25"] {
            let sp = Speed::from_decimal(s(v)).unwrap();
            let keys = [key("3", v), key("5", v)];
            let ramp = Pace::new(Speed::ONE, &keys, &[], (s("2"), s("9")), fps(30, 1));
            let flat = Pace::new(sp, &[], &[], (s("2"), s("9")), fps(30, 1));
            assert_eq!(ramp.frames(), flat.frames(), "{v}");
            for i in 0..ramp.frames() {
                let t = fps(30, 1).frames_to_time(i);
                assert!(
                    (ramp.motion_src(t).0 - flat.motion_src(t).0).abs() <= 1,
                    "{v} {i}"
                );
            }
        }
    }

    #[test]
    fn extreme_values_do_not_overflow() {
        let keys = [
            SpeedKey {
                at: Time::ZERO,
                speed: Speed::new(1, 10).unwrap(),
            },
            SpeedKey {
                at: MAX_KEY_GAP,
                speed: Speed::new(10, 1).unwrap(),
            },
        ];
        let p = Pace::new(
            Speed::ONE,
            &keys,
            &[],
            (Time::ZERO, MAX_KEY_GAP),
            fps(60, 1),
        );
        let end = p.motion_timeline(MAX_KEY_GAP);
        // 2 · 24 h / 10.1 of timeline.
        let want = 2.0 * 24.0 * 3600.0 / 10.1;
        assert!((end.as_secs_f64() - want).abs() < 1e-6);
        // At 10x half a flick of timeline is 5 flicks of source.
        assert!((p.motion_src(end).0 - MAX_KEY_GAP.0).abs() <= 5);
        let mid = p.motion_src(Time(end.0 / 2));
        assert!(mid > Time::ZERO && mid < MAX_KEY_GAP);
        // Too far apart, not increasing, or not in thousandths: no ramp.
        let far = [
            keys[0],
            SpeedKey {
                at: Time(MAX_KEY_GAP.0 + 1),
                ..keys[1]
            },
        ];
        assert!(Ramp::new(&far).is_none());
        assert!(Ramp::new(&[keys[1], keys[0]]).is_none());
        let odd = SpeedKey {
            at: Time::ZERO,
            speed: Speed::new(1, 3).unwrap(),
        };
        assert!(Ramp::new(&[odd]).is_none());
        // Far outside the keys the speed of the nearest key holds without overflow.
        let q = Pace::new(
            Speed::ONE,
            &keys,
            &[],
            (Time(i64::MIN / 4), Time(i64::MAX / 4)),
            fps(60, 1),
        );
        assert!(q.frames() > 0);
        assert!(q.motion_src(Time(i64::MAX / 8)) > q.src_in);
    }

    #[test]
    fn freezes_hold_whole_frames() {
        let r = fps(25, 1);
        // 4 s of source, a hold of 1.5 s at 12.2 s: 100 + 38 frames (1.5 s = 37.5 → 38).
        let fz = [Freeze {
            at: Some(s("12.2")),
            dur: s("1.5"),
        }];
        let p = Pace::new(Speed::ONE, &[], &fz, (s("10"), s("14")), r);
        assert_eq!((p.motion_frames(), p.frames()), (100, 138));
        assert_eq!(
            p.holds(),
            &[Hold {
                frame: 55,
                extra: 38
            }]
        );
        // Frames 55..=93 show motion frame 55, then 56 follows.
        let shown: Vec<i64> = [0, 54, 55, 56, 93, 94, 137]
            .iter()
            .map(|&k| p.motion_frame(k))
            .collect();
        assert_eq!(shown, [0, 54, 55, 55, 55, 56, 99]);
        let held: Vec<bool> = [54, 55, 56, 93, 94].iter().map(|&k| p.held(k)).collect();
        assert_eq!(held, [false, false, true, true, false]);
        // The sound is silent from the frozen frame to the end of the hold.
        assert_eq!(
            p.silences(),
            vec![(r.frames_to_time(55), r.frames_to_time(94))]
        );
        // Source → timeline: before the frozen frame unchanged, after it later by the hold.
        assert_eq!(p.timeline(s("11")), s("1"));
        let after = s("3").saturating_add(r.frames_to_time(38));
        assert_eq!(p.timeline(s("13")), after);
        assert_eq!(p.src(after), s("13"));
        // Inside the hold the source is where the sound goes on.
        assert_eq!(p.src(r.frames_to_time(70)), s("12.24"));
        // Sound across the frozen frame is heard in two spans around the silence; sound under it,
        // never (ducking and speech go by these).
        let f = |k: i64| r.frames_to_time(k);
        assert_eq!(
            p.heard_spans(s("12"), s("13")),
            vec![(s("2"), f(55)), (f(94), after)]
        );
        assert!(p.heard_spans(s("12.2"), s("12.23")).is_empty());
        // Without at=, or at or past the end: the last frame.
        for at in [None, Some(s("14")), Some(s("13.99"))] {
            let q = Pace::new(
                Speed::ONE,
                &[],
                &[Freeze { at, dur: s("2") }],
                (s("10"), s("14")),
                r,
            );
            assert_eq!(
                q.holds(),
                &[Hold {
                    frame: 99,
                    extra: 50
                }]
            );
        }
        // Outside the source range: nothing.
        let q = Pace::new(
            Speed::ONE,
            &[],
            &[Freeze {
                at: Some(s("9.9")),
                dur: s("2"),
            }],
            (s("10"), s("14")),
            r,
        );
        assert!(q.holds().is_empty() && q.frames() == 100 && q.is_plain());
        // Two on one frame add up; at 2x the frame of a source time halves.
        let two = [
            Freeze {
                at: Some(s("12")),
                dur: s("0.2"),
            },
            Freeze {
                at: Some(s("12.01")),
                dur: s("0.2"),
            },
        ];
        let q = Pace::new(Speed::new(2, 1).unwrap(), &[], &two, (s("10"), s("14")), r);
        assert_eq!(
            q.holds(),
            &[Hold {
                frame: 25,
                extra: 10
            }]
        );
        assert_eq!(q.frames(), 60);
    }

    #[test]
    fn map_points_follow_the_picture_for_interchange() {
        let r = fps(30, 1);
        let keys = [key("1", "1"), key("2", "0.25")];
        let fz = [Freeze {
            at: Some(s("2.5")),
            dur: s("0.5"),
        }];
        let p = Pace::new(Speed::ONE, &keys, &fz, (s("0"), s("3")), r);
        let pts = p.map_points(0, p.frames());
        // Starts at the in point, ends at the out point, never goes back, stands still once.
        assert_eq!(pts[0], (Time::ZERO, s("0")));
        let last = pts[pts.len() - 1];
        assert_eq!(last.0, r.frames_to_time(p.frames()));
        assert!((last.1.as_secs_f64() - 3.0).abs() < 0.01, "{last:?}");
        assert!(pts.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1));
        let flat: Vec<_> = pts.windows(2).filter(|w| w[0].1 == w[1].1).collect();
        assert_eq!(flat.len(), 1);
        assert_eq!(
            flat[0][1].0.saturating_sub(flat[0][0].0),
            r.frames_to_time(15)
        );
        assert_eq!(
            p.held_frames(),
            vec![(p.holds()[0].frame + 1, p.holds()[0].frame + 16)]
        );
        // Between the points, linear interpolation stays within a millisecond of the frames shown,
        // also along a ramp of 40 s.
        let long = Pace::new(
            Speed::ONE,
            &[key("1", "1"), key("41", "0.25")],
            &fz,
            (s("0"), s("60")),
            r,
        );
        for (p, most) in [(p, 20), (long, 100)] {
            let pts = p.map_points(0, p.frames());
            assert!(pts.len() < most, "{} points", pts.len());
            for k in 0..p.frames() {
                let t = r.frames_to_time(k);
                let i = pts.iter().rposition(|q| q.0 <= t).unwrap();
                let (a, b) = (pts[i], pts[(i + 1).min(pts.len() - 1)]);
                let v = if b.0 == a.0 {
                    a.1.as_secs_f64()
                } else {
                    let x = (t.0 - a.0.0) as f64 / (b.0.0 - a.0.0) as f64;
                    a.1.as_secs_f64() + x * (b.1.as_secs_f64() - a.1.as_secs_f64())
                };
                let want = p.frame_src(k).as_secs_f64();
                assert!((v - want).abs() < 0.001, "frame {k}: {v} vs {want}");
            }
        }
    }

    #[test]
    fn a_freeze_inside_a_ramp_holds_the_frame_of_the_ramp() {
        let r = fps(30, 1);
        let keys = [key("1", "1"), key("2", "0.25")];
        let fz = [Freeze {
            at: Some(s("1.5")),
            dur: s("0.5"),
        }];
        let p = Pace::new(Speed::ONE, &keys, &fz, (s("0"), s("3")), r);
        let plain = Pace::new(Speed::ONE, &keys, &[], (s("0"), s("3")), r);
        let k0 = plain.frames_to(s("1.5"));
        assert_eq!(
            p.holds(),
            &[Hold {
                frame: k0,
                extra: 15
            }]
        );
        assert_eq!(p.frames(), plain.frames() + 15);
        for k in 0..p.frames() {
            let m = p.motion_frame(k);
            let want = if k <= k0 {
                k
            } else if k <= k0 + 15 {
                k0
            } else {
                k - 15
            };
            assert_eq!(m, want);
            assert_eq!(p.frame_src(k), plain.frame_src(m));
        }
    }

    fn joined(spans: &[(Time, Time)]) -> Vec<(Time, Time)> {
        let mut v: Vec<(Time, Time)> = Vec::new();
        for &(x, y) in spans {
            match v.last_mut() {
                Some(l) if l.1 == x => l.1 = y,
                _ => v.push((x, y)),
            }
        }
        v
    }

    /// Splitting at every frame gives parts whose frames are the whole's.
    #[test]
    fn split_parts_show_the_frames_of_the_whole() {
        let r = fps(30, 1);
        let keys = [key("10.5", "1"), key("11", "0.25"), key("12", "2")];
        let freezes = [
            Freeze {
                at: Some(s("10.2")),
                dur: s("0.1"),
            },
            Freeze {
                at: Some(s("11.4")),
                dur: s("0.2"),
            },
            Freeze {
                at: None,
                dur: s("0.1"),
            },
            Freeze {
                at: Some(s("9")),
                dur: s("1"),
            },
        ];
        for (keys, fz) in [
            (&keys[..], &freezes[..]),
            (&[][..], &freezes[..]),
            (&keys[..], &[][..]),
        ] {
            let whole = Pace::new(Speed::ONE, keys, fz, (s("10"), s("13")), r);
            let shown = |p: &Pace| (0..p.frames()).map(|k| p.frame_src(k)).collect::<Vec<_>>();
            let all = shown(&whole);
            for n in 1..whole.frames() {
                let sp = whole.split(n, fz).unwrap();
                let a = Pace::new(Speed::ONE, keys, &sp.a, (s("10"), sp.a_out), r);
                let b = Pace::new(Speed::ONE, keys, &sp.b, (sp.b_in, s("13")), r);
                assert_eq!((a.frames(), b.frames()), (n, whole.frames() - n), "cut {n}");
                let mut parts = shown(&a);
                parts.extend(shown(&b));
                for (k, (x, y)) in parts.iter().zip(&all).enumerate() {
                    // The same source frame: the second part's in point is rounded to a flick, which
                    // moves its positions by at most half a flick times the ratio of the speeds.
                    assert!((x.0 - y.0).abs() <= 5, "cut {n}, frame {k}: {x:?} {y:?}");
                }
                // The sound too: silent where the whole is silent.
                let mut quiet = a.silences();
                let base = r.frames_to_time(n);
                quiet.extend(
                    b.silences()
                        .iter()
                        .map(|(x, y)| (x.saturating_add(base), y.saturating_add(base))),
                );
                assert_eq!(joined(&quiet), joined(&whole.silences()), "cut {n}");
            }
        }
        assert!(
            Pace::new(Speed::ONE, &[], &[], (s("1"), s("2")), r)
                .split(0, &[])
                .is_none()
        );
    }
}
