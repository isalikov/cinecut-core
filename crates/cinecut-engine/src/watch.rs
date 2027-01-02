//! `watch`: actual images (and audio views) of source footage, clips and the rendered timeline.
//!
//! Every frame carries a burned-in caption (tile number, asset/clip id, exact time) and the
//! text reply repeats the same mapping, so an agent can paste times straight into `trim()`.
//! Timeline views are taken from a real preview render of the current state, so they show
//! the composition (fit/letterbox, fades, gaps) rather than the sources. Drawings (a drawn
//! asset or clip), definitions of effects (`effect:name`, with their defaults, over a neutral
//! picture) and clips of footage with effects (the clip alone, its own picture as a render hands
//! it to its effects) are drawn directly, as renders draw them, on neutral grey where they are
//! transparent.

use crate::{Engine, ImageOut, Reply};
use cinecut_media::decode::{self, fit_size};
use cinecut_media::painted::{Rect, frame_len};
use cinecut_media::{CancelToken, Painters, Picture};
use cinecut_model::entry::Clock;
use cinecut_model::follow::span_text as follow_span;
use cinecut_model::pace::Pace;
use cinecut_model::plan::{
    Paint, Seek, SourcePicture, clip_alone, effect_paint_showing, paint_of, source_picture,
};
use cinecut_model::project::{Clip, Item, PlacedKind, Project, fnv1a64, overlay_track_number};
use cinecut_model::time::{Rate, Time};
use cinecut_perception::encode::{self, Format};
use cinecut_perception::image::{ACCENT, Image};
use cinecut_perception::sheet::{Tile, auto_cols, contact_sheet};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const MAX_SHEET_FRAMES: u32 = 48;
pub const MAX_FRAMES_IMAGES: usize = 8;
const SHEET_MAX_W: u32 = 1600;
/// Frames of the timeline wanted far apart are rendered one by one, each in a run of its own,
/// when that is faster than one range from the first to the last: when the range would be
/// longer than this many frames per frame wanted. Measured (release build, Apple M3 Pro,
/// 640x360 H.264 footage with a keyframe every second in a 1280x720 project): a frame alone
/// 0.2-0.45 s, a range 0.2 s + 2.4 ms per frame + 25-30 ms per frame taken from it; the faster
/// route changed between 60 and 95 frames per frame wanted (40 frames of a 26 s film: 17.6 s
/// one by one, 2.1 s as a range; of a 127 s film 8.1 s and 9.8 s).
const FRAMES_PER_SINGLE: i64 = 90;
/// What shows through where a drawing is transparent.
const BACKDROP: u8 = 128;
/// How long `watch target="effect:name"` shows a definition.
const EFFECT_SECONDS: i64 = 3;
/// Frames of a clip with effects further apart than this are decoded in runs of their own
/// (when its footage can be seeked to a frame).
const PICTURE_GAP_SECONDS: i64 = 3;
/// The neutral picture under a definition that treats one: two greys (Y', limited range) in
/// squares of a ninth of the frame's height.
const NEUTRAL: [u8; 2] = [112, 136];

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WatchReq {
    /// Asset id, clip id, or "timeline".
    pub target: String,
    /// sheet (default) | shots | frames | audio | colour
    pub mode: Option<String>,
    pub from: Option<Value>,
    pub to: Option<Value>,
    /// Frames per sheet (1..48).
    pub n: Option<u32>,
    /// Frame width in pixels.
    pub size: Option<u32>,
    /// Explicit times for mode=frames (and mode=colour).
    pub times: Option<Vec<Value>>,
    /// jpeg (default) | png
    pub format: Option<String>,
}

/// A picture over the neutral grey that shows through transparent drawings.
fn over_grey(s: &cinecut_media::still::Still) -> Image {
    let mut px = Vec::with_capacity(s.width as usize * s.height as usize * 3);
    for p in s.rgba.as_chunks::<4>().0 {
        let a = u32::from(p[3]);
        for &c in &p[..3] {
            px.push(((u32::from(c) * a + u32::from(BACKDROP) * (255 - a) + 127) / 255) as u8);
        }
    }
    Image::from_rgb(s.width, s.height, px).unwrap_or_else(|| Image::new(1, 1, [BACKDROP; 3]))
}

/// A JSON number (seconds) or a string such as "12.4s", "500ms", "48f", "01:15.5".
pub fn time_arg(v: &Value, fps: Rate) -> Result<Time, String> {
    match v {
        Value::Number(n) => {
            let text = n.to_string();
            Time::parse_secs(&text).map_err(|e| e.0)
        }
        Value::String(s) => cinecut_lang::parse_time(s, fps),
        other => Err(format!(
            "expected a time like \"12.4s\" or 12.4, got {other}"
        )),
    }
}

/// What a watch request looks at.
enum Subject {
    /// Source footage: `[from, to)` in source time.
    Source {
        id: String,
        label: String,
        path: PathBuf,
        fingerprint: String,
        /// `crate::analysis_key` of the asset.
        analysis: &'static str,
        rate: Rate,
        dw: u32,
        dh: u32,
        /// How renders convert its pictures; frames are shown the same way.
        picture: SourcePicture,
        origin: Time,
        len: Time,
        /// A follow watched over its range (`label`): its places are drawn on the frames.
        follow: bool,
    },
    /// A picture (an asset or a clip of it without effects): one frame, the same at every time.
    Still {
        id: String,
        label: String,
        path: PathBuf,
        /// Its upright size.
        size: (u32, u32),
        len: Time,
    },
    /// A drawing (a drawn asset, or a clip of one) or a definition with its defaults, drawn
    /// directly: frames of the clip.
    Drawn {
        /// The drawn asset, or `effect:name`.
        id: String,
        /// The clip, the asset or `effect:name`.
        label: String,
        /// What is shown, for the title.
        what: String,
        paint: Box<Paint>,
        len: Time,
        /// The definition treats a picture: the neutral one stands for it.
        neutral: bool,
    },
    /// A clip of footage with effects, alone: frames of the clip (timeline time from its first
    /// frame), its own picture through its effects.
    Painted {
        id: String,
        asset: String,
        fingerprint: String,
        /// `crate::analysis_key` of the asset.
        analysis: &'static str,
        /// Where the clip's source plays: speed or keys, and freezes.
        pace: Box<Pace>,
        frames: i64,
        len: Time,
        /// On V2..V9: with alpha, cropped, fitted into the frame and transparent around it.
        overlay: bool,
        /// Whose rules it is shown by ("V2", "V1", "V1, not placed").
        rules: String,
        effects: Vec<String>,
        /// The source's display size.
        display: (u32, u32),
        crop: [f64; 4],
    },
    Timeline,
}

struct Shot {
    t: Time,
    label: String,
    sub: Option<String>,
    meta: Value,
}

/// Frame-cache key of frames read from a proxy (`decode::Look::key` is 0 or a hash). 1 and 2 were
/// those of frames converted without exact rounding (`source_frames`).
const PROXY_FRAMES: u64 = 3;
/// The look key of frames of the proxy of a source whose time base is coarse, found on the
/// proxy's clock (D58).
const PROXY_FRAMES_ON_CLOCK: u64 = 4;

/// The frame-cache key of frames of a source converted with look key `k`, read from half a
/// second before each time or as its entries say (`reading`, D57): frames kept before were read
/// from the time itself, which in MPEG-TS and fragmented MP4 can land after the frame, and those
/// of Ogg kept before its amendment a second early. Frames of a source whose time base is coarse
/// are found on its clock (D58): those kept before may be a frame off. `reads-3`: converted to RGB
/// with exact rounding; those kept before are up to 8 levels off, most of them too dark.
fn source_frames(k: u64, reading: u32, on_clock: bool) -> u64 {
    // Sources whose reading did not change keep their keys.
    let entered = match reading {
        0 => "false".to_string(),
        1 => "true".to_string(),
        n => format!("true-{n}"),
    };
    match on_clock {
        false => fnv1a64(format!("reads-3:{k}:{entered}").as_bytes()),
        true => fnv1a64(format!("reads-3:{k}:{entered}:clock").as_bytes()),
    }
}

impl Subject {
    /// Where a watched follow's range starts in its source: times given for it are source
    /// times. Zero for anything else.
    fn follow_from(&self) -> Time {
        match self {
            Subject::Source {
                follow: true,
                origin,
                ..
            } => *origin,
            _ => Time::ZERO,
        }
    }
}

/// A box drawn on a frame of a watched follow: a rect in fractions of the picture (centre and
/// size) and its colour.
type Drawn = ([f64; 4], [u8; 3]);

/// Places followed, where they look less like the boxes given, and the boxes given.
const FOLLOWED: [u8; 3] = [64, 220, 96];
const CHECK: [u8; 3] = [255, 150, 40];
const GIVEN: [u8; 3] = [80, 200, 255];
const NOT_SEEN: [u8; 3] = [255, 80, 80];

/// What frame `src` of follow `name` shows: its caption, data, the boxes to draw and the word
/// burnt in where it has no place.
fn follow_pick(
    name: &str,
    f: &cinecut_model::follow::Follow,
    src: Time,
) -> (String, Value, Vec<Drawn>, Option<&'static str>) {
    use cinecut_model::follow::{Seen, named};
    let times = f.places.times();
    let Some(j) = named(times, src) else {
        return (
            "before its first frame".into(),
            json!({ "state": "beyond" }),
            Vec::new(),
            None,
        );
    };
    let check = f.check.iter().any(|(a, b)| *a <= times[j] && times[j] < *b);
    let disagree = (f.disagree.iter()).find(|(a, b)| *a <= times[j] && times[j] < *b);
    let given: Vec<[f64; 4]> = (f.boxes.iter())
        .filter(|b| named(times, b.at) == Some(j))
        .map(|b| b.rect)
        .collect();
    let (state, word) = match f.places.seen()[j] {
        Seen::Place(_) => ("followed", None),
        Seen::Lost => ("lost", Some("LOST")),
        Seen::Outside => ("outside", Some("OUTSIDE")),
    };
    let place = f.places.seen()[j].rect();
    let mut draw: Vec<Drawn> = place
        .map(|r| (r, if check { CHECK } else { FOLLOWED }))
        .into_iter()
        .collect();
    draw.extend(given.iter().map(|r| (*r, GIVEN)));
    let mut sub = word.unwrap_or(state).to_string();
    if disagree.is_some() {
        sub.push_str(", boxes disagree");
    }
    if check {
        sub.push_str(", check");
    }
    if !given.is_empty() {
        sub.push_str(", box given");
    }
    let meta = json!({
        "follow": name,
        "state": state,
        "place": place,
        "check": check,
        "disagree": disagree.map(|d| f.disagree_text(*d)),
        "given": given.first(),
    });
    (sub, meta, draw, word)
}

/// The times, from `origin`, at which the frames the boxes of `f` were given on are shown in
/// `[from, to)` (from `origin` too): each frame's own time, or `from` for one that began before
/// it, so that each is read; at most `n`, spread over them when there are more.
fn box_frames(
    f: &cinecut_model::follow::Follow,
    origin: Time,
    (from, to): (Time, Time),
    n: usize,
) -> Vec<Time> {
    let times = f.places.times();
    let mut all: Vec<Time> = (f.boxes.iter())
        .filter_map(|b| cinecut_model::follow::named(times, b.at))
        .filter_map(|j| {
            // A frame lasts until the next one; the last, until the range ends.
            let start = times[j].saturating_sub(origin);
            let end = times.get(j + 1).map_or(to, |t| t.saturating_sub(origin));
            (start < to && end > from).then_some(start.max(from))
        })
        .collect();
    // Two boxes on one frame show it once.
    all.dedup();
    let step = all.len().div_ceil(n.max(1)).max(1);
    all.into_iter().step_by(step).collect()
}

/// `draw` on `img`, a frame of the whole picture: each box outlined two pixels wide, and `word`
/// in the lower left.
fn draw_follow(img: &mut Image, draw: &[Drawn], word: Option<&str>) {
    let (w, h) = (f64::from(img.w), f64::from(img.h));
    for ([x, y, bw, bh], c) in draw {
        let (x0, y0) = (((x - bw / 2.0) * w).round(), ((y - bh / 2.0) * h).round());
        let (pw, ph) = ((bw * w).round().max(2.0), (bh * h).round().max(2.0));
        img.rect_outline(x0 as i64, y0 as i64, pw as i64, ph as i64, *c);
        img.rect_outline(
            x0 as i64 + 1,
            y0 as i64 + 1,
            pw as i64 - 2,
            ph as i64 - 2,
            *c,
        );
    }
    if let Some(word) = word {
        img.label(4, i64::from(img.h) - 20, word, 2, NOT_SEEN, [0, 0, 0]);
    }
}

impl WatchReq {
    /// The rendered timeline is watched: needs a preview render (otherwise only sources are
    /// read, see `Engine::snapshot`).
    pub fn renders(&self) -> bool {
        self.target == "timeline"
    }
}

impl Engine {
    pub fn watch(&mut self, req: &WatchReq, cancel: &CancelToken) -> Reply {
        self.shelf.cancel_with(Some(cancel));
        self.stopped = None;
        let r = self.watch_inner(req, cancel);
        self.shelf.cancel_with(None);
        match r {
            Ok(r) => r,
            Err(e) => {
                let r = Reply::err(format!("ERR {e}"));
                // A render of the timeline that lint stopped says why in the data too.
                match self.stopped.take() {
                    Some(d) => r.with_data(crate::diagnostics_data(&d)),
                    None => r,
                }
            }
        }
    }

    /// What `target` is. A clip of footage with effects is shown with them (`Painted`), but
    /// heard (`sound`) as its source.
    fn subject(&mut self, target: &str, sound: bool) -> Result<Subject, String> {
        if let Some(name) = target.strip_prefix("effect:") {
            return self.effect_subject(name);
        }
        let p = self.project();
        if target == "timeline" {
            return Ok(Subject::Timeline);
        }
        let source = |asset_id: &str,
                      label: &str,
                      from: Time,
                      to: Time,
                      follow: bool|
         -> Result<Subject, String> {
            let a = &p.assets[asset_id];
            let v = a.media.video.as_ref();
            Ok(Subject::Source {
                id: asset_id.to_string(),
                label: label.to_string(),
                path: PathBuf::from(&a.path),
                fingerprint: a.fingerprint.clone(),
                analysis: crate::analysis_key(a),
                rate: v.map(|v| v.rate).unwrap_or(Rate::fps(30)),
                dw: v.map(|v| v.display_width).unwrap_or(0),
                dh: v.map(|v| v.display_height).unwrap_or(0),
                picture: source_picture(a),
                origin: from,
                len: to.saturating_sub(from),
                follow,
            })
        };
        // A follow: its source over its range, its places drawn.
        if let Some(f) = p.follows.get(target) {
            if sound {
                return Err(format!(
                    "'{target}' is a follow and has no sound: mode=\"audio\" goes with target=\"{}\"",
                    f.asset
                ));
            }
            if !p.assets.contains_key(&f.asset) {
                return Err(format!(
                    "follow '{target}' follows '{}', which is gone",
                    f.asset
                ));
            }
            return source(&f.asset, target, f.from, f.to, true);
        }
        // A drawing: a clip of it, or a clip over the whole drawn asset.
        let drawn = match (p.assets.get(target), p.clips.get(target)) {
            (Some(a), _) if a.is_drawn() => {
                Some((a, Clip::new("", &a.id, Time::ZERO, a.media.duration)))
            }
            (None, Some(c)) => (p.assets.get(&c.asset))
                .filter(|a| a.is_drawn())
                .map(|a| (a, c.clone())),
            _ => None,
        };
        if let Some((a, clip)) = drawn {
            let paint = paint_of(p, &clip)
                .ok_or_else(|| format!("'{target}' is a drawing that cannot be drawn"))?;
            let what = a.drawing.as_deref().map(|d| d.label()).unwrap_or_default();
            return Ok(Subject::Drawn {
                id: a.id.clone(),
                label: target.to_string(),
                what: format!("drawing: {what}"),
                len: p.settings.fps.frames_to_time(paint.clip_frames),
                paint,
                neutral: false,
            });
        }
        // A picture: an asset, or a clip of it that has no effects.
        let still = match (p.assets.get(target), p.clips.get(target)) {
            (Some(a), _) => Some((a, a.media.duration)),
            (None, Some(c)) if c.fx.is_empty() || sound => (p.assets.get(&c.asset))
                .map(|a| (a, p.settings.fps.frames_to_time(c.frames(p.settings.fps)))),
            _ => None,
        };
        if let Some((a, len)) = still
            && let Some(pic) = &a.picture
        {
            if sound {
                return Err(format!("'{}' is a picture and has no sound", a.id));
            }
            return Ok(Subject::Still {
                id: a.id.clone(),
                label: target.to_string(),
                path: PathBuf::from(&a.path),
                size: (pic.width, pic.height),
                len,
            });
        }
        if p.assets.contains_key(target) {
            let len = p.assets[target].media.duration;
            return source(target, target, Time::ZERO, len, false);
        }
        if !sound
            && let Some(c) = p.clips.get(target)
            && !c.fx.is_empty()
            && let Some(a) = p.assets.get(&c.asset)
            && let Some(v) = a.media.video.as_ref()
        {
            let fps = p.settings.fps;
            let frames = c.frames(fps);
            let (overlay, rules) = placement(p, target);
            return Ok(Subject::Painted {
                id: c.id.clone(),
                asset: a.id.clone(),
                fingerprint: a.fingerprint.clone(),
                analysis: crate::analysis_key(a),
                pace: Box::new(c.pace(fps)),
                frames,
                len: fps.frames_to_time(frames),
                overlay,
                rules,
                effects: c.fx.iter().map(|u| u.effect.clone()).collect(),
                display: (v.display_width, v.display_height),
                crop: (c.transform.as_ref())
                    .filter(|_| overlay)
                    .map_or([0.0; 4], |t| t.crop),
            });
        }
        if let Some(c) = p.clips.get(target) {
            return source(&c.asset, &c.id, c.src_in, c.src_out, false);
        }
        let mut known: Vec<&str> = vec!["timeline"];
        known.extend(p.assets.keys().map(|s| s.as_str()));
        known.extend(p.clips.keys().map(|s| s.as_str()));
        known.extend(p.follows.keys().map(|s| s.as_str()));
        Err(format!(
            "unknown target '{target}' (targets: {})",
            known.join(", ")
        ))
    }

    /// `effect:name`: the definition with its defaults, over `EFFECT_SECONDS`.
    fn effect_subject(&mut self, name: &str) -> Result<Subject, String> {
        let Some(def) = self.project().effects.get(name).cloned() else {
            let names: Vec<String> = self.project().effects.keys().cloned().collect();
            return Err(format!(
                "no effect '{name}' (effects: {})",
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            ));
        };
        let fx = (self.compiled.effect(&def))
            .map_err(|e| format!("effect {name} does not compile: {e}"))?;
        // Clip parameters are shown neutral pictures, follow parameters the example; other
        // values need their defaults.
        let is_clip = |p: &cinecut_lang::fx::Param| p.kind == Some(cinecut_lang::fx::Kind::Clip);
        let is_follow =
            |p: &cinecut_lang::fx::Param| p.kind == Some(cinecut_lang::fx::Kind::Follow);
        let missing: Vec<String> = (fx.params().iter())
            .filter(|p| p.default.is_none() && !is_clip(p) && !is_follow(p))
            .map(|p| format!("'{}'", p.name))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "effect:{name} cannot be shown with its defaults: {} {} none; give {} a default in the definition, or watch a clip that uses the effect",
                missing.join(", "),
                if missing.len() == 1 { "has" } else { "have" },
                if missing.len() == 1 { "it" } else { "them" }
            ));
        }
        let fps = self.project().settings.fps;
        let frames = fps.time_to_frames_round(Time::from_secs(EFFECT_SECONDS));
        let picture = fx.uses_picture();
        let shown: Vec<(String, bool)> = (fx.inputs().iter())
            .map(|n| (n.clone(), fx.params().iter().any(|p| &p.name == n)))
            .collect();
        let follows: Vec<String> = (fx.params().iter())
            .filter(|p| is_follow(p))
            .map(|p| p.name.clone())
            .collect();
        let paint = effect_paint_showing(self.project(), name, frames, picture, &shown, &follows)
            .ok_or_else(|| format!("no effect '{name}'"))?;
        // Each clip it shows is a neutral picture of its own colour.
        let colour = |n: &str| {
            let k = fx.inputs().iter().position(|i| i == n).unwrap_or(0);
            NEUTRAL_TINTS[k % NEUTRAL_TINTS.len()].0
        };
        let lost = {
            let len = fps.frames_to_time(frames);
            let half = Time(cinecut_model::follow::EXAMPLE_LOST.0 / 2);
            let mid = Time(len.0 / 2);
            follow_span((mid.saturating_sub(half), mid.saturating_add(half)))
        };
        let defaults: Vec<String> = (fx.params().iter())
            .map(|p| {
                if is_clip(p) {
                    format!("{}={}", p.name, colour(&p.name))
                } else if is_follow(p) {
                    format!("{}=a square crossing the middle, lost at {lost}", p.name)
                } else {
                    format!("{}={}", p.name, p.default.as_deref().unwrap_or_default())
                }
            })
            .collect();
        let over = if fx.is_transition() {
            format!(
                " from {} to {}, p from 0 to 1",
                colour("from"),
                colour("to")
            )
        } else if picture {
            " over a neutral picture".to_string()
        } else {
            String::new()
        };
        Ok(Subject::Drawn {
            id: format!("effect:{name}"),
            label: format!("effect:{name}"),
            what: format!("{name}({}){over}", defaults.join(", ")),
            len: fps.frames_to_time(frames),
            paint,
            neutral: picture,
        })
    }

    fn watch_inner(&mut self, req: &WatchReq, cancel: &CancelToken) -> Result<Reply, String> {
        let mode = req.mode.as_deref().unwrap_or("sheet");
        let fmt = match req.format.as_deref() {
            None | Some("jpeg") | Some("jpg") => Format::Jpeg,
            Some("png") => Format::Png,
            Some(o) => return Err(format!("unknown format '{o}' (jpeg, png)")),
        };
        let subject = self.subject(&req.target, mode == "audio")?;
        if let ("shots", Subject::Drawn { id, label, .. }) = (mode, &subject) {
            return Err(format!(
                "'{label}' is {} and has no shots; mode=\"sheet\" shows its frames",
                drawn_kind(id)
            ));
        }
        let fps = self.project().settings.fps;
        // Range within the subject: source time for sources (relative to a clip's in point
        // for clips), timeline time for the timeline.
        let (len, rate) = match &subject {
            Subject::Source { len, rate, .. } => (*len, *rate),
            Subject::Drawn { len, .. }
            | Subject::Painted { len, .. }
            | Subject::Still { len, .. } => (*len, fps),
            Subject::Timeline => (self.project().duration(), fps),
        };
        if len.0 <= 0 {
            return Err("nothing to watch: the range is empty (is the timeline empty?)".into());
        }
        // A follow is watched on its source's clock, which its notes give times in.
        let shift = subject.follow_from();
        let from = req
            .from
            .as_ref()
            .map(|v| time_arg(v, fps))
            .transpose()?
            .map(|t| t.saturating_sub(shift))
            .unwrap_or(Time::ZERO)
            .max(Time::ZERO);
        let to = req
            .to
            .as_ref()
            .map(|v| time_arg(v, fps))
            .transpose()?
            .map(|t| t.saturating_sub(shift))
            .unwrap_or(len)
            .min(len);
        if to <= from {
            return Err(match &subject {
                Subject::Source {
                    follow: true,
                    label,
                    ..
                } => format!(
                    "empty range {}..{}: follow '{label}' runs {}",
                    from.saturating_add(shift).clock_short(),
                    to.saturating_add(shift).clock_short(),
                    follow_span((shift, shift.saturating_add(len)))
                ),
                _ => format!(
                    "empty range {}..{} (length is {})",
                    from.clock_short(),
                    to.clock_short(),
                    len.clock_short()
                ),
            });
        }
        match mode {
            "sheet" | "shots" | "frames" | "colour" => {
                self.watch_frames(req, mode, &subject, from, to, rate, fmt, cancel)
            }
            "audio" => self.watch_audio(req, &subject, from, to, fmt, cancel),
            other => Err(format!(
                "unknown mode '{other}' (sheet, shots, frames, audio, colour)"
            )),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal dispatch with already-validated parts"
    )]
    fn watch_frames(
        &mut self,
        req: &WatchReq,
        mode: &str,
        subject: &Subject,
        from: Time,
        to: Time,
        rate: Rate,
        fmt: Format,
        cancel: &CancelToken,
    ) -> Result<Reply, String> {
        let fps = self.project().settings.fps;
        let snap_floor = |t: Time| rate.frames_to_time(rate.time_to_frames_floor(t));
        // A time given by hand picks the frame it names: a printed frame start names that
        // frame again.
        let snap_named = |t: Time| rate.frames_to_time(rate.frame_named(t));
        // 1. Decide sample times (relative to the subject range start). Numbers of colour are
        // taken at the times given, or at the frames of a sheet (D72).
        let colour = mode == "colour";
        let picking = match (colour, req.times.is_some()) {
            (true, true) => "frames",
            (true, false) => "sheet",
            (false, _) => mode,
        };
        let most = if colour {
            MAX_SHEET_FRAMES as usize
        } else {
            MAX_FRAMES_IMAGES
        };
        let mut picks: Vec<Shot> = Vec::new();
        let mut header_extra = String::new();
        let mut analysis_note = None;
        let mut per_pick: Option<Vec<std::path::PathBuf>> = None;
        match (picking, subject) {
            ("frames", _) => {
                let times = req.times.as_ref().ok_or("mode=frames needs times=[...]")?;
                if times.is_empty() {
                    return Err(format!(
                        "times lists no moments: give 1 to {most}, \
                         e.g. times=[\"1s\", \"2.5s\"]"
                    ));
                }
                if times.len() > most {
                    return Err(format!(
                        "times lists {} moments, at most {most} fit one call: \
                         split them, or use mode=\"sheet\" with n=",
                        times.len()
                    ));
                }
                let shift = subject.follow_from();
                for v in times {
                    let t = time_arg(v, fps)?.saturating_sub(shift);
                    picks.push(Shot {
                        t: snap_named(t),
                        label: String::new(),
                        sub: None,
                        meta: Value::Null,
                    });
                }
            }
            (
                "shots",
                Subject::Source {
                    id,
                    fingerprint,
                    analysis,
                    origin,
                    len,
                    ..
                },
            ) => {
                let asset_id = id.clone();
                if self.cache().video(fingerprint, analysis).is_none() {
                    analysis_note = Some(self.analyze(&asset_id, cancel)?);
                }
                let v = self
                    .cache()
                    .video(fingerprint, analysis)
                    .ok_or("video analysis unavailable")?;
                let in_range: Vec<_> = v
                    .shots
                    .iter()
                    .filter(|s| {
                        s.end > origin.saturating_add(from) && s.start < origin.saturating_add(to)
                    })
                    .filter(|s| s.start < origin.saturating_add(*len))
                    .collect();
                let max = req.n.unwrap_or(MAX_SHEET_FRAMES).clamp(1, MAX_SHEET_FRAMES) as usize;
                let step = in_range.len().div_ceil(max).max(1);
                if step > 1 {
                    header_extra = format!(" (every {step}th of {} shots)", in_range.len());
                }
                for s in in_range.iter().step_by(step) {
                    let rep = s.rep.max(*origin).min(
                        origin
                            .saturating_add(*len)
                            .saturating_sub(rate.frame_duration()),
                    );
                    picks.push(Shot {
                        t: rep.saturating_sub(*origin),
                        label: String::new(),
                        sub: Some(format!("shot {} {}-{}", s.n, s.start.clock_short(), s.end.clock_short())),
                        meta: json!({ "shot": s.n, "shot_start": s.start.clock_short(), "shot_end": s.end.clock_short(), "motion": s.motion, "luma": s.luma, "sharpness": s.sharpness }),
                    });
                }
            }
            (
                "shots",
                Subject::Painted {
                    asset,
                    fingerprint,
                    analysis,
                    pace,
                    len,
                    ..
                },
            ) => {
                // The shots of the source the clip shows, at their representative frames.
                if self.cache().video(fingerprint, analysis).is_none() {
                    analysis_note = Some(self.analyze(asset, cancel)?);
                }
                let v = (self.cache().video(fingerprint, analysis))
                    .ok_or("video analysis unavailable")?;
                let (s0, s1) = (pace.src(from), pace.src(to));
                let in_range: Vec<_> = (v.shots.iter())
                    .filter(|s| s.end > s0 && s.start < s1)
                    .collect();
                let max = req.n.unwrap_or(MAX_SHEET_FRAMES).clamp(1, MAX_SHEET_FRAMES) as usize;
                let step = in_range.len().div_ceil(max).max(1);
                if step > 1 {
                    header_extra = format!(" (every {step}th of {} shots)", in_range.len());
                }
                let last = len.saturating_sub(fps.frame_duration());
                for s in in_range.iter().step_by(step) {
                    let t = pace.timeline(s.rep.max(s0));
                    picks.push(Shot {
                        t: snap_floor(t.min(last)),
                        label: String::new(),
                        sub: Some(format!("shot {} {}-{}", s.n, s.start.clock_short(), s.end.clock_short())),
                        meta: json!({ "shot": s.n, "shot_start": s.start.clock_short(), "shot_end": s.end.clock_short(), "motion": s.motion, "luma": s.luma, "sharpness": s.sharpness }),
                    });
                }
                picks.dedup_by(|a, b| a.t == b.t);
            }
            ("shots", Subject::Timeline) => {
                // Storyboard: the middle frame of every timeline item in range.
                let layout = self.project().layout();
                let max = req.n.unwrap_or(MAX_SHEET_FRAMES).clamp(1, MAX_SHEET_FRAMES) as usize;
                let items: Vec<_> = layout
                    .iter()
                    .filter(|x| {
                        fps.frames_to_time(x.end()) > from && fps.frames_to_time(x.start) < to
                    })
                    .collect();
                let step = items.len().div_ceil(max).max(1);
                for x in items.iter().step_by(step) {
                    let mid = fps.frames_to_time(x.start + x.frames / 2);
                    picks.push(Shot {
                        t: mid,
                        label: String::new(),
                        sub: None,
                        meta: json!({ "item": x.index + 1 }),
                    });
                }
            }
            _ => {
                let n = req.n.unwrap_or(12).clamp(1, MAX_SHEET_FRAMES) as i64;
                let span = to.saturating_sub(from);
                let mut times: Vec<Time> = (0..n)
                    .map(|i| {
                        let t = Time(
                            from.0
                                + ((span.0 as i128 * (2 * i as i128 + 1)) / (2 * n as i128)) as i64,
                        );
                        snap_floor(t)
                    })
                    .collect();
                // A follow's sheet holds the frames its boxes were given on, as many as fit:
                // each in place of the nearest frame of the spread.
                let given = match subject {
                    Subject::Source {
                        follow: true,
                        label,
                        origin,
                        ..
                    } if picking == "sheet" => (self.project().follows.get(label))
                        .map(|f| box_frames(f, *origin, (from, to), n as usize))
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                let mut kept = vec![false; times.len()];
                for g in given {
                    let near = (0..times.len())
                        .filter(|&k| !kept[k])
                        .min_by_key(|&k| times[k].saturating_sub(g).0.unsigned_abs());
                    if let Some(k) = near {
                        (times[k], kept[k]) = (g, true);
                    }
                }
                times.sort();
                times.dedup();
                picks.extend(times.into_iter().map(|t| Shot {
                    t,
                    label: String::new(),
                    sub: None,
                    meta: Value::Null,
                }));
            }
        }
        if picks.is_empty() {
            return Err("no frames in the requested range".into());
        }
        // A heavy source without a proxy: say how to make looking at it cheaper.
        let heavy_hint = match &subject {
            Subject::Source { id, .. } | Subject::Painted { asset: id, .. } => self.project().assets.get(id).and_then(|a| {
                (crate::proxy::is_heavy(a) && self.proxy_of(a).is_none()).then(|| {
                    format!("note: '{id}' is decoded at full size; inspect q=proxy id={id} makes a 720p proxy that watch, analysis and previews read instead")
                })
            }),
            Subject::Drawn { .. } | Subject::Still { .. } | Subject::Timeline => None,
        };
        // 2. Resolve the file to decode and the label of every pick.
        let mut notes: Vec<String> = Vec::new();
        // A watched follow: what to draw on each pick, and what it is.
        let mut follow_draw: Vec<(Vec<Drawn>, Option<&'static str>)> = Vec::new();
        let mut follow_data = Value::Null;
        let (file, dw, dh, origin, source, title) = match subject {
            Subject::Source {
                id,
                label,
                path,
                fingerprint,
                dw,
                dh,
                picture,
                origin,
                analysis,
                follow,
                ..
            } => {
                let shots = self.cache().video(fingerprint, analysis);
                let followed = (*follow)
                    .then(|| self.project().follows.get(label).cloned())
                    .flatten();
                if let Some(f) = &followed {
                    notes.extend(f.notes(label));
                    if f.fingerprint != *fingerprint {
                        notes.push(format!(
                            "the file of '{id}' changed since it was followed: the boxes are where the object was in the file followed (BAD_FOLLOW)"
                        ));
                    }
                    follow_data = crate::follow::data(label, f);
                }
                let as_clip = label != id && followed.is_none();
                for p in picks.iter_mut() {
                    let src = origin.saturating_add(p.t);
                    let shot_n = shots.as_ref().and_then(|v| {
                        v.shots
                            .iter()
                            .find(|s| src >= s.start && src < s.end)
                            .map(|s| s.n)
                    });
                    // A follow's name is in the header: its labels give the time alone, which
                    // then shows whole under portrait frames.
                    p.label = if followed.is_some() {
                        src.clock_short()
                    } else if as_clip {
                        format!("{label} +{}", p.t.clock_short())
                    } else {
                        format!("{label} {}", src.clock_short())
                    };
                    if let Some(f) = &followed {
                        let (sub, m, draw, word) = follow_pick(label, f, src);
                        p.sub = Some(sub);
                        merge(&mut p.meta, m);
                        follow_draw.push((draw, word));
                    }
                    if p.sub.is_none() {
                        p.sub = if !as_clip {
                            shot_n.map(|n| format!("shot {n}"))
                        } else {
                            Some(format!(
                                "{id} {}{}",
                                src.clock_short(),
                                shot_n.map(|n| format!(" shot {n}")).unwrap_or_default()
                            ))
                        };
                    }
                    let mut m = json!({ "source": id, "src": src.clock_short(), "src_s": src.as_secs_f64() });
                    if as_clip {
                        m["clip"] = json!(label);
                        m["clip_offset"] = json!(p.t.clock_short());
                    }
                    if let Some(n) = shot_n {
                        m["shot"] = json!(n);
                    }
                    merge(&mut p.meta, m);
                }
                if *dw == 0 {
                    return Err(format!("'{id}' has no video stream; use mode=\"audio\""));
                }
                let name = Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let title = format!(
                    "{}{label}{} ({name}) {}-{} {mode}{header_extra}",
                    if followed.is_some() { "follow " } else { "" },
                    if followed.is_some() {
                        format!(" of {id}")
                    } else {
                        String::new()
                    },
                    origin.saturating_add(from).clock_short(),
                    origin.saturating_add(to).clock_short()
                );
                (
                    path.clone(),
                    *dw,
                    *dh,
                    *origin,
                    Some((fingerprint.clone(), picture.clone())),
                    title,
                )
            }
            Subject::Drawn {
                id, label, what, ..
            } => {
                for p in picks.iter_mut() {
                    let frame = fps.time_to_frames_floor(p.t);
                    p.label = format!("{label} +{}", p.t.clock_short());
                    if p.sub.is_none() {
                        p.sub = Some(if label == id {
                            format!("frame {frame}")
                        } else {
                            format!("{id} frame {frame}")
                        });
                    }
                    let kind = if id.starts_with("effect:") {
                        "effect"
                    } else {
                        "drawing"
                    };
                    let mut m = json!({ kind: id, "t": p.t.clock_short(), "t_s": p.t.as_secs_f64(), "frame": frame });
                    if label != id {
                        m["clip"] = json!(label);
                    }
                    merge(&mut p.meta, m);
                }
                let (fw, fh) = (
                    self.project().settings.width,
                    self.project().settings.height,
                );
                let title = format!(
                    "{label} ({what}) {}-{} {mode}{header_extra}, drawn on grey",
                    from.clock_short(),
                    to.clock_short()
                );
                (PathBuf::new(), fw, fh, Time::ZERO, None, title)
            }
            Subject::Painted {
                id,
                asset,
                pace,
                overlay,
                rules,
                effects,
                ..
            } => {
                for p in picks.iter_mut() {
                    let frame = fps.time_to_frames_floor(p.t);
                    let src = pace.picture_src(p.t);
                    p.label = format!("{id} +{}", p.t.clock_short());
                    if p.sub.is_none() {
                        p.sub = Some(format!("{asset} {} frame {frame}", src.clock_short()));
                    }
                    let m = json!({ "clip": id, "clip_offset": p.t.clock_short(), "frame": frame, "source": asset, "src": src.clock_short(), "src_s": src.as_secs_f64() });
                    merge(&mut p.meta, m);
                }
                let (fw, fh) = (
                    self.project().settings.width,
                    self.project().settings.height,
                );
                let title = format!(
                    "{id} with its effects ({}) as on {rules} {}-{} {mode}{header_extra}{}",
                    effects.join(", "),
                    from.clock_short(),
                    to.clock_short(),
                    if *overlay { ", drawn on grey" } else { "" }
                );
                notes.push(format!(
                    "the clip alone{}: the timeline's scale, position, opacity and fades are not in it (target=timeline shows them)",
                    if *overlay {
                        ", cropped and fitted into the frame"
                    } else {
                        ", fitted into the frame"
                    }
                ));
                (PathBuf::new(), fw, fh, Time::ZERO, None, title)
            }
            Subject::Still {
                id,
                label,
                path,
                size,
                ..
            } => {
                // Every frame of a picture is the same: one is shown.
                if picking != "frames" {
                    picks.truncate(1);
                }
                for p in picks.iter_mut() {
                    p.label = if label == id {
                        id.clone()
                    } else {
                        format!("{label} +{}", p.t.clock_short())
                    };
                    p.sub = Some(format!("{id}, a picture"));
                    let mut m = json!({ "picture": id });
                    if label != id {
                        m["clip"] = json!(label);
                        m["clip_offset"] = json!(p.t.clock_short());
                    }
                    merge(&mut p.meta, m);
                }
                let name = Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                notes.push(format!(
                    "a picture, {}x{} upright: every frame of it is this one{}",
                    size.0,
                    size.1,
                    if picking == "frames" {
                        ""
                    } else {
                        ", shown once"
                    }
                ));
                let title = format!("{label} ({name}) picture, on grey where transparent");
                (path.clone(), size.0, size.1, Time::ZERO, None, title)
            }
            Subject::Timeline => {
                // Only the frames asked for are rendered, by the faster route: one range
                // render from the first to the last, or a one-frame render per frame when they
                // lie far apart (a sheet over a long timeline would otherwise render all of
                // it). A preview of the whole revision already made serves them all.
                let total = self.project().total_frames();
                let ks: Vec<i64> = picks
                    .iter()
                    .map(|p| fps.time_to_frames_floor(p.t).clamp(0, (total - 1).max(0)))
                    .collect();
                let (first, last) = (
                    ks.iter().copied().min().unwrap_or(0),
                    ks.iter().copied().max().unwrap_or(0),
                );
                let span = last - first + 1;
                let distinct = ks.iter().collect::<std::collections::BTreeSet<_>>().len() as i64;
                // Short timelines are rendered whole (that preview is also the one `tx status`
                // reports as fresh).
                let whole = total <= fps.time_to_frames_floor(Time::from_secs(20))
                    || self.whole_preview_made();
                let (path, origin) = if whole || span <= FRAMES_PER_SINGLE * distinct {
                    let range =
                        (!whole && (first > 0 || last + 1 < total)).then_some((first, last + 1));
                    let (path, rendered) = self.ensure_preview(range, cancel)?;
                    if rendered {
                        analysis_note = Some(format!(
                            "rendered a preview of {} of the current revision",
                            match range {
                                Some((a, b)) => format!(
                                    "{}-{}",
                                    fps.frames_to_time(a).clock_short(),
                                    fps.frames_to_time(b).clock_short()
                                ),
                                None => "all".into(),
                            }
                        ));
                    }
                    (path, Time(-fps.frames_to_time(range.map_or(0, |r| r.0)).0))
                } else {
                    let mut files = Vec::new();
                    let mut rendered = 0;
                    for &k in &ks {
                        let (path, r) = self.ensure_preview(Some((k, k + 1)), cancel)?;
                        rendered += usize::from(r);
                        files.push(path);
                    }
                    if rendered > 0 {
                        analysis_note = Some(format!(
                            "rendered {rendered} single frames of the current revision"
                        ));
                    }
                    let first = files[0].clone();
                    per_pick = Some(files);
                    (first, Time::ZERO)
                };
                let project: Project = (**self.session_project()).clone();
                let overlays = project.overlay_layout();
                for p in picks.iter_mut() {
                    let frame = fps.time_to_frames_floor(p.t);
                    // Overlay clips drawn over this frame, bottom to top.
                    let over: Vec<&str> = overlays
                        .iter()
                        .filter(|o| frame >= o.start && frame < o.end())
                        .map(|o| o.clip.as_str())
                        .collect();
                    let (item, src) = match project.locate(frame) {
                        Some((placed, src)) => match &placed.kind {
                            PlacedKind::Clip {
                                clip, asset, pace, ..
                            } => {
                                // A frame a freeze repeats says so.
                                let held = pace.held(frame - placed.start);
                                let mut meta = json!({ "clip": clip, "asset": asset, "src": src.map(|s| s.clock_short()), "item": placed.index + 1 });
                                if held {
                                    meta["held"] = json!(true);
                                }
                                (
                                    format!(
                                        "{clip}@{}{}",
                                        src.map(|s| s.clock_short()).unwrap_or_default(),
                                        if held { " held" } else { "" }
                                    ),
                                    meta,
                                )
                            }
                            PlacedKind::Gap => (
                                "gap".to_string(),
                                json!({ "gap": true, "item": placed.index + 1 }),
                            ),
                            PlacedKind::Transition {
                                kind,
                                from,
                                to,
                                effect,
                            } => (
                                format!("{from}>{to}"),
                                json!({
                                    "transition": effect.as_deref().map_or(kind.name(), |u| u.effect.as_str()),
                                    "from": from,
                                    "to": to,
                                    "item": placed.index + 1
                                }),
                            ),
                        },
                        None => ("end".to_string(), Value::Null),
                    };
                    p.label = format!("T {}", p.t.clock_short());
                    p.sub = Some(over.iter().fold(item, |s, o| format!("{s} +{o}")));
                    if !over.is_empty() {
                        merge(&mut p.meta, json!({ "overlays": over }));
                    }
                    merge(
                        &mut p.meta,
                        json!({ "t": p.t.clock_short(), "t_s": p.t.as_secs_f64(), "frame": frame }),
                    );
                    merge(&mut p.meta, src);
                }
                let (pw, ph) = fit_size(project.settings.width, project.settings.height, 640, 640);
                let title = format!(
                    "timeline rev {} {}-{} {mode}",
                    self.rev(),
                    from.clock_short(),
                    to.clock_short()
                );
                (path, pw, ph, origin, None, title)
            }
        };
        // 3. Extract (cached per source frame) and compose.
        let single = mode == "frames";
        let n = picks.len() as u32;
        let default_w = if single {
            960
        } else if n <= 6 {
            400
        } else if n <= 12 {
            320
        } else if n <= 24 {
            240
        } else {
            160
        };
        let max_w = if single || colour { 1280 } else { 640 };
        let want = match colour {
            true => req.size.unwrap_or(640),
            false => req.size.unwrap_or(default_w),
        }
        .clamp(96, max_w);
        let (w, h) = fit_size(dw, dh, want, want);
        let times: Vec<Time> = picks.iter().map(|p| origin.saturating_add(p.t)).collect();
        // Source frames are converted as renders convert them (the preview render is BT.709
        // and tagged, so it needs nothing); a proxy is converted already and is read when the
        // frames fit into it.
        let proxy = source.as_ref().and_then(|(fp, _)| {
            let p = self.cache().media_path(fp).join(format!(
                "proxy-v{}.mp4",
                cinecut_media::proxy::PROXY_VERSION
            ));
            let (pw, ph) = cinecut_media::proxy::proxy_size((dw, dh));
            (p.is_file() && w <= pw && h <= ph).then_some(p)
        });
        let asset = source.as_ref().and_then(|(fp, _)| {
            let project = std::sync::Arc::clone(self.session_project());
            (project.assets.values())
                .find(|a| &a.fingerprint == fp)
                .cloned()
        });
        // A source whose time base is coarse is found on its clock, and its proxy on its own
        // (D58); a proxy whose clock cannot be learnt is passed by.
        let coarse = match &asset {
            Some(a) => self.clock_of(a, cancel)?.filter(Clock::coarse),
            None => None,
        };
        let (proxy, clock) = match (proxy, &asset, coarse) {
            (Some(p), Some(a), Some(_)) => match self.proxy_clock(a, &p, cancel) {
                Ok(c) => (Some(p), Some(c)),
                Err(_) => (None, coarse),
            },
            (None, _, c) => (None, c),
            (p, _, _) => (p, None),
        };
        // A source FFmpeg does not seek exactly is read as its entries say.
        let entries = match (&proxy, &asset) {
            (None, Some(a)) => self.entries_of(a, cancel)?,
            _ => None,
        };
        let (file, look, look_key) = match (&proxy, &source, self.backend()) {
            (Some(p), _, _) => (
                p.clone(),
                decode::Look::default(),
                if clock.is_some() {
                    PROXY_FRAMES_ON_CLOCK
                } else {
                    PROXY_FRAMES
                },
            ),
            (None, Some((_, picture)), Some(b)) => {
                let l = decode::Look::of(b, picture);
                let reading = match (&entries, &asset) {
                    (Some(_), Some(a)) => cinecut_media::entry::reading(&a.media.container),
                    _ => 0,
                };
                let k = source_frames(l.key(), reading, clock.is_some());
                (file, l, k)
            }
            _ => (file, decode::Look::default(), 0),
        };
        let fingerprint = source.as_ref().map(|(fp, _)| fp);
        let mut frames: Vec<Option<Image>> = times
            .iter()
            .map(|t| fingerprint.and_then(|fp| self.cache().frame(fp, *t, w, h, look_key)))
            .collect();
        if let Some(files) = &per_pick {
            // One-frame renders: each file holds just its pick.
            let backend = self.backend().ok_or("media backend unavailable")?.clone();
            for (k, f) in files.iter().enumerate() {
                let img = decode::extract_source_frames(
                    &backend,
                    f,
                    (None, None),
                    &[Time::ZERO],
                    w,
                    h,
                    &decode::Look::default(),
                    cancel,
                )
                .into_iter()
                .next()
                .ok_or("no frame")?
                .map_err(|e| format!("frame at {}: {e}", picks[k].t.clock_short()))?;
                frames[k] = Some(img);
            }
        }
        if let Subject::Still { path, .. } = subject {
            let backend = self.backend().ok_or("media backend unavailable")?.clone();
            // Read at the size shown: the stage of the progress that prepares pictures (D64).
            cancel.progress().named("preparing pictures").start();
            let still = cinecut_media::still::read(&backend, path, Some((w, h)), cancel)
                .map_err(|e| e.to_string())?;
            let img = over_grey(&still);
            for f in frames.iter_mut() {
                *f = Some(img.clone());
            }
        }
        if let Subject::Drawn {
            id,
            label,
            paint,
            neutral,
            ..
        } = subject
        {
            let ns: Vec<i64> = picks
                .iter()
                .map(|p| fps.time_to_frames_floor(p.t))
                .collect();
            // A drawing that shows clips is drawn over their footage, decoded as renders do.
            let images = if paint.clips.is_empty() || id.starts_with("effect:") {
                self.draw_drawn(paint, &ns, (w, h), *neutral)?
            } else if label != id {
                self.painted_frames(label, true, None, &ns, (w, h), cancel)?
                    .0
            } else {
                let clips: Vec<&str> = (self.project().clips.values())
                    .filter(|c| &c.asset == id)
                    .map(|c| c.id.as_str())
                    .collect();
                // Shown clips are drawn as a clip of the drawing has them: watch one.
                return Err(match clips.first() {
                    Some(first) => format!(
                        "drawing '{id}' shows clips, so it is watched as a clip of it: target=\"{first}\" (its clips: {})",
                        clips.join(", ")
                    ),
                    None => format!(
                        "drawing '{id}' shows clips, so it is watched as a clip of it, and it has none: name one, x = {id} | trim(0s), then target=\"x\""
                    ),
                });
            };
            for (k, img) in images.into_iter().enumerate() {
                frames[k] = Some(img);
            }
        }
        if let Subject::Painted {
            id, frames: total, ..
        } = subject
        {
            let ns: Vec<i64> = picks
                .iter()
                .map(|p| fps.time_to_frames_floor(p.t))
                .collect();
            if let Some(n) = ns.iter().find(|&&n| n < 0 || n >= *total) {
                return Err(format!(
                    "{} is outside clip '{id}' (it lasts {})",
                    fps.frames_to_time(*n).clock_short(),
                    fps.frames_to_time(*total).clock_short()
                ));
            }
            let Subject::Painted {
                asset,
                overlay,
                display,
                crop,
                ..
            } = subject
            else {
                return Err("not a clip with effects".into());
            };
            let proxy = Some((asset.as_str(), *display, *crop));
            let (images, proxy) = self.painted_frames(id, *overlay, proxy, &ns, (w, h), cancel)?;
            for (k, img) in images.into_iter().enumerate() {
                frames[k] = Some(img);
            }
            if proxy {
                notes.push("read from its proxy, as previews read it".into());
            }
        }
        let missing: Vec<usize> = (0..frames.len()).filter(|i| frames[*i].is_none()).collect();
        if !missing.is_empty() {
            let backend = self.backend().ok_or("media backend unavailable")?.clone();
            let want_times: Vec<Time> = missing.iter().map(|i| times[*i]).collect();
            let got = decode::extract_source_frames(
                &backend,
                &file,
                (entries.as_deref(), clock.as_ref()),
                &want_times,
                w,
                h,
                &look,
                cancel,
            );
            for (k, r) in missing.iter().zip(got) {
                match r {
                    Ok(img) => {
                        if let Some(fp) = fingerprint {
                            self.cache().put_frame(fp, times[*k], look_key, &img);
                        }
                        frames[*k] = Some(img);
                    }
                    Err(e) => return Err(format!("frame at {}: {e}", times[*k].clock_short())),
                }
            }
        }
        if colour {
            let mut lines = vec![title.clone()];
            lines.extend(notes);
            lines.push(self.measured_line(subject, (w, h)));
            let mut meta = Vec::new();
            for (i, (p, img)) in picks.iter().zip(frames).enumerate() {
                let Some(tones) = img.as_ref().and_then(cinecut_perception::colour::measure) else {
                    continue;
                };
                let three = |v: [f64; 3]| format!("{:.1}/{:.1}/{:.1}", v[0], v[1], v[2]);
                let pct = |v: [f64; 3]| {
                    format!(
                        "{:.1}/{:.1}/{:.1}%",
                        v[0] * 100.0,
                        v[1] * 100.0,
                        v[2] * 100.0
                    )
                };
                lines.push(format!(
                    "#{} {}{} | dark {} mid {} bright {} | at 0 {} at 255 {}",
                    i + 1,
                    p.label,
                    p.sub
                        .as_ref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default(),
                    three(tones.dark),
                    three(tones.mid),
                    three(tones.bright),
                    pct(tones.clipped_low),
                    pct(tones.clipped_high)
                ));
                let mut m = p.meta.clone();
                merge(&mut m, json!({ "i": i + 1, "colour": tones }));
                meta.push(m);
            }
            if let Some(note) = analysis_note {
                lines.push(note);
            }
            lines.extend(heavy_hint);
            return Ok(Reply {
                ok: true,
                text: lines.join("\n"),
                images: Vec::new(),
                data: json!({
                    "target": req.target,
                    "mode": mode,
                    "measured": measured_kind(subject),
                    "size": [w, h],
                    "frames": meta,
                }),
            });
        }
        for (img, (draw, word)) in frames.iter_mut().zip(&follow_draw) {
            if let Some(img) = img {
                draw_follow(img, draw, *word);
            }
        }
        let mut lines = vec![title.clone()];
        lines.extend(notes);
        let mut meta = Vec::new();
        let mut images = Vec::new();
        let mut tiles: Vec<Tile> = Vec::new();
        for (i, (p, img)) in picks.iter().zip(frames).enumerate() {
            let Some(img) = img else { continue };
            let label = format!("#{} {}", i + 1, p.label);
            lines.push(format!(
                "{label}{}",
                p.sub
                    .as_ref()
                    .map(|s| format!(" | {s}"))
                    .unwrap_or_default()
            ));
            let mut m = p.meta.clone();
            merge(&mut m, json!({ "i": i + 1 }));
            meta.push(m);
            if single {
                let mut big = img;
                let caption = format!(
                    "{label}{}",
                    p.sub.as_ref().map(|s| format!(" {s}")).unwrap_or_default()
                );
                big.label(6, 6, &caption, 2, ACCENT, [0, 0, 0]);
                images.push(encode_image(&big, fmt)?);
            } else {
                tiles.push(Tile {
                    image: img,
                    label,
                    sub: p.sub.clone(),
                    accent: None,
                });
            }
        }
        if !single {
            let cols = auto_cols(tiles.len(), w, h, SHEET_MAX_W);
            let sheet = contact_sheet(&title, &tiles, cols);
            images.push(encode_image(&sheet, fmt)?);
        }
        if let Some(note) = analysis_note {
            lines.push(note);
        }
        lines.extend(heavy_hint);
        let mut data = json!({ "target": req.target, "mode": mode, "frames": meta });
        if !follow_data.is_null() {
            data["follow"] = follow_data;
        }
        Ok(Reply {
            ok: true,
            text: lines.join("\n"),
            images,
            data,
        })
    }

    /// Which picture `mode=colour` measured, in words (D72).
    fn measured_line(&self, subject: &Subject, (w, h): (u32, u32)) -> String {
        let p = self.project();
        let what = match subject {
            Subject::Source {
                id, label, follow, ..
            } if label != id && !follow => format!(
                "the source of clip {label} as renders convert it (BT.709), before its grade and the frame's; target=\"timeline\" measures the film"
            ),
            Subject::Source { .. } => {
                "the source as renders convert it (BT.709), before any grade".to_string()
            }
            Subject::Painted { id, overlay, .. } => format!(
                "clip {id} with its effects{}, before the frame's grade and the timeline's scale, position, opacity and fades{}",
                if p.clips.get(id).is_some_and(|c| c.look.is_some()) {
                    " and its grade"
                } else {
                    ""
                },
                if *overlay {
                    "; grey around it and where it is transparent"
                } else {
                    ""
                }
            ),
            Subject::Drawn { .. } => {
                "the drawing as drawn, grey where it is transparent".to_string()
            }
            Subject::Still { .. } => {
                "the picture in sRGB, grey where it is transparent, before any grade".to_string()
            }
            Subject::Timeline => {
                "the preview render of the film (H.264 4:2:0, at most 640 px): every grade is in it"
                    .to_string()
            }
        };
        format!(
            "measured at {w}x{h}: {what}. Per frame, in levels of 0..255: mean R/G/B of the darkest tenth, the middle tenth and the brightest tenth by luma, then the share of pixels at 0 and at 255 in R/G/B"
        )
    }

    /// Clip frames `ns` of a drawing at `size`, drawn as renders draw them (through the
    /// planes of a render, with alpha), on neutral grey where they are transparent. `neutral`:
    /// the neutral picture is the clip's own. The clips a definition shows are neutral pictures
    /// of their own colours ([`NEUTRAL_TINTS`]).
    fn draw_drawn(
        &mut self,
        paint: &Paint,
        ns: &[i64],
        (w, h): (u32, u32),
        neutral: bool,
    ) -> Result<Vec<Image>, String> {
        let own = neutral.then(|| neutral_picture(w, h));
        let picture = own.as_deref().map(|yuv| Picture {
            w,
            h,
            yuv,
            alpha: true,
            inside: Rect { x: 0, y: 0, w, h },
        });
        let tinted: Vec<Vec<u8>> = (0..paint.shown_footage().len())
            .map(|k| neutral_input(w, h, NEUTRAL_TINTS[k % NEUTRAL_TINTS.len()].1))
            .collect();
        let shown: Vec<Picture> = (tinted.iter())
            .map(|yuv| Picture {
                w,
                h,
                yuv,
                alpha: false,
                inside: Rect { x: 0, y: 0, w, h },
            })
            .collect();
        let n = ns.len();
        let none = Default::default();
        self.draw_frames(
            paint,
            ns,
            (w, h),
            true,
            &vec![picture; n],
            &vec![shown; n],
            &none,
        )
    }

    /// Clip frames `ns` of clip `id` with effects at `size` (`overlay`: as on V2, with alpha): its
    /// own picture and those of the clips its effects show as a render hands them to its effects
    /// (`pictures`, from a plan of the clip alone), drawn by them. Frames are decoded in one run
    /// per group of nearby frames, or in one run from the clip's in point when decoding some
    /// footage cannot start near a frame (`Seek::Start`); with `proxy` (its asset, display size
    /// and crop) from proxies when the frames fit into the clip's (then the second value is true).
    fn painted_frames(
        &mut self,
        id: &str,
        overlay: bool,
        proxy: Option<(&str, (u32, u32), [f64; 4])>,
        ns: &[i64],
        (w, h): (u32, u32),
        cancel: &CancelToken,
    ) -> Result<(Vec<Image>, bool), String> {
        let backend = self.backend().ok_or("media backend unavailable")?.clone();
        let project = std::sync::Arc::clone(self.session_project());
        let fps = project.settings.fps;
        let seekable = (project.clips.get(id))
            .and_then(|c| paint_of(&project, c))
            .is_some_and(|p| {
                let shown = p.shown_footage();
                (p.inputs.iter())
                    .chain(shown.iter().flat_map(|s| &s.paint.inputs))
                    .all(|i| i.seek != Seek::Start)
            });
        let proxy = proxy.is_some_and(|(asset, display, crop)| {
            (project.assets.get(asset)).is_some_and(|a| self.proxy_of(a).is_some())
                && proxy_fits(display, crop, (w, h))
        });
        let gap = fps.time_to_frames_round(Time::from_secs(PICTURE_GAP_SECONDS));
        let mut out: Vec<Option<Image>> = (0..ns.len()).map(|_| None).collect();
        for (lo, hi) in frame_ranges(ns, seekable, gap) {
            let at: Vec<usize> = (0..ns.len())
                .filter(|&k| ns[k] >= lo && ns[k] < hi)
                .collect();
            let want: Vec<i64> = at.iter().map(|&k| ns[k]).collect();
            let mut plan = clip_alone(&project, id, overlay, (lo, hi)).map_err(|d| {
                (d.iter().map(|d| d.message.as_str()))
                    .collect::<Vec<_>>()
                    .join("; ")
            })?;
            // The copies of its pictures first, against what drawing these frames costs.
            let rest = cinecut_media::render::cost::estimate_all(
                &plan,
                cinecut_media::render::Profile::Preview,
            );
            let cancel = &self.prepare_stills_first(&project, &plan, rest, cancel)?;
            self.give_sources(&project, &mut plan, cancel)?;
            if proxy {
                self.use_proxies(&project, &mut plan, cancel);
            }
            let pictures =
                cinecut_media::pictures::pictures(&backend, &plan, (w, h), &want, cancel)
                    .map_err(|e| e.to_string())?;
            let paint = (plan.paints().next().cloned()).ok_or("the clip has no effects")?;
            let under: Vec<Option<Picture>> = (0..want.len())
                .map(|k| {
                    pictures.frames.get(k).map(|yuv| Picture {
                        w,
                        h,
                        yuv,
                        alpha: pictures.alpha,
                        inside: pictures.inside,
                    })
                })
                .collect();
            let shown: Vec<Vec<Picture>> = (0..want.len())
                .map(|k| {
                    (pictures.shown.iter())
                        .filter_map(|(inside, frames)| {
                            Some(Picture {
                                w,
                                h,
                                yuv: frames.get(k)?,
                                alpha: false,
                                inside: *inside,
                            })
                        })
                        .collect()
                })
                .collect();
            let images = self.draw_frames(
                &paint,
                &want,
                (w, h),
                pictures.alpha,
                &under,
                &shown,
                &plan.stills,
            )?;
            for (k, img) in at.into_iter().zip(images) {
                out[k] = Some(img);
            }
        }
        let images = (out.into_iter())
            .map(|i| i.ok_or("a frame was not drawn"))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((images, proxy))
    }

    /// Frames `ns` of `paint` at `size` through the renders' painter, each over its picture in
    /// `under` (planes with alpha when `alpha`) with the pictures of the clips it shows in
    /// `shown`, on neutral grey where they are transparent.
    #[allow(clippy::too_many_arguments)]
    fn draw_frames(
        &mut self,
        paint: &Paint,
        ns: &[i64],
        (w, h): (u32, u32),
        alpha: bool,
        under: &[Option<Picture>],
        shown: &[Vec<Picture>],
        stills: &std::collections::BTreeMap<String, cinecut_model::plan::PreparedStill>,
    ) -> Result<Vec<Image>, String> {
        let prepared = self.shelf.prepare(&self.fs, &self.base_dir, [paint])?;
        let painters = crate::fx::FxPainters::new(prepared, stills.clone());
        let painter = painters.painter(paint, (w, h), alpha)?;
        let mut planes = vec![0u8; frame_len((w, h), alpha)];
        let mut canvas = cinecut_effects::Canvas::new(w, h);
        let mut out = Vec::with_capacity(ns.len());
        for (k, &n) in ns.iter().enumerate() {
            let others = shown.get(k).map_or(&[][..], |s| &s[..]);
            painter
                .paint(n, under.get(k).copied().flatten(), others, &mut planes)
                .map_err(|e| format!("frame {n}: {e}"))?;
            let p = cinecut_effects::Planes {
                w,
                h,
                data: &planes,
                alpha,
            };
            cinecut_effects::yuv::to_rgba(&p, cinecut_effects::Rect::full(w, h), &mut canvas)?;
            // Premultiplied: what is left of the backdrop shows through.
            let rgb: Vec<u8> = canvas
                .px
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|c| {
                    let rest = u16::from(255 - c[3]) * u16::from(BACKDROP);
                    let back = ((rest + 127) / 255) as u8;
                    [
                        c[0].saturating_add(back),
                        c[1].saturating_add(back),
                        c[2].saturating_add(back),
                    ]
                })
                .collect();
            out.push(Image::from_rgb(w, h, rgb).ok_or("a drawn frame of the wrong size")?);
        }
        Ok(out)
    }

    fn watch_audio(
        &mut self,
        req: &WatchReq,
        subject: &Subject,
        from: Time,
        to: Time,
        fmt: Format,
        cancel: &CancelToken,
    ) -> Result<Reply, String> {
        let (analysis, origin, title, note) = match subject {
            Subject::Drawn { id, label, .. } => {
                return Err(format!("'{label}' is {} and has no sound", drawn_kind(id)));
            }
            Subject::Painted { id, .. } => {
                return Err(format!("'{id}' is heard as its source"));
            }
            Subject::Still { id, .. } => {
                return Err(format!("'{id}' is a picture and has no sound"));
            }
            Subject::Source {
                id,
                label,
                fingerprint,
                origin,
                ..
            } => {
                let mut note = None;
                let asset = self.project().assets[id].clone();
                let sound = self.sound_key_of(&asset, cancel);
                if self.cache().audio(fingerprint, sound).is_none() {
                    if asset.media.audio.is_none() {
                        return Err(format!("'{id}' has no audio stream"));
                    }
                    note = Some(self.analyze(id, cancel)?);
                }
                let a = self
                    .cache()
                    .audio(fingerprint, sound)
                    .ok_or("audio analysis unavailable")?;
                (a, *origin, format!("{label} audio"), note)
            }
            Subject::Timeline => {
                // The mix of the requested range only.
                let total = self.project().total_frames();
                let fps = self.project().settings.fps;
                let a = fps.frame_named(from).clamp(0, (total - 1).max(0));
                let b = (fps.frame_named(to) + 1).clamp(a + 1, total.max(a + 1));
                let range = (a > 0 || b < total).then_some((a, b));
                let shift = fps.frames_to_time(range.map_or(0, |r| r.0));
                let len = fps.frames_to_time(range.map_or(total, |r| r.1 - r.0));
                let (path, rendered) = self.ensure_preview(range, cancel)?;
                let fp = cinecut_media::probe::fingerprint(&path).map_err(|e| e.to_string())?;
                // A render of the engine's own: its sound starts with its container.
                let a = match self.cache().audio(&fp, "") {
                    Some(a) => a,
                    None => {
                        let backend = self.backend().ok_or("media backend unavailable")?.clone();
                        let p = self.project();
                        let a = decode::analyze_audio(
                            &backend,
                            &path,
                            None,
                            p.settings.sample_rate,
                            2,
                            len,
                            cancel,
                        )
                        .map_err(|e| e.to_string())?;
                        self.cache().put_audio(&fp, "", &a)?;
                        a
                    }
                };
                (
                    a,
                    Time(-shift.0),
                    format!("timeline rev {} audio (rendered mix)", self.rev()),
                    rendered.then(|| "rendered a preview of the current revision".to_string()),
                )
            }
        };
        let a0 = origin.saturating_add(from);
        let a1 = origin.saturating_add(to);
        // Times are shown on the subject's clock: a range render of the timeline starts at
        // `-origin`.
        let timeline = matches!(subject, Subject::Timeline);
        let shown = |t: Time| {
            if timeline {
                t.saturating_sub(origin)
            } else {
                t
            }
        };
        let width = req.size.unwrap_or(1200).clamp(320, 1600);
        let img = cinecut_perception::audio::waveform(
            &analysis,
            a0,
            a1,
            width,
            260,
            &format!(
                "{title} {}-{}",
                shown(a0).clock_short(),
                shown(a1).clock_short()
            ),
        );
        let (peak, rms, clipped) = analysis.range_levels(a0, a1);
        let silences = analysis.silence_in(a0, a1);
        let mut t = format!(
            "{title} {}-{}: peak {peak:.1} dBFS, mean rms {rms:.1} dBFS, file loudness {}{}",
            shown(a0).clock_short(),
            shown(a1).clock_short(),
            analysis
                .lufs
                .map(|l| format!("{l:.1} LUFS"))
                .unwrap_or_else(|| "n/a".into()),
            if clipped > 0 {
                format!(", {clipped} clipped windows")
            } else {
                String::new()
            }
        );
        if silences.is_empty() {
            t.push_str("\nsilence (< -45 dBFS, >= 0.4s): none");
        } else {
            let list: Vec<String> = silences
                .iter()
                .take(20)
                .map(|(s, e)| format!("{}-{}", shown(*s).clock_short(), shown(*e).clock_short()))
                .collect();
            t.push_str(&format!(
                "\nsilence (< -45 dBFS, >= 0.4s): {}{}",
                list.join(" "),
                if silences.len() > 20 { " …" } else { "" }
            ));
        }
        let asset = match subject {
            Subject::Source { id, .. } | Subject::Painted { asset: id, .. } => Some(id.as_str()),
            Subject::Drawn { .. } | Subject::Still { .. } | Subject::Timeline => None,
        };
        t.push('\n');
        t.push_str(&self.watch_transcript(asset, shown(a0), shown(a1)));
        if let Some(n) = note {
            t.push_str(&format!("\n{n}"));
        }
        let data = json!({
            "target": req.target, "mode": "audio", "peak_db": peak, "rms_db": rms, "lufs": analysis.lufs, "clipped_windows": clipped,
            "silence": silences.iter().map(|(s, e)| json!([shown(*s).as_secs_f64(), shown(*e).as_secs_f64()])).collect::<Vec<_>>()
        });
        let img = encode_image(&img, fmt)?;
        Ok(Reply {
            ok: true,
            text: t,
            images: vec![img],
            data,
        })
    }

    pub(crate) fn session_project(&self) -> &std::sync::Arc<Project> {
        self.session.project()
    }
}

/// What `mode=colour` measured, as its data names it: `source` (as renders convert it, before
/// any grade), `clip` (a clip with effects: its picture through them and its own grade), `drawing`,
/// `picture` (a photo in sRGB) or `timeline` (the preview render).
fn measured_kind(subject: &Subject) -> &'static str {
    match subject {
        Subject::Source { .. } => "source",
        Subject::Painted { .. } => "clip",
        Subject::Drawn { .. } => "drawing",
        Subject::Still { .. } => "picture",
        Subject::Timeline => "timeline",
    }
}

fn merge(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                d.insert(k, v);
            }
        }
        (d, s) if !s.is_null() => *d = s,
        _ => {}
    }
}

fn encode_image(img: &Image, fmt: Format) -> Result<ImageOut, String> {
    let data = encode::encode(img, fmt, 82)?;
    Ok(ImageOut {
        mime: fmt.mime(),
        data,
        width: img.w,
        height: img.h,
    })
}

/// The colours of the neutral pictures of the clips a definition shows, in the order it shows
/// them (`Effect::inputs`), and their chroma (Cb, Cr).
const NEUTRAL_TINTS: [(&str, (u8, u8)); 4] = [
    ("orange", (98, 168)),
    ("blue", (168, 98)),
    ("green", (98, 98)),
    ("magenta", (168, 168)),
];

/// A neutral picture of a clip that a definition shows: `w` x `h`, yuv420p, the squares of the
/// own neutral picture (smaller) in colour `(cb, cr)`.
fn neutral_input(w: u32, h: u32, (cb, cr): (u8, u8)) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let side = (hu / 6).max(1);
    let mut data = Vec::with_capacity(cinecut_effects::yuv::frame_len(w, h, false));
    for y in 0..hu {
        data.extend((0..wu).map(|x| NEUTRAL[(x / side + y / side) % 2]));
    }
    let chroma = wu.div_ceil(2) * hu.div_ceil(2);
    data.resize(data.len() + chroma, cb);
    data.resize(data.len() + chroma, cr);
    data
}

/// The neutral picture of `w` x `h`, yuva420p: two greys in squares, opaque.
fn neutral_picture(w: u32, h: u32) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let side = (hu / 9).max(1);
    let mut data = Vec::with_capacity(cinecut_effects::yuv::frame_len(w, h, true));
    for y in 0..hu {
        data.extend((0..wu).map(|x| NEUTRAL[(x / side + y / side) % 2]));
    }
    let chroma = wu.div_ceil(2) * hu.div_ceil(2);
    data.resize(data.len() + 2 * chroma, 128);
    data.resize(data.len() + wu * hu, 255);
    data
}

/// Whether clip `id` is shown as an overlay (on V2..V9), and whose rules it is shown by.
fn placement(p: &Project, id: &str) -> (bool, String) {
    let has = |items: &[Item]| {
        items
            .iter()
            .any(|i| matches!(i, Item::Clip { clip } | Item::Placed { clip, .. } if clip == id))
    };
    if let Some(t) =
        (p.timeline.tracks.iter()).find(|t| overlay_track_number(&t.id).is_some() && has(&t.items))
    {
        return (true, t.id.clone());
    }
    if has(&p.main_track().items) {
        return (false, "V1".into());
    }
    match p.sequences.iter().find(|(_, items)| has(items)) {
        Some((name, _)) => (false, format!("V1, in sequence {name}")),
        None => (false, "V1, not placed".into()),
    }
}

/// Ranges of clip frames `[lo, hi)` to decode for `ns`: one for all when decoding the footage
/// cannot start near a frame (it is decoded from the clip's in point anyway), else one per run of
/// frames at most `gap` apart.
fn frame_ranges(ns: &[i64], seekable: bool, gap: i64) -> Vec<(i64, i64)> {
    let mut sorted = ns.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for n in sorted {
        match out.last_mut() {
            Some(r) if !seekable || n - (r.1 - 1) <= gap => r.1 = n + 1,
            _ => out.push((n, n + 1)),
        }
    }
    out
}

/// Whether a proxy of a source of display size `src` holds the pixels a picture of `size` shows
/// of it, cropped by `crop` (fractions of the left, top, right and bottom) and fitted.
fn proxy_fits(src: (u32, u32), crop: [f64; 4], (w, h): (u32, u32)) -> bool {
    let (pw, ph) = cinecut_media::proxy::proxy_size(src);
    let cw = f64::from(src.0) * (1.0 - crop[0] - crop[2]);
    let ch = f64::from(src.1) * (1.0 - crop[1] - crop[3]);
    if cw <= 0.0 || ch <= 0.0 {
        return false;
    }
    let s = (f64::from(w) / cw).min(f64::from(h) / ch);
    s * f64::from(src.0) <= f64::from(pw) + 0.5 && s * f64::from(src.1) <= f64::from(ph) + 0.5
}

/// What a drawn subject is, for messages: a drawing, or the definition of an effect.
fn drawn_kind(id: &str) -> &'static str {
    if id.starts_with("effect:") {
        "an effect"
    } else {
        "a drawing"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_frames_are_read_again_only_where_reading_changed() {
        // The keys of frames of sources sought and read through entries (D57, D58), converted with
        // exact rounding.
        for (clock, tail) in [(false, ""), (true, ":clock")] {
            let key = |entered: &str| fnv1a64(format!("reads-3:7:{entered}{tail}").as_bytes());
            assert_eq!(source_frames(7, 0, clock), key("false"));
            assert_eq!(source_frames(7, 1, clock), key("true"));
            assert_ne!(source_frames(7, 2, clock), key("true"));
            assert_ne!(source_frames(7, 3, clock), source_frames(7, 2, clock));
        }
    }
}
