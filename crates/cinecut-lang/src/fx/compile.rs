//! From the tree of a definition (or of a drawing) to [`Inner`], with every check that needs no
//! frame: names, functions and their arguments, layers, files, unused parameters and locals.

use super::funcs::{self, Func, SPECIAL, Sig};
use super::ir::{
    Inner, Item, K, LayerDef, MaskDef, Member, Node, Op, Pos, Source, Src, TNode, Template, Treat,
};
use super::template::{self, Piece};
use super::text::{TextMap, literal_map};
use super::value::{self, MAX_LIST, V};
use super::{Files, FontRef, Kind, Param, limits};
use crate::ast::{Arg, BinOp, Call, EffectDecl, Expr, ExprKind, Span, StmtKind};
use crate::error::{LangError, suggest};
use crate::eval::parse_clock;
use cinecut_model::effect::MAX_EFFECT_INPUTS;
use cinecut_model::fx::{ImageFile, LutFile};
use cinecut_model::text::{FaceChoice, FontFile};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// A failure while compiling or running, at a place of the effect.
#[derive(Debug)]
pub(crate) struct Fail {
    pub pos: Pos,
    pub msg: String,
    /// The argument of the call it is about.
    pub arg: Option<String>,
}

impl Fail {
    pub(crate) fn at(pos: Pos, msg: impl Into<String>) -> Box<Fail> {
        Box::new(Fail {
            pos,
            msg: msg.into(),
            arg: None,
        })
    }

    /// The failure as one about the argument `name` of the call.
    fn about(mut self: Box<Fail>, name: &str) -> Box<Fail> {
        self.arg = Some(name.to_string());
        self
    }
}

pub(crate) type R<T> = Result<T, Box<Fail>>;

pub(crate) fn fail<T>(pos: Pos, msg: impl Into<String>) -> R<T> {
    Err(Fail::at(pos, msg))
}

/// Names every effect has.
const BUILTIN: &[&str] = &["t", "dur", "p", "frame", "fps", "w", "h", "pi"];
/// Names that depend on the frame, which defaults cannot use.
const TIMED: &[&str] = &["t", "p", "frame"];
/// Words of the language and of templates.
const WORDS: &[&str] = &[
    "true", "false", "and", "or", "not", "picture", "for", "in", "if", "else", "end",
];

/// Whether `name` is a word, a name, a function, a layer or an operation of the language of
/// effects (and so cannot name an effect).
pub(crate) fn is_reserved(name: &str) -> bool {
    BUILTIN.contains(&name)
        || WORDS.contains(&name)
        || matches!(name, "effect" | "draw" | "fill")
        || funcs::names().any(|f| f == name)
        || is_layer_op(name)
}

/// Every name `is_reserved` refuses, sorted.
pub(crate) fn reserved() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = (BUILTIN.iter().chain(WORDS).copied())
        .chain(["effect", "draw", "fill"])
        .chain(funcs::names())
        .chain(OPS.iter().map(|s| s.name))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Whether `name` is an operation on layers.
pub(crate) fn is_layer_op(name: &str) -> bool {
    OPS.iter().any(|s| s.name == name)
}

const fn op(name: &'static str, params: &'static [&'static str], required: usize) -> Sig {
    Sig {
        name,
        params,
        required,
        many: false,
        result: None,
    }
}

/// The parameters of `grade()`, in the order of `Op::Grade`.
pub(crate) const GRADE: &[&str] = &[
    "exposure",
    "contrast",
    "saturation",
    "temp",
    "tint",
    "lift",
    "gamma",
    "gain",
    "curve",
    "curve_r",
    "curve_g",
    "curve_b",
];

/// Operations on layers: name and parameters. `mask` also takes the named values of its drawing.
pub(crate) const OPS: &[Sig] = &[
    op("opacity", &["value"], 1),
    op("grade", GRADE, 0),
    op("lut", &["file", "mix"], 1),
    op(
        "transform",
        &["scale", "pos", "rotate", "crop", "opacity"],
        0,
    ),
    op("mask", &["svg", "invert", "round"], 0),
    op("blend", &["mode"], 1),
    op("blur", &["radius"], 1),
    op("sharpen", &["amount", "radius"], 1),
    op("pixelate", &["size"], 1),
    op("vignette", &["amount", "size"], 0),
    op("grain", &["amount", "size", "seed"], 1),
    op("shift", &["r", "g", "b"], 0),
];

/// The kinds the values of an operation take, in the order of its parameters.
fn treat_of(name: &str) -> Option<(Treat, &'static [Want])> {
    use Want::{List2, List4, Num, NumOrList2, Text};
    Some(match name {
        "transform" => (Treat::Transform, &[NumOrList2, List2, Num, List4, Num]),
        "blend" => (Treat::Blend, &[Text]),
        "blur" => (Treat::Blur, &[Num]),
        "sharpen" => (Treat::Sharpen, &[Num, Num]),
        "pixelate" => (Treat::Pixelate, &[Num]),
        "vignette" => (Treat::Vignette, &[Num, Num]),
        "grain" => (Treat::Grain, &[Num, Num, Num]),
        "shift" => (Treat::Shift, &[List2, List2, List2]),
        _ => return None,
    })
}

/// What a value of an operation must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Num,
    Text,
    /// `(x, y)`.
    List2,
    /// `(left, top, right, bottom)`.
    List4,
    /// A number, or `(x, y)`.
    NumOrList2,
    /// A number, or `(r, g, b)`.
    NumOrList3,
    /// Points `[(x, y), ...]`.
    Points,
}

impl Want {
    fn form(self) -> &'static str {
        match self {
            Want::Num => "a number",
            Want::Text => "a text",
            Want::List2 => "(x, y)",
            Want::List4 => "(left, top, right, bottom)",
            Want::NumOrList2 => "a number or (x, y)",
            Want::NumOrList3 => "a number or (r, g, b)",
            Want::Points => "points [(x, y), ...]",
        }
    }
}

const FILL: Sig = Sig {
    name: "fill",
    params: &["color"],
    required: 1,
    many: false,
    result: None,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Param,
    Local,
    Name,
    Loop,
}

#[derive(Debug)]
struct Slot {
    name: String,
    pos: Pos,
    what: What,
    used: bool,
    kind: Option<Kind>,
    /// Where it is first read as a plain value (a follow is read only by members).
    plain: Option<Pos>,
}

pub(crate) struct Compiler<'a> {
    /// The text the places of the tree point into (for the text of inline templates).
    src: &'a str,
    files: &'a Files<'a>,
    names: Vec<Option<String>>,
    file: u16,
    scope: BTreeMap<String, u32>,
    slots: Vec<Slot>,
    /// Compiling the default of this parameter.
    default_of: Option<String>,
    /// Locals of the body, set later than the line being compiled.
    later: BTreeMap<String, Span>,
    uses_picture: bool,
    /// Where `picture` is first shown.
    picture_at: Option<Pos>,
    /// The names shown as layers besides `picture`: clip parameters, `from` and `to`.
    clips: BTreeSet<String>,
    /// [`Inner::inputs`] so far.
    inputs: Vec<String>,
    /// It shows `from` or `to`.
    transition: bool,
    /// The pictures and fonts resolved so far, each once.
    images: Vec<ImageFile>,
    fonts: Vec<FontFile>,
    luts: Vec<LutFile>,
}

impl<'a> Compiler<'a> {
    pub(crate) fn new(src: &'a str, files: &'a Files<'a>, file: Option<&str>) -> Compiler<'a> {
        Compiler {
            src,
            files,
            names: vec![file.map(String::from)],
            file: 0,
            scope: BTreeMap::new(),
            slots: Vec::new(),
            default_of: None,
            later: BTreeMap::new(),
            uses_picture: false,
            picture_at: None,
            clips: BTreeSet::new(),
            inputs: Vec::new(),
            transition: false,
            images: Vec::new(),
            fonts: Vec::new(),
            luts: Vec::new(),
        }
    }

    pub(crate) fn file_names(&self) -> &[Option<String>] {
        &self.names
    }

    fn pos(&self, span: Span) -> Pos {
        Pos {
            file: self.file,
            span,
        }
    }

    /// A definition.
    pub(crate) fn effect(&mut self, def: &EffectDecl) -> R<Inner> {
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        let mut kinds = Vec::new();
        for s in &def.body {
            if let StmtKind::Assign { name, .. } = &s.kind {
                self.later.entry(name.clone()).or_insert(s.span);
            }
        }
        // A parameter written as a layer is a clip; so are `from` and `to`, the two clips of a
        // transition, unless a parameter or a local has that name.
        for s in &def.body {
            if let StmtKind::Expr(e) = &s.kind
                && let Some(n) = shown_name(e)
            {
                if def.params.iter().any(|p| p.name == n) {
                    self.clips.insert(n.to_string());
                } else if matches!(n, "from" | "to") && !self.later.contains_key(n) {
                    self.clips.insert(n.to_string());
                    self.transition = true;
                }
            }
        }
        for p in &def.params {
            let pos = self.pos(p.span);
            self.check_name(&p.name, pos, "parameter")?;
            if self.scope.contains_key(&p.name) {
                return fail(pos, format!("parameter '{}' is given twice", p.name));
            }
            if self.clips.contains(&p.name) {
                if p.default.is_some() {
                    return fail(
                        pos,
                        format!(
                            "'{}' is shown as a layer, so it takes a clip, and a clip has no default: each call gives one",
                            p.name
                        ),
                    );
                }
                let slot = self.bind(&p.name, pos, What::Param, Some(Kind::Clip));
                self.slots[slot as usize].used = true;
                params.push(Param {
                    name: p.name.clone(),
                    default: None,
                    kind: Some(Kind::Clip),
                });
                defaults.push(None);
                kinds.push(Some(Kind::Clip));
                continue;
            }
            let (default, kind) = match &p.default {
                Some((e, _)) => {
                    self.default_of = Some(p.name.clone());
                    let n = self.expr(e)?;
                    self.default_of = None;
                    let kind = self.kind(&n);
                    (Some(n), kind)
                }
                None => (None, None),
            };
            self.bind(&p.name, pos, What::Param, kind);
            params.push(Param {
                name: p.name.clone(),
                default: p.default.as_ref().map(|d| d.1.clone()),
                kind,
            });
            defaults.push(default);
            kinds.push(kind);
        }
        let mut items = Vec::new();
        for s in &def.body {
            let pos = self.pos(s.span);
            match &s.kind {
                StmtKind::Assign { name, expr } => {
                    if layer_head(expr).is_some()
                        || shown_name(expr).is_some_and(|n| self.clips.contains(n))
                    {
                        return fail(
                            pos,
                            "a layer cannot be given a name: write picture, draw(…) or fill(…) on a line of its own",
                        );
                    }
                    self.check_name(name, pos, "local")?;
                    if let Some(&slot) = self.scope.get(name) {
                        let s = &self.slots[slot as usize];
                        return fail(
                            pos,
                            match s.what {
                                What::Param => format!("'{name}' is already a parameter"),
                                _ => format!(
                                    "'{name}' is already set (line {}); a name is set once",
                                    s.pos.span
                                ),
                            },
                        );
                    }
                    let n = self.expr(expr)?;
                    self.later.remove(name);
                    let slot = self.bind(name, pos, What::Local, None);
                    items.push(Item::Local(slot, n));
                }
                StmtKind::Expr(expr) => items.push(Item::Layer(self.layer(expr, pos)?)),
                StmtKind::Effect(_) => {
                    return fail(pos, "an effect cannot be defined inside another effect");
                }
            }
        }
        if !items.iter().any(|i| matches!(i, Item::Layer(_))) {
            return fail(
                self.pos(def.name_span),
                format!(
                    "effect {} has no layer: add a line with picture, draw(…) or fill(…)",
                    def.name
                ),
            );
        }
        if self.transition
            && let Some(at) = self.picture_at
        {
            return fail(
                at,
                "an effect that shows from or to is a transition, which has no picture of its own: it shows from and to",
            );
        }
        work(&items)?;
        self.unused()?;
        // A parameter read with members takes a follow.
        for (i, p) in params.iter_mut().enumerate() {
            if self.slots[i].kind == Some(Kind::Follow) {
                p.kind = Some(Kind::Follow);
                kinds[i] = Some(Kind::Follow);
            }
        }
        Ok(Inner {
            name: def.name.clone(),
            params,
            defaults,
            kinds,
            items,
            slots: self.slots.len(),
            uses_picture: self.uses_picture,
            inputs: std::mem::take(&mut self.inputs),
            transition: self.transition,
            files: self.names.clone(),
            images: std::mem::take(&mut self.images),
            fonts: std::mem::take(&mut self.fonts),
            luts: std::mem::take(&mut self.luts),
        })
    }

    /// The one-layer effect of a drawing: `names` are required parameters.
    pub(crate) fn drawing(
        &mut self,
        svg: &str,
        map: Option<TextMap>,
        file: Option<&str>,
        names: &[&str],
    ) -> R<Inner> {
        let mut params = Vec::new();
        // Errors about the names are about the arguments of the call.
        for name in names {
            let pos = self.pos(Span::new(1, 1));
            self.check_name(name, pos, "argument")
                .map_err(|e| e.about(name))?;
            if self.scope.contains_key(*name) {
                return fail(pos, format!("'{name}' is given twice")).map_err(|e| e.about(name));
            }
            self.bind(name, pos, What::Param, None);
            params.push(Param {
                name: name.to_string(),
                default: None,
                kind: None,
            });
        }
        let source = Source {
            text: svg.to_string(),
            map: map.unwrap_or_else(|| TextMap::plain(svg, Span::new(1, 1))),
            file: file.map(String::from),
        };
        let tpl = self.template(source, 0)?;
        for s in &self.slots[..names.len()] {
            if !s.used {
                return fail(s.pos, format!("the drawing does not use '{}'", s.name))
                    .map_err(|e| e.about(&s.name));
            }
        }
        // The one layer is the drawing as a whole: no place in it (what the renderer reports
        // about no element of it says so).
        let layer = LayerDef {
            src: Src::Draw {
                tpl,
                names: Vec::new(),
            },
            ops: Vec::new(),
            pos: self.pos(Span::default()),
        };
        self.unused()?;
        let kinds = vec![None; params.len()];
        Ok(Inner {
            name: file.unwrap_or("draw").to_string(),
            defaults: params.iter().map(|_| None).collect(),
            params,
            kinds,
            items: vec![Item::Layer(layer)],
            slots: self.slots.len(),
            uses_picture: false,
            inputs: Vec::new(),
            transition: false,
            files: self.names.clone(),
            images: std::mem::take(&mut self.images),
            fonts: std::mem::take(&mut self.fonts),
            luts: std::mem::take(&mut self.luts),
        })
    }

    /// Parameters and locals that nothing uses.
    fn unused(&self) -> R<()> {
        for s in &self.slots {
            if s.used {
                continue;
            }
            match s.what {
                What::Param => {
                    return fail(s.pos, format!("parameter '{}' is not used", s.name));
                }
                What::Local => return fail(s.pos, format!("'{}' is set but not used", s.name)),
                What::Name | What::Loop => {}
            }
        }
        Ok(())
    }

    fn check_name(&self, name: &str, pos: Pos, what: &str) -> R<()> {
        if BUILTIN.contains(&name) {
            return fail(
                pos,
                format!("'{name}' is a name every effect has; choose another {what} name"),
            );
        }
        if WORDS.contains(&name) {
            return fail(
                pos,
                format!("'{name}' is a word of the language; choose another {what} name"),
            );
        }
        Ok(())
    }

    fn bind(&mut self, name: &str, pos: Pos, what: What, kind: Option<Kind>) -> u32 {
        let slot = self.slots.len() as u32;
        self.slots.push(Slot {
            name: name.to_string(),
            pos,
            what,
            used: false,
            kind,
            plain: None,
        });
        self.scope.insert(name.to_string(), slot);
        slot
    }

    /// A line that is a layer: its source and operations.
    fn layer(&mut self, e: &Expr, pos: Pos) -> R<LayerDef> {
        let mut ops: Vec<&Call> = Vec::new();
        let mut base = e;
        while let ExprKind::Pipe { base: b, op } = &base.kind {
            ops.push(op);
            base = b;
        }
        ops.reverse();
        let src = match &base.kind {
            ExprKind::Ident(n) if n == "picture" => {
                self.uses_picture = true;
                self.picture_at.get_or_insert(pos);
                Src::Picture(0)
            }
            ExprKind::Ident(n) if self.clips.contains(n) => {
                let i = match self.inputs.iter().position(|x| x == n) {
                    Some(i) => i,
                    None => {
                        if self.inputs.len() >= MAX_EFFECT_INPUTS {
                            return fail(
                                pos,
                                format!(
                                    "an effect shows at most {MAX_EFFECT_INPUTS} clips besides picture (from and to count): each is decoded while it is drawn"
                                ),
                            );
                        }
                        self.inputs.push(n.clone());
                        self.inputs.len() - 1
                    }
                };
                Src::Picture(i + 1)
            }
            ExprKind::Ident(n) if self.later.contains_key(n) || self.scope.contains_key(n) => {
                return fail(
                    pos,
                    format!(
                        "'{n}' is a value, not a clip: a layer shows picture, a clip parameter, from, to, draw(…) or fill(…)"
                    ),
                );
            }
            ExprKind::Ident(n) if !BUILTIN.contains(&n.as_str()) => {
                return fail(
                    pos,
                    format!(
                        "'{n}' is not a parameter: an effect shows another clip through a parameter written as a layer, effect e({n}) {{ {n} }}"
                    ),
                );
            }
            ExprKind::Call(c) if c.name == "picture" => {
                return fail(self.pos(c.span), "picture takes no arguments");
            }
            ExprKind::Call(c) if c.name == "draw" => self.draw(c)?,
            ExprKind::Call(c) if c.name == "fill" => {
                let args = self.args(c, &FILL)?;
                match args.into_iter().next().flatten() {
                    Some(color) => Src::Fill(color),
                    None => return fail(self.pos(c.span), "fill() needs the argument 'color'"),
                }
            }
            _ => {
                return fail(
                    pos,
                    "this line is not a layer: a line in an effect is picture, draw(…) or fill(…), each with | operations, or name = value",
                );
            }
        };
        // Operations on pixels: opacity, grade and lut were never limited, and cost no pass of
        // their own (`fx::limits`).
        let colour = |name: &str| matches!(name, "opacity" | "grade" | "lut");
        if let Some(op) = (ops.iter().filter(|op| !colour(&op.name))).nth(limits::OPS_PER_LAYER) {
            return fail(
                self.pos(op.span),
                format!(
                    "a layer takes at most {} operations on pixels (all but opacity, grade and lut)",
                    limits::OPS_PER_LAYER
                ),
            );
        }
        let mut out = Vec::new();
        let mut blend: Option<Span> = None;
        for op in ops {
            if op.name == "blend" {
                if let Some(first) = blend {
                    return fail(
                        self.pos(op.span),
                        format!(
                            "blend() is given twice on this layer (first at line {first}): a layer meets the ones below in one way"
                        ),
                    );
                }
                blend = Some(op.span);
            }
            out.push(self.op(op)?);
        }
        Ok(LayerDef { src, ops: out, pos })
    }

    fn op(&mut self, c: &Call) -> R<Op> {
        let pos = self.pos(c.span);
        let Some(sig) = OPS.iter().find(|s| s.name == c.name) else {
            let names: Vec<&str> = OPS.iter().map(|s| s.name).collect();
            return fail(
                pos,
                format!(
                    "unknown operation '{}' on a layer{}; layers take {}",
                    c.name,
                    hint(&c.name, names.iter().copied()),
                    names.join(", ")
                ),
            );
        };
        if sig.name == "mask" {
            return self.mask(c);
        }
        if let Some((treat, wants)) = treat_of(sig.name) {
            let given = self.given(c, sig)?;
            let mut args = Vec::with_capacity(given.len());
            for ((e, name), want) in given.into_iter().zip(sig.params).zip(wants) {
                let v = self.arg_at(c, e)?;
                self.wanted(&v, sig.name, name, *want)?;
                args.push(v);
            }
            if treat == Treat::Shift && args.iter().all(Option::is_none) {
                return fail(
                    pos,
                    "shift() moves nothing: give r=, g= or b=, each (x, y) in pixels, e.g. shift(r=(w * 0.01, 0))",
                );
            }
            return Ok(Op::Treat(treat, args, pos));
        }
        if sig.name == "lut" {
            let given = self.given(c, sig)?;
            let file = literal(given[0], "lut()", "the .cube file", pos)?;
            let lut = self.files.luts.get(&file.0).ok_or_else(|| {
                Fail::at(
                    self.pos(file.1),
                    format!("the LUT file '{}' is not loaded", file.0),
                )
            })?;
            let lut = lut.clone();
            let mix = self.arg_at(c, given[1])?;
            self.numeric(&mix, "mix")?;
            if !self.luts.contains(&lut) {
                self.luts.push(lut.clone());
            }
            return Ok(Op::Lut(Arc::new(lut), mix));
        }
        let given = self.given(c, sig)?;
        let mut args = Vec::new();
        for (e, name) in given.into_iter().zip(sig.params) {
            let v = self.arg_at(c, e)?;
            match *name {
                // Wheels take a number or (r, g, b), curves a list of points.
                "lift" | "gamma" | "gain" => self.wanted(&v, "grade", name, Want::NumOrList3)?,
                "curve" | "curve_r" | "curve_g" | "curve_b" => {
                    self.wanted(&v, "grade", name, Want::Points)?;
                }
                _ => self.numeric(
                    &v,
                    if sig.name == "opacity" {
                        "opacity"
                    } else {
                        name
                    },
                )?,
            }
            args.push(v);
        }
        Ok(match sig.name {
            "opacity" => match args.pop().flatten() {
                Some(n) => Op::Opacity(n),
                None => return fail(pos, "opacity() needs the argument 'value'"),
            },
            _ => {
                let mut it = args.into_iter();
                Op::Grade(Box::new(std::array::from_fn(|_| it.next().flatten())))
            }
        })
    }

    /// A value of an operation that is known not to be a number is an error now, not at a frame.
    fn numeric(&self, v: &Option<(Node, Pos)>, what: &str) -> R<()> {
        if let Some((n, at)) = v
            && let Some(kind) = self.kind(n)
            && !matches!(kind, Kind::Number | Kind::Bool)
        {
            return fail(
                *at,
                format!("{what} must be a number, got {}", super::value::a(kind)),
            );
        }
        Ok(())
    }

    /// A value given to an operation, with the place of the argument for errors about it.
    fn arg_at(&mut self, c: &Call, e: Option<&Expr>) -> R<Option<(Node, Pos)>> {
        let Some(e) = e else { return Ok(None) };
        let span = c
            .args
            .iter()
            .find(|a| std::ptr::eq(&a.value, e))
            .map_or(e.span, |a| a.span);
        Ok(Some((self.expr(e)?, self.pos(span))))
    }

    /// `draw(TEMPLATE, name=value…)`.
    fn draw(&mut self, c: &Call) -> R<Src> {
        let pos = self.pos(c.span);
        let form = "draw() takes the drawing (inline SVG that starts with '<', or the path of an SVG file) and then named values: draw(\"card.svg\", title=label)";
        let Some(first) = c.args.first().filter(|a| a.name.is_none()) else {
            return fail(pos, form);
        };
        let mut named = Vec::new();
        for a in &c.args[1..] {
            if a.name.is_none() {
                return fail(self.pos(a.span), form);
            }
            named.push(a);
        }
        let (tpl, names) = self.template_of("draw()", first, &named, form)?;
        Ok(Src::Draw { tpl, names })
    }

    /// `mask(svg, name=value…, invert=)` or `mask(round=, invert=)`.
    fn mask(&mut self, c: &Call) -> R<Op> {
        let pos = self.pos(c.span);
        let form = "mask() takes a drawing (inline SVG that starts with '<', or the path of an SVG file) and then named values, or round=: mask(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><circle cx=\"{w / 2}\" cy=\"{h / 2}\" r=\"{h / 3}\"/></svg>\"\"\") or mask(round=h * 0.04)";
        let mut svg: Option<&Arg> = None;
        let (mut invert, mut round): (Option<&Arg>, Option<&Arg>) = (None, None);
        let mut named = Vec::new();
        for (i, a) in c.args.iter().enumerate() {
            let apos = self.pos(a.span);
            let slot = match a.name.as_deref() {
                None if i == 0 => &mut svg,
                None => return fail(apos, form),
                Some("svg") => &mut svg,
                Some("invert") => &mut invert,
                Some("round") => &mut round,
                Some(_) => {
                    named.push(a);
                    continue;
                }
            };
            if slot.is_some() {
                let what = a.name.as_deref().unwrap_or("svg");
                return fail(apos, format!("mask(): '{what}' is given twice"));
            }
            *slot = Some(a);
        }
        let tpl = match (svg, round) {
            (Some(_), Some(r)) => {
                return fail(
                    self.pos(r.span),
                    "mask() takes a drawing or round=, not both",
                );
            }
            (None, None) => return fail(pos, form),
            (None, Some(_)) => {
                if let Some(a) = named.first() {
                    return fail(
                        self.pos(a.span),
                        format!(
                            "mask(round=) draws nothing, so it takes no value '{}'; it takes round and invert",
                            a.name.as_deref().unwrap_or_default()
                        ),
                    );
                }
                None
            }
            (Some(first), None) => Some(self.template_of("mask()", first, &named, form)?),
        };
        let round = self.arg_at(c, round.map(|a| &a.value))?;
        self.wanted(&round, "mask", "round", Want::Num)?;
        let invert = self.arg_at(c, invert.map(|a| &a.value))?;
        if let Some((n, at)) = &invert
            && let Some(kind) = self.kind(n)
            && kind != Kind::Bool
        {
            return fail(
                *at,
                format!(
                    "mask: invert must be true or false, got {}",
                    super::value::a(kind)
                ),
            );
        }
        Ok(Op::Mask(Box::new(MaskDef {
            tpl,
            round,
            invert,
            pos,
        })))
    }

    /// A value of an operation that is known to be of another kind is an error now, not at a
    /// frame.
    fn wanted(&self, v: &Option<(Node, Pos)>, op: &str, name: &str, want: Want) -> R<()> {
        let Some((n, at)) = v else { return Ok(()) };
        let Some(kind) = self.kind(n) else {
            return Ok(());
        };
        let ok = match want {
            Want::Num => matches!(kind, Kind::Number | Kind::Bool),
            Want::Text => kind == Kind::Text,
            Want::List2 | Want::List4 => kind == Kind::List,
            Want::NumOrList2 | Want::NumOrList3 => {
                matches!(kind, Kind::Number | Kind::Bool | Kind::List)
            }
            Want::Points => kind == Kind::List,
        };
        if ok {
            return Ok(());
        }
        fail(
            *at,
            format!(
                "{op}: {name} must be {}, got {}",
                want.form(),
                super::value::a(kind)
            ),
        )
    }

    /// The drawing of `draw()` or `mask()`: `first` holds its text or path, `named` the values
    /// its template sees.
    fn template_of(
        &mut self,
        call: &str,
        first: &Arg,
        named: &[&Arg],
        form: &str,
    ) -> R<(Template, Vec<(u32, Node)>)> {
        let ExprKind::Str(text) = &first.value.kind else {
            return fail(self.pos(first.span), form);
        };
        let mut names = Vec::new();
        for a in named {
            let apos = self.pos(a.span);
            let Some(name) = &a.name else {
                return fail(apos, form);
            };
            self.check_name(name, apos, "value")?;
            if names.iter().any(|(n, _, _)| n == name) {
                return fail(apos, format!("{call}: '{name}' is given twice"));
            }
            let n = self.expr(&a.value)?;
            names.push((name.clone(), apos, n));
        }
        let inline = text.trim_start().starts_with('<');
        let (source, file) = if inline {
            let map = literal_map(self.src, first.value.span, text);
            let source = Source {
                text: text.clone(),
                map,
                file: self.names[self.file as usize].clone(),
            };
            (source, self.file)
        } else {
            let Some(content) = self.files.drawings.get(text) else {
                return fail(
                    self.pos(first.value.span),
                    format!("the drawing file '{text}' is not loaded"),
                );
            };
            let file = match self.names.iter().position(|n| n.as_deref() == Some(text)) {
                Some(i) => i as u16,
                None => {
                    self.names.push(Some(text.clone()));
                    (self.names.len() - 1) as u16
                }
            };
            let source = Source {
                text: content.clone(),
                map: TextMap::plain(content, Span::new(1, 1)),
                file: Some(text.clone()),
            };
            (source, file)
        };
        // Inside the template a named value hides a parameter or local of the same name
        // (`draw("card.svg", title=upper(title))`).
        let mut slots = Vec::new();
        let mut hidden = Vec::new();
        for (name, apos, n) in names {
            hidden.push((name.clone(), self.scope.get(&name).copied()));
            let slot = self.bind(&name, apos, What::Name, self.kind(&n));
            slots.push((slot, n));
        }
        let outer = self.file;
        let tpl = self.template(source, file);
        self.file = outer;
        for (name, old) in hidden {
            match old {
                Some(slot) => self.scope.insert(name, slot),
                None => self.scope.remove(&name),
            };
        }
        let tpl = tpl?;
        for (slot, _) in &slots {
            let s = &self.slots[*slot as usize];
            if !s.used {
                return fail(s.pos, format!("the drawing does not use '{}'", s.name));
            }
        }
        Ok((tpl, slots))
    }

    fn template(&mut self, source: Source, file: u16) -> R<Template> {
        self.file = file;
        let pieces = template::parse(&source.text, &source.map).map_err(|e| self.lang(e))?;
        let nodes = self.pieces(&pieces)?;
        Ok(Template {
            source: Arc::new(source),
            file,
            nodes,
        })
    }

    fn lang(&self, e: LangError) -> Box<Fail> {
        Fail::at(self.pos(e.span), e.message)
    }

    fn pieces(&mut self, pieces: &[Piece]) -> R<Vec<TNode>> {
        let mut out = Vec::with_capacity(pieces.len());
        for p in pieces {
            out.push(match p {
                Piece::Text { from, to } => TNode::Text(*from, *to),
                Piece::Brace { brace, at } => TNode::Brace(*brace, *at),
                Piece::Put { expr, at } => TNode::Put(self.expr(expr)?, *at),
                Piece::If {
                    cond, then, other, ..
                } => TNode::If {
                    cond: self.expr(cond)?,
                    then: self.pieces(then)?,
                    other: self.pieces(other)?,
                },
                Piece::For {
                    index,
                    item,
                    list,
                    body,
                    ..
                } => {
                    let list = self.expr(list)?;
                    let mut bound = Vec::new();
                    for (name, span) in index.iter().chain(std::iter::once(item)) {
                        let pos = self.pos(*span);
                        self.check_name(name, pos, "loop")?;
                        if self.scope.contains_key(name) {
                            return fail(
                                pos,
                                format!("'{name}' is already a name here; give the loop variable another name"),
                            );
                        }
                        bound.push(self.bind(name, pos, What::Loop, None));
                    }
                    let body = self.pieces(body);
                    for slot in &bound {
                        let name = self.slots[*slot as usize].name.clone();
                        self.scope.remove(&name);
                    }
                    let (index, item) = match bound[..] {
                        [i, x] => (Some(i), x),
                        [x] => (None, x),
                        _ => return fail(self.pos(Span::default()), "internal: loop names"),
                    };
                    TNode::For {
                        index,
                        item,
                        list,
                        body: body?,
                    }
                }
            });
        }
        Ok(out)
    }

    /// A value.
    pub(crate) fn expr(&mut self, e: &Expr) -> R<Node> {
        let pos = self.pos(e.span);
        let k = match &e.kind {
            ExprKind::Num { text, unit } => literal_num(text, unit.as_deref(), pos)?,
            ExprKind::Clock(c) => match parse_clock(c) {
                Ok(t) => K::Const(V::Num(t.as_secs_f64())),
                Err(m) => return fail(pos, m),
            },
            ExprKind::Str(s) => K::Const(V::Text(s.as_str().into())),
            ExprKind::Bool(b) => K::Const(V::Bool(*b)),
            ExprKind::Ident(name) => self.name(name, pos)?,
            ExprKind::Member { name, field } => self.member(name, field, pos)?,
            ExprKind::List(items) => {
                if items.len() > MAX_LIST {
                    return fail(pos, format!("list longer than {MAX_LIST} items"));
                }
                K::List(items.iter().map(|x| self.expr(x)).collect::<R<Vec<_>>>()?)
            }
            ExprKind::Neg(x) => K::Neg(Box::new(self.expr(x)?)),
            ExprKind::Not(x) => K::Not(Box::new(self.expr(x)?)),
            ExprKind::Binary { op, lhs, rhs } => {
                K::Bin(*op, Box::new(self.expr(lhs)?), Box::new(self.expr(rhs)?))
            }
            ExprKind::Call(c) => self.call(c)?,
            ExprKind::Pipe { op, .. } => {
                return fail(
                    self.pos(op.span),
                    "'|' gives operations to layers; a value cannot be piped",
                );
            }
        };
        Ok(Node { k, pos })
    }

    fn name(&mut self, name: &str, pos: Pos) -> R<K> {
        if let Some(param) = &self.default_of {
            if TIMED.contains(&name) {
                return fail(
                    pos,
                    format!(
                        "the default of '{param}' cannot use '{name}': defaults are computed once, before the first frame"
                    ),
                );
            }
            if self.later.contains_key(name) {
                return fail(
                    pos,
                    format!("the default of '{param}' cannot use the local '{name}'"),
                );
            }
        }
        if self.clips.contains(name)
            && (self.scope.get(name))
                .is_none_or(|&s| self.slots[s as usize].kind == Some(Kind::Clip))
        {
            return fail(
                pos,
                format!(
                    "'{name}' is shown as a layer, so it is a clip, not a value: a parameter is either"
                ),
            );
        }
        match name {
            "t" => return Ok(K::T),
            "dur" => return Ok(K::Dur),
            "p" => return Ok(K::P),
            "frame" => return Ok(K::Frame),
            "fps" => return Ok(K::Fps),
            "w" => return Ok(K::W),
            "h" => return Ok(K::H),
            "pi" => return Ok(K::Const(V::Num(std::f64::consts::PI))),
            "picture" => {
                return fail(
                    pos,
                    "'picture' is a layer, not a value: write it on a line of its own",
                );
            }
            _ => {}
        }
        if let Some(&slot) = self.scope.get(name) {
            let s = &mut self.slots[slot as usize];
            if s.kind == Some(Kind::Follow) {
                return fail(pos, format!("'{name}' is a follow: {}", value::FOLLOW_READ));
            }
            s.used = true;
            s.plain.get_or_insert(pos);
            return Ok(K::Var(slot));
        }
        if let Some(at) = self.later.get(name) {
            return fail(
                pos,
                format!("'{name}' is used before it is set (line {at})"),
            );
        }
        let candidates: Vec<&str> = self
            .scope
            .keys()
            .map(String::as_str)
            .chain(BUILTIN.iter().copied())
            .collect();
        if funcs::names().any(|f| f == name) {
            return fail(
                pos,
                format!("unknown name '{name}' ('{name}' is a function: call it as {name}(...))"),
            );
        }
        fail(
            pos,
            format!("unknown name '{name}'{}", hint(name, candidates)),
        )
    }

    /// `name.field`: a member of a parameter given a follow, which this makes its kind.
    fn member(&mut self, name: &str, field: &str, pos: Pos) -> R<K> {
        let what = format!("{name}.{field}");
        if let Some(param) = &self.default_of {
            return fail(
                pos,
                format!(
                    "the default of '{param}' cannot read {what}: defaults are computed once, before the first frame"
                ),
            );
        }
        let Some(&slot) = self.scope.get(name) else {
            let which = if BUILTIN.contains(&name) || self.later.contains_key(name) {
                format!("'{name}' is not a parameter")
            } else {
                format!("unknown name '{name}' in {what}")
            };
            return fail(
                pos,
                format!("{which}: members are read of a parameter given a follow"),
            );
        };
        let Some(m) = Member::of(field) else {
            return fail(
                pos,
                format!("a follow has no member '{field}': {}", value::FOLLOW_READ),
            );
        };
        let s = &mut self.slots[slot as usize];
        if s.what != What::Param {
            return fail(
                pos,
                format!(
                    "'{name}' is not a parameter: members are read of a parameter given a follow"
                ),
            );
        }
        match s.kind {
            None | Some(Kind::Follow) => {}
            Some(k) => {
                return fail(
                    pos,
                    format!(
                        "'{name}' has a default ({}), so it is not a follow: a parameter read as {what} has no default",
                        value::a(k)
                    ),
                );
            }
        }
        if let Some(at) = s.plain {
            return fail(
                at,
                format!(
                    "'{name}' is read as {what} (line {}), so it is a follow: {}",
                    pos.span.line,
                    value::FOLLOW_READ
                ),
            );
        }
        s.kind = Some(Kind::Follow);
        s.used = true;
        Ok(K::Member(slot, m))
    }

    fn call(&mut self, c: &Call) -> R<K> {
        let pos = self.pos(c.span);
        match c.name.as_str() {
            "if" => {
                let args = self.args(c, &SPECIAL[0])?;
                let mut it = args.into_iter().flatten();
                return match (it.next(), it.next(), it.next()) {
                    (Some(a), Some(b), Some(d)) => Ok(K::If(Box::new([a, b, d]))),
                    _ => fail(pos, "if() takes a condition and two values"),
                };
            }
            "image" => {
                let given = self.given(c, &SPECIAL[1])?;
                let (path, span) = literal(given[0], "image()", "the file name", pos)?;
                return match self.files.images.get(&path) {
                    Some(f) => {
                        if !self.images.contains(f) {
                            self.images.push(f.clone());
                        }
                        Ok(K::Const(V::Image(Arc::new(f.clone()))))
                    }
                    None => fail(self.pos(span), format!("the image '{path}' is not loaded")),
                };
            }
            "font" => {
                let given = self.given(c, &SPECIAL[2])?;
                let r = font_ref(&given, pos)?;
                return match self.files.fonts.get(&r.0.key()) {
                    Some(f) => {
                        if !self.fonts.contains(f) {
                            self.fonts.push(f.clone());
                        }
                        Ok(K::Const(V::Font(Arc::new(f.clone()))))
                    }
                    None => fail(
                        self.pos(r.1),
                        format!("the font '{}' is not loaded", r.0.key()),
                    ),
                };
            }
            "picture" | "draw" | "fill" => {
                return fail(
                    pos,
                    format!("{}(…) makes a layer: write it on a line of its own", c.name),
                );
            }
            _ => {}
        }
        let Some((sig, f)) = funcs::find(&c.name) else {
            if OPS.iter().any(|s| s.name == c.name) {
                return fail(
                    pos,
                    format!(
                        "{}(…) is an operation on a layer: picture | {}(…)",
                        c.name, c.name
                    ),
                );
            }
            if self.scope.contains_key(&c.name) {
                return fail(pos, format!("'{}' is a value, not a function", c.name));
            }
            return fail(
                pos,
                format!(
                    "unknown function '{}'{}",
                    c.name,
                    hint(&c.name, funcs::names())
                ),
            );
        };
        if f.measures() && self.default_of.is_some() {
            return fail(
                pos,
                format!(
                    "a default cannot measure text with {}(): defaults are computed without fonts",
                    c.name
                ),
            );
        }
        if sig.many {
            if let Some(a) = c.args.iter().find(|a| a.name.is_some()) {
                return fail(
                    self.pos(a.span),
                    format!("{}() takes its values by position", c.name),
                );
            }
            if c.args.len() < sig.required {
                return fail(pos, format!("{}() needs at least one value", c.name));
            }
            let args = c
                .args
                .iter()
                .map(|a| self.expr(&a.value))
                .collect::<R<Vec<_>>>()?;
            return Ok(K::Many(*f, args));
        }
        let args = self.args(c, sig)?;
        if matches!(f, Func::Ease(_)) && args[1].is_some() != args[2].is_some() {
            return fail(
                pos,
                format!("{}() takes a progress x, or x, from and to", c.name),
            );
        }
        Ok(K::Call(*f, args))
    }

    /// The arguments of `c` in the order of `sig`, unchecked values.
    fn given<'e>(&self, c: &'e Call, sig: &Sig) -> R<Vec<Option<&'e Expr>>> {
        let mut out: Vec<Option<&Expr>> = vec![None; sig.params.len()];
        let mut positional = 0;
        for a in &c.args {
            let pos = self.pos(a.span);
            let at = match &a.name {
                None => {
                    if positional >= sig.params.len() {
                        return fail(
                            pos,
                            format!(
                                "{}() takes at most {} argument{}, got {}",
                                sig.name,
                                sig.params.len(),
                                if sig.params.len() == 1 { "" } else { "s" },
                                c.args.len()
                            ),
                        );
                    }
                    positional += 1;
                    positional - 1
                }
                Some(n) => match sig.params.iter().position(|p| p == n) {
                    Some(i) => i,
                    None => {
                        return fail(
                            pos,
                            format!(
                                "{}() has no argument '{n}'{}; it takes {}",
                                sig.name,
                                hint(n, sig.params.iter().copied()),
                                sig.params.join(", ")
                            ),
                        );
                    }
                },
            };
            if out[at].is_some() {
                return fail(
                    pos,
                    format!("{}(): '{}' is given twice", sig.name, sig.params[at]),
                );
            }
            out[at] = Some(&a.value);
        }
        if let Some(missing) = out[..sig.required].iter().position(Option::is_none) {
            return fail(
                self.pos(c.span),
                format!(
                    "{}() needs the argument '{}'",
                    sig.name, sig.params[missing]
                ),
            );
        }
        Ok(out)
    }

    /// The arguments of `c` in the order of `sig`, compiled.
    fn args(&mut self, c: &Call, sig: &Sig) -> R<Vec<Option<Node>>> {
        let given = self.given(c, sig)?;
        given
            .into_iter()
            .map(|e| e.map(|e| self.expr(e)).transpose())
            .collect()
    }

    /// The kind of a value, when it is known without computing it.
    pub(crate) fn kind(&self, n: &Node) -> Option<Kind> {
        match &n.k {
            K::Const(v) => Some(v.kind()),
            K::Frames(_) | K::T | K::Dur | K::P | K::Frame | K::Fps | K::W | K::H | K::Neg(_) => {
                Some(Kind::Number)
            }
            K::Var(s) => self.slots[*s as usize].kind,
            K::Member(_, Member::Seen) => Some(Kind::Bool),
            K::Member(..) => Some(Kind::Number),
            K::List(_) => Some(Kind::List),
            K::Not(_) => Some(Kind::Bool),
            K::Bin(op, a, b) => match op {
                BinOp::Add => match (self.kind(a), self.kind(b)) {
                    (Some(Kind::Text), _) | (_, Some(Kind::Text)) => Some(Kind::Text),
                    (Some(Kind::Number | Kind::Bool), Some(Kind::Number | Kind::Bool)) => {
                        Some(Kind::Number)
                    }
                    _ => None,
                },
                BinOp::Sub | BinOp::Mul | BinOp::Div => Some(Kind::Number),
                _ => Some(Kind::Bool),
            },
            K::If(abc) => {
                let (x, y) = (self.kind(&abc[1]), self.kind(&abc[2]));
                if x == y { x } else { None }
            }
            K::Call(f, args) => match f {
                Func::Slice => args[0].as_ref().and_then(|a| self.kind(a)),
                _ => funcs::FUNCS
                    .iter()
                    .find(|(_, g)| g == f)
                    .and_then(|(s, _)| s.result),
            },
            K::Many(f, _) => funcs::FUNCS
                .iter()
                .find(|(_, g)| g == f)
                .and_then(|(s, _)| s.result),
        }
    }
}

/// The work of one frame: its operations on pixels within their limit.
fn work(items: &[Item]) -> R<()> {
    let mut treated = 0;
    for item in items {
        let Item::Layer(l) = item else { continue };
        for op in &l.ops {
            let pos = match op {
                Op::Treat(_, _, pos) => *pos,
                Op::Mask(m) => m.pos,
                Op::Opacity(_) | Op::Grade(_) | Op::Lut(..) => continue,
            };
            treated += 1;
            if treated > limits::TREATMENTS {
                return fail(
                    pos,
                    format!(
                        "an effect has at most {} operations on pixels (all but opacity, grade and lut), each may cost a pass over the frame",
                        limits::TREATMENTS
                    ),
                );
            }
        }
    }
    Ok(())
}

/// "Did you mean", only for candidates that keep more than half of the word (no `h` for `b`, no
/// `lut` for `blur`).
pub(crate) fn hint<'c>(word: &str, candidates: impl IntoIterator<Item = &'c str>) -> String {
    let list: Vec<&str> = candidates
        .into_iter()
        .filter(|c| 2 * crate::error::edit_distance(word, c) < word.chars().count())
        .collect();
    suggest(word, list)
}

/// The name a line shows as a layer (`picture`, a clip parameter, `from`, `to`), maybe with
/// operations; `None` for other lines.
pub(crate) fn shown_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Pipe { base, .. } => shown_name(base),
        ExprKind::Ident(n) if n != "picture" => Some(n),
        _ => None,
    }
}

/// Whether `e` is a layer: `picture`, `draw(…)` or `fill(…)`, maybe with operations.
fn layer_head(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Pipe { base, .. } => layer_head(base),
        ExprKind::Ident(n) if n == "picture" => Some("picture"),
        ExprKind::Call(c) if matches!(c.name.as_str(), "picture" | "draw" | "fill") => {
            Some(&c.name)
        }
        _ => None,
    }
}

/// A number literal: times are seconds.
fn literal_num(text: &str, unit: Option<&str>, pos: Pos) -> R<K> {
    let Ok(n) = text.parse::<f64>() else {
        return fail(pos, format!("invalid number '{text}'"));
    };
    Ok(K::Const(V::Num(match unit {
        None | Some("s" | "db") => n,
        Some("ms") => n / 1000.0,
        Some("min" | "m") => n * 60.0,
        Some("%") => n / 100.0,
        Some("f") => {
            if text.contains('.') {
                return fail(
                    pos,
                    format!("frame counts must be whole numbers, got '{text}f'"),
                );
            }
            return Ok(K::Frames(n));
        }
        Some(other) => {
            return fail(
                pos,
                format!("unknown unit '{other}' (use s, ms, f (frames), min or %)"),
            );
        }
    })))
}

/// A literal text argument: the files of a definition are known without running it.
fn literal(e: Option<&Expr>, call: &str, what: &str, pos: Pos) -> R<(String, Span)> {
    match e {
        Some(Expr {
            kind: ExprKind::Str(s),
            span,
        }) => Ok((s.clone(), *span)),
        Some(other) => fail(
            Pos {
                file: pos.file,
                span: other.span,
            },
            format!("{call} needs {what} as a literal text, e.g. \"name.ext\""),
        ),
        None => fail(pos, format!("{call} needs {what}")),
    }
}

/// `font("x.ttf", face=…)` as a reference, from its literal arguments.
fn font_ref(given: &[Option<&Expr>], pos: Pos) -> R<(FontRef, Span)> {
    let (path, span) = literal(given[0], "font()", "the font file", pos)?;
    let face = match given[1] {
        None => None,
        Some(Expr {
            kind: ExprKind::Str(s),
            ..
        }) => Some(FaceChoice::Name(s.clone())),
        Some(Expr {
            kind: ExprKind::Num { text, unit: None },
            span,
        }) => match text.parse::<u32>() {
            Ok(n) => Some(FaceChoice::Index(n)),
            Err(_) => {
                return fail(
                    Pos {
                        file: pos.file,
                        span: *span,
                    },
                    "face= is a whole number from 0 or a style name",
                );
            }
        },
        Some(other) => {
            return fail(
                Pos {
                    file: pos.file,
                    span: other.span,
                },
                "face= must be a literal: a whole number from 0 or a style name like \"Medium\"",
            );
        }
    };
    Ok((FontRef { path, face }, span))
}

/// The files a tree names (for [`super::files_of`]): `refs` collects them.
pub(crate) fn collect(e: &Expr, refs: &mut super::FileRefs) -> Result<(), LangError> {
    let pos = Pos::default();
    let lang = |f: Box<Fail>| LangError::new(f.pos.span, f.msg);
    match &e.kind {
        ExprKind::Call(c) => {
            match c.name.as_str() {
                "image" => {
                    let sig = &SPECIAL[1];
                    let given = given_of(c, sig).map_err(lang)?;
                    let (path, _) =
                        literal(given[0], "image()", "the file name", pos).map_err(lang)?;
                    refs.images.insert(path);
                }
                "font" => {
                    let sig = &SPECIAL[2];
                    let given = given_of(c, sig).map_err(lang)?;
                    let (r, _) = font_ref(&given, pos).map_err(lang)?;
                    refs.fonts.insert(r.key(), r);
                }
                _ => {}
            }
            for a in &c.args {
                collect(&a.value, refs)?;
            }
        }
        ExprKind::Pipe { base, op } => {
            collect(base, refs)?;
            for a in &op.args {
                collect(&a.value, refs)?;
            }
        }
        ExprKind::List(items) => {
            for x in items {
                collect(x, refs)?;
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect(lhs, refs)?;
            collect(rhs, refs)?;
        }
        ExprKind::Neg(x) | ExprKind::Not(x) => collect(x, refs)?,
        _ => {}
    }
    Ok(())
}

/// The file a `| lut(…)` names, its arguments read as the compiler reads them (for
/// [`super::files_of`]).
pub(crate) fn lut_of(c: &Call) -> Result<Option<String>, LangError> {
    let lang = |f: Box<Fail>| LangError::new(f.pos.span, f.msg);
    let Some(sig) = OPS.iter().find(|s| s.name == "lut") else {
        return Ok(None);
    };
    let given = given_of(c, sig).map_err(lang)?;
    let (path, _) = literal(given[0], "lut()", "the .cube file", Pos::default()).map_err(lang)?;
    Ok(Some(path))
}

/// [`Compiler::given`] without a compiler.
fn given_of<'e>(c: &'e Call, sig: &Sig) -> R<Vec<Option<&'e Expr>>> {
    let files = Files::default();
    Compiler::new("", &files, None).given(c, sig)
}
