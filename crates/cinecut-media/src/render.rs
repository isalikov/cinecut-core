//! Compile a `RenderPlan` into one FFmpeg invocation and verify what it produced.
//!
//! Every segment becomes an input seeked to its source in point (`-ss` before `-i`, which is
//! frame-accurate when transcoding). Its video is resampled to the timeline rate, fitted and
//! letterboxed, padded by repeating the last frame if the source runs short, and cut to an
//! exact frame count; its audio is resampled, padded with silence and cut to an exact sample
//! count. Segments are concatenated. Positioned audio layers (music) are decoded from their
//! item start, faded on their full length, cut to the plan range sample-exactly, delayed to
//! their offset and mixed over the concatenated audio with `amix` (no normalization), cut to
//! the plan's exact sample count. Overlay clips (V2+) are decoded from their item start,
//! cropped, scaled to their transform's even pixel size, given alpha fades and opacity, cut
//! to the range, shifted to their output frame and overlaid in track order; titles go on
//! top. Output goes to a temporary file that is renamed into
//! place only after the result has been verified, so a failed render never leaves a
//! truncated file at the destination.

use crate::backend::Backend;
use crate::entry::{self, Shift, Stream};
use crate::error::MediaError;
use crate::painted::{self, At, NoPainters, PaintedFiles, Painters};
use crate::probe;
use crate::process::{self, CancelToken, Count, Limits};

pub mod cost;
use crate::stretched::{self, Of, StretchedFiles};
use cinecut_model::entry::{Clock, Entries};
use cinecut_model::pace::Pace;
use cinecut_model::plan::{
    Place, PlannedOverlay, RenderPlan, Seek, Segment, SegmentSource, SourcePicture,
};
use cinecut_model::project::{Curve, Ease, Key};
use cinecut_model::time::{Speed, Time, div_round};
use cinecut_perception::audio::{AudioAnalysis, AudioAnalyzer, AudioParams};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use cinecut_model::plan::MAX_RENDER_INPUTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Fast, small: long side at most 640 px, ultrafast encode.
    Preview,
    /// Full timeline resolution, quality encode.
    Final,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderReport {
    pub path: String,
    pub profile: Profile,
    pub width: u32,
    pub height: u32,
    pub expected_frames: i64,
    pub frames: Option<u64>,
    pub expected_duration: Time,
    pub duration: Option<Time>,
    pub has_audio: bool,
    pub sample_rate: Option<u32>,
    pub size_bytes: u64,
    pub encoder: String,
    pub elapsed_ms: u64,
    /// Verification problems; empty when the output matches the plan.
    pub problems: Vec<String>,
    /// Measured integrated loudness (LUFS) and sample peak (dBFS) of the output, and the
    /// master gain applied; filled by the engine when the project has a loudness target.
    pub loudness: Option<f32>,
    pub peak_db: Option<f32>,
    pub gain_db: Option<f64>,
    /// FFmpeg runs whose pictures and sound were joined into the file (1: rendered whole).
    pub parts: usize,
    /// Part pictures and part sounds taken from the part cache instead of rendered.
    pub reused: (usize, usize),
    /// Inputs read from proxies (previews only; set by the engine).
    pub proxies: usize,
}

impl RenderReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Output size for a profile.
pub fn output_size(plan: &RenderPlan, profile: Profile) -> (u32, u32) {
    match profile {
        Profile::Final => (plan.width, plan.height),
        Profile::Preview => crate::decode::fit_size(plan.width, plan.height, 640, 640),
    }
}

fn encoder_args(encoder: &str, profile: Profile) -> Vec<String> {
    let v: &[&str] = match (encoder, profile) {
        ("libx264", Profile::Preview) => &[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "28",
            "-pix_fmt",
            "yuv420p",
        ],
        ("libx264", Profile::Final) => &[
            "-c:v", "libx264", "-preset", "medium", "-crf", "18", "-pix_fmt", "yuv420p",
        ],
        ("h264_videotoolbox", Profile::Preview) => &[
            "-c:v",
            "h264_videotoolbox",
            "-b:v",
            "1500k",
            "-pix_fmt",
            "yuv420p",
        ],
        ("h264_videotoolbox", Profile::Final) => &[
            "-c:v",
            "h264_videotoolbox",
            "-b:v",
            "12M",
            "-pix_fmt",
            "yuv420p",
        ],
        ("libopenh264", _) => &["-c:v", "libopenh264", "-b:v", "6M", "-pix_fmt", "yuv420p"],
        ("h264_mf", _) => &["-c:v", "h264_mf", "-b:v", "8M", "-pix_fmt", "yuv420p"],
        (_, Profile::Preview) => &["-c:v", "mpeg4", "-q:v", "6", "-pix_fmt", "yuv420p"],
        (_, Profile::Final) => &["-c:v", "mpeg4", "-q:v", "2", "-pix_fmt", "yuv420p"],
    };
    v.iter().map(|s| s.to_string()).collect()
}

/// A rendered title image (straight-alpha PNG) and the top-left pixel where it goes, for the
/// plan's title with the same index.
#[derive(Debug, Clone, PartialEq)]
pub struct TitleImage {
    pub path: PathBuf,
    pub x: i64,
    pub y: i64,
}

/// Render the plan's titles at the output size into `dir`.
pub fn title_images(
    plan: &RenderPlan,
    size: (u32, u32),
    dir: &Path,
) -> Result<Vec<TitleImage>, MediaError> {
    let mut out = Vec::new();
    let mut fonts = crate::fonts::Fonts::default();
    for (j, t) in plan.titles.iter().enumerate() {
        let font = fonts.get(&t.style).map_err(MediaError::Io)?;
        let (style, x, y, _, _) =
            cinecut_perception::text::title_layout(&t.text, t.pos, &t.style, font, size);
        let img =
            cinecut_perception::text::render(&t.text, &style, font).map_err(MediaError::Io)?;
        let path = dir.join(format!("title{j}.png"));
        std::fs::write(&path, cinecut_perception::encode::png_rgba(&img))
            .map_err(|e| MediaError::Io(format!("cannot write '{}': {e}", path.display())))?;
        let (x, y) = (x - img.left as i64, y - img.top as i64);
        out.push(TitleImage { path, x, y });
    }
    Ok(out)
}

/// Inputs are seeked this far before the first source time they need, so the source frame
/// shown at the start (which may lie before it) is decoded too, and so frames shown before the
/// key frame a demuxer lands on are too (fragmented MP4 lands a frame late without it, D57).
pub(crate) const SEEK_LEAD: Time = Time(352_800_000);

/// The version of what renders show. Raise it whenever the same project would now give another
/// picture or sound. It keys what is kept of renders under the project's content instead of
/// under FFmpeg's arguments (previews, the measured loudness of mixes and renders), so that none
/// made before is used after the change; parts, painted pictures and stretched sounds are kept
/// under their arguments and drawn content and follow by themselves.
/// 2: growing overlays held at their first size, and fades of V1 started again inside ranges
/// and parts (P12.9b).
/// 3: sources FFmpeg does not seek exactly (MPEG-TS, MPEG-PS, Ogg) read from a key frame before
/// the time or from their start, not from where a seek landed (D57).
/// 4: the frames of sources whose time base is coarser than 1/600 s (AVI, MXF, Ogg Theora, MP4
/// written with the frame rate as its time scale) timed exactly (D58).
/// 5: Ogg sources read from their start unless their only stream is Opus; MPEG-TS read from a
/// row only where each stream read begins there with a time of its own (D57, amended).
/// 6: the samples of ranges and parts counted from the start of the whole, so that ranges and
/// renders in parts hold the whole's samples where a frame is no whole number of samples (29.97
/// and 59.94 fps; at 44.1 kHz also 23.976 and 24 fps) (D60).
/// 7: sound placed by its timestamps from where its read starts, not from its first sample:
/// sound that starts after the picture, and Matroska and WebM sought between a key frame and the
/// next block of sound; A2..A9 decoded from half a second before their in point (D61).
/// 8: a join of the picture with a piece of one frame counts its frames again (D66).
/// 9: every look baked exactly, a table per channel, then saturation and the LUT on its own
/// grid, not one cube of 33³ points (D69).
/// 10: clips with keys on size or position placed exactly on overlay tracks too (D76); moving
/// drawings on V1 move on every frame.
/// 11: graded drawings on V1 keep their colours with FFmpeg 6.1 (D78).
pub const RENDER_VERSION: u32 = 11;

/// The seek point for a stream that must start at source time `at`, and how far before `at`
/// it lies.
pub(crate) fn seek_point(at: Time) -> (Time, Time) {
    let e = at.saturating_sub(SEEK_LEAD).max(Time::ZERO);
    (e, at.saturating_sub(e))
}

/// The first stage of the chain of a source's sound: resampled to `sr` and placed by its own
/// timestamps, which count from where the read starts (D61). Where the sound begins later than
/// that (it starts after the picture, or a seek in Matroska landed on a cluster whose first block
/// of sound comes after the time asked for), FFmpeg puts silence before it instead of moving it
/// forward; samples before 0 are dropped. It corrects a difference at the start of a millisecond
/// or more, and later ones of 0.1 s or more (a hole in the sound is filled with silence).
pub(crate) fn placed(sr: u32) -> String {
    format!("aresample={sr}:first_pts=0")
}

/// How a graph reads its source: `off`, how far before the in point its input is sought (`setpts`
/// takes it away), and `cut`, the frames it drops right after `fps`. Footage at another constant
/// rate (`Seek::Kept`) is read through the graph from its in point, but from later; the frames of
/// that graph before those kept are dropped there, where they cost least (D56). A source read as
/// its entries say starts elsewhere than the seek point, and its chains first count timestamps
/// from there (`video`, `audio`, D57). The frames of a source with a coarse time base are timed
/// in flicks instead: `exact` is what `setpts` takes from their timestamps there (D58).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lead {
    pub off: Time,
    pub cut: i64,
    pub video: Shift,
    pub audio: Shift,
    pub exact: Option<i64>,
    /// The source time at which the graph's timestamps are 0 (where the input is sought).
    pub from: Time,
}

impl Lead {
    /// An input read from its start as it is (a painted picture, a picture's prepared copy).
    pub(crate) fn none() -> Lead {
        Lead {
            off: Time::ZERO,
            cut: 0,
            video: Shift::None,
            audio: Shift::None,
            exact: None,
            from: Time::ZERO,
        }
    }
}

/// How much later than the seek point of a graph whose frame 0 shows source time `at` its input
/// may be sought to read its frames from source time `first` on (D56): a whole number of
/// milliseconds that leaves a second before `first` (the frame shown at `first` lies at most a
/// source frame of `Seek::Kept` footage, half a second, before it; the demuxer lands on the key
/// frame at or before the time asked for), none when that is not later. `-itsoffset` puts the
/// timestamps back by as much (`input`), so every frame keeps the one the graph from the seek point
/// gives it, and `setpts` and `fps` round it as there, ties included. `-ss`, `-itsoffset` and
/// `-t` are read to the microsecond, truncated: a seek point plus whole milliseconds truncates to
/// that point's microseconds plus them.
fn later(at: Time, first: Time) -> Time {
    let (seek, _) = seek_point(at);
    let ms = Time::from_millis(1).0;
    let x = (first.0 - 2 * SEEK_LEAD.0 - seek.0).max(0);
    Time(x / ms * ms)
}

/// An input of `streams` of `path` for a graph whose frame 0 shows source time `at` and which
/// plays `len` of source from there: sought at `seek`, `off` before `at` (`seek_point(at)`, or
/// `heard`), `later` than that with the timestamps put back by as much (a source FFmpeg does not
/// seek exactly is read as its `entries` say, and its chains put them back), and cut half a
/// second after its end; with how the graph reads it (no frames cut; the frames of a source with
/// a `clock` timed exactly). With `-t`, FFmpeg keeps the frames that start within that long of
/// the first frame it keeps: from later on, never fewer.
fn input(
    path: &str,
    (entries, clock): (Option<&Entries>, Option<&Clock>),
    streams: &[Stream],
    (seek, off): (Time, Time),
    len: Time,
    later: Time,
) -> (Vec<OsString>, Lead) {
    let at = seek.saturating_add(off);
    let from = seek.saturating_add(later);
    let exact = clock
        .filter(|_| streams.contains(&Stream::Video))
        .map(|c| entry::exact(c, entry::offset(entries, c, seek, from), at));
    let mut args: Vec<OsString> = ["-protocol_whitelist", "file"]
        .iter()
        .map(OsString::from)
        .collect();
    let read = entry::seek(entries, streams, seek, from);
    args.extend(read.args);
    args.push("-t".into());
    args.push(
        len.saturating_add(off)
            .saturating_add(Time::from_millis(500))
            .saturating_add(read.head)
            .decimal_secs()
            .into(),
    );
    args.push("-i".into());
    args.push(Backend::input(Path::new(path)));
    let lead = Lead {
        off,
        cut: 0,
        video: read.video,
        audio: read.audio,
        exact,
        from: seek,
    };
    (args, lead)
}

/// `setpts` that puts source time `at` (`off` after the seek point) at 0 and plays at `speed`
/// (an exact ratio). Timestamps stay relative to `at`, not to the first decoded frame, so the
/// `fps` stage (`start_time=0`) picks the source frame nearest to `at + k · speed / fps`
/// wherever `at` falls between source frames — the same frames a longer clip shows there.
pub(crate) fn setpts(speed: Speed, off: Time) -> String {
    let base = if off.0 == 0 {
        "PTS".to_string()
    } else {
        format!("PTS-{}/TB", off.decimal_secs())
    };
    if speed.is_one() {
        format!("setpts={base}")
    } else {
        format!("setpts=({base})*{}/{}", speed.den, speed.num)
    }
}

/// `setpts` for timestamps in flicks (after `settb=1/705600000`) that takes `n` from them, so that
/// the in point is at 0 exactly, and plays at `speed` (D58). The values are whole numbers below
/// 2^53, which FFmpeg's expressions hold exactly; a speed's division is cut to a whole flick
/// toward zero, which moves no frame across a point where `fps` changes frames when that point is
/// a whole flick (half a frame of every common rate is).
pub(crate) fn exact_setpts(speed: Speed, n: i64) -> String {
    let base = match n {
        0 => "PTS".to_string(),
        n if n > 0 => format!("PTS-{n}"),
        n => format!("PTS+{}", n.unsigned_abs()),
    };
    if speed.is_one() {
        format!("setpts={base}")
    } else {
        format!("setpts=({base})*{}/{}", speed.den, speed.num)
    }
}

/// A number for an FFmpeg expression: every digit of the double (no exponent), negative ones in
/// parentheses.
fn lit(v: f64) -> String {
    if v < 0.0 {
        format!("({v})")
    } else {
        format!("{v}")
    }
}

/// `setpts` for a clip along speed keys: source time x (seconds from the in point, which lies
/// `off` after the seek point, or `exact` flicks from the timestamps in flicks, as `exact_setpts`
/// takes them) goes to the timeline time of its constant-acceleration curve
/// (`Pace::ramp_points`), found by a balanced tree of `if`s over the keys (FFmpeg limits how
/// deeply an expression nests). `None` at a constant speed.
fn ramp_setpts(pace: &Pace, off: Time, exact: Option<i64>) -> Option<String> {
    let keys = pace.ramp_points()?;
    let n = keys.len();
    let x = "ld(0)";
    // Region j lies before key j; region n after the last key.
    let region = |j: usize| -> String {
        if j == 0 || j == n {
            let (k, t, v) = keys[if j == 0 { 0 } else { n - 1 }];
            return format!("{}+({x}-{})/{}", lit(t), lit(k), lit(v));
        }
        let ((k0, t0, v0), (k1, _, v1)) = (keys[j - 1], keys[j]);
        let c = (v1 * v1 - v0 * v0) / (k1 - k0);
        format!(
            "{}+2*({x}-{})/({}+sqrt({}+{}*({x}-{})))",
            lit(t0),
            lit(k0),
            lit(v0),
            lit(v0 * v0),
            lit(c),
            lit(k0)
        )
    };
    fn tree(
        lo: usize,
        hi: usize,
        keys: &[(f64, f64, f64)],
        region: &dyn Fn(usize) -> String,
    ) -> String {
        if lo == hi {
            return region(lo);
        }
        let mid = (lo + hi) / 2;
        format!(
            "if(lt(ld(0),{}),{},{})",
            lit(keys[mid].0),
            tree(lo, mid, keys, region),
            tree(mid + 1, hi, keys, region)
        )
    }
    let x = match exact {
        None => format!("PTS*TB-{}", off.decimal_secs()),
        Some(0) => "PTS*TB".to_string(),
        Some(n) if n > 0 => format!("(PTS-{n})*TB"),
        Some(n) => format!("(PTS+{})*TB", n.unsigned_abs()),
    };
    Some(format!(
        "setpts='st(0,{x});({})/TB'",
        tree(0, n, &keys, &region)
    ))
}

/// The filters that time a source for the timeline, each followed by a comma: `setpts` puts the
/// in point (`lead.off` after the seek point) at 0 and plays at `speed`, or along the clip's speed
/// keys; `fps` makes timeline frame k show the last source frame whose time from the in point,
/// at the clip's speed, is less than k + 1/2 frames (it rounds each time to the nearest frame,
/// halves up, and keeps the last at or before k). A source with a coarse time base is timed in
/// flicks (`lead.exact`, D58), so that this holds exactly; others keep the graph they had, whose
/// `setpts` cuts times to its units. With freezes, the frames after a held one are then put that
/// many frames later (on the timeline's clock, where frame k is at k exactly) and a second `fps`
/// fills each gap with the held frame. (`loop` would do it too, but its `start` counts frames one
/// off: `start=3` loops the third frame, as `start=1` and `start=0` both loop the first.)
pub(crate) fn timing(plan: &RenderPlan, speed: Speed, pace: Option<&Pace>, lead: Lead) -> String {
    let fps = plan.fps.ratio();
    let pts = match lead.exact {
        Some(n) => format!(
            "settb=1/{},{}",
            cinecut_model::time::FLICKS,
            pace.and_then(|p| ramp_setpts(p, lead.off, Some(n)))
                .unwrap_or_else(|| exact_setpts(speed, n))
        ),
        None => pace
            .and_then(|p| ramp_setpts(p, lead.off, None))
            .unwrap_or_else(|| setpts(speed, lead.off)),
    };
    let mut out = format!("{pts},fps={fps}:start_time=0,");
    let holds: Vec<String> = (pace.map_or(&[][..], |p| p.holds()).iter())
        .filter(|h| h.extra > 0)
        .map(|h| format!("+{}*gte(N,{})", h.extra, h.frame + 1))
        .collect();
    if !holds.is_empty() {
        out.push_str(&format!(
            "settb=expr={}/{},setpts='N{}',fps={fps},",
            plan.fps.den,
            plan.fps.num,
            holds.concat()
        ));
    }
    out
}

/// `timing` for a graph read as `lead` says (after the shift of a source read as its entries
/// say), then the frames it drops right after `fps`: the last frame is repeated first, so that a
/// run starting past the source's end gets it too. The frames kept keep their timestamps, so
/// expressions of time (an overlay's keys) give what they give in the graph from the in point,
/// bit for bit. Before all of it, the light of a source that flickers is evened out
/// (`flicker::evened`): `k` is the input, `path` its file.
pub(crate) fn timed(
    plan: &RenderPlan,
    (k, path, picture): (usize, &str, &SourcePicture),
    speed: Speed,
    pace: Option<&Pace>,
    lead: Lead,
) -> String {
    let mut out = lead.video.filters();
    if let Some(light) = plan.lights.get(path).filter(|_| picture.deflicker > 0) {
        out.push_str(&crate::flicker::evened(light, k, lead.from));
    }
    out.push_str(&timing(plan, speed, pace, lead));
    if lead.cut > 0 {
        out.push_str(&format!(
            "tpad=stop_mode=clone:stop=-1,trim=start_frame={},",
            lead.cut
        ));
    }
    out
}

/// Stretch non-square pixels to the display size (before any fitting).
pub(crate) fn stretch(p: &SourcePicture) -> String {
    match p.stretch {
        Some((w, h)) => format!("scale={w}:{h}:flags=bicubic,setsar=1,"),
        None => String::new(),
    }
}

/// What a fitting `scale` converts on the way, directly after its `flags=bicubic`: BT.601 values to
/// the BT.709 matrix, full range to limited range. From one matrix to another `scale` goes through
/// RGB, and without exact rounding it comes out 1 to 2 levels of 255 too dark (measured, D70); a
/// change of the range alone does not, nor does a size alone.
pub(crate) fn convert(p: &SourcePicture) -> String {
    let mut o = String::new();
    if p.bt601 {
        o.push_str("+accurate_rnd+full_chroma_int:in_color_matrix=bt601:out_color_matrix=bt709");
    }
    if p.full_range {
        o.push_str(":in_range=pc:out_range=tv");
    }
    o
}

/// Labels converted frames as SDR BT.709, limited range. Every picture entering the joins
/// and overlays carries it, so no FFmpeg version converts between them on its own.
pub(crate) const SDR709: &str =
    "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";

/// Baked looks of a render, by `Look::key`: the `.cube` files of each distinct look in the order
/// they apply, `true` for a table (`lut1d`), `false` for a cube (`lut3d`).
#[derive(Debug, Clone, Default)]
pub struct LookFiles(std::collections::BTreeMap<String, Vec<(PathBuf, bool)>>);

impl LookFiles {
    pub fn new() -> LookFiles {
        LookFiles::default()
    }

    pub fn get(&self, key: &str) -> Option<&[(PathBuf, bool)]> {
        self.0.get(key).map(Vec::as_slice)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn insert(&mut self, key: String, files: Vec<(PathBuf, bool)>) {
        self.0.insert(key, files);
    }
}

/// Bake every look the plans use (clips, the whole frame, and footage decoded for its effects)
/// into `dir`: the grade, then the LUT file read again and blended by its mix, in the stages of
/// `perception::look::stages`.
pub fn bake_looks(plans: &[RenderPlan], dir: &Path) -> Result<LookFiles, MediaError> {
    let mut files = LookFiles::new();
    let looks = plans.iter().flat_map(|p| {
        // A drawn source's look is the painter's.
        let painted = (p.segments.iter().filter_map(|s| s.paint.as_deref()))
            .chain(p.overlays.iter().filter_map(|o| o.paint.as_deref()))
            .filter(|paint| !paint.inputs.is_empty())
            .filter_map(|paint| paint.look.as_ref());
        p.segments
            .iter()
            .filter_map(|s| s.look.as_ref())
            .chain(p.overlays.iter().filter_map(|o| o.look.as_ref()))
            .chain(p.look.as_ref())
            .chain(painted)
    });
    for look in looks {
        bake_look(look, dir, &mut files)?;
    }
    Ok(files)
}

/// Bake one look into `dir`, once (`files` holds the looks baked before).
pub fn bake_look(
    look: &cinecut_model::look::Look,
    dir: &Path,
    files: &mut LookFiles,
) -> Result<(), MediaError> {
    let key = look.key();
    if files.contains_key(&key) {
        return Ok(());
    }
    let cube = match &look.lut {
        Some(l) => {
            let text = std::fs::read_to_string(&l.path)
                .map_err(|e| MediaError::Io(format!("cannot read LUT '{}': {e}", l.path)))?;
            let cube = cinecut_perception::look::parse_cube(&text)
                .map_err(|e| MediaError::Parse(format!("LUT '{}': {e}", l.path)))?;
            Some((cube, l.mix))
        }
        None => None,
    };
    let stages = cinecut_perception::look::stages(&look.grade, cube.as_ref().map(|(c, m)| (c, *m)));
    let n = files.len();
    let mut baked = Vec::with_capacity(stages.len());
    for (k, stage) in stages.iter().enumerate() {
        let file = dir.join(if k == 0 {
            format!("look{n}.cube")
        } else {
            format!("look{n}.{k}.cube")
        });
        std::fs::write(&file, stage.text()).map_err(|e| MediaError::Io(e.to_string()))?;
        baked.push((file, stage.is_table()));
    }
    files.insert(key, baked);
    Ok(())
}

/// How a look ends: back to limited-range BT.709 YUV. Only for a YUV picture after it: FFmpeg 6.1
/// applies the range to RGB too (later releases do not).
pub(crate) const LOOK_TO_YUV: &str = "scale=out_color_matrix=bt709:out_range=tv,";

/// The filters that apply a baked look, ending with a comma (empty without a look, or for a
/// look that changes nothing): to 16-bit RGB with the BT.709 matrix, its tables and cubes
/// ([`look_luts`]), back to limited-range BT.709 YUV. `alpha` keeps an alpha plane through them.
pub(crate) fn look_filter(
    look: Option<&cinecut_model::look::Look>,
    files: &LookFiles,
    alpha: bool,
) -> Result<String, MediaError> {
    let Some(look) = look else {
        return Ok(String::new());
    };
    let luts = look_luts(look, files)?;
    if luts.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "scale=in_color_matrix=bt709:in_range=tv,format={},{luts}{LOOK_TO_YUV}",
        if alpha { "gbrap16le" } else { "gbrp16le" },
    ))
}

/// The `lut1d` and `lut3d` filters of a baked look on 16-bit RGB, each ending with a comma.
pub fn look_luts(
    look: &cinecut_model::look::Look,
    files: &LookFiles,
) -> Result<String, MediaError> {
    let baked = files
        .get(&look.key())
        .ok_or_else(|| MediaError::Unsupported("a look was not baked before rendering".into()))?;
    let mut s = String::new();
    for (file, table) in baked {
        let file = file.to_string_lossy().replace('\'', "'\\''");
        if *table {
            s.push_str(&format!("lut1d=file='{file}':interp=linear,"));
        } else {
            s.push_str(&format!("lut3d=file='{file}':interp=tetrahedral,"));
        }
    }
    Ok(s)
}

/// Tone mapping of an HDR (PQ or HLG, BT.2020) picture to SDR BT.709: to linear light at a
/// 100-nit reference, to BT.709 primaries, Hable curve, back to the BT.709 transfer and
/// matrix. Needs FFmpeg's `zscale` (libzimg) and `tonemap`.
pub(crate) fn tonemap(p: &SourcePicture) -> String {
    match &p.hdr {
        Some(t) => format!(
            "zscale=tin={t}:min=bt2020nc:pin=bt2020:rin=tv:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,"
        ),
        None => String::new(),
    }
}

/// Drops the seek lead from a stream's sound (sample-exact).
pub(crate) fn lead_trim(off: Time, sr: u32) -> String {
    let n = off.to_samples(sr);
    if n > 0 {
        format!(",atrim=start_sample={n},asetpts=PTS-STARTPTS")
    } else {
        String::new()
    }
}

/// `atempo` stages that play sound at `speed` with its pitch kept, each within 0.5..2 (the
/// range every supported FFmpeg accepts); empty at normal speed.
fn atempo(speed: Speed) -> String {
    if speed.is_one() {
        return String::new();
    }
    let mut s = speed.as_f64();
    let mut out = String::new();
    while s > 2.0 {
        out.push_str(",atempo=2");
        s /= 2.0;
    }
    while s < 0.5 {
        out.push_str(",atempo=0.5");
        s /= 0.5;
    }
    out.push_str(&format!(",atempo={s:.6}"));
    out
}

/// A number for an FFmpeg expression.
fn num(v: f64) -> String {
    format!("{v:.6}")
}

/// A piecewise FFmpeg expression of `var` (seconds) through `(seconds, value, curve)` points,
/// each point's curve to the next, held before the first and after the last point — the same
/// curve as `cinecut_model::project::key_value`.
fn piecewise(points: &[(f64, f64, Curve)], var: &str) -> String {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return "0".into();
    };
    if points.len() == 1 {
        return num(first.1);
    }
    let mut e = num(last.1);
    for w in points.windows(2).rev() {
        let ((t0, v0, c), (t1, v1, _)) = (w[0], w[1]);
        let u = format!("({var}-{})/{}", num(t0), num((t1 - t0).max(1e-9)));
        let seg = match c.ease {
            Ease::Linear => format!("{}+({})*{u}", num(v0), num(v1 - v0)),
            Ease::Hold => num(v0),
            ease => {
                let (a, b) = c.span.unwrap_or((0.0, 1.0));
                let x = if c.span.is_none() {
                    format!("({u})")
                } else {
                    format!("({}+{}*{u})", num(a), num(b - a))
                };
                let f = match ease {
                    Ease::Ease => format!("{x}*{x}*(3-2*{x})"),
                    Ease::EaseIn => format!("{x}*{x}"),
                    _ => format!("{x}*(2-{x})"),
                };
                let (fa, fb) = (ease.f(a), ease.f(b));
                if c.span.is_none() {
                    format!("{}+({})*{f}", num(v0), num(v1 - v0))
                } else {
                    format!(
                        "{}+({})*({f}-{})/{}",
                        num(v0),
                        num(v1 - v0),
                        num(fa),
                        num((fb - fa).max(1e-12))
                    )
                }
            }
        };
        e = format!("if(lt({var},{}),{seg},{e})", num(t1));
    }
    format!("if(lt({var},{}),{},{e})", num(first.0), num(first.1))
}

fn key_points(keys: &[Key]) -> Vec<(f64, f64, Curve)> {
    keys.iter()
        .map(|k| (k.at.as_secs_f64(), k.v, k.curve))
        .collect()
}

/// `t` shifted by `offset` seconds, for expressions in item-local time.
fn local_t(var: &str, offset: f64) -> String {
    if offset == 0.0 {
        var.to_string()
    } else {
        format!("({var}+{})", num(offset))
    }
}

/// Volume keyframes in dB as a per-frame `volume` stage (frames of 256 samples, so a ramp
/// moves in 5 ms steps at 48 kHz); `offset` is the item-local time of the stream's start.
fn volume_keys(keys: &[Key], offset: f64) -> String {
    format!(
        ",asetnsamples=n=256:p=0,volume=volume='pow(10,({})/20)':eval=frame",
        piecewise(&key_points(keys), &local_t("t", offset))
    )
}

/// The frames a run keeps of a segment's graph: `skip..end` after resampling, of a source played
/// at `speed` (or along its time map, `pace`); with `kept` (footage that keeps its times,
/// `Seek::Kept`), decoded from near frame `skip`. A segment's own are `Cut::of`; footage that
/// cannot be seeked to a frame is decoded through one graph from the clip's start whatever frames
/// a part keeps (`painted::link`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut<'a> {
    /// The source's file.
    pub path: &'a str,
    pub speed: Speed,
    pub pace: Option<&'a Pace>,
    pub skip: i64,
    pub end: i64,
    pub kept: bool,
}

impl<'a> Cut<'a> {
    pub(crate) fn of(seg: &'a Segment) -> Cut<'a> {
        Cut {
            path: match &seg.source {
                SegmentSource::Media { path, .. } => path,
                SegmentSource::Gap => "",
            },
            speed: seg.speed,
            pace: seg.pace.as_deref(),
            skip: seg.skip,
            end: seg.skip + seg.frames,
            kept: seg.seek == Seek::Kept,
        }
    }

    /// The source its frames up to `end` play, from the in point.
    fn src_len(&self, fps: cinecut_model::time::Rate) -> Time {
        let t = fps.frames_to_time(self.end);
        match self.pace {
            Some(p) => p.src(t).saturating_sub(p.src_in),
            None => self.speed.src(t),
        }
    }
}

/// The input of a segment's source for the frames `cut` keeps of its graph from `src_in`, sought
/// before the first frame it needs, and how the graph reads it: footage that keeps its times
/// (`cut.kept`) starts decoding near frame `cut.skip` and drops the frames before it right after
/// `fps` (`Lead`).
pub(crate) fn segment_input(
    plan: &RenderPlan,
    cut: Cut<'_>,
    src_in: Time,
    path: &str,
    streams: &[Stream],
) -> (Vec<OsString>, Lead) {
    let cut_early = if cut.kept { cut.skip.max(0) } else { 0 };
    let later = match cut_early {
        0 => Time::ZERO,
        n => later(src_in, src_in.saturating_add(plan.fps.frames_to_time(n))),
    };
    let (args, lead) = input(
        path,
        (
            plan.entries.get(path).map(|e| e.as_ref()),
            plan.clocks.get(path),
        ),
        streams,
        seek_point(src_in),
        cut.src_len(plan.fps),
        later,
    );
    (
        args,
        Lead {
            cut: cut_early,
            ..lead
        },
    )
}

/// The first sample FFmpeg gives of sound at `sr` sought to `t`: `-ss` read to the microsecond,
/// truncated, then rounded to a sample, halves up (measured with WAV and FLAC at 44.1 and
/// 48 kHz, D60).
fn landed(t: Time, sr: u32) -> i64 {
    let us = i128::from(entry::micros(t));
    ((2 * us * i128::from(sr) + 1_000_000) / 2_000_000) as i64
}

/// Where a run of sound only reads the sound of a segment sought to its first frame
/// (`Seek::Frame`): the seek point and how far after it the segment's first sample lies. The
/// whole render reads the clip from `seek_point(clip_in)`, and the segment starts `skip`
/// samples (`Segment::skip_samples`) after the clip's first. A range or part reads it from
/// `skip` samples after the in point, sought half a second before as usual, when FFmpeg's
/// rounding of the two seeks to a sample (`landed`) puts that on the same sample of the
/// source, and otherwise from that sample's own time; both read the whole's samples where the
/// source has the film's sample rate (D60). Where a frame is a whole number of samples (23.976,
/// 24, 25, 30, 50 and 60 fps at 48 kHz) the first is the seek to the frame, `seek_point(src_in)`,
/// as before wherever that read the whole's sample (always where the in point lies on a sample).
fn heard(clip_in: Time, skip: i64, sr: u32) -> (Time, Time) {
    let (seek, off) = seek_point(clip_in);
    if skip == 0 {
        return (seek, off);
    }
    let first = |(seek, off): (Time, Time)| landed(seek, sr) + off.to_samples(sr);
    let target = first((seek, off)) + skip;
    let near = seek_point(clip_in.saturating_add(Time::from_samples(skip, sr)));
    if first(near) == target {
        return near;
    }
    let from = (target - SEEK_LEAD.to_samples(sr)).max(0);
    (
        Time::from_samples(from, sr),
        Time::from_samples(target - from, sr),
    )
}

/// The input of a segment's sound for a run of sound only (`streams` holds the sound alone):
/// from its clip's in point `src_in`, sought before it, or from the whole's sample at its start
/// (`heard`) when it is sought to its first frame (`src_in` is then that frame's).
fn sound_input(
    plan: &RenderPlan,
    seg: &Segment,
    src_in: Time,
    path: &str,
    streams: &[Stream],
) -> (Vec<OsString>, Lead) {
    let cut = Cut {
        kept: false,
        ..Cut::of(seg)
    };
    if seg.seek != Seek::Frame {
        return segment_input(plan, cut, src_in, path, streams);
    }
    let clip_in = src_in.saturating_sub(plan.fps.frames_to_time(seg.clip_frame));
    input(
        path,
        (
            plan.entries.get(path).map(|e| e.as_ref()),
            plan.clocks.get(path),
        ),
        streams,
        heard(clip_in, seg.skip_samples, plan.sample_rate),
        cut.src_len(plan.fps),
        Time::ZERO,
    )
}

/// A segment's picture from input `k`: resampled to the timeline rate, stretched, fitted,
/// converted, graded (`look`, from `look_filter`), letterboxed, padded by repeating its last
/// frame and cut to its frames. The look grades the picture, not the bars beside it.
pub(crate) fn segment_picture(
    k: usize,
    plan: &RenderPlan,
    cut: Cut<'_>,
    picture: &SourcePicture,
    lead: Lead,
    (w, h): (u32, u32),
    look: &str,
) -> String {
    let fit = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic{}",
        convert(picture)
    );
    let pad = format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,");
    fitted_segment_picture(k, plan, cut, picture, lead, (fit, pad), look)
}

/// [`segment_picture`] with the filters that bring the source to its place given (`fit`: to its
/// size, converting on the way, and onto black; see [`letterboxed`]): the painter's picture of a clip whose crop comes before
/// its effects, or of footage it places itself.
pub(crate) fn fitted_segment_picture(
    k: usize,
    plan: &RenderPlan,
    cut: Cut<'_>,
    picture: &SourcePicture,
    lead: Lead,
    (fit, pad): (String, String),
    look: &str,
) -> String {
    let skip = cut.skip - lead.cut;
    format!(
        "[{k}:v:0]{}{}{},setsar=1,format=yuv420p,{SDR709},tpad=stop_mode=clone:stop=-1,trim={}end_frame={},setpts=PTS-STARTPTS",
        timed(plan, (k, cut.path, picture), cut.speed, cut.pace, lead),
        stretch(picture),
        letterboxed(&fit, &pad, &tonemap(picture), look),
        if skip > 0 {
            format!("start_frame={skip}:")
        } else {
            String::new()
        },
        cut.end - lead.cut
    )
}

/// A picture fitted (`fit`, without a comma), tone mapped (`tonemap`) and graded (`look`) before
/// it is letterboxed (`pad`), so that a look leaves the bars black; without a look, letterboxed
/// first, as films without one always were. Ends without a comma.
pub(crate) fn letterboxed(fit: &str, pad: &str, tonemap: &str, look: &str) -> String {
    let body = if look.is_empty() {
        format!("{fit},{pad}{tonemap}")
    } else {
        format!("{fit},{tonemap}{look}{pad}")
    };
    body.trim_end_matches(',').to_string()
}

/// Where a V1 clip's transform puts its picture in a frame (`Place`), in pixels, all even: the
/// part of the picture cut (`crop`, in its pixels: the visible part of the transform's crop, a
/// little more where it reaches past the frame), scaled to `scaled`, the part of that inside the
/// frame (`visible`, x, y, w, h) laid at `at`. The same place and size as `Transform::rect` gives
/// within a pixel, so a clip shows on V1 as it does on V2 over black, at the cost of the part
/// shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placing {
    pub crop: (u32, u32, u32, u32),
    pub scaled: (u32, u32),
    pub visible: (u32, u32, u32, u32),
    pub at: (u32, u32),
    /// Nothing of the picture is in the frame: it is black.
    pub none: bool,
    /// The frame's size.
    pub frame: (u32, u32),
}

impl Placing {
    /// The placing of `place` in a frame of `(w, h)`; `None` when it does not move the picture.
    pub(crate) fn of(place: &Place, (w, h): (u32, u32)) -> Option<Placing> {
        if !place.moves((w, h)) {
            return None;
        }
        let r = place.transform.rect(place.src_size, (w, h))?;
        let (cx, cy, cw, ch) = r.crop;
        let (fw, fh) = (i64::from(w), i64::from(h));
        if !r.visible_in((w, h)) {
            return Some(Placing {
                crop: (cx, cy, cw, ch),
                scaled: (2, 2),
                visible: (0, 0, 2, 2),
                at: (0, 0),
                none: true,
                frame: (w, h),
            });
        }
        let x = Axis::of(cx, cw, r.x, r.w, fw);
        let y = Axis::of(cy, ch, r.y, r.h, fh);
        let none = x.shown < 2 || y.shown < 2;
        Some(Placing {
            crop: (x.cut, y.cut, x.cut_len, y.cut_len),
            scaled: (x.scaled, y.scaled),
            visible: (x.from, y.from, x.shown.max(2), y.shown.max(2)),
            at: (x.at, y.at),
            none,
            frame: (w, h),
        })
    }

    /// The filters that cut, scale and cut again (`convert`: the conversion `scale` does on the
    /// way), each ending with a comma; `pad` lays the result on black afterwards.
    pub(crate) fn cut_and_scale(&self, convert: &str) -> String {
        let (cx, cy, cw, ch) = self.crop;
        let (sw, sh) = self.scaled;
        let (vx, vy, vw, vh) = self.visible;
        let shown = match (vx, vy, vw, vh) == (0, 0, sw, sh) {
            true => String::new(),
            false => format!("crop={vw}:{vh}:{vx}:{vy},"),
        };
        format!("crop={cw}:{ch}:{cx}:{cy},scale={sw}:{sh}:flags=bicubic{convert},{shown}")
    }

    /// The filters that lay the picture on black in the frame, ending with a comma.
    pub(crate) fn pad(&self) -> String {
        let (w, h) = self.frame;
        let (x, y) = self.at;
        let black = match self.none {
            true => "drawbox=x=0:y=0:w=iw:h=ih:color=black:t=fill,",
            false => "",
        };
        format!("pad={w}:{h}:{x}:{y}:color=black,{black}")
    }
}

/// One side of a [`Placing`].
struct Axis {
    cut: u32,
    cut_len: u32,
    scaled: u32,
    /// Where the part shown starts in the scaled picture, and its length.
    from: u32,
    shown: u32,
    /// Where it lies in the frame.
    at: u32,
}

impl Axis {
    /// The picture's crop `c0..c0 + cl` scaled to `pl` and laid at `p0` (even, may be outside) in a
    /// frame of `f`.
    fn of(c0: u32, cl: u32, p0: i64, pl: u32, f: i64) -> Axis {
        let end = p0 + i64::from(pl);
        let (v0, v1) = (p0.max(0), end.min(f));
        if v0 == p0 && v1 == end {
            // Wholly inside on this side: as an overlay is drawn.
            return Axis {
                cut: c0,
                cut_len: cl,
                scaled: pl,
                from: 0,
                shown: pl,
                at: p0.max(0) as u32,
            };
        }
        let k = f64::from(pl) / f64::from(cl.max(1));
        let (lo, hi) = (f64::from(c0), f64::from(c0 + cl));
        // The part of the picture in the frame, two pixels more on each side cut by the frame's
        // edge, so the scaled part always reaches it; and as many more as bring that side onto an
        // even pixel of the frame by itself: rounded there, the picture would lie up to a pixel off.
        let even = |v: f64| (v / 2.0).round() * 2.0;
        let side = |from: f64, step: f64, edge: f64, origin: f64| {
            let (mut best, mut off) = (edge, f64::INFINITY);
            for n in 0..64 {
                let v = from + step * f64::from(n);
                if (edge - v) * step <= 0.0 {
                    break;
                }
                let e = ((v - origin) * k - even((v - origin) * k)).abs();
                if e < off - 1e-6 {
                    (best, off) = (v, e);
                }
            }
            best
        };
        let mut a = lo;
        if v0 > p0 {
            let from = ((lo + (v0 - p0) as f64 / k) / 2.0).floor() * 2.0 - 2.0;
            a = side(from, -2.0, lo, lo);
        }
        let mut b = hi;
        if v1 < end {
            let from = ((lo + (v1 - p0) as f64 / k) / 2.0).ceil() * 2.0 + 2.0;
            b = side(from, 2.0, hi, a);
        }
        let (a, b) = (a.max(lo), b.min(hi));
        let (a, b) = (a as u32, (b as u32).max(a as u32 + 2));
        let scaled = (even(f64::from(b - a) * k) as i64).max(2);
        let at = p0 + even((f64::from(a) - lo) * k) as i64;
        let (s0, s1) = (at.max(0), (at + scaled).min(f));
        Axis {
            cut: a,
            cut_len: b - a,
            scaled: scaled as u32,
            from: (s0 - at).max(0) as u32,
            shown: (s1 - s0).max(0) as u32,
            at: s0 as u32,
        }
    }
}

/// The opacity of a V1 clip's transform over black, on its whole frame (black stays black), as a
/// filter starting with a comma: a constant, or its keys from clip-local time `at` (seconds) at the
/// chain's first frame. Empty at full opacity.
pub(crate) fn place_opacity(place: &Place, at: f64) -> String {
    if !place.opacity.is_empty() {
        let a = piecewise(&key_points(&place.opacity), &local_t("T", at));
        return format!(
            ",geq=lum='16+(lum(X,Y)-16)*({a})':cb='128+(cb(X,Y)-128)*({a})':cr='128+(cr(X,Y)-128)*({a})'"
        );
    }
    let a = place.transform.opacity;
    if a >= 1.0 {
        return String::new();
    }
    let a = num(a.max(0.0));
    format!(",lutyuv=y='16+(val-16)*{a}':u='128+(val-128)*{a}':v='128+(val-128)*{a}'")
}

/// A V1 segment's picture placed by its transform (`Placing`), from input `k`: resampled to the
/// timeline rate, stretched, the part shown cut from the source and scaled once (detail comes
/// from the source), converted, graded (before it is laid on black, so the black stays black),
/// laid on black, padded by repeating its last frame and cut to its frames.
#[allow(clippy::too_many_arguments)]
pub(crate) fn placed_segment_picture(
    k: usize,
    plan: &RenderPlan,
    cut: Cut<'_>,
    picture: &SourcePicture,
    lead: Lead,
    look: &str,
    placing: &Placing,
) -> String {
    let skip = cut.skip - lead.cut;
    format!(
        "[{k}:v:0]{}{}{}{}{look}setsar=1,format=yuv420p,{SDR709},{}tpad=stop_mode=clone:stop=-1,trim={}end_frame={},setpts=PTS-STARTPTS",
        timed(plan, (k, cut.path, picture), cut.speed, cut.pace, lead),
        stretch(picture),
        placing.cut_and_scale(&convert(picture)),
        tonemap(picture),
        placing.pad(),
        if skip > 0 {
            format!("start_frame={skip}:")
        } else {
            String::new()
        },
        cut.end - lead.cut
    )
}

/// The frame of an overlay item its picture is decoded from: its start when a fade reaches
/// into the shown part (fades are on the full length) or decoding cannot start near a frame
/// (speed, a time map, a variable rate), otherwise the first frame shown. Footage that keeps its
/// times (`Seek::Kept`) is read through the graph from the item's start all the same, from later
/// (`overlay_input`).
pub(crate) fn overlay_skip(o: &PlannedOverlay) -> i64 {
    skip_for(o, o.seek != Seek::Start)
}

/// The item frame of an overlay's first frame in the graph: `overlay_skip`, except for a
/// painted picture, which holds only the frames the fades need however its source is decoded.
pub(crate) fn graph_skip(o: &PlannedOverlay) -> i64 {
    skip_for(o, o.seek != Seek::Start || o.paint.is_some())
}

fn skip_for(o: &PlannedOverlay, seekable: bool) -> i64 {
    let mut skip = if o.fade_in_frames > o.head || !seekable {
        0
    } else {
        o.head
    };
    if o.fade_out_frames > 0 {
        skip = skip.min(o.total_frames - o.fade_out_frames).max(0);
    }
    skip
}

/// The input of an overlay's source from item frame `skip`, for `needed` frames, and how the
/// graph reads it: footage sought to a frame from that frame, footage that keeps its times
/// (`Seek::Kept`) through the graph from the item's start, from later, the frames before `skip`
/// dropped right after `fps`.
pub(crate) fn overlay_input(
    plan: &RenderPlan,
    o: &PlannedOverlay,
    skip: i64,
    needed: i64,
) -> (Vec<OsString>, Lead) {
    let f = |k: i64| plan.fps.frames_to_time(k);
    // A paced overlay is never sought (`skip` is 0): its whole source from the in point.
    let (from, len, later, cut) = match &o.pace {
        Some(p) => (
            p.src_in,
            p.src(f(needed)).saturating_sub(p.src_in),
            Time::ZERO,
            0,
        ),
        None if o.seek == Seek::Kept && skip > 0 => (
            o.src_in,
            o.speed.src(f(skip + needed)),
            later(o.src_in, o.src_in.saturating_add(o.speed.src(f(skip)))),
            skip,
        ),
        None => (
            o.src_in.saturating_add(o.speed.src(f(skip))),
            o.speed.src(f(needed)),
            Time::ZERO,
            0,
        ),
    };
    let read = (
        plan.entries.get(&o.path).map(|e| e.as_ref()),
        plan.clocks.get(&o.path),
    );
    let (args, lead) = input(
        &o.path,
        read,
        &[Stream::Video],
        seek_point(from),
        len,
        later,
    );
    (args, Lead { cut, ..lead })
}

/// The prepared copy of the picture at `path` at `step` (`RenderPlan::stills`).
pub(crate) fn still_of<'p>(
    plan: &'p RenderPlan,
    path: &str,
    step: u8,
) -> Result<&'p cinecut_model::plan::PreparedStill, MediaError> {
    let key = cinecut_model::plan::still_key(path, step);
    plan.stills.get(&key).ok_or_else(|| {
        MediaError::Unsupported(format!(
            "the picture '{path}' was not prepared for rendering"
        ))
    })
}

/// The input of a picture's prepared copy, read whole: its one frame is decoded once per run
/// and repeated by the graph (`still_loop`), never decoded per frame.
pub(crate) fn still_input(still: &cinecut_model::plan::PreparedStill) -> Vec<OsString> {
    vec![
        "-protocol_whitelist".into(),
        "file".into(),
        "-i".into(),
        Backend::input(&still.file),
    ]
}

/// A picture's one frame, once converted, as `n` frames on the timeline's clock (`fps` gives the
/// stream that rate, which a raw output keeps; the picture's own is 25).
pub(crate) fn still_loop(plan: &RenderPlan, n: i64) -> String {
    format!(
        "loop=loop=-1:size=1,{},fps={}/{},trim=end_frame={n}",
        painted::clock(plan),
        plan.fps.num,
        plan.fps.den
    )
}

/// The filters that turn a picture's sRGB values into BT.709 limited range while `scale` brings
/// it to `w`x`h` (`yuva420p` keeps its transparency). The values of the picture are taken as
/// BT.709 values, as drawings take them (D46).
pub(crate) fn still_scale(alpha: bool, (w, h): (u32, u32)) -> String {
    format!(
        "scale={w}:{h}:flags=bicubic:out_color_matrix=bt709:out_range=tv,format={}",
        if alpha { "yuva420p" } else { "yuv420p" }
    )
}

/// A transparent picture of `size` laid over black (in RGB, exactly as premultiplying it), for a
/// result without transparency; `k` names its labels. `premultiply` would do the same, but
/// FFmpeg 8 and later then take the frames for premultiplied and lay pictures over them 16
/// levels too dark.
pub(crate) fn still_over_black(k: usize, (w, h): (u32, u32)) -> String {
    format!(
        "format=rgba[sb{k}];color=c=black:s={w}x{h},format=rgba[sk{k}];[sk{k}][sb{k}]overlay=format=rgb:shortest=1,"
    )
}

/// The crop `(x, y, w, h)` in pixels of a picture of upright size `src`, in pixels of its prepared
/// copy of size `prepared`: the same part of it, at least a pixel.
pub(crate) fn still_crop(
    (x, y, w, h): (u32, u32, u32, u32),
    src: (u32, u32),
    prepared: (u32, u32),
) -> (u32, u32, u32, u32) {
    let map = |v: u32, from: u32, to: u32| -> u32 {
        if from == 0 {
            return v;
        }
        ((u64::from(v) * u64::from(to) + u64::from(from) / 2) / u64::from(from)) as u32
    };
    let (px, py) = (
        map(x, src.0, prepared.0).min(prepared.0 - 1),
        map(y, src.1, prepared.1).min(prepared.1 - 1),
    );
    let pw = map(w, src.0, prepared.0).clamp(1, prepared.0 - px);
    let ph = map(h, src.1, prepared.1).clamp(1, prepared.1 - py);
    (px, py, pw, ph)
}

/// A picture on V1 from input `k`: fitted into the frame as V1 fits footage (`painted::fitted`
/// of its upright size `src`), or placed by its transform (`placing`, in pixels of its upright
/// size), converted and graded once (`look`, made with the picture's alpha where it has one, before
/// it is laid on black), then `n` frames of it.
pub(crate) fn still_segment_picture(
    k: usize,
    plan: &RenderPlan,
    still: &cinecut_model::plan::PreparedStill,
    n: i64,
    (w, h): (u32, u32),
    look: &str,
    placing: Option<&Placing>,
) -> String {
    if let Some(pl) = placing {
        let (px, py, pw, ph) = still_crop(pl.crop, still.upright, still.size);
        // Graded before it is laid over black where it is transparent, as without a transform.
        let (black, look) = match still.alpha {
            true => (format!("{look}{}", still_over_black(k, (pw, ph))), ""),
            false => (String::new(), look),
        };
        let (vx, vy, vw, vh) = pl.visible;
        let shown = match (vx, vy, vw, vh) == (0, 0, pl.scaled.0, pl.scaled.1) {
            true => String::new(),
            false => format!("crop={vw}:{vh}:{vx}:{vy},"),
        };
        return format!(
            "[{k}:v:0]crop={pw}:{ph}:{px}:{py},{black}{},{shown}{look}setsar=1,format=yuv420p,{SDR709},{}{}",
            still_scale(false, pl.scaled),
            pl.pad(),
            still_loop(plan, n)
        );
    }
    let r = painted::fitted(still.upright, (w, h));
    let black = match still.alpha {
        true => still_over_black(k, still.size),
        false => String::new(),
    };
    let scale = still_scale(false, (r.w.max(2), r.h.max(2)));
    let pad = format!("pad={w}:{h}:{}:{}:color=black,", r.x, r.y);
    // A look grades the picture: before it is laid over black where it is transparent (`look`
    // keeps its alpha then), and before the bars.
    let body = match (look.is_empty(), still.alpha) {
        (true, _) => format!("{black}{scale},{pad}"),
        (false, true) => format!("{look}{black}{scale},{pad}"),
        (false, false) => format!("{scale},{look}{pad}"),
    };
    format!(
        "[{k}:v:0]{body}setsar=1,format=yuv420p,{SDR709},{}",
        still_loop(plan, n)
    )
}

/// The input of a painted picture (an intermediate file).
fn painted_input(file: &Path) -> Vec<OsString> {
    vec![
        "-protocol_whitelist".into(),
        "file".into(),
        "-i".into(),
        Backend::input(file),
    ]
}

/// What a run reads besides the plan: one image per title, the baked looks, the painted
/// pictures, and the stretched sounds of clips with a time map (a sound run).
#[derive(Clone, Copy)]
struct Pictures<'a> {
    titles: &'a [TitleImage],
    looks: &'a LookFiles,
    painted: &'a PaintedFiles,
    stretched: &'a StretchedFiles,
}

/// Inputs and filter graph of a plan: the picture when `video`, the sound when `sound` (a
/// picture run builds no sound at all: with its sound sent to a null output, FFmpeg 9 hung
/// in about one run in twelve under load); `master` applies the plan's master stage when it
/// has one; `titles` holds one image per plan title (video only). The graph ends in `[vout]`
/// (with video) and `[aout]` (with sound).
fn build(
    plan: &RenderPlan,
    video: bool,
    sound: bool,
    master: bool,
    (w, h): (u32, u32),
    pictures: Pictures,
) -> Result<(Vec<OsString>, Vec<String>), MediaError> {
    let Pictures { titles, looks, .. } = pictures;
    if video && titles.len() != plan.titles.len() {
        return Err(MediaError::Unsupported(format!(
            "{} title images for {} titles",
            titles.len(),
            plan.titles.len()
        )));
    }
    if plan.segments.is_empty() {
        return Err(MediaError::Unsupported("nothing to render".into()));
    }
    let overlays = if video { plan.overlays.len() } else { 0 };
    let inputs = plan.inputs();
    if inputs > MAX_RENDER_INPUTS {
        return Err(MediaError::Unsupported(format!(
            "{inputs} inputs (segments, audio layers, overlays, titles) exceed {MAX_RENDER_INPUTS} per FFmpeg run; render in parts (plan::parts)"
        )));
    }
    let fps = plan.fps.ratio();
    let sr = plan.sample_rate;
    let mut args: Vec<OsString> = Vec::new();
    let mut graph: Vec<String> = Vec::new();
    let mut input = 0usize;
    let mut concat_in = String::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        let n = seg.frames;
        let s = seg.samples;
        let (vsrc, asrc) = match &seg.source {
            SegmentSource::Media {
                path,
                src_in,
                has_audio,
                picture,
                ..
            } => {
                let painted = match (&seg.paint, video) {
                    (Some(_), true) => {
                        Some(pictures.painted.get(&At::Segment(i)).ok_or_else(|| {
                            MediaError::Unsupported(format!(
                                "the painted picture of segment {i} was not made"
                            ))
                        })?)
                    }
                    _ => None,
                };
                // A clip with a time map is heard from its stretched sound.
                let stretched = match (sound && *has_audio, &seg.pace) {
                    (true, Some(_)) => {
                        Some(pictures.stretched.get(&Of::Segment(i)).ok_or_else(|| {
                            MediaError::Unsupported(format!(
                                "the stretched sound of segment {i} was not made"
                            ))
                        })?)
                    }
                    _ => None,
                };
                // Without video, a source without audio needs no input at all; a painted
                // picture replaces the source's, which then serves the sound only.
                let heard = *has_audio && stretched.is_none();
                let need = match painted {
                    None => video || heard,
                    Some(_) => sound && heard,
                };
                // Only a picture run starts decoding near the frame (`Seek::Kept`): the sound is
                // decoded from `src_in`, the same there for every codec (Opus and AC-3 were not
                // when sought).
                let cut = Cut {
                    kept: Cut::of(seg).kept && !sound,
                    ..Cut::of(seg)
                };
                // A picture's prepared copy, read whole (it has no sound).
                let still = match (picture.still > 0 && video && painted.is_none(), need) {
                    (true, true) => Some(still_of(plan, path, picture.still)?),
                    _ => None,
                };
                let (k, lead) = if let Some(st) = still {
                    args.extend(still_input(st));
                    input += 1;
                    (input - 1, Lead::none())
                } else if need {
                    // The streams of the input that the graph takes: FFmpeg counts timestamps
                    // from where they start.
                    let streams: Vec<Stream> = [
                        (video && painted.is_none()).then_some(Stream::Video),
                        (sound && heard).then_some(Stream::Audio),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    let (a, lead) = match video {
                        true => segment_input(plan, cut, *src_in, path, &streams),
                        false => sound_input(plan, seg, *src_in, path, &streams),
                    };
                    args.extend(a);
                    input += 1;
                    (input - 1, lead)
                } else {
                    let off = seek_point(*src_in).1;
                    let lead = Lead {
                        off,
                        ..Lead::none()
                    };
                    (usize::MAX, lead)
                };
                let off = lead.off;
                // With the alpha of a picture that has one, so that a look grades what it shows.
                let look = |alpha: bool| match video {
                    true => look_filter(seg.look.as_ref(), looks, alpha),
                    false => Ok(String::new()),
                };
                // A transform on V1: a painted picture has the frame's size.
                let place = seg.place.as_deref().map(|p| match painted {
                    Some(_) => Place {
                        src_size: (w, h),
                        ..p.clone()
                    },
                    None => p.clone(),
                });
                let placing = place.as_ref().and_then(|p| Placing::of(p, (w, h)));
                let mut v = match painted {
                    Some(file) => {
                        args.extend(painted_input(file));
                        input += 1;
                        let alpha = painted::segment_alpha(seg);
                        let look = look(alpha)?;
                        painted::segment_chain(
                            input - 1,
                            plan,
                            seg,
                            (w, h),
                            &look,
                            placing.as_ref(),
                        )
                    }
                    None => match (still, &placing) {
                        (Some(st), _) => {
                            let look = look(st.alpha)?;
                            still_segment_picture(k, plan, st, n, (w, h), &look, placing.as_ref())
                        }
                        (None, Some(pl)) => {
                            placed_segment_picture(k, plan, cut, picture, lead, &look(false)?, pl)
                        }
                        (None, None) => {
                            segment_picture(k, plan, cut, picture, lead, (w, h), &look(false)?)
                        }
                    },
                };
                if let Some(p) = &place {
                    let at = plan.fps.frames_to_time(seg.clip_frame).as_secs_f64();
                    v.push_str(&place_opacity(p, at));
                }
                let a = if let Some(file) = stretched {
                    args.extend(stretched::input(file));
                    input += 1;
                    format!(
                        "[{}:a:0]asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_len={s},atrim=end_sample={s},asetpts=round(N/SR/TB)",
                        input - 1
                    )
                } else if *has_audio {
                    // Timed by counting samples: a clip from after the end of its source's sound
                    // is all padding, which has no first timestamp to count from, and `concat`
                    // of FFmpeg before 9 refuses sound without timestamps. Rounded, as FFmpeg
                    // works N/SR/TB out in doubles and truncates it, at 44.1 kHz often to the
                    // sample before. Sought to its first frame, it has dropped the samples before
                    // it with the lead (`heard`; with the picture, from the frame).
                    let ss = match seg.seek {
                        Seek::Frame => 0,
                        _ => seg.skip_samples,
                    };
                    let end = ss + s;
                    format!(
                        "[{k}:a:0]{}{},aformat=sample_fmts=fltp:channel_layouts=stereo{}{},apad=whole_len={end},atrim={}end_sample={end},asetpts=round(N/SR/TB)",
                        lead.audio.filters(),
                        placed(sr),
                        lead_trim(off, sr),
                        atempo(seg.speed),
                        if ss > 0 {
                            format!("start_sample={ss}:")
                        } else {
                            String::new()
                        }
                    )
                } else {
                    format!("anullsrc=r={sr}:cl=stereo,atrim=end_sample={s},asetpts=PTS-STARTPTS")
                };
                (v, a)
            }
            SegmentSource::Gap => (
                format!(
                    "color=c=black:s={w}x{h}:r={fps},format=yuv420p,{SDR709},setsar=1,trim=end_frame={n},setpts=PTS-STARTPTS"
                ),
                format!("anullsrc=r={sr}:cl=stereo,atrim=end_sample={s},asetpts=PTS-STARTPTS"),
            ),
        };
        let mut v = vsrc;
        let mut a = asrc;
        // The fades lie on the clip (see `Segment::fade_in_frames`). When a range starts
        // inside one, the frames before the segment are padded (black, silent), faded with the
        // rest and cut off again: FFmpeg's fades cannot start before the first frame they get.
        let (fi, fo) = (seg.fade_in_frames, seg.fade_out_frames);
        let out_at = n + seg.fade_out_after - fo;
        let lead = if fi > 0 { seg.clip_frame } else { 0 }.max(if fo > 0 { -out_at } else { 0 });
        // The sound's fades lie on the clip's samples as the whole render has them, counted from
        // the start of the whole like the plan's (`skip_samples`): a fade-in over its first
        // F(fi), a fade-out over its last F(fo) (from its first sample when the clip has fewer).
        // The padding reaches back to the first fade that began before the segment, in samples:
        // where a frame is no whole number of samples, a fade-out can begin a sample before the
        // frame it begins in.
        let f = |k: i64| plan.fps.frames_to_samples(k, sr);
        let at = seg.timeline_start;
        let (ni, no) = (f(fi).max(1), f(fo).max(1));
        let skip = seg.skip_samples;
        let clip_samples = skip + s + f(at + n + seg.fade_out_after) - f(at + n);
        let out_from = (clip_samples - no).max(0);
        let mut padded_from = skip;
        if fi > 0 {
            padded_from = 0;
        }
        if fo > 0 {
            padded_from = padded_from.min(out_from);
        }
        let lead_samples = skip - padded_from;
        if lead > 0 {
            v.push_str(&format!(",tpad=start={lead}:start_mode=add:color=black"));
        }
        if lead_samples > 0 {
            a.push_str(&format!(",adelay=delays={lead_samples}S:all=1"));
        }
        if fi > 0 {
            v.push_str(&format!(
                ",fade=t=in:start_frame={}:nb_frames={fi}",
                lead - seg.clip_frame
            ));
            a.push_str(&format!(
                ",afade=t=in:start_sample={}:nb_samples={ni}",
                -padded_from
            ));
        }
        if fo > 0 {
            v.push_str(&format!(
                ",fade=t=out:start_frame={}:nb_frames={fo}",
                lead + out_at
            ));
            a.push_str(&format!(
                ",afade=t=out:start_sample={}:nb_samples={no}",
                out_from - padded_from
            ));
        }
        if lead > 0 {
            v.push_str(&format!(",trim=start_frame={lead},setpts=PTS-STARTPTS"));
        }
        if lead_samples > 0 {
            a.push_str(&format!(
                ",atrim=start_sample={lead_samples},asetpts=PTS-STARTPTS"
            ));
        }
        if seg.mute {
            a.push_str(",volume=0");
        } else if !seg.volume_keys.is_empty() {
            a.push_str(&volume_keys(&seg.volume_keys, seg.key_offset.as_secs_f64()));
        } else if seg.gain_db != 0.0 {
            a.push_str(&format!(",volume={:.3}dB", seg.gain_db));
        }
        if video {
            graph.push(format!("{v}[v{i}]"));
            concat_in.push_str(&format!("[v{i}]"));
        }
        if sound {
            graph.push(format!("{a}[a{i}]"));
            concat_in.push_str(&format!("[a{i}]"));
        }
        // A transition drawn by an effect: its painted picture, which `join_dissolves` puts
        // between the two clips.
        if video && seg.overlap.is_some() && seg.dissolve_in > 0 {
            let file = pictures.painted.get(&At::Overlap(i)).ok_or_else(|| {
                MediaError::Unsupported(format!(
                    "the painted transition into segment {i} was not made"
                ))
            })?;
            args.extend(painted_input(file));
            input += 1;
            let chain = painted::overlap_chain(input - 1, plan, seg.dissolve_in);
            graph.push(format!("{chain}[o{i}]"));
        }
    }
    let master = plan.master.filter(|_| master && sound);
    // Label of the mix before the master stage.
    let premaster = if master.is_some() { "apre" } else { "aout" };
    let concat_audio = if plan.audio_layers.is_empty() {
        premaster
    } else {
        "abed"
    };
    // With overlays or titles, the joined picture is `[vbase]` and the overlays produce `[vout]`.
    let frame_look = video && plan.look.is_some();
    let vlabel = if video && (overlays > 0 || !plan.titles.is_empty() || frame_look) {
        "vbase"
    } else {
        "vout"
    };
    let vout = if video {
        format!("[{vlabel}]")
    } else {
        String::new()
    };
    let dissolves = plan.segments.iter().any(|s| s.dissolve_in > 0);
    let roll = plan.pre_roll > 0 || plan.post_roll > 0;
    if !dissolves && !roll {
        // A join of the picture alone with a piece of one frame is put back on the clock (D66);
        // joined with the sound, each piece lasts as long as its sound, which is right.
        let reclock = video && !sound && one_frame(plan.segments.iter().map(|s| s.frames));
        let joined = if reclock {
            format!(",{}{vout}", painted::clock(plan))
        } else {
            vout
        };
        graph.push(format!(
            "{concat_in}concat=n={}:v={}:a={}{joined}{}",
            plan.segments.len(),
            u8::from(video),
            u8::from(sound),
            if sound {
                format!("[{concat_audio}]")
            } else {
                String::new()
            }
        ));
    } else {
        let (v, a) = join_dissolves(plan, &mut graph, video, sound);
        if roll {
            let end = plan.pre_roll + plan.total_frames;
            let aend = plan.pre_roll_samples + plan.total_samples;
            if video {
                graph.push(format!(
                    "[{v}]trim=start_frame={}:end_frame={end},setpts=PTS-STARTPTS[{vlabel}]",
                    plan.pre_roll
                ));
            }
            if sound {
                graph.push(format!(
                    "[{a}]apad=whole_len={aend},atrim=start_sample={}:end_sample={aend},asetpts=PTS-STARTPTS[{concat_audio}]",
                    plan.pre_roll_samples
                ));
            }
        } else {
            if video {
                graph.push(format!("[{v}]null[{vlabel}]"));
            }
            if sound {
                graph.push(format!("[{a}]anull[{concat_audio}]"));
            }
        }
    }
    if sound && !plan.audio_layers.is_empty() {
        let mut mix_in = String::from("[abed]");
        for (j, layer) in plan.audio_layers.iter().enumerate() {
            // Decode from the item start so fades keep their shape when the range starts
            // inside the item; the head is cut off afterwards. A clip with a time map is heard
            // from its stretched sound, which starts there too.
            let needed = layer.head + layer.samples;
            let mut a = if layer.pace.is_some() {
                let file = pictures.stretched.get(&Of::Layer(j)).ok_or_else(|| {
                    MediaError::Unsupported(format!(
                        "the stretched sound of audio layer {j} was not made"
                    ))
                })?;
                args.extend(stretched::input(file));
                input += 1;
                format!(
                    "[{}:a:0]asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_len={needed},atrim=end_sample={needed}",
                    input - 1
                )
            } else {
                // Sought half a second before the in point, as V1 is: decoders of AAC and MP3
                // gave other samples for their first 20 to 40 ms when they began at it (D61).
                let (seek, off) = seek_point(layer.src_in);
                args.extend(["-protocol_whitelist", "file"].iter().map(OsString::from));
                let read = entry::seek(
                    plan.entries.get(&layer.path).map(|e| e.as_ref()),
                    &[Stream::Audio],
                    seek,
                    seek,
                );
                args.extend(read.args);
                args.push("-t".into());
                args.push(
                    layer
                        .speed
                        .src(Time::from_samples(needed, sr))
                        .saturating_add(off)
                        .saturating_add(Time::from_millis(500))
                        .saturating_add(read.head)
                        .decimal_secs()
                        .into(),
                );
                args.push("-i".into());
                args.push(Backend::input(Path::new(&layer.path)));
                input += 1;
                format!(
                    "[{}:a:0]{}{},aformat=sample_fmts=fltp:channel_layouts=stereo{}{},apad=whole_len={needed},atrim=end_sample={needed}",
                    input - 1,
                    read.audio.filters(),
                    placed(sr),
                    lead_trim(off, sr),
                    atempo(layer.speed)
                )
            };
            if layer.fade_in_samples > 0 {
                a.push_str(&format!(
                    ",afade=t=in:start_sample=0:nb_samples={}",
                    layer.fade_in_samples
                ));
            }
            let fade_out_at = layer.item_samples - layer.fade_out_samples;
            if layer.fade_out_samples > 0 && fade_out_at < needed {
                a.push_str(&format!(
                    ",afade=t=out:start_sample={fade_out_at}:nb_samples={}",
                    layer.fade_out_samples
                ));
            }
            if !layer.volume_keys.is_empty() {
                // Decoded from the item start, so `t` is item-local here.
                a.push_str(&volume_keys(&layer.volume_keys, 0.0));
            } else if layer.gain_db != 0.0 {
                a.push_str(&format!(",volume={:.3}dB", layer.gain_db));
            }
            if layer.head > 0 {
                a.push_str(&format!(
                    ",atrim=start_sample={},asetpts=PTS-STARTPTS",
                    layer.head
                ));
            }
            if layer.offset > 0 {
                a.push_str(&format!(",adelay=delays={}S:all=1", layer.offset));
            }
            // Every mix input lasts the whole plan: on FFmpeg 6.1, amix ended the mix early
            // when a layer ended before the V1 sound (with time-stretched V1 sound, and with
            // `duration=first`).
            a.push_str(&format!(",apad=whole_len={}", plan.total_samples));
            graph.push(format!("{a}[m{j}]"));
            mix_in.push_str(&format!("[m{j}]"));
        }
        // Layers never extend past the plan, so `atrim` pins the exact sample count.
        graph.push(format!(
            "{mix_in}amix=inputs={}:normalize=0:duration=longest,atrim=end_sample={}[{premaster}]",
            plan.audio_layers.len() + 1,
            plan.total_samples
        ));
    }
    let mut base = "vbase".to_string();
    // `overlay` pairs pictures by timestamp. `concat` puts out microseconds and an offset in
    // seconds is rounded too, so at 60000/1001 fps an item came a frame late or left a frame
    // early and the picture below flashed at the cut. Every input is therefore put on the
    // timeline's clock, where frame k is k.
    if video && !(plan.overlays.is_empty() && plan.titles.is_empty()) {
        graph.push(format!("[vbase]{}[vclock]", painted::clock(plan)));
        base = "vclock".to_string();
    }
    for (j, o) in plan.overlays.iter().enumerate().filter(|_| video) {
        let Some(r) = o.transform.rect(o.src_size, (w, h)) else {
            return Err(MediaError::Unsupported(format!(
                "overlay '{}' has an empty picture",
                o.clip
            )));
        };
        let painted = match &o.paint {
            Some(_) => Some(pictures.painted.get(&At::Overlay(j)).ok_or_else(|| {
                MediaError::Unsupported(format!(
                    "the painted picture of overlay '{}' was not made",
                    o.clip
                ))
            })?),
            None => None,
        };
        let skip = graph_skip(o);
        let needed = o.head - skip + o.frames;
        let still = match painted {
            None if o.picture.still > 0 => Some(still_of(plan, &o.path, o.picture.still)?),
            _ => None,
        };
        let lead = match (painted, still) {
            (Some(file), _) => {
                args.extend(painted_input(file));
                Lead::none()
            }
            (None, Some(st)) => {
                args.extend(still_input(st));
                Lead::none()
            }
            (None, None) => {
                let (a, lead) = overlay_input(plan, o, skip, needed);
                args.extend(a);
                lead
            }
        };
        let k = input;
        input += 1;
        let (cx, cy, cw, ch) = r.crop;
        // A size or position with keys is the painter's (`Paint::placed`): its frames come here in
        // the frame's size, and only the opacity is left.
        let scale = format!("scale={}:{}", r.w, r.h);
        // Opacity keys count from the graph's first frame (item frame `skip`, or the item's start
        // when the frames before `skip` were dropped after `fps`, `lead.cut`).
        let at = plan.fps.frames_to_time(skip - lead.cut).as_secs_f64();
        // Opacity keys: `lut` has no time variable, so geq scales the alpha plane per frame.
        let opacity = (!o.opacity.is_empty()).then(|| {
            format!(
                "geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='alpha(X,Y)*({})'",
                piecewise(&key_points(&o.opacity), &local_t("T", at))
            )
        });
        // The alpha filters: fades (counted from the first decoded frame), then the opacity.
        let mut alpha = String::new();
        if o.fade_in_frames > 0 && skip == 0 {
            alpha.push_str(&format!(",fade=t=in:s=0:n={}:alpha=1", o.fade_in_frames));
        }
        let fade_out_at = o.total_frames - o.fade_out_frames - skip;
        if o.fade_out_frames > 0 && fade_out_at < needed {
            alpha.push_str(&format!(
                ",fade=t=out:s={fade_out_at}:n={}:alpha=1",
                o.fade_out_frames
            ));
        }
        if let Some(g) = &opacity {
            alpha.push_str(&format!(",{g}"));
        } else if o.transform.opacity < 1.0 {
            alpha.push_str(&format!(",lut=a=val*{:.4}", o.transform.opacity.max(0.0)));
        }
        let look = look_filter(o.look.as_ref(), looks, true)?;
        let mut c = match (painted, still) {
            // A picture: cropped, converted and scaled once.
            (None, Some(st)) => {
                let (px, py, pw, ph) = still_crop((cx, cy, cw, ch), st.upright, st.size);
                format!(
                    "[{k}:v:0]crop={pw}:{ph}:{px}:{py},{},{look}setsar=1,format=yuva420p,{SDR709},{}",
                    still_scale(true, (r.w, r.h)),
                    still_loop(plan, needed)
                )
            }
            (None, None) => format!(
                "[{k}:v:0]{}{}crop={cw}:{ch}:{cx}:{cy},{scale}:flags=bicubic{},{}{look}setsar=1,format=yuva420p,{SDR709},tpad=stop_mode=clone:stop=-1,trim=end_frame={needed}",
                timed(
                    plan,
                    (k, &o.path, &o.picture),
                    o.speed,
                    o.pace.as_deref(),
                    lead
                ),
                stretch(&o.picture),
                convert(&o.picture),
                tonemap(&o.picture),
            ),
            // The painted picture has the frame's size and is converted; only a drawing
            // without effects keeps its crop (in the picture's pixels) and look here.
            (Some(_), _) => {
                let crop = match o.transform.rect((w, h), (w, h)) {
                    Some(q) if o.transform.crop != [0.0; 4] => {
                        let (x, y, cw, ch) = q.crop;
                        format!("crop={cw}:{ch}:{x}:{y},")
                    }
                    _ => String::new(),
                };
                format!(
                    "[{k}:v:0]{},fps={fps}:start_time=0,{crop}{scale}:flags=bicubic,{look}setsar=1,format=yuva420p,{SDR709},trim=end_frame={needed}",
                    painted::clock(plan),
                )
            }
        };
        c.push_str(&alpha);
        if o.head > skip {
            c.push_str(&format!(",trim=start_frame={}", o.head - skip));
        }
        c.push_str(&format!(",{}+{}[o{j}]", painted::clock(plan), o.offset));
        graph.push(c);
        let next = if j + 1 == plan.overlays.len() && plan.titles.is_empty() && !frame_look {
            "vout".to_string()
        } else {
            format!("vo{j}")
        };
        graph.push(format!(
            "[{base}][o{j}]overlay=x={}:y={}:eof_action=pass:format=auto[{next}]",
            r.x, r.y
        ));
        base = next;
    }
    if frame_look {
        // The whole frame's look: after the overlays, before the titles.
        let next = if plan.titles.is_empty() {
            "vout"
        } else {
            "vlook"
        };
        graph.push(format!(
            "[{base}]{}format=yuv420p,{SDR709}[{next}]",
            look_filter(plan.look.as_ref(), looks, false)?
        ));
        base = next.to_string();
    }
    if video && !plan.titles.is_empty() {
        for (j, (t, img)) in plan.titles.iter().zip(titles).enumerate() {
            // The image loops for the title's full length; fades are on that length, then the
            // head (a range starting inside the title) is cut and the rest shifted to its
            // output frame.
            args.extend(["-framerate"].iter().map(OsString::from));
            args.push(fps.clone().into());
            args.extend(["-loop", "1", "-t"].iter().map(OsString::from));
            args.push(
                plan.fps
                    .frames_to_time(t.total_frames)
                    .saturating_add(Time::from_millis(500))
                    .decimal_secs()
                    .into(),
            );
            args.push("-i".into());
            args.push(Backend::input(&img.path));
            let k = input;
            input += 1;
            let mut c = format!("[{k}:v:0]trim=end_frame={},format=rgba", t.total_frames);
            if t.fade_in_frames > 0 {
                c.push_str(&format!(",fade=t=in:s=0:n={}:alpha=1", t.fade_in_frames));
            }
            if t.fade_out_frames > 0 {
                c.push_str(&format!(
                    ",fade=t=out:s={}:n={}:alpha=1",
                    t.total_frames - t.fade_out_frames,
                    t.fade_out_frames
                ));
            }
            if t.head > 0 {
                c.push_str(&format!(",trim=start_frame={}", t.head));
            }
            // Converted to YUV with the BT.709 matrix here: left to `overlay`, the RGBA input
            // made it blend the whole picture in RGB, converting V1 with a matrix chosen by
            // the FFmpeg version.
            c.push_str(&format!(
                ",scale=out_color_matrix=bt709:out_range=tv,format=yuva420p,{SDR709},{}+{}[t{j}]",
                painted::clock(plan),
                t.offset
            ));
            graph.push(c);
            let next = if j + 1 == plan.titles.len() {
                "vout".to_string()
            } else {
                format!("vt{j}")
            };
            graph.push(format!(
                "[{base}][t{j}]overlay=x={}:y={}:eof_action=pass:format=auto[{next}]",
                img.x, img.y
            ));
            base = next;
        }
    }
    if let Some(m) = master {
        // One gain, then a sample-peak limiter with its lookahead delay compensated
        // (`latency=1`) and auto-level off; apad/atrim pin the exact length.
        let t = plan.total_samples;
        graph.push(format!(
            "[apre]volume={:.3}dB,alimiter=limit={:.6}:level=0:latency=1,apad=whole_len={t},atrim=end_sample={t}[aout]",
            m.gain_db,
            10f64.powf(m.limit_db / 20.0).clamp(0.0625, 1.0)
        ));
    }
    Ok((args, graph))
}

/// The whole render as one FFmpeg run (picture and sound together), for inspecting the graph
/// in tests. Renders run the picture and the sound separately (`render_parts`).
#[cfg(test)]
pub fn compile(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    out: &Path,
    titles: &[TitleImage],
) -> Result<Vec<OsString>, MediaError> {
    let fps = plan.fps.ratio();
    let sr = plan.sample_rate;
    let mut args = graph_args(
        plan,
        true,
        profile,
        titles,
        &LookFiles::new(),
        &PaintedFiles::new(),
    )?;
    args.extend(
        ["-map", "[vtag]", "-map", "[aout]"]
            .iter()
            .map(OsString::from),
    );
    args.extend(video_args(encoder, profile, &fps));
    args.extend(aac_args(profile, sr));
    args.extend(
        ["-movflags", "+faststart", "-f", "mp4"]
            .iter()
            .map(OsString::from),
    );
    args.push(out.as_os_str().to_os_string());
    Ok(args)
}

/// The common head of a render command: inputs and the filter graph, picture labelled
/// `[vtag]` (SDR BT.709), sound `[aout]` when `sound`.
fn graph_args(
    plan: &RenderPlan,
    sound: bool,
    profile: Profile,
    titles: &[TitleImage],
    looks: &LookFiles,
    painted: &PaintedFiles,
) -> Result<Vec<OsString>, MediaError> {
    let (inputs, mut graph) = build(
        plan,
        true,
        sound,
        true,
        output_size(plan, profile),
        Pictures {
            titles,
            looks,
            painted,
            stretched: &StretchedFiles::new(),
        },
    )?;
    // The frames carry their colour properties into the encoder: SDR BT.709, limited range.
    graph.push(format!("[vout]{SDR709}[vtag]"));
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    Ok(args)
}

/// Picture encoding: the encoder, SDR BT.709 tags, constant frame rate.
fn video_args(encoder: &str, profile: Profile, fps: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = encoder_args(encoder, profile)
        .into_iter()
        .map(OsString::from)
        .collect();
    args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-r",
            fps,
        ]
        .iter()
        .map(OsString::from),
    );
    args
}

/// Sound encoding: stereo AAC at the plan's rate.
fn aac_args(profile: Profile, sr: u32) -> Vec<OsString> {
    let abr = if profile == Profile::Preview {
        "96k"
    } else {
        "192k"
    };
    let mut args: Vec<OsString> = ["-c:a", "aac", "-b:a", abr, "-ac", "2", "-ar"]
        .iter()
        .map(OsString::from)
        .collect();
    args.push(sr.to_string().into());
    args
}

/// The picture of one part of a render in parts, encoded as the final file's, to `video`
/// (a picture-only graph: `compile_part_sound` writes the sound).
pub fn compile_part_picture(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    video: &Path,
    titles: &[TitleImage],
    looks: &LookFiles,
) -> Result<Vec<OsString>, MediaError> {
    compile_part_picture_painted(
        plan,
        profile,
        encoder,
        video,
        titles,
        looks,
        &PaintedFiles::new(),
    )
}

/// `compile_part_picture` for a plan with painted pictures, read from `painted` (made by
/// `render_parts_painted`).
pub fn compile_part_picture_painted(
    plan: &RenderPlan,
    profile: Profile,
    encoder: &str,
    video: &Path,
    titles: &[TitleImage],
    looks: &LookFiles,
    painted: &PaintedFiles,
) -> Result<Vec<OsString>, MediaError> {
    let fps = plan.fps.ratio();
    let mut args = graph_args(plan, false, profile, titles, looks, painted)?;
    args.extend(["-map", "[vtag]"].iter().map(OsString::from));
    args.extend(video_args(encoder, profile, &fps));
    args.extend(["-an", "-f", "mp4"].iter().map(OsString::from));
    args.push(video.as_os_str().to_os_string());
    Ok(args)
}

/// The sound of one part of a render in parts, master stage included, as stereo f32 PCM in
/// a WAV file. Its own run without video: in one run with the picture, FFmpeg 6.1 ended the
/// sound of a part early after a dissolve (the picture was right).
pub fn compile_part_sound(plan: &RenderPlan, audio: &Path) -> Result<Vec<OsString>, MediaError> {
    compile_part_sound_stretched(plan, audio, &StretchedFiles::new())
}

/// `compile_part_sound` for a plan with clips that have a time map, whose stretched sounds are
/// read from `stretched` (made by `render_parts_painted`).
pub fn compile_part_sound_stretched(
    plan: &RenderPlan,
    audio: &Path,
    stretched: &StretchedFiles,
) -> Result<Vec<OsString>, MediaError> {
    let (inputs, graph) = build(
        plan,
        false,
        true,
        true,
        (plan.width, plan.height),
        Pictures {
            titles: &[],
            looks: &LookFiles::new(),
            painted: &PaintedFiles::new(),
            stretched,
        },
    )?;
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        ["-map", "[aout]", "-c:a", "pcm_f32le", "-ac", "2", "-ar"]
            .iter()
            .map(OsString::from),
    );
    args.push(plan.sample_rate.to_string().into());
    args.extend(["-f", "wav"].iter().map(OsString::from));
    args.push(audio.as_os_str().to_os_string());
    Ok(args)
}

/// Arguments that write the plan's sound mix, before the master stage, as interleaved stereo
/// f32 PCM to stdout. Video is not decoded.
pub fn compile_mix(plan: &RenderPlan) -> Result<Vec<OsString>, MediaError> {
    compile_mix_stretched(plan, &StretchedFiles::new())
}

/// `compile_mix` reading the stretched sounds of clips with a time map from `stretched`.
fn compile_mix_stretched(
    plan: &RenderPlan,
    stretched: &StretchedFiles,
) -> Result<Vec<OsString>, MediaError> {
    let (inputs, graph) = build(
        plan,
        false,
        true,
        false,
        (plan.width, plan.height),
        Pictures {
            titles: &[],
            looks: &LookFiles::new(),
            painted: &PaintedFiles::new(),
            stretched,
        },
    )?;
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        [
            "-map",
            "[aout]",
            "-c:a",
            "pcm_f32le",
            "-f",
            "f32le",
            "-ac",
            "2",
            "-ar",
        ]
        .iter()
        .map(OsString::from),
    );
    args.push(plan.sample_rate.to_string().into());
    args.push("pipe:1".into());
    Ok(args)
}

/// Measure the plan's sound mix (before the master stage): decode it to PCM with FFmpeg and
/// analyse it in Rust (sample peak, BS.1770 integrated loudness).
/// Measure the sound mix of consecutive plans (the parts of a timeline, or one plan) as one
/// signal: each part's PCM is streamed into the same analyzer, in order.
pub fn measure_mix(
    backend: &Backend,
    parts: &[RenderPlan],
    cancel: &CancelToken,
) -> Result<AudioAnalysis, MediaError> {
    let Some(first) = parts.first() else {
        return Err(MediaError::Unsupported("nothing to measure".into()));
    };
    let mut an = AudioAnalyzer::new(first.sample_rate, 2, AudioParams::default());
    let mut samples: Vec<f32> = Vec::with_capacity(8192);
    for plan in parts {
        // Clips with a time map are heard from their stretched sounds, made for the run.
        let dir = crate::tmp::TempDir::new("stretched")?;
        let stretched = stretched::make_all(backend, plan, dir.path(), cancel)?;
        let args = compile_mix_stretched(plan, &stretched)?;
        let fin = process::run_stream(
            &backend.ffmpeg,
            &args,
            Limits {
                timeout: render_timeout(plan, Profile::Preview),
                max_stdout: usize::MAX,
            },
            cancel,
            4096 * 8,
            |_| None,
            &mut |buf| {
                samples.clear();
                samples.extend(
                    buf.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                );
                an.push(&samples);
                true
            },
        )?;
        process::check(&fin, "mix measurement")?;
    }
    Ok(an.finish())
}

/// Join the segment streams `[v{i}][a{i}]` (`[a{i}]` only without video): runs separated by
/// hard cuts are concatenated, runs are joined by `xfade` (picture) and `acrossfade` (sound)
/// over each dissolve. Returns the labels of the joined picture and sound.
fn join_dissolves(
    plan: &RenderPlan,
    graph: &mut Vec<String>,
    video: bool,
    sound: bool,
) -> (String, String) {
    let fps = plan.fps;
    // xfade needs equal time bases; concat outputs microseconds, segments 1/fps.
    let tb = format!("{}/{}", fps.den, fps.num);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if seg.dissolve_in == 0 => r.1 = i + 1,
            _ => runs.push((i, i + 1)),
        }
    }
    // Joins that have a piece of one frame count their frames again (D66).
    let n = |pieces: &[i64]| {
        if one_frame(pieces.iter().copied()) {
            ",setpts=N"
        } else {
            ""
        }
    };
    let mut acc: Option<(String, String, i64)> = None;
    for (r, &(lo, hi)) in runs.iter().enumerate() {
        let frames: i64 = plan.segments[lo..hi].iter().map(|s| s.frames).sum();
        let lengths: Vec<i64> = plan.segments[lo..hi].iter().map(|s| s.frames).collect();
        let (v, a) = if hi - lo == 1 {
            (format!("v{lo}"), format!("a{lo}"))
        } else {
            let ins: String = (lo..hi)
                .map(|i| match (video, sound) {
                    (true, true) => format!("[v{i}][a{i}]"),
                    (true, false) => format!("[v{i}]"),
                    _ => format!("[a{i}]"),
                })
                .collect();
            match (video, sound) {
                (true, true) => {
                    graph.push(format!("{ins}concat=n={}:v=1:a=1[rc{r}][ra{r}]", hi - lo));
                    graph.push(format!("[rc{r}]settb=expr={tb}{}[rv{r}]", n(&lengths)));
                }
                (true, false) => {
                    graph.push(format!("{ins}concat=n={}:v=1:a=0[rc{r}]", hi - lo));
                    graph.push(format!("[rc{r}]settb=expr={tb}{}[rv{r}]", n(&lengths)));
                }
                _ => graph.push(format!("{ins}concat=n={}:v=0:a=1[ra{r}]", hi - lo)),
            }
            (format!("rv{r}"), format!("ra{r}"))
        };
        acc = Some(match acc {
            None => (v, a, frames),
            Some((av, aa, af)) => {
                let seg = &plan.segments[lo];
                let d = seg.dissolve_in;
                if video && seg.overlap.is_some() {
                    // A transition drawn by an effect replaces the overlap: the outgoing run
                    // without its last frames, the painted picture, the incoming run without its
                    // first; the same frame count as a dissolve of that length.
                    graph.push(format!("[{av}]trim=end_frame={}[ta{r}]", af - d));
                    graph.push(format!(
                        "[{v}]trim=start_frame={d},setpts=PTS-STARTPTS[tb{r}]"
                    ));
                    graph.push(format!(
                        "[ta{r}][o{lo}][tb{r}]concat=n=3:v=1:a=0,settb=expr={tb}{}[xv{r}]",
                        n(&[af - d, d, frames - d])
                    ));
                } else if let (true, Some(c)) = (video, seg.transition.dip()) {
                    // Half the overlap each: the end of the outgoing run fades to the colour,
                    // the incoming run (its first half dropped) fades in from it.
                    let (d1, d2) = (d / 2, d - d / 2);
                    graph.push(format!(
                        "[{av}]trim=end_frame={},fade=t=out:start_frame={}:nb_frames={d1}:color={c}[da{r}]",
                        af - d2,
                        af - d
                    ));
                    graph.push(format!(
                        "[{v}]trim=start_frame={d1},setpts=PTS-STARTPTS,fade=t=in:start_frame=0:nb_frames={d2}:color={c}[db{r}]"
                    ));
                    graph.push(format!(
                        "[da{r}][db{r}]concat=n=2:v=1:a=0,settb=expr={tb}{}[xv{r}]",
                        n(&[af - d2, frames - d1])
                    ));
                } else if video {
                    graph.push(format!(
                        "[{av}][{v}]xfade=transition={}:duration={}:offset={}[xv{r}]",
                        seg.transition.xfade(),
                        fps.frames_to_time(d).decimal_secs(),
                        fps.frames_to_time(af - d).decimal_secs()
                    ));
                }
                if sound {
                    graph.push(format!(
                        "[{aa}][{a}]acrossfade=ns={}:c1=tri:c2=tri[xa{r}]",
                        seg.dissolve_in_samples
                    ));
                }
                (format!("xv{r}"), format!("xa{r}"), af + frames - d)
            }
        });
    }
    match acc {
        Some((v, a, _)) => (v, a),
        None => ("v0".into(), "a0".into()),
    }
}

/// Whether pieces joined by `concat` include one of a single frame. `concat` times a piece of
/// picture by the mean distance of its frames, which a single frame does not have: the piece
/// got no length, the next began on its timestamp, and the encoder's constant rate dropped or
/// moved frames. Such a join counts its frames again, at the timeline's rate (D66).
fn one_frame(pieces: impl IntoIterator<Item = i64>) -> bool {
    pieces.into_iter().any(|n| n == 1)
}

fn render_timeout(plan: &RenderPlan, profile: Profile) -> Duration {
    let secs = plan.duration().as_secs_f64().max(1.0);
    let factor = if profile == Profile::Preview {
        4.0
    } else {
        12.0
    };
    Duration::from_secs(60 + (secs * factor) as u64)
}

fn temp_sibling(out: &Path) -> PathBuf {
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "render".into());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    out.with_file_name(format!(".{name}.{}-{stamp}.part.mp4", std::process::id()))
}

/// What every render needs from the FFmpeg build; returns the video encoder.
fn preflight(backend: &Backend, plans: &[RenderPlan]) -> Result<String, MediaError> {
    let encoder = backend.caps.video_encoder.clone().ok_or_else(|| {
        MediaError::Unsupported("no usable video encoder in this FFmpeg build".into())
    })?;
    if !backend.caps.missing_filters.is_empty() {
        return Err(MediaError::Unsupported(format!(
            "FFmpeg lacks required filters: {}",
            backend.caps.missing_filters.join(", ")
        )));
    }
    let hdr = plans.iter().any(|plan| {
        plan.segments.iter().any(
            |s| matches!(&s.source, SegmentSource::Media { picture, .. } if picture.hdr.is_some()),
        ) || plan.overlays.iter().any(|o| o.picture.hdr.is_some())
    });
    if hdr && !backend.caps.tonemap {
        return Err(MediaError::Unsupported(
            "HDR sources need FFmpeg's zscale (libzimg) and tonemap filters, which this build lacks".into(),
        ));
    }
    Ok(encoder)
}

/// An FFmpeg concat list of `files` that follow each other, with their lengths in units of which
/// `num/den` make a second (frames or samples). The demuxer starts each file where the one before
/// ended, by its `duration` here, else by the length the file states, which is rounded: FFmpeg 9.1
/// writes the edit list of a part encoded at 24, 30 or 60 fps in milliseconds and rounds it down
/// for some orders of B-frames (20 frames at 30 fps, 666.67 ms, said 666, and the next part
/// started 0.65 ms early: D50), and a WAV's length reaches it rounded to a microsecond. The
/// durations are the planned lengths in microseconds, rounded from the start of the whole, so
/// each file starts within half a microsecond of its exact time, which the demuxer rounds to the
/// file's time base.
fn concat_list(files: &[(PathBuf, i64)], (num, den): (u32, u32)) -> String {
    let micros = |n: i64| {
        div_round(
            i128::from(n) * i128::from(den) * 1_000_000,
            i128::from(num.max(1)),
        ) as i64
    };
    let mut list = String::new();
    let mut start = 0;
    for (file, length) in files {
        let d = micros(start + length) - micros(start);
        start += length;
        list.push_str(&format!(
            "file '{}'\nduration {}.{:06}\n",
            file.to_string_lossy().replace('\'', "'\\''"),
            d / 1_000_000,
            d % 1_000_000
        ));
    }
    list
}

/// Rendered part pictures and sounds kept between renders (previews and finals, each in a
/// cache of its own), keyed by their FFmpeg arguments: the same arguments, the same FFmpeg
/// build, the same renderer and the same input files give the same output, so a part whose plan
/// did not change is joined from the cache instead of rendered. Each kept file has a sum beside
/// it (`<file>.sum`); a file that does not match it is never used (D74).
#[derive(Debug, Clone)]
pub struct PartCache {
    pub dir: PathBuf,
    /// Size above which the least recently used entries are removed.
    pub cap_bytes: u64,
    /// Whether painted pictures are kept too (previews). A final's are made beside the output
    /// and deleted after their part, as without a cache: at the film's size they would fill
    /// the cache with what only a changed effect reuses.
    pub painted: bool,
}

impl PartCache {
    pub fn new(dir: PathBuf, cap_bytes: u64) -> PartCache {
        PartCache {
            dir,
            cap_bytes,
            painted: true,
        }
    }

    /// A cache of parts that keeps no painted pictures (finals).
    pub fn parts_only(dir: PathBuf, cap_bytes: u64) -> PartCache {
        PartCache {
            dir,
            cap_bytes,
            painted: false,
        }
    }

    /// The key of a run: its arguments with the output path left out, files written for this
    /// render (title images, baked looks, under `temp`) replaced by their content, files in
    /// `named` by the name given (painted pictures, by their own keys), and other input files
    /// identified by size and modification time as well as path; with the renderer's version
    /// and the FFmpeg build (`Backend::build`).
    pub(crate) fn key(
        &self,
        backend: &Backend,
        args: &[OsString],
        out: &Path,
        temp: &[&Path],
        named: &[(String, String)],
    ) -> String {
        let mut swaps: Vec<(String, String)> = named.to_vec();
        for dir in temp {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                if let Ok(bytes) = std::fs::read(e.path()) {
                    swaps.push((
                        e.path().display().to_string(),
                        format!("#{:016x}", cinecut_model::project::fnv1a64(&bytes)),
                    ));
                }
            }
        }
        let out = out.display().to_string();
        let mut data = format!(
            "cinecut-part-2 {RENDER_VERSION}\n{}\n{}\n",
            backend.caps.version,
            backend.build()
        );
        for a in args {
            let mut a = a.to_string_lossy().into_owned();
            if a == out {
                a = "<out>".into();
            }
            for (from, to) in &swaps {
                if a.contains(from.as_str()) {
                    a = a.replace(from.as_str(), to);
                }
            }
            if let Some(path) = a.strip_prefix("file:")
                && let Ok(m) = std::fs::metadata(path)
            {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                a.push_str(&format!("|{}|{mtime}", m.len()));
            }
            data.push_str(&a);
            data.push('\n');
        }
        let h = |salt: &str| cinecut_model::project::fnv1a64(format!("{salt}{data}").as_bytes());
        format!("{:016x}{:016x}", h(""), h("second half "))
    }

    /// Whether `file` is in the cache and whole: its length and content match the sum kept
    /// beside it. Marks it as recently used; a file that does not match is removed, so it is
    /// made again.
    fn take(&self, file: &Path) -> bool {
        let Ok(f) = std::fs::File::options().append(true).open(file) else {
            return false;
        };
        let whole = std::fs::read_to_string(sum_of(file))
            .ok()
            .is_some_and(|kept| sum(file).is_some_and(|now| now == kept.trim()));
        if !whole {
            drop(f);
            let _ = std::fs::remove_file(file);
            let _ = std::fs::remove_file(sum_of(file));
            return false;
        }
        let _ = f.set_modified(std::time::SystemTime::now());
        true
    }

    /// Put `tmp`, a finished run's output, into the cache as `file`, with its sum beside it.
    fn keep(&self, tmp: &Path, file: &Path) -> Result<(), MediaError> {
        let kept = (|| {
            let s = sum(tmp).ok_or_else(|| std::io::Error::other("cannot read a part"))?;
            let pending = self.pending(&sum_of(file));
            std::fs::write(&pending, s)?;
            std::fs::rename(&pending, sum_of(file))
                .inspect_err(|_| {
                    let _ = std::fs::remove_file(&pending);
                })
                .and_then(|()| std::fs::rename(tmp, file))
        })();
        kept.map_err(|e| {
            let _ = std::fs::remove_file(tmp);
            MediaError::Io(e.to_string())
        })
    }

    /// A temporary name in the cache for a run that will become `file`.
    fn pending(&self, file: &Path) -> PathBuf {
        let _ = std::fs::create_dir_all(&self.dir);
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = file.as_os_str().to_os_string();
        name.push(format!(".pending-{}-{n}", std::process::id()));
        PathBuf::from(name)
    }

    /// Remove the least recently used entries above the cap, and pending files older than an
    /// hour (left by runs that were killed).
    fn trim(&self) {
        self.trim_keeping(&[]);
    }

    /// `trim`, never removing the files in `keep` (what a render still needs).
    fn trim_keeping(&self, keep: &[PathBuf]) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = std::time::SystemTime::now();
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        let mut sums = Vec::new();
        for e in entries.flatten() {
            let Ok(m) = e.metadata() else { continue };
            let t = m.modified().unwrap_or(now);
            let path = e.path();
            if path.to_string_lossy().contains(".pending-") {
                if now.duration_since(t).is_ok_and(|d| d.as_secs() > 3600) {
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            // Sums go with their files.
            if path.extension().is_some_and(|x| x == "sum") {
                sums.push((path, m.len()));
                continue;
            }
            files.push((t, m.len(), path));
        }
        let mut total: u64 = (files.iter().map(|f| f.1))
            .chain(sums.iter().map(|s| s.1))
            .sum();
        files.sort();
        for (_, len, path) in files {
            if total <= self.cap_bytes {
                break;
            }
            if !keep.contains(&path) && std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
        // Sums whose file is gone (removed now, or by hand).
        for (s, _) in sums {
            if !s.with_extension("").exists() {
                let _ = std::fs::remove_file(s);
            }
        }
    }
}

/// Where the sum of kept `file` is.
fn sum_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".sum");
    PathBuf::from(name)
}

/// The length and a hash of the content of `file`, to tell a kept file that was damaged. Words
/// of 8 bytes go to four lanes in turn, each `(lane ^ word) * odd` (as FNV-1a, a word at a time):
/// a step is one-to-one for a given word, so a file that differs in any one word, or in its
/// length, never has the same sum. Fast enough to read a part at the speed of the disk.
fn sum(file: &Path) -> Option<String> {
    use std::io::Read;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut f = std::fs::File::open(file).ok()?;
    let mut buf = vec![0u8; 1 << 20];
    let mut lanes: [u64; 4] = [
        0xcbf2_9ce4_8422_2325,
        0x6c62_272e_07bb_0142,
        0x9e37_79b9_7f4a_7c15,
        0x2545_f491_4f6c_dd1d,
    ];
    let mut len = 0u64;
    loop {
        // A whole block, unless the file ends in it.
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..]).ok()? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 {
            break;
        }
        // The last block's tail is padded with zeros (the length tells it apart).
        let padded = n.div_ceil(32) * 32;
        buf[n..padded].fill(0);
        for row in buf[..padded].as_chunks::<32>().0 {
            for (lane, w) in lanes.iter_mut().zip(row.as_chunks::<8>().0) {
                *lane = (*lane ^ u64::from_le_bytes(*w)).wrapping_mul(PRIME);
            }
        }
        len += n as u64;
        if n < buf.len() {
            break;
        }
    }
    let [a, b, c, d] = lanes;
    Some(format!("{len} {a:016x}{b:016x}{c:016x}{d:016x}"))
}

/// Parts shorter than this may be encoded with less reordering delay than longer ones: x264
/// sets its delay when the frame after its B-frame delay arrives, so a part of up to 2 frames
/// has none. Every part of at least this many frames has the full delay of the encoder's
/// settings, which are the same for all parts of a render.
const SHORT_PART: i64 = 8;

/// The parts (by their lengths in frames) whose decode delays the join reads: none when no
/// part is shorter than `SHORT_PART`, since all then share one delay; else the short ones and
/// the first longer one, which stands for all longer ones.
fn delay_probes(lengths: &[i64]) -> Vec<usize> {
    if lengths.iter().all(|&n| n >= SHORT_PART) {
        return Vec::new();
    }
    let long = lengths.iter().position(|&n| n >= SHORT_PART);
    (0..lengths.len())
        .filter(|&k| lengths[k] < SHORT_PART || Some(k) == long)
        .collect()
}

/// The largest decode delay of the part pictures `files`, in frames (how far a part's first
/// decode time lies before its first display time), when they do not all have the same.
fn uneven_delay(
    backend: &Backend,
    files: &[PathBuf],
    fps: cinecut_model::time::Rate,
    cancel: &CancelToken,
) -> Result<Option<i64>, MediaError> {
    if files.len() < 2 {
        return Ok(None);
    }
    let mut delays = Vec::new();
    for f in files {
        let mut args: Vec<OsString> = [
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "%+#1",
            "-show_entries",
            "packet=pts,dts:stream=time_base",
            "-of",
            "json",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        args.push(Backend::input(f));
        let (out, fin) = process::run(&backend.ffprobe, &args, Limits::secs(30), cancel)?;
        process::check(&fin, "reading the decode times of a part")?;
        let v: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| MediaError::Parse(e.to_string()))?;
        let tb = v["streams"][0]["time_base"].as_str().unwrap_or("");
        let (tn, td) = tb
            .split_once('/')
            .and_then(|(n, d)| Some((n.parse::<i128>().ok()?, d.parse::<i128>().ok()?)))
            .filter(|&(n, d)| n > 0 && d > 0)
            .ok_or_else(|| MediaError::Parse(format!("time base '{tb}' of a part")))?;
        let packet = &v["packets"][0];
        let (pts, dts) = (packet["pts"].as_i64(), packet["dts"].as_i64());
        let ahead = i128::from(pts.unwrap_or(0) - dts.unwrap_or(0)).max(0);
        // In frames, to the nearest.
        let (num, den) = (ahead * tn * i128::from(fps.num), td * i128::from(fps.den));
        delays.push(((2 * num + den) / (2 * den)) as i64);
    }
    let max = delays.iter().copied().max().unwrap_or(0);
    Ok(delays.iter().any(|&d| d != max).then_some(max))
}

/// Make painted picture `at` (part, job) of `painting` into `file`, or take it from the cache;
/// true when it was written. With a cache it is written under a pending name and renamed when
/// complete; a failed run leaves nothing behind. A picture taken from the cache passes on the
/// frames of a decoder that waits for it (`Painting::pass`).
#[allow(
    clippy::too_many_arguments,
    reason = "a painted picture, where it goes, and who needs it"
)]
fn make_painted(
    backend: &Backend,
    painting: &mut painted::Painting,
    at: (usize, usize),
    file: &Path,
    cache: Option<&PartCache>,
    painters: &dyn Painters,
    cancel: &CancelToken,
    needs: &dyn Fn((usize, usize)) -> bool,
) -> Result<bool, MediaError> {
    let Some(c) = cache else {
        return painting
            .make(at, backend, file, painters, cancel, needs)
            .map(|()| true)
            .inspect_err(|_| {
                let _ = std::fs::remove_file(file);
            });
    };
    if c.take(file) {
        painting.pass(at, cancel, needs)?;
        return Ok(false);
    }
    let tmp = c.pending(file);
    let _listed = process::keeper::Listed::path(&tmp);
    match painting.make(at, backend, &tmp, painters, cancel, needs) {
        Ok(()) => c.keep(&tmp, file).map(|()| true),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Render `whole` in `parts` (plans of consecutive ranges that cover it, from
/// `plan::parts`; one part for an ordinary render), join them and verify the result against
/// `whole`, then move it into place. Picture and sound run separately: the picture of each part
/// is encoded with the final settings (joined without re-encoding; every part starts on a key
/// frame), its mix is written as f32 PCM by a graph without video (joined sample-exactly and
/// encoded to AAC once, so no codec priming lands at a join); each part is joined at its planned
/// length (`concat_list`). In one run with the picture, FFmpeg 6.1 lost the end of the sound
/// after a dissolve and padded it with silence; the sound-only graph is also what the loudness
/// measurement runs. On any failure the destination is left untouched.
pub fn render_parts(
    backend: &Backend,
    whole: &RenderPlan,
    parts: &[RenderPlan],
    profile: Profile,
    out: &Path,
    cache: Option<&PartCache>,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    render_parts_painted(
        backend,
        whole,
        parts,
        profile,
        out,
        cache,
        &NoPainters,
        cancel,
    )
}

/// `render_parts` for plans with painted pictures (drawn sources, effects), which `painters`
/// draw. Before a part's picture run, each painted picture it reads is made (`painted`) into
/// a lossless intermediate file, which the part deletes when it is done; with a cache they are
/// kept there under keys of what decides their pixels, and a part taken from the cache needs
/// none of them. Plans without paints render as with `render_parts`.
#[allow(clippy::too_many_arguments, reason = "render_parts plus the painters")]
pub fn render_parts_painted(
    backend: &Backend,
    whole: &RenderPlan,
    parts: &[RenderPlan],
    profile: Profile,
    out: &Path,
    cache: Option<&PartCache>,
    painters: &dyn Painters,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    let encoder = preflight(backend, parts)?;
    let dir = crate::tmp::TempDir::beside(out, "parts")?;
    // Baked looks live in the system's temporary directory: their paths go into the filter
    // graph, so they must not depend on where the output goes.
    let look_dir = crate::tmp::TempDir::new("looks")?;
    let looks = bake_looks(parts, look_dir.path())?;
    let size = output_size(whole, profile);
    let t0 = Instant::now();
    let mut reused = (0, 0);
    // With a cache: this render's finished part files, which the join still needs. The cache
    // is trimmed after every part and painted picture that wrote into it (a hit adds nothing),
    // so that a long preview holds at most its cap, these files and the painted pictures of
    // one part.
    let mut finished: Vec<PathBuf> = Vec::new();
    // Each part's picture and its length in frames, and its sound and length in samples, for
    // the join.
    let mut picture_files: Vec<(PathBuf, i64)> = Vec::new();
    let mut sound_files: Vec<(PathBuf, i64)> = Vec::new();
    let mut painting = painted::Painting::new(parts, size, &looks)?;
    let steps = cost::Steps::new(cancel, parts, &painting.jobs, profile);
    // A part's runs, picture then sound: their arguments, the files they write and, with a cache,
    // where the same run left its result; and where each of its painted pictures goes.
    type Runs = Vec<(Vec<OsString>, PathBuf, Option<PathBuf>)>;
    type Sounds<'p> = Vec<(stretched::Job<'p>, PathBuf)>;
    let prepare = |i: usize,
                   jobs: &[painted::Job]|
     -> Result<(Vec<PathBuf>, Runs, Sounds), MediaError> {
        let part = &parts[i];
        let titles_dir = dir.path().join(format!("titles{i}"));
        std::fs::create_dir_all(&titles_dir).map_err(|e| MediaError::Io(e.to_string()))?;
        let titles = title_images(part, size, &titles_dir)?;
        let video = dir.path().join(format!("part{i}.mp4"));
        let audio = dir.path().join(format!("part{i}.wav"));
        // Painted pictures: where each is (or will be), and the names the part's key uses for
        // them instead of their files.
        let mut files = PaintedFiles::new();
        let mut named = Vec::new();
        let mut made = Vec::new();
        for (n, job) in jobs.iter().enumerate() {
            // Kept in the cache when it keeps painted pictures; named by its key whenever
            // the part's key needs one.
            let key = cache.map(|c| painted::key(c, backend, job, painters, &[look_dir.path()]));
            let file = match (cache, &key) {
                (Some(c), Some(key)) if c.painted => c.dir.join(format!("{key}.mkv")),
                _ => dir.path().join(format!("paint{i}-{n}.mkv")),
            };
            if let Some(k) = &key {
                named.push((file.display().to_string(), format!("#paint-{k}")));
            }
            files.insert(job.at, file.clone());
            made.push(file);
        }
        // Stretched sounds likewise, made before the sound run unless it is cached.
        let mut heard = StretchedFiles::new();
        let mut sounds = Vec::new();
        for (n, job) in stretched::jobs(part).into_iter().enumerate() {
            let file = dir.path().join(format!("sound{i}-{n}.wav"));
            if let Some(c) = cache {
                let key = stretched::key(c, backend, &job, part.sample_rate);
                named.push((file.display().to_string(), format!("#sound-{key}")));
            }
            heard.insert(job.of, file.clone());
            sounds.push((job, file));
        }
        let runs = [
            (
                compile_part_picture_painted(
                    part, profile, &encoder, &video, &titles, &looks, &files,
                )?,
                video,
            ),
            (compile_part_sound_stretched(part, &audio, &heard)?, audio),
        ];
        // With a cache, a run writes into it under a key of its arguments, unless an identical
        // run already did.
        let runs = (runs.into_iter().enumerate())
            .map(|(n, (args, file))| {
                let hit = cache.map(|c| {
                    let ext = if n == 0 { "mp4" } else { "wav" };
                    let temp = [titles_dir.as_path(), look_dir.path()];
                    let key = c.key(backend, &args, &file, &temp, &named);
                    c.dir.join(format!("{key}.{ext}"))
                });
                (args, file, hit)
            })
            .collect();
        Ok((made, runs, sounds))
    };
    // A decoder that goes on from part to part asks whether later parts read its frames, so with
    // a cache such a render prepares every part first; otherwise each part when it runs.
    let ahead = cache.is_some() && painting.goes_on();
    let mut prepared = Vec::new();
    if ahead {
        for (i, jobs) in painting.jobs.iter().enumerate() {
            prepared.push(Some(prepare(i, jobs)?));
        }
    }
    // A job needs frames unless its part's picture or its own painted picture is cached.
    let hits: Vec<Option<PathBuf>> = (prepared.iter().flatten())
        .map(|(_, runs, _)| runs[0].2.clone())
        .collect();
    let painted_files: Vec<Vec<PathBuf>> = (prepared.iter().flatten())
        .map(|(made, _, _)| made.clone())
        .collect();
    let needs = |(p, j): (usize, usize)| {
        !ahead || !(painted_files[p][j].exists() || hits[p].as_ref().is_some_and(|h| h.exists()))
    };
    for (i, part) in parts.iter().enumerate() {
        let (made, runs, sounds) = match prepared.get_mut(i).and_then(Option::take) {
            Some(p) => p,
            None => prepare(i, &painting.jobs[i])?,
        };
        let mut wrote = false;
        for (n, (mut args, file, hit)) in runs.into_iter().enumerate() {
            let target = match (cache, hit) {
                (Some(c), Some(hit)) => {
                    if c.take(&hit) {
                        if n == 0 {
                            reused.0 += 1;
                            for j in 0..made.len() {
                                painting.pass((i, j), cancel, &needs)?;
                            }
                        } else {
                            reused.1 += 1;
                        }
                        finished.push(hit.clone());
                        if n == 0 {
                            picture_files.push((hit.clone(), part.total_frames));
                        } else {
                            sound_files.push((hit.clone(), part.total_samples));
                        }
                        continue;
                    }
                    Some((c.pending(&hit), hit))
                }
                _ => None,
            };
            if n == 0 {
                let kept = cache.filter(|c| c.painted);
                for (j, file) in made.iter().enumerate() {
                    let new = make_painted(
                        backend,
                        &mut painting,
                        (i, j),
                        file,
                        kept,
                        painters,
                        &steps.painted(cancel, (i, j)),
                        &needs,
                    )?;
                    if let (true, Some(c)) = (new, kept) {
                        wrote = true;
                        let mut keep = finished.clone();
                        keep.extend(made.iter().cloned());
                        c.trim_keeping(&keep);
                    }
                }
            }
            if n == 1 {
                for (job, file) in &sounds {
                    stretched::make(backend, job, part.sample_rate, file, cancel)?;
                }
            }
            if let (Some((tmp, _)), Some(last)) = (&target, args.last_mut()) {
                *last = tmp.as_os_str().to_os_string();
            }
            let into = target.as_ref().map_or(&file, |(tmp, _)| tmp);
            let _listed = target
                .as_ref()
                .map(|(tmp, _)| process::keeper::Listed::path(tmp));
            let count = match n {
                0 => Count::Frames(part.total_frames),
                _ => Count::Micros(
                    part.total_samples * 1_000_000 / i64::from(part.sample_rate.max(1)),
                ),
            };
            let ran = process::run_counted(
                &backend.ffmpeg,
                &args,
                Limits {
                    timeout: render_timeout(part, profile),
                    max_stdout: 1 << 20,
                },
                &steps.run(cancel, i, n),
                count,
            )
            .and_then(|(_, fin)| {
                let what = format!("render of part {} of {}", i + 1, parts.len());
                process::writing(process::check(&fin, &what), into)
            });
            // Painted pictures not kept in a cache go as soon as their part is done; its stretched
            // sounds always.
            if n == 0 && !cache.is_some_and(|c| c.painted) {
                for file in &made {
                    let _ = std::fs::remove_file(file);
                }
            }
            if n == 1 {
                for (_, file) in &sounds {
                    let _ = std::fs::remove_file(file);
                }
            }
            let written = match (ran, target, cache) {
                (Ok(()), Some((tmp, hit)), Some(c)) => {
                    c.keep(&tmp, &hit)?;
                    wrote = true;
                    hit
                }
                (Ok(()), _, _) => file,
                (Err(e), target, _) => {
                    if let Some((tmp, _)) = target {
                        let _ = std::fs::remove_file(tmp);
                    }
                    return Err(e);
                }
            };
            if n == 0 {
                picture_files.push((written.clone(), part.total_frames));
            } else {
                sound_files.push((written.clone(), part.total_samples));
            }
            finished.push(written);
        }
        painting.done_with(i);
        // The painted pictures of a finished part may go now, when the cap asks for it.
        if let (true, Some(c)) = (wrote, cache) {
            c.trim_keeping(&finished);
        }
    }
    drop(painting);
    let (vlist, alist) = (
        dir.path().join("pictures.txt"),
        dir.path().join("sounds.txt"),
    );
    let (fps, sr) = ((whole.fps.num, whole.fps.den), (whole.sample_rate, 1));
    std::fs::write(&vlist, concat_list(&picture_files, fps))
        .map_err(|e| MediaError::Io(e.to_string()))?;
    std::fs::write(&alist, concat_list(&sound_files, sr))
        .map_err(|e| MediaError::Io(e.to_string()))?;
    let tmp = temp_sibling(out);
    let _listed = process::keeper::Listed::path(&tmp);
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(OsString::from)
        .collect();
    for list in [&vlist, &alist] {
        args.extend(
            ["-f", "concat", "-safe", "0", "-i"]
                .iter()
                .map(OsString::from),
        );
        args.push(Backend::input(list));
    }
    args.extend(
        ["-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy"]
            .iter()
            .map(OsString::from),
    );
    // Parts encoded with different decode delays (B-frames in a long part, none in a part of a
    // frame or two) leave a jump in the decode times where they meet, which the file counts as
    // a longer frame. Then the joined picture gets decode times one frame apart, as early as
    // the largest delay asks (never after a frame is shown); otherwise they stay as they are.
    let lengths: Vec<i64> = picture_files.iter().map(|(_, n)| *n).collect();
    let probed: Vec<PathBuf> = delay_probes(&lengths)
        .into_iter()
        .map(|k| picture_files[k].0.clone())
        .collect();
    if let Some(d) = uneven_delay(backend, &probed, whole.fps, cancel)? {
        args.push("-bsf:v".into());
        args.push(
            format!(
                "setts=pts=PTS:dts=(N-{d})*{}/({}*TB)",
                whole.fps.den, whole.fps.num
            )
            .into(),
        );
    }
    args.extend(aac_args(profile, whole.sample_rate));
    args.extend(
        ["-movflags", "+faststart", "-f", "mp4"]
            .iter()
            .map(OsString::from),
    );
    args.push(tmp.as_os_str().to_os_string());
    let joined = process::run_counted(
        &backend.ffmpeg,
        &args,
        Limits {
            timeout: render_timeout(whole, Profile::Preview),
            max_stdout: 1 << 20,
        },
        &steps.join(cancel),
        Count::Frames(whole.total_frames),
    )
    .and_then(|(_, fin)| process::writing(process::check(&fin, "joining the parts"), &tmp));
    // Only now: the join reads this render's parts (and painted pictures) from the cache.
    if let Some(c) = cache {
        c.trim();
    }
    if let Err(e) = joined {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let checking = steps.verify(cancel);
    match verify(
        backend, whole, profile, &tmp, &encoder, elapsed_ms, &checking,
    ) {
        Ok(mut r) => {
            if let Err(e) = std::fs::rename(&tmp, out) {
                let _ = std::fs::remove_file(&tmp);
                return Err(MediaError::Io(format!(
                    "cannot move render into place: {e}"
                )));
            }
            r.path = out.display().to_string();
            r.parts = parts.len();
            r.reused = reused;
            Ok(r)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Render `plan` to `out` (MP4), verify it, and move it into place (`render_parts` with one
/// part). On any failure the destination is left untouched.
pub fn render(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    out: &Path,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    render_parts(
        backend,
        plan,
        std::slice::from_ref(plan),
        profile,
        out,
        None,
        cancel,
    )
}

/// Probe the output and compare it with the plan.
pub fn verify(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    file: &Path,
    encoder: &str,
    elapsed_ms: u64,
    cancel: &CancelToken,
) -> Result<RenderReport, MediaError> {
    let info = probe::probe(backend, file, cancel)?;
    let (w, h) = output_size(plan, profile);
    let mut problems = Vec::new();
    let v = info.video.as_ref();
    match v {
        None => problems.push("output has no video stream".to_string()),
        Some(v) => {
            if (v.width, v.height) != (w, h) {
                problems.push(format!("size {}x{} != expected {w}x{h}", v.width, v.height));
            }
            if v.rate != plan.fps {
                problems.push(format!("frame rate {} != expected {}", v.rate, plan.fps));
            }
            match v.frames {
                Some(f) if f as i64 != plan.total_frames => {
                    problems.push(format!("{f} frames != expected {}", plan.total_frames));
                }
                _ => {}
            }
        }
    }
    let expected_duration = plan.duration();
    let tol = plan.fps.frame_duration();
    let vdur = v.and_then(|v| v.duration);
    if let Some(d) = vdur
        && d.saturating_sub(expected_duration).0.abs() > tol.0
    {
        problems.push(format!(
            "video duration {} != expected {}",
            d, expected_duration
        ));
    }
    let audio = info.audio.as_ref();
    match audio {
        None => problems.push("output has no audio stream".to_string()),
        Some(a) => {
            if a.sample_rate != plan.sample_rate {
                problems.push(format!(
                    "sample rate {} != expected {}",
                    a.sample_rate, plan.sample_rate
                ));
            }
            if let Some(d) = a.duration {
                // AAC adds encoder priming; allow two AAC frames plus one video frame.
                let slack = tol.saturating_add(Time::from_samples(2048, plan.sample_rate));
                if d.saturating_sub(expected_duration).0.abs() > slack.0 {
                    problems.push(format!(
                        "audio duration {} != expected {}",
                        d, expected_duration
                    ));
                }
            }
        }
    }
    let size_bytes = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let report = RenderReport {
        path: file.display().to_string(),
        profile,
        width: w,
        height: h,
        expected_frames: plan.total_frames,
        frames: v.and_then(|v| v.frames),
        expected_duration,
        duration: vdur,
        has_audio: audio.is_some(),
        sample_rate: audio.map(|a| a.sample_rate),
        size_bytes,
        encoder: encoder.to_string(),
        elapsed_ms,
        problems,
        loudness: None,
        peak_db: None,
        gain_db: None,
        parts: 1,
        reused: (0, 0),
        proxies: 0,
    };
    if report.ok() {
        Ok(report)
    } else {
        Err(MediaError::Failed {
            what: "render verification".into(),
            code: None,
            stderr: report.problems.join("; "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The graph without the final BT.709 tagging stage every render ends with.
    fn untag(g: &str) -> String {
        let tag = ";[vout]setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv[vtag]";
        assert!(g.ends_with(tag) || !g.contains("[vout]"), "{g}");
        g.trim_end_matches(tag).to_string()
    }
    use cinecut_model::plan::Segment;
    use cinecut_model::time::Rate;

    fn plan() -> RenderPlan {
        let fps = Rate::fps(30);
        RenderPlan {
            width: 1280,
            height: 720,
            fps,
            sample_rate: 48000,
            start_frame: 0,
            total_frames: 90,
            total_samples: 144000,
            pre_roll: 0,
            post_roll: 0,
            pre_roll_samples: 0,
            segments: vec![
                Segment {
                    timeline_start: 0,
                    frames: 60,
                    samples: 96000,
                    source: SegmentSource::Media {
                        asset: "a".into(),
                        path: "/m/http://x.mp4".into(),
                        src_in: Time::parse_secs("1.5").unwrap(),
                        has_audio: true,
                        picture: Default::default(),
                    },
                    clip: Some("c".into()),
                    fade_in_frames: 15,
                    fade_out_frames: 0,
                    fade_out_after: 0,
                    gain_db: -6.0,
                    mute: false,
                    dissolve_in: 0,
                    dissolve_in_samples: 0,
                    transition: cinecut_model::project::TransitionKind::Dissolve,
                    speed: Speed::ONE,
                    pace: None,
                    skip: 0,
                    skip_samples: 0,
                    seek: Seek::Start,
                    volume_keys: Vec::new(),
                    key_offset: Time::ZERO,
                    look: None,
                    clip_frame: 0,
                    paint: None,
                    place: None,
                    overlap: None,
                },
                Segment {
                    timeline_start: 60,
                    frames: 30,
                    samples: 48000,
                    source: SegmentSource::Gap,
                    clip: None,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                    fade_out_after: 0,
                    gain_db: 0.0,
                    mute: false,
                    dissolve_in: 0,
                    dissolve_in_samples: 0,
                    transition: cinecut_model::project::TransitionKind::Dissolve,
                    speed: Speed::ONE,
                    pace: None,
                    skip: 0,
                    skip_samples: 0,
                    seek: Seek::Start,
                    volume_keys: Vec::new(),
                    key_offset: Time::ZERO,
                    look: None,
                    clip_frame: 0,
                    paint: None,
                    place: None,
                    overlap: None,
                },
            ],
            audio_layers: Vec::new(),
            overlays: Vec::new(),
            titles: Vec::new(),
            master: None,
            look: None,
            content_id: "x".into(),
            entries: Default::default(),
            clocks: Default::default(),
            stills: Default::default(),
            lights: Default::default(),
        }
    }

    #[test]
    fn compiles_exact_counts_and_safe_inputs() {
        let args = compile(
            &plan(),
            Profile::Final,
            "libx264",
            Path::new("/out/x.mp4"),
            &[],
        )
        .unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let i = joined.iter().position(|a| a == "-i").unwrap();
        assert_eq!(
            joined[i + 1],
            "file:/m/http://x.mp4",
            "inputs are forced to the file protocol"
        );
        assert_eq!(
            joined[i - 3],
            "1.000000000",
            "seeked 0.5 s before the in point"
        );
        let g = &untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1]);
        assert!(g.contains("trim=end_frame=60"), "{g}");
        assert!(g.contains("atrim=end_sample=96000"));
        assert!(g.contains("fade=t=in:start_frame=0:nb_frames=15"));
        assert!(g.contains("afade=t=in:start_sample=0:nb_samples=24000"));
        assert!(g.contains("volume=-6.000dB"));
        assert!(g.contains("color=c=black:s=1280x720:r=30/1"));
        assert!(g.ends_with("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vout][aout]"));
        assert_eq!(joined.last().unwrap(), "/out/x.mp4");
    }

    #[test]
    fn audio_layers_are_delayed_faded_and_mixed() {
        use cinecut_model::plan::AudioLayer;
        let mut p = plan();
        p.audio_layers = vec![
            AudioLayer {
                clip: "bed".into(),
                asset: "song".into(),
                path: "/m/song.m4a".into(),
                src_in: Time::from_secs(10),
                item_samples: 192_000,
                head: 0,
                samples: 72_000,
                offset: 72_000,
                fade_in_samples: 48_000,
                fade_out_samples: 24_000,
                gain_db: -18.0,
                speed: Speed::ONE,
                pace: None,
                volume_keys: Vec::new(),
            },
            AudioLayer {
                clip: "sting".into(),
                asset: "song".into(),
                path: "/m/song.m4a".into(),
                src_in: Time::ZERO,
                item_samples: 96_000,
                head: 24_000,
                samples: 48_000,
                offset: 0,
                fade_in_samples: 0,
                fade_out_samples: 48_000,
                gain_db: 0.0,
                speed: Speed::ONE,
                pace: None,
                volume_keys: Vec::new(),
            },
        ];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/out/x.mp4"), &[]).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(joined.iter().filter(|a| *a == "-i").count(), 3);
        assert!(joined.contains(&"file:/m/song.m4a".to_string()));
        // V1 and the bed are sought half a second before their in points; the sting, from the
        // source's start, is not sought (D61).
        let seeks: Vec<&str> = (joined.windows(2))
            .filter(|w| w[0] == "-ss")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(seeks, ["1.000000000", "9.500000000"], "{joined:?}");
        let g = &untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1]);
        assert!(g.contains("concat=n=2:v=1:a=1[vout][abed]"), "{g}");
        // bed: placed by its timestamps, the half second dropped by samples; the fade-out lies
        // beyond the rendered part, so only the fade-in is applied.
        assert!(
            g.contains("[1:a:0]aresample=48000:first_pts=0,aformat=sample_fmts=fltp:channel_layouts=stereo,atrim=start_sample=24000,asetpts=PTS-STARTPTS,apad=whole_len=72000"),
            "{g}"
        );
        assert!(
            g.contains("[2:a:0]aresample=48000:first_pts=0,aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_len=72000"),
            "{g}"
        );
        assert!(g.contains("apad=whole_len=72000,atrim=end_sample=72000,afade=t=in:start_sample=0:nb_samples=48000,volume=-18.000dB,adelay=delays=72000S:all=1,apad=whole_len=144000[m0]"), "{g}");
        // sting: decoded from the item start, faded on the full item, head cut afterwards.
        assert!(g.contains("atrim=end_sample=72000,afade=t=out:start_sample=48000:nb_samples=48000,atrim=start_sample=24000,asetpts=PTS-STARTPTS,apad=whole_len=144000[m1]"), "{g}");
        assert!(
            g.ends_with(
                "[abed][m0][m1]amix=inputs=3:normalize=0:duration=longest,atrim=end_sample=144000[aout]"
            ),
            "{g}"
        );
    }

    #[test]
    fn joins_of_the_picture_with_a_piece_of_one_frame_count_their_frames_again() {
        let picture = |p: &RenderPlan| {
            let looks = LookFiles::new();
            graph_of(
                &compile_part_picture(
                    p,
                    Profile::Final,
                    "libx264",
                    Path::new("/o.mp4"),
                    &[],
                    &looks,
                )
                .unwrap(),
            )
        };
        let mut p = plan();
        assert!(picture(&p).ends_with("[v0][v1]concat=n=2:v=1:a=0[vout]"));
        p.segments[1].frames = 1;
        p.segments[1].samples = 1_600;
        p.total_frames = 61;
        p.total_samples = 97_600;
        let g = picture(&p);
        assert!(
            g.ends_with("[v0][v1]concat=n=2:v=1:a=0,settb=expr=1/30,setpts=N[vout]"),
            "{g}"
        );
        // Joined with the sound, a piece lasts as long as its sound.
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
        let g = graph_of(&args);
        assert!(
            g.ends_with("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vout][aout]"),
            "{g}"
        );
        // A run between dissolves.
        let mut third = p.segments[0].clone();
        third.timeline_start = 46;
        third.dissolve_in = 15;
        third.dissolve_in_samples = 24_000;
        p.segments.push(third);
        p.total_frames = 106;
        p.total_samples = 169_600;
        let g = picture(&p);
        assert!(
            g.contains("[v0][v1]concat=n=2:v=1:a=0[rc0];[rc0]settb=expr=1/30,setpts=N[rv0]"),
            "{g}"
        );
    }

    #[test]
    fn dissolves_join_runs_with_xfade_and_trim_rolls() {
        let mut p = plan();
        // seg0 (60f) dissolves into seg1 (30f, a gap here for brevity), then a hard cut to a
        // copy of seg0: runs [0] and [1, 2].
        let mut third = p.segments[0].clone();
        third.timeline_start = 75;
        p.segments.push(third);
        p.segments[1].dissolve_in = 15;
        p.segments[1].dissolve_in_samples = 24_000;
        p.total_frames = 135;
        p.total_samples = 216_000;
        let g = |p: &RenderPlan| {
            let args = compile(p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
            let joined: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1])
        };
        let graph = g(&p);
        assert!(
            graph.contains("[v1][a1][v2][a2]concat=n=2:v=1:a=1[rc1][ra1]"),
            "{graph}"
        );
        assert!(graph.contains("[rc1]settb=expr=1/30[rv1]"), "{graph}");
        assert!(
            graph.contains(
                "[v0][rv1]xfade=transition=fade:duration=0.500000000:offset=1.500000000[xv1]"
            ),
            "{graph}"
        );
        assert!(
            graph.contains("[a0][ra1]acrossfade=ns=24000:c1=tri:c2=tri[xa1]"),
            "{graph}"
        );
        assert!(
            graph.ends_with("[xv1]null[vout];[xa1]anull[aout]"),
            "{graph}"
        );

        // Pre/post-roll (a range boundary inside a dissolve) is trimmed after joining.
        p.pre_roll = 5;
        p.post_roll = 3;
        p.pre_roll_samples = 8_000;
        p.total_frames = 127;
        p.total_samples = 203_200;
        let graph = g(&p);
        assert!(
            graph.ends_with("[xv1]trim=start_frame=5:end_frame=132,setpts=PTS-STARTPTS[vout];[xa1]apad=whole_len=211200,atrim=start_sample=8000:end_sample=211200,asetpts=PTS-STARTPTS[aout]"),
            "{graph}"
        );
    }

    fn graph_of(args: &[OsString]) -> String {
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        untag(&joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1])
    }

    #[test]
    fn master_gain_and_limiter_end_the_mix() {
        let mut p = plan();
        p.master = Some(cinecut_model::plan::Master {
            gain_db: 7.5,
            limit_db: -1.0,
        });
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        assert!(g.contains("concat=n=2:v=1:a=1[vout][apre]"), "{g}");
        assert!(
            g.ends_with("[apre]volume=7.500dB,alimiter=limit=0.891251:level=0:latency=1,apad=whole_len=144000,atrim=end_sample=144000[aout]"),
            "{g}"
        );
    }

    #[test]
    fn mix_measurement_builds_sound_only() {
        let mut p = plan();
        p.master = Some(cinecut_model::plan::Master {
            gain_db: 7.5,
            limit_db: -1.0,
        });
        let args = compile_mix(&p).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let g = graph_of(&args);
        assert!(!g.contains(":v:0") && !g.contains("color="), "{g}");
        assert!(
            g.ends_with("[a0][a1]concat=n=2:v=0:a=1[aout]"),
            "measured before the master: {g}"
        );
        assert!(joined.ends_with(&["-ar".into(), "48000".into(), "pipe:1".into()]));
        assert!(joined.contains(&"pcm_f32le".to_string()));
        // A segment without audio needs no input when only the sound is built.
        if let SegmentSource::Media { has_audio, .. } = &mut p.segments[0].source {
            *has_audio = false;
        }
        let args = compile_mix(&p).unwrap();
        assert!(!args.iter().any(|a| a == "-i"));
        assert!(graph_of(&args).starts_with("anullsrc=r=48000"));
    }

    #[test]
    fn titles_overlay_the_joined_picture() {
        use cinecut_model::plan::PlannedTitle;
        use cinecut_model::project::TitlePos;
        use cinecut_model::text::TextStyle;
        let mut p = plan();
        let t = |offset, head, frames| PlannedTitle {
            id: "t".into(),
            text: "Hi".into(),
            pos: TitlePos::Bottom,
            style: TextStyle::new(0.07, [255; 4], None),
            total_frames: 30,
            head,
            frames,
            offset,
            fade_in_frames: 6,
            fade_out_frames: 0,
        };
        p.titles = vec![t(15, 0, 30), t(0, 5, 25)];
        let imgs = vec![
            TitleImage {
                path: PathBuf::from("/tmp/a.png"),
                x: 10,
                y: 20,
            },
            TitleImage {
                path: PathBuf::from("/tmp/b.png"),
                x: 30,
                y: 40,
            },
        ];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &imgs).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            joined
                .windows(2)
                .any(|w| w[0] == "-i" && w[1] == "file:/tmp/b.png")
        );
        let g = graph_of(&args);
        assert!(g.contains("concat=n=2:v=1:a=1[vbase][aout]"), "{g}");
        assert!(g.contains(&format!("[1:v:0]trim=end_frame=30,format=rgba,fade=t=in:s=0:n=6:alpha=1,scale=out_color_matrix=bt709:out_range=tv,format=yuva420p,{SDR709},settb=expr=1/30,setpts=N+15[t0]")), "{g}");
        assert!(
            g.contains(&format!("trim=start_frame=5,scale=out_color_matrix=bt709:out_range=tv,format=yuva420p,{SDR709},settb=expr=1/30,setpts=N+0[t1]")),
            "head cut: {g}"
        );
        assert!(
            g.contains("[vclock][t0]overlay=x=10:y=20:eof_action=pass:format=auto[vt0];"),
            "{g}"
        );
        assert!(
            g.contains("[vt0][t1]overlay=x=30:y=40:eof_action=pass:format=auto[vout]"),
            "{g}"
        );
        assert!(
            compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).is_err(),
            "one image per title"
        );
    }

    #[test]
    fn overlays_are_cropped_scaled_faded_and_drawn_before_titles() {
        use cinecut_model::plan::{PlannedOverlay, PlannedTitle};
        use cinecut_model::project::{TitlePos, Transform};
        use cinecut_model::text::TextStyle;
        let mut p = plan();
        let o = |head, frames, offset, fade_in, fade_out| PlannedOverlay {
            track: "V2".into(),
            clip: "pip".into(),
            path: "/m/b.mp4".into(),
            src_in: Time::from_secs(2),
            src_size: (1920, 1080),
            transform: Transform {
                scale: 0.5,
                x: 0.75,
                y: 0.25,
                opacity: 0.5,
                crop: [0.0, 0.0, 0.0, 0.5],
                fill: false,
            },
            total_frames: 30,
            head,
            frames,
            offset,
            fade_in_frames: fade_in,
            fade_out_frames: fade_out,
            speed: Speed::ONE,
            pace: None,
            seek: Seek::Frame,
            picture: Default::default(),
            opacity: Vec::new(),
            look: None,
            paint: None,
        };
        // Shown from its start, with a fade-in; and from frame 20 of 30 (fade-out at 24).
        p.overlays = vec![o(0, 30, 15, 6, 0), o(20, 10, 0, 6, 6)];
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let inputs: Vec<(&str, &str)> = joined
            .windows(4)
            .filter(|w| w[0] == "-ss" && w[2] == "-t")
            .map(|w| (w[1].as_str(), w[3].as_str()))
            .collect();
        assert_eq!(
            &inputs[1..],
            &[
                ("1.500000000", "2.000000000"),
                ("2.166666667", "1.333333333")
            ],
            "first from its start; second from frame 20 (no fade reaches the shown part)"
        );
        let g = graph_of(&args);
        assert!(g.contains("concat=n=2:v=1:a=1[vbase][aout]"), "{g}");
        // 1920x540 after the crop, fitted into 1280x720 (1280x360) and halved: 640x180.
        assert!(g.contains(&format!("[1:v:0]setpts=PTS-0.500000000/TB,fps=30/1:start_time=0,crop=1920:540:0:0,scale=640:180:flags=bicubic,setsar=1,format=yuva420p,{SDR709},tpad=stop_mode=clone:stop=-1,trim=end_frame=30,fade=t=in:s=0:n=6:alpha=1,lut=a=val*0.5000,settb=expr=1/30,setpts=N+15[o0]")), "{g}");
        // Seeked to frame 20: the fade-out (frames 24..30) starts at decoded frame 4.
        assert!(g.contains("trim=end_frame=10,fade=t=out:s=4:n=6:alpha=1,lut=a=val*0.5000,settb=expr=1/30,setpts=N+0[o1]"), "{g}");
        assert!(
            g.contains("[vclock][o0]overlay=x=640:y=90:eof_action=pass:format=auto[vo0]"),
            "{g}"
        );
        assert!(
            g.ends_with("[vo0][o1]overlay=x=640:y=90:eof_action=pass:format=auto[vout]"),
            "{g}"
        );

        // A range inside the fade-in decodes from the item start and cuts the head after it.
        p.overlays = vec![o(3, 27, 0, 6, 0)];
        p.titles = vec![PlannedTitle {
            id: "t".into(),
            text: "Hi".into(),
            pos: TitlePos::Bottom,
            style: TextStyle::new(0.07, [255; 4], None),
            total_frames: 30,
            head: 0,
            frames: 30,
            offset: 0,
            fade_in_frames: 0,
            fade_out_frames: 0,
        }];
        let img = TitleImage {
            path: PathBuf::from("/tmp/t.png"),
            x: 1,
            y: 2,
        };
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[img]).unwrap());
        assert!(g.contains("trim=end_frame=30,fade=t=in:s=0:n=6:alpha=1,lut=a=val*0.5000,trim=start_frame=3,settb"), "{g}");
        assert!(
            g.contains("[vclock][o0]overlay=x=640:y=90:eof_action=pass:format=auto[vo0]"),
            "{g}"
        );
        assert!(
            g.contains("[vo0][t0]overlay=x=1:y=2"),
            "titles draw over overlays: {g}"
        );
        // The sound-only graph has no overlay inputs.
        assert!(!graph_of(&compile_mix(&p).unwrap()).contains("[o0]"));
    }

    #[test]
    fn speed_scales_timestamps_and_stretches_sound() {
        assert_eq!(atempo(Speed::ONE), "");
        assert_eq!(atempo(Speed::new(3, 2).unwrap()), ",atempo=1.500000");
        assert_eq!(
            atempo(Speed::new(5, 1).unwrap()),
            ",atempo=2,atempo=2,atempo=1.250000"
        );
        assert_eq!(
            atempo(Speed::new(1, 5).unwrap()),
            ",atempo=0.5,atempo=0.5,atempo=0.800000"
        );
        assert_eq!(
            setpts(Speed::new(2, 1).unwrap(), Time::from_millis(500)),
            "setpts=(PTS-0.500000000/TB)*1/2"
        );
        let mut p = plan();
        p.segments[0].speed = Speed::new(2, 1).unwrap();
        // A range inside a sped clip: decoded from the clip start, 10 frames dropped.
        p.segments[0].skip = 10;
        p.segments[0].skip_samples = 16_000;
        let args = compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap();
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let t = joined.iter().position(|a| a == "-t").unwrap();
        assert_eq!(
            joined[t + 1],
            "5.666666667",
            "(10 + 60) frames at 2x + 0.5 s lead + 0.5 s"
        );
        let g = graph_of(&args);
        assert!(
            g.contains("[0:v:0]setpts=(PTS-0.500000000/TB)*1/2,fps=30/1:start_time=0"),
            "{g}"
        );
        assert!(
            g.contains(
                "tpad=stop_mode=clone:stop=-1,trim=start_frame=10:end_frame=70,setpts=PTS-STARTPTS"
            ),
            "{g}"
        );
        assert!(g.contains("channel_layouts=stereo,atrim=start_sample=24000,asetpts=PTS-STARTPTS,atempo=2.000000,apad=whole_len=112000,atrim=start_sample=16000:end_sample=112000,asetpts"), "{g}");
        // Without a skip the graph is the plain one.
        p.segments[0].speed = Speed::ONE;
        p.segments[0].skip = 0;
        p.segments[0].skip_samples = 0;
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        assert!(
            g.contains("trim=end_frame=60,setpts") && !g.contains("atempo"),
            "{g}"
        );
    }

    #[test]
    fn footage_that_keeps_its_times_is_read_from_near_a_range_by_picture_runs() {
        let mut p = plan();
        // 100 frames into a clip from 1.5 s, at another constant rate.
        p.segments[0].seek = Seek::Kept;
        p.segments[0].skip = 100;
        p.segments[0].skip_samples = 160_000;
        let inputs = |args: &[OsString]| -> Vec<String> {
            let joined: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let i = joined.iter().position(|a| a == "-i").unwrap();
            let from = joined
                .iter()
                .position(|a| a == "-protocol_whitelist")
                .unwrap();
            joined[from + 2..i].to_vec()
        };
        let looks = LookFiles::new();
        let picture = compile_part_picture(
            &p,
            Profile::Final,
            "libx264",
            Path::new("/o.mp4"),
            &[],
            &looks,
        )
        .unwrap();
        // The graph from 1.0 s (0.5 s before the in point), sought 2.833 s later: a second
        // before frame 100 (4.833 s), whole milliseconds; the times put back by as much.
        assert_eq!(
            inputs(&picture),
            [
                "-ss",
                "3.833000000",
                "-itsoffset",
                "2.833000000",
                "-t",
                "6.333333333"
            ]
        );
        let g = graph_of(&picture);
        assert!(
            g.contains("[0:v:0]setpts=PTS-0.500000000/TB,fps=30/1:start_time=0,tpad=stop_mode=clone:stop=-1,trim=start_frame=100,scale="),
            "{g}"
        );
        assert!(
            g.contains("tpad=stop_mode=clone:stop=-1,trim=end_frame=60,setpts=PTS-STARTPTS"),
            "{g}"
        );
        // The sound is read from the in point as before.
        let sound = compile_part_sound(&p, Path::new("/o.wav")).unwrap();
        assert_eq!(inputs(&sound), ["-ss", "1.000000000", "-t", "6.333333333"]);
        // So is the picture of a range that starts within a second of the seek point (its frames
        // before the range dropped all the same), and of a whole render.
        for (skip, early) in [(15, ",trim=start_frame=15,"), (0, "")] {
            p.segments[0].skip = skip;
            p.segments[0].skip_samples = skip * 1600;
            let picture = compile_part_picture(
                &p,
                Profile::Final,
                "libx264",
                Path::new("/o.mp4"),
                &[],
                &looks,
            )
            .unwrap();
            assert_eq!(
                inputs(&picture)[..3],
                ["-ss", "1.000000000", "-t"],
                "{skip}"
            );
            let g = graph_of(&picture);
            let start = format!("fps=30/1:start_time=0,tpad=stop_mode=clone:stop=-1{early}");
            assert_eq!(g.contains(&start), skip > 0, "{g}");
        }
    }

    #[test]
    fn frames_of_coarse_time_bases_are_timed_in_flicks() {
        let mut p = plan();
        p.segments[0].seek = Seek::Kept;
        let looks = LookFiles::new();
        let graph = |p: &RenderPlan| {
            let picture = compile_part_picture(
                p,
                Profile::Final,
                "libx264",
                Path::new("/o.mp4"),
                &[],
                &looks,
            )
            .unwrap();
            let args: Vec<String> = (picture.iter())
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            (args, graph_of(&picture))
        };
        // Without a clock, as before.
        let (_, g) = graph(&p);
        assert!(
            g.contains("[0:v:0]setpts=PTS-0.500000000/TB,fps=30/1:"),
            "{g}"
        );
        // 25 fps in AVI, read from 1.0 s for the in point at 1.5 s: FFmpeg moves the timestamps
        // by -25 units, and the graph takes 0.5 s in flicks; read from 2.833 s later with the
        // timestamps put back (frame 100 of the range), the same. 29.97 fps: -29.97 units are
        // -30, and the graph takes 30 units less 1.5 s.
        for (tb, n) in [((1, 25), 352_800_000), ((1001, 30000), 352_094_400)] {
            p.clocks
                .insert("/m/http://x.mp4".into(), Clock { tb, start: 0 });
            for (skip, input) in [(0, "1.000000000"), (100, "3.833000000")] {
                p.segments[0].skip = skip;
                p.segments[0].skip_samples = skip * 1600;
                let (args, g) = graph(&p);
                assert!(args.contains(&input.to_string()), "{args:?}");
                let timed =
                    format!("[0:v:0]settb=1/705600000,setpts=PTS-{n},fps=30/1:start_time=0,");
                assert!(g.contains(&timed), "{tb:?} {skip}: {g}");
            }
        }
        // Speeds play from there.
        let half = Speed { num: 1, den: 2 };
        assert_eq!(exact_setpts(Speed::ONE, 0), "setpts=PTS");
        assert_eq!(exact_setpts(half, 5), "setpts=(PTS-5)*2/1");
        assert_eq!(
            exact_setpts(Speed { num: 5, den: 4 }, -7),
            "setpts=(PTS+7)*4/5"
        );
    }

    #[test]
    fn keyframes_become_piecewise_linear_expressions() {
        use cinecut_model::project::Key;
        let k = |at: i64, v: f64| Key::new(Time::from_millis(at), v);
        assert_eq!(piecewise(&key_points(&[k(500, 0.4)]), "t"), "0.400000");
        assert_eq!(
            piecewise(&key_points(&[k(0, -20.0), k(2000, 0.0)]), "t"),
            "if(lt(t,0.000000),-20.000000,if(lt(t,2.000000),-20.000000+(20.000000)*(t-0.000000)/2.000000,0.000000))"
        );
        // Volume keys replace the gain on a segment, in clip-local time.
        let mut p = plan();
        p.segments[0].volume_keys = vec![k(0, -20.0), k(2000, 0.0)];
        p.segments[0].key_offset = Time::from_millis(500);
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        assert!(g.contains(",asetnsamples=n=256:p=0,volume=volume='pow(10,(if(lt((t+0.500000),0.000000),-20.000000,"), "{g}");
        assert!(!g.contains("volume=-6.000dB"), "keys replace the gain: {g}");
        // Keyed opacity on an overlay shown from item frame 10.
        use cinecut_model::plan::PlannedOverlay;
        use cinecut_model::project::Transform;
        p.overlays = vec![PlannedOverlay {
            track: "V2".into(),
            clip: "pip".into(),
            path: "/m/b.mp4".into(),
            src_in: Time::ZERO,
            src_size: (1280, 720),
            transform: Transform::default(),
            total_frames: 60,
            head: 10,
            frames: 20,
            offset: 5,
            fade_in_frames: 0,
            fade_out_frames: 0,
            speed: Speed::ONE,
            pace: None,
            seek: Seek::Frame,
            picture: Default::default(),
            look: None,
            paint: None,
            opacity: vec![k(0, 0.2), k(1000, 1.0)],
        }];
        let g =
            graph_of(&compile(&p, Profile::Final, "libx264", Path::new("/o.mp4"), &[]).unwrap());
        // Seeked to frame 10 (no fades): decoded-local t + 1/3 s is item time.
        assert!(
            g.contains("crop=1280:720:0:0,scale=1280:720:flags=bicubic,setsar=1,format=yuva420p")
                && g.contains(",geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='alpha(X,Y)*(if(lt((T+0.333333),0.000000),0.200000,")
                && g.ends_with("overlay=x=0:y=0:eof_action=pass:format=auto[vout]"),
            "{g}"
        );
    }

    #[test]
    fn preview_is_small() {
        let p = plan();
        assert_eq!(output_size(&p, Profile::Preview), (640, 360));
        let args = compile(&p, Profile::Preview, "libx264", Path::new("p.mp4"), &[]).unwrap();
        assert!(args.iter().any(|a| a == "ultrafast"));
    }

    #[test]
    fn the_join_reads_decode_delays_only_beside_short_parts() {
        // No short part: no probe at all, however many parts.
        assert!(delay_probes(&[]).is_empty());
        assert!(delay_probes(&[30]).is_empty());
        assert!(delay_probes(&[SHORT_PART; 60]).is_empty());
        // The short ones and the first longer one.
        assert_eq!(delay_probes(&[58, 2]), [0, 1]);
        assert_eq!(delay_probes(&[1, 59]), [0, 1]);
        assert_eq!(delay_probes(&[30, 30, 2, 30, 1]), [0, 2, 4]);
        assert_eq!(delay_probes(&[SHORT_PART - 1, SHORT_PART]), [0, 1]);
        // Only short parts: all of them.
        assert_eq!(delay_probes(&[1, 1, 1]), [0, 1, 2]);
    }

    #[test]
    fn the_join_gives_each_part_its_planned_length() {
        let files = |lengths: &[i64]| -> Vec<(PathBuf, i64)> {
            (lengths.iter().enumerate())
                .map(|(i, &n)| (PathBuf::from(format!("/p/part{i}.mp4")), n))
                .collect()
        };
        let durations = |list: &str| -> Vec<String> {
            (list.lines())
                .filter_map(|l| l.strip_prefix("duration "))
                .map(String::from)
                .collect()
        };
        // 20 frames at 30 fps are 666666.67 us: each part starts at its frame's microsecond.
        let list = concat_list(&files(&[20, 20, 20]), (30, 1));
        assert!(list.starts_with("file '/p/part0.mp4'\nduration 0.666667\nfile '/p/part1.mp4'\n"));
        assert_eq!(durations(&list), ["0.666667", "0.666666", "0.666667"]);
        // A frame at 29.97 fps (33366.67 us); one at 59.94 fps after 10 minutes.
        let list = concat_list(&files(&[1, 1, 1]), (30000, 1001));
        assert_eq!(durations(&list), ["0.033367", "0.033366", "0.033367"]);
        let list = concat_list(&files(&[35_964, 1]), (60000, 1001));
        assert_eq!(durations(&list), ["599.999400", "0.016683"]);
        // Samples: 1600 at 48 kHz are 33333.33 us, however many parts come before.
        let list = concat_list(&files(&[1600; 40]), (48_000, 1));
        let d = durations(&list);
        assert_eq!(
            (d[0].as_str(), d[1].as_str(), d[2].as_str()),
            ("0.033333", "0.033334", "0.033333")
        );
        let total: i64 = (d.iter())
            .map(|s| s.replace('.', "").parse::<i64>().unwrap())
            .sum();
        assert_eq!(total, 1_333_333);
        // Quotes in a path stay inside the file name.
        let list = concat_list(&[(PathBuf::from("/p/it's.mp4"), 1)], (25, 1));
        assert_eq!(list, "file '/p/it'\\''s.mp4'\nduration 0.040000\n");
    }

    /// A part that starts inside a clip sought to its first frame reads its sound from the sample
    /// the whole render has there, as FFmpeg rounds the seeks (`landed`, measured in
    /// `tests/samples.rs`): also where a frame is no whole number of samples and a seek lies half
    /// a sample from one. Where a frame is a whole number of samples, it reads as before (the
    /// seek to the frame) wherever that read the right sample.
    #[test]
    fn sound_sought_into_a_clip_starts_on_the_wholes_sample() {
        let mut x: u64 = 0x5EED_0013_0002;
        let mut next = |n: i64| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((x >> 33) % n as u64) as i64
        };
        let (mut near, mut grid, mut kept) = (0, 0, 0);
        for (num, den, sr) in [
            (30000, 1001, 48_000),
            (60000, 1001, 48_000),
            (24, 1, 44_100),
            (24000, 1001, 44_100),
            (30000, 1001, 44_100),
            (24000, 1001, 48_000),
            (24, 1, 48_000),
            (25, 1, 48_000),
            (30, 1, 48_000),
            (60, 1, 48_000),
        ] {
            let fps = Rate::new(num, den).unwrap();
            let f = |k: i64| fps.frames_to_samples(k, sr);
            let exact = (i64::from(sr) * i64::from(den)) % i64::from(num) == 0;
            let first = |(seek, off): (Time, Time)| landed(seek, sr) + off.to_samples(sr);
            for _ in 0..3000 {
                let clip_in = match next(3) {
                    0 => fps.frames_to_time(next(400)),
                    1 => Time::from_millis(next(12_000)),
                    _ => Time(next(12 * 705_600_000)),
                };
                let (start, head) = (next(5000), 1 + next(300));
                let skip = f(start + head) - f(start);
                let target = first(seek_point(clip_in)) + skip;
                let read = heard(clip_in, skip, sr);
                let at = format!("{fps} fps, {sr} Hz, in {clip_in:?}, frame {head} from {start}");
                assert_eq!(first(read), target, "{at}");
                assert!(read.1 >= Time::ZERO && read.1 <= SEEK_LEAD, "{at}");
                let before = seek_point(clip_in.saturating_add(fps.frames_to_time(head)));
                if exact && first(before) == target {
                    assert_eq!(read, before, "{at}");
                    kept += 1;
                }
                match read == seek_point(clip_in.saturating_add(Time::from_samples(skip, sr))) {
                    true => near += 1,
                    false => grid += 1,
                }
            }
        }
        assert!(
            grid > 100 && near > 10 * grid && kept > 10_000,
            "{near} {grid} {kept}"
        );
    }

    /// Looks became exact (D69, `RENDER_VERSION` 9): a part kept from before with a look is never
    /// taken for one made now. Its key holds the arguments with each baked file replaced by its
    /// content, and both changed: the filters of a grade, and the files of a look that is still
    /// one `lut3d` (saturation alone, a LUT alone), from one cube of 33³ points to the exact one.
    #[test]
    fn parts_with_looks_kept_from_before_are_not_reused() {
        use cinecut_model::look::{Grade, Look, Lut};
        let root = std::env::temp_dir().join(format!("cinecut-old-looks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut lut = String::from("LUT_3D_SIZE 3\n");
        for b in 0..3 {
            for g in 0..3 {
                for r in 0..3 {
                    let v = |x: i32| f64::from(x) / 2.0;
                    lut.push_str(&format!("{} {} {}\n", v(r) * 0.9, v(g), v(b) * 0.8 + 0.1));
                }
            }
        }
        let lut_file = root.join("film.cube");
        std::fs::write(&lut_file, &lut).unwrap();
        let backend = Backend {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            caps: crate::backend::Capabilities {
                ffmpeg: "ffmpeg".into(),
                ffprobe: "ffprobe".into(),
                version: "9.1".into(),
                video_encoder: Some("libx264".into()),
                aac: true,
                missing_filters: Vec::new(),
                hwaccels: Vec::new(),
                tonemap: false,
            },
        };
        let cache = PartCache::new(root.join("parts"), 1 << 30);
        let out = root.join("out.mp4");
        let key = |filter: &str, dir: &Path| {
            let args: Vec<OsString> = ["-i", "file:/m/a.mp4", "-filter_complex", filter]
                .into_iter()
                .map(OsString::from)
                .chain([out.clone().into_os_string()])
                .collect();
            cache.key(&backend, &args, &out, &[dir], &[])
        };
        let looks = [
            Grade {
                exposure: 0.3,
                contrast: 1.2,
                saturation: 1.1,
                ..Grade::default()
            },
            Grade {
                saturation: 0.7,
                ..Grade::default()
            },
            Grade::default(),
        ]
        .map(|grade| Look {
            lut: grade.is_neutral().then(|| Lut {
                path: lut_file.to_string_lossy().into_owned(),
                fingerprint: "f".into(),
                mix: 0.8,
            }),
            grade,
        });
        for (i, look) in looks.iter().enumerate() {
            // Now, in two folders: the key follows the content, not the folder.
            let mut now = Vec::new();
            for k in 0..2 {
                let dir = root.join(format!("now{i}-{k}"));
                std::fs::create_dir_all(&dir).unwrap();
                let mut files = LookFiles::new();
                bake_look(look, &dir, &mut files).unwrap();
                now.push(key(&look_filter(Some(look), &files, false).unwrap(), &dir));
            }
            assert_eq!(now[0], now[1]);
            // Before: one cube of 33³ points of the look, as 0.9 baked it.
            let dir = root.join(format!("before{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            let cube = cinecut_perception::look::parse_cube(&lut).unwrap();
            let lut = look.lut.as_ref().map(|l| (&cube, l.mix));
            let mut text = String::from("TITLE \"cinecut look\"\nLUT_3D_SIZE 33\n");
            for b in 0..33 {
                for g in 0..33 {
                    for r in 0..33 {
                        let c = [r, g, b].map(|v| f64::from(v) / 32.0);
                        let o = cinecut_perception::look::look_rgb(&look.grade, lut, c);
                        text.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
                    }
                }
            }
            let file = dir.join("look0.cube");
            std::fs::write(&file, text).unwrap();
            let before = format!(
                "scale=in_color_matrix=bt709:in_range=tv,format=gbrp16le,lut3d=file='{}':interp=tetrahedral,scale=out_color_matrix=bt709:out_range=tv,",
                file.display()
            );
            let now_filter = {
                let mut files = LookFiles::new();
                bake_look(look, &root.join(format!("now{i}-0")), &mut files).unwrap();
                look_filter(Some(look), &files, false).unwrap()
            };
            // Saturation alone and a LUT alone are still one `lut3d`: only the content tells.
            assert_eq!(
                now_filter.matches("lut").count() == 1,
                i > 0,
                "{now_filter}"
            );
            assert_ne!(key(&before, &dir), now[0], "look {i}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// A kept part is taken only for the same run: keyed by arguments, input files and FFmpeg
    /// (and the renderer's version and the build, D74); and only whole: its sum tells a changed
    /// byte or length.
    #[test]
    fn kept_parts_are_taken_only_for_the_same_run_and_whole() {
        let root = std::env::temp_dir().join(format!("cinecut-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("in.mp4");
        std::fs::write(&input, b"footage").unwrap();
        let backend = |version: &str| Backend {
            ffmpeg: root.join("no-ffmpeg"),
            ffprobe: root.join("no-ffprobe"),
            caps: crate::backend::Capabilities {
                ffmpeg: "ffmpeg".into(),
                ffprobe: "ffprobe".into(),
                version: version.into(),
                video_encoder: Some("libx264".into()),
                aac: true,
                missing_filters: Vec::new(),
                hwaccels: Vec::new(),
                tonemap: false,
            },
        };
        let cache = PartCache::parts_only(root.join("finals"), 1 << 30);
        let out = root.join("out.mp4");
        let key = |b: &Backend, filter: &str| {
            let args: Vec<OsString> = [
                OsString::from("-i"),
                Backend::input(&input),
                "-filter_complex".into(),
                filter.into(),
                out.clone().into_os_string(),
            ]
            .into();
            cache.key(b, &args, &out, &[], &[])
        };
        let first = key(&backend("9.1"), "scale=320:180");
        assert_eq!(first, key(&backend("9.1"), "scale=320:180"));
        assert_ne!(first, key(&backend("9.1"), "scale=320:182"), "arguments");
        assert_ne!(first, key(&backend("8.0.1"), "scale=320:180"), "FFmpeg");
        // Another input file at the same path: other length, then another time.
        std::fs::write(&input, b"footage, longer").unwrap();
        assert_ne!(first, key(&backend("9.1"), "scale=320:180"), "input file");

        // Kept with its sum, taken while whole; a changed byte or length makes it go.
        let file = cache.dir.join(format!("{first}.mp4"));
        for damage in [0usize, 1, 2] {
            let tmp = cache.pending(&file);
            std::fs::write(&tmp, vec![7u8; 100_003]).unwrap();
            cache.keep(&tmp, &file).unwrap();
            assert!(!tmp.exists());
            assert!(cache.take(&file));
            match damage {
                0 => {
                    let mut b = std::fs::read(&file).unwrap();
                    b[50_001] = 8;
                    std::fs::write(&file, b).unwrap();
                }
                1 => std::fs::write(&file, vec![7u8; 100_002]).unwrap(),
                _ => std::fs::remove_file(sum_of(&file)).unwrap(),
            }
            assert!(!cache.take(&file), "damage {damage}");
            assert!(!file.exists() && !sum_of(&file).exists());
        }
        // Sums go with their files when the cache is trimmed.
        let tmp = cache.pending(&file);
        std::fs::write(&tmp, vec![1u8; 10]).unwrap();
        cache.keep(&tmp, &file).unwrap();
        PartCache::parts_only(cache.dir.clone(), 0).trim();
        assert_eq!(std::fs::read_dir(&cache.dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(root);
    }
}
