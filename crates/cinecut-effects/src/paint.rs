//! Frames of an effect: its layers at a time, drawn and laid over each other.

use crate::draw::{self, Fault, Job};
use crate::facts::{Part, Shows, TextBox, TreeFacts};
use crate::library::Library;
use crate::limits;
use crate::look::Baked;
use crate::treat::{self, Affine, Quad, Shape};
use crate::yuv::{Rect, Touched};
use cinecut_lang::fx::{Blend, Bound, Drawn, FxError, Layer, LayerKind, LayerOp, Mask, Place};
use cinecut_model::look::{Grade, Look, Lut};
use cinecut_model::time::Time;
use resvg::tiny_skia::Transform;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

/// Pixels: premultiplied RGBA, 8 bits, encoded BT.709, rows without padding.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Canvas {
    /// A transparent canvas.
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; w as usize * h as usize * 4],
        }
    }
}

/// Draws one drawing over nothing, at the size of `out` (`out.w` x `out.h`; smaller than the
/// frame for previews, the same composition). `frame`: the project's frame, the drawing's
/// units.
pub fn draw(
    drawn: &Drawn,
    library: &Library,
    frame: (u32, u32),
    out: &mut Canvas,
) -> Result<(), FxError> {
    let start = || drawn.locate(0);
    sizes(frame, (out.w, out.h)).map_err(|m| FxError::new(start(), m))?;
    let job = Job {
        svg: &drawn.svg,
        library,
        frame,
    };
    let buf = std::mem::take(&mut out.px);
    out.px = draw::render(job, (out.w, out.h), None, buf)
        .map_err(|f| error(f, drawn, &Place::default()))?;
    Ok(())
}

/// Everything that would make [`draw`] fail, without drawing.
pub fn check_drawing(drawn: &Drawn, library: &Library, frame: (u32, u32)) -> Result<(), FxError> {
    let start = drawn.locate(0);
    sizes(frame, frame).map_err(|m| FxError::new(start.clone(), m))?;
    let job = Job {
        svg: &drawn.svg,
        library,
        frame,
    };
    draw::check(job).map_err(|f| error(f, drawn, &Place::default()))
}

/// Everything that would make painting the effect fail at `at`, without drawing (for checks at
/// eval): its drawings, and the LUTs it names, which must be in `library`. A layer that shows the
/// clip's picture or a clip it is given is fine here; a [`Painter`] has none (see `Composer`).
pub fn check(bound: &Bound, library: &Library, at: Time) -> Result<(), FxError> {
    let stage = bound.stage();
    let frame = (stage.width, stage.height);
    sizes(frame, frame).map_err(|m| FxError::new(Place::default(), m))?;
    for layer in bound.frame(at, library)? {
        let check_drawing = |drawn: &Drawn| {
            let job = Job {
                svg: &drawn.svg,
                library,
                frame,
            };
            draw::check(job).map_err(|f| error(f, drawn, &layer.place))
        };
        for op in &layer.ops {
            match op {
                LayerOp::Lut(lut) if library.cube(&lut.fingerprint).is_none() => {
                    return Err(lut_missing(lut, &layer.place));
                }
                LayerOp::Mask(Mask::Drawing { drawn, .. }) => check_drawing(drawn)?,
                _ => {}
            }
        }
        if let LayerKind::Drawing(drawn) = &layer.kind {
            check_drawing(drawn)?;
        }
    }
    Ok(())
}

fn lut_missing(lut: &Lut, place: &Place) -> FxError {
    FxError::new(place.clone(), format!("the LUT {} is not loaded", lut.path))
}

/// An error that is about no place in a template.
pub(crate) fn fault(message: impl Into<String>) -> FxError {
    FxError::new(Place::default(), message)
}

pub(crate) fn sizes(frame: (u32, u32), out: (u32, u32)) -> Result<(), String> {
    let ok = |(w, h): (u32, u32)| {
        (1..=limits::CANVAS_SIDE).contains(&w) && (1..=limits::CANVAS_SIDE).contains(&h)
    };
    if !ok(frame) {
        return Err(format!(
            "a frame of {}x{} pixels cannot be drawn; drawings take 1 to {} pixels a side",
            frame.0,
            frame.1,
            limits::CANVAS_SIDE
        ));
    }
    if !ok(out) {
        return Err(format!(
            "a picture of {}x{} pixels cannot be drawn; 1 to {} pixels a side",
            out.0,
            out.1,
            limits::CANVAS_SIDE
        ));
    }
    Ok(())
}

/// A fault of a drawing as an error at its place in the template. A fault that names no
/// element of it says so, at `whole`: the layer that draws it, or no place for a drawn source.
fn error(f: Fault, drawn: &Drawn, whole: &Place) -> FxError {
    match f.byte {
        Some(b) => FxError::new(drawn.locate(b), f.message),
        None => FxError::new(whole.clone(), format!("the whole drawing: {}", f.message)),
    }
}

/// How the drawings of a [`Stack`] land on its canvas.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Fit {
    /// The frame scaled to the output.
    Frame,
    /// Drawn by `transform` from the frame's units to output pixels, and nothing outside
    /// `clip`: a drawn source cropped and fitted before its effects.
    Placed { transform: Transform, clip: Rect },
}

/// Lays the layers of one effect over each other at one output size. Shared by threads.
pub(crate) struct Stack {
    library: Arc<Library>,
    frame: (u32, u32),
    size: (u32, u32),
    fit: Fit,
    cache: Mutex<Cache>,
    spare: Mutex<Vec<Vec<u8>>>,
    /// Buffers of the operations on pixels (`treat`), one set per frame being drawn.
    scratch: Mutex<Vec<treat::Scratch>>,
    /// For facts: from the frame's units to the frame's pixels, and where they can be seen.
    facts_at: (Transform, [f32; 4]),
    /// Facts of the latest drawings, by their SVG text and where they were put (the bits of the
    /// transform to the frame's pixels).
    facts: Mutex<VecDeque<KeptFacts>>,
}

/// Facts of a drawing, with its SVG text and the bits of the transform it was read at.
type KeptFacts = (Arc<str>, [u32; 6], Arc<TreeFacts>);

/// Facts of drawings kept per stack.
const FACTS: usize = 16;

/// Buffers kept for drawings that are not cached.
const SPARE: usize = 2;
/// Texts remembered without pixels, to see which come again.
const SEEN: usize = 16;
/// Memory for cached pictures.
const CACHE_BYTES: usize = 96 << 20;

/// Pictures of drawings whose text came again. A text drawn once is only remembered; when it
/// comes a second time its picture is kept, and later frames with the same text (a title that
/// stands still) copy it instead of drawing it again. Threads that ask for a picture that is
/// being drawn wait for it.
struct Cache {
    capacity: usize,
    seen: VecDeque<u64>,
    entries: VecDeque<Entry>,
}

type Cell = Arc<OnceLock<Result<Arc<Vec<u8>>, Fault>>>;

struct Entry {
    hash: u64,
    svg: Arc<str>,
    cell: Cell,
}

enum Pixels {
    Shared(Arc<Vec<u8>>),
    Owned(Vec<u8>),
}

impl Pixels {
    fn bytes(&self) -> &[u8] {
        match self {
            Pixels::Shared(p) => p,
            Pixels::Owned(p) => p,
        }
    }

    fn into_owned(self) -> Vec<u8> {
        match self {
            Pixels::Owned(p) => p,
            Pixels::Shared(p) => p.as_ref().clone(),
        }
    }
}

/// An operation on the colours of a layer, ready for its pixels.
enum Colour {
    Grade(Box<GradeTable>),
    Cube(Arc<Baked>),
}

impl Colour {
    fn apply(&self, px: &mut [u8]) {
        match self {
            Colour::Grade(t) => {
                for p in px.as_chunks_mut::<4>().0 {
                    t.apply(p);
                }
            }
            Colour::Cube(c) => c.apply(px),
        }
    }
}

impl Stack {
    pub fn new(library: Arc<Library>, frame: (u32, u32), size: (u32, u32), fit: Fit) -> Stack {
        let bytes = (size.0 as usize * size.1 as usize * 4).max(1);
        Stack {
            library,
            frame,
            size,
            fit,
            cache: Mutex::new(Cache {
                capacity: (CACHE_BYTES / bytes).min(8),
                seen: VecDeque::new(),
                entries: VecDeque::new(),
            }),
            spare: Mutex::new(Vec::new()),
            scratch: Mutex::new(Vec::new()),
            facts_at: (
                Transform::identity(),
                [0.0, 0.0, frame.0 as f32, frame.1 as f32],
            ),
            facts: Mutex::new(VecDeque::new()),
        }
    }

    /// Where facts of its drawings lie in the frame: `at` maps the frame's units to the frame's
    /// pixels, `visible` (x0, y0, x1, y1) is what can be seen of them.
    pub fn facts_at(mut self, at: Transform, visible: [f32; 4]) -> Stack {
        self.facts_at = (at, visible);
        self
    }

    /// What its layers show, without drawing, and their visible texts. `picture`: `None` when
    /// there is no picture (a drawn source), else whether the picture shows anything. `inputs`:
    /// the clips it shows (`LayerKind::Picture(i)` is `inputs[i - 1]`), each by its name and its
    /// visible texts in the frame's pixels, which go where the layer puts the clip.
    ///
    /// Operations on pixels count as follows: a layer moved or cut out of the visible area, or
    /// kept only where a mask drawing that draws nothing is opaque, shows nothing; the texts of a
    /// moved layer are where and as large as they end; the letters of a mask drawing (not
    /// inverted) are texts of the layer, which shows through them; a picture that any of them
    /// changes is no longer the picture unchanged.
    pub fn facts(
        &self,
        layers: &[Layer],
        picture: Option<bool>,
        effect: Option<usize>,
        inputs: &[(String, Vec<TextBox>)],
    ) -> Result<(Part, Vec<TextBox>), FxError> {
        let mut draws = false;
        let mut changed = false;
        let mut shown = 0;
        let mut seen_inputs: Vec<String> = Vec::new();
        let mut below = false;
        let mut outside: Option<[f32; 4]> = None;
        let mut texts = Vec::new();
        let (at, visible) = self.facts_at;
        let seen_box = visible.map(f64::from);
        let frame = (f64::from(self.frame.0), f64::from(self.frame.1));
        let text_box = |t: &crate::facts::TreeText, drawn: &Drawn, place: &Place| TextBox {
            rect: t.rect,
            font_px: t.font_px,
            text: t.text.clone(),
            effect,
            place: t.byte.map_or_else(|| place.clone(), |b| drawn.locate(b)),
            clip: None,
        };
        for layer in layers {
            let ops = gather(&layer.ops);
            if ops.opacity <= 0.0 {
                continue;
            }
            let own = match layer.kind {
                LayerKind::Picture(_) => Quad::of_box([0.0, 0.0, frame.0, frame.1]),
                _ => Quad::of_box(seen_box),
            };
            let geo = geometry(&ops.steps, own, frame);
            let mut hidden = geo.hidden || !geo.quad.meets(seen_box);
            // Where its texts can be: the box around where it ends.
            let [qx0, qy0, qx1, qy1] = geo.quad.bounds().map(|v| v as f32);
            let inside = |r: [f32; 4]| {
                !geo.moved || (r[0] < qx1 && r[0] + r[2] > qx0 && r[1] < qy1 && r[1] + r[3] > qy0)
            };
            let mut letters = Vec::new();
            for (drawn, invert, map) in &geo.masks {
                if *invert {
                    continue;
                }
                let f = self.tree_facts(drawn, &layer.place, at.post_concat(skia(map)))?;
                hidden |= !f.draws;
                letters.extend(f.texts.iter().map(|t| text_box(t, drawn, &layer.place)));
            }
            let shows = match &layer.kind {
                LayerKind::Fill(rgba) => rgba[3] > 0,
                // Another clip: what it shows is drawn for this part, its texts where they land.
                LayerKind::Picture(i) if *i > 0 => {
                    if !hidden && let Some((_, theirs)) = inputs.get(i - 1) {
                        let m = at.post_concat(skia(&geo.map));
                        texts.extend(
                            (theirs.iter())
                                .filter_map(|t| moved(t, m, visible))
                                .filter(|t| inside(t.rect)),
                        );
                    }
                    true
                }
                LayerKind::Drawing(drawn) => {
                    let f = self.tree_facts(drawn, &layer.place, at.post_concat(skia(&geo.map)))?;
                    if let Some([x0, y0, x1, y1]) = f.outside {
                        let o = outside.get_or_insert([x0, y0, x1, y1]);
                        *o = [o[0].min(x0), o[1].min(y0), o[2].max(x1), o[3].max(y1)];
                    }
                    if !hidden {
                        texts.extend(
                            (f.texts.iter())
                                .filter(|t| inside(t.rect))
                                .map(|t| text_box(t, drawn, &layer.place)),
                        );
                    }
                    f.draws
                }
                LayerKind::Picture(_) => {
                    if picture.is_none() {
                        return Err(FxError::new(
                            layer.place.clone(),
                            "picture: this effect shows the clip's picture, and here there is none",
                        ));
                    }
                    picture == Some(true)
                }
            };
            if hidden {
                continue;
            }
            match &layer.kind {
                LayerKind::Picture(0) => {
                    shown += 1;
                    changed |=
                        ops.opacity < 1.0 || geo.changes || (ops.blend != Blend::Normal && below);
                }
                LayerKind::Picture(i) => {
                    if let Some((name, _)) = inputs.get(i - 1)
                        && !seen_inputs.contains(name)
                    {
                        seen_inputs.push(name.clone());
                    }
                    draws |= shows;
                }
                _ => draws |= shows,
            }
            if shows {
                texts.extend(letters);
            }
            below = true;
        }
        let shows = match picture {
            _ if draws => Shows::Something,
            None | Some(false) => Shows::Nothing,
            Some(true) if shown == 0 => Shows::Nothing,
            Some(true) if changed || shown > 1 => Shows::Something,
            Some(true) => Shows::PictureOnly,
        };
        let outside = outside.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0]);
        let part = Part {
            shows,
            outside,
            inputs: seen_inputs,
        };
        Ok((part, texts))
    }

    /// Facts of one drawing put into the frame's pixels by `at`, from the latest ones when the
    /// same text came before at the same place.
    fn tree_facts(
        &self,
        drawn: &Drawn,
        place: &Place,
        at: Transform,
    ) -> Result<Arc<TreeFacts>, FxError> {
        let key = [at.sx, at.ky, at.kx, at.sy, at.tx, at.ty].map(f32::to_bits);
        if let Ok(cache) = self.facts.lock()
            && let Some((_, _, f)) =
                (cache.iter()).find(|(svg, k, _)| *k == key && **svg == *drawn.svg)
        {
            return Ok(f.clone());
        }
        let job = Job {
            svg: &drawn.svg,
            library: &self.library,
            frame: self.frame,
        };
        let visible = self.facts_at.1;
        let f = Arc::new(draw::facts(job, at, visible).map_err(|e| error(e, drawn, place))?);
        if let Ok(mut cache) = self.facts.lock() {
            if cache.len() >= FACTS {
                cache.pop_front();
            }
            cache.push_back((Arc::from(drawn.svg.as_str()), key, f.clone()));
        }
        Ok(f)
    }

    /// Where drawings and fills lie before their operations: the frame, or the clip of a
    /// placed source.
    pub(crate) fn own_rect(&self) -> Rect {
        match self.fit {
            Fit::Frame => Rect::full(self.size.0, self.size.1),
            Fit::Placed { clip, .. } => clip,
        }
    }

    /// The layers bottom first into `out` (overwritten), over nothing. `picture`: what a
    /// `picture` layer shows, at the output size, and the rect it covers (without bars);
    /// `inputs`: the same for the clips it shows (`LayerKind::Picture(i)` shows `inputs[i - 1]`;
    /// one that is missing shows nothing). `touched` marks what the layers changed of the
    /// picture: pixels under a drawing, a fill or another clip with alpha above 0, and everything
    /// when the picture is not shown as it is (an operation changes it at this frame, it is shown
    /// twice, or not at all). Returns the rect the result covers whole as far as filters of the
    /// next effect are concerned: the picture's when only pictures that kept their rect are
    /// shown, else the frame (or a placed source's clip).
    #[allow(
        clippy::too_many_arguments,
        reason = "a frame and what it is drawn from"
    )]
    pub fn compose(
        &self,
        layers: &[Layer],
        picture: Option<(&Canvas, Rect)>,
        inputs: &[Option<(&Canvas, Rect)>],
        out: &mut Canvas,
        mut touched: Option<&mut Touched>,
        looks: &Looks,
        still: Option<&Still>,
    ) -> Result<Rect, FxError> {
        let n = self.size.0 as usize * self.size.1 as usize * 4;
        out.w = self.size.0;
        out.h = self.size.1;
        out.px.resize(n, 0);
        let own = self.own_rect();
        let mut empty = true;
        let mut shown = false;
        let mut covers: Option<Rect> = None;
        let mut scratch: Option<treat::Scratch> = None;
        for layer in layers {
            let mut ops = gather(&layer.ops);
            // Over nothing, every way of blending is laying over.
            if empty {
                ops.blend = Blend::Normal;
            }
            ops.treats |= ops.blend != Blend::Normal;
            let mut colours = Vec::new();
            if !ops.treats {
                for op in &ops.steps {
                    colours.push(colour(op, looks, &layer.place)?);
                }
            }
            // A layer that is not seen costs nothing, nor one of a clip that is not there.
            if ops.opacity <= 0.0 {
                continue;
            }
            if let LayerKind::Picture(i) = layer.kind
                && i > 0
                && inputs.get(i - 1).copied().flatten().is_none()
            {
                continue;
            }
            let k = (ops.opacity * 65_536.0).round() as u32;
            // The clip's own picture; another clip's counts as drawn over it.
            let is_picture = matches!(layer.kind, LayerKind::Picture(0));
            if ops.treats {
                let s = scratch.get_or_insert_with(|| self.scratch());
                let (px, rect, changed) =
                    self.treated(layer, &ops, (picture, still), inputs, looks, s)?;
                if let Some(t) = touched.as_deref_mut() {
                    if !is_picture {
                        t.cover_px(&px).map_err(fault)?;
                    } else if changed || shown || k < 65_536 || ops.blend != Blend::Normal {
                        t.everything();
                    }
                }
                shown |= is_picture;
                if ops.blend == Blend::Normal {
                    over(&mut out.px, &px, k, empty);
                } else {
                    treat::blend(&mut out.px, &px, k, ops.blend, empty);
                }
                self.give_back(Pixels::Owned(px));
                covers = Some(union(covers, rect.unwrap_or(Rect::full(out.w, out.h))));
                empty = false;
                continue;
            }
            match &layer.kind {
                LayerKind::Fill(rgba) => {
                    let mut c = premultiply(*rgba);
                    for op in &colours {
                        op.apply(&mut c[..]);
                    }
                    if c[3] > 0
                        && let Some(t) = touched.as_deref_mut()
                    {
                        t.everything();
                    }
                    fill(&mut out.px, c, k, empty);
                    covers = Some(union(covers, own));
                }
                LayerKind::Drawing(drawn) => {
                    let mut pixels = self.drawing(drawn, &layer.place)?;
                    if !colours.is_empty() {
                        let mut own = pixels.into_owned();
                        for op in &colours {
                            op.apply(&mut own);
                        }
                        pixels = Pixels::Owned(own);
                    }
                    if let Some(t) = touched.as_deref_mut() {
                        pixels = self.cover(t, pixels)?;
                    }
                    over(&mut out.px, pixels.bytes(), k, empty);
                    self.give_back(pixels);
                    covers = Some(union(covers, own));
                }
                LayerKind::Picture(i) => {
                    let (p, rect) = self.picture(*i, picture, inputs, &layer.place)?;
                    if let Some(t) = touched.as_deref_mut() {
                        if *i > 0 {
                            t.cover_px(&p.px).map_err(fault)?;
                        } else if shown || k < 65_536 || !colours.is_empty() {
                            t.everything();
                        }
                    }
                    shown |= *i == 0;
                    if colours.is_empty() {
                        over(&mut out.px, &p.px, k, empty);
                    } else {
                        let mut own = self.buffer();
                        own.clear();
                        own.extend_from_slice(&p.px);
                        for op in &colours {
                            op.apply(&mut own);
                        }
                        over(&mut out.px, &own, k, empty);
                        self.give_back(Pixels::Owned(own));
                    }
                    covers = Some(union(covers, rect));
                }
            }
            empty = false;
        }
        if let Some(s) = scratch
            && let Ok(mut pool) = self.scratch.lock()
            && pool.len() < SPARE
        {
            pool.push(s);
        }
        if empty {
            out.px.fill(0);
        }
        if picture.is_some()
            && !shown
            && let Some(t) = touched
        {
            t.everything();
        }
        if let Fit::Placed { clip, .. } = self.fit {
            clear_outside(&mut out.px, self.size, clip);
        }
        let covers = covers.unwrap_or_else(|| picture.map_or(own, |p| p.1));
        Ok(intersect(covers, own))
    }

    /// The picture of a `LayerKind::Picture(i)` layer, and its rect: the clip's own (`i` 0) or
    /// that of the clip it shows as input `i`.
    fn picture<'p>(
        &self,
        i: usize,
        picture: Option<(&'p Canvas, Rect)>,
        inputs: &[Option<(&'p Canvas, Rect)>],
        place: &Place,
    ) -> Result<(&'p Canvas, Rect), FxError> {
        let given = match i {
            0 => picture,
            _ => inputs.get(i - 1).copied().flatten(),
        };
        let Some((p, rect)) = given else {
            return Err(FxError::new(
                place.clone(),
                if i == 0 {
                    "picture: this effect shows the clip's picture, and here there is none"
                } else {
                    "this effect shows a clip, and here there is none"
                },
            ));
        };
        if (p.w, p.h) != self.size {
            return Err(fault(format!(
                "the picture is {}x{}, the frame {}x{}",
                p.w, p.h, self.size.0, self.size.1
            )));
        }
        Ok((p, intersect(rect, Rect::full(p.w, p.h))))
    }

    fn scratch(&self) -> treat::Scratch {
        (self.scratch.lock().ok())
            .and_then(|mut s| s.pop())
            .unwrap_or_default()
    }

    /// The pixels of a layer through its operations in the order written (opacity and blending
    /// aside, which come when it is laid over the others), and the rect it still covers whole:
    /// `None` once it is moved or masked.
    fn treated(
        &self,
        layer: &Layer,
        ops: &Ops,
        (picture, still): (Option<(&Canvas, Rect)>, Option<&Still>),
        inputs: &[Option<(&Canvas, Rect)>],
        looks: &Looks,
        s: &mut treat::Scratch,
    ) -> Result<(Vec<u8>, Option<Rect>, bool), FxError> {
        let (w, h) = self.size;
        let n = w as usize * h as usize * 4;
        // The clip's own picture moved first: drawn from the picture file it shows, when it
        // shows one, in one resampling with the moves.
        let mut still = still.filter(|_| {
            matches!(layer.kind, LayerKind::Picture(0))
                && matches!(ops.steps.first(), Some(LayerOp::Transform(_)))
        });
        let (mut px, rect) = match &layer.kind {
            LayerKind::Fill(rgba) => {
                let c = premultiply(*rgba);
                let mut b = self.buffer();
                b.clear();
                b.resize(n, 0);
                for p in b.as_chunks_mut::<4>().0 {
                    *p = c;
                }
                (b, self.own_rect())
            }
            LayerKind::Drawing(drawn) => (
                self.drawing(drawn, &layer.place)?.into_owned(),
                self.own_rect(),
            ),
            LayerKind::Picture(i) => {
                let (p, rect) = self.picture(*i, picture, inputs, &layer.place)?;
                let mut b = self.buffer();
                b.clear();
                if still.is_none() {
                    b.extend_from_slice(&p.px);
                }
                (b, rect)
            }
        };
        // Lengths are the frame's pixels.
        let size = (f64::from(w), f64::from(h));
        let kx = size.0 / f64::from(self.frame.0);
        let ky = size.1 / f64::from(self.frame.1);
        let k = (kx + ky) / 2.0;
        let mut shape = Shape::of(rect);
        // Transforms one after the other are one resampling; a crop cuts after it.
        let mut moving: Option<(Affine, bool)> = None;
        let mut changed = false;
        for op in &ops.steps {
            if !matches!(op, LayerOp::Transform(_)) {
                match still.take() {
                    Some(st) => st.draw(&mut px, self.size, &mut moving, &shape, s),
                    None => settle(&mut px, self.size, &mut moving, &shape, s),
                }
            }
            let d = shape.domain(self.size);
            match op {
                LayerOp::Transform(m) => {
                    let (cut, map) = treat::transform_map(m, &shape.quad, size);
                    // One that leaves the layer where it is (`pos` at its middle) does nothing.
                    if map == Affine::IDENTITY && m.crop == [0.0; 4] {
                        continue;
                    }
                    let (all, cuts) = moving.get_or_insert((Affine::IDENTITY, false));
                    *all = all.then(&map);
                    *cuts |= m.crop != [0.0; 4];
                    shape = Shape {
                        quad: cut.mapped(&map),
                        hard: None,
                    };
                }
                LayerOp::Grade(_) | LayerOp::Lut(_) => {
                    colour(op, looks, &layer.place)?.apply(&mut px)
                }
                LayerOp::Mask(Mask::Round { radius, invert }) => {
                    treat::mask_quad(&mut px, self.size, &shape.quad, radius * k, *invert);
                    shape.hard = None;
                }
                LayerOp::Mask(Mask::Drawing { drawn, invert }) => {
                    let m = self.drawing(drawn, &layer.place)?;
                    treat::mask_alpha(&mut px, m.bytes(), *invert);
                    self.give_back(m);
                    shape.hard = None;
                }
                LayerOp::Blur(r) => treat::blur(&mut px, self.size, r * k, d, &mut s.floats),
                LayerOp::Sharpen { amount, radius } => {
                    let (copy, f) = (&mut s.copy, &mut s.floats);
                    treat::sharpen(&mut px, self.size, *amount, radius * k, d, copy, f);
                }
                LayerOp::Pixelate(side) => {
                    treat::pixelate(&mut px, self.size, side * k, shape.quad.c, d);
                }
                LayerOp::Vignette { amount, size } => {
                    treat::vignette(&mut px, self.size, *amount, *size, &shape.quad);
                }
                LayerOp::Grain { amount, size, seed } => {
                    treat::grain(&mut px, self.size, *amount, *size, *seed, (kx, ky), d);
                }
                LayerOp::Shift(o) => {
                    let o = o.map(|[x, y]| [x * kx, y * ky]);
                    treat::shift(&mut px, self.size, o, d, &mut s.copy);
                }
                LayerOp::Opacity(_) | LayerOp::Blend(_) => continue,
            }
            changed = true;
        }
        match still.take() {
            Some(st) => st.draw(&mut px, self.size, &mut moving, &shape, s),
            None => settle(&mut px, self.size, &mut moving, &shape, s),
        }
        Ok((px, shape.hard, changed))
    }

    /// Marks the pixels a drawing covers. `Touched::cover` takes a canvas: an owned picture
    /// lends its buffer, a cached one is copied (0.2 ms at 1080p).
    fn cover(&self, t: &mut Touched, pixels: Pixels) -> Result<Pixels, FxError> {
        t.cover_px(pixels.bytes()).map_err(fault)?;
        Ok(pixels)
    }

    fn buffer(&self) -> Vec<u8> {
        self.spare
            .lock()
            .ok()
            .and_then(|mut s| s.pop())
            .unwrap_or_default()
    }

    fn give_back(&self, pixels: Pixels) {
        if let Pixels::Owned(buf) = pixels
            && let Ok(mut spare) = self.spare.lock()
            && spare.len() < SPARE
        {
            spare.push(buf);
        }
    }

    /// The pixels of a drawing at this stack's size, from the cache when its text came before.
    fn drawing(&self, drawn: &Drawn, place: &Place) -> Result<Pixels, FxError> {
        let mut hasher = std::hash::DefaultHasher::new();
        drawn.svg.hash(&mut hasher);
        let hash = hasher.finish();
        let cell = {
            let mut cache = self.cache.lock().map_err(|_| {
                FxError::new(
                    place.clone(),
                    "the picture cache was left broken by a failed draw",
                )
            })?;
            cache.cell(hash, &drawn.svg)
        };
        let render = || {
            let job = Job {
                svg: &drawn.svg,
                library: &self.library,
                frame: self.frame,
            };
            let at = match self.fit {
                Fit::Frame => None,
                Fit::Placed { transform, .. } => Some(transform),
            };
            let mut px = draw::render(job, self.size, at, self.buffer())?;
            if let Fit::Placed { clip, .. } = self.fit {
                clear_outside(&mut px, self.size, clip);
            }
            Ok(px)
        };
        match cell {
            Some(cell) => cell
                .get_or_init(|| render().map(Arc::new))
                .clone()
                .map(Pixels::Shared)
                .map_err(|f| error(f, drawn, place)),
            None => render()
                .map(Pixels::Owned)
                .map_err(|f| error(f, drawn, place)),
        }
    }
}

/// Makes every pixel outside `clip` transparent.
fn clear_outside(px: &mut [u8], (w, h): (u32, u32), clip: Rect) {
    let (w, h) = (w as usize, h as usize);
    let x0 = (clip.x as usize).min(w);
    let x1 = (clip.x as usize + clip.w as usize).min(w);
    let y0 = (clip.y as usize).min(h);
    let y1 = (clip.y as usize + clip.h as usize).min(h);
    for (y, row) in px.chunks_exact_mut(w * 4).enumerate() {
        if y < y0 || y >= y1 || x0 >= x1 {
            row.fill(0);
        } else {
            row[..x0 * 4].fill(0);
            row[x1 * 4..].fill(0);
        }
    }
}

/// The operations of a layer gathered: how it is laid over the others, and what is done to its
/// pixels, in the order written.
struct Ops<'a> {
    /// All its opacities (`transform`'s too) multiplied. They commute with every operation, so
    /// they come when the layer is laid over the others, as they always did.
    opacity: f64,
    blend: Blend,
    /// The operations that change its pixels at this frame, in order.
    steps: Vec<&'a LayerOp>,
    /// Some step is more than a colour: the layer's pixels go through [`Stack::treated`]. Without
    /// (and blending normally, or over nothing), a layer takes the paths it took before P12.6
    /// and gives the same bytes.
    treats: bool,
}

fn gather(ops: &[LayerOp]) -> Ops<'_> {
    let mut o = Ops {
        opacity: 1.0,
        blend: Blend::Normal,
        steps: Vec::new(),
        treats: false,
    };
    for op in ops {
        match op {
            LayerOp::Opacity(k) => o.opacity *= k.clamp(0.0, 1.0),
            LayerOp::Transform(m) => {
                o.opacity *= m.opacity.clamp(0.0, 1.0);
                if m.moves() {
                    o.steps.push(op);
                    o.treats = true;
                }
            }
            LayerOp::Blend(b) => o.blend = *b,
            op if op.is_neutral() => {}
            LayerOp::Grade(_) | LayerOp::Lut(_) => o.steps.push(op),
            op => {
                o.steps.push(op);
                o.treats = true;
            }
        }
    }
    o
}

/// A colour step ready for pixels.
fn colour(op: &LayerOp, looks: &Looks, place: &Place) -> Result<Colour, FxError> {
    match op {
        LayerOp::Grade(g) => Ok(Colour::Grade(Box::new(GradeTable::new(g)))),
        LayerOp::Lut(lut) => Ok(Colour::Cube(looks.lut(lut, place)?)),
        _ => Err(fault("an operation on pixels was taken for a colour")),
    }
}

/// A picture file a clip shows (a photo), larger than the frame: a clip's own picture that is
/// moved is drawn from it rather than from its picture at the frame's size, so a zoom shows the
/// photo's own detail. Drawn without moves, it gives the clip's picture as the composer made it.
pub(crate) struct Still {
    /// Premultiplied RGBA at its own size.
    pub canvas: Arc<Canvas>,
    /// Where its pixels land in the output: what the clip shows of it onto its picture's rect
    /// (`inside`), which cuts it, moved or not.
    pub to_out: Affine,
}

impl Still {
    /// Into `px` (the output's size): the picture moved by `moving`, cut to `shape`.
    fn draw(
        &self,
        px: &mut Vec<u8>,
        size: (u32, u32),
        moving: &mut Option<(Affine, bool)>,
        shape: &Shape,
        s: &mut treat::Scratch,
    ) {
        let map = moving.take().map_or(Affine::IDENTITY, |m| m.0);
        let c = &self.canvas;
        treat::resample_from(
            &c.px,
            (c.w, c.h),
            px,
            size,
            &self.to_out.then(&map),
            s,
            true,
        );
        treat::mask_quad(px, size, &shape.quad, 0.0, false);
    }
}

/// Resamples `px` by the transforms gathered in `moving`, then cuts it to `shape` when one of
/// them cropped.
fn settle(
    px: &mut Vec<u8>,
    size: (u32, u32),
    moving: &mut Option<(Affine, bool)>,
    shape: &Shape,
    s: &mut treat::Scratch,
) {
    let Some((map, cuts)) = moving.take() else {
        return;
    };
    if map != Affine::IDENTITY {
        treat::resample(px, size, &map, s);
    }
    if cuts {
        treat::mask_quad(px, size, &shape.quad, 0.0, false);
    }
}

/// Where the operations of a layer put it, without drawing (for facts).
struct Geometry<'a> {
    /// Where its rect ends.
    quad: Quad,
    /// From where its pixels were to where they end.
    map: Affine,
    /// Its mask drawings: inverted or not, and from where they were drawn to where they end.
    masks: Vec<(&'a Drawn, bool, Affine)>,
    /// Moved, cut or masked.
    moved: bool,
    /// A mask hides all of it.
    hidden: bool,
    /// Some step changes its pixels (a transform that leaves it where it is does not).
    changes: bool,
}

/// [`Geometry`] of the steps of a layer whose rect is `own`, in pixels of `size`.
fn geometry<'a>(steps: &[&'a LayerOp], own: Quad, size: (f64, f64)) -> Geometry<'a> {
    let mut g = Geometry {
        quad: own,
        map: Affine::IDENTITY,
        masks: Vec::new(),
        moved: false,
        hidden: false,
        changes: false,
    };
    for op in steps {
        match op {
            LayerOp::Transform(m) => {
                let (cut, map) = treat::transform_map(m, &g.quad, size);
                if map == Affine::IDENTITY && m.crop == [0.0; 4] {
                    continue;
                }
                g.changes = true;
                g.quad = cut.mapped(&map);
                g.map = g.map.then(&map);
                for mask in &mut g.masks {
                    mask.2 = mask.2.then(&map);
                }
                g.moved = true;
            }
            LayerOp::Mask(Mask::Drawing { drawn, invert }) => {
                g.masks.push((drawn, *invert, Affine::IDENTITY));
                g.moved = true;
            }
            LayerOp::Mask(Mask::Round { radius, invert }) => {
                // Inverted without a radius it keeps what lies outside the rect: nothing.
                g.hidden |= *invert && *radius <= 0.0;
                g.moved = true;
            }
            _ => {}
        }
        g.changes |= !matches!(op, LayerOp::Transform(_));
    }
    g
}

/// A text of a shown clip where `m` puts it; `None` when it lies wholly outside `visible` (x0,
/// y0, x1, y1).
fn moved(t: &TextBox, m: Transform, visible: [f32; 4]) -> Option<TextBox> {
    let [x, y, w, h] = t.rect;
    let mut corners = [
        resvg::tiny_skia::Point::from_xy(x, y),
        resvg::tiny_skia::Point::from_xy(x + w, y),
        resvg::tiny_skia::Point::from_xy(x, y + h),
        resvg::tiny_skia::Point::from_xy(x + w, y + h),
    ];
    m.map_points(&mut corners);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in corners {
        (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
    }
    let seen = x0 < visible[2] && x1 > visible[0] && y0 < visible[3] && y1 > visible[1];
    let scale = (m.sx * m.sy - m.kx * m.ky).abs().sqrt();
    (seen && scale.is_finite()).then(|| TextBox {
        rect: [x0, y0, x1 - x0, y1 - y0],
        font_px: t.font_px * scale,
        ..t.clone()
    })
}

fn skia(m: &Affine) -> Transform {
    Transform::from_row(
        m.a as f32, m.c as f32, m.b as f32, m.d as f32, m.e as f32, m.f as f32,
    )
}

/// The rect around both.
fn union(a: Option<Rect>, b: Rect) -> Rect {
    let Some(a) = a else { return b };
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w).max(b.x + b.w);
    let y1 = (a.y + a.h).max(b.y + b.h);
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// What two rects share (empty at the corner of `a` when nothing).
fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w).max(x0);
    let y1 = (a.y + a.h).min(b.y + b.h).max(y0);
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Looks and LUTs baked into cubes, each once. Shared by threads.
pub(crate) struct Looks {
    library: Arc<Library>,
    baked: Mutex<HashMap<String, Arc<Baked>>>,
}

/// Cubes kept; the table starts again when it is full.
const LOOKS: usize = 32;

impl Looks {
    pub fn new(library: Arc<Library>) -> Looks {
        Looks {
            library,
            baked: Mutex::new(HashMap::new()),
        }
    }

    /// A clip's look: its grade, then its LUT blended by the mix.
    pub fn look(&self, look: &Look) -> Result<Arc<Baked>, FxError> {
        let cube = match &look.lut {
            Some(l) => Some((self.cube(l, &Place::default())?, l.mix)),
            None => None,
        };
        self.bake(look.key(), &look.grade, cube)
    }

    /// `lut(…)` on a layer.
    fn lut(&self, lut: &Lut, place: &Place) -> Result<Arc<Baked>, FxError> {
        let cube = self.cube(lut, place)?;
        self.bake(
            format!("lut {}@{}", lut.fingerprint, lut.mix),
            &Grade::default(),
            Some((cube, lut.mix)),
        )
    }

    fn cube(&self, lut: &Lut, place: &Place) -> Result<&cinecut_perception::look::Cube, FxError> {
        self.library
            .cube(&lut.fingerprint)
            .ok_or_else(|| lut_missing(lut, place))
    }

    fn bake(
        &self,
        key: String,
        grade: &Grade,
        lut: Option<(&cinecut_perception::look::Cube, f64)>,
    ) -> Result<Arc<Baked>, FxError> {
        if let Ok(b) = self.baked.lock()
            && let Some(c) = b.get(&key)
        {
            return Ok(c.clone());
        }
        let c = Arc::new(Baked::new(grade, lut));
        if let Ok(mut b) = self.baked.lock() {
            if b.len() >= LOOKS {
                b.clear();
            }
            b.insert(key, c.clone());
        }
        Ok(c)
    }
}

/// Draws the frames of one effect at one output size, over nothing. Shared by threads.
pub struct Painter {
    bound: Bound,
    stack: Stack,
    looks: Looks,
}

impl std::fmt::Debug for Painter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Painter")
            .field("effect", &self.bound.effect().name())
            .field("size", &self.stack.size)
            .finish()
    }
}

impl Painter {
    /// `size`: the output, the frame's size or smaller with the same shape for previews.
    pub fn new(bound: Bound, library: Arc<Library>, size: (u32, u32)) -> Painter {
        let s = bound.stage();
        Painter {
            stack: Stack::new(library.clone(), (s.width, s.height), size, Fit::Frame),
            looks: Looks::new(library),
            bound,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.stack.size
    }

    /// The effect at time `at` (since its start), over nothing. `out` is overwritten. An effect
    /// that shows the clip's picture needs a `Composer`.
    pub fn paint(&self, at: Time, out: &mut Canvas) -> Result<(), FxError> {
        sizes(self.stack.frame, self.stack.size).map_err(fault)?;
        let layers = self.bound.frame(at, &*self.stack.library)?;
        (self.stack)
            .compose(&layers, None, &[], out, None, &self.looks, None)
            .map(|_| ())
    }
}

impl Cache {
    /// The cell of a text that came before, or `None` the first time (and always when not even
    /// one picture fits the memory of the cache).
    fn cell(&mut self, hash: u64, svg: &str) -> Option<Cell> {
        if self.capacity == 0 {
            return None;
        }
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.hash == hash && *e.svg == *svg)
        {
            let e = self.entries.remove(i)?;
            let cell = e.cell.clone();
            self.entries.push_back(e);
            return Some(cell);
        }
        if self.seen.contains(&hash) {
            let cell: Cell = Arc::new(OnceLock::new());
            self.entries.push_back(Entry {
                hash,
                svg: Arc::from(svg),
                cell: cell.clone(),
            });
            while self.entries.len() > self.capacity {
                self.entries.pop_front();
            }
            return Some(cell);
        }
        self.seen.push_back(hash);
        if self.seen.len() > SEEN {
            self.seen.pop_front();
        }
        None
    }
}

pub(crate) fn premultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let m = |c: u8| div255(u32::from(c) * u32::from(a)) as u8;
    [m(r), m(g), m(b), a]
}

/// `x / 255`, rounded, for `x` up to 255 * 255.
#[inline]
fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

/// `c * k / 65536`, rounded; `k` is at most 65536.
#[inline]
fn scale(c: u8, k: u32) -> u32 {
    (u32::from(c) * k + 32_768) >> 16
}

/// Lays premultiplied `src`, times `k` / 65536, over `dst`; `first`: `dst` is empty.
fn over(dst: &mut [u8], src: &[u8], k: u32, first: bool) {
    if first && k >= 65_536 {
        dst.copy_from_slice(src);
        return;
    }
    let pairs = dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0);
    for (d, s) in pairs {
        if *s == [0, 0, 0, 0] {
            if first {
                *d = [0, 0, 0, 0];
            }
            continue;
        }
        let s = s.map(|c| scale(c, k));
        let inv = if first { 0 } else { 255 - s[3] };
        for (d, s) in d.iter_mut().zip(s) {
            *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
        }
    }
}

/// Lays one premultiplied colour, times `k` / 65536, over all of `dst`.
fn fill(dst: &mut [u8], c: [u8; 4], k: u32, first: bool) {
    let s = c.map(|c| scale(c, k));
    let inv = if first { 0 } else { 255 - s[3] };
    for d in dst.as_chunks_mut::<4>().0 {
        for (d, s) in d.iter_mut().zip(s) {
            *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
        }
    }
}

/// Straight 8-bit colours through a look as the painter applies it to a clip's picture (`lut`
/// is the LUT file with its mix), so a check can hold them against FFmpeg's filters.
pub fn paint_look(
    grade: &Grade,
    lut: Option<(&cinecut_perception::look::Cube, f64)>,
    colours: &[[u8; 3]],
) -> Vec<[u8; 3]> {
    let baked = Baked::new(grade, lut);
    colours.iter().map(|&c| baked.rgb(c)).collect()
}

/// Straight 8-bit colours through `grade(...)` on a layer of an effect.
pub fn paint_grade(grade: &Grade, colours: &[[u8; 3]]) -> Vec<[u8; 3]> {
    let t = GradeTable::new(grade);
    colours
        .iter()
        .map(|&[r, g, b]| {
            let mut px = [r, g, b, 255];
            t.apply(&mut px);
            [px[0], px[1], px[2]]
        })
        .collect()
}

/// A grade for 8-bit values: every step before saturation per channel from tables (white
/// balance, exposure, contrast, wheels, curves), then saturation, exactly as
/// `cinecut_perception::look::grade_rgb` computes them.
struct GradeTable {
    pre: [[f64; 256]; 3],
    saturation: f64,
}

impl GradeTable {
    fn new(g: &Grade) -> GradeTable {
        let p = cinecut_perception::look::Prepared::new(g);
        let mut pre = [[0.0; 256]; 3];
        for (i, table) in pre.iter_mut().enumerate() {
            for (v, out) in table.iter_mut().enumerate() {
                *out = p.channel(i, v as f64 / 255.0);
            }
        }
        GradeTable {
            pre,
            saturation: g.saturation,
        }
    }

    /// Grades one premultiplied pixel.
    fn apply(&self, px: &mut [u8; 4]) {
        let a = u32::from(px[3]);
        if a == 0 {
            return;
        }
        let opaque = a == 255;
        let straight = |c: u8| {
            if opaque {
                usize::from(c)
            } else {
                ((u32::from(c) * 255 + a / 2) / a).min(255) as usize
            }
        };
        let c = [
            self.pre[0][straight(px[0])],
            self.pre[1][straight(px[1])],
            self.pre[2][straight(px[2])],
        ];
        let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        for i in 0..3 {
            let v = (y + (c[i] - y) * self.saturation).clamp(0.0, 1.0);
            let straight = (v * 255.0).round() as u32;
            px[i] = if opaque {
                straight as u8
            } else {
                div255(straight * a) as u8
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_helpers_are_exact() {
        for x in 0..=255 * 255 {
            assert_eq!(div255(x), (f64::from(x) / 255.0).round() as u32, "{x}");
        }
        assert_eq!(scale(200, 65_536), 200);
        assert_eq!(scale(200, 32_768), 100);
    }

    #[test]
    fn layers_lie_over_each_other_like_porter_duff() {
        let mut dst = vec![0u8; 8];
        fill(&mut dst, premultiply([255, 0, 0, 255]), 65_536, true);
        assert_eq!(&dst[..4], &[255, 0, 0, 255]);
        // Half-transparent white over red.
        over(&mut dst, &[128, 128, 128, 128, 0, 0, 0, 0], 65_536, false);
        assert_eq!(&dst[..4], &[255, 128, 128, 255]);
        assert_eq!(&dst[4..], &[255, 0, 0, 255]);
        // Opacity 0.5 of an opaque blue on an empty canvas.
        let mut d = vec![9u8; 4];
        over(&mut d, &[0, 0, 255, 255], 32_768, true);
        assert_eq!(d, vec![0, 0, 128, 128]);
    }

    #[test]
    fn the_grade_table_agrees_with_the_grade_of_looks() {
        let g = Grade {
            exposure: 0.7,
            contrast: 1.3,
            saturation: 0.4,
            temp: 0.5,
            tint: -0.3,
            ..Grade::default()
        };
        let t = GradeTable::new(&g);
        for &rgb in &[[255u8, 0, 0], [10, 200, 90], [128, 128, 128], [0, 0, 0]] {
            let mut px = [rgb[0], rgb[1], rgb[2], 255];
            t.apply(&mut px);
            let want = cinecut_perception::look::grade_rgb(&g, rgb.map(|c| f64::from(c) / 255.0))
                .map(|c| (c * 255.0).round() as u8);
            assert_eq!(&px[..3], &want[..], "{rgb:?}");
        }
    }

    #[test]
    fn a_text_is_kept_when_it_comes_again() {
        let mut c = Cache {
            capacity: 2,
            seen: VecDeque::new(),
            entries: VecDeque::new(),
        };
        assert!(c.cell(1, "a").is_none());
        let first = c.cell(1, "a").unwrap();
        let again = c.cell(1, "a").unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        // The same hash with another text is another picture.
        assert!(c.cell(1, "b").is_some());
        assert!(c.cell(2, "c").is_none());
        assert!(c.cell(2, "c").is_some());
        assert_eq!(c.entries.len(), 2, "bounded");
    }
}
