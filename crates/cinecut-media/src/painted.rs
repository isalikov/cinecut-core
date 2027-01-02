//! Painted pictures: what a render computes before its picture run when the plan has a `Paint`
//! (a drawn source, effects on a clip, or both).
//!
//! Media moves frames; it does not know what an effect is. For each painted segment or overlay
//! of a part it decodes the clip's own picture (footage) with the filters the render uses for
//! that clip without effects, hands the frames to a [`Painter`] on several threads, and encodes
//! the result losslessly to an intermediate file (FFV1 level 3, every frame a key frame, in
//! Matroska), which the render's graph reads instead of the source (`render::build`). Pixels
//! cross the border as planar 8-bit Y'CbCr 4:2:0, BT.709 limited range, chroma sited left, as
//! FFmpeg writes and reads them: yuv420p on V1 (opaque), yuva420p with straight alpha on
//! overlays. Media never converts colours and never sees RGB (D46).
//!
//! An intermediate holds exactly the frames the graph reads, at the render's frame size, at the
//! timeline rate: on V1 the segment's frames, on an overlay its frames from the first one its
//! fades need (`render::graph_skip`), so fades and keys work on them as on a source. Footage that
//! cannot be seeked to a frame is decoded from the item's start, but only those frames are kept.
//!
//! In a render in parts such footage is decoded once ([`Painting`]): the decoder of a part's
//! picture goes on to the next part's, which starts where it ended and is cut from the same graph
//! ([`link`]), and waits between them, blocked on its full pipe. A new decoder in every part would
//! decode all the parts before it again, about n²/2 parts for a clip across n.
//!
//! A clip that an effect shows (a clip parameter, `from` and `to` of a transition) is decoded by a
//! decoder of its own beside the clip's, at the frame's size, as V1 decodes a clip (its crop cut
//! first, when it has one), from its frame at the effect's first frame, its last frame repeated
//! after its end. Every frame of the painter gets frame n of each decoder. A transition drawn by
//! an effect is a painted picture of its own ([`At::Overlap`]), shown between the two clips.
//!
//! Effects are computed on a picture of the project's frame, whatever an overlay's scale: its
//! source is cropped, fitted to the frame and padded with transparency, and the graph then
//! scales the painted frame to the overlay's size and places it. Under an effect that changes
//! nothing, an overlay of the frame's size is therefore bit-exact, and a smaller one whose source
//! has the frame's size and BT.709 colours is scaled once, as without effects (within 2 in luma
//! and 8 in chroma). Any other source is resampled twice, once to the frame and once to the
//! overlay: the same place, different rounding. An overlay with effects and a scale above 1
//! enlarges the frame-sized picture, not the source.

use crate::backend::Backend;
use crate::entry;
use crate::error::MediaError;
use crate::process::{self, CancelToken, Decoder, Frames, Limits};
use crate::render::{self, LookFiles, PartCache, Profile, SDR709};
use cinecut_model::plan::{
    Paint, PlannedOverlay, RenderPlan, Seek, Segment, SegmentSource, ShownFootage, SourcePicture,
};
use cinecut_model::project::OverlayRect;
use cinecut_model::time::Time;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// A rectangle of pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The clip's own picture for one frame, as the render's graph has it before its effects.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    /// The render's frame size.
    pub w: u32,
    pub h: u32,
    /// yuv420p, or yuva420p (straight alpha) when `alpha`.
    pub yuv: &'a [u8],
    pub alpha: bool,
    /// Where the source's picture lies; outside it are bars (black on V1, transparent on
    /// overlays).
    pub inside: Rect,
}

/// Draws the frames of one `Paint` at one size. Called from several threads at once, in any
/// order.
pub trait Painter: Send + Sync {
    /// Clip frame `n` into `out`: yuv420p on V1, yuva420p with straight alpha on overlays. The
    /// old content of `out` is undefined. `picture`: the clip's own footage; `shown`: the footage
    /// of the clips it shows at the frames they show, in the order of `Paint::shown_footage`.
    fn paint(
        &self,
        n: i64,
        picture: Option<Picture>,
        shown: &[Picture],
        out: &mut [u8],
    ) -> Result<(), String>;
}

/// Makes painters; the engine implements it over cinecut-effects.
pub trait Painters: Sync {
    /// A painter of `paint` at `size` (the render's frame size), with alpha on overlays.
    fn painter(
        &self,
        paint: &Paint,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Box<dyn Painter + '_>, String>;
    /// Everything that decides the painted pixels of `paint` besides size and frames:
    /// `Paint::key`, the painters' version and the files as they are on disk now. Media builds
    /// its cache keys from it.
    fn key(&self, paint: &Paint) -> String;
}

/// For callers that render plans without paints: refuses to paint.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPainters;

impl Painters for NoPainters {
    fn painter(&self, _: &Paint, _: (u32, u32), _: bool) -> Result<Box<dyn Painter + '_>, String> {
        Err("this render cannot paint drawings or effects".into())
    }

    fn key(&self, paint: &Paint) -> String {
        format!("none-{}", paint.key())
    }
}

/// Bytes of one frame of planes: yuv420p, or yuva420p with `alpha`.
pub fn frame_len((w, h): (u32, u32), alpha: bool) -> usize {
    let (w, h) = (w as usize, h as usize);
    w * h * (1 + usize::from(alpha)) + 2 * w.div_ceil(2) * h.div_ceil(2)
}

/// Above this, the painted pictures of one part need too much room at once: the part is to be
/// split (`plan::parts` cuts at any frame). See [`painted_bytes`].
pub const MAX_PAINTED_BYTES: u64 = 2 << 30;

/// About how many bytes the painted pictures of `plan` take on disk at once: half their raw
/// size (FFV1 keeps camera footage at about a quarter of it and drawings at far less).
pub fn painted_bytes(plan: &RenderPlan, profile: Profile) -> u64 {
    let size = render::output_size(plan, profile);
    let segs = plan.segments.iter().map(|s| {
        let n = if s.paint.is_some() { s.frames } else { 0 };
        let d = if s.overlap.is_some() {
            s.dissolve_in
        } else {
            0
        };
        (n + d) as u64 * frame_len(size, false) as u64
    });
    let overlays =
        plan.overlays.iter().filter(|o| o.paint.is_some()).map(|o| {
            (o.head - render::graph_skip(o) + o.frames) as u64 * frame_len(size, true) as u64
        });
    segs.chain(overlays).sum::<u64>() / 2
}

/// Which picture of a plan a painted file stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum At {
    Segment(usize),
    Overlay(usize),
    /// The transition into segment `i` drawn by an effect (`Segment::overlap`).
    Overlap(usize),
}

/// The intermediate files of a part's painted pictures.
pub type PaintedFiles = std::collections::BTreeMap<At, std::path::PathBuf>;

/// One painted picture to make.
pub(crate) struct Job<'a> {
    pub at: At,
    pub paint: &'a Paint,
    /// Clip frame of the first frame, and how many.
    pub first: i64,
    pub count: i64,
    pub size: (u32, u32),
    pub alpha: bool,
    /// The footage it reads, each by a decoder of its own: the clip's own picture first when it
    /// has footage (`own`), then the footage of the clips it shows (`Paint::shown_footage`).
    pub streams: Vec<Stream<'a>>,
    /// `streams[0]` is the clip's own picture.
    pub own: bool,
    fps: String,
}

/// Footage a job reads.
pub(crate) struct Stream<'a> {
    /// FFmpeg arguments that write its frames as raw frames to stdout, one per frame of the job.
    pub decode: Vec<OsString>,
    /// Frames `decode` drops before the first: footage that cannot be seeked to a frame is decoded
    /// from the clip's start.
    pub dropped: i64,
    /// For footage that cannot be seeked to a frame, the graph it is decoded through, from which
    /// any run of its frames can be cut ([`link`]).
    graph: Option<Graph<'a>>,
    /// yuva420p (an overlay's own picture), else yuv420p.
    pub alpha: bool,
    /// Its frames' size: the render's frame, or footage the painter places itself
    /// (`Paint::placed_size`).
    pub size: (u32, u32),
    /// Where the source's picture lies; outside are bars.
    pub inside: Rect,
    /// The clip shown, for errors; `None`: the job's own footage.
    pub shows: Option<String>,
    /// The frame of its footage's clip at the job's first frame.
    from: i64,
    /// What starting its decoder again at the job's first frame costs: the source time from the
    /// clip's start it decodes.
    restart: Time,
}

impl Job<'_> {
    /// The clip's own picture's stream, when it has footage.
    pub(crate) fn own(&self) -> Option<&Stream<'_>> {
        self.streams.first().filter(|_| self.own)
    }

    /// Bytes of the frames of all its streams, one each.
    fn bytes_in(&self) -> usize {
        (self.streams.iter())
            .map(|s| frame_len(s.size, s.alpha))
            .sum()
    }
}

/// The one graph through which footage that cannot be seeked to a frame is decoded: from the
/// clip's start (an overlay's: its item's), whichever of its frames a render keeps. A range or a
/// part keeps a run of them (`skip`, `trim`), so frame k is the same in every run that has it.
enum Graph<'a> {
    Segment {
        plan: &'a RenderPlan,
        seg: &'a Segment,
        src_in: Time,
        path: &'a str,
        picture: &'a SourcePicture,
        look: String,
        fit: Fit,
    },
    Overlay {
        plan: &'a RenderPlan,
        o: &'a PlannedOverlay,
        r: OverlayRect,
        /// The size of the frames decoded: the render's, or footage's own for the painter to
        /// place (`Paint::placed_size`).
        own: (u32, u32),
        look: String,
    },
    /// A clip an effect shows; frames are those of the paint that shows it.
    Shown {
        plan: &'a RenderPlan,
        shown: ShownFootage<'a>,
        look: String,
    },
}

impl Graph<'_> {
    /// The decoder of its frames `first..end` (clip frames; an overlay's item frames).
    fn decode(&self, size: (u32, u32), first: i64, end: i64) -> Vec<OsString> {
        match self {
            Graph::Segment {
                plan,
                seg,
                src_in,
                path,
                picture,
                look,
                fit,
            } => {
                let cut = render::Cut {
                    skip: first,
                    end,
                    ..render::Cut::of(seg)
                };
                segment_decode(plan, cut, *src_in, path, picture, size, look, *fit)
            }
            Graph::Overlay {
                plan,
                o,
                r,
                own,
                look,
            } => raw_out(
                head(overlay_decode(plan, o, first, end - first, *own, r, look)),
                true,
            ),
            Graph::Shown { plan, shown, look } => {
                shown_decode(plan, shown, first, end, size, look).0
            }
        }
    }
}

/// The painted pictures a plan's picture run needs, at the frame size `size`.
pub(crate) fn jobs<'a>(
    plan: &'a RenderPlan,
    size: (u32, u32),
    looks: &LookFiles,
) -> Result<Vec<Job<'a>>, MediaError> {
    let fps = plan.fps.ratio();
    let mut out = Vec::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        let Some(paint) = seg.paint.as_deref() else {
            continue;
        };
        let footage = (!paint.inputs.is_empty()).then_some(&seg.source);
        let (decode, inside, graph) = match footage {
            Some(SegmentSource::Media {
                path,
                src_in,
                picture,
                ..
            }) => {
                let source = picture
                    .stretch
                    .or(paint.inputs.first().map(|p| p.size))
                    .unwrap_or(size);
                let look = render::look_filter(paint.look.as_ref(), looks, false)?;
                let cut = render::Cut::of(seg);
                let fit = Fit::of(paint, size);
                let decode = if picture.still > 0 {
                    let st = render::still_of(plan, path, picture.still)?;
                    let look = render::look_filter(paint.look.as_ref(), looks, st.alpha)?;
                    match fit {
                        Fit::Crop(r) => {
                            let at = fit.inside(source, size);
                            still_decode(plan, st, r.crop, at, seg.frames, size, &look, false)
                        }
                        _ => still_segment_decode(plan, st, seg.frames, size, &look),
                    }
                } else {
                    segment_decode(plan, cut, *src_in, path, picture, size, &look, fit)
                };
                // Decoded from the clip's start, `skip` being the segment's first clip frame.
                let unseekable = paint.inputs.first().is_some_and(|p| p.seek == Seek::Start);
                let graph = unseekable.then(|| Graph::Segment {
                    plan,
                    seg,
                    src_in: *src_in,
                    path,
                    picture,
                    look,
                    fit,
                });
                (
                    Some((decode, fit.size(size))),
                    fit.inside(source, size),
                    graph,
                )
            }
            _ => (None, full(size), None),
        };
        let mut streams = Vec::new();
        if let Some((decode, own_size)) = decode {
            streams.push(Stream {
                decode,
                dropped: seg.skip,
                graph,
                alpha: false,
                size: own_size,
                inside,
                shows: None,
                from: seg.clip_frame,
                restart: restart(paint, seg.clip_frame),
            });
        }
        let own = !streams.is_empty();
        streams.extend(shown_streams(
            plan,
            paint,
            seg.clip_frame,
            seg.frames,
            size,
            looks,
        )?);
        out.push(Job {
            at: At::Segment(i),
            paint,
            first: seg.clip_frame,
            count: seg.frames,
            size,
            alpha: segment_alpha(seg),
            streams,
            own,
            fps: fps.clone(),
        });
    }
    for (j, o) in plan.overlays.iter().enumerate() {
        let Some(paint) = o.paint.as_deref() else {
            continue;
        };
        let skip = render::graph_skip(o);
        let count = o.head - skip + o.frames;
        let mut own_size = size;
        let (decode, inside, graph) = if paint.inputs.is_empty() {
            (None, full(size), None)
        } else {
            let r = match paint.placed_size(size) {
                // Footage the painter places: cut and scaled to a size of its own.
                Some((crop, (w, h))) => {
                    own_size = (w, h);
                    OverlayRect {
                        crop,
                        x: 0,
                        y: 0,
                        w,
                        h,
                    }
                }
                None => paint.picture_rect(size).ok_or_else(|| {
                    MediaError::Unsupported(format!("overlay '{}' has an empty picture", o.clip))
                })?,
            };
            let look = render::look_filter(paint.look.as_ref(), looks, true)?;
            let inside = Rect {
                x: r.x.max(0) as u32,
                y: r.y.max(0) as u32,
                w: r.w,
                h: r.h,
            };
            let args = if o.picture.still > 0 {
                let st = render::still_of(plan, &o.path, o.picture.still)?;
                still_decode(plan, st, r.crop, inside, count, size, &look, true)
            } else {
                raw_out(
                    head(overlay_decode(plan, o, skip, count, own_size, &r, &look)),
                    true,
                )
            };
            let graph = (o.seek == Seek::Start).then_some(Graph::Overlay {
                plan,
                o,
                r,
                own: own_size,
                look,
            });
            (Some(args), inside, graph)
        };
        let mut streams = Vec::new();
        if let Some(decode) = decode {
            streams.push(Stream {
                decode,
                dropped: skip - render::overlay_skip(o).min(skip),
                graph,
                alpha: true,
                size: own_size,
                inside,
                shows: None,
                from: skip,
                restart: restart(paint, skip),
            });
        }
        let own = !streams.is_empty();
        streams.extend(shown_streams(plan, paint, skip, count, size, looks)?);
        out.push(Job {
            at: At::Overlay(j),
            paint,
            first: skip,
            count,
            size,
            alpha: true,
            streams,
            own,
            fps: fps.clone(),
        });
    }
    // Transitions drawn by effects: their whole overlap, which a range or part always holds.
    for (i, seg) in plan.segments.iter().enumerate() {
        let Some(paint) = seg.overlap.as_deref().filter(|_| seg.dissolve_in > 0) else {
            continue;
        };
        let count = seg.dissolve_in;
        out.push(Job {
            at: At::Overlap(i),
            paint,
            first: 0,
            count,
            size,
            alpha: false,
            streams: shown_streams(plan, paint, 0, count, size, looks)?,
            own: false,
            fps: fps.clone(),
        });
    }
    Ok(out)
}

/// What starting a decoder of `paint`'s footage again at its clip frame `first` costs: the source
/// time from the clip's start it decodes.
fn restart(paint: &Paint, first: i64) -> Time {
    let t = paint.fps.frames_to_time(first);
    match &paint.pace {
        Some(p) => p.src(t).saturating_sub(p.src_in),
        None => paint.speed.src(t),
    }
}

/// The streams of the footage of the clips `paint` shows, for its frames `first..first + count`.
fn shown_streams<'a>(
    plan: &'a RenderPlan,
    paint: &'a Paint,
    first: i64,
    count: i64,
    size: (u32, u32),
    looks: &LookFiles,
) -> Result<Vec<Stream<'a>>, MediaError> {
    let mut out = Vec::new();
    for shown in paint.shown_footage() {
        let input = shown.paint.inputs.first().ok_or_else(|| {
            MediaError::Unsupported(format!("clip '{}' has no footage", shown.paint.clip))
        })?;
        let look = render::look_filter(shown.paint.look.as_ref(), looks, false)?;
        let (decode, dropped) = if input.picture.still > 0 {
            // Every frame of a picture is the same: as many as the paint's.
            let st = render::still_of(plan, &input.path, input.picture.still)?;
            let look = render::look_filter(shown.paint.look.as_ref(), looks, st.alpha)?;
            let args = match shown.paint.picture_rect(size) {
                Some(r) if shown.paint.crop != [0.0; 4] => {
                    let at = shown_inside(shown.paint, size);
                    still_decode(plan, st, r.crop, at, count, size, &look, false)
                }
                _ => still_segment_decode(plan, st, count, size, &look),
            };
            (args, 0)
        } else {
            shown_decode(plan, &shown, first, first + count, size, &look)
        };
        let from = shown.start.saturating_add(first).min(shown.last).max(0);
        let graph = (input.seek == Seek::Start).then(|| Graph::Shown {
            plan,
            shown,
            look: look.clone(),
        });
        out.push(Stream {
            decode,
            dropped,
            graph,
            alpha: false,
            size,
            inside: shown_inside(shown.paint, size),
            shows: Some(shown.paint.clip.clone()),
            from,
            restart: restart(shown.paint, from),
        });
    }
    Ok(out)
}

/// Where a shown clip's picture lies in a frame of `size`: cropped and fitted as an overlay is,
/// or without a crop fitted as V1 fits footage.
fn shown_inside(paint: &Paint, size: (u32, u32)) -> Rect {
    if paint.crop != [0.0; 4]
        && let Some(r) = paint.picture_rect(size)
    {
        return Rect {
            x: r.x.max(0) as u32,
            y: r.y.max(0) as u32,
            w: r.w,
            h: r.h,
        };
    }
    let source = (paint.inputs.first())
        .map(|i| i.picture.stretch.unwrap_or(i.size))
        .unwrap_or(size);
    fitted(source, size)
}

/// A shown clip's footage as raw frames for the frames `first..end` of the paint that shows it:
/// its frames from `start + first`, its last one repeated after its end, through the filters V1
/// uses for a clip (speed or time map, rate, fit, conversions, look), its crop cut first. Footage
/// that can be seeked to a frame is sought there, other footage decoded from the clip's start
/// (the second value: the frames dropped before the first).
fn shown_decode(
    plan: &RenderPlan,
    shown: &ShownFootage,
    first: i64,
    end: i64,
    (w, h): (u32, u32),
    look: &str,
) -> (Vec<OsString>, i64) {
    let Some(input) = shown.paint.inputs.first() else {
        return (Vec::new(), 0);
    };
    let count = (end - first).max(0);
    let a = shown.start.saturating_add(first).min(shown.last).max(0);
    let b = shown
        .start
        .saturating_add(end)
        .min(shown.last + 1)
        .max(a + 1);
    let fps = plan.fps;
    let (src_in, skip) = if input.seek == Seek::Frame {
        (input.src_in.saturating_add(fps.frames_to_time(a)), 0)
    } else {
        (input.src_in, a)
    };
    let cut = render::Cut {
        path: &input.path,
        speed: input.speed,
        pace: input.pace.as_deref(),
        skip,
        end: skip + (b - a),
        kept: input.seek == Seek::Kept,
    };
    let (mut args, lead) =
        render::segment_input(plan, cut, src_in, &input.path, &[entry::Stream::Video]);
    let picture = &input.picture;
    let (fit, pad) = match shown
        .paint
        .picture_rect((w, h))
        .filter(|_| shown.paint.crop != [0.0; 4])
    {
        Some(r) => {
            let (cx, cy, cw, ch) = r.crop;
            (
                format!(
                    "crop={cw}:{ch}:{cx}:{cy},scale={}:{}:flags=bicubic{}",
                    r.w,
                    r.h,
                    render::convert(picture),
                ),
                format!("pad={w}:{h}:{}:{}:color=black,", r.x, r.y),
            )
        }
        None => (
            format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic{}",
                render::convert(picture)
            ),
            format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,"),
        ),
    };
    // The look grades the clip's picture, not the black around it.
    args.extend([
        "-filter_complex".into(),
        format!(
            "[0:v:0]{}{}{},setsar=1,format=yuv420p,{SDR709},trim={}end_frame={},setpts=PTS-STARTPTS,tpad=stop_mode=clone:stop=-1,trim=end_frame={count}[p]",
            render::timed(plan, (0, &input.path, picture), input.speed, input.pace.as_deref(), lead),
            render::stretch(picture),
            render::letterboxed(&fit, &pad, &render::tonemap(picture), look),
            if skip > lead.cut {
                format!("start_frame={}:", skip - lead.cut)
            } else {
                String::new()
            },
            cut.end - lead.cut,
        )
        .into(),
    ]);
    (raw_out(head(args), false), skip)
}

/// Where a V1 clip's footage is put for its painter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// Fitted into the frame as V1 fits footage.
    V1,
    /// Cropped and fitted as an overlay is (`Paint::picture_rect`): its crop comes before its
    /// effects.
    Crop(OverlayRect),
    /// Cut (in pixels of the source) and scaled to a size of its own, which the painter places
    /// (`Paint::placed_size`).
    Placed((u32, u32, u32, u32), (u32, u32)),
}

impl Fit {
    fn of(paint: &Paint, size: (u32, u32)) -> Fit {
        if let Some((crop, own)) = paint.placed_size(size) {
            return Fit::Placed(crop, own);
        }
        match paint.picture_rect(size) {
            Some(r) if paint.crop != [0.0; 4] => Fit::Crop(r),
            _ => Fit::V1,
        }
    }

    /// The size of the frames decoded for a frame of `size`.
    fn size(&self, size: (u32, u32)) -> (u32, u32) {
        match self {
            Fit::Placed(_, own) => *own,
            _ => size,
        }
    }

    /// Where the source's picture lies in them (`source`: its display size).
    fn inside(&self, source: (u32, u32), size: (u32, u32)) -> Rect {
        match self {
            Fit::V1 => fitted(source, size),
            Fit::Crop(r) => Rect {
                x: r.x.max(0) as u32,
                y: r.y.max(0) as u32,
                w: r.w,
                h: r.h,
            },
            Fit::Placed(_, own) => full(*own),
        }
    }

    /// The filters that put the source there, converting it on the way: to its size (without a
    /// comma), and onto black (ending with one, or nothing); its look goes between them
    /// ([`render::letterboxed`]).
    fn filters(&self, picture: &SourcePicture, (w, h): (u32, u32)) -> (String, String) {
        let convert = render::convert(picture);
        match self {
            Fit::V1 => (
                format!(
                    "scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic{convert}"
                ),
                format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,"),
            ),
            Fit::Crop(r) => {
                let (cx, cy, cw, ch) = r.crop;
                (
                    format!(
                        "crop={cw}:{ch}:{cx}:{cy},scale={}:{}:flags=bicubic{convert}",
                        r.w, r.h
                    ),
                    format!("pad={w}:{h}:{}:{}:color=black,", r.x, r.y),
                )
            }
            Fit::Placed((cx, cy, cw, ch), (pw, ph)) => (
                format!("crop={cw}:{ch}:{cx}:{cy},scale={pw}:{ph}:flags=bicubic{convert}"),
                String::new(),
            ),
        }
    }
}

/// A V1 clip's footage as its picture before effects, as raw frames: frames `cut` of the graph
/// the render uses for the clip without effects (speed, rate, conversions, look), put as `fit`
/// says.
#[allow(clippy::too_many_arguments)]
fn segment_decode(
    plan: &RenderPlan,
    cut: render::Cut<'_>,
    src_in: Time,
    path: &str,
    picture: &SourcePicture,
    size: (u32, u32),
    look: &str,
    fit: Fit,
) -> Vec<OsString> {
    let (mut args, lead) = render::segment_input(plan, cut, src_in, path, &[entry::Stream::Video]);
    let chain = match fit {
        Fit::V1 => render::segment_picture(0, plan, cut, picture, lead, size, look),
        _ => render::fitted_segment_picture(
            0,
            plan,
            cut,
            picture,
            lead,
            fit.filters(picture, size),
            look,
        ),
    };
    args.extend(["-filter_complex".into(), format!("{chain}[p]").into()]);
    raw_out(head(args), false)
}

/// A picture on V1 as its picture before effects: fitted into the frame as V1 fits footage,
/// `count` frames of it.
fn still_segment_decode(
    plan: &RenderPlan,
    st: &cinecut_model::plan::PreparedStill,
    count: i64,
    size: (u32, u32),
    look: &str,
) -> Vec<OsString> {
    let mut args = render::still_input(st);
    let chain = render::still_segment_picture(0, plan, st, count, size, look, None);
    args.extend(["-filter_complex".into(), format!("{chain}[p]").into()]);
    raw_out(head(args), false)
}

/// A picture as an overlay's or a shown clip's picture before effects: cropped (`crop`, in pixels
/// of its upright size) and scaled to `r`, converted and graded once, placed in a frame of `size`
/// (transparent around it with `alpha`, else black), `count` frames of it.
#[allow(clippy::too_many_arguments)]
fn still_decode(
    plan: &RenderPlan,
    st: &cinecut_model::plan::PreparedStill,
    crop: (u32, u32, u32, u32),
    r: Rect,
    count: i64,
    (w, h): (u32, u32),
    look: &str,
    alpha: bool,
) -> Vec<OsString> {
    let (px, py, pw, ph) = render::still_crop(crop, st.upright, st.size);
    // Graded before it is laid over black, so that the look leaves that black alone.
    let over_black = st.alpha && !alpha;
    let mut args = render::still_input(st);
    args.extend([
        "-filter_complex".into(),
        format!(
            "[0:v:0]crop={pw}:{ph}:{px}:{py},{}{},{}setsar=1,format={},{SDR709},pad={w}:{h}:{}:{}:color=black{},{}[p]",
            match over_black {
                true => format!("{look}{}", render::still_over_black(0, (pw, ph))),
                false => String::new(),
            },
            render::still_scale(alpha, (r.w.max(2), r.h.max(2))),
            if over_black { "" } else { look },
            pix_fmt(alpha),
            r.x,
            r.y,
            if alpha { "@0" } else { "" },
            render::still_loop(plan, count),
        )
        .into(),
    ]);
    raw_out(head(args), alpha)
}

fn full((w, h): (u32, u32)) -> Rect {
    Rect { x: 0, y: 0, w, h }
}

/// Where the V1 graph puts a source of display size `src` in a `frame`: fitted inside
/// (`scale` with `force_original_aspect_ratio=decrease`, sizes rounded to nearest), centred by
/// `pad`, which keeps position and size on the chroma grid of 4:2:0 footage.
pub(crate) fn fitted(src: (u32, u32), frame: (u32, u32)) -> Rect {
    let (x, y, w, h) = cinecut_model::plan::fitted(src, frame);
    Rect { x, y, w, h }
}

/// The overlay's source as its picture before effects: cropped and fitted into the frame
/// (`r`, from `Paint::picture_rect`) with the filters the overlay graph uses without effects,
/// graded, and padded with transparency to the frame; item frames `skip..skip + count`, decoded
/// from where the source can be seeked to (`render::overlay_skip`).
fn overlay_decode(
    plan: &RenderPlan,
    o: &PlannedOverlay,
    skip: i64,
    count: i64,
    (w, h): (u32, u32),
    r: &cinecut_model::project::OverlayRect,
    look: &str,
) -> Vec<OsString> {
    let from = render::overlay_skip(o).min(skip);
    let (mut args, lead) = render::overlay_input(plan, o, from, skip - from + count);
    let trim = if skip > from {
        format!(
            "trim=start_frame={}:end_frame={},setpts=PTS-STARTPTS",
            skip - from,
            skip - from + count
        )
    } else if lead.cut > 0 {
        // The frames kept after `fps` keep their timestamps (`render::timed`); a raw output
        // would repeat the first frame from 0 up to them.
        format!("trim=end_frame={count},setpts=PTS-STARTPTS")
    } else {
        format!("trim=end_frame={count}")
    };
    let (cx, cy, cw, ch) = r.crop;
    args.extend([
        "-filter_complex".into(),
        format!(
            "[0:v:0]{}{}crop={cw}:{ch}:{cx}:{cy},scale={}:{}:flags=bicubic{},{}{look}setsar=1,format=yuva420p,{SDR709},pad={w}:{h}:{}:{}:color=black@0,tpad=stop_mode=clone:stop=-1,{trim}[p]",
            render::timed(plan, (0, &o.path, &o.picture), o.speed, o.pace.as_deref(), lead),
            render::stretch(&o.picture),
            r.w,
            r.h,
            render::convert(&o.picture),
            render::tonemap(&o.picture),
            r.x,
            r.y,
        )
        .into(),
    ]);
    args
}

fn head(inputs: Vec<OsString>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error"]
        .iter()
        .map(OsString::from)
        .collect();
    args.extend(inputs);
    args
}

fn raw_out(mut args: Vec<OsString>, alpha: bool) -> Vec<OsString> {
    args.extend(
        [
            "-map",
            "[p]",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_fmt(alpha),
            "pipe:1",
        ]
        .iter()
        .map(OsString::from),
    );
    args
}

fn pix_fmt(alpha: bool) -> &'static str {
    if alpha { "yuva420p" } else { "yuv420p" }
}

/// FFmpeg arguments that encode raw frames from stdin to `out`: FFV1 level 3, every frame a
/// key frame, slices for threads (measured for P12.1: 4 threads encode 1080p at 110 fps, and
/// 2160p wants more), BT.709 limited range, Matroska. The frames themselves are labelled
/// BT.709: asked for on the output only, FFmpeg 9 converts untagged frames (taken as BT.601).
/// Their chroma is labelled as sited left, where the painter puts it and where FFmpeg's decoders
/// put footage's: FFmpeg 9 resamples chroma by its siting where it converts (`xfade` works in
/// 4:4:4), so a painted picture must carry the same siting as the source it replaces.
fn encode_args(job: &Job, out: &Path) -> Vec<OsString> {
    let (w, h) = job.size;
    let big = u64::from(w) * u64::from(h) > 1920 * 1088;
    let (slices, threads) = if big { ("16", "8") } else { ("4", "4") };
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt(job.alpha),
        "-s",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(format!("{w}x{h}").into());
    args.push("-framerate".into());
    args.push(job.fps.clone().into());
    args.extend(
        [
            "-chroma_sample_location",
            "left",
            "-i",
            "pipe:0",
            "-vf",
            SDR709,
            "-c:v",
            "ffv1",
            "-level",
            "3",
            "-g",
            "1",
            "-slices",
            slices,
            "-slicecrc",
            "0",
            "-threads",
            threads,
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-f",
            "matroska",
        ]
        .iter()
        .map(OsString::from),
    );
    args.push(out.as_os_str().to_os_string());
    args
}

/// The cache key of a painted picture: what decides its pixels (the painters' key, which frames,
/// the size and rate), how media decodes and encodes it (FFmpeg's version, the arguments with
/// input files identified by size and time as in the part cache), never where it is written.
pub(crate) fn key(
    cache: &PartCache,
    backend: &Backend,
    job: &Job,
    painters: &dyn Painters,
    temp: &[&Path],
) -> String {
    let of = |s: &Stream| cache.key(backend, &s.decode, Path::new("pipe:1"), temp, &[]);
    let mut decode = job.own().map(of).unwrap_or_default();
    // The clips it shows, each by its decoder's arguments (only when there are some, so the keys
    // of other pictures stay as they were).
    for s in &job.streams[usize::from(job.own)..] {
        decode.push('\n');
        decode.push_str(&of(s));
    }
    let encode = encode_args(job, Path::new("<out>"));
    let encode: Vec<String> = encode
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let data = format!(
        "cinecut-painted-1\n{}\n{} {} {}x{} {} {}\n{}\n{}\n{}",
        painters.key(job.paint),
        job.first,
        job.count,
        job.size.0,
        job.size.1,
        job.fps,
        job.alpha,
        backend.caps.version,
        decode,
        encode.join("\n")
    );
    let h = |salt: &str| cinecut_model::project::fnv1a64(format!("{salt}{data}").as_bytes());
    format!("{:016x}{:016x}", h(""), h("second half "))
}

/// Painting threads: the cores, at most 6, fewer when the buffers of large frames would need
/// more than about 256 MB. With shown clips, also fewer when the canvases each thread draws them
/// on (two per picture, RGBA) would need more than about 1 GB.
fn threads(job: &Job) -> usize {
    let frame = frame_len(job.size, job.alpha).max(1);
    let fit = (256 << 20) / (2 * frame);
    let shown = job.streams.len() - usize::from(job.own);
    let fit = if job.paint.clips.is_empty() {
        fit
    } else {
        let canvas = job.size.0 as usize * job.size.1 as usize * 4;
        let pictures = 1 + shown.max(job.paint.clips.len());
        let per = (job.bytes_in() + frame + 2 * canvas * pictures).max(1);
        fit.min((1 << 30) / per + 2)
    };
    fit.saturating_sub(2).clamp(1, 6)
}

/// A decoder of footage that cannot be seeked to a frame, at the first frame of a job of a render
/// in parts, which goes on from part to part ([`Painting`]).
pub(crate) struct Reading {
    pub decoder: Decoder,
    /// Where its frames end: at the end of the last job of the clip it goes on to.
    pub end: i64,
    /// Frames it decodes and drops before this job's: all before them when it starts here,
    /// none when it comes from the part before.
    pub dropped: i64,
}

/// Make the painted picture `job` into `out`, each of its streams read by its entry of `readings`
/// (a decoder that goes on from part to part) or else by a decoder of its own. Returns, by
/// stream, the decoders whose frames go on beyond this job's. Errors name the clip (a decoder's
/// the clip it shows), a painter's its frame too.
pub(crate) fn make(
    backend: &Backend,
    job: &Job,
    out: &Path,
    painters: &dyn Painters,
    cancel: &CancelToken,
    mut readings: Vec<Option<Reading>>,
) -> Result<Vec<Option<Decoder>>, MediaError> {
    let clip = job.paint.clip.clone();
    let failed = |frame: i64, message: String| MediaError::Painter {
        clip: clip.clone(),
        frame,
        message,
    };
    let painter = painters
        .painter(job.paint, job.size, job.alpha)
        .map_err(|e| failed(job.first, e))?;
    let bytes = frame_len(job.size, job.alpha);
    let pictures: Vec<(bool, Rect, usize, (u32, u32))> = (job.streams.iter())
        .map(|s| (s.alpha, s.inside, frame_len(s.size, s.alpha), s.size))
        .collect();
    let frames = Frames {
        count: u64::try_from(job.count).unwrap_or(0),
        bytes_in: job.bytes_in(),
        bytes_out: bytes,
        threads: threads(job),
    };
    readings.resize_with(job.streams.len(), || None);
    // The run ends when nothing moves for `STALL` (D64), not after a total: a slow machine that
    // still makes frames goes on. Before the first frame its decoders may drop frames, at two a
    // second at least; never the time a decoder waited between parts.
    let dropped: i64 = (job.streams.iter().zip(&readings))
        .map(|(s, r)| r.as_ref().map_or(s.dropped, |r| r.dropped))
        .sum();
    let limits = Limits {
        timeout: process::STALL + Duration::from_secs(u64::try_from(dropped).unwrap_or(0) / 2),
        max_stdout: 0,
    };
    let first = job.first;
    let own = job.own;
    let paint = |n: u64, input: Option<&[u8]>, out: &mut [u8]| {
        let mut all: Vec<Picture> = Vec::with_capacity(pictures.len());
        if let Some(buf) = input {
            let mut at = 0;
            for &(alpha, inside, len, (w, h)) in &pictures {
                let yuv = buf.get(at..at + len).ok_or("a frame of the wrong size")?;
                all.push(Picture {
                    w,
                    h,
                    yuv,
                    alpha,
                    inside,
                });
                at += len;
            }
        }
        let (picture, shown) = match all.split_first() {
            Some((p, rest)) if own => (Some(*p), rest),
            _ => (None, &all[..]),
        };
        painter.paint(first + n as i64, picture, shown, out)
    };
    let encode = encode_args(job, out);
    // A decoder for every stream that has none waiting; dropped on an error, which ends them.
    let mut decoders = Vec::with_capacity(job.streams.len());
    let mut ends = Vec::with_capacity(job.streams.len());
    for (s, r) in job.streams.iter().zip(readings) {
        match r {
            Some(r) => {
                ends.push(r.end <= job.first + job.count);
                decoders.push(r.decoder);
            }
            None => {
                let started = match &s.shows {
                    None => Decoder::start(&backend.ffmpeg, &s.decode),
                    Some(c) => Decoder::named(&backend.ffmpeg, &s.decode, shown_decoder(c)),
                };
                decoders.push(started.map_err(|e| of_clip(e, &clip))?);
                ends.push(true);
            }
        }
    }
    let ran = if decoders.is_empty() {
        process::run_fed(&backend.ffmpeg, &encode, frames, limits, cancel, &paint)
    } else {
        let inputs = (decoders.iter_mut().zip(&ends).zip(&pictures))
            .map(|((decoder, &last), p)| process::Input {
                decoder,
                last,
                bytes: p.2,
            })
            .collect();
        process::run_inputs(
            &backend.ffmpeg,
            inputs,
            &encode,
            frames,
            limits,
            cancel,
            &paint,
        )
    };
    match process::writing(ran, out) {
        Ok(_) => Ok((decoders.into_iter().zip(ends))
            .map(|(d, last)| (!last).then_some(d))
            .collect()),
        Err(MediaError::Painter { frame, message, .. }) => Err(failed(first + frame, message)),
        Err(MediaError::Stalled {
            secs, last, stderr, ..
        }) => Err(MediaError::Stalled {
            what: format!("painting clip '{clip}'"),
            secs,
            last: last.map(|n| first + n),
            stderr,
        }),
        Err(e) => Err(of_clip(e, &clip)),
    }
}

/// What the decoder of a clip shown by an effect does, for errors.
fn shown_decoder(clip: &str) -> String {
    format!("decoding frames of clip '{clip}' for painting")
}

/// `e`, saying whose picture was being painted (stderr stays as FFmpeg wrote it).
fn of_clip(e: MediaError, clip: &str) -> MediaError {
    match e {
        MediaError::Failed { what, code, stderr } => MediaError::Failed {
            what: format!("clip '{clip}': {what}"),
            code,
            stderr,
        },
        MediaError::Io(m) => MediaError::Io(format!("clip '{clip}': {m}")),
        MediaError::Timeout { secs, stderr } => MediaError::Timeout {
            secs,
            stderr: format!("{stderr}\npainting clip '{clip}'"),
        },
        MediaError::Stalled {
            what,
            secs,
            last,
            stderr,
        } => MediaError::Stalled {
            what: format!("clip '{clip}': {what}"),
            secs,
            last,
            stderr,
        },
        e => e,
    }
}

/// Make the painted pictures of `plan`'s picture run at `profile` into `dir`, for
/// `render::compile_part_picture_painted`. `looks` holds the plan's baked looks
/// (`render::bake_looks`). A failed picture leaves no file.
pub fn make_pictures(
    backend: &Backend,
    plan: &RenderPlan,
    profile: Profile,
    looks: &LookFiles,
    dir: &Path,
    painters: &dyn Painters,
    cancel: &CancelToken,
) -> Result<PaintedFiles, MediaError> {
    let size = render::output_size(plan, profile);
    let mut files = PaintedFiles::new();
    for (n, job) in jobs(plan, size, looks)?.iter().enumerate() {
        let file = dir.join(format!("paint{n}.mkv"));
        make(backend, job, &file, painters, cancel, Vec::new()).inspect_err(|_| {
            let _ = std::fs::remove_file(&file);
        })?;
        files.insert(job.at, file);
    }
    Ok(files)
}

/// How the decoder of a stream of a job of a render in parts goes on ([`link`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Link {
    /// The stream (job, stream) of the next part that continues this one's decoder.
    pub next: Option<(usize, usize)>,
    /// The first stream (part, job, stream) of the footage that this one continues, whose graph
    /// its decoders run: itself when it continues none.
    pub head: Stage,
    /// Where the frames of the decoder end: at the end of the last job that continues it.
    pub end: i64,
}

/// A stream of a render in parts: (part, job, stream).
pub(crate) type Stage = (usize, usize, usize);

/// Links the streams of jobs of consecutive parts that read their footage through one decoder.
/// Footage that cannot be seeked to a frame is decoded from the clip's start, so a decoder of its
/// own in every part would decode all the parts before it again.
///
/// A stream continues one of the part before whose job ends where its job starts when the first
/// stream of that one's footage (the head) has the same arguments for the frames from its first
/// to this job's end. Every decoder of the footage runs the head's graph, from the first frame it
/// is needed for to the last job's end. Frame k of a graph does not depend on where it starts and
/// ends cutting (it decodes from the clip's start, and its input runs 0.5 s of source past its
/// last frame), so each job gets the frames its own decoder gives it. A job that overlaps the one
/// before (a part boundary inside an overlay's fade or a dissolve) starts decoders of its own, as
/// before. The clips an effect shows are streams of the job as its own footage is.
pub(crate) fn link(parts: &[Vec<Job>]) -> Vec<Vec<Vec<Link>>> {
    let mut links: Vec<Vec<Vec<Link>>> = (parts.iter().enumerate())
        .map(|(i, jobs)| {
            (jobs.iter().enumerate())
                .map(|(j, job)| {
                    (0..job.streams.len())
                        .map(|k| Link {
                            next: None,
                            head: (i, j, k),
                            end: job.first + job.count,
                        })
                        .collect()
                })
                .collect()
        })
        .collect();
    for i in 1..parts.len() {
        for (b, job) in parts[i].iter().enumerate() {
            for (k, stream) in job.streams.iter().enumerate() {
                let Some(graph) = &stream.graph else {
                    continue;
                };
                let end = job.first + job.count;
                let continues = |a: usize, m: usize| {
                    let (prev, link) = (&parts[i - 1][a], links[i - 1][a][m]);
                    let (hp, hj, hk) = link.head;
                    let head = &parts[hp][hj];
                    link.next.is_none()
                        && prev.first + prev.count == job.first
                        && head.streams[hk].graph.as_ref().is_some_and(|g| {
                            g.decode(head.size, head.first, end)
                                == graph.decode(job.size, head.first, end)
                        })
                };
                let found = (0..parts[i - 1].len())
                    .flat_map(|a| (0..parts[i - 1][a].streams.len()).map(move |m| (a, m)))
                    .find(|&(a, m)| continues(a, m));
                if let Some((a, m)) = found {
                    links[i - 1][a][m].next = Some((b, k));
                    links[i][b][k].head = links[i - 1][a][m].head;
                }
            }
        }
    }
    for i in (0..parts.len().saturating_sub(1)).rev() {
        for a in 0..links[i].len() {
            for m in 0..links[i][a].len() {
                if let Some((b, k)) = links[i][a][m].next {
                    links[i][a][m].end = links[i + 1][b][k].end;
                }
            }
        }
    }
    links
}

/// Most decoders that wait between parts at once. A waiting FFmpeg uses no processor but keeps
/// the frames of its decoder and filters (measured: about 180 MB for 1080p H.264). Beyond this,
/// the decoders that cost least to start again end, and the parts that need them decode from the
/// clip's start, as every part did before ([`Painting::wait`]).
const MAX_WAITING: usize = 4;

/// A decoder waiting at a job that needs none of its frames (its picture or its part is cached)
/// passes them on, read and dropped, when that costs less than starting a new one where frames
/// are needed again. Passing costs decoding and a trip through the pipe per frame; a new decoder
/// decodes every frame from the clip's start again, since the footage cannot be seeked to a frame.
/// A frame costs about twice as much to decode as to pass through the pipe (measured for P12.5b
/// on light 1080p H.264 at 59.94 fps into a 30 fps film: about 2.3 and 1.1 ms; camera footage
/// costs more to decode), so passing n frames is worth it for a decoder that has decoded at least
/// n / 2 so far.
const PASS_PER_DECODED: i64 = 2;

/// The painted pictures of a render in parts: the jobs of every part, how the decoders of their
/// streams go on from part to part ([`link`]), and the decoders waiting between parts, each
/// blocked on its full pipe. Dropping it ends them, whatever ends the render.
pub(crate) struct Painting<'a> {
    pub jobs: Vec<Vec<Job<'a>>>,
    links: Vec<Vec<Vec<Link>>>,
    /// Decoders by the stream at whose job's first frame they wait, with what starting them again
    /// would cost: the source time from the clip's start.
    waiting: BTreeMap<Stage, (Decoder, Time)>,
}

impl<'a> Painting<'a> {
    pub(crate) fn new(
        parts: &'a [RenderPlan],
        size: (u32, u32),
        looks: &LookFiles,
    ) -> Result<Painting<'a>, MediaError> {
        let jobs = (parts.iter())
            .map(|p| jobs(p, size, looks))
            .collect::<Result<Vec<_>, _>>()?;
        let links = link(&jobs);
        Ok(Painting {
            jobs,
            links,
            waiting: BTreeMap::new(),
        })
    }

    /// Whether a decoder may go on from part to part: some stream continues one of the part
    /// before.
    pub(crate) fn goes_on(&self) -> bool {
        (self.links.iter().flatten().flatten()).any(|l| l.next.is_some())
    }

    /// Make job `at` (part, index) into `out`, each stream with the decoder that waits for it if
    /// there is one; a stream's decoder waits for the next part's job of its footage if that is
    /// worth it. `needs` says whether a job will need frames (neither its picture nor its part is
    /// cached).
    pub(crate) fn make(
        &mut self,
        at: (usize, usize),
        backend: &Backend,
        out: &Path,
        painters: &dyn Painters,
        cancel: &CancelToken,
        needs: &dyn Fn((usize, usize)) -> bool,
    ) -> Result<(), MediaError> {
        let count = self.jobs[at.0][at.1].streams.len();
        let mut readings = Vec::with_capacity(count);
        let mut nexts = Vec::with_capacity(count);
        for k in 0..count {
            let stage = (at.0, at.1, k);
            let waiting = self.waiting.remove(&stage);
            let link = self.links[at.0][at.1][k];
            let next = (link.next.map(|(b, m)| (at.0 + 1, b, m)))
                .filter(|&n| self.worth(n, self.stream(n).from, needs) && self.room(n));
            let job = &self.jobs[at.0][at.1];
            let (hp, hj, hk) = link.head;
            let reading = match waiting {
                Some((decoder, _)) => Some(Reading {
                    decoder,
                    end: link.end,
                    dropped: 0,
                }),
                None => match (next, &self.jobs[hp][hj].streams[hk].graph) {
                    (Some(_), Some(graph)) => {
                        let args = graph.decode(job.size, job.first, link.end);
                        let stream = &job.streams[k];
                        let decoder = match &stream.shows {
                            None => Decoder::start(&backend.ffmpeg, &args),
                            Some(c) => Decoder::named(&backend.ffmpeg, &args, shown_decoder(c)),
                        };
                        Some(Reading {
                            decoder: decoder.map_err(|e| of_clip(e, &job.paint.clip))?,
                            end: link.end,
                            dropped: stream.dropped,
                        })
                    }
                    _ => None,
                },
            };
            readings.push(reading);
            nexts.push(next);
        }
        let job = &self.jobs[at.0][at.1];
        let onward = make(backend, job, out, painters, cancel, readings)?;
        for (decoder, next) in onward.into_iter().zip(nexts) {
            if let (Some(decoder), Some(n)) = (decoder, next) {
                self.wait(n, decoder);
            }
        }
        Ok(())
    }

    /// Job `at` needs no frames: its picture or its part is cached. A decoder that waits for one
    /// of its streams passes its frames on to the next part's job of the footage, or ends
    /// ([`PASS_PER_DECODED`]).
    pub(crate) fn pass(
        &mut self,
        at: (usize, usize),
        cancel: &CancelToken,
        needs: &dyn Fn((usize, usize)) -> bool,
    ) -> Result<(), MediaError> {
        for k in 0..self.jobs[at.0][at.1].streams.len() {
            let stage = (at.0, at.1, k);
            let Some((mut decoder, _)) = self.waiting.remove(&stage) else {
                continue;
            };
            let job = &self.jobs[at.0][at.1];
            let from = job.streams[k].from;
            let next = (self.links[at.0][at.1][k]
                .next
                .map(|(b, m)| (at.0 + 1, b, m)))
            .filter(|&n| self.worth(n, from, needs) && self.room(n));
            let Some(next) = next else {
                continue;
            };
            let count = u64::try_from(job.count).unwrap_or(0);
            // Ended when no frame passes for `STALL` (D64).
            let limits = Limits {
                timeout: process::STALL,
                max_stdout: 0,
            };
            let bytes = frame_len(job.streams[k].size, job.streams[k].alpha);
            process::skip_frames(&mut decoder, count, bytes, limits, cancel)
                .map_err(|e| of_clip(e, &job.paint.clip))?;
            self.wait(next, decoder);
        }
        Ok(())
    }

    fn stream(&self, (p, j, k): Stage) -> &Stream<'a> {
        &self.jobs[p][j].streams[k]
    }

    /// Lets `decoder` wait at the first frame of the job of stream `at`, in place of the decoder
    /// cheapest to start again of those that wait for a later part than the one being made, when
    /// [`MAX_WAITING`] wait already and that one costs less; otherwise it ends.
    fn wait(&mut self, at: Stage, decoder: Decoder) {
        let cost = self.stream(at).restart;
        if self.waiting.len() >= MAX_WAITING {
            match self.cheapest_later(at) {
                Some((k, c)) if c < cost => drop(self.waiting.remove(&k)),
                _ => return,
            }
        }
        self.waiting.insert(at, (decoder, cost));
    }

    /// Whether a decoder may wait for stream `at` ([`Painting::wait`]).
    fn room(&self, at: Stage) -> bool {
        self.waiting.len() < MAX_WAITING
            || self
                .cheapest_later(at)
                .is_some_and(|(_, c)| c < self.stream(at).restart)
    }

    /// Of the decoders that wait for a part from `at`'s on, the one cheapest to start again. Those
    /// that wait for the part being made are about to be read.
    fn cheapest_later(&self, at: Stage) -> Option<(Stage, Time)> {
        (self.waiting.iter())
            .filter(|(k, _)| k.0 >= at.0)
            .map(|(k, (_, c))| (*k, *c))
            .min_by_key(|&(_, c)| c)
    }

    /// Whether a decoder that has decoded `decoded` frames of its footage, about to give the
    /// first frame of the job of stream `at`, is worth keeping: a job of the footage from `at` on
    /// needs frames, and passing those before it costs less than decoding them again
    /// ([`PASS_PER_DECODED`]).
    fn worth(&self, at: Stage, decoded: i64, needs: &dyn Fn((usize, usize)) -> bool) -> bool {
        let mut t = at;
        while !needs((t.0, t.1)) {
            match self.links[t.0][t.1][t.2].next {
                Some((b, m)) => t = (t.0 + 1, b, m),
                None => return false,
            }
        }
        self.stream(t).from - decoded <= PASS_PER_DECODED * decoded
    }

    /// After part `part`: no decoder waits for its jobs any more.
    pub(crate) fn done_with(&mut self, part: usize) {
        self.waiting.retain(|&(p, _, _), _| p > part);
    }
}

/// Whether the intermediate of a painted segment keeps its transparency: a drawn source without
/// effects with a look, which the segment's chain grades before laying it over black, so that
/// what the drawing leaves empty stays black (with effects the painter grades the drawing).
pub(crate) fn segment_alpha(seg: &Segment) -> bool {
    seg.look.is_some() && seg.paint.as_deref().is_some_and(|p| p.inputs.is_empty())
}

/// The picture chain of a painted segment in the render's graph: the intermediate of `size`, read
/// from its first frame, on the timeline's clock, graded by `look` (the segment's: a drawn source
/// without effects keeps its look there, painted with its transparency and laid over black after
/// it, [`segment_alpha`]), placed by the clip's transform (`placing`) when it has one without keys
/// on scale and position.
pub(crate) fn segment_chain(
    k: usize,
    plan: &RenderPlan,
    seg: &Segment,
    size: (u32, u32),
    look: &str,
    placing: Option<&render::Placing>,
) -> String {
    let fps = plan.fps.ratio();
    let (cut, (w, h), pad) = match placing {
        Some(p) => (p.cut_and_scale(""), (p.visible.2, p.visible.3), p.pad()),
        None => (String::new(), size, String::new()),
    };
    // Laid over black in RGB, so the look stays in RGB (`render::LOOK_TO_YUV`).
    let alpha = segment_alpha(seg);
    let look = match alpha {
        true => look.strip_suffix(render::LOOK_TO_YUV).unwrap_or(look),
        false => look,
    };
    let black = match alpha {
        true => format!(
            "format=rgba[pb{k}];color=c=black:s={w}x{h}:r={fps},format=rgba[pk{k}];[pk{k}][pb{k}]overlay=format=rgb:shortest=1,scale=out_color_matrix=bt709:out_range=tv,"
        ),
        false => String::new(),
    };
    format!(
        "[{k}:v:0]{},fps={fps}:start_time=0,{cut}{look}{black}setsar=1,format=yuv420p,{SDR709},{pad}trim=end_frame={},setpts=PTS-STARTPTS",
        clock(plan),
        seg.frames
    )
}

/// The picture chain of a transition drawn by an effect in the render's graph: its `frames`
/// frames, read from the first, on the timeline's clock.
pub(crate) fn overlap_chain(k: usize, plan: &RenderPlan, frames: i64) -> String {
    let fps = plan.fps.ratio();
    format!(
        "[{k}:v:0]{},fps={fps}:start_time=0,setsar=1,format=yuv420p,{SDR709},trim=end_frame={frames},setpts=PTS-STARTPTS",
        clock(plan),
    )
}

/// Timestamps of an intermediate on the timeline's clock: Matroska keeps milliseconds, so
/// frame k is put at k / fps exactly (every frame is a key frame, read in order).
pub(crate) fn clock(plan: &RenderPlan) -> String {
    format!("settb=expr={}/{},setpts=N", plan.fps.den, plan.fps.num)
}
