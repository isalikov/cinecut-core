//! Effects and drawings: expressions over time, SVG templates, definitions. Text in, values out;
//! nothing here draws, reads a file or keeps state between frames.
//!
//! A definition is compiled once ([`Effect::compile`]): names, functions, arguments, layers and
//! files are checked then, with places in the definition or in its drawing files. Bound to its
//! arguments ([`Effect::bind`]) it computes the layers of any frame ([`Bound::frame`]) on any
//! thread; a frame depends only on the effect, the arguments and the time.

mod compile;
mod error;
mod funcs;
mod ir;
mod run;
mod template;
#[cfg(test)]
mod tests;
mod text;
mod value;

pub use error::{FxError, Place};

use crate::ast::{EffectDecl, Expr, ExprKind, Span, StmtKind};
use crate::parser::parse_effect;
use cinecut_model::fx::{FxValue, ImageFile, LutFile};
use cinecut_model::look::{Grade, Lut};
use cinecut_model::text::{FaceChoice, FontFile};
use cinecut_model::time::{Rate, Time};
use compile::{Compiler, Fail, collect};
pub(crate) use compile::{is_layer_op, is_reserved, reserved};
use ir::Inner;
use run::Cx;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
pub(crate) use text::{TextMap, literal_map};
use value::V;

/// The files a definition names, by the paths it gives. The caller has read them; see
/// [`files_of`].
#[derive(Debug, Clone, Copy)]
pub struct Files<'a> {
    /// The texts of drawing files.
    pub drawings: &'a BTreeMap<String, String>,
    pub images: &'a BTreeMap<String, ImageFile>,
    /// By [`FontRef::key`].
    pub fonts: &'a BTreeMap<String, FontFile>,
    pub luts: &'a BTreeMap<String, LutFile>,
}

impl Default for Files<'_> {
    /// No files.
    fn default() -> Self {
        static TEXTS: BTreeMap<String, String> = BTreeMap::new();
        static IMAGES: BTreeMap<String, ImageFile> = BTreeMap::new();
        static FONTS: BTreeMap<String, FontFile> = BTreeMap::new();
        static LUTS: BTreeMap<String, LutFile> = BTreeMap::new();
        Files {
            drawings: &TEXTS,
            images: &IMAGES,
            fonts: &FONTS,
            luts: &LUTS,
        }
    }
}

/// The files that a definition or a drawing names, as written there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileRefs {
    /// Drawing files: their texts may name images and fonts too, see [`files_of_drawing`].
    pub drawings: BTreeSet<String>,
    pub images: BTreeSet<String>,
    /// By [`FontRef::key`].
    pub fonts: BTreeMap<String, FontRef>,
    pub luts: BTreeSet<String>,
}

/// `font("file.ttc", face="Medium")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontRef {
    pub path: String,
    pub face: Option<FaceChoice>,
}

impl FontRef {
    /// The name of this face in [`Files::fonts`]: the path as written, plus the face when one is
    /// named.
    pub fn key(&self) -> String {
        match &self.face {
            None => self.path.clone(),
            Some(FaceChoice::Index(n)) => format!("{} face={n}", self.path),
            Some(FaceChoice::Name(n)) => format!("{} face=\"{n}\"", self.path),
        }
    }
}

/// The longest definition, with its drawings.
pub const MAX_SOURCE: usize = crate::lexer::MAX_SOURCE_BYTES;

/// What the layers of one effect may ask for, so that a frame takes a bounded time whatever the
/// definition. Every message that meets a limit gives its value.
///
/// Only operations on pixels (all but `opacity`, `grade` and `lut`) are counted: definitions
/// written before them stay as they were, with any number of layers and colours, which cost what
/// they always did.
pub mod limits {
    /// Operations on pixels of one layer.
    pub const OPS_PER_LAYER: usize = 16;
    /// Operations on pixels in one effect: each may cost a pass over the whole frame.
    pub const TREATMENTS: usize = 32;
    /// Radius of `blur` and `sharpen`, as a fraction of the frame's larger side (as for the
    /// blurs of drawings).
    pub const RADIUS_OF_FRAME: f64 = 0.25;
    /// `transform(scale=)`, either way and in each direction.
    pub const SCALE: f64 = 100.0;
    /// `transform(pos=)`, in frames from the frame's corner.
    pub const POS: f64 = 100.0;
    /// `sharpen(amount=)`.
    pub const SHARPEN: f64 = 10.0;
}

/// The files that the definition `source` names: drawing files, and the images, fonts and LUTs
/// of the definition and of its inline drawings. Images and fonts inside drawing files come from
/// [`files_of_drawing`] once their texts are read.
pub fn files_of(source: &str) -> Result<FileRefs, FxError> {
    let def = parse_effect(source).map_err(|e| FxError::of(None, e))?;
    let mut refs = FileRefs::default();
    let lang = |e| FxError::of(None, e);
    for p in &def.params {
        if let Some((e, _)) = &p.default {
            collect(e, &mut refs).map_err(lang)?;
        }
    }
    for s in &def.body {
        let (StmtKind::Assign { expr, .. } | StmtKind::Expr(expr)) = &s.kind else {
            continue;
        };
        let mut base = expr;
        while let ExprKind::Pipe { base: b, op } = &base.kind {
            if op.name == "lut"
                && let Some(path) = compile::lut_of(op).map_err(lang)?
            {
                refs.luts.insert(path);
            }
            if op.name == "mask" {
                template_refs(source, op, &mut refs).map_err(lang)?;
            } else {
                for a in &op.args {
                    collect(&a.value, &mut refs).map_err(lang)?;
                }
            }
            base = b;
        }
        match &base.kind {
            ExprKind::Call(c) if c.name == "draw" => {
                template_refs(source, c, &mut refs).map_err(lang)?;
            }
            _ => collect(base, &mut refs).map_err(lang)?,
        }
    }
    Ok(refs)
}

/// The files of `draw(…)` or `mask(…)`: the drawing (its first value, or `svg=`), and those its
/// other values name.
fn template_refs(
    source: &str,
    c: &crate::ast::Call,
    refs: &mut FileRefs,
) -> Result<(), crate::error::LangError> {
    for (k, a) in c.args.iter().enumerate() {
        let drawing =
            (k == 0 && a.name.is_none()) || (c.name == "mask" && a.name.as_deref() == Some("svg"));
        match &a.value.kind {
            ExprKind::Str(text) if drawing => {
                if text.trim_start().starts_with('<') {
                    let map = literal_map(source, a.value.span, text);
                    drawing_refs(text, &map, refs)?;
                } else {
                    refs.drawings.insert(text.clone());
                }
            }
            _ => collect(&a.value, refs)?,
        }
    }
    Ok(())
}

/// The names a definition uses as layers, operations or functions, with their places in its
/// text (for the error about effects used inside a definition). Operations on layers are left
/// out: in a definition `| blur(…)` is always the operation, also in a project that has an
/// effect of that name from before the operation existed.
pub(crate) fn calls_in(def: &EffectDecl) -> Vec<(String, Span)> {
    /// Names written as layers that are clips, not effects: parameters, `from` and `to`.
    type Clips<'a> = BTreeSet<&'a str>;
    fn bare(name: &str, at: Span, clips: &Clips, out: &mut Vec<(String, Span)>) {
        if !clips.contains(name) {
            out.push((name.to_string(), at));
        }
    }
    fn walk(e: &Expr, clips: &Clips, out: &mut Vec<(String, Span)>) {
        match &e.kind {
            ExprKind::Call(c) => {
                out.push((c.name.clone(), c.span));
                for a in &c.args {
                    walk(&a.value, clips, out);
                }
            }
            ExprKind::Pipe { base, op } => {
                match &base.kind {
                    // A layer written as a bare name.
                    ExprKind::Ident(name) => bare(name, base.span, clips, out),
                    _ => walk(base, clips, out),
                }
                if !compile::is_layer_op(&op.name) {
                    out.push((op.name.clone(), op.span));
                }
                for a in &op.args {
                    walk(&a.value, clips, out);
                }
            }
            ExprKind::List(items) => {
                for x in items {
                    walk(x, clips, out);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                walk(lhs, clips, out);
                walk(rhs, clips, out);
            }
            ExprKind::Neg(x) | ExprKind::Not(x) => walk(x, clips, out),
            _ => {}
        }
    }
    let clips: Clips = (def.params.iter().map(|p| p.name.as_str()))
        .chain(["from", "to"])
        .collect();
    let mut out = Vec::new();
    for p in &def.params {
        if let Some((e, _)) = &p.default {
            walk(e, &clips, &mut out);
        }
    }
    for s in &def.body {
        match &s.kind {
            StmtKind::Assign { expr, .. } => walk(expr, &clips, &mut out),
            StmtKind::Expr(e) => match &e.kind {
                ExprKind::Ident(name) => bare(name, e.span, &clips, &mut out),
                _ => walk(e, &clips, &mut out),
            },
            StmtKind::Effect(_) => {}
        }
    }
    out
}

/// [`files_of_drawing`] for a drawing written inline in a script: places by `map`.
pub(crate) fn files_of_inline(
    svg: &str,
    map: &TextMap,
) -> Result<FileRefs, crate::error::LangError> {
    let mut refs = FileRefs::default();
    drawing_refs(svg, map, &mut refs)?;
    Ok(refs)
}

/// The images and fonts that the text of a drawing names. `file`: where the text comes from, for
/// errors.
pub fn files_of_drawing(svg: &str, file: Option<&str>) -> Result<FileRefs, FxError> {
    let mut refs = FileRefs::default();
    let map = TextMap::plain(svg, Span::new(1, 1));
    drawing_refs(svg, &map, &mut refs).map_err(|e| FxError::of(file, e))?;
    Ok(refs)
}

fn drawing_refs(
    text: &str,
    map: &TextMap,
    refs: &mut FileRefs,
) -> Result<(), crate::error::LangError> {
    fn walk(
        pieces: &[template::Piece],
        refs: &mut FileRefs,
    ) -> Result<(), crate::error::LangError> {
        for p in pieces {
            match p {
                template::Piece::Put { expr, .. } => collect(expr, refs)?,
                template::Piece::For { list, body, .. } => {
                    collect(list, refs)?;
                    walk(body, refs)?;
                }
                template::Piece::If {
                    cond, then, other, ..
                } => {
                    collect(cond, refs)?;
                    walk(then, refs)?;
                    walk(other, refs)?;
                }
                template::Piece::Text { .. } | template::Piece::Brace { .. } => {}
            }
        }
        Ok(())
    }
    walk(&template::parse(text, map)?, refs)
}

/// The kinds of values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Number,
    Text,
    Bool,
    List,
    Image,
    Font,
    /// A clip the effect shows as a layer (a parameter written as a layer); never a value.
    Clip,
    /// An object followed through the clip's source (a parameter read with members, `obj.x`);
    /// read only by its members.
    Follow,
}

/// A parameter of an effect.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    /// The default as written; `None`: the argument is required.
    pub default: Option<String>,
    /// The kind of the default, when it is known without computing it. An argument must be of the
    /// same kind.
    pub kind: Option<Kind>,
}

/// The project's frame and the length of what the effect is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage {
    pub width: u32,
    pub height: u32,
    pub fps: Rate,
    pub frames: i64,
}

/// Measures text the way the renderer draws it.
pub trait TextMeasure {
    /// The width of one line of text at the font size `size`, in the units of `size`. `weight` is
    /// that of the bundled font (400 regular .. 700 bold); a font file has its own.
    fn width(
        &self,
        text: &str,
        size: f64,
        weight: u16,
        font: Option<&FontFile>,
    ) -> Result<f64, String>;
}

/// A compiled, checked definition. Cheap to clone and shared by threads.
#[derive(Debug, Clone)]
pub struct Effect(Arc<Inner>);

impl Effect {
    /// Compiles `effect name(params) { … }`. The texts of its drawing files and its images, fonts
    /// and LUTs come from `files`, by the paths the definition gives (see [`files_of`]).
    pub fn compile(source: &str, files: &Files) -> Result<Effect, FxError> {
        if source.len() > MAX_SOURCE {
            return Err(FxError::new(
                Place::default(),
                format!(
                    "the definition is {} bytes; the limit is {MAX_SOURCE}",
                    source.len()
                ),
            ));
        }
        let def = parse_effect(source).map_err(|e| FxError::of(None, e))?;
        let mut c = Compiler::new(source, files, None);
        match c.effect(&def) {
            Ok(inner) => Ok(Effect(Arc::new(inner))),
            Err(f) => Err(error(c.file_names(), f)),
        }
    }

    /// The effect of one layer behind `draw(…)` in a script. `svg` is the text of the drawing,
    /// `file` the path it was read from, `names` the names of the arguments given. Places in
    /// errors are places in `svg` (in `file` when given).
    pub fn drawing(
        svg: &str,
        file: Option<&str>,
        names: &[&str],
        files: &Files,
    ) -> Result<Effect, FxError> {
        Effect::drawing_mapped(svg, None, file, names, files)
    }

    /// [`Effect::drawing`] with places given by `map` (an inline drawing: places in the script).
    pub(crate) fn drawing_mapped(
        svg: &str,
        map: Option<TextMap>,
        file: Option<&str>,
        names: &[&str],
        files: &Files,
    ) -> Result<Effect, FxError> {
        if svg.len() > MAX_SOURCE {
            return Err(FxError::new(
                Place {
                    file: file.map(String::from),
                    span: Span::new(1, 1),
                },
                format!(
                    "the drawing is {} bytes; the limit is {MAX_SOURCE}",
                    svg.len()
                ),
            ));
        }
        let mut c = Compiler::new(svg, files, file);
        match c.drawing(svg, map, file, names) {
            Ok(inner) => Ok(Effect(Arc::new(inner))),
            Err(f) => Err(error(c.file_names(), f)),
        }
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn params(&self) -> &[Param] {
        &self.0.params
    }

    /// Whether a layer shows the clip's picture.
    pub fn uses_picture(&self) -> bool {
        self.0.uses_picture
    }

    /// The clips it shows besides its own picture, in order of first use as a layer: its clip
    /// parameters, and `from` and `to` for a transition. `LayerKind::Picture(i)` shows the
    /// `i`-th (from 1).
    pub fn inputs(&self) -> &[String] {
        &self.0.inputs
    }

    /// It shows `from` or `to`: a transition between two clips, used only as one.
    pub fn is_transition(&self) -> bool {
        self.0.transition
    }

    /// Checks the arguments (missing, unknown, of another kind) and computes the defaults of the
    /// others.
    pub fn bind(&self, args: &BTreeMap<String, FxValue>, stage: Stage) -> Result<Bound, FxError> {
        let fx = &self.0;
        let call = |arg: Option<&str>, msg: String| FxError {
            place: Place::default(),
            message: msg,
            arg: arg.map(String::from),
        };
        for name in args.keys() {
            if !fx.params.iter().any(|p| &p.name == name) {
                let names: Vec<&str> = fx.params.iter().map(|p| p.name.as_str()).collect();
                return Err(call(
                    Some(name),
                    format!(
                        "{} has no parameter '{name}'{}{}",
                        fx.name,
                        compile::hint(name, names.iter().copied()),
                        if names.is_empty() {
                            String::new()
                        } else {
                            format!("; it takes {}", names.join(", "))
                        }
                    ),
                ));
            }
        }
        let missing: Vec<&str> = fx
            .params
            .iter()
            .zip(&fx.defaults)
            .filter(|(p, d)| d.is_none() && !args.contains_key(&p.name))
            .map(|(p, _)| p.name.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(call(
                None,
                format!(
                    "{} needs {} {}",
                    fx.name,
                    if missing.len() == 1 {
                        "the argument"
                    } else {
                        "the arguments"
                    },
                    missing.join(", ")
                ),
            ));
        }
        let mut cx = context(fx, stage, Time::ZERO, None);
        for (i, p) in fx.params.iter().enumerate() {
            let clip = fx.kinds[i] == Some(Kind::Clip);
            match args.get(&p.name) {
                Some(FxValue::Clip(_)) if clip => continue,
                Some(given) if clip => {
                    return Err(call(
                        Some(&p.name),
                        format!(
                            "{} takes a clip (a named clip, or asset | trim(…)), got {}",
                            p.name,
                            kind_of(given)
                        ),
                    ));
                }
                Some(FxValue::Clip(id)) => {
                    return Err(call(
                        Some(&p.name),
                        format!(
                            "{} takes {}, got clip '{id}'",
                            p.name,
                            fx.kinds[i].map_or("a value", value::a)
                        ),
                    ));
                }
                Some(FxValue::Follow(f)) if fx.kinds[i] != Some(Kind::Follow) => {
                    return Err(call(
                        Some(&p.name),
                        format!(
                            "{} takes {}, got follow '{}': a follow goes to a parameter the effect reads by members, as {}.x",
                            p.name,
                            fx.kinds[i].map_or("a value", value::a),
                            f.name,
                            p.name
                        ),
                    ));
                }
                _ => {}
            }
            let v = match (args.get(&p.name), &fx.defaults[i]) {
                (Some(given), _) => {
                    let v = V::from_fx(given)
                        .map_err(|m| call(Some(&p.name), format!("{}: {m}", p.name)))?;
                    if let Some(kind) = fx.kinds[i]
                        && v.kind() != kind
                    {
                        return Err(call(
                            Some(&p.name),
                            format!(
                                "{} takes {}, got {}",
                                p.name,
                                value::a(kind),
                                value::a(v.kind())
                            ),
                        ));
                    }
                    v
                }
                (None, Some(default)) => cx.eval(default).map_err(|f| error(&fx.files, f))?,
                (None, None) => {
                    return Err(call(
                        None,
                        format!("{} needs the argument {}", fx.name, p.name),
                    ));
                }
            };
            cx.slots[i] = v;
        }
        let values: Arc<[V]> = cx.slots[..fx.params.len()].to_vec().into();
        Ok(Bound {
            effect: self.clone(),
            stage,
            values,
        })
    }
}

/// The kind of an argument, for messages.
fn kind_of(v: &FxValue) -> &'static str {
    match v {
        FxValue::Time(_) => "a time",
        FxValue::Number(_) => "a number",
        FxValue::Text(_) => "a text",
        FxValue::Bool(_) => "a boolean",
        FxValue::List(_) => "a list",
        FxValue::Image(_) => "an image",
        FxValue::Font(_) => "a font",
        FxValue::Clip(_) => "a clip",
        FxValue::Follow(_) => "a follow",
    }
}

/// What a frame at `at` is computed with.
fn context<'a>(fx: &Inner, stage: Stage, at: Time, text: Option<&'a dyn TextMeasure>) -> Cx<'a> {
    let fps = stage.fps;
    let frames = stage.frames.max(0);
    let last = fps.frames_to_time((frames - 1).max(0));
    // One flick of slack: frame times are rounded to the nearest flick.
    let frame = fps
        .time_to_frames_floor(Time(at.0.saturating_add(1)))
        .max(0);
    Cx {
        fps,
        t: at.as_secs_f64(),
        frame: frame as f64,
        p: if last.0 > 0 {
            at.0 as f64 / last.0 as f64
        } else {
            0.0
        },
        dur: fps.frames_to_time(frames).as_secs_f64(),
        w: f64::from(stage.width),
        h: f64::from(stage.height),
        slots: vec![V::Bool(false); fx.slots],
        steps: 0,
        text,
        svg: 0,
    }
}

/// A failure as the public error.
#[allow(clippy::boxed_local)] // failures travel boxed (`R<T>`); this is where they end
fn error(names: &[Option<String>], f: Box<Fail>) -> FxError {
    FxError {
        place: Place {
            file: names.get(f.pos.file as usize).cloned().flatten(),
            span: f.pos.span,
        },
        message: f.msg,
        arg: f.arg,
    }
}

/// An effect with its arguments, ready to compute frames, on several threads if you like.
#[derive(Debug, Clone)]
pub struct Bound {
    effect: Effect,
    stage: Stage,
    values: Arc<[V]>,
}

impl Bound {
    pub fn effect(&self) -> &Effect {
        &self.effect
    }

    /// The picture and font files its frames may use: those its definition and drawing files
    /// were compiled with, and those among its values (defaults and lists included). Each once,
    /// in a fixed order: the definition's first, then the values' in parameter order.
    pub fn files(&self) -> (Vec<ImageFile>, Vec<FontFile>) {
        fn walk(v: &V, images: &mut Vec<ImageFile>, fonts: &mut Vec<FontFile>) {
            match v {
                V::Image(f) if !images.contains(f) => images.push((**f).clone()),
                V::Font(f) if !fonts.contains(f) => fonts.push((**f).clone()),
                V::List(items) => {
                    for x in items.iter() {
                        walk(x, images, fonts);
                    }
                }
                _ => {}
            }
        }
        let (mut images, mut fonts) = (self.effect.0.images.clone(), self.effect.0.fonts.clone());
        for v in self.values.iter() {
            walk(v, &mut images, &mut fonts);
        }
        (images, fonts)
    }

    /// The LUT files its frames may use: those of its definition's `lut()` operations, each once,
    /// in order of first use. Values cannot name LUTs, so they are the same for every binding.
    pub fn luts(&self) -> &[LutFile] {
        &self.effect.0.luts
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The layers at `at`, bottom first. `at` is the time since the effect's start, on the clock of
    /// the stage. A layer whose opacity is 0 is still there.
    pub fn frame(&self, at: Time, text: &dyn TextMeasure) -> Result<Vec<Layer>, FxError> {
        let fx = &self.effect.0;
        let mut cx = context(fx, self.stage, at, Some(text));
        cx.slots[..self.values.len()].clone_from_slice(&self.values);
        cx.frame(fx).map_err(|f| error(&fx.files, f))
    }
}

/// One layer of a frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub kind: LayerKind,
    /// In the order they apply.
    pub ops: Vec<LayerOp>,
    /// The line of the definition that makes it.
    pub place: Place,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayerKind {
    /// An input: 0 is the clip's own picture.
    Picture(usize),
    Drawing(Drawn),
    /// The whole frame in one colour (RGBA).
    Fill([u8; 4]),
}

/// An operation on a layer, with its values at this frame. Lengths are pixels of the project's
/// frame (`w` x `h`); a smaller render scales them.
#[derive(Debug, Clone, PartialEq)]
pub enum LayerOp {
    /// 0 (invisible) .. 1.
    Opacity(f64),
    Grade(Grade),
    Lut(Lut),
    /// Crop, then scale and rotation about the centre, then the centre moved.
    Transform(Move),
    /// Keeps the layer where a drawing is opaque, or inside its rect with round corners.
    Mask(Mask),
    /// How the layer meets the layers below it.
    Blend(Blend),
    /// Gaussian blur; the standard deviation.
    Blur(f64),
    /// Unsharp mask: `amount` times the difference from a blur of `radius`.
    Sharpen {
        amount: f64,
        radius: f64,
    },
    /// The mean of square blocks of this side.
    Pixelate(f64),
    /// Darker towards the corners of the layer's rect: `amount` at the corners, nothing inside
    /// `size` (a fraction of the way from the centre to a corner).
    Vignette {
        amount: f64,
        size: f64,
    },
    /// Luminance noise of cells of side `size`, from a hash of `seed` and the cell.
    Grain {
        amount: f64,
        size: f64,
        seed: f64,
    },
    /// Red, green and blue moved apart: (x, y) of each.
    Shift([[f64; 2]; 3]),
}

impl LayerOp {
    /// True when it changes nothing at this frame.
    pub fn is_neutral(&self) -> bool {
        match self {
            LayerOp::Opacity(k) => *k >= 1.0,
            LayerOp::Grade(g) => g.is_neutral(),
            LayerOp::Lut(l) => l.mix <= 0.0,
            LayerOp::Transform(m) => m.is_identity(),
            LayerOp::Mask(_) => false,
            LayerOp::Blend(b) => *b == Blend::Normal,
            LayerOp::Blur(r) => *r <= 0.0,
            LayerOp::Sharpen { amount, radius } => *amount <= 0.0 || *radius <= 0.0,
            LayerOp::Pixelate(size) => *size <= 1.0,
            LayerOp::Vignette { amount, .. } => *amount <= 0.0,
            LayerOp::Grain { amount, .. } => *amount <= 0.0,
            LayerOp::Shift(s) => s.iter().all(|d| *d == [0.0, 0.0]),
        }
    }
}

/// `transform(…)` at one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Move {
    /// Across and down; a negative value mirrors.
    pub scale: [f64; 2],
    /// Where the centre of the (cropped) layer goes, in fractions of the frame; `None`: where it
    /// is.
    pub pos: Option<[f64; 2]>,
    /// Degrees, clockwise.
    pub rotate: f64,
    /// Fractions of the layer's rect cut away: left, top, right, bottom.
    pub crop: [f64; 4],
    /// 0..1, as `opacity()`.
    pub opacity: f64,
}

impl Default for Move {
    fn default() -> Move {
        Move {
            scale: [1.0, 1.0],
            pos: None,
            rotate: 0.0,
            crop: [0.0; 4],
            opacity: 1.0,
        }
    }
}

impl Move {
    /// True when it moves, cuts and fades nothing (a `pos` given may still move the layer; that
    /// depends on where it is).
    pub fn is_identity(&self) -> bool {
        !self.moves() && self.opacity >= 1.0
    }

    /// True when it scales, turns, moves or cuts the layer (its opacity aside).
    pub fn moves(&self) -> bool {
        self.scale != [1.0, 1.0]
            || self.pos.is_some()
            || self.rotate.rem_euclid(360.0) != 0.0
            || self.crop != [0.0; 4]
    }
}

/// `mask(…)` at one frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Mask {
    /// Keeps the layer where the drawing is opaque (its alpha); `invert`: where it is not.
    Drawing { drawn: Drawn, invert: bool },
    /// Keeps the layer inside its rect with corners rounded by `radius`; `invert`: outside it.
    Round { radius: f64, invert: bool },
}

/// How a layer meets the layers below it: the separable blend modes of the W3C's Compositing and
/// Blending (with `add`, the sum, at most 1), on encoded values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Blend {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Add,
    SoftLight,
    HardLight,
    Difference,
    Exclusion,
    ColorDodge,
    ColorBurn,
}

impl Blend {
    pub const ALL: [Blend; 13] = [
        Blend::Normal,
        Blend::Multiply,
        Blend::Screen,
        Blend::Overlay,
        Blend::Darken,
        Blend::Lighten,
        Blend::Add,
        Blend::SoftLight,
        Blend::HardLight,
        Blend::Difference,
        Blend::Exclusion,
        Blend::ColorDodge,
        Blend::ColorBurn,
    ];

    /// The name a definition writes.
    pub fn name(self) -> &'static str {
        match self {
            Blend::Normal => "normal",
            Blend::Multiply => "multiply",
            Blend::Screen => "screen",
            Blend::Overlay => "overlay",
            Blend::Darken => "darken",
            Blend::Lighten => "lighten",
            Blend::Add => "add",
            Blend::SoftLight => "soft_light",
            Blend::HardLight => "hard_light",
            Blend::Difference => "difference",
            Blend::Exclusion => "exclusion",
            Blend::ColorDodge => "color_dodge",
            Blend::ColorBurn => "color_burn",
        }
    }

    pub fn parse(name: &str) -> Option<Blend> {
        Blend::ALL.into_iter().find(|b| b.name() == name)
    }
}

/// The SVG of a frame, and the files its references stand for.
#[derive(Debug, Clone)]
pub struct Drawn {
    pub svg: String,
    /// Referred to as `image:<fingerprint>` (see [`image_ref`]).
    pub images: Vec<ImageFile>,
    /// Referred to as `font-<fingerprint>-<face>` (see [`font_ref`]).
    pub fonts: Vec<FontFile>,
    map: SourceMap,
}

impl PartialEq for Drawn {
    fn eq(&self, other: &Drawn) -> bool {
        self.svg == other.svg && self.images == other.images && self.fonts == other.fonts
    }
}

/// Where the bytes of a drawn SVG come from.
#[derive(Debug, Clone, Default)]
pub(crate) struct SourceMap {
    /// The template; `None`: the SVG is its own source.
    source: Option<Arc<ir::Source>>,
    /// From which byte of the SVG on, what wrote it.
    segs: Vec<(usize, Seg)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Seg {
    /// Text of the template, from this byte of it.
    Text(usize),
    /// A `{…}` at this place.
    Put(Span),
}

impl Drawn {
    /// An SVG that is not the result of a template: [`Drawn::locate`] gives places in `svg`.
    pub fn new(svg: String) -> Drawn {
        Drawn {
            svg,
            images: Vec::new(),
            fonts: Vec::new(),
            map: SourceMap::default(),
        }
    }

    /// Where the byte `byte` of `svg` comes from: the text of the template, or the `{…}` that
    /// inserted it.
    pub fn locate(&self, byte: usize) -> Place {
        let Some(source) = &self.map.source else {
            return Place {
                file: None,
                span: TextMap::plain(&self.svg, Span::new(1, 1)).span(&self.svg, byte),
            };
        };
        let i = self.map.segs.partition_point(|s| s.0 <= byte);
        let span = match i.checked_sub(1).map(|i| self.map.segs[i]) {
            Some((start, Seg::Text(from))) => source.map.span(&source.text, from + (byte - start)),
            Some((_, Seg::Put(span))) => span,
            None => source.map.span(&source.text, 0),
        };
        Place {
            file: source.file.clone(),
            span,
        }
    }
}

/// How a drawing refers to a picture file.
pub fn image_ref(file: &ImageFile) -> String {
    match file.prepared {
        // Drawn from a copy upright and in sRGB: other pixels than the file taken as it is.
        true => format!("image:{}-srgb", file.fingerprint),
        false => format!("image:{}", file.fingerprint),
    }
}

/// How a drawing refers to a face of a font file: `font-<fingerprint>-<face>`, a CSS identifier,
/// so that it works in `font-family` without quotes.
pub fn font_ref(file: &FontFile) -> String {
    format!("font-{}-{}", file.fingerprint, file.face)
}
