//! Following an object (D67): what `follow()` was given, the place found in every frame as the
//! project keeps it, and those places as an effect on a clip reads them.
//!
//! A follow belongs to a source. Its boxes are at source times, each the centre and size of the
//! object as fractions of the source's picture as `watch` shows it (upright, the whole picture),
//! like `transform(pos=)`. Every frame read has its source time and either a place or none: lost
//! (covered, too small, past a cut) or outside the picture. Nothing is invented.
//!
//! The project keeps the places, packed ([`Places`]), so that a film renders the same later and
//! elsewhere: a new tracker or another FFmpeg changes nothing until `follow()` runs with another
//! definition.
//!
//! On a clip, frame k shows one source frame (D58's rule through the clip's pace,
//! [`Pace::before_middle`]) and reads that frame's place, in fractions of the project's frame
//! where the clip's picture lies ([`Geometry`]). Where that frame has no place, or lies beyond the
//! follow's range, the object is not seen, and the values hold the nearest place before it (after
//! it, at the start), so a crop that follows it stands still.

use crate::pace::Pace;
use crate::project::Project;
use crate::time::{FLICKS, Time};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::Arc;

/// Places are kept in steps of 1/16384 of the picture: a power of two, so each is exact as a
/// float, and 0.23 px at 3840 (measured: at most 0.12 px off, 3 to 6 bytes a frame packed).
pub const QUANTUM: f64 = 16384.0;
/// Most boxes one follow takes (the first and the corrections).
pub const MAX_BOXES: usize = 64;
/// The longest range one follow reads.
pub const MAX_LEN: Time = Time(600 * FLICKS);
/// The longest window of `smooth`.
pub const MAX_SMOOTH: Time = Time(10 * FLICKS);
/// How long the example a definition is watched with is lost (`FramePlaces::example`).
pub const EXAMPLE_LOST: Time = Time(FLICKS * 3 / 5);
/// Where the place looks less like the boxes given than this (the tracker's `sure`) for at
/// least [`CHECK_FOR`], the frames are worth a look: every wrong place measured was in such a
/// stretch, and so were right ones (D67). Never shown as a number.
pub const CHECK_BELOW: f32 = 0.6;
pub const CHECK_FOR: Time = Time(FLICKS / 5);
/// Most frames a packed follow holds: 10 minutes at 1000 frames a second, with room.
const MAX_FRAMES: usize = 1 << 20;
/// Farther from a source's start than any of its frames: 1000 hours. A follow's times lie within
/// it of 0, before or after, which keeps every sum and difference of them in range.
pub const MAX_TIME: Time = Time(1000 * 3600 * FLICKS);
/// Largest quantized value: 16 pictures from the corner, which no place reaches.
const MAX_STEP: i64 = 16 * QUANTUM as i64;

/// A half-open range of source time, `[from, to)`.
pub type Span = (Time, Time);

/// An object followed through a source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Follow {
    pub asset: String,
    /// The fingerprint of the asset's file when it was followed: the places belong to that file.
    pub fingerprint: String,
    /// The source range read, `[from, to)`: every frame shown in it.
    pub from: Time,
    pub to: Time,
    /// In order of time, at different frames.
    pub boxes: Vec<FollowBox>,
    /// The long side of the grey frames it was read at: 640 (smaller footage at its own size), or
    /// 1280 for a small box.
    pub size: u32,
    /// The version of the tracker that found the places.
    pub version: u32,
    /// Source times where the place looks less like the boxes given: worth a look (omitted when
    /// there are none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check: Vec<Span>,
    /// Source times between two boxes where following on from the one before and back from the
    /// one after found different places: lost there, as one of the two boxes is likely wrong
    /// (omitted when there are none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disagree: Vec<Span>,
    pub places: Places,
}

/// A box given to `follow()`: at a source time, the object's centre and size as fractions of the
/// picture.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FollowBox {
    pub at: Time,
    #[serde(rename = "box")]
    pub rect: [f64; 4],
}

/// What a frame read has: a place (centre x, y and size w, h, in [`QUANTUM`] steps of the
/// picture), or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Place([i32; 4]),
    /// Covered, changed beyond recognition, too small, or past a cut.
    Lost,
    /// Gone out of the picture.
    Outside,
}

impl Seen {
    /// A place in fractions of the picture, quantized.
    pub fn place(x: f64, y: f64, w: f64, h: f64) -> Seen {
        let lim = MAX_STEP as f64;
        let q = |v: f64| (v * QUANTUM).round().clamp(-lim, lim) as i32;
        Seen::Place([q(x), q(y), q(w).max(1), q(h).max(1)])
    }

    /// The place in fractions of the picture.
    pub fn rect(self) -> Option<[f64; 4]> {
        match self {
            Seen::Place(q) => Some(q.map(|v| f64::from(v) / QUANTUM)),
            _ => None,
        }
    }

    fn code(self) -> u8 {
        match self {
            Seen::Place(_) => 0,
            Seen::Lost => 1,
            Seen::Outside => 2,
        }
    }
}

/// Every frame read, in order: its source time and what it has. Shared, as projects are cloned
/// for every transaction. In a project file it is one base64 string ([`Places::pack`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places(Arc<PlacesData>);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlacesData {
    /// Increasing source times.
    pub times: Vec<Time>,
    pub seen: Vec<Seen>,
    /// The first frame read is the source's first: a clip frame before every frame read shows it.
    pub starts: bool,
    /// The time of the frame after the last one read, `None` when the source ends there.
    pub next: Option<Time>,
}

impl Places {
    /// Checked as [`Places::unpack`] checks a project's.
    pub fn new(data: PlacesData) -> Result<Places, String> {
        let PlacesData { times, seen, .. } = &data;
        if times.len() != seen.len() {
            return Err("times and places differ in number".into());
        }
        if times.len() > MAX_FRAMES {
            return Err(format!("more than {MAX_FRAMES} frames"));
        }
        if times.windows(2).any(|w| w[1] <= w[0]) {
            return Err("times that do not increase".into());
        }
        let out_of_range = |t: &Time| t.0.unsigned_abs() > MAX_TIME.0.unsigned_abs();
        let hours = MAX_TIME.0 / 3600 / FLICKS;
        if times.first().is_some_and(out_of_range) || times.last().is_some_and(out_of_range) {
            return Err(format!("a time more than {hours} hours from 0"));
        }
        if data.next.as_ref().is_some_and(out_of_range) {
            return Err(format!("a next frame more than {hours} hours from 0"));
        }
        match (times.last(), data.next) {
            (Some(last), Some(n)) if n <= *last => {
                return Err("a next frame before the last".into());
            }
            (None, Some(_)) => return Err("a next frame without frames".into()),
            _ => {}
        }
        Ok(Places(Arc::new(data)))
    }

    pub fn data(&self) -> &PlacesData {
        &self.0
    }

    pub fn times(&self) -> &[Time] {
        &self.0.times
    }

    pub fn seen(&self) -> &[Seen] {
        &self.0.seen
    }

    pub fn len(&self) -> usize {
        self.0.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.times.is_empty()
    }

    /// The packed form, before base64: a layout byte and a byte of flags (`starts`, `next`
    /// given); the number of frames; the times as the first one, a common unit and runs of equal
    /// steps in it, then the step to `next`; what the frames have as runs of one kind; then the
    /// places, a run's first whole and each next as differences from the one before. Integers
    /// are LEB128 varints, signed ones zigzag first.
    pub fn pack(&self) -> Vec<u8> {
        let d = &*self.0;
        let flags = u8::from(d.starts) | (u8::from(d.next.is_some()) << 1);
        let mut out = vec![1u8, flags];
        varint(d.times.len() as u64, &mut out);
        if let Some(first) = d.times.first() {
            varint(zigzag(first.0), &mut out);
        }
        let steps: Vec<i64> = d.times.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let unit = (steps.iter())
            .fold(0u64, |g, &s| crate::time::gcd(g, s as u64))
            .max(1);
        varint(unit, &mut out);
        let runs = runs_by(&steps, |a, b| a == b);
        varint(runs.len() as u64, &mut out);
        for (step, n) in runs {
            varint(step as u64 / unit, &mut out);
            varint(n as u64, &mut out);
        }
        if let (Some(next), Some(last)) = (d.next, d.times.last()) {
            varint((next.0 - last.0) as u64, &mut out);
        }
        let kinds = runs_by(&d.seen, |a, b| a.code() == b.code());
        varint(kinds.len() as u64, &mut out);
        for (s, n) in kinds {
            out.push(s.code());
            varint(n as u64, &mut out);
        }
        let mut prev: Option<[i32; 4]> = None;
        for s in &d.seen {
            match *s {
                Seen::Place(q) => {
                    for (k, v) in q.iter().enumerate() {
                        let base = prev.map_or(0, |p| p[k]);
                        varint(zigzag(i64::from(*v) - i64::from(base)), &mut out);
                    }
                    prev = Some(q);
                }
                _ => prev = None,
            }
        }
        out
    }

    /// The places of [`Places::pack`]'s bytes. Anything inconsistent is an error: a project file
    /// is not trusted.
    pub fn unpack(bytes: &[u8]) -> Result<Places, String> {
        let mut r = Reader { bytes, at: 0 };
        if r.byte()? != 1 {
            return Err("an unknown layout".into());
        }
        let flags = r.byte()?;
        if flags > 3 {
            return Err("unknown flags".into());
        }
        let n = r.count(MAX_FRAMES)?;
        let mut times: Vec<Time> = Vec::with_capacity(n);
        if n > 0 {
            times.push(Time(unzigzag(r.varint()?)));
        }
        let unit = i64::try_from(r.varint()?).ok().filter(|u| *u > 0);
        let Some(unit) = unit else {
            return Err("a unit of time out of range".into());
        };
        let runs = r.count(n)?;
        for _ in 0..runs {
            let step = i64::try_from(r.varint()?).ok();
            let step = step.and_then(|s| s.checked_mul(unit)).filter(|s| *s > 0);
            let count = r.count(n)?;
            let Some(step) = step else {
                return Err("a step of time out of range".into());
            };
            for _ in 0..count {
                let t = times.last().and_then(|t| t.0.checked_add(step));
                match t {
                    Some(t) if times.len() < n => times.push(Time(t)),
                    _ => return Err("more times than frames, or out of range".into()),
                }
            }
        }
        if times.len() != n {
            return Err("fewer times than frames".into());
        }
        let next = if flags & 2 != 0 {
            let step = i64::try_from(r.varint()?).ok().filter(|s| *s > 0);
            let next = (times.last().zip(step)).and_then(|(t, s)| t.0.checked_add(s));
            Some(Time(next.ok_or("a next frame out of range")?))
        } else {
            None
        };
        let kinds = r.count(n)?;
        let mut seen = Vec::with_capacity(n);
        for _ in 0..kinds {
            let code = r.byte()?;
            let count = r.count(n)?;
            if count == 0 || seen.len() + count > n {
                return Err("runs of another length than the frames".into());
            }
            let s = match code {
                0 => Seen::Place([0; 4]),
                1 => Seen::Lost,
                2 => Seen::Outside,
                _ => return Err(format!("an unknown kind {code}")),
            };
            seen.extend(std::iter::repeat_n(s, count));
        }
        if seen.len() != n {
            return Err("runs of another length than the frames".into());
        }
        let mut prev: Option<[i32; 4]> = None;
        for s in &mut seen {
            let Seen::Place(q) = s else {
                prev = None;
                continue;
            };
            for (k, v) in q.iter_mut().enumerate() {
                let d = unzigzag(r.varint()?);
                let value = i64::from(prev.map_or(0, |p| p[k])).checked_add(d);
                *v = match value {
                    Some(x) if (-MAX_STEP..=MAX_STEP).contains(&x) && (k < 2 || x > 0) => x as i32,
                    _ => return Err("a place out of range".into()),
                };
            }
            prev = Some(*q);
        }
        if r.at != bytes.len() {
            return Err("bytes after the places".into());
        }
        Places::new(PlacesData {
            times,
            seen,
            starts: flags & 1 != 0,
            next,
        })
    }
}

impl Serialize for Places {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64(&self.pack()))
    }
}

impl<'de> Deserialize<'de> for Places {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Places, D::Error> {
        let text = String::deserialize(d)?;
        let bytes =
            unbase64(&text).ok_or_else(|| serde::de::Error::custom("places: not base64"))?;
        Places::unpack(&bytes).map_err(|e| serde::de::Error::custom(format!("places: {e}")))
    }
}

fn runs_by<T: Copy>(values: &[T], same: impl Fn(&T, &T) -> bool) -> Vec<(T, usize)> {
    let mut out: Vec<(T, usize)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((last, n)) if same(last, v) => *n += 1,
            _ => out.push((*v, 1)),
        }
    }
    out
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        let b = *self.bytes.get(self.at).ok_or("cut short")?;
        self.at += 1;
        Ok(b)
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            let bits = u64::from(b & 0x7F);
            if shift == 63 && bits > 1 {
                return Err("a number out of range".into());
            }
            v |= bits << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("a number out of range".into())
    }

    /// A count of at most `most`.
    fn count(&mut self, most: usize) -> Result<usize, String> {
        let v = self.varint()?;
        usize::try_from(v)
            .ok()
            .filter(|n| *n <= most)
            .ok_or_else(|| format!("a count of {v}, more than {most}"))
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let at = |i: usize| u32::from(c.get(i).copied().unwrap_or(0));
        let n = (at(0) << 16) | (at(1) << 8) | at(2);
        for k in 0..4 {
            if k <= c.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * k) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The bytes of canonical standard base64 (what [`base64`] writes), or `None`.
pub fn unbase64(text: &str) -> Option<Vec<u8>> {
    let b = text.as_bytes();
    if b.len() % 4 != 0 {
        return None;
    }
    let value = |c: u8| ALPHABET.iter().position(|&a| a == c).map(|v| v as u32);
    let quads = b.len() / 4;
    let mut out = Vec::with_capacity(quads * 3);
    for (i, q) in b.chunks(4).enumerate() {
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && i + 1 != quads) {
            return None;
        }
        let mut n = 0u32;
        for &c in &q[..4 - pad] {
            n = (n << 6) | value(c)?;
        }
        n <<= 6 * pad as u32;
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    // Only the canonical text: the bits beyond the bytes are zero.
    (base64(&out) == text).then_some(out)
}

/// The frame a time typed by hand names among frames at `times`: the one shown at it, or the
/// next when that starts within half a millisecond after it (a time `watch` printed, rounded to
/// the millisecond, names its frame again).
pub fn named(times: &[Time], at: Time) -> Option<usize> {
    let t = at.0.saturating_add(FLICKS / 2000);
    times.partition_point(|x| x.0 <= t).checked_sub(1)
}

/// The stretches where the place looks less like the boxes given: `sure` under [`CHECK_BELOW`]
/// for at least [`CHECK_FOR`] (a frame without a place ends a stretch), in source time.
pub fn check_spans(times: &[Time], sure: &[Option<f32>], to: Time) -> Vec<Span> {
    let low = |i: usize| (sure.get(i).copied().flatten()).is_some_and(|s| s < CHECK_BELOW);
    (marked_spans(times, low, to).into_iter())
        .filter(|(a, b)| b.saturating_sub(*a) >= CHECK_FOR)
        .collect()
}

/// The runs of frames that are `marked`, in source time: a frame lasts until the next one, the
/// last until `to`.
pub fn marked_spans(times: &[Time], marked: impl Fn(usize) -> bool, to: Time) -> Vec<Span> {
    let end = |i: usize| times.get(i + 1).copied().unwrap_or(to).min(to);
    let mut out: Vec<Span> = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=times.len() {
        match (i < times.len() && marked(i), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((times[s], end(i - 1)));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Where a follow has places and where not, in source time within `[from, to)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Ranges {
    pub followed: Vec<Span>,
    pub lost: Vec<Span>,
    pub outside: Vec<Span>,
    pub check: Vec<Span>,
    /// Lost as the boxes on either side lead to different places.
    pub disagree: Vec<Span>,
}

/// What a clip frame shows of a follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameState {
    /// The object, at its place.
    Followed,
    Lost,
    Outside,
    /// A source frame the follow did not read.
    Beyond,
}

impl Project {
    /// The clips whose effects are given follow `name`, each with the first such effect.
    pub fn follow_users(&self, name: &str) -> Vec<(&str, &str)> {
        (self.clips.values())
            .filter_map(|c| {
                let u = (c.fx.iter()).find(|u| {
                    (u.args.values()).any(|v| v.follow().is_some_and(|f| f.name == name))
                })?;
                Some((c.id.as_str(), u.effect.as_str()))
            })
            .collect()
    }
}

/// What lint says of follows (D67). `BAD_FOLLOW` (error): an effect is given a follow that does
/// not exist, follows another source than the clip's, or was made from another file than the
/// asset's now (nothing is drawn with its places), or a follow's source is gone. Where clips
/// that read one show on the timeline: `FOLLOW_LOST` (warning) for the frames without a place
/// (lost, outside the picture, or beyond the follow's range; lost as two boxes lead to different
/// places, it names them), `FOLLOW_CHECK` (info) for those
/// where the place looks less like the boxes given; each with its timeline ranges and the
/// source time they show.
pub fn lint(p: &Project) -> Vec<crate::validate::Diagnostic> {
    use crate::validate::{Diagnostic, Severity};
    let mut out = Vec::new();
    for (name, f) in &p.follows {
        if !p.assets.contains_key(&f.asset) {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_FOLLOW",
                name.clone(),
                format!(
                    "follow '{name}' follows '{}', which is not in the project",
                    f.asset
                ),
            ));
        }
    }
    let fps = p.settings.fps;
    // Where each clip starts on the timeline, in frames: V1 (a sequence used twice, twice) and
    // the overlay tracks.
    let mut starts: std::collections::BTreeMap<String, Vec<i64>> = Default::default();
    for x in p.layout() {
        if let crate::project::PlacedKind::Clip { clip, .. } = x.kind {
            starts.entry(clip).or_default().push(x.start);
        }
    }
    for o in p.overlay_layout() {
        starts.entry(o.clip).or_default().push(o.start);
    }
    for c in p.clips.values() {
        if !(c.fx.iter()).any(|u| u.args.values().any(|v| v.follow().is_some())) {
            continue;
        }
        let asset = p.assets.get(&c.asset);
        let placed = crate::plan::effects_of(p, c);
        for (u, used) in c.fx.iter().zip(&placed) {
            for (param, v) in &used.args {
                let Some(arg) = v.follow() else {
                    continue;
                };
                let call = format!("{}({param}={})", u.effect, arg.name);
                let bad = |m: String| {
                    Diagnostic::new(
                        Severity::Error,
                        "BAD_FOLLOW",
                        c.id.clone(),
                        format!("{call}: {m}"),
                    )
                };
                let Some(f) = p.follows.get(&arg.name) else {
                    out.push(bad(format!("there is no follow '{}'", arg.name)));
                    continue;
                };
                match asset {
                    Some(a) if a.is_picture() || a.is_drawn() => {
                        out.push(bad(format!(
                            "'{}' has no source frames to follow (a {})",
                            a.id,
                            if a.is_drawn() { "drawing" } else { "picture" }
                        )));
                        continue;
                    }
                    Some(a) if f.asset != a.id => {
                        out.push(bad(format!(
                            "'{}' follows '{}', and the clip shows '{}'",
                            arg.name, f.asset, a.id
                        )));
                        continue;
                    }
                    Some(a) if f.fingerprint != a.fingerprint => {
                        out.push(bad(format!(
                            "the file of '{}' changed since '{}' was followed: its places belong to the file it was followed in, and nothing is drawn with them ({n} = follow({n}) follows it again)",
                            a.id,
                            arg.name,
                            n = arg.name
                        )));
                        continue;
                    }
                    _ => {}
                }
                let (Some(places), Some(at)) = (&arg.places, starts.get(&c.id)) else {
                    continue;
                };
                let pace = c.pace(fps);
                // Runs of clip frames of one kind: (kind and the stretch where the boxes
                // disagree, first, end).
                type Kind = (&'static str, Option<Span>);
                let mut lost: Vec<(Kind, i64, i64)> = Vec::new();
                let mut check: Vec<(i64, i64)> = Vec::new();
                for (k, place) in (0i64..).zip(&places.places) {
                    let kind = match place.state {
                        FrameState::Followed => None,
                        FrameState::Lost => Some(("lost", place.disagree)),
                        FrameState::Outside => Some(("outside the picture", None)),
                        FrameState::Beyond => Some(("beyond its range", None)),
                    };
                    match (kind, lost.last_mut()) {
                        (Some(kind), Some((last, _, end))) if *last == kind && *end == k => {
                            *end = k + 1
                        }
                        (Some(kind), _) => lost.push((kind, k, k + 1)),
                        (None, _) => {}
                    }
                    match (place.check, check.last_mut()) {
                        (true, Some((_, end))) if *end == k => *end = k + 1,
                        (true, _) => check.push((k, k + 1)),
                        (false, _) => {}
                    }
                }
                // Where frames `a..b` of the clip show on the timeline, and the source they show.
                let wherever = |(a, b): (i64, i64)| {
                    let times: Vec<String> = (at.iter())
                        .map(|s| {
                            let t = |k: i64| fps.frames_to_time(s + k).clock_short();
                            format!("{}-{}", t(a), t(b))
                        })
                        .collect();
                    let src = |k: i64| pace.picture_src(fps.frames_to_time(k));
                    format!(
                        "{} ({} {})",
                        times.join(" and "),
                        f.asset,
                        span_text((src(a), src(b)))
                    )
                };
                let first = |(a, b): (i64, i64)| {
                    (fps.frames_to_time(at[0] + a), fps.frames_to_time(at[0] + b))
                };
                if let Some((_, a, b)) = lost.first() {
                    let parts: Vec<String> = (lost.iter())
                        .map(|((kind, apart), a, b)| {
                            let why = apart.map(|d| format!(", where {}", f.disagree_text(d)));
                            format!(
                                "{kind} at {}{}",
                                wherever((*a, *b)),
                                why.unwrap_or_default()
                            )
                        })
                        .collect();
                    let (s, e) = first((*a, *b));
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "FOLLOW_LOST",
                            c.id.clone(),
                            format!("{call} has no place where it is {}", parts.join("; ")),
                        )
                        .at(s, e),
                    );
                }
                if let Some((a, b)) = check.first() {
                    let parts: Vec<String> = check.iter().map(|r| wherever(*r)).collect();
                    let (s, e) = first((*a, *b));
                    out.push(
                        Diagnostic::new(
                            Severity::Info,
                            "FOLLOW_CHECK",
                            c.id.clone(),
                            format!(
                                "{call}: at {} it looks less like the box given: check these frames (watch target=\"{}\")",
                                parts.join("; "),
                                arg.name
                            ),
                        )
                        .at(s, e),
                    );
                }
            }
        }
    }
    out
}

/// A stretch of source time as notes write it: `10-13.233s`.
pub fn span_text((a, b): Span) -> String {
    let a = a.short();
    format!("{}-{}", a.trim_end_matches('s'), b.short())
}

impl Follow {
    /// A definition not followed yet, without places: eval holds it until an effect uses it or
    /// the script ends, so that a box added before then is not followed twice. Never in a
    /// project eval gives.
    pub fn waiting(
        asset: &str,
        fingerprint: &str,
        (from, to): (Time, Time),
        boxes: Vec<FollowBox>,
    ) -> Follow {
        Follow {
            asset: asset.to_string(),
            fingerprint: fingerprint.to_string(),
            from,
            to,
            boxes,
            size: 0,
            version: 0,
            check: Vec::new(),
            disagree: Vec::new(),
            places: Places(Arc::new(PlacesData::default())),
        }
    }

    /// What is wrong with a follow read from a project file, if anything: a range, boxes or
    /// stretches to check that following never gives (a project file is not trusted). A stretch
    /// to check may start before `from`, with the frame shown there.
    pub fn problem(&self) -> Option<String> {
        let (from, to) = (self.from, self.to);
        if from < Time::ZERO || to <= from || to > MAX_TIME || to.saturating_sub(from) > MAX_LEN {
            return Some(format!(
                "a range {} that no follow reads",
                span_text((from, to))
            ));
        }
        if self.boxes.is_empty() || self.boxes.len() > MAX_BOXES {
            return Some(format!("{} boxes, not 1 to {MAX_BOXES}", self.boxes.len()));
        }
        if (self.boxes.iter()).any(|b| b.at < from || b.at >= to)
            || (self.boxes.windows(2)).any(|w| w[1].at <= w[0].at)
        {
            return Some("boxes outside its range or out of order".into());
        }
        let bad = |v: &[Span], least: Time| {
            (v.iter()).any(|(a, b)| *a < least || b <= a || *b > to)
                || (v.windows(2)).any(|w| w[1].0 < w[0].1)
        };
        // The first frame, where a stretch to check can start, may lie before `from`, even 0.
        if bad(&self.check, Time(-MAX_TIME.0)) {
            return Some("stretches to check outside its range or out of order".into());
        }
        if bad(&self.disagree, from) {
            return Some("stretches where boxes disagree outside its range or out of order".into());
        }
        None
    }

    /// What to say of stretch `s` where the boxes on either side lead to different places:
    /// "the boxes at 1s and 7.9s lead to different places: check both boxes".
    pub fn disagree_text(&self, (a, _): Span) -> String {
        // The last box before the stretch and the next one.
        let k = self.boxes.partition_point(|x| x.at < a);
        let at = |i: Option<usize>| i.and_then(|i| self.boxes.get(i)).map(|x| x.at.short());
        match (at(k.checked_sub(1)), at(Some(k))) {
            (Some(x), Some(y)) => {
                format!("the boxes at {x} and {y} lead to different places: check both boxes")
            }
            _ => "the boxes on either side lead to different places: check both boxes".into(),
        }
    }

    /// What eval says of follow `name`: its source and range, frames and size, and where the
    /// object is followed, lost and outside the picture; then the stretches to check, if any.
    pub fn notes(&self, name: &str) -> Vec<String> {
        let r = self.ranges();
        let list = |v: &[Span]| {
            let texts: Vec<String> = v.iter().map(|s| span_text(*s)).collect();
            texts.join(", ")
        };
        // A lost stretch where the boxes disagree says so.
        let lost: Vec<String> = (r.lost.iter())
            .map(|l| {
                let why = (r.disagree.iter()).find(|d| d.0 < l.1 && l.0 < d.1);
                match why {
                    Some(d) => format!("{} ({})", span_text(*l), self.disagree_text(*d)),
                    None => span_text(*l),
                }
            })
            .collect();
        let parts: Vec<String> = [
            ("followed", list(&r.followed)),
            ("lost", lost.join(", ")),
            ("outside the picture", list(&r.outside)),
        ]
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(what, v)| format!("{what} {v}"))
        .collect();
        let mut out = vec![format!(
            "follow {name}: {} {}, {} frames at {} px: {}.",
            self.asset,
            span_text((self.from, self.to)),
            self.places.len(),
            self.size,
            parts.join("; ")
        )];
        if !r.check.is_empty() {
            out.push(format!(
                "At {} it looks less like the {} given: check these frames (watch target=\"{name}\").",
                list(&r.check),
                if self.boxes.len() == 1 { "box" } else { "boxes" }
            ));
        }
        out
    }

    /// The stretches of each kind, in source time.
    pub fn ranges(&self) -> Ranges {
        let (times, seen) = (self.places.times(), self.places.seen());
        let mut r = Ranges {
            check: self.check.clone(),
            disagree: self.disagree.clone(),
            ..Ranges::default()
        };
        for (s, a, b) in runs_of(seen) {
            let end = times.get(b + 1).copied().unwrap_or(self.to);
            let span = (times[a].max(self.from), end.min(self.to));
            if span.1 <= span.0 {
                continue;
            }
            match s {
                Seen::Place(_) => r.followed.push(span),
                Seen::Lost => r.lost.push(span),
                Seen::Outside => r.outside.push(span),
            }
        }
        r
    }

    /// Each frame's place, or where it has none the nearest before it (after it, at the start);
    /// with `smooth`, each the mean of the places seen within half of it, nearer ones weighing
    /// more (a triangle). `None` when no frame has a place.
    fn held(&self, smooth: Option<Time>) -> Option<Vec<[f64; 4]>> {
        let seen = self.places.seen();
        let first = seen.iter().find_map(|s| s.rect())?;
        let mut last = first;
        let held: Vec<[f64; 4]> = (seen.iter())
            .map(|s| {
                if let Some(r) = s.rect() {
                    last = r;
                }
                last
            })
            .collect();
        let Some(d) = smooth.filter(|d| d.0 > 0) else {
            return Some(held);
        };
        let means = triangle(self.places.times(), seen, (d.0 / 2).max(1));
        Some(
            (means.into_iter().zip(held))
                .map(|(m, h)| m.unwrap_or(h))
                .collect(),
        )
    }

    /// What the first `frames` frames of a clip whose time map is `pace` read, each the place
    /// of the source frame it shows; `geometry` says where the clip's picture lies.
    pub fn on_clip(
        &self,
        pace: &Pace,
        frames: i64,
        geometry: &Geometry,
        smooth: Option<Time>,
    ) -> Vec<FramePlace> {
        let n = usize::try_from(frames).unwrap_or(0);
        let Some(held) = self.held(smooth) else {
            return vec![FramePlace::NONE; n];
        };
        let d = self.places.data();
        let (times, seen) = (&d.times, &d.seen);
        let in_check = |t: Time| self.check.iter().any(|(a, b)| *a <= t && t < *b);
        let disagree = |t: Time| (self.disagree.iter()).find(|(a, b)| *a <= t && t < *b);
        (0..n as i64)
            .map(|k| {
                let m = pace.motion_frame(k);
                let shown = times.partition_point(|&t| pace.before_middle(t, m));
                let j = match shown.checked_sub(1) {
                    // Every frame read lies later: the source's first frame is shown.
                    None if d.starts => Some(0),
                    None => None,
                    // The frame after the range lies before the middle too: it is shown.
                    Some(_) if d.next.is_some_and(|t| pace.before_middle(t, m)) => None,
                    Some(j) => Some(j),
                };
                let (rect, state, check, apart) = match j {
                    None if shown == 0 => (held[0], FrameState::Beyond, false, None),
                    None => (held[held.len() - 1], FrameState::Beyond, false, None),
                    Some(j) => (
                        held[j],
                        match seen[j] {
                            Seen::Place(_) => FrameState::Followed,
                            Seen::Lost => FrameState::Lost,
                            Seen::Outside => FrameState::Outside,
                        },
                        in_check(times[j]),
                        disagree(times[j]).copied(),
                    ),
                };
                let [x, y, w, h] = geometry.place(rect);
                FramePlace {
                    x,
                    y,
                    w,
                    h,
                    state,
                    check,
                    disagree: apart,
                }
            })
            .collect()
    }
}

/// Runs of one kind of frame: (kind, first index, last index).
fn runs_of(seen: &[Seen]) -> Vec<(Seen, usize, usize)> {
    let mut out: Vec<(Seen, usize, usize)> = Vec::new();
    for (i, s) in seen.iter().enumerate() {
        match out.last_mut() {
            Some((k, _, b)) if k.code() == s.code() => *b = i,
            _ => out.push((*s, i, i)),
        }
    }
    out
}

/// Each frame's mean of the places seen less than `half` from it, each weighing `half` less its
/// distance (a triangle); `None` where none is. Whole numbers summed over a window that slides
/// with the frame: the work grows with the frames alone, whatever the window, and the means are
/// the same everywhere. In i128, 2^20 frames of places under 2^18 steps at times under 2^52
/// flicks fit many times over.
fn triangle(times: &[Time], seen: &[Seen], half: i64) -> Vec<Option<[f64; 4]>> {
    // Frame `i`'s time from the first frame's, and what it adds to the sums: 1, its time, its
    // place, and its place times its time, where it has a place.
    let t0 = times.first().map_or(0, |t| i128::from(t.0));
    let at = |i: usize| i128::from(times[i].0) - t0;
    let terms = |i: usize| {
        let mut v = [0i128; 10];
        if let Seen::Place(q) = seen[i] {
            let t = at(i);
            (v[0], v[1]) = (1, t);
            for (k, &x) in q.iter().enumerate() {
                (v[2 + k], v[6 + k]) = (i128::from(x), i128::from(x) * t);
            }
        }
        v
    };
    let add = |s: &mut [i128; 10], v: &[i128; 10]| s.iter_mut().zip(v).for_each(|(a, b)| *a += b);
    let sub = |s: &mut [i128; 10], v: &[i128; 10]| s.iter_mut().zip(v).for_each(|(a, b)| *a -= b);
    let half = i128::from(half);
    // The sums over the window, frames `lo..hi`, and over its part up to the frame, `lo..=j`.
    let (mut window, mut left) = ([0i128; 10], [0i128; 10]);
    let (mut lo, mut hi) = (0, 0);
    let mut out = Vec::with_capacity(times.len());
    for j in 0..times.len() {
        let t = at(j);
        while hi < times.len() && at(hi) - t < half {
            add(&mut window, &terms(hi));
            hi += 1;
        }
        while t - at(lo) >= half {
            let v = terms(lo);
            sub(&mut window, &v);
            sub(&mut left, &v);
            lo += 1;
        }
        add(&mut left, &terms(j));
        let mut right = window;
        sub(&mut right, &left);
        // A frame at u weighs half - (t - u) up to the frame, half - (u - t) after it.
        let (a, b) = (half - t, half + t);
        let weight = a * left[0] + left[1] + b * right[0] - right[1];
        out.push((weight > 0).then(|| {
            std::array::from_fn(|k| {
                let sum = a * left[2 + k] + left[6 + k] + b * right[2 + k] - right[6 + k];
                // The whole steps exactly, then the fraction: one place everywhere is itself.
                let (whole, part) = (sum.div_euclid(weight), sum.rem_euclid(weight));
                (whole as f64 + part as f64 / weight as f64) / QUANTUM
            })
        }));
    }
    out
}

/// A place as an effect reads it: centre and size as fractions of the project's frame. Where
/// the object is not seen there, the values hold a place from another frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePlace {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub state: FrameState,
    /// The frame lies where the place looks less like the boxes given.
    pub check: bool,
    /// The stretch where the boxes on either side lead to different places that the frame
    /// lies in.
    pub disagree: Option<Span>,
}

impl FramePlace {
    /// No place anywhere: the middle, of no size, never seen.
    pub const NONE: FramePlace = FramePlace {
        x: 0.5,
        y: 0.5,
        w: 0.0,
        h: 0.0,
        state: FrameState::Lost,
        check: false,
        disagree: None,
    };

    pub fn seen(&self) -> bool {
        self.state == FrameState::Followed
    }
}

/// The places an effect on a clip reads, on the effect's clock: entry 0 is effect frame `first`
/// (a split part's effects run on the clock of the whole clip).
#[derive(Debug, Clone, PartialEq)]
pub struct FramePlaces {
    pub first: i64,
    pub places: Vec<FramePlace>,
}

impl FramePlaces {
    /// The place at effect frame `frame`; frames past either end take the nearest.
    pub fn at(&self, frame: i64) -> FramePlace {
        let Some(last) = self.places.len().checked_sub(1) else {
            return FramePlace::NONE;
        };
        let i = frame.saturating_sub(self.first).clamp(0, last as i64) as usize;
        self.places[i]
    }

    /// What `watch target="effect:name"` gives a follow parameter over `frames` frames of `fps`
    /// in a `frame` of pixels: a square a sixth of the frame's height crossing the middle from
    /// left to right, lost for `EXAMPLE_LOST` in the middle, where it holds its last place.
    pub fn example(fps: crate::time::Rate, frames: i64, frame: (u32, u32)) -> FramePlaces {
        let h = 1.0 / 6.0;
        let w = h * f64::from(frame.1.max(1)) / f64::from(frame.0.max(1));
        let len = fps.frames_to_time(frames).as_secs_f64().max(1e-9);
        let half = EXAMPLE_LOST.as_secs_f64() / 2.0;
        let lost = (len / 2.0 - half, len / 2.0 + half);
        let x = |t: f64| 0.2 + 0.6 * t / len;
        let places = (0..frames.max(1))
            .map(|k| {
                let t = fps.frames_to_time(k).as_secs_f64();
                let gone = (lost.0..lost.1).contains(&t);
                FramePlace {
                    x: x(if gone { lost.0 } else { t }),
                    y: 0.5,
                    w,
                    h,
                    state: if gone {
                        FrameState::Lost
                    } else {
                        FrameState::Followed
                    },
                    check: false,
                    disagree: None,
                }
            })
            .collect();
        FramePlaces { first: 0, places }
    }

    /// A stable hash of what an effect reads, for the keys of painted pictures.
    pub fn key(&self) -> u64 {
        let mut text = format!("{};", self.first);
        for p in &self.places {
            let bits = [p.x, p.y, p.w, p.h].map(f64::to_bits);
            text.push_str(&format!(
                "{:x},{:x},{:x},{:x},{};",
                bits[0],
                bits[1],
                bits[2],
                bits[3],
                u8::from(p.seen())
            ));
        }
        crate::project::fnv1a64(text.as_bytes())
    }
}

/// Where a clip's own picture lies in the project's frame, as its effects receive it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    frame: (f64, f64),
    /// The picture's rect in pixels of the frame: x, y, w, h.
    rect: [f64; 4],
    /// The part of the source shown, in fractions of it: left, top, width, height.
    crop: [f64; 4],
}

impl Geometry {
    /// A source of display size `source` in a frame of `frame` pixels, as the painter puts the
    /// clip's picture: `placed` (an overlay) or with a crop as `Transform::rect` places it, cut by
    /// `crop` (fractions from left, top, right, bottom) and fitted with even sizes; otherwise as
    /// V1 fits footage (`plan::fitted`).
    pub fn new(frame: (u32, u32), source: (u32, u32), crop: [f64; 4], placed: bool) -> Geometry {
        let f = (f64::from(frame.0.max(1)), f64::from(frame.1.max(1)));
        let rect = (crate::project::Transform {
            crop,
            ..Default::default()
        })
        .rect(source, frame);
        if let Some(r) = rect.filter(|_| placed || crop != [0.0; 4]) {
            let (sw, sh) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
            let (cx, cy, cw, ch) = r.crop;
            return Geometry {
                frame: f,
                rect: [r.x as f64, r.y as f64, f64::from(r.w), f64::from(r.h)],
                crop: [
                    f64::from(cx) / sw,
                    f64::from(cy) / sh,
                    f64::from(cw) / sw,
                    f64::from(ch) / sh,
                ],
            };
        }
        let (x, y, w, h) = crate::plan::fitted(source, frame);
        Geometry {
            frame: f,
            rect: [f64::from(x), f64::from(y), f64::from(w), f64::from(h)],
            crop: [0.0, 0.0, 1.0, 1.0],
        }
    }

    /// A place in fractions of the source's picture, as fractions of the frame.
    pub fn place(&self, [x, y, w, h]: [f64; 4]) -> [f64; 4] {
        let [l, t, cw, ch] = self.crop;
        let [rx, ry, rw, rh] = self.rect;
        let (fw, fh) = self.frame;
        [
            (rx + (x - l) / cw * rw) / fw,
            (ry + (y - t) / ch * rh) / fh,
            w / cw * rw / fw,
            h / ch * rh / fh,
        ]
    }
}

#[cfg(test)]
mod tests;
