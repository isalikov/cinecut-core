//! Following an object through a source (D67): the tracker over the frames of a range, read
//! forward once and backward in blocks, and what it finds as the project keeps it.
//!
//! The forward read gives every frame of the range with its exact time, and the cuts, found
//! from the range's own frames as shot detection finds them (`video::CutFinder`), so that the
//! result does not depend on what the cache holds. The tracker gets a frame once that frame's
//! cut is known for good (some 15 frames and 0.4 s later), and the boxes once the frames they
//! name are known (the frame shown at each box's time). The backward pass goes from the last box
//! to the start of the range: the forward read holds the last `BLOCK_BYTES` of those frames, and
//! the earlier ones are read again in blocks of that size from the end; it fails when they are
//! not the frames read first.

use crate::cache::Cache;
use cinecut_media::follow::{self as read, Source};
use cinecut_media::{Backend, CancelToken, MediaError};
use cinecut_model::follow::{self, Follow, FollowBox, Places, PlacesData, Seen, Span};
use cinecut_model::project::{Asset, Project};
use cinecut_model::time::{FLICKS, Time};
use cinecut_perception::track::{BoxError, Rect, State, TRACK_VERSION, Track, TrackError};
use cinecut_perception::video::{CutFinder, VideoParams, shrink};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

/// Follow `name` as replies carry it for an application to draw: its source and range, and the
/// stretches of each kind in source seconds; not its places.
pub fn data(name: &str, f: &Follow) -> Value {
    let r = f.ranges();
    let spans = |v: &[Span]| -> Vec<Value> {
        (v.iter())
            .map(|(a, b)| json!([a.as_secs_f64(), b.as_secs_f64()]))
            .collect()
    };
    json!({
        "name": name,
        "asset": f.asset,
        "from": f.from.as_secs_f64(),
        "to": f.to.as_secs_f64(),
        "followed": spans(&r.followed),
        "lost": spans(&r.lost),
        "outside": spans(&r.outside),
        "check": spans(&r.check),
        "disagree": spans(&r.disagree),
    })
}

/// What `inspect q=effects` says of follow `name`: the notes of eval, then whether its source
/// changed since, and the clips it is given to.
pub fn lines(p: &Project, name: &str, f: &Follow) -> Vec<String> {
    let mut out = f.notes(name);
    match p.assets.get(&f.asset) {
        None => out.push(format!("its source '{}' is gone", f.asset)),
        Some(a) if a.fingerprint != f.fingerprint => out.push(format!(
            "the file of '{}' changed since it was followed: nothing is drawn by it until it is \
             followed again ({name} = follow({name}))",
            f.asset
        )),
        Some(_) => {}
    }
    let users: Vec<String> = (p.follow_users(name).iter())
        .map(|(clip, effect)| format!("{clip} ({effect})"))
        .collect();
    out.push(if users.is_empty() {
        "given to no effect".to_string()
    } else {
        format!("given to {}", users.join(", "))
    });
    out
}

/// The long side of the frames read, and of those read for a small box.
pub const SIDE: u32 = 640;
pub const SMALL_SIDE: u32 = 1280;
/// A box whose short side is under this many pixels at `SIDE` is read at `SMALL_SIDE`.
const SMALL_BOX: f64 = 16.0;
/// The most bytes of frames the backward pass holds at once.
pub const BLOCK_BYTES: usize = 256 << 20;
/// How many frames held are followed back in the time a frame is read and followed forward
/// (measured on 4K footage with a hardware decoder), for progress.
const HELD_COST: f64 = 3.0;
/// The size shot detection reads frames at (`decode::ANALYSIS_W` x `ANALYSIS_H`).
const CUT_SIZE: (usize, usize) = (64, 36);
/// A box names the frame shown at its time, or the next one when that starts within half a
/// millisecond after it (`follow::named`).
const NAMES: Time = Time(FLICKS / 2000);

/// What following is asked for: the source range and the boxes, in order of time; `name` names
/// the stage progress reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub name: String,
    pub from: Time,
    pub to: Time,
    pub boxes: Vec<FollowBox>,
}

/// What a run cost, for measurements.
#[derive(Debug, Clone, Default)]
pub struct Spent {
    pub frames: usize,
    pub size: (u32, u32),
    pub hwaccel: bool,
    pub forward: Duration,
    pub backward: Duration,
    /// Frames read again for the backward pass (those the forward read could not hold).
    pub again: usize,
    /// The most bytes of frames held at once.
    pub peak: usize,
}

/// The long side frames of a source of display size `display` are read at for `boxes`.
pub fn side(display: (u32, u32), boxes: &[FollowBox]) -> u32 {
    let (w, h) = cinecut_media::decode::fit_size(display.0, display.1, SIDE, SIDE);
    let small = (boxes.iter())
        .any(|b| (b.rect[2] * f64::from(w)).min(b.rect[3] * f64::from(h)) < SMALL_BOX);
    if small { SMALL_SIDE } else { SIDE }
}

/// The key under which the cache keeps what `ask` finds in a source: the definition.
fn key(ask: &Ask, side: u32) -> String {
    let def = json!([ask.from, ask.to, ask.boxes, side, TRACK_VERSION]);
    format!(
        "{:016x}",
        cinecut_model::project::fnv1a64(def.to_string().as_bytes())
    )
}

/// What `ask` finds in footage `a`: kept from an earlier run, or run now and kept.
pub fn find(
    backend: Option<&Backend>,
    backend_err: &str,
    cache: &Cache,
    a: &Asset,
    ask: &Ask,
    cancel: &CancelToken,
) -> Result<Follow, String> {
    let v = (a.media.video.as_ref())
        .filter(|_| a.is_footage())
        .ok_or_else(|| format!("'{}' has no moving picture to follow", a.id))?;
    let side = side((v.display_width, v.display_height), &ask.boxes);
    let key = key(ask, side);
    // A damaged entry is followed again.
    if let Some(f) = cache
        .follow(&a.fingerprint, &key)
        .filter(|f| f.problem().is_none())
    {
        return Ok(Follow {
            asset: a.id.clone(),
            ..f
        });
    }
    let entries = match cinecut_media::entry::needed(&a.media.container) {
        true => Some(crate::learn_entries(
            backend,
            backend_err,
            cache,
            a,
            cancel,
        )?),
        false => None,
    };
    let clock = crate::learn_clock(backend, backend_err, cache, a, entries.as_ref(), cancel)?;
    let backend = backend.ok_or_else(|| format!("media backend unavailable: {backend_err}"))?;
    let src = Source {
        path: Path::new(&a.path),
        entries: entries.as_ref(),
        clock,
        rate: v.rate,
        size: cinecut_media::decode::fit_size(v.display_width, v.display_height, side, side),
        // As analysis (D24), not as proxies: at 640 px nothing competes with the decoder, and
        // VideoToolbox was slower for 4K H.264 and no faster for 8-bit HEVC (D67).
        hwaccel: backend
            .caps
            .analysis_hwaccel(&v.codec, v.pix_fmt.as_deref()),
    };
    let (f, _) = run(backend, a, &src, ask, (side, BLOCK_BYTES), cancel)?;
    // Without the cache it is found again next time.
    let _ = cache.put_follow(&a.fingerprint, &key, &f);
    Ok(f)
}

/// Follow `ask` through footage `a` read as `src` says, frames of `src.size` (`side` its long
/// side as asked), the backward pass in blocks of at most `block` bytes. A hardware decoder that
/// fails is given up for the software one, from the start.
pub fn run(
    backend: &Backend,
    a: &Asset,
    src: &Source,
    ask: &Ask,
    (side, block): (u32, usize),
    cancel: &CancelToken,
) -> Result<(Follow, Spent), String> {
    check(ask)?;
    match pass(backend, a, src, ask, (side, block), cancel) {
        Err(Failed::Read(e)) if src.hwaccel.is_some() && !matches!(e, MediaError::Cancelled) => {
            let soft = Source {
                hwaccel: None,
                ..*src
            };
            pass(backend, a, &soft, ask, (side, block), cancel).map_err(Failed::text)
        }
        r => r.map_err(Failed::text),
    }
}

/// What is wrong with `ask` that no source can mend.
fn check(ask: &Ask) -> Result<(), String> {
    if ask.to <= ask.from || ask.from < Time::ZERO {
        return Err(format!(
            "the range {}-{} is empty",
            ask.from.short(),
            ask.to.short()
        ));
    }
    if ask.to.saturating_sub(ask.from) > follow::MAX_LEN {
        return Err(format!(
            "the range {}-{} is longer than {}: follow it in parts",
            ask.from.short(),
            ask.to.short(),
            follow::MAX_LEN.short()
        ));
    }
    if ask.boxes.is_empty() || ask.boxes.len() > follow::MAX_BOXES {
        return Err(format!("1 to {} boxes", follow::MAX_BOXES));
    }
    for b in &ask.boxes {
        if b.at < ask.from || b.at >= ask.to {
            return Err(format!(
                "the box at {} lies outside the range {}-{}",
                b.at.short(),
                ask.from.short(),
                ask.to.short()
            ));
        }
    }
    if ask.boxes.windows(2).any(|w| w[1].at <= w[0].at) {
        return Err("boxes out of order of time".into());
    }
    Ok(())
}

enum Failed {
    /// Reading frames failed: with a hardware decoder, the software one may do.
    Read(MediaError),
    Other(String),
}

impl Failed {
    fn text(self) -> String {
        match self {
            Failed::Read(e) => e.to_string(),
            Failed::Other(s) => s,
        }
    }
}

impl From<String> for Failed {
    fn from(s: String) -> Failed {
        Failed::Other(s)
    }
}

/// Why a box cannot be followed, said of the box at `at`.
fn box_error(at: Time, why: BoxError, side: u32) -> String {
    let what = match why {
        BoxError::Invalid => "is not a box: a side is not positive".to_string(),
        BoxError::Outside => "lies mostly outside the picture".to_string(),
        BoxError::Small => format!(
            "is too small to follow: under 6 pixels on a side when the frames are read {side} wide"
        ),
        BoxError::Flat => "holds nothing that stands out to follow".to_string(),
    };
    format!("the box at {} {what}", at.short())
}

/// The forward read: frames as they come, fed to the tracker once their cuts are known.
struct Forward<'a> {
    ask: &'a Ask,
    side: u32,
    len: usize,
    size: (usize, usize),
    track: Track,
    cuts: CutFinder,
    times: Vec<Time>,
    /// Frames read and not yet fed: their indices and pictures.
    lag: VecDeque<(usize, Vec<u8>)>,
    /// The frames the boxes name, in order (those named so far).
    named: Vec<usize>,
    /// The last frames up to the last box that fit in `block`, for the backward pass, and the
    /// index of the first.
    held: VecDeque<Vec<u8>>,
    held_from: usize,
    block: usize,
    peak: usize,
    error: Option<Failed>,
}

impl Forward<'_> {
    fn frame(&mut self, t: Time, px: &[u8]) -> Result<(), String> {
        let j = self.times.len();
        self.times.push(t);
        self.cuts.push(t, &shrink(px, self.size, CUT_SIZE));
        self.name(Some(t))?;
        let last_box = self.ask.boxes[self.ask.boxes.len() - 1].at;
        if t <= last_box.saturating_add(NAMES) {
            self.held.push_back(px.to_vec());
            while self.held.len() > 1 && self.held.len() * self.len > self.block {
                self.held.pop_front();
                self.held_from += 1;
            }
        }
        self.lag.push_back((j, px.to_vec()));
        self.peak = (self.peak).max((self.held.len() + self.lag.len()) * self.len);
        self.feed()
    }

    /// Tell the tracker the boxes whose frames are known: those shown before `next` (the time of
    /// the frame just read), or all at the end.
    fn name(&mut self, next: Option<Time>) -> Result<(), String> {
        while let Some(b) = self.ask.boxes.get(self.named.len()) {
            let upto = b.at.saturating_add(NAMES);
            if next.is_some_and(|t| t <= upto) {
                break;
            }
            // The frames before the one just read, or all at the end.
            let seen = match next {
                Some(_) => &self.times[..self.times.len() - 1],
                None => &self.times[..],
            };
            let i = follow::named(seen, b.at).unwrap_or(0);
            if self.named.last().is_some_and(|&l| l >= i) {
                return Err(format!(
                    "the boxes at {} and {} are on one frame",
                    self.ask.boxes[self.named.len() - 1].at.short(),
                    b.at.short()
                ));
            }
            let [x, y, w, h] = b.rect.map(|v| v as f32);
            self.track
                .anchor(i, Rect { x, y, w, h })
                .map_err(|e| match e {
                    TrackError::Box { why, .. } => box_error(b.at, why, self.side),
                    e => e.to_string(),
                })?;
            self.named.push(i);
        }
        Ok(())
    }

    /// Feed the frames whose cuts are known for good.
    fn feed(&mut self) -> Result<(), String> {
        let known = self.cuts.known();
        while self.lag.front().is_some_and(|(i, _)| *i < known) {
            let Some((i, px)) = self.lag.pop_front() else {
                break;
            };
            // Frames before the first box only give times and cuts.
            if self.named.first().is_none_or(|&f| i < f) {
                continue;
            }
            if self.cuts.is_cut(i) {
                self.track.cut(i).map_err(|e| e.to_string())?;
            }
            self.track
                .forward(i, &px)
                .map_err(|e| self.track_error(e))?;
        }
        Ok(())
    }

    fn track_error(&self, e: TrackError) -> String {
        match e {
            TrackError::Box { frame, why } => {
                let k = self.named.iter().position(|&n| n == frame).unwrap_or(0);
                box_error(self.ask.boxes[k].at, why, self.side)
            }
            e => e.to_string(),
        }
    }
}

fn pass(
    backend: &Backend,
    a: &Asset,
    src: &Source,
    ask: &Ask,
    (side, block): (u32, usize),
    cancel: &CancelToken,
) -> Result<(Follow, Spent), Failed> {
    let (w, h) = (src.size.0 as usize, src.size.1 as usize);
    let track = Track::open(w, h).map_err(|e| format!("frames of {w}x{h}: {e}"))?;
    let len = w * h;
    // Progress by frames, estimated from the rate: those of the range read, those held followed
    // back (some 3 to a frame read), and those read again.
    let rate = src.rate.as_f64().max(1.0);
    let ahead = (ask.to.saturating_sub(ask.from).as_secs_f64() * rate).max(1.0);
    let back_secs = ask.boxes[ask.boxes.len() - 1].at.saturating_sub(ask.from);
    let behind = back_secs.as_secs_f64() * rate;
    let per = (block / len).max(1);
    let held = behind.min(per as f64);
    let stage = format!("following {}", ask.name);
    let steps = cancel.progress().steps(&[
        (stage.as_str(), ahead),
        (stage.as_str(), held / HELD_COST),
        (stage.as_str(), behind - held),
    ]);
    let mut fwd = Forward {
        ask,
        side,
        len,
        size: (w, h),
        track,
        cuts: CutFinder::new(CUT_SIZE.0, CUT_SIZE.1, &VideoParams::default()),
        times: Vec::new(),
        lag: VecDeque::new(),
        named: Vec::new(),
        held: VecDeque::new(),
        held_from: 0,
        block,
        peak: 0,
        error: None,
    };
    let started = Instant::now();
    steps[0].start();
    let ended = read::frames(
        backend,
        src,
        (ask.from, ask.to),
        cancel,
        &mut |t, px| match fwd.frame(t, px) {
            Ok(()) => {
                steps[0].at(fwd.times.len() as f64 / ahead);
                true
            }
            Err(e) => {
                fwd.error = Some(Failed::Other(e));
                false
            }
        },
    )
    .map_err(Failed::Read)?;
    if let Some(e) = fwd.error.take() {
        return Err(e);
    }
    let n = fwd.times.len();
    if n == 0 {
        return Err(Failed::Other(format!(
            "'{}' has no frame in {}-{}",
            a.id,
            ask.from.short(),
            ask.to.short()
        )));
    }
    fwd.name(None)?;
    fwd.cuts.finish();
    fwd.feed()?;
    let mut track = fwd.track;
    track.forward_done();
    for &c in fwd.cuts.cuts() {
        track.cut(c).map_err(|e| e.to_string())?;
    }
    let forward = started.elapsed();
    let started = Instant::now();
    let last = fwd.named[fwd.named.len() - 1];
    let mut spent = Spent {
        frames: n,
        size: src.size,
        hwaccel: src.hwaccel.is_some(),
        forward,
        ..Spent::default()
    };
    let feed_back = |track: &mut Track, i: usize, px: &[u8]| {
        track
            .backward(i, px)
            .map_err(|e| Failed::Other(e.to_string()))
    };
    // The backward pass ends where the first box's shot starts: nothing is followed back
    // across a cut, so the frames before it are not read again.
    let first = fwd.named[0];
    let stop = (fwd.cuts.cuts().iter().rev())
        .find(|&&c| c <= first)
        .copied()
        .unwrap_or(0);
    let held = fwd.held;
    if fwd.held_from + held.len() != last + 1 {
        return Err(Failed::Other(
            "the frames held for the backward pass do not reach the last box".into(),
        ));
    }
    steps[1].start();
    for (k, px) in held.iter().enumerate().rev() {
        let i = fwd.held_from + k;
        if i < stop {
            break;
        }
        feed_back(&mut track, i, px)?;
        steps[1].at((held.len() - k) as f64 / held.len() as f64);
    }
    spent.peak = fwd.peak;
    // Their buffers take the frames read again.
    let mut spare: Vec<Vec<u8>> = held.into();
    // The earlier frames in blocks from the end, each read forward and fed reversed.
    steps[2].start();
    let mut end = fwd.held_from;
    while end > stop {
        let start = end.saturating_sub(per).max(stop);
        let mut frames: Vec<(Time, Vec<u8>)> = Vec::with_capacity(end - start);
        read::frames(
            backend,
            src,
            (fwd.times[start], fwd.times[end]),
            cancel,
            &mut |t, px| {
                let mut buf = spare.pop().unwrap_or_default();
                buf.clear();
                buf.extend_from_slice(px);
                frames.push((t, buf));
                frames.len() < end - start
            },
        )
        .map_err(Failed::Read)?;
        let times: Vec<Time> = frames.iter().map(|f| f.0).collect();
        if times != fwd.times[start..end] {
            let at = (times.iter().zip(&fwd.times[start..end]))
                .find(|(a, b)| a != b)
                .map_or(fwd.times[start], |x| *x.1);
            return Err(Failed::Other(format!(
                "the frames of '{}' read again near {} are not those read first",
                a.id,
                at.short()
            )));
        }
        spent.again += frames.len();
        spent.peak = spent.peak.max(frames.len() * len);
        for (k, (_, px)) in frames.iter().enumerate().rev() {
            feed_back(&mut track, start + k, px)?;
        }
        spare.extend(frames.into_iter().map(|f| f.1));
        steps[2].at(spent.again as f64 / (fwd.held_from - stop) as f64);
        end = start;
    }
    spent.backward = started.elapsed();
    let apart = track.apart();
    let samples = track.finish();
    if samples.len() != n {
        return Err(Failed::Other(format!(
            "the tracker gave {} frames of {n}",
            samples.len()
        )));
    }
    let seen: Vec<Seen> = (samples.iter())
        .map(|s| match (s.state, s.rect) {
            (State::Followed, Some(r)) => {
                Seen::place(r.x.into(), r.y.into(), r.w.into(), r.h.into())
            }
            (State::Outside, _) => Seen::Outside,
            _ => Seen::Lost,
        })
        .collect();
    let sure: Vec<Option<f32>> = (samples.iter()).map(|s| s.rect.map(|_| s.sure)).collect();
    let check = follow::check_spans(&fwd.times, &sure, ask.to);
    let disagree = follow::marked_spans(&fwd.times, |i| apart.binary_search(&i).is_ok(), ask.to);
    let places = Places::new(PlacesData {
        times: fwd.times,
        seen,
        starts: ended.starts,
        next: ended.next,
    })?;
    Ok((
        Follow {
            asset: a.id.clone(),
            fingerprint: a.fingerprint.clone(),
            from: ask.from,
            to: ask.to,
            boxes: ask.boxes.clone(),
            size: src.size.0.max(src.size.1),
            version: TRACK_VERSION,
            check,
            disagree,
            places,
        },
        spent,
    ))
}
