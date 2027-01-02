//! Frames of a `Paint` (P12.4): the clip's picture (footage planes, or a drawn source) through
//! the clip's effects, and back to planes.
//!
//! - Footage comes as planes with its crop and look already applied by FFmpeg, and goes to RGBA
//!   once ([`yuv::to_rgba`]); a drawn source is drawn, then cropped and fitted as the `Paint`
//!   says and given its look.
//! - Each effect takes the result of the one before as its `picture`, in RGBA, with its own clock.
//! - The result goes back to planes once: opaque over black (V1), or with straight alpha
//!   (overlays). Samples of footage that no layer touched are copied, not converted, so an effect
//!   that only shows `picture` is bit-exact and one that draws a corner leaves the rest so.
//! - Frames without footage whose layers are the same as the frame before are not drawn again.
//! - A clip that an effect shows (a clip parameter, `from` and `to` of a transition) is drawn by a
//!   composer of its own at its frame (`PaintClip::start` plus the frame, its last one after its
//!   end), into RGBA with transparency outside its picture, and handed to the layers that show
//!   it. Its footage comes as planes like the clip's own, in the order of `Paint::shown_footage`.
//!
//! For lint (P12.5): [`Composer::facts`] reads a frame's texts and whether it shows anything
//! from the parsed drawings, without drawing; [`Composer::luminance`] gives the brightness of
//! frames drawn at the composer's (small) size over a neutral grey picture, for flashes.

use crate::facts::{self, Facts, Shows, TextBox, sample_frames};
use crate::library::Library;
use crate::paint::{self, Canvas, Fit, Looks, Stack, fault};
use crate::treat::{self, Affine};
use crate::yuv::{self, Planes, Rect, Touched};
use cinecut_lang::fx::{Bound, Effect, Files, FxError, Layer, Place, Stage};
use cinecut_model::effect::{DrawingSource, EffectDef};
use cinecut_model::plan::{Paint, PixelRect};
use cinecut_model::time::{Rate, Time};
use cinecut_perception::video::Grid;
use resvg::tiny_skia::Transform;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// The clip's own picture for one frame: planes at the output size, and where the source's
/// picture lies in them (bars outside, transparent for effects).
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub planes: Planes<'a>,
    pub inside: Rect,
}

/// A frame of a clip that cannot be drawn: the clip frame, the part (`None`: the drawn source,
/// `Some(i)`: the paint's effect `i`) and why, with the place in that part's definition or SVG.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameError {
    pub frame: i64,
    pub part: Option<usize>,
    pub error: FxError,
    /// `Some(id)`: the error is of clip `id`, which the paint shows (at any depth); `part` and
    /// `error` are then that clip's. Boxed: errors travel in every `Result` of a frame.
    pub clip: Option<Box<str>>,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.clip {
            Some(c) => write!(
                f,
                "frame {}: clip '{c}' it shows: {}",
                self.frame, self.error
            ),
            None => write!(f, "frame {}: {}", self.frame, self.error),
        }
    }
}

impl std::error::Error for FrameError {}

/// Draws the frames of one `Paint` at one output size. Shared by threads; frames come in any
/// order.
pub struct Composer {
    size: (u32, u32),
    alpha: bool,
    fps: Rate,
    clip_frames: i64,
    library: Arc<Library>,
    looks: Looks,
    /// A drawn source, or `None` for footage.
    source: Option<Source>,
    effects: Vec<Step>,
    /// The clips its effects (or its drawn source) show.
    shown: Vec<Shown>,
    pool: Mutex<Vec<Scratch>>,
    /// The last frame without footage.
    still: Mutex<Option<Still>>,
    /// The picture file the clip shows (a photo), in place of its picture as media hands it.
    photo: Option<Photo>,
    /// Where it places the picture (`Paint::placed`).
    placed: Option<Box<cinecut_model::plan::Placed>>,
    /// Footage it places from its own pixels: the crop in the source's pixels and the size it is
    /// decoded at (`Paint::placed_size`).
    own: Option<(PixelRect, (u32, u32))>,
}

/// A picture file a clip shows, prepared larger than the frame: the clip's picture is drawn from
/// it (into the rect media gives), and a first effect that moves the picture draws from it too.
struct Photo {
    /// Premultiplied RGBA, upright, with the clip's look.
    canvas: Arc<Canvas>,
    /// The clip's crop in its pixels: left, top, width, height.
    crop: [f64; 4],
    /// The clip's picture drawn from it, for the rect it was drawn into.
    drawn: Mutex<Option<(Rect, Arc<Vec<u8>>)>>,
}

impl Photo {
    /// Where its pixels land: its crop onto `inside`.
    fn to_out(&self, inside: Rect) -> Affine {
        let [x0, y0, cw, ch] = self.crop;
        let a = f64::from(inside.w) / cw.max(1e-9);
        let d = f64::from(inside.h) / ch.max(1e-9);
        Affine {
            a,
            b: 0.0,
            c: 0.0,
            d,
            e: f64::from(inside.x) - x0 * a,
            f: f64::from(inside.y) - y0 * d,
        }
    }

    fn still(&self, inside: Rect) -> paint::Still {
        paint::Still {
            canvas: Arc::clone(&self.canvas),
            to_out: self.to_out(inside),
        }
    }
}

/// A clip that a part of the paint shows.
struct Shown {
    /// The part that shows it: `None` the drawn source, `Some(i)` effect `i`.
    of: Option<usize>,
    /// Its input of that part, `LayerKind::Picture(slot)`; 0 when the part does not show it (a
    /// definition changed since), which still counts its footage.
    slot: usize,
    /// At the paint's frame n it shows its frame `min(start + n, last)`.
    start: i64,
    last: i64,
    /// Draws it, with transparency outside its picture.
    composer: Composer,
    /// Its footage among the shown pictures, when it has footage.
    footage: Option<usize>,
    /// Its id, for the texts it shows.
    clip: String,
}

impl Shown {
    /// Its error `e` at the paint's frame `n`.
    fn error(&self, n: i64, e: FrameError) -> FrameError {
        FrameError {
            frame: n,
            clip: e.clip.or_else(|| Some(self.clip.as_str().into())),
            ..e
        }
    }
}

impl std::fmt::Debug for Composer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composer")
            .field("size", &self.size)
            .field("alpha", &self.alpha)
            .field("source", &self.source.is_some())
            .field("effects", &self.effects.len())
            .field("shown", &self.shown.len())
            .finish()
    }
}

/// A frame without footage: its layers and its planes.
struct Still {
    layers: Vec<Vec<Layer>>,
    bytes: Vec<u8>,
}

/// A drawn source: its clock is `src_in + speed · k / fps` at clip frame `k`, or where its time
/// map (`pace`) places frame `k`.
struct Source {
    bound: Bound,
    stack: Stack,
    /// The clips it shows, by name (`Effect::inputs`).
    inputs: Vec<String>,
    src_in: Time,
    speed: cinecut_model::time::Speed,
    pace: Option<Box<cinecut_model::pace::Pace>>,
    /// The `Paint`'s look, for a drawn source with effects (footage gets it from FFmpeg).
    look: Option<cinecut_model::look::Look>,
}

/// An effect on the clip: its clock is `offset + k / fps` at clip frame `k`.
struct Step {
    bound: Bound,
    stack: Stack,
    /// The clips it shows, by name (`Effect::inputs`).
    inputs: Vec<String>,
    offset: Time,
}

/// Buffers of one frame, reused.
struct Scratch {
    a: Canvas,
    b: Canvas,
    touched: Touched,
}

/// Buffers kept for the next frames: as many as threads paint at once, at most this many.
const POOL: usize = 16;

impl Composer {
    /// `size`: the output, the project's frame (`paint.frame`, the units of drawings and the
    /// `w`, `h` of effects) or smaller for previews, the same composition. `alpha`: yuva420p out
    /// (overlays), or yuv420p over black (V1). The fonts, pictures and LUTs that `paint` names
    /// must be in `library` ([`Paint::files`]).
    pub fn new(
        paint: &Paint,
        library: Arc<Library>,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Composer, FxError> {
        let mut footage = 0;
        Composer::build(paint, library, size, alpha, false, &mut footage)
    }

    /// [`Composer::new`]; `shown`: the paint is a clip that an effect shows, whose crop and look
    /// always apply (by media for footage). `footage` counts the shown pictures numbered so far.
    fn build(
        paint: &Paint,
        library: Arc<Library>,
        size: (u32, u32),
        alpha: bool,
        shown: bool,
        footage: &mut usize,
    ) -> Result<Composer, FxError> {
        let frame = paint.frame;
        crate::paint::sizes(frame, size).map_err(fault)?;
        let fps = paint.fps;
        let stage = |frames: i64| Stage {
            width: frame.0,
            height: frame.1,
            fps,
            frames: frames.max(1),
        };
        let mut effects = Vec::new();
        // The inputs each part shows, by name: `LayerKind::Picture(1 + k)` is `inputs[k]`.
        let mut inputs: Vec<(Option<usize>, Vec<String>)> = Vec::new();
        for (i, u) in paint.fx.iter().enumerate() {
            let def = definition(&paint.effects, &u.effect)?;
            let effect = Effect::compile(&def.source, &files_of(def))?;
            inputs.push((Some(i), effect.inputs().to_vec()));
            let frames = u
                .part
                .map_or(paint.clip_frames, |p| fps.time_to_frames_round(p.total));
            let bound = effect.bind(&u.args, stage(frames))?;
            effects.push(Step {
                bound,
                stack: Stack::new(library.clone(), frame, size, Fit::Frame),
                inputs: effect.inputs().to_vec(),
                offset: u.part.map_or(Time::ZERO, |p| p.offset),
            });
        }
        let source = match &paint.drawing {
            None => None,
            Some(d) => {
                let frames = fps.time_to_frames_round(paint.src_len);
                let effect = match &d.source {
                    DrawingSource::Svg {
                        text,
                        file,
                        images,
                        fonts,
                    } => {
                        let names: Vec<&str> = d.args.keys().map(String::as_str).collect();
                        let none = BTreeMap::new();
                        let luts = BTreeMap::new();
                        let files = Files {
                            drawings: &none,
                            images,
                            fonts,
                            luts: &luts,
                        };
                        Effect::drawing(text, file.as_deref(), &names, &files)?
                    }
                    DrawingSource::Effect { name } => {
                        let def = definition(&paint.effects, name)?;
                        Effect::compile(&def.source, &files_of(def))?
                    }
                };
                inputs.push((None, effect.inputs().to_vec()));
                let bound = effect.bind(&d.args, stage(frames))?;
                // With effects, the source is cropped and fitted before them, like footage; so is
                // a shown clip's with a crop, and one's that the painter places.
                let fitted = !paint.fx.is_empty()
                    || ((shown || paint.placed.is_some()) && paint.crop != [0.0; 4]);
                let (fit, seen) = if !fitted {
                    (Fit::Frame, Fit::Frame)
                } else {
                    (crop_fit(paint, frame, size), crop_fit(paint, frame, frame))
                };
                let full = [0.0, 0.0, frame.0 as f32, frame.1 as f32];
                let (at, visible) = match seen {
                    Fit::Frame => (Transform::identity(), full),
                    Fit::Placed { transform, clip } => (
                        transform,
                        [
                            clip.x as f32,
                            clip.y as f32,
                            (clip.x + clip.w) as f32,
                            (clip.y + clip.h) as f32,
                        ],
                    ),
                };
                Some(Source {
                    bound,
                    stack: Stack::new(library.clone(), frame, size, fit).facts_at(at, visible),
                    inputs: effect.inputs().to_vec(),
                    src_in: paint.src_in,
                    speed: paint.speed,
                    pace: paint.pace.clone(),
                    // Without effects the render grades it, but for a shown clip.
                    look: if paint.fx.is_empty() && !shown {
                        None
                    } else {
                        paint.look.clone().filter(|l| !l.is_neutral())
                    },
                })
            }
        };
        let mut clips = Vec::new();
        for c in &paint.clips {
            let slot = (inputs.iter())
                .find(|(of, _)| *of == c.of)
                .and_then(|(_, names)| names.iter().position(|n| *n == c.name));
            let own = (!c.paint.inputs.is_empty()).then(|| {
                *footage += 1;
                *footage - 1
            });
            let composer = Composer::build(&c.paint, library.clone(), size, true, true, footage)?;
            clips.push(Shown {
                of: c.of,
                slot: slot.map_or(0, |k| k + 1),
                start: c.start,
                last: (c.paint.clip_frames - 1).max(0),
                composer,
                footage: own,
                clip: c.paint.clip.clone(),
            });
        }
        if source.is_none() && paint.inputs.is_empty() {
            return Err(FxError::new(
                Place::default(),
                format!(
                    "the clip {} has neither a picture nor a drawing",
                    paint.clip
                ),
            ));
        }
        Ok(Composer {
            size,
            alpha,
            fps,
            clip_frames: paint.clip_frames,
            looks: Looks::new(library.clone()),
            library,
            source,
            effects,
            shown: clips,
            pool: Mutex::new(Vec::new()),
            still: Mutex::new(None),
            photo: None,
            placed: paint.placed.clone(),
            own: if shown { None } else { paint.placed_size(size) },
        })
    }

    /// The clip shows a picture file: `canvas` is it prepared (upright, premultiplied RGBA, up
    /// to what the clip can show; `image::still_canvas`). Its picture is drawn from it, with its crop
    /// and look, into the rect media gives with each frame, and an effect that moves the
    /// picture first draws from it in one resampling: a slow zoom shows the photo's own detail
    /// and moves without steps.
    pub fn with_photo(mut self, paint: &Paint, canvas: Canvas) -> Result<Composer, FxError> {
        let mut canvas = canvas;
        if let Some(look) = paint.look.as_ref().filter(|l| !l.is_neutral()) {
            self.looks.look(look)?.apply(&mut canvas.px);
        }
        let source = paint
            .inputs
            .first()
            .map_or((canvas.w, canvas.h), |i| i.size);
        let (kx, ky) = (
            f64::from(canvas.w) / f64::from(source.0.max(1)),
            f64::from(canvas.h) / f64::from(source.1.max(1)),
        );
        let crop = match paint.picture_rect(self.size) {
            Some(r) => {
                let (cx, cy, cw, ch) = r.crop;
                [
                    f64::from(cx) * kx,
                    f64::from(cy) * ky,
                    f64::from(cw) * kx,
                    f64::from(ch) * ky,
                ]
            }
            None => [0.0, 0.0, f64::from(canvas.w), f64::from(canvas.h)],
        };
        self.photo = Some(Photo {
            canvas: Arc::new(canvas),
            crop,
            drawn: Mutex::new(None),
        });
        Ok(self)
    }

    /// How many pictures of footage it needs besides its own: one per shown clip of footage, at
    /// any depth (`Paint::shown_footage`).
    pub fn shown_pictures(&self) -> usize {
        (self.shown.iter())
            .map(|s| usize::from(s.footage.is_some()) + s.composer.shown_pictures())
            .sum()
    }

    /// True when frames need the clip's own picture (footage).
    pub fn needs_picture(&self) -> bool {
        self.source.is_none()
    }

    /// Bytes of one output frame.
    pub fn frame_len(&self) -> usize {
        yuv::frame_len(self.size.0, self.size.1, self.alpha)
    }

    /// Clip frame `n` into `out` (yuv420p, or yuva420p with alpha; [`Composer::frame_len`]
    /// bytes). `picture`: the clip's own picture at the output size, for footage.
    pub fn paint(&self, n: i64, picture: Option<Picture>, out: &mut [u8]) -> Result<(), FxError> {
        self.paint_with(n, picture, &[], out)
    }

    /// [`Composer::paint`] of a paint that shows clips: `shown` are the pictures of their footage
    /// at the frames they show, in the order of `Paint::shown_footage`
    /// ([`Composer::shown_pictures`] of them).
    pub fn paint_with(
        &self,
        n: i64,
        picture: Option<Picture>,
        shown: &[Picture],
        out: &mut [u8],
    ) -> Result<(), FxError> {
        if shown.len() != self.shown_pictures() {
            return Err(fault(format!(
                "the clips this one shows need {} pictures, not {}",
                self.shown_pictures(),
                shown.len()
            )));
        }
        if let (Some(placed), Some(own)) = (&self.placed, self.own) {
            let p = picture.ok_or_else(|| fault("footage to place, and none was given"))?;
            return self.place_footage(n, placed, own, p, out);
        }
        if let Some(p) = shown.iter().find(|p| (p.planes.w, p.planes.h) != self.size) {
            return Err(fault(format!(
                "a shown clip's picture is {}x{}, the frame {}x{}",
                p.planes.w, p.planes.h, self.size.0, self.size.1
            )));
        }
        if out.len() != self.frame_len() {
            return Err(fault(format!(
                "a frame of {}x{} needs {} bytes, not {}",
                self.size.0,
                self.size.1,
                self.frame_len(),
                out.len()
            )));
        }
        let footage = match (&self.source, picture) {
            (None, Some(p)) if (p.planes.w, p.planes.h) != self.size => {
                return Err(fault(format!(
                    "the clip's picture is {}x{}, the frame {}x{}",
                    p.planes.w, p.planes.h, self.size.0, self.size.1
                )));
            }
            (None, Some(p)) => Some(p),
            (None, None) => {
                return Err(fault(
                    "this clip's effects need its picture, and none was given",
                ));
            }
            (Some(_), _) => None,
        };
        // The layers of every part of the frame, computed first: frames without footage whose
        // layers did not change are copied (never with shown clips, whose pictures move).
        let all = self.layers(n).map_err(|e| e.error)?;
        // Nor one with keys on its place: the same layers lie elsewhere on the next frame.
        let moves = (self.placed.as_ref())
            .is_some_and(|p| !(p.scale_keys.is_empty() && p.pos_keys.is_empty()));
        let still_kind = footage.is_none() && self.shown.is_empty() && !moves;
        if still_kind
            && let Ok(still) = self.still.lock()
            && let Some(still) = still.as_ref()
            && still.layers == all
        {
            out.copy_from_slice(&still.bytes);
            return Ok(());
        }
        let mut s = self.scratch();
        let base = footage.map_or(Base::Drawn, Base::Footage);
        let result = self.compose(n, &all, base, shown, &mut s, out);
        if let Ok(mut pool) = self.pool.lock()
            && pool.len() < POOL
        {
            pool.push(s);
        }
        result?;
        if still_kind && let Ok(mut still) = self.still.lock() {
            *still = Some(Still {
                layers: all,
                bytes: out.to_vec(),
            });
        }
        Ok(())
    }

    /// The layers of the drawn source (if any) and of each effect at clip frame `n`.
    fn layers(&self, n: i64) -> Result<Vec<Vec<Layer>>, FrameError> {
        let k = self.fps.frames_to_time(n);
        let failed = |part| {
            move |error| FrameError {
                frame: n,
                part,
                error,
                clip: None,
            }
        };
        let mut all: Vec<Vec<Layer>> = Vec::with_capacity(self.effects.len() + 1);
        if let Some(s) = &self.source {
            let clock = match &s.pace {
                Some(p) => p.frame_src(n),
                None => s.src_in.saturating_add(s.speed.src(k)),
            };
            all.push(s.bound.frame(clock, &*self.library).map_err(failed(None))?);
        }
        for (i, step) in self.effects.iter().enumerate() {
            all.push(
                step.bound
                    .frame(step.offset.saturating_add(k), &*self.library)
                    .map_err(failed(Some(i)))?,
            );
        }
        Ok(all)
    }

    /// [`Composer::layers`], then those of the clips it shows at the frames they show, depth
    /// first: what decides a frame apart from footage.
    fn layers_deep(&self, n: i64) -> Result<Vec<Vec<Layer>>, FrameError> {
        let mut all = self.layers(n)?;
        for c in &self.shown {
            let m = c.start.saturating_add(n).min(c.last).max(0);
            let theirs = (c.composer.layers_deep(m)).map_err(|e| c.error(n, e))?;
            all.extend(theirs);
        }
        Ok(all)
    }

    /// The frames lint looks at in this clip ([`sample_frames`]).
    pub fn samples(&self) -> Vec<i64> {
        sample_frames(self.clip_frames, self.fps)
    }

    /// The texts of clip frame `n` and what each part shows, read from the parsed drawings
    /// without drawing. Boxes and sizes are in the pixels of the paint's frame (`paint.frame`),
    /// whatever this composer's size; the overlay's own scale and position come after.
    pub fn facts(&self, n: i64) -> Result<Facts, FrameError> {
        let all = self.layers(n)?;
        let failed = |part| {
            move |error| FrameError {
                frame: n,
                part,
                error,
                clip: None,
            }
        };
        // The texts of the clips it shows, at the frames they show.
        let mut theirs: Vec<Vec<TextBox>> = Vec::with_capacity(self.shown.len());
        for c in &self.shown {
            let m = c.start.saturating_add(n).min(c.last).max(0);
            let f = c.composer.facts(m).map_err(|e| c.error(n, e))?;
            let mut texts = f.texts;
            for t in &mut texts {
                t.clip.get_or_insert_with(|| c.clip.clone());
            }
            theirs.push(texts);
        }
        // Those a part shows, by its inputs: their names and texts.
        let inputs = |of: Option<usize>, names: &[String]| -> Vec<(String, Vec<TextBox>)> {
            (names.iter().enumerate())
                .map(|(k, name)| {
                    let texts = (self.shown.iter().zip(&theirs))
                        .find(|(c, _)| c.of == of && c.slot == k + 1)
                        .map_or_else(Vec::new, |(_, t)| t.clone());
                    (name.clone(), texts)
                })
                .collect()
        };
        let mut layers = all.iter();
        let mut texts = Vec::new();
        let source = match &self.source {
            Some(s) => {
                let first = layers.next().map_or(&[][..], Vec::as_slice);
                let shown = inputs(None, &s.inputs);
                let (part, t) = (s.stack.facts(first, None, None, &shown)).map_err(failed(None))?;
                texts.extend(t);
                Some(part)
            }
            None => None,
        };
        // Whether the picture of the next effect shows anything.
        let mut visible = source.as_ref().is_none_or(|p| p.shows != Shows::Nothing);
        let mut effects = Vec::with_capacity(self.effects.len());
        for (i, (step, layers)) in self.effects.iter().zip(layers).enumerate() {
            let shown = inputs(Some(i), &step.inputs);
            let (part, t) = (step.stack.facts(layers, Some(visible), Some(i), &shown))
                .map_err(failed(Some(i)))?;
            texts.extend(t);
            visible = part.shows != Shows::Nothing;
            effects.push(part);
        }
        Ok(Facts {
            texts,
            source,
            effects,
        })
    }

    /// The frames of `frames` whose layers differ from the frame before (the first always),
    /// those of the clips it shows included: only they can change the picture. A clip with
    /// fewer than eight of them in every second cannot flash. Costs the evaluation of the
    /// layers, nothing is drawn.
    pub fn changes(&self, frames: std::ops::Range<i64>) -> Result<Vec<i64>, FrameError> {
        let mut out = Vec::new();
        let mut before: Option<Vec<Vec<Layer>>> = None;
        for n in frames {
            let all = self.layers_deep(n)?;
            if before.as_ref() != Some(&all) {
                out.push(n);
            }
            before = Some(all);
        }
        Ok(out)
    }

    /// The brightness of clip frames `frames` for `perception::video::flashes`: each drawn at
    /// this composer's size, over a neutral grey picture for footage (nothing is decoded), and
    /// laid over black on V1 or over the same grey for an overlay. A frame whose layers are those
    /// of the frame before is not drawn again.
    pub fn luminance(&self, frames: std::ops::Range<i64>) -> Result<Vec<Grid>, FrameError> {
        let table = facts::linear_table();
        let background = if self.alpha { [GREY; 3] } else { [0; 3] };
        let base = if self.source.is_some() {
            Base::Drawn
        } else {
            Base::Grey
        };
        let mut out: Vec<Grid> = Vec::new();
        let mut before: Option<Vec<Vec<Layer>>> = None;
        let mut s = self.scratch();
        // Its own parts come first in `layers_deep`.
        let own = self.effects.len() + usize::from(self.source.is_some());
        for n in frames {
            let all = self.layers_deep(n)?;
            if let (Some(b), Some(last)) = (&before, out.last())
                && *b == all
            {
                out.push(*last);
                continue;
            }
            let mine = &all[..own.min(all.len())];
            (self.canvas(n, mine, base, &[], true, &mut s, false)).map_err(|(part, error)| {
                FrameError {
                    frame: n,
                    part,
                    error,
                    clip: None,
                }
            })?;
            out.push(facts::grid(&s.a.px, self.size, background, &table));
            before = Some(all);
        }
        if let Ok(mut pool) = self.pool.lock()
            && pool.len() < POOL
        {
            pool.push(s);
        }
        Ok(out)
    }

    fn scratch(&self) -> Scratch {
        let (w, h) = self.size;
        self.pool
            .lock()
            .ok()
            .and_then(|mut p| p.pop())
            .unwrap_or_else(|| Scratch {
                a: Canvas::new(w, h),
                b: Canvas::new(w, h),
                touched: Touched::new(w, h),
            })
    }

    fn compose(
        &self,
        n: i64,
        all: &[Vec<Layer>],
        base: Base,
        shown: &[Picture],
        s: &mut Scratch,
        out: &mut [u8],
    ) -> Result<(), FxError> {
        self.canvas(n, all, base, shown, false, s, true)
            .map_err(|(_, e)| e)?;
        // A photo's picture is drawn here, and a placed one has moved: no sample comes from the
        // planes, where it was.
        let keep = match &base {
            Base::Footage(p) if self.photo.is_none() && self.placed.is_none() => {
                Some((&p.planes, &s.touched))
            }
            _ => None,
        };
        let done = if self.alpha {
            yuv::to_yuva(&s.a, keep, out)
        } else {
            yuv::to_yuv(&s.a, keep, out)
        };
        done.map_err(fault)
    }
}

/// What the first effect's picture is made from.
#[derive(Clone, Copy)]
enum Base<'a> {
    /// The drawn source.
    Drawn,
    Footage(Picture<'a>),
    /// A neutral grey frame in place of footage (lint).
    Grey,
}

/// The encoded value of the neutral grey of lint's pictures.
const GREY: u8 = 128;

impl Composer {
    /// The frame `n` in RGBA into `s.a`, with the shown clips' footage `shown`, or with `grey` a
    /// neutral grey for all footage (lint). `touch`: mark what the effects change of footage. An
    /// error names the part that failed (`None`: the drawn source or the footage). Returns the
    /// rect the picture covers whole.
    #[allow(
        clippy::too_many_arguments,
        reason = "a frame and what it is drawn over"
    )]
    fn canvas(
        &self,
        n: i64,
        all: &[Vec<Layer>],
        base: Base,
        shown: &[Picture],
        grey: bool,
        s: &mut Scratch,
        touch: bool,
    ) -> Result<Rect, (Option<usize>, FxError)> {
        s.touched.clear();
        let mut layers = all.iter();
        // Where the picture of the next effect lies whole (see `Stack::compose`).
        let mut rect = Rect::full(self.size.0, self.size.1);
        // Where the clip's own picture lies, before its effects.
        let mut part = rect;
        match (&self.source, base) {
            (Some(src), _) => {
                part = src.stack.own_rect();
                let first = layers.next().map_or(&[][..], Vec::as_slice);
                let drawn = self
                    .inputs_of(None, n, shown, grey)
                    .map_err(|e| (None, e))?;
                let inputs = canvases(&drawn);
                rect = (src.stack)
                    .compose(first, None, &inputs, &mut s.a, None, &self.looks, None)
                    .map_err(|e| (None, e))?;
                self.give_back(drawn);
                if let Some(look) = &src.look {
                    self.looks
                        .look(look)
                        .map_err(|e| (None, e))?
                        .apply(&mut s.a.px);
                }
            }
            (None, Base::Footage(p)) => {
                match &self.photo {
                    Some(photo) => self.photo_picture(photo, p.inside, &mut s.a),
                    None => {
                        yuv::to_rgba(&p.planes, p.inside, &mut s.a)
                            .map_err(|e| (None, fault(e)))?;
                    }
                }
                rect = p.inside;
                part = p.inside;
            }
            (None, Base::Grey) => {
                let (w, h) = self.size;
                s.a.w = w;
                s.a.h = h;
                s.a.px.clear();
                s.a.px.resize(w as usize * h as usize * 4, 255);
                for p in s.a.px.as_chunks_mut::<4>().0 {
                    *p = [GREY, GREY, GREY, 255];
                }
            }
            (None, Base::Drawn) => {}
        }
        // The first effect moves the photo itself.
        let photo = match (&self.photo, base) {
            (Some(photo), Base::Footage(p)) => Some(photo.still(p.inside)),
            _ => None,
        };
        for (i, (step, layers)) in self.effects.iter().zip(layers).enumerate() {
            let touched = if touch { Some(&mut s.touched) } else { None };
            let drawn = (self.inputs_of(Some(i), n, shown, grey)).map_err(|e| (Some(i), e))?;
            let inputs = canvases(&drawn);
            rect = (step.stack)
                .compose(
                    layers,
                    Some((&s.a, rect)),
                    &inputs,
                    &mut s.b,
                    touched,
                    &self.looks,
                    photo.as_ref().filter(|_| i == 0),
                )
                .map_err(|e| (Some(i), e))?;
            self.give_back(drawn);
            std::mem::swap(&mut s.a, &mut s.b);
        }
        if let Some(placed) = &self.placed {
            self.place(n, placed, base, part, s);
            rect = Rect::full(self.size.0, self.size.1);
        }
        Ok(rect)
    }

    /// Clip frame `n` of footage without effects placed from its own pixels (`p`: its crop at the
    /// size `own` says) as `placed` says, not rounded to pixels, plane by plane.
    fn place_footage(
        &self,
        n: i64,
        placed: &cinecut_model::plan::Placed,
        ((_, _, cw, ch), own): (PixelRect, (u32, u32)),
        p: Picture,
        out: &mut [u8],
    ) -> Result<(), FxError> {
        if (p.planes.w, p.planes.h) != own {
            return Err(fault(format!(
                "the footage to place is {}x{}, not {}x{}",
                p.planes.w, p.planes.h, own.0, own.1
            )));
        }
        let (fw, fh) = (f64::from(self.size.0), f64::from(self.size.1));
        let (k, [x, y]) = placed.at(self.fps.frames_to_time(n));
        let (cw, ch) = (f64::from(cw.max(1)), f64::from(ch.max(1)));
        let base = cinecut_model::project::Transform {
            fill: placed.fill,
            ..Default::default()
        }
        .base((cw, ch), self.size);
        // The picture's size and top left in the frame, as `Transform::rect` puts it unrounded.
        let (pw, ph) = (cw * base * k, ch * base * k);
        let map = crate::place::Map {
            x: x * fw - pw / 2.0,
            y: y * fh - ph / 2.0,
            kx: pw / f64::from(own.0),
            ky: ph / f64::from(own.1),
        };
        crate::place::place(&p.planes, out, self.size, self.alpha, map).map_err(fault)
    }

    /// The frame in `s.a` placed as `placed` says at frame `n`, not rounded to pixels: a photo
    /// without effects drawn from the file itself in one resampling, else the frame moved.
    fn place(
        &self,
        n: i64,
        placed: &cinecut_model::plan::Placed,
        base: Base,
        part: Rect,
        s: &mut Scratch,
    ) {
        let (w, h) = self.size;
        let (fw, fh) = (f64::from(w), f64::from(h));
        let (mut k, [x, y]) = placed.at(self.fps.frames_to_time(n));
        // Covering the frame: larger by as much as covering is than fitting, for the picture
        // fitted in the frame (the photo's crop, or where media put the footage).
        if placed.fill {
            let part = match &self.photo {
                // Without effects the photo itself is placed, not its picture in the frame.
                Some(photo) if self.effects.is_empty() => (photo.crop[2], photo.crop[3]),
                _ => (f64::from(part.w), f64::from(part.h)),
            };
            if part.0 > 0.0 && part.1 > 0.0 {
                let fill = cinecut_model::project::Transform {
                    fill: true,
                    ..Default::default()
                };
                k *= fill.base(part, self.size)
                    / cinecut_model::project::Transform::default().base(part, self.size);
            }
        }
        // The frame made `k` times larger about its middle, which goes to (x, y).
        let map = Affine {
            a: k,
            b: 0.0,
            c: 0.0,
            d: k,
            e: x * fw - k * fw / 2.0,
            f: y * fh - k * fh / 2.0,
        };
        let mut t = treat::Scratch::default();
        s.b.w = w;
        s.b.h = h;
        match (&self.photo, base) {
            (Some(photo), Base::Footage(_)) if self.effects.is_empty() => {
                // What it shows of the photo, fitted into the frame exactly and centred.
                let [x0, y0, cw, ch] = photo.crop;
                let f = (fw / cw.max(1e-9)).min(fh / ch.max(1e-9));
                let (pw, ph) = (cw * f, ch * f);
                let (left, top) = ((fw - pw) / 2.0, (fh - ph) / 2.0);
                let to_out = Affine {
                    a: f,
                    b: 0.0,
                    c: 0.0,
                    d: f,
                    e: left - x0 * f,
                    f: top - y0 * f,
                };
                let c = &photo.canvas;
                let m = to_out.then(&map);
                treat::resample_from(&c.px, (c.w, c.h), &mut s.b.px, (w, h), &m, &mut t, true);
                let quad = treat::Quad::of_box([left, top, left + pw, top + ph]).mapped(&map);
                treat::mask_quad(&mut s.b.px, (w, h), &quad, 0.0, false);
            }
            _ => {
                repeat_hidden_edges(&mut s.a.px, self.size, part, &map);
                treat::resample_from(&s.a.px, (w, h), &mut s.b.px, (w, h), &map, &mut t, false);
            }
        }
        std::mem::swap(&mut s.a, &mut s.b);
    }

    /// The clip's picture drawn from its photo into `inside` of `out`, as an effect that does not
    /// move it would draw it (`paint::Still` without moves); kept for the next frames.
    fn photo_picture(&self, photo: &Photo, inside: Rect, out: &mut Canvas) {
        let (w, h) = self.size;
        out.w = w;
        out.h = h;
        if let Ok(drawn) = photo.drawn.lock()
            && let Some((r, px)) = drawn.as_ref()
            && *r == inside
        {
            out.px.clear();
            out.px.extend_from_slice(px);
            return;
        }
        let mut s = treat::Scratch::default();
        let c = &photo.canvas;
        let to_out = photo.to_out(inside);
        treat::resample_from(
            &c.px,
            (c.w, c.h),
            &mut out.px,
            (w, h),
            &to_out,
            &mut s,
            true,
        );
        // Edges where media's would be: nothing of it outside `inside`, nor of what the crop cut.
        treat::mask_quad(&mut out.px, (w, h), &treat::Quad::of(inside), 0.0, false);
        if let Ok(mut drawn) = photo.drawn.lock() {
            *drawn = Some((inside, Arc::new(out.px.clone())));
        }
    }

    /// The pictures of the clips that part `of` shows at frame `n`, by input: each drawn by its
    /// composer into a scratch of its own (given back by [`Composer::give_back`]).
    fn inputs_of(
        &self,
        of: Option<usize>,
        n: i64,
        shown: &[Picture],
        grey: bool,
    ) -> Result<Vec<Drawn<'_>>, FxError> {
        let mut out: Vec<Drawn> = Vec::new();
        // Each clip's footage is followed by that of the clips it shows.
        let mut at = 0;
        for c in &self.shown {
            let first = at + usize::from(c.footage.is_some());
            let end = first + c.composer.shown_pictures();
            if c.of == of && c.slot > 0 {
                let m = c.start.saturating_add(n).min(c.last).max(0);
                // Its errors name it: their place is in its drawing or effects.
                let named = |e: FxError| FxError {
                    message: format!("in clip '{}' it shows: {}", c.clip, e.message),
                    ..e
                };
                let all = c.composer.layers(m).map_err(|e| named(e.error))?;
                let base = match (grey, c.footage.and(shown.get(at))) {
                    _ if c.composer.source.is_some() => Base::Drawn,
                    (true, _) => Base::Grey,
                    (false, Some(p)) => Base::Footage(*p),
                    (false, None) => {
                        return Err(fault("a shown clip's picture is missing"));
                    }
                };
                let inner = shown.get(first..end).unwrap_or(&[]);
                let mut s = c.composer.scratch();
                let rect = (c.composer)
                    .canvas(m, &all, base, inner, grey, &mut s, false)
                    .map_err(|(_, e)| named(e))?;
                out.push(Drawn {
                    slot: c.slot,
                    scratch: s,
                    rect,
                    owner: &c.composer,
                });
            }
            at = end;
        }
        Ok(out)
    }

    /// Scratches of shown clips back to their composers.
    fn give_back(&self, drawn: Vec<Drawn>) {
        for d in drawn {
            if let Ok(mut pool) = d.owner.pool.lock()
                && pool.len() < POOL
            {
                pool.push(d.scratch);
            }
        }
    }
}

/// A shown clip drawn for a frame.
struct Drawn<'c> {
    slot: usize,
    scratch: Scratch,
    rect: Rect,
    owner: &'c Composer,
}

/// The inputs of a part from the clips drawn for it: `inputs[slot - 1]`.
fn canvases<'a>(drawn: &'a [Drawn]) -> Vec<Option<(&'a Canvas, Rect)>> {
    let n = drawn.iter().map(|d| d.slot).max().unwrap_or(0);
    let mut out = vec![None; n];
    for d in drawn {
        out[d.slot - 1] = Some((&d.scratch.a, d.rect));
    }
    out
}

fn definition<'a>(
    effects: &'a BTreeMap<String, EffectDef>,
    name: &str,
) -> Result<&'a EffectDef, FxError> {
    effects.get(name).ok_or_else(|| {
        FxError::new(
            Place::default(),
            format!("the effect {name} is not defined in this project"),
        )
    })
}

fn files_of(def: &EffectDef) -> Files<'_> {
    Files {
        drawings: &def.drawings,
        images: &def.images,
        fonts: &def.fonts,
        luts: &def.luts,
    }
}

/// Where a drawn source lands before its effects: drawn at the output size, the crop cut and
/// scaled into the fitted rectangle, transparent around (`Paint::picture_rect`). Drawn by a
/// transform rather than scaled afterwards, so edges stay sharp.
fn crop_fit(paint: &Paint, frame: (u32, u32), size: (u32, u32)) -> Fit {
    let Some(r) = paint.picture_rect(size) else {
        return Fit::Frame;
    };
    let (cx, cy, cw, ch) = r.crop;
    if (cw, ch, cx, cy) == (size.0, size.1, 0, 0) && (r.x, r.y, r.w, r.h) == (0, 0, size.0, size.1)
    {
        return Fit::Frame;
    }
    // Frame units -> output pixels -> the crop's pixels moved and scaled into the rectangle.
    let base = Transform::from_scale(
        size.0 as f32 / frame.0 as f32,
        size.1 as f32 / frame.1 as f32,
    );
    let (sx, sy) = (r.w as f32 / cw.max(1) as f32, r.h as f32 / ch.max(1) as f32);
    let place = Transform::from_row(
        sx,
        0.0,
        0.0,
        sy,
        r.x as f32 - cx as f32 * sx,
        r.y as f32 - cy as f32 * sy,
    );
    let clip = clip_rect(r.x, r.y, r.w, r.h, size);
    Fit::Placed {
        transform: place.pre_concat(base),
        clip,
    }
}

/// Where `map` puts an edge of the picture (`part` of the frame `px`) on the frame's edge or past
/// it, the picture's outermost pixels are repeated beyond it: the black beside the picture is not
/// in the frame then, and resampling must not mix it into the frame's outermost pixels.
fn repeat_hidden_edges(px: &mut [u8], (w, h): (u32, u32), part: Rect, map: &Affine) {
    let (fw, fh) = (w as usize, h as usize);
    let (x0, y0) = (part.x as usize, part.y as usize);
    let (x1, y1) = (x0 + part.w as usize, y0 + part.h as usize);
    if part.w == 0 || part.h == 0 || x1 > fw || y1 > fh || px.len() < fw * fh * 4 {
        return;
    }
    // A hair of tolerance: an edge meant to lie on the frame's is computed in floating point.
    const HAIR: f64 = 1e-6;
    // As far as the kernel reaches, wider where the picture shrinks.
    let reach = (2.0 / map.a.clamp(0.01, 1.0)).ceil() as usize + 1;
    let left = (map.e + map.a * x0 as f64 <= HAIR).then(|| x0.saturating_sub(reach)..x0);
    let right = (map.e + map.a * x1 as f64 >= fw as f64 - HAIR).then(|| x1..fw.min(x1 + reach));
    for row in px.chunks_exact_mut(fw * 4).take(y1).skip(y0) {
        for (range, from) in [(&left, x0), (&right, x1 - 1)] {
            let edge: [u8; 4] = [0, 1, 2, 3].map(|c| row[from * 4 + c]);
            for x in range.clone().into_iter().flatten() {
                row[x * 4..x * 4 + 4].copy_from_slice(&edge);
            }
        }
    }
    let top = (map.f + map.d * y0 as f64 <= HAIR).then(|| y0.saturating_sub(reach)..y0);
    let bottom = (map.f + map.d * y1 as f64 >= fh as f64 - HAIR).then(|| y1..fh.min(y1 + reach));
    for (range, from) in [(top, y0), (bottom, y1 - 1)] {
        for y in range.into_iter().flatten() {
            px.copy_within(from * fw * 4..(from + 1) * fw * 4, y * fw * 4);
        }
    }
}

/// The part of a rectangle inside the output.
fn clip_rect(x: i64, y: i64, w: u32, h: u32, size: (u32, u32)) -> Rect {
    let x0 = x.clamp(0, i64::from(size.0));
    let y0 = y.clamp(0, i64::from(size.1));
    let x1 = (x + i64::from(w)).clamp(0, i64::from(size.0));
    let y1 = (y + i64::from(h)).clamp(0, i64::from(size.1));
    Rect {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_model::effect::Drawing;
    use cinecut_model::time::Speed;

    fn drawn(svg: &str) -> Paint {
        Paint {
            clip: "c1".into(),
            fps: Rate { num: 25, den: 1 },
            frame: (16, 8),
            drawing: Some(Drawing {
                source: DrawingSource::Svg {
                    text: svg.into(),
                    file: None,
                    images: BTreeMap::new(),
                    fonts: BTreeMap::new(),
                },
                args: BTreeMap::new(),
                follows: None,
            }),
            fx: Vec::new(),
            effects: BTreeMap::new(),
            src_in: Time::ZERO,
            speed: Speed::ONE,
            pace: None,
            src_len: Rate { num: 25, den: 1 }.frames_to_time(10),
            clip_frames: 10,
            inputs: Vec::new(),
            look: None,
            crop: [0.0; 4],
            clips: Vec::new(),
            placed: None,
        }
    }

    /// A frame whose layers are those of the frame before is copied, not drawn.
    #[test]
    fn unchanging_frames_are_drawn_once() {
        let p = drawn(r##"<svg><rect width="8" height="8" fill="#fff"/></svg>"##);
        let c = Composer::new(&p, Arc::new(Library::new()), (16, 8), true).unwrap();
        let mut first = vec![0; c.frame_len()];
        c.paint(0, None, &mut first).unwrap();
        // Mark the kept frame: a later frame with the same layers shows the mark.
        let mark = {
            let mut still = c.still.lock().unwrap();
            let s = still.as_mut().unwrap();
            assert_eq!(s.bytes, first);
            s.bytes[0] ^= 0xff;
            s.bytes.clone()
        };
        let mut again = vec![0; c.frame_len()];
        c.paint(7, None, &mut again).unwrap();
        assert_eq!(again, mark);
        // A changing drawing is drawn every frame.
        let p = drawn(r##"<svg><rect width="{8 * p}" height="8" fill="#fff"/></svg>"##);
        let c = Composer::new(&p, Arc::new(Library::new()), (16, 8), true).unwrap();
        let (mut a, mut b) = (vec![0; c.frame_len()], vec![0; c.frame_len()]);
        c.paint(2, None, &mut a).unwrap();
        c.paint(8, None, &mut b).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn rectangles_are_clipped_to_the_frame() {
        let r = clip_rect(-4, 2, 10, 100, (8, 8));
        assert_eq!((r.x, r.y, r.w, r.h), (0, 2, 6, 6));
        let r = clip_rect(20, 0, 4, 4, (8, 8));
        assert_eq!(r.w, 0);
    }
}
