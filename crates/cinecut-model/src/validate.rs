//! Structural validation and analysis-free craftsmanship lint.
//!
//! Errors are hard structural problems: strict evaluation rejects any state that has one.
//! Warnings are likely technical problems. Infos are notable facts that may be intentional.
//! Every diagnostic names the affected object and, when it has one, its timeline range.

use crate::effect;
use crate::fx::FxValue;
use crate::project::{
    Item, MAX_VIDEO_TRACK, PlacedKind, Project, TrackKind, Transform, overlay_track_number,
};
use crate::time::Time;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
    Info,
}

impl Severity {
    pub fn tag(self) -> &'static str {
        match self {
            Severity::Error => "ERROR",
            Severity::Warn => "WARN",
            Severity::Info => "INFO",
        }
    }
}

/// Every code a diagnostic may have, with its severity, sorted. Codes are part of the stable
/// interface (docs/API.md): projects name them in `settings.lint.ignore` and clients act on them.
/// `Diagnostic::new` refuses another in debug builds, so the tests catch a code made without
/// being listed here (and in docs/schema/contract.txt).
pub const CODES: &[(&str, Severity)] = &[
    ("ANCHOR_LOST", Severity::Warn),
    ("AUDIO_CLIPPING", Severity::Warn),
    ("AUDIO_OVERLAP", Severity::Error),
    ("AUDIO_PAST_END", Severity::Info),
    ("BAD_DUCK", Severity::Error),
    ("BAD_EFFECT", Severity::Error),
    ("BAD_FADE", Severity::Error),
    ("BAD_FOLLOW", Severity::Error),
    ("BAD_FPS", Severity::Error),
    ("BAD_FREEZE", Severity::Error),
    ("BAD_GAIN", Severity::Error),
    ("BAD_GAP", Severity::Error),
    ("BAD_GRADE", Severity::Error),
    ("BAD_ITEM", Severity::Error),
    ("BAD_KEYS", Severity::Error),
    ("BAD_LEVEL", Severity::Error),
    ("BAD_LOUDNESS", Severity::Error),
    ("BAD_MARKER", Severity::Error),
    ("BAD_PLACEMENT", Severity::Error),
    ("BAD_RANGE", Severity::Error),
    ("BAD_SAMPLE_RATE", Severity::Error),
    ("BAD_SEQUENCE", Severity::Error),
    ("BAD_SIZE", Severity::Error),
    ("BAD_SPEED", Severity::Error),
    ("BAD_SUBTITLES", Severity::Error),
    ("BAD_TITLE", Severity::Error),
    ("BAD_TRACK", Severity::Error),
    ("BAD_TRANSFORM", Severity::Error),
    ("BAD_TRANSITION", Severity::Error),
    ("BLACK_FRAMES", Severity::Warn),
    ("BLURRY_SHOT", Severity::Warn),
    ("CUT_IN_SPEECH", Severity::Warn),
    ("DEFLICKERED", Severity::Info),
    ("EFFECT_EMPTY", Severity::Warn),
    ("EFFECT_UNKNOWN", Severity::Error),
    ("EMPTY_RENDER", Severity::Error),
    ("EMPTY_TIMELINE", Severity::Info),
    ("FLASHING", Severity::Warn),
    ("FOLLOW_CHECK", Severity::Info),
    ("FOLLOW_LOST", Severity::Warn),
    ("FONT_CHANGED", Severity::Warn),
    ("FROZEN_FRAMES", Severity::Warn),
    ("GAP", Severity::Info),
    ("HDR_TONEMAPPED", Severity::Info),
    ("HDR_UNSUPPORTED", Severity::Error),
    ("HEAVY_SOURCE", Severity::Info),
    ("IMAGE_CHANGED", Severity::Warn),
    ("INPUT_HELD", Severity::Info),
    ("LETTERBOX", Severity::Info),
    ("LOUDNESS_OFF_TARGET", Severity::Warn),
    ("LOUD_AUDIO", Severity::Warn),
    ("LUT_CHANGED", Severity::Error),
    ("MARKER_PAST_END", Severity::Info),
    ("MISSING_ASSET", Severity::Error),
    ("MISSING_FONT", Severity::Error),
    ("MISSING_IMAGE", Severity::Error),
    ("MISSING_LUT", Severity::Error),
    ("MISSING_MEDIA", Severity::Error),
    ("NO_AUDIO", Severity::Info),
    ("NO_AUDIO_STREAM", Severity::Error),
    ("NO_FLICKER", Severity::Info),
    ("NO_VIDEO", Severity::Error),
    ("OFF_FRAME", Severity::Warn),
    ("OUT_OF_RANGE", Severity::Error),
    ("OVERLAY_OUTSIDE_FRAME", Severity::Warn),
    ("QUIET_AUDIO", Severity::Warn),
    ("RATE_CONVERSION", Severity::Info),
    ("RENDER_TOO_COMPLEX", Severity::Error),
    ("SHORT_CLIP", Severity::Warn),
    ("SOURCE_CHANGED", Severity::Error),
    ("SUBTITLE_OVERFLOW", Severity::Warn),
    ("SUBTITLE_UNCHECKED", Severity::Info),
    ("SUBTITLE_UNCONFIRMED", Severity::Warn),
    ("TEXT_HEAVY", Severity::Warn),
    ("TEXT_MISSING_GLYPHS", Severity::Warn),
    ("TEXT_OUTSIDE_SAFE_AREA", Severity::Warn),
    ("TEXT_TOO_SMALL", Severity::Warn),
    ("TITLE_PAST_END", Severity::Info),
    ("TOO_MANY_ASSETS", Severity::Error),
    ("TOO_MANY_DRAWINGS", Severity::Error),
    ("TOO_MANY_EFFECTS", Severity::Error),
    ("TOO_MANY_ITEMS", Severity::Error),
    ("TOO_SHORT", Severity::Error),
    ("TRANSITION_TOO_LONG", Severity::Error),
    ("UNKNOWN_CLIP", Severity::Error),
    ("UNKNOWN_SEQUENCE", Severity::Error),
    ("UNKNOWN_TITLE", Severity::Error),
    ("UPSCALED", Severity::Info),
    ("VFR_SOURCE", Severity::Info),
    ("VIDEO_OVERLAP", Severity::Error),
    ("VIDEO_PAST_END", Severity::Info),
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    /// Affected object id (clip, asset, track, setting).
    pub object: String,
    /// Timeline range `[start, end)` when the problem has one.
    pub range: Option<(Time, Time)>,
    pub message: String,
}

impl Diagnostic {
    pub fn new(
        severity: Severity,
        code: &str,
        object: impl Into<String>,
        message: impl Into<String>,
    ) -> Diagnostic {
        debug_assert!(
            CODES.contains(&(code, severity)),
            "diagnostic {code} ({severity:?}) is not in validate::CODES"
        );
        Diagnostic {
            severity,
            code: code.into(),
            object: object.into(),
            range: None,
            message: message.into(),
        }
    }

    pub fn at(mut self, start: Time, end: Time) -> Diagnostic {
        self.range = Some((start, end));
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.severity.tag(), self.code, self.object)?;
        if let Some((a, b)) = self.range {
            write!(f, " [{}..{}]", a.clock_short(), b.clock_short())?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Hard limits that keep evaluation and rendering bounded.
pub const MAX_TIMELINE_ITEMS: usize = 2_000;
/// Footage assets; drawn ones have their own limit (`effect::MAX_DRAWINGS`).
pub const MAX_ASSETS: usize = 500;
/// Accepted loudness targets in LUFS (EBU R128 broadcast is -23, streaming platforms -14..-16).
pub const LOUDNESS_RANGE: (f64, f64) = (-50.0, -5.0);
/// Accepted overlay scales (relative to the source fitted into the frame).
pub const TRANSFORM_SCALE: (f64, f64) = (0.01, 4.0);
/// Accepted playback speeds.
pub const SPEED_RANGE: (f64, f64) = (0.1, 10.0);
/// The longest hold of one freeze.
pub const MAX_FREEZE: Time = Time(3600 * crate::time::FLICKS);

/// What is wrong with a clip's speed keys, if anything: speeds within `SPEED_RANGE` in steps of
/// 0.001, source times inside the asset (of length `len`), increasing, not too many, and a speed
/// factor of 1 beside them (keys replace it).
pub fn speed_keys_problem(c: &crate::project::Clip, asset: &str, len: Time) -> Option<String> {
    use crate::pace::{MAX_KEY_GAP, MAX_SPEED_KEYS};
    let keys = &c.speed_keys;
    if keys.is_empty() {
        return None;
    }
    if !c.speed.is_one() {
        return Some(format!(
            "speed keys replace the speed factor, which must then be 1 (it is {})",
            c.speed
        ));
    }
    if keys.len() > MAX_SPEED_KEYS {
        return Some(format!("at most {MAX_SPEED_KEYS} speed keys per clip"));
    }
    for k in keys {
        let v = k.speed.as_f64();
        if k.steps().is_none() || !(SPEED_RANGE.0..=SPEED_RANGE.1).contains(&v) {
            return Some(format!(
                "speed key {} at {}: speeds must be within {}..{} in steps of 0.001 (a stop is a freeze)",
                k.speed, k.at, SPEED_RANGE.0, SPEED_RANGE.1
            ));
        }
        if k.at.is_negative() || k.at > len {
            return Some(format!(
                "speed key at {} is outside '{asset}' (0..{len}): key times are source times, like trim's (the clip plays {}..{})",
                k.at, c.src_in, c.src_out
            ));
        }
    }
    if let Some(w) = keys
        .windows(2)
        .find(|w| w[1].at <= w[0].at || w[1].at.saturating_sub(w[0].at) > MAX_KEY_GAP)
    {
        return Some(if w[1].at <= w[0].at {
            format!(
                "speed key times must increase ({} then {})",
                w[0].at, w[1].at
            )
        } else {
            format!(
                "speed keys {} and {} are more than 24 h apart",
                w[0].at, w[1].at
            )
        });
    }
    None
}

/// What is wrong with a clip's freezes, if anything: holds within 0..1 h, source times inside
/// the asset (of length `len`), not too many.
pub fn freezes_problem(c: &crate::project::Clip, asset: &str, len: Time) -> Option<String> {
    use crate::pace::MAX_FREEZES;
    if c.freezes.len() > MAX_FREEZES {
        return Some(format!("at most {MAX_FREEZES} freezes per clip"));
    }
    for f in &c.freezes {
        if f.dur.is_negative() || f.dur > MAX_FREEZE {
            return Some(format!("freeze dur {} must be within 0s..1h", f.dur));
        }
        if let Some(at) = f.at.filter(|at| at.is_negative() || *at > len) {
            return Some(format!(
                "freeze at {at} is outside '{asset}' (0..{len}): freeze times are source times, like trim's (the clip plays {}..{})",
                c.src_in, c.src_out
            ));
        }
    }
    None
}

/// `BAD_GRADE` for a grade value or LUT mix outside its range, a gain not above its lift or a
/// curve that is not rising points within 0..1.
fn bad_look(look: Option<&crate::look::Look>, object: &str) -> Option<Diagnostic> {
    let look = look?;
    let msg = if let Some((name, v, range)) = look.grade.invalid() {
        format!("grade {name}={v} must be within {range}")
    } else if let Some((_, msg)) = look.grade.fault() {
        format!("grade: {msg}")
    } else {
        let l = look
            .lut
            .as_ref()
            .filter(|l| !(0.0..=1.0).contains(&l.mix))?;
        format!("lut mix={} must be within 0..1", l.mix)
    };
    Some(Diagnostic::new(Severity::Error, "BAD_GRADE", object, msg))
}

/// Structural errors plus analysis-free warnings and infos, with the lint policy applied.
/// Share of a film (one minute or longer) with text on screen above which `TEXT_HEAVY` warns.
pub const TEXT_HEAVY_SHARE: f64 = 0.3;

/// Where black shows around a V1 clip's picture placed by its transform (`LETTERBOX`, from the
/// rect drawn at every frame), and when none of the picture shows (`OFF_FRAME`); with
/// `UPSCALED` when its zoom shows the source enlarged. Nothing for a clip without a transform.
fn v1_placement(
    p: &Project,
    c: &crate::project::Clip,
    frames: i64,
    (start, end): (Time, Time),
    out: &mut Vec<Diagnostic>,
) {
    if c.transform.is_none() && !c.keys.animates_picture() {
        return;
    }
    let s = &p.settings;
    let frame = (s.width, s.height);
    let Some(src) = p.source_size(c) else {
        return;
    };
    let keyed = !(c.keys.scale.is_empty() && c.keys.pos.is_empty());
    let n = if keyed { frames.max(1) } else { 1 };
    let rects: Vec<(i64, crate::project::OverlayRect)> = (0..n)
        .filter_map(|k| {
            let t = c.transform_at(s.fps.frames_to_time(k)).unwrap_or_default();
            Some((k, t.rect(src, frame)?))
        })
        .collect();
    let at = |k: i64| match keyed {
        true => format!(" at +{}", s.fps.frames_to_time(k).short()),
        false => String::new(),
    };
    let size = |r: &crate::project::OverlayRect| format!("{}x{} at ({}, {})", r.w, r.h, r.x, r.y);
    if let Some((k, r)) = rects.iter().find(|(_, r)| !r.visible_in(frame)) {
        out.push(
            Diagnostic::new(
                Severity::Warn,
                "OFF_FRAME",
                c.id.clone(),
                format!(
                    "picture{} {} lies wholly outside the {}x{} frame: only black shows",
                    at(*k),
                    size(r),
                    frame.0,
                    frame.1
                ),
            )
            .at(start, end),
        );
    } else if let Some((k, r)) = rects.iter().find(|(_, r)| !covers(r, frame)) {
        let (fw, fh) = (i64::from(frame.0), i64::from(frame.1));
        let sides: Vec<&str> = [
            (r.x > 0, "left"),
            (r.y > 0, "top"),
            (r.x + i64::from(r.w) < fw, "right"),
            (r.y + i64::from(r.h) < fh, "bottom"),
        ]
        .into_iter()
        .filter_map(|(b, side)| b.then_some(side))
        .collect();
        out.push(
            Diagnostic::new(
                Severity::Info,
                "LETTERBOX",
                c.id.clone(),
                format!(
                    "picture{} {} leaves black at the {} of the {}x{} frame{}",
                    at(*k),
                    size(r),
                    sides.join(", "),
                    frame.0,
                    frame.1,
                    if c.fx.is_empty() {
                        ""
                    } else {
                        " unless its effects fill it"
                    }
                ),
            )
            .at(start, end),
        );
    }
    out.extend(upscaled(p, c, frame).map(|d| d.at(start, end)));
}

/// True when the picture covers the whole frame.
fn covers(r: &crate::project::OverlayRect, (fw, fh): (u32, u32)) -> bool {
    r.x <= 0
        && r.y <= 0
        && r.x + i64::from(r.w) >= i64::from(fw)
        && r.y + i64::from(r.h) >= i64::from(fh)
}

/// A source pixel shown larger than this many frame pixels looks soft.
pub const SHARP_ENLARGEMENT: f64 = 1.5;

/// `UPSCALED` for clip `c` when its transform (its largest scale, its crop, `fill`) shows a source
/// pixel larger than [`SHARP_ENLARGEMENT`] frame pixels and the source fitted as it is would not:
/// the zoom made it soft, not the size of the source. Drawings have no pixels of their own.
fn upscaled(p: &Project, c: &crate::project::Clip, frame: (u32, u32)) -> Option<Diagnostic> {
    let a = p.assets.get(&c.asset).filter(|a| !a.is_drawn())?;
    let t = c.transform.unwrap_or_default();
    let (sw, sh) = p.source_size(c)?;
    let (sw, sh) = (f64::from(sw.max(1)), f64::from(sh.max(1)));
    let [l, top, r, b] = t.crop;
    let cropped = (sw * (1.0 - l - r), sh * (1.0 - top - b));
    if !(cropped.0 > 0.0 && cropped.1 > 0.0) {
        return None;
    }
    let scale = (c.keys.scale.iter().map(|k| k.v)).fold(t.scale, f64::max);
    let base = t.base(cropped, frame);
    let fitted = Transform::default().base((sw, sh), frame);
    let enlarged = base * scale;
    if !(enlarged > SHARP_ENLARGEMENT && fitted <= SHARP_ENLARGEMENT) {
        return None;
    }
    Some(Diagnostic::new(
        Severity::Info,
        "UPSCALED",
        c.id.clone(),
        format!(
            "at scale {} a pixel of '{}' covers {:.1} pixels of the frame; it stays sharp up to scale {}",
            round2(scale),
            a.id,
            enlarged,
            (SHARP_ENLARGEMENT / base * 100.0).floor() / 100.0
        ),
    ))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn validate(p: &Project) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let s = &p.settings;
    let fps = s.fps;

    if s.width < 16
        || s.height < 16
        || s.width > 8192
        || s.height > 8192
        || !s.width.is_multiple_of(2)
        || !s.height.is_multiple_of(2)
    {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_SIZE",
            "settings",
            format!(
                "frame size {}x{} must be even and within 16..8192",
                s.width, s.height
            ),
        ));
    }
    if fps.as_f64() < 1.0 || fps.as_f64() > 240.0 {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_FPS",
            "settings",
            format!("fps {fps} must be within 1..240"),
        ));
    }
    if !(8_000..=192_000).contains(&s.sample_rate) {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_SAMPLE_RATE",
            "settings",
            format!("sample rate {} must be within 8000..192000", s.sample_rate),
        ));
    }
    if let Some(l) = s.loudness
        && (!l.is_finite() || !(LOUDNESS_RANGE.0..=LOUDNESS_RANGE.1).contains(&l))
    {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_LOUDNESS",
            "settings",
            format!(
                "loudness target {l} LUFS must be within {}..{}",
                LOUDNESS_RANGE.0, LOUDNESS_RANGE.1
            ),
        ));
    }
    if let Some(d) = bad_look(s.look.as_ref(), "settings") {
        out.push(d);
    }
    for c in p.clips.values() {
        if let Some(d) = bad_look(c.look.as_deref(), &c.id) {
            out.push(d);
        }
        if let Some(l) = c
            .level
            .filter(|l| !(-60.0..=-5.0).contains(l) || !l.is_finite())
        {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_LEVEL",
                c.id.clone(),
                format!("loudness target {l} LUFS is outside -60..-5"),
            ));
        }
        if let Some(msg) = c.duck.as_ref().and_then(|d| d.invalid()) {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_DUCK",
                c.id.clone(),
                msg,
            ));
        }
    }
    let drawn = p.assets.values().filter(|a| a.is_drawn()).count();
    let footage = p.assets.len() - drawn;
    if footage > MAX_ASSETS {
        out.push(Diagnostic::new(
            Severity::Error,
            "TOO_MANY_ASSETS",
            "project",
            format!("{footage} assets exceed the limit of {MAX_ASSETS}"),
        ));
    }
    if drawn > effect::MAX_DRAWINGS {
        out.push(Diagnostic::new(
            Severity::Error,
            "TOO_MANY_DRAWINGS",
            "project",
            format!(
                "{drawn} drawings exceed the limit of {}",
                effect::MAX_DRAWINGS
            ),
        ));
    }
    effects(p, &mut out);
    inputs(p, &mut out);
    out.extend(crate::follow::lint(p));

    for (ti, track) in p.timeline.tracks.iter().enumerate() {
        if track.kind == TrackKind::Audio && crate::project::audio_track_number(&track.id).is_none()
        {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_TRACK",
                track.id.clone(),
                format!("audio tracks are A2..A{}", crate::project::MAX_AUDIO_TRACK),
            ));
        }
        if ti > 0 && track.kind == TrackKind::Video && overlay_track_number(&track.id).is_none() {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_TRACK",
                track.id.clone(),
                format!("overlay video tracks are V2..V{MAX_VIDEO_TRACK}"),
            ));
        }
        if p.timeline.tracks[..ti].iter().any(|t| t.id == track.id) {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_TRACK",
                track.id.clone(),
                format!("track {} appears twice", track.id),
            ));
        }
        if track.items.len() > MAX_TIMELINE_ITEMS {
            out.push(Diagnostic::new(
                Severity::Error,
                "TOO_MANY_ITEMS",
                track.id.clone(),
                format!(
                    "{} items exceed the limit of {MAX_TIMELINE_ITEMS}",
                    track.items.len()
                ),
            ));
        }
        for item in &track.items {
            let what = match item {
                Item::Clip { .. } => "a magnetic clip",
                Item::Gap { .. } => "a gap",
                Item::Transition { .. } => "a transition",
                Item::Placed { .. } => "a positioned item",
                Item::Title { .. } => "a title",
                Item::Sequence { .. } => "a sequence",
            };
            // V1 is magnetic; overlay video tracks and A2 hold positioned clips.
            let fits = match (track.kind, item) {
                (
                    TrackKind::Video,
                    Item::Clip { .. }
                    | Item::Gap { .. }
                    | Item::Transition { .. }
                    | Item::Sequence { .. },
                ) => ti == 0,
                (TrackKind::Video, Item::Placed { .. }) => ti > 0,
                (TrackKind::Audio, Item::Placed { .. }) | (TrackKind::Text, Item::Title { .. }) => {
                    true
                }
                _ => false,
            };
            let misplaced = (!fits).then_some(what);
            if let Some(what) = misplaced {
                out.push(Diagnostic::new(
                    Severity::Error,
                    "BAD_ITEM",
                    track.id.clone(),
                    format!("track {} cannot hold {what}", track.id),
                ));
            }
            if let Item::Title { title, .. } = item
                && !p.titles.contains_key(title)
            {
                out.push(Diagnostic::new(
                    Severity::Error,
                    "UNKNOWN_TITLE",
                    title.clone(),
                    format!("track {} references a title that does not exist", track.id),
                ));
            }
            match item {
                Item::Clip { clip } | Item::Placed { clip, .. } if !p.clips.contains_key(clip) => {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "UNKNOWN_CLIP",
                        clip.clone(),
                        format!("track {} references a clip that does not exist", track.id),
                    ));
                }
                Item::Placed { clip: id, at } | Item::Title { title: id, at }
                    if at.is_negative() =>
                {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "BAD_PLACEMENT",
                        id.clone(),
                        format!("position {at} on {} is before the timeline start", track.id),
                    ));
                }
                Item::Gap { duration }
                    if duration.0 <= 0 || fps.time_to_frames_round(*duration) < 1 =>
                {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "BAD_GAP",
                        track.id.clone(),
                        format!("gap of {duration} is shorter than one frame"),
                    ));
                }
                _ => {}
            }
        }
    }

    // Sequences: known, not containing themselves, made of V1 items.
    let mut seq_refs: Vec<&str> = p
        .main_track()
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Sequence { sequence } => Some(sequence.as_str()),
            _ => None,
        })
        .collect();
    for (name, items) in &p.sequences {
        let mut bad = |msg: String| {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_SEQUENCE",
                name.clone(),
                msg,
            ))
        };
        if items.is_empty() {
            bad("sequence is empty".into());
        }
        if p.sequence_cycle(name) {
            bad(format!(
                "sequence contains itself or nests deeper than {}",
                crate::project::MAX_SEQUENCE_DEPTH
            ));
        }
        for it in items {
            match it {
                Item::Clip { clip } if !p.clips.contains_key(clip) => {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "UNKNOWN_CLIP",
                        clip.clone(),
                        format!("sequence {name} references a clip that does not exist"),
                    ));
                }
                Item::Clip { .. } | Item::Gap { .. } | Item::Transition { .. } => {}
                Item::Sequence { sequence } => seq_refs.push(sequence),
                Item::Placed { .. } | Item::Title { .. } => {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "BAD_SEQUENCE",
                        name.clone(),
                        "a sequence holds only clips, gaps, dissolves and sequences",
                    ));
                }
            }
        }
    }
    for name in seq_refs {
        if !p.sequences.contains_key(name) {
            out.push(Diagnostic::new(
                Severity::Error,
                "UNKNOWN_SEQUENCE",
                name.to_string(),
                "the timeline references a sequence that does not exist",
            ));
        }
    }

    // V1 with its sequences expanded: what plays.
    let v1: Vec<Item> = p.v1_flat().into_iter().map(|(_, it)| it).collect();
    let on_timeline: BTreeSet<String> = v1
        .iter()
        .filter_map(|i| match i {
            Item::Clip { clip } => Some(clip.clone()),
            _ => None,
        })
        .collect();

    // Transitions on V1: between two clips, at least one frame, and no clip shorter than the
    // dissolves that overlap it.
    let v1 = &v1;
    let trans_frames = |i: usize| match v1.get(i) {
        Some(Item::Transition { duration, .. }) => fps.time_to_frames_round(*duration).max(0),
        _ => 0,
    };
    for (i, item) in v1.iter().enumerate() {
        match item {
            Item::Transition { kind, duration, .. } => {
                let is_clip =
                    |j: Option<usize>| matches!(j.and_then(|j| v1.get(j)), Some(Item::Clip { .. }));
                if !is_clip(i.checked_sub(1)) || !is_clip(Some(i + 1)) {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "BAD_TRANSITION",
                        format!("item{i}"),
                        format!("a {} must sit between two clips on V1", kind.name()),
                    ));
                } else if trans_frames(i) < 1 {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "BAD_TRANSITION",
                        format!("item{i}"),
                        format!("{} of {duration} is shorter than one frame", kind.name()),
                    ));
                }
            }
            Item::Clip { clip } => {
                let (din, dout) = (
                    i.checked_sub(1).map(trans_frames).unwrap_or(0),
                    trans_frames(i + 1),
                );
                if let Some(c) = p.clips.get(clip) {
                    let n = c.frames(fps);
                    if din + dout > n {
                        out.push(Diagnostic::new(
                            Severity::Error,
                            "TRANSITION_TOO_LONG",
                            clip.clone(),
                            format!(
                                "dissolves of {din}f + {dout}f are longer than the clip ({n}f)"
                            ),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    let audio = p.audio_layout();
    let on_audio: BTreeSet<&str> = audio.iter().map(|x| x.clip.as_str()).collect();
    let overlays = p.overlay_layout();
    // Clips shown on any video track: frame-quantized and measured against the video stream.
    let on_video: BTreeSet<String> = on_timeline
        .iter()
        .cloned()
        .chain(overlays.iter().map(|x| x.clip.clone()))
        .collect();

    for c in p.clips.values() {
        let Some(a) = p.assets.get(&c.asset) else {
            out.push(Diagnostic::new(
                Severity::Error,
                "MISSING_ASSET",
                c.id.clone(),
                format!("asset '{}' is not in the project", c.asset),
            ));
            continue;
        };
        if c.src_in.is_negative() {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_RANGE",
                c.id.clone(),
                format!("source in {} is before the start of '{}'", c.src_in, a.id),
            ));
        }
        if c.src_out <= c.src_in {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_RANGE",
                c.id.clone(),
                format!(
                    "source out {} is not after source in {}",
                    c.src_out, c.src_in
                ),
            ));
            continue;
        }
        let sp = c.speed;
        if sp.num == 0 || sp.den == 0 || !(SPEED_RANGE.0..=SPEED_RANGE.1).contains(&sp.as_f64()) {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_SPEED",
                c.id.clone(),
                format!(
                    "speed {}/{} must be within {}..{}",
                    sp.num, sp.den, SPEED_RANGE.0, SPEED_RANGE.1
                ),
            ));
            continue;
        }
        // A picture has no time to play faster or to hold: its length is its source range.
        let still = |what: &str| {
            format!(
                "'{}' is a picture: it has no time to {what}; trim gives its length",
                a.id
            )
        };
        let problems = if a.is_picture() {
            [
                (
                    "BAD_SPEED",
                    (!c.speed.is_one() || !c.speed_keys.is_empty()).then(|| still("speed up")),
                ),
                (
                    "BAD_FREEZE",
                    (!c.freezes.is_empty()).then(|| still("freeze")),
                ),
            ]
        } else {
            [
                ("BAD_SPEED", speed_keys_problem(c, &a.id, a.media.duration)),
                ("BAD_FREEZE", freezes_problem(c, &a.id, a.media.duration)),
            ]
        };
        let mut bad = false;
        for (code, msg) in problems {
            if let Some(msg) = msg {
                out.push(Diagnostic::new(Severity::Error, code, c.id.clone(), msg));
                bad = true;
            }
        }
        if bad {
            continue;
        }
        let frames = c.frames(fps);
        if frames < 1 {
            out.push(Diagnostic::new(
                Severity::Error,
                "TOO_SHORT",
                c.id.clone(),
                format!("{} is shorter than one timeline frame", c.src_len()),
            ));
            continue;
        }
        // Clips used only on audio tracks play their exact source range (no frame
        // quantization) and are measured against the audio stream.
        let audio_only = on_audio.contains(c.id.as_str()) && !on_video.contains(c.id.as_str());
        let pace = c.is_paced().then(|| c.pace(fps));
        let (eff_out, avail, clip_len) = if audio_only {
            (c.src_out, a.audio_duration(), c.timeline_len(fps))
        } else {
            let len = fps.frames_to_time(frames);
            let end = match &pace {
                Some(p) => p.src(len),
                None => c.src_in.saturating_add(c.speed.src(len)),
            };
            (end, a.video_duration(), len)
        };
        // Allow half a timeline frame of quantization slack past the end of the source
        // (renderers hold the last frame to fill it), in source time at the clip's speed.
        let half = Time(fps.frame_duration().0 / 2);
        let slack = match &pace {
            Some(p) => p.src_len_from(eff_out, half),
            None => c.speed.src(half),
        };
        // A picture lasts as long as its range says.
        if eff_out > avail.saturating_add(slack) && !a.is_picture() {
            out.push(Diagnostic::new(
                Severity::Error,
                "OUT_OF_RANGE",
                c.id.clone(),
                format!(
                    "source range {}..{} exceeds '{}' duration {}",
                    c.src_in, eff_out, a.id, avail
                ),
            ));
        }
        if a.media.video.is_none() && on_video.contains(c.id.as_str()) {
            out.push(Diagnostic::new(
                Severity::Error,
                "NO_VIDEO",
                c.id.clone(),
                format!(
                    "asset '{}' has no video stream; video tracks need video",
                    a.id
                ),
            ));
        }
        let mut bad_keys = |msg: String| {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_KEYS",
                c.id.clone(),
                msg,
            ))
        };
        let k = &c.keys;
        for (name, times) in [
            ("volume", k.volume.iter().map(|k| k.at).collect::<Vec<_>>()),
            ("scale", k.scale.iter().map(|k| k.at).collect()),
            ("pos", k.pos.iter().map(|k| k.at).collect()),
            ("opacity", k.opacity.iter().map(|k| k.at).collect()),
        ] {
            if times.iter().any(|t| t.is_negative()) || times.windows(2).any(|w| w[1] <= w[0]) {
                bad_keys(format!(
                    "{name} keys must have increasing times from 0 (clip-local)"
                ));
            }
        }
        let out_of = |vals: Vec<f64>, (lo, hi): (f64, f64)| {
            vals.into_iter().any(|v| !v.is_finite() || v < lo || v > hi)
        };
        let vals = |keys: &[crate::project::Key]| keys.iter().map(|k| k.v).collect::<Vec<_>>();
        if out_of(vals(&k.volume), (-100.0, 40.0)) {
            bad_keys("volume keys must be within -100..40 dB".into());
        }
        if out_of(vals(&k.scale), TRANSFORM_SCALE) {
            bad_keys(format!(
                "scale keys must be within {}..{}",
                TRANSFORM_SCALE.0, TRANSFORM_SCALE.1
            ));
        }
        if out_of(vals(&k.opacity), (0.0, 1.0)) {
            bad_keys("opacity keys must be within 0..1".into());
        }
        if out_of(k.pos.iter().flat_map(|k| [k.x, k.y]).collect(), (-1.0, 2.0)) {
            bad_keys("pos keys must be fractions of the frame (-1..2)".into());
        }
        let spans = k
            .volume
            .iter()
            .chain(&k.scale)
            .chain(&k.opacity)
            .map(|k| k.curve)
            .chain(k.pos.iter().map(|k| k.curve))
            .filter_map(|c| c.span);
        if spans
            .into_iter()
            .any(|(a, b)| !(a.is_finite() && b.is_finite() && 0.0 <= a && a < b && b <= 1.0))
        {
            bad_keys("a key's ease span must be within 0..1, increasing".into());
        }
        if let Some(t) = &c.transform {
            let mut bad = |msg: String| {
                out.push(Diagnostic::new(
                    Severity::Error,
                    "BAD_TRANSFORM",
                    c.id.clone(),
                    msg,
                ))
            };
            if !t.scale.is_finite() || !(TRANSFORM_SCALE.0..=TRANSFORM_SCALE.1).contains(&t.scale) {
                bad(format!(
                    "scale {} must be within {}..{}",
                    t.scale, TRANSFORM_SCALE.0, TRANSFORM_SCALE.1
                ));
            }
            if !(0.0..=1.0).contains(&t.opacity) {
                bad(format!("opacity {} must be within 0..1", t.opacity));
            }
            if !(-1.0..=2.0).contains(&t.x) || !(-1.0..=2.0).contains(&t.y) {
                bad(format!(
                    "position ({}, {}) must be fractions of the frame (-1..2)",
                    t.x, t.y
                ));
            }
            let [l, tp, r, b] = t.crop;
            if t.crop.iter().any(|v| !(0.0..1.0).contains(v)) || l + r >= 1.0 || tp + b >= 1.0 {
                bad(format!(
                    "crop ({l}, {tp}, {r}, {b}) must cut fractions 0..1 of each edge and leave part of the picture"
                ));
            }
        }
        if c.fade_in.is_negative()
            || c.fade_out.is_negative()
            || c.fade_in.saturating_add(c.fade_out) > clip_len
        {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_FADE",
                c.id.clone(),
                format!(
                    "fades {}+{} exceed clip length {}",
                    c.fade_in, c.fade_out, clip_len
                ),
            ));
        }
        if !c.gain_db.is_finite() || c.gain_db > 40.0 || c.gain_db < -100.0 {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_GAIN",
                c.id.clone(),
                format!("gain {} dB must be within -100..40", c.gain_db),
            ));
        }
    }

    // Titles: text, length, size, position, fades; shown past the end of the timeline.
    for t in p.titles.values() {
        let mut bad = |msg: String| {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_TITLE",
                t.id.clone(),
                msg,
            ))
        };
        if t.text.trim().is_empty() {
            bad("title text is empty".into());
        }
        if fps.time_to_frames_round(t.dur) < 1 {
            bad(format!("duration {} is shorter than one frame", t.dur));
        }
        if let Some(msg) = t.style.invalid() {
            bad(msg);
        }
        if let crate::project::TitlePos::At { x, y } = t.pos
            && (!(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y))
        {
            bad(format!(
                "position ({x}, {y}) must be fractions of the frame (0..1)"
            ));
        }
        if t.fade_in.is_negative()
            || t.fade_out.is_negative()
            || t.fade_in.saturating_add(t.fade_out) > t.dur
        {
            bad(format!(
                "fades {}+{} exceed the duration {}",
                t.fade_in, t.fade_out, t.dur
            ));
        }
    }
    if let Some(st) = &p.subtitles {
        if let Some(msg) = st.style.invalid() {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_SUBTITLES",
                "subtitles",
                msg,
            ));
        }
        for (i, c) in st.cues.iter().enumerate() {
            if c.start.is_negative() || c.end <= c.start {
                out.push(
                    Diagnostic::new(
                        Severity::Error,
                        "BAD_SUBTITLES",
                        format!("cue{}", i + 1),
                        format!(
                            "cue {}..{} is empty or before the timeline start",
                            c.start, c.end
                        ),
                    )
                    .at(c.start.max(Time::ZERO), c.end.max(Time::ZERO)),
                );
            }
        }
    }
    let total_frames = p.total_frames();
    for x in p.title_layout() {
        if x.start + x.frames > total_frames {
            let (start, end) = (
                fps.frames_to_time(x.start),
                fps.frames_to_time(x.start + x.frames),
            );
            let total = fps.frames_to_time(total_frames);
            out.push(
                Diagnostic::new(
                    Severity::Info,
                    "TITLE_PAST_END",
                    x.title.clone(),
                    if x.start >= total_frames {
                        format!(
                            "starts after the timeline end {}; it is not shown",
                            total.clock_short()
                        )
                    } else {
                        format!(
                            "runs past the timeline end {}; the rest is not shown",
                            total.clock_short()
                        )
                    },
                )
                .at(start.max(total), end),
            );
        }
    }

    // Positioned audio items: audio source, no overlap within a track, end of timeline.
    let total = p.duration();
    for x in &audio {
        if let Some(a) = p.assets.get(&x.asset).filter(|a| a.media.audio.is_none()) {
            out.push(
                Diagnostic::new(
                    Severity::Error,
                    "NO_AUDIO_STREAM",
                    x.clip.clone(),
                    if a.is_drawn() || a.is_picture() {
                        format!(
                            "'{}' is a {} and has no sound; {} needs audio",
                            x.asset,
                            if a.is_drawn() { "drawing" } else { "picture" },
                            x.track
                        )
                    } else {
                        format!(
                            "asset '{}' has no audio stream; {} needs audio",
                            x.asset, x.track
                        )
                    },
                )
                .at(x.start, x.end),
            );
        }
        if x.end > total {
            let msg = if x.start >= total {
                format!(
                    "starts at {}, after the timeline end {}; it is not heard",
                    x.start.clock_short(),
                    total.clock_short()
                )
            } else {
                format!(
                    "runs past the timeline end {}; the rest is not rendered",
                    total.clock_short()
                )
            };
            out.push(
                Diagnostic::new(Severity::Info, "AUDIO_PAST_END", x.clip.clone(), msg)
                    .at(x.start.max(total), x.end),
            );
        }
    }
    let mut by_track: Vec<&crate::project::PlacedAudio> = audio.iter().collect();
    by_track.sort_by(|a, b| a.track.cmp(&b.track).then(a.start.cmp(&b.start)));
    // Compare each item with the one reaching furthest so far on its track, so a long item
    // is reported against every later item it covers.
    let mut furthest: Option<&crate::project::PlacedAudio> = None;
    for next in by_track {
        let prev = match furthest {
            Some(f) if f.track == next.track => f,
            _ => {
                furthest = Some(next);
                continue;
            }
        };
        if next.end > prev.end {
            furthest = Some(next);
        }
        if next.start < prev.end {
            out.push(
                Diagnostic::new(
                    Severity::Error,
                    "AUDIO_OVERLAP",
                    next.clip.clone(),
                    format!(
                        "overlaps '{}' on {}; items on one audio track must not overlap",
                        prev.clip, next.track
                    ),
                )
                .at(next.start, prev.end.min(next.end)),
            );
        }
    }

    // Markers: a label at a time inside the timeline.
    for m in &p.markers {
        if m.at.is_negative() || m.label.trim().is_empty() {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_MARKER",
                if m.label.is_empty() {
                    "marker"
                } else {
                    m.label.as_str()
                },
                format!("marker at {} needs a label and a time from 0", m.at),
            ));
        } else if fps.time_to_frames_round(m.at) >= total_frames && total_frames > 0 {
            out.push(
                Diagnostic::new(
                    Severity::Info,
                    "MARKER_PAST_END",
                    m.label.clone(),
                    "lies after the timeline end",
                )
                .at(m.at, m.at),
            );
        }
    }

    // Text on screen for much of a film: burned subtitles on every line and many cards.
    let total_time = fps.frames_to_time(total_frames);
    if total_time >= Time::from_secs(60) {
        let mut spans: Vec<(Time, Time)> = p
            .title_layout()
            .iter()
            .map(|t| {
                (
                    fps.frames_to_time(t.start),
                    fps.frames_to_time(t.start + t.frames),
                )
            })
            .collect();
        let cues = p
            .subtitles
            .as_ref()
            .filter(|s| s.burn)
            .map_or(0, |s| s.cues.len());
        if let Some(s) = p.subtitles.as_ref().filter(|s| s.burn) {
            spans.extend(s.cues.iter().map(|c| (c.start, c.end)));
        }
        spans.sort();
        let mut covered = Time::ZERO;
        let mut cur: Option<(Time, Time)> = None;
        for (a, b) in spans {
            cur = match cur {
                Some((x, y)) if a <= y => Some((x, y.max(b))),
                Some((x, y)) => {
                    covered = covered.saturating_add(y.saturating_sub(x));
                    Some((a, b))
                }
                None => Some((a, b)),
            };
        }
        if let Some((x, y)) = cur {
            covered = covered.saturating_add(y.saturating_sub(x));
        }
        let share = covered.as_secs_f64() / total_time.as_secs_f64();
        if share > TEXT_HEAVY_SHARE {
            out.push(Diagnostic::new(
                Severity::Warn,
                "TEXT_HEAVY",
                "timeline",
                format!(
                    "text is on screen for {:.0}% of the film ({cues} burned subtitle cues, {} titles); viewers read instead of watching. Burn subtitles only for lines that are hard to hear (inspect q=transcript marks them) or that the brief asks for, and export kind=subtitles for the rest",
                    share * 100.0,
                    p.titles.len()
                ),
            ));
        }
    }
    // Items that follow a V1 clip which is no longer on V1 stay where they were.
    for (id, a) in &p.anchors {
        if p.clip_edge(&a.clip, a.end).is_none() {
            out.push(Diagnostic::new(
                Severity::Warn,
                "ANCHOR_LOST",
                id.clone(),
                format!(
                    "follows '{}', which is not on V1 any more; it stays where it was (give it a new at=)",
                    a.clip
                ),
            ));
        }
    }

    // Overlay video items: no overlap within a track, end of timeline, inside the frame.
    let frame = (s.width, s.height);
    for (i, x) in overlays.iter().enumerate() {
        let (start, end) = (fps.frames_to_time(x.start), fps.frames_to_time(x.end()));
        if let Some(prev) = overlays[..i]
            .iter()
            .rev()
            .find(|o| o.track == x.track && o.end() > x.start)
        {
            out.push(
                Diagnostic::new(
                    Severity::Error,
                    "VIDEO_OVERLAP",
                    x.clip.clone(),
                    format!(
                        "overlaps '{}' on {}; items on one video track must not overlap",
                        prev.clip, x.track
                    ),
                )
                .at(start, fps.frames_to_time(prev.end().min(x.end()))),
            );
        }
        if x.end() > total_frames {
            let total = fps.frames_to_time(total_frames);
            out.push(
                Diagnostic::new(
                    Severity::Info,
                    "VIDEO_PAST_END",
                    x.clip.clone(),
                    if x.start >= total_frames {
                        format!(
                            "starts after the timeline end {}; it is not shown",
                            total.clock_short()
                        )
                    } else {
                        format!(
                            "runs past the timeline end {}; the rest is not shown",
                            total.clock_short()
                        )
                    },
                )
                .at(start.max(total), end),
            );
        }
        // Linear keys move every edge linearly, so the picture is checked at its start and
        // at every key time inside the item.
        let c = &p.clips[&x.clip];
        // Effects keep the picture where it would be without them (the crop goes first).
        let src = p.source_size(c);
        let len = end.saturating_sub(start);
        let mut times = vec![Time::ZERO];
        times.extend(
            c.keys
                .picture_times()
                .into_iter()
                .filter(|t| *t > Time::ZERO && *t < len),
        );
        let rects: Vec<(Time, crate::project::OverlayRect)> = times
            .iter()
            .filter_map(|&t| {
                let tr = c.transform_at(t).unwrap_or_default();
                Some((t, tr.rect(src?, frame)?))
            })
            .collect();
        out.extend(upscaled(p, c, frame).map(|d| d.at(start, end)));
        if let Some((t, r)) = rects.iter().find(|(_, r)| !r.inside(frame)) {
            out.push(
                Diagnostic::new(
                    Severity::Warn,
                    "OVERLAY_OUTSIDE_FRAME",
                    x.clip.clone(),
                    format!(
                        "picture{} at ({}, {}) size {}x{} {} the {}x{} frame",
                        if rects.len() > 1 {
                            format!(" at +{}", t.short())
                        } else {
                            String::new()
                        },
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        if rects.iter().any(|(_, r)| r.visible_in(frame)) {
                            "extends beyond"
                        } else {
                            "lies wholly outside"
                        },
                        frame.0,
                        frame.1
                    ),
                )
                .at(start, end),
            );
        }
    }

    // Analysis-free lint over the placed timeline.
    let layout = p.layout();
    if layout.is_empty() {
        out.push(Diagnostic::new(
            Severity::Info,
            "EMPTY_TIMELINE",
            "V1",
            "timeline has no items",
        ));
    }
    for placed in &layout {
        let start = fps.frames_to_time(placed.start);
        let end = fps.frames_to_time(placed.end());
        match &placed.kind {
            PlacedKind::Clip { clip, asset, .. } => {
                let len = end.saturating_sub(start);
                if placed.frames >= 1 && len < s.lint.min_clip {
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "SHORT_CLIP",
                            clip.clone(),
                            format!("{len} is shorter than the {} minimum", s.lint.min_clip),
                        )
                        .at(start, end),
                    );
                }
                // A drawing is made at the timeline's size and rate, without sound: nothing
                // here would be news. Nor is the silence of a picture.
                if let Some(a) = p.assets.get(asset).filter(|a| !a.is_drawn()) {
                    if a.media.audio.is_none() && !a.is_picture() {
                        out.push(
                            Diagnostic::new(
                                Severity::Info,
                                "NO_AUDIO",
                                clip.clone(),
                                format!("'{}' has no audio; silence is used", a.id),
                            )
                            .at(start, end),
                        );
                    }
                    if let Some(v) = &a.media.video {
                        if v.rate != fps {
                            out.push(
                                Diagnostic::new(
                                    Severity::Info,
                                    "RATE_CONVERSION",
                                    clip.clone(),
                                    format!("source {} fps is resampled to {fps} fps", v.rate),
                                )
                                .at(start, end),
                            );
                        }
                        if v.vfr {
                            out.push(
                                Diagnostic::new(
                                    Severity::Info,
                                    "VFR_SOURCE",
                                    clip.clone(),
                                    format!(
                                        "'{}' has a variable frame rate; frames are resampled",
                                        a.id
                                    ),
                                )
                                .at(start, end),
                            );
                        }
                        let src_ar = v.display_width as u64 * s.height as u64;
                        let dst_ar = v.display_height as u64 * s.width as u64;
                        // With a transform, where black shows is known (below).
                        let transformed = p
                            .clips
                            .get(clip)
                            .is_some_and(|c| c.transform.is_some() || c.keys.animates_picture());
                        if src_ar.abs_diff(dst_ar) * 100 > dst_ar && !transformed {
                            // Effects may fill the frame: then bars are not certain.
                            let filled = p.clips.get(clip).is_some_and(|c| !c.fx.is_empty());
                            out.push(
                                Diagnostic::new(
                                    Severity::Info,
                                    "LETTERBOX",
                                    clip.clone(),
                                    format!(
                                        "{}x{} source is fitted into {}x{} {}",
                                        v.display_width,
                                        v.display_height,
                                        s.width,
                                        s.height,
                                        if filled {
                                            "with black bars unless its effects or zoom fill the frame"
                                        } else {
                                            "with black bars"
                                        }
                                    ),
                                )
                                .at(start, end),
                            );
                        }
                    }
                }
                if let Some(c) = p.clips.get(clip) {
                    v1_placement(p, c, placed.frames, (start, end), &mut out);
                }
            }
            PlacedKind::Transition { .. } => {}
            PlacedKind::Gap => {
                out.push(
                    Diagnostic::new(
                        Severity::Info,
                        "GAP",
                        format!("item{}", placed.index),
                        "black and silence",
                    )
                    .at(start, end),
                );
            }
        }
    }

    apply_policy(p, &mut out);
    out
}

/// Effect definitions, the effects on clips and the drawings: known, within their limits.
fn effects(p: &Project, out: &mut Vec<Diagnostic>) {
    let err = |code: &str, object: &str, msg: String| {
        Diagnostic::new(Severity::Error, code, object.to_string(), msg)
    };
    if p.effects.len() > effect::MAX_EFFECTS {
        out.push(err(
            "TOO_MANY_EFFECTS",
            "project",
            format!(
                "{} effect definitions exceed the limit of {}",
                p.effects.len(),
                effect::MAX_EFFECTS
            ),
        ));
    }
    let too_long = |what: &str, text: &str| {
        (text.len() > effect::MAX_SOURCE_BYTES).then(|| {
            format!(
                "{what} of {} bytes is longer than {}",
                text.len(),
                effect::MAX_SOURCE_BYTES
            )
        })
    };
    for (name, def) in &p.effects {
        let msg = if def.source.trim().is_empty() {
            Some("the definition is empty".to_string())
        } else {
            too_long("the definition", &def.source).or_else(|| {
                (def.drawings.iter()).find_map(|(f, t)| too_long(&format!("the drawing {f}"), t))
            })
        };
        if let Some(msg) = msg {
            out.push(err("BAD_EFFECT", name, msg));
        }
    }
    let unknown = |object: &str, name: &str| {
        err(
            "EFFECT_UNKNOWN",
            object,
            format!("effect '{name}' is not defined in this project"),
        )
    };
    let bad_args = |args: &BTreeMap<String, FxValue>| {
        (args.iter()).find_map(|(k, v)| effect::bad_value(v).map(|m| format!("{k}: {m}")))
    };
    for c in p.clips.values() {
        if c.fx.len() > effect::MAX_CLIP_EFFECTS {
            out.push(err(
                "TOO_MANY_EFFECTS",
                &c.id,
                format!(
                    "{} effects exceed the limit of {} per clip",
                    c.fx.len(),
                    effect::MAX_CLIP_EFFECTS
                ),
            ));
        }
        for u in &c.fx {
            if !p.effects.contains_key(&u.effect) {
                out.push(unknown(&c.id, &u.effect));
            }
            if let Some(m) = bad_args(&u.args) {
                out.push(err("BAD_EFFECT", &c.id, format!("{}({m})", u.effect)));
            }
            if let Some(part) = u.part
                && (part.offset.is_negative() || part.offset >= part.total)
            {
                out.push(err(
                    "BAD_EFFECT",
                    &c.id,
                    format!(
                        "{} runs from {} of a clip of {}, outside it",
                        u.effect, part.offset, part.total
                    ),
                ));
            }
        }
    }
    for a in p.assets.values() {
        let Some(d) = &a.drawing else {
            continue;
        };
        if let Some(name) = d.effect().filter(|n| !p.effects.contains_key(*n)) {
            out.push(unknown(&a.id, name));
        }
        let msg = match &d.source {
            effect::DrawingSource::Svg { text, .. } => too_long("the template", text),
            effect::DrawingSource::Effect { .. } => None,
        };
        if let Some(m) = msg.or_else(|| bad_args(&d.args)) {
            out.push(err("BAD_EFFECT", &a.id, m));
        }
    }
}

/// The clips effects show and the effects of transitions: known clips with a picture, within the
/// limits (`effect::MAX_CLIP_INPUTS`, `MAX_INPUT_DEPTH`), never showing each other in a circle; a
/// clip drawn by an effect that shows clips plays at normal speed; an info for each shown clip
/// shorter than what shows it (its last frame holds).
fn inputs(p: &Project, out: &mut Vec<Diagnostic>) {
    use crate::project::Clip;
    let err = |code: &str, object: &str, msg: String| {
        Diagnostic::new(Severity::Error, code, object.to_string(), msg)
    };
    let fps = p.settings.fps;
    let who = |c: &Clip, of: Option<usize>| match of.and_then(|i| c.fx.get(i)) {
        Some(u) => format!("{} on clip '{}'", u.effect, c.id),
        None => format!("the drawing of clip '{}'", c.id),
    };
    let pictured = |x: &Clip| {
        p.assets
            .get(&x.asset)
            .is_some_and(|a| a.is_drawn() || a.media.video.is_some())
    };
    let shown = p.shown_clips();
    for c in p.clips.values() {
        let inputs = p.inputs_of(c);
        if inputs.is_empty() {
            continue;
        }
        let mut bad = false;
        for &(of, param, x) in &inputs {
            match p.clips.get(x) {
                None => {
                    bad = true;
                    out.push(err(
                        "UNKNOWN_CLIP",
                        &c.id,
                        format!(
                            "{} shows clip '{x}' ({param}=), which does not exist",
                            who(c, of)
                        ),
                    ));
                }
                Some(xc) if !pictured(xc) => {
                    bad = true;
                    out.push(err(
                        "BAD_EFFECT",
                        &c.id,
                        format!(
                            "{} shows clip '{x}' ({param}=), which is sound only",
                            who(c, of)
                        ),
                    ));
                }
                Some(xc) if shown.contains(c.id.as_str()) => {
                    // What it shows of the input: from `start`, as many frames as the clip has.
                    let (start, what) = match of.and_then(|i| c.fx.get(i)) {
                        Some(u) => (
                            u.part.map_or(0, |pt| fps.time_to_frames_round(pt.offset)),
                            u.effect.as_str(),
                        ),
                        None => (fps.time_to_frames_round(c.src_in), "its drawing"),
                    };
                    let (have, need) = (xc.frames(fps), start + c.frames(fps));
                    if have < need {
                        out.push(Diagnostic::new(
                            Severity::Info,
                            "INPUT_HELD",
                            c.id.clone(),
                            format!(
                                "clip '{x}' ({}) ends {} before {what} on clip '{}' stops showing it; its last frame holds",
                                fps.frames_to_time(have.max(0)),
                                fps.frames_to_time(need - have.max(0)),
                                c.id
                            ),
                        ));
                    }
                }
                Some(_) => {}
            }
        }
        if inputs.iter().any(|(of, _, _)| of.is_none())
            && (c.speed != crate::time::Speed::ONE || c.is_paced())
        {
            out.push(err(
                "BAD_EFFECT",
                &c.id,
                format!(
                    "clip '{}' is drawn by an effect that shows clips, which play at their own pace: it plays at normal speed, without speed keys or freezes",
                    c.id
                ),
            ));
        }
        if bad {
            continue;
        }
        if let Some(m) = nesting(p, c) {
            out.push(err("BAD_EFFECT", &c.id, m));
        }
    }
    let unknown_effect = |object: &str, name: &str| {
        err(
            "EFFECT_UNKNOWN",
            object,
            format!("effect '{name}' is not defined in this project"),
        )
    };
    let main = std::iter::once(("V1".to_string(), &p.main_track().items));
    for (place, items) in main.chain(
        p.sequences
            .iter()
            .map(|(k, v)| (format!("sequence '{k}'"), v)),
    ) {
        for (i, it) in items.iter().enumerate() {
            let Item::Transition {
                effect: Some(u), ..
            } = it
            else {
                continue;
            };
            let object = format!("item{i}");
            if !p.effects.contains_key(&u.effect) {
                out.push(unknown_effect(&object, &u.effect));
            }
            if u.part.is_some() {
                out.push(err(
                    "BAD_EFFECT",
                    &object,
                    format!(
                        "the transition {} on {place} has a part, which only effects on clips have",
                        u.effect
                    ),
                ));
            }
            for (k, v) in &u.args {
                if let Some(m) = effect::bad_value(v) {
                    out.push(err(
                        "BAD_EFFECT",
                        &object,
                        format!("{}({k}: {m})", u.effect),
                    ));
                }
                let Some(x) = v.clip() else { continue };
                match p.clips.get(x) {
                    None => out.push(err(
                        "UNKNOWN_CLIP",
                        &object,
                        format!("the transition {} on {place} shows clip '{x}' ({k}=), which does not exist", u.effect),
                    )),
                    Some(xc) if !pictured(xc) => out.push(err(
                        "BAD_EFFECT",
                        &object,
                        format!("the transition {} on {place} shows clip '{x}' ({k}=), which is sound only", u.effect),
                    )),
                    Some(xc) => {
                        if let Some(m) = nesting(p, xc) {
                            out.push(err("BAD_EFFECT", &object, m));
                        }
                    }
                }
            }
        }
    }
}

/// What is wrong with the clips `c` shows and theirs, all the way down: a circle (with its path),
/// nesting deeper than `effect::MAX_INPUT_DEPTH` (with a path), more than
/// `effect::MAX_CLIP_INPUTS` clips in all (each is a decoder).
fn nesting(p: &Project, c: &crate::project::Clip) -> Option<String> {
    // `done`: clips checked, with the deepest place they were checked from (a clip met deeper has
    // less room below it, so it is checked again).
    fn walk<'a>(
        p: &'a Project,
        id: &'a str,
        stack: &mut Vec<&'a str>,
        done: &mut BTreeMap<&'a str, usize>,
    ) -> Option<String> {
        if let Some(i) = stack.iter().position(|s| *s == id) {
            let mut path = stack[i..].to_vec();
            path.push(id);
            return Some(format!("clips show each other: {}", path.join(" -> ")));
        }
        if stack.len() > effect::MAX_INPUT_DEPTH {
            let mut path = stack.clone();
            path.push(id);
            return Some(format!(
                "shown clips nest deeper than {} levels: {}",
                effect::MAX_INPUT_DEPTH,
                path.join(" -> ")
            ));
        }
        if done.get(id).is_some_and(|&d| stack.len() <= d) {
            return None;
        }
        let c = p.clips.get(id)?;
        stack.push(id);
        for (_, _, x) in p.inputs_of(c) {
            if let Some(k) = p.clips.get_key_value(x).map(|(k, _)| k.as_str())
                && let Some(m) = walk(p, k, stack, done)
            {
                return Some(m);
            }
        }
        stack.pop();
        done.insert(id, stack.len());
        None
    }
    let mut done = BTreeMap::new();
    if let Some(m) = walk(p, &c.id, &mut Vec::new(), &mut done) {
        return Some(m);
    }
    // Every clip reached, besides `c` itself.
    let all = done.len().saturating_sub(1);
    (all > effect::MAX_CLIP_INPUTS).then(|| {
        format!(
            "clip '{}' shows {all} clips through its effects and theirs, more than {} (each is decoded while it is drawn)",
            c.id,
            effect::MAX_CLIP_INPUTS
        )
    })
}

/// Drop suppressed warnings/infos (errors are never suppressed) and dedupe identical lines.
pub fn apply_policy(p: &Project, diags: &mut Vec<Diagnostic>) {
    let ignore: BTreeSet<&str> = p.settings.lint.ignore.iter().map(|s| s.as_str()).collect();
    diags.retain(|d| d.severity == Severity::Error || !ignore.contains(d.code.as_str()));
    diags.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then(a.range.map(|r| r.0).cmp(&b.range.map(|r| r.0)))
    });
    diags.dedup();
}

pub fn has_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| d.severity == Severity::Error)
}

/// One-line lint summary used in observations: `clean`, `2 warn, 1 info`, `1 error`.
pub fn summary(diags: &[Diagnostic]) -> String {
    let e = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let w = diags
        .iter()
        .filter(|d| d.severity == Severity::Warn)
        .count();
    let i = diags
        .iter()
        .filter(|d| d.severity == Severity::Info)
        .count();
    if e + w == 0 {
        return if i == 0 {
            "clean".into()
        } else {
            format!("clean ({i} info)")
        };
    }
    let mut parts = Vec::new();
    if e > 0 {
        parts.push(format!("{e} error"));
    }
    if w > 0 {
        parts.push(format!("{w} warn"));
    }
    if i > 0 {
        parts.push(format!("{i} info"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, AudioInfo, Clip, MediaInfo, VideoInfo};
    use crate::time::Rate;

    fn asset(id: &str, secs: i64, audio: bool) -> Asset {
        Asset {
            id: id.into(),
            path: format!("/m/{id}.mp4"),
            fingerprint: "x".into(),
            drawing: None,
            picture: None,
            media: MediaInfo {
                container: "mp4".into(),
                duration: Time::from_secs(secs),
                start: Time::ZERO,
                size_bytes: 1,
                bit_rate: None,
                video: Some(VideoInfo {
                    codec: "h264".into(),
                    width: 1920,
                    height: 1080,
                    display_width: 1920,
                    display_height: 1080,
                    rotation: 0,
                    rate: Rate::fps(30),
                    vfr: false,
                    duration: Some(Time::from_secs(secs)),
                    frames: None,
                    pix_fmt: None,
                    color_space: None,
                    color_transfer: None,
                    color_primaries: None,
                    color_range: None,
                }),
                audio: audio.then(|| AudioInfo {
                    codec: "aac".into(),
                    sample_rate: 48000,
                    channels: 2,
                    layout: None,
                    duration: None,
                }),
                audio_streams: audio as u32,
            },
        }
    }

    fn project() -> Project {
        let mut p = Project::new("v");
        p.assets.insert("a".into(), asset("a", 10, true));
        p
    }

    fn codes(d: &[Diagnostic]) -> Vec<&str> {
        d.iter().map(|x| x.code.as_str()).collect()
    }

    #[test]
    fn clean_timeline() {
        let mut p = project();
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::from_secs(1), Time::from_secs(3)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        let d = validate(&p);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(summary(&d), "clean");
    }

    #[test]
    fn structural_errors() {
        let mut p = project();
        p.clips.insert(
            "rev".into(),
            Clip::new("rev", "a", Time::from_secs(3), Time::from_secs(1)),
        );
        p.clips.insert(
            "long".into(),
            Clip::new("long", "a", Time::from_secs(5), Time::from_secs(11)),
        );
        p.clips.insert(
            "ghost".into(),
            Clip::new("ghost", "zz", Time::ZERO, Time::from_secs(1)),
        );
        p.clips.insert(
            "tiny".into(),
            Clip::new("tiny", "a", Time::ZERO, Time::from_millis(10)),
        );
        let mut faded = Clip::new("faded", "a", Time::ZERO, Time::from_secs(1));
        faded.fade_in = Time::from_secs(1);
        faded.fade_out = Time::from_millis(100);
        p.clips.insert("faded".into(), faded);
        p.main_track_mut().items = vec![
            Item::Clip {
                clip: "nope".into(),
            },
            Item::Gap {
                duration: Time::ZERO,
            },
        ];
        let d = validate(&p);
        let c = codes(&d);
        for code in [
            "BAD_RANGE",
            "OUT_OF_RANGE",
            "MISSING_ASSET",
            "TOO_SHORT",
            "BAD_FADE",
            "UNKNOWN_CLIP",
            "BAD_GAP",
        ] {
            assert!(c.contains(&code), "missing {code} in {c:?}");
        }
        assert!(has_errors(&d));
    }

    #[test]
    fn rounding_slack_at_source_end() {
        let mut p = project();
        // 9.97..10.0 (0.9 frames) quantizes up to one frame ending at 10.0033 s: within the
        // half-frame slack, so it is accepted.
        p.clips.insert(
            "end".into(),
            Clip::new(
                "end",
                "a",
                Time::parse_secs("9.97").unwrap(),
                Time::from_secs(10),
            ),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "end".into() });
        assert!(!has_errors(&validate(&p)), "{:?}", validate(&p));
    }

    #[test]
    fn warnings_infos_and_policy() {
        let mut p = project();
        p.assets.insert("silent".into(), asset("silent", 10, false));
        p.clips.insert(
            "blink".into(),
            Clip::new("blink", "a", Time::ZERO, Time::from_millis(200)),
        );
        p.clips.insert(
            "quiet".into(),
            Clip::new("quiet", "silent", Time::ZERO, Time::from_secs(2)),
        );
        p.main_track_mut().items = vec![
            Item::Clip {
                clip: "blink".into(),
            },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip {
                clip: "quiet".into(),
            },
        ];
        let d = validate(&p);
        let c = codes(&d);
        assert!(
            c.contains(&"SHORT_CLIP") && c.contains(&"NO_AUDIO") && c.contains(&"GAP"),
            "{c:?}"
        );
        let short = d.iter().find(|x| x.code == "SHORT_CLIP").unwrap();
        assert_eq!(short.range, Some((Time::ZERO, Time::from_millis(200))));
        assert_eq!(summary(&d), "1 warn, 2 info");
        p.settings.lint.ignore = vec!["SHORT_CLIP".into(), "GAP".into()];
        assert_eq!(codes(&validate(&p)), vec!["NO_AUDIO"]);
    }

    #[test]
    fn audio_track_rules() {
        use crate::project::{AUDIO_TRACK, Track, TrackKind};
        let mut p = project();
        p.assets.insert("silent".into(), asset("silent", 10, false));
        let mut song = asset("song", 30, true);
        song.media.video = None;
        song.media.audio.as_mut().unwrap().duration = Some(Time::parse_secs("29.5").unwrap());
        p.assets.insert("song".into(), song);
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::ZERO, Time::from_secs(4)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        // Exact source range of an audio-only use: 0.3 s (not frame-aligned) is fine.
        p.clips.insert(
            "bed".into(),
            Clip::new("bed", "song", Time::ZERO, Time::parse_secs("2.3").unwrap()),
        );
        let place = |clip: &str, at: Time| Item::Placed {
            clip: clip.into(),
            at,
        };
        p.audio_track_mut().items = vec![place("bed", Time::ZERO)];
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));

        // Past the end of the timeline: info, not an error.
        p.audio_track_mut().items = vec![place("bed", Time::from_secs(3))];
        let d = validate(&p);
        let past = d.iter().find(|x| x.code == "AUDIO_PAST_END").unwrap();
        assert_eq!(past.severity, Severity::Info);
        assert_eq!(
            past.range,
            Some((Time::from_secs(4), Time::parse_secs("5.3").unwrap()))
        );
        assert!(!has_errors(&d));

        // Overlap, no audio stream, negative position, audio range past the audio stream.
        p.clips.insert(
            "quiet".into(),
            Clip::new("quiet", "silent", Time::ZERO, Time::from_secs(1)),
        );
        p.clips.insert(
            "tail".into(),
            Clip::new("tail", "song", Time::from_secs(29), Time::from_secs(30)),
        );
        p.audio_track_mut().items = vec![
            place("bed", Time::ZERO),
            place("quiet", Time::from_secs(2)),
            place("tail", Time::from_secs(-1)),
        ];
        let d = validate(&p);
        let c = codes(&d);
        for code in [
            "AUDIO_OVERLAP",
            "NO_AUDIO_STREAM",
            "BAD_PLACEMENT",
            "OUT_OF_RANGE",
        ] {
            assert!(c.contains(&code), "missing {code} in {c:?}");
        }
        let overlap = d.iter().find(|x| x.code == "AUDIO_OVERLAP").unwrap();
        assert_eq!(overlap.object, "quiet");
        assert_eq!(
            overlap.range,
            Some((Time::from_secs(2), Time::parse_secs("2.3").unwrap()))
        );

        // A long item is reported against every later item it covers.
        p.clips.insert(
            "long".into(),
            Clip::new("long", "song", Time::ZERO, Time::from_secs(10)),
        );
        p.clips.insert(
            "b".into(),
            Clip::new("b", "song", Time::ZERO, Time::from_secs(1)),
        );
        p.audio_track_mut().items = vec![
            place("long", Time::ZERO),
            place("b", Time::from_secs(2)),
            place("bed", Time::from_secs(5)),
        ];
        let overlaps: Vec<String> = validate(&p)
            .into_iter()
            .filter(|x| x.code == "AUDIO_OVERLAP")
            .map(|x| x.object)
            .collect();
        assert_eq!(overlaps, vec!["b", "bed"]);

        // Items on the wrong kind of track, unknown clips, a video track that is not V2..V9.
        p.audio_track_mut().items = vec![
            Item::Gap {
                duration: Time::from_secs(1),
            },
            place("ghost", Time::ZERO),
        ];
        p.main_track_mut().items.push(place("bed", Time::ZERO));
        p.timeline.tracks.push(Track {
            id: "V10".into(),
            kind: TrackKind::Video,
            items: Vec::new(),
        });
        let d = validate(&p);
        let bad: Vec<&str> = d
            .iter()
            .filter(|x| x.code == "BAD_ITEM")
            .map(|x| x.object.as_str())
            .collect();
        assert_eq!(bad, vec!["V1", AUDIO_TRACK], "{d:?}");
        let c = codes(&d);
        assert!(
            c.contains(&"UNKNOWN_CLIP") && c.contains(&"BAD_TRACK"),
            "{c:?}"
        );
    }

    #[test]
    fn overlay_track_rules() {
        use crate::project::{Track, Transform};
        let mut p = project();
        p.assets.insert("song".into(), {
            let mut a = asset("song", 30, true);
            a.media.video = None;
            a
        });
        p.clips.insert(
            "base".into(),
            Clip::new("base", "a", Time::ZERO, Time::from_secs(4)),
        );
        p.main_track_mut().items = vec![Item::Clip {
            clip: "base".into(),
        }];
        let mut pip = Clip::new("pip", "a", Time::from_secs(1), Time::from_secs(3));
        pip.transform = Some(Transform {
            scale: 0.4,
            x: 0.75,
            y: 0.25,
            ..Transform::default()
        });
        p.clips.insert("pip".into(), pip);
        let at = |clip: &str, ms| Item::Placed {
            clip: clip.into(),
            at: Time::from_millis(ms),
        };
        p.overlay_track_mut("V2").items = vec![at("pip", 1000)];
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));
        let objects = |p: &Project, code: &str| -> Vec<String> {
            validate(p)
                .into_iter()
                .filter(|d| d.code == code)
                .map(|d| d.object)
                .collect()
        };

        // Overlapping items on one track; another track may overlap; past the end.
        p.clips.insert(
            "cut".into(),
            Clip::new("cut", "a", Time::ZERO, Time::from_secs(1)),
        );
        p.overlay_track_mut("V2").items.push(at("cut", 2500));
        assert_eq!(objects(&p, "VIDEO_OVERLAP"), vec!["cut"]);
        let d = validate(&p);
        let o = d.iter().find(|x| x.code == "VIDEO_OVERLAP").unwrap();
        assert_eq!(
            o.range,
            Some((Time::parse_secs("2.5").unwrap(), Time::from_secs(3)))
        );
        p.overlay_track_mut("V2").items.pop();
        p.overlay_track_mut("V3").items.push(at("cut", 3500));
        assert!(objects(&p, "VIDEO_OVERLAP").is_empty());
        assert_eq!(objects(&p, "VIDEO_PAST_END"), vec!["cut"]);
        assert_eq!(
            p.timeline
                .tracks
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            vec!["V1", "V2", "V3"]
        );

        // Outside the frame (WARN), invalid values and a transform on V1 (ERROR).
        p.clips
            .get_mut("pip")
            .unwrap()
            .transform
            .as_mut()
            .unwrap()
            .x = 0.95;
        assert_eq!(objects(&p, "OVERLAY_OUTSIDE_FRAME"), vec!["pip"]);
        let d = validate(&p);
        let w = d
            .iter()
            .find(|x| x.code == "OVERLAY_OUTSIDE_FRAME")
            .unwrap();
        assert!(w.message.contains("extends beyond"), "{w}");
        p.clips
            .get_mut("pip")
            .unwrap()
            .transform
            .as_mut()
            .unwrap()
            .x = 1.6;
        let d = validate(&p);
        let w = d
            .iter()
            .find(|x| x.code == "OVERLAY_OUTSIDE_FRAME")
            .unwrap();
        assert!(w.message.contains("wholly outside"), "{w}");
        assert!(!has_errors(&d), "outside the frame is a warning: {d:?}");
        {
            let t = p.clips.get_mut("pip").unwrap().transform.as_mut().unwrap();
            t.x = 0.5;
            t.scale = 5.0;
            t.opacity = 1.5;
            t.crop = [0.5, 0.0, 0.5, 0.0];
        }
        let d = validate(&p);
        assert_eq!(
            d.iter().filter(|x| x.code == "BAD_TRANSFORM").count(),
            3,
            "{d:?}"
        );
        p.clips.get_mut("pip").unwrap().transform = Some(Transform::default());
        // A V1 clip may have one too (a zoom or a reframe).
        p.clips.get_mut("base").unwrap().transform = Some(Transform::default());
        assert!(objects(&p, "BAD_TRANSFORM").is_empty());
        p.clips.get_mut("base").unwrap().transform = None;

        // A clip without video on a video track; a positioned item on V1; a magnetic item on V2.
        p.clips.insert(
            "tune".into(),
            Clip::new("tune", "song", Time::ZERO, Time::from_secs(1)),
        );
        p.overlay_track_mut("V3").items = vec![at("tune", 0)];
        assert_eq!(objects(&p, "NO_VIDEO"), vec!["tune"]);
        p.overlay_track_mut("V3").items = vec![Item::Gap {
            duration: Time::from_secs(1),
        }];
        assert_eq!(objects(&p, "BAD_ITEM"), vec!["V3"]);
        p.timeline.tracks.push(Track {
            id: "V2".into(),
            kind: TrackKind::Video,
            items: Vec::new(),
        });
        assert!(
            validate(&p)
                .iter()
                .any(|d| d.code == "BAD_TRACK" && d.message.contains("twice"))
        );
    }

    #[test]
    fn speed_rules() {
        use crate::time::Speed;
        let mut p = project();
        // 8..10 s at 2x reads 2 s of the 10 s source: fine; 9..11 s would pass its end.
        let mut fast = Clip::new("fast", "a", Time::from_secs(8), Time::from_secs(10));
        fast.speed = Speed::new(2, 1).unwrap();
        p.clips.insert("fast".into(), fast);
        p.main_track_mut().items = vec![Item::Clip {
            clip: "fast".into(),
        }];
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));
        // Fades are timeline durations: 1 s of timeline holds at most 1 s of fades.
        p.clips.get_mut("fast").unwrap().fade_in = Time::from_millis(1100);
        assert_eq!(codes(&validate(&p)), vec!["BAD_FADE"]);
        p.clips.get_mut("fast").unwrap().fade_in = Time::ZERO;
        for (num, den) in [(1, 20), (11, 1)] {
            p.clips.get_mut("fast").unwrap().speed = Speed::new(num, den).unwrap();
            assert!(codes(&validate(&p)).contains(&"BAD_SPEED"), "{num}/{den}");
        }
        p.clips.get_mut("fast").unwrap().speed = Speed { num: 0, den: 1 };
        assert_eq!(codes(&validate(&p)), vec!["BAD_SPEED"]);
        p.clips.get_mut("fast").unwrap().speed = Speed::new(1, 10).unwrap();
        assert!(
            validate(&p).is_empty(),
            "0.1x is accepted: {:?}",
            validate(&p)
        );
    }

    #[test]
    fn keyframe_rules() {
        use crate::project::{Key, PosKey, Transform};
        let key = |ms, v| Key::new(Time::from_millis(ms), v);
        let mut p = project();
        let mut base = Clip::new("base", "a", Time::ZERO, Time::from_secs(4));
        base.keys.volume = vec![key(0, -20.0), key(2000, 0.0)];
        p.clips.insert("base".into(), base);
        p.main_track_mut().items = vec![Item::Clip {
            clip: "base".into(),
        }];
        let mut pip = Clip::new("pip", "a", Time::ZERO, Time::from_secs(2));
        pip.transform = Some(Transform {
            scale: 0.4,
            ..Transform::default()
        });
        pip.keys.pos = vec![
            PosKey {
                at: Time::ZERO,
                x: 0.5,
                y: 0.5,
                curve: Default::default(),
            },
            PosKey {
                at: Time::from_secs(1),
                x: 0.6,
                y: 0.5,
                curve: Default::default(),
            },
        ];
        p.clips.insert("pip".into(), pip);
        p.overlay_track_mut("V2").items = vec![Item::Placed {
            clip: "pip".into(),
            at: Time::ZERO,
        }];
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));
        // A key that moves the picture out of the frame is checked at its time.
        p.clips.get_mut("pip").unwrap().keys.pos[1].x = 0.95;
        let d = validate(&p);
        let w = d
            .iter()
            .find(|x| x.code == "OVERLAY_OUTSIDE_FRAME")
            .unwrap();
        assert!(
            w.message.contains("at +1s") && w.message.contains("extends beyond"),
            "{w}"
        );
        p.clips.get_mut("pip").unwrap().keys.pos[1].x = 0.6;
        // Out of order, negative, out of range.
        let objects = |p: &Project| -> Vec<String> {
            validate(p)
                .into_iter()
                .filter(|d| d.code == "BAD_KEYS")
                .map(|d| d.message)
                .collect()
        };
        p.clips.get_mut("base").unwrap().keys.volume = vec![key(2000, 0.0), key(1000, -6.0)];
        assert_eq!(objects(&p).len(), 1);
        p.clips.get_mut("base").unwrap().keys.volume = vec![key(-1, 0.0), key(1000, 60.0)];
        assert_eq!(objects(&p).len(), 2, "{:?}", objects(&p));
        p.clips.get_mut("base").unwrap().keys.volume.clear();
        p.clips.get_mut("pip").unwrap().keys.opacity = vec![key(0, 1.5)];
        p.clips.get_mut("pip").unwrap().keys.scale = vec![key(0, 9.0)];
        assert_eq!(objects(&p).len(), 2, "{:?}", objects(&p));
        p.clips.get_mut("pip").unwrap().keys.opacity.clear();
        p.clips.get_mut("pip").unwrap().keys.scale.clear();
        // Picture keys on a V1 clip: a zoom.
        p.clips.get_mut("base").unwrap().keys.scale = vec![key(0, 0.5)];
        assert!(objects(&p).is_empty(), "{:?}", objects(&p));
    }

    #[test]
    fn sequence_rules() {
        let mut p = project();
        p.clips.insert(
            "x".into(),
            Clip::new("x", "a", Time::ZERO, Time::from_secs(1)),
        );
        p.sequences
            .insert("s".into(), vec![Item::Clip { clip: "x".into() }]);
        p.main_track_mut().items = vec![Item::Sequence {
            sequence: "s".into(),
        }];
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));
        assert_eq!(p.total_frames(), 30);
        let objects = |p: &Project, code: &str| -> Vec<String> {
            validate(p)
                .into_iter()
                .filter(|d| d.code == code)
                .map(|d| d.object)
                .collect()
        };
        // A cycle, an unknown sequence, an unknown clip inside, an empty sequence.
        p.sequences.insert(
            "s".into(),
            vec![
                Item::Clip { clip: "x".into() },
                Item::Sequence {
                    sequence: "t".into(),
                },
            ],
        );
        p.sequences.insert(
            "t".into(),
            vec![Item::Sequence {
                sequence: "s".into(),
            }],
        );
        assert_eq!(objects(&p, "BAD_SEQUENCE"), vec!["s", "t"]);
        assert_eq!(p.total_frames(), 30, "the cycle expands to nothing");
        p.sequences.insert(
            "t".into(),
            vec![
                Item::Clip {
                    clip: "ghost".into(),
                },
                Item::Sequence {
                    sequence: "u".into(),
                },
            ],
        );
        assert_eq!(objects(&p, "UNKNOWN_CLIP"), vec!["ghost"]);
        assert_eq!(objects(&p, "UNKNOWN_SEQUENCE"), vec!["u"]);
        p.sequences.insert("t".into(), Vec::new());
        assert_eq!(objects(&p, "BAD_SEQUENCE"), vec!["t"]);
        // A sequence item off V1.
        p.sequences.clear();
        p.audio_track_mut().items = vec![Item::Sequence {
            sequence: "s".into(),
        }];
        assert!(objects(&p, "BAD_ITEM").contains(&"A2".to_string()));
    }

    #[test]
    fn transition_rules() {
        use crate::project::TransitionKind;
        let mut p = project();
        for (id, secs) in [("x", 2), ("y", 1)] {
            p.clips.insert(
                id.into(),
                Clip::new(id, "a", Time::ZERO, Time::from_secs(secs)),
            );
        }
        let clip = |id: &str| Item::Clip { clip: id.into() };
        let dissolve = |ms| Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: Time::from_millis(ms),
            effect: None,
        };
        p.main_track_mut().items = vec![clip("x"), dissolve(500), clip("y")];
        assert!(validate(&p).is_empty(), "{:?}", validate(&p));

        let objects = |p: &Project, code: &str| -> Vec<String> {
            validate(p)
                .into_iter()
                .filter(|d| d.code == code)
                .map(|d| d.object)
                .collect()
        };
        // At the ends, next to a gap, next to another dissolve, shorter than a frame.
        p.main_track_mut().items = vec![
            dissolve(500),
            clip("x"),
            dissolve(500),
            Item::Gap {
                duration: Time::from_secs(1),
            },
            clip("y"),
            dissolve(500),
            dissolve(500),
            clip("x"),
            dissolve(10),
            clip("y"),
            dissolve(500),
        ];
        assert_eq!(
            objects(&p, "BAD_TRANSITION"),
            vec!["item0", "item2", "item5", "item6", "item8", "item10"]
        );
        // y (30 frames) between two 20-frame dissolves.
        p.main_track_mut().items = vec![
            clip("x"),
            dissolve(667),
            clip("y"),
            dissolve(667),
            clip("x"),
        ];
        assert_eq!(objects(&p, "TRANSITION_TOO_LONG"), vec!["y"]);
        p.main_track_mut().items = vec![clip("x"), dissolve(1500), clip("y")];
        assert_eq!(objects(&p, "TRANSITION_TOO_LONG"), vec!["y"]);
        // Transitions belong to V1.
        p.main_track_mut().items = vec![clip("x")];
        p.audio_track_mut().items = vec![dissolve(500)];
        assert_eq!(objects(&p, "BAD_ITEM"), vec!["A2"]);
    }

    #[test]
    fn title_rules() {
        use crate::project::{Title, TitlePos};
        use crate::text::TextStyle;
        let mut p = project();
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::ZERO, Time::from_secs(2)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        let title = |id: &str, text: &str, size: f64, pos: TitlePos| Title {
            id: id.into(),
            text: text.into(),
            dur: Time::from_secs(1),
            pos,
            style: TextStyle::new(size, [255; 4], None),
            fade_in: Time::ZERO,
            fade_out: Time::ZERO,
        };
        p.titles
            .insert("ok".into(), title("ok", "Hi", 0.07, TitlePos::Top));
        p.text_track_mut().items.push(Item::Title {
            title: "ok".into(),
            at: Time::from_millis(1500),
        });
        let d = validate(&p);
        assert_eq!(codes(&d), vec!["TITLE_PAST_END"], "{d:?}");
        let objects = |p: &Project, code: &str| -> Vec<String> {
            validate(p)
                .into_iter()
                .filter(|d| d.code == code)
                .map(|d| d.object)
                .collect()
        };
        let mut faded = title("faded", "x", 0.07, TitlePos::Center);
        faded.fade_in = Time::from_millis(800);
        faded.fade_out = Time::from_millis(800);
        p.titles
            .insert("empty".into(), title("empty", "  ", 0.07, TitlePos::Center));
        p.titles
            .insert("huge".into(), title("huge", "x", 0.9, TitlePos::Center));
        p.titles.insert(
            "off".into(),
            title("off", "x", 0.07, TitlePos::At { x: 1.5, y: 0.5 }),
        );
        p.titles.insert("faded".into(), faded);
        assert_eq!(
            objects(&p, "BAD_TITLE"),
            vec!["empty", "faded", "huge", "off"]
        );
        p.text_track_mut().items.push(Item::Title {
            title: "ghost".into(),
            at: Time::from_secs(-1),
        });
        p.text_track_mut().items.push(Item::Gap {
            duration: Time::from_secs(1),
        });
        assert_eq!(objects(&p, "UNKNOWN_TITLE"), vec!["ghost"]);
        assert_eq!(objects(&p, "BAD_PLACEMENT"), vec!["ghost"]);
        assert_eq!(objects(&p, "BAD_ITEM"), vec!["T1"]);
    }

    #[test]
    fn letterbox_and_rate_conversion() {
        let mut p = project();
        p.settings.width = 1080;
        p.settings.height = 1920;
        p.settings.fps = Rate::fps(25);
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::ZERO, Time::from_secs(2)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        let c = validate(&p);
        let codes = codes(&c);
        assert!(
            codes.contains(&"LETTERBOX") && codes.contains(&"RATE_CONVERSION"),
            "{codes:?}"
        );
        let letterbox = |p: &Project| {
            (validate(p).into_iter())
                .find(|d| d.code == "LETTERBOX")
                .map(|d| d.message)
                .unwrap_or_default()
        };
        assert!(letterbox(&p).ends_with("into 1080x1920 with black bars"));
        // A zoom: where the black shows is known from the picture's rect, at each frame.
        let mut zoomed = p.clone();
        zoomed.clips.get_mut("c").unwrap().keys.scale = vec![
            crate::project::Key::new(Time::ZERO, 2.0),
            crate::project::Key::new(Time::from_secs(1), 4.0),
        ];
        assert_eq!(
            letterbox(&zoomed),
            "picture at +0s 2160x1216 at (-540, 352) leaves black at the top, bottom of the 1080x1920 frame"
        );
        // Larger than the frame at every frame, or covering it: no black.
        zoomed.clips.get_mut("c").unwrap().keys.scale = vec![];
        zoomed.clips.get_mut("c").unwrap().transform = Some(crate::project::Transform {
            scale: 3.5,
            ..Default::default()
        });
        assert_eq!(letterbox(&zoomed), "");
        zoomed.clips.get_mut("c").unwrap().transform = Some(crate::project::Transform {
            fill: true,
            ..Default::default()
        });
        assert_eq!(letterbox(&zoomed), "");
        assert!(validate(&zoomed).iter().all(|d| d.code != "OFF_FRAME"));
        // Moved out of the frame: only black.
        zoomed.clips.get_mut("c").unwrap().transform = Some(crate::project::Transform {
            x: 1.9,
            ..Default::default()
        });
        let off: Vec<_> = (validate(&zoomed).into_iter())
            .filter(|d| d.code == "OFF_FRAME")
            .collect();
        assert_eq!(off.len(), 1, "{off:?}");
        assert_eq!(off[0].severity, Severity::Warn);
        let mut treated = p.clone();
        treated.clips.get_mut("c").unwrap().fx =
            vec![crate::effect::EffectUse::new("fill", BTreeMap::new())];
        assert!(letterbox(&treated).ends_with("unless its effects or zoom fill the frame"));
    }

    #[test]
    fn text_on_screen_for_much_of_a_film_warns() {
        use crate::subtitle::{Cue, SubtitleSource, Subtitles};
        let mut p = Project::new("v");
        p.assets.insert("a".into(), asset("a", 120, true));
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::ZERO, Time::from_secs(100)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        let subs = |seconds: i64| Subtitles {
            source: SubtitleSource::File {
                path: "x.srt".into(),
                offset: Time::ZERO,
            },
            // One 2 s cue every 4 s.
            cues: (0..seconds / 4)
                .map(|k| Cue {
                    start: Time::from_secs(4 * k),
                    end: Time::from_secs(4 * k + 2),
                    text: "Казахстан, да?".into(),
                })
                .collect(),
            burn: true,
            pos: crate::project::TitlePos::Bottom,
            style: crate::text::TextStyle::new(0.05, [255; 4], None),
        };
        let heavy = |p: &Project| validate(p).iter().any(|d| d.code == "TEXT_HEAVY");
        p.subtitles = Some(subs(100));
        assert!(heavy(&p), "50% of the film");
        p.subtitles = Some(subs(40));
        assert!(!heavy(&p), "20%");
        p.subtitles = Some(Subtitles {
            burn: false,
            ..subs(100)
        });
        assert!(
            !heavy(&p),
            "subtitles that are only exported are not on screen"
        );
    }
}
