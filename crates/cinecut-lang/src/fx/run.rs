//! Computing a frame: locals in order, then each layer with its operations and drawings. No
//! state between frames, no clock: a frame depends only on the effect, its arguments and the
//! time.

use super::compile::{Fail, R, fail};
use super::funcs::{self, apply, frames_secs};
use super::ir::{
    Inner, Item, K, LayerDef, MaskDef, Member, Node, Op, Pos, Src, TNode, Template, Treat,
};
use super::value::{MAX_TEXT, V, a, num_text, push_escaped};
use super::{
    Blend, Drawn, Layer, LayerKind, LayerOp, Mask, Move, Place, Seg, SourceMap, TextMeasure, limits,
};
use crate::ast::BinOp;
use crate::eval::parse_color;
use cinecut_model::fx::ImageFile;
use cinecut_model::look::{Grade, Lut};
use cinecut_model::text::FontFile;
use cinecut_model::time::Rate;

/// Evaluation steps per frame.
pub(crate) const MAX_STEPS: usize = 200_000;
/// SVG per frame, all drawings together.
pub(crate) const MAX_SVG: usize = 1024 * 1024;

/// What a frame is computed with.
pub(crate) struct Cx<'a> {
    pub fps: Rate,
    pub t: f64,
    pub frame: f64,
    pub p: f64,
    pub dur: f64,
    pub w: f64,
    pub h: f64,
    pub slots: Vec<V>,
    pub steps: usize,
    pub text: Option<&'a dyn TextMeasure>,
    pub svg: usize,
}

impl Cx<'_> {
    pub(crate) fn step(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err(format!(
                "the effect needs more than {MAX_STEPS} evaluation steps for one frame"
            ));
        }
        Ok(())
    }

    pub(crate) fn measure(
        &mut self,
        text: &str,
        size: f64,
        weight: u16,
        font: Option<&FontFile>,
    ) -> Result<f64, String> {
        self.step()?;
        let m = self
            .text
            .ok_or_else(|| "text cannot be measured here".to_string())?;
        funcs::measured(m, text, size, weight, font)
    }

    /// A step at `pos`.
    fn tick(&mut self, pos: Pos) -> R<()> {
        self.step().map_err(|msg| Fail::at(pos, msg))
    }

    pub(crate) fn eval(&mut self, n: &Node) -> R<V> {
        self.tick(n.pos)?;
        let at = |r: Result<V, String>| r.map_err(|msg| Fail::at(n.pos, msg));
        match &n.k {
            K::Const(v) => Ok(v.clone()),
            K::Frames(f) => Ok(V::Num(frames_secs(*f, self))),
            K::Var(s) => Ok(self.slots[*s as usize].clone()),
            K::Member(s, m) => {
                let V::Follow(places) = &self.slots[*s as usize] else {
                    return at(Err(super::value::FOLLOW_READ.into()));
                };
                let place = places.at(self.frame as i64);
                Ok(match m {
                    Member::X => V::Num(place.x),
                    Member::Y => V::Num(place.y),
                    Member::W => V::Num(place.w),
                    Member::H => V::Num(place.h),
                    Member::Seen => V::Bool(place.seen()),
                })
            }
            K::T => Ok(V::Num(self.t)),
            K::Dur => Ok(V::Num(self.dur)),
            K::P => Ok(V::Num(self.p)),
            K::Frame => Ok(V::Num(self.frame)),
            K::Fps => Ok(V::Num(self.fps.as_f64())),
            K::W => Ok(V::Num(self.w)),
            K::H => Ok(V::Num(self.h)),
            K::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(self.eval(x)?);
                }
                at(V::list(out))
            }
            K::Neg(x) => match self.eval(x)? {
                V::Num(v) => Ok(V::Num(-v)),
                V::Bool(b) => Ok(V::Num(-f64::from(u8::from(b)))),
                other => fail(n.pos, format!("cannot negate {}", a(other.kind()))),
            },
            K::Not(x) => match self.eval(x)? {
                V::Bool(b) => Ok(V::Bool(!b)),
                other => fail(
                    n.pos,
                    format!("not takes a boolean, got {}", a(other.kind())),
                ),
            },
            K::Bin(op @ (BinOp::And | BinOp::Or), l, r) => {
                let lhs = self.cond(l, op.symbol())?;
                if lhs == (*op == BinOp::Or) {
                    return Ok(V::Bool(lhs));
                }
                Ok(V::Bool(self.cond(r, op.symbol())?))
            }
            K::Bin(op, l, r) => {
                let (x, y) = (self.eval(l)?, self.eval(r)?);
                at(binary(*op, &x, &y))
            }
            K::If(abc) => {
                let [c, x, y] = &**abc;
                if self.cond(c, "if()")? {
                    self.eval(x)
                } else {
                    self.eval(y)
                }
            }
            K::Call(f, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for x in args {
                    vals.push(match x {
                        Some(x) => Some(self.eval(x)?),
                        None => None,
                    });
                }
                at(apply(*f, &vals, self))
            }
            K::Many(f, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for x in args {
                    vals.push(Some(self.eval(x)?));
                }
                at(apply(*f, &vals, self))
            }
        }
    }

    /// A condition: must be a boolean.
    fn cond(&mut self, n: &Node, what: &str) -> R<bool> {
        match self.eval(n)? {
            V::Bool(b) => Ok(b),
            other => fail(
                n.pos,
                format!(
                    "{what} needs a boolean (a comparison such as x > 0), got {}",
                    a(other.kind())
                ),
            ),
        }
    }

    /// A number; `at`: the place for an error about its kind.
    fn num(&mut self, n: &Node, at: Pos, what: &str) -> R<f64> {
        match self.eval(n)? {
            V::Num(x) => Ok(x),
            V::Bool(b) => Ok(f64::from(u8::from(b))),
            other => fail(
                at,
                format!("{what} must be a number, got {}", a(other.kind())),
            ),
        }
    }

    /// The layers of a frame, bottom first.
    pub(crate) fn frame(&mut self, fx: &Inner) -> R<Vec<Layer>> {
        let mut out = Vec::new();
        for item in &fx.items {
            match item {
                Item::Local(slot, n) => {
                    let v = self.eval(n)?;
                    self.slots[*slot as usize] = v;
                }
                Item::Layer(l) => out.push(self.layer(l, fx)?),
            }
        }
        Ok(out)
    }

    fn layer(&mut self, l: &LayerDef, fx: &Inner) -> R<Layer> {
        self.tick(l.pos)?;
        let kind = match &l.src {
            Src::Picture(i) => LayerKind::Picture(*i),
            Src::Fill(n) => match self.eval(n)? {
                V::Text(s) => match parse_color(&s) {
                    Ok(c) => LayerKind::Fill(c),
                    Err(m) => return fail(n.pos, m),
                },
                other => {
                    return fail(
                        n.pos,
                        format!("fill() takes a colour text, got {}", a(other.kind())),
                    );
                }
            },
            Src::Draw { tpl, names } => {
                for (slot, n) in names {
                    let v = self.eval(n)?;
                    self.slots[*slot as usize] = v;
                }
                LayerKind::Drawing(self.drawing(tpl)?)
            }
        };
        let mut ops = Vec::with_capacity(l.ops.len());
        for op in &l.ops {
            ops.push(self.op(op)?);
        }
        Ok(Layer {
            kind,
            ops,
            place: place(fx, l.pos),
        })
    }

    fn op(&mut self, op: &Op) -> R<LayerOp> {
        Ok(match op {
            Op::Treat(treat, args, _) => self.treat(*treat, args)?,
            Op::Mask(m) => self.mask(m)?,
            Op::Opacity(v) => LayerOp::Opacity(self.unit(v, "opacity")?),
            Op::Grade(values) => {
                let g = self.grade(values)?;
                LayerOp::Grade(g)
            }
            Op::Lut(file, mix) => {
                let mix = match mix {
                    Some(v) => self.unit(v, "mix")?,
                    None => 1.0,
                };
                LayerOp::Lut(Lut {
                    path: file.path.clone(),
                    fingerprint: file.fingerprint.clone(),
                    mix,
                })
            }
        })
    }

    /// An operation on pixels at this frame, every value checked.
    fn treat(&mut self, treat: Treat, args: &[Option<(Node, Pos)>]) -> R<LayerOp> {
        let arg = |i: usize| args.get(i).and_then(Option::as_ref);
        let side = self.w.max(self.h);
        let radius = limits::RADIUS_OF_FRAME * side;
        let quarter = format!(
            " ({} of the frame's larger side)",
            num_text(limits::RADIUS_OF_FRAME)
        );
        Ok(match treat {
            Treat::Transform => {
                let op = "transform";
                let mut m = Move::default();
                if let Some(v) = arg(0) {
                    m.scale = self.numbers(v, op, "scale", "a number or (x, y)", true)?;
                    for s in m.scale {
                        self.check(v, op, "scale", s, -limits::SCALE, limits::SCALE, "")?;
                    }
                }
                if let Some(v) = arg(1) {
                    let p: [f64; 2] = self.numbers(v, op, "pos", "(x, y)", false)?;
                    for x in p {
                        self.check(v, op, "pos", x, -limits::POS, limits::POS, "")?;
                    }
                    m.pos = Some(p);
                }
                if let Some(v) = arg(2) {
                    m.rotate = self.number(v, op, "rotate")?;
                }
                if let Some(v) = arg(3) {
                    m.crop = self.numbers(v, op, "crop", "(left, top, right, bottom)", false)?;
                    for c in &mut m.crop {
                        *c = self.check(v, op, "crop", *c, 0.0, 1.0, "")?;
                    }
                }
                if let Some(v) = arg(4) {
                    let x = self.number(v, op, "opacity")?;
                    m.opacity = self.check(v, op, "opacity", x, 0.0, 1.0, "")?;
                }
                LayerOp::Transform(m)
            }
            Treat::Blend => {
                let Some((n, at)) = arg(0) else {
                    return fail(Pos::default(), "blend() needs the argument 'mode'");
                };
                match self.eval(n)? {
                    V::Text(s) => match Blend::parse(&s) {
                        Some(b) => LayerOp::Blend(b),
                        None => {
                            let names = Blend::ALL.map(Blend::name);
                            return fail(
                                *at,
                                format!(
                                    "blend: unknown mode '{s}'{}; modes: {}",
                                    super::compile::hint(&s, names.iter().copied()),
                                    names.join(", ")
                                ),
                            );
                        }
                    },
                    other => {
                        return fail(
                            *at,
                            format!(
                                "blend: mode must be a text such as \"screen\", got {}",
                                a(other.kind())
                            ),
                        );
                    }
                }
            }
            Treat::Blur => LayerOp::Blur(match arg(0) {
                Some(v) => self.ranged(v, "blur", "radius", 0.0, radius, &quarter)?,
                None => 0.0,
            }),
            Treat::Sharpen => {
                let amount = match arg(0) {
                    Some(v) => self.ranged(v, "sharpen", "amount", 0.0, limits::SHARPEN, "")?,
                    None => 0.0,
                };
                let radius = match arg(1) {
                    Some(v) => self.ranged(v, "sharpen", "radius", 0.0, radius, &quarter)?,
                    None => 1.0,
                };
                LayerOp::Sharpen { amount, radius }
            }
            Treat::Pixelate => LayerOp::Pixelate(match arg(0) {
                Some(v) => self.ranged(
                    v,
                    "pixelate",
                    "size",
                    0.0,
                    side,
                    " (the frame's larger side)",
                )?,
                None => 0.0,
            }),
            Treat::Vignette => {
                let amount = match arg(0) {
                    Some(v) => self.ranged(v, "vignette", "amount", 0.0, 1.0, "")?,
                    None => 0.5,
                };
                let size = match arg(1) {
                    Some(v) => self.ranged(v, "vignette", "size", 0.0, 1.0, "")?,
                    None => 0.5,
                };
                LayerOp::Vignette { amount, size }
            }
            Treat::Grain => {
                let amount = match arg(0) {
                    Some(v) => self.ranged(v, "grain", "amount", 0.0, 1.0, "")?,
                    None => 0.0,
                };
                let size = match arg(1) {
                    Some(v) => {
                        self.ranged(v, "grain", "size", 1.0, side, " (the frame's larger side)")?
                    }
                    None => 1.0,
                };
                // New grain on every frame unless a seed says otherwise.
                let seed = match arg(2) {
                    Some(v) => self.number(v, "grain", "seed")?,
                    None => self.frame,
                };
                LayerOp::Grain { amount, size, seed }
            }
            Treat::Shift => {
                let mut out = [[0.0; 2]; 3];
                for (i, name) in ["r", "g", "b"].into_iter().enumerate() {
                    if let Some(v) = arg(i) {
                        let [x, y] = self.numbers(v, "shift", name, "(x, y)", false)?;
                        let what = |side: &str| format!(" (the frame's {side})");
                        out[i] = [
                            self.check(v, "shift", name, x, -self.w, self.w, &what("width"))?,
                            self.check(v, "shift", name, y, -self.h, self.h, &what("height"))?,
                        ];
                    }
                }
                LayerOp::Shift(out)
            }
        })
    }

    /// `mask(…)` at this frame.
    fn mask(&mut self, m: &MaskDef) -> R<LayerOp> {
        let invert = match &m.invert {
            Some((n, at)) => match self.eval(n)? {
                V::Bool(b) => b,
                other => {
                    return fail(
                        *at,
                        format!(
                            "mask: invert must be true or false, got {}",
                            a(other.kind())
                        ),
                    );
                }
            },
            None => false,
        };
        let mask = match (&m.tpl, &m.round) {
            (Some((tpl, names)), _) => {
                for (slot, n) in names {
                    let v = self.eval(n)?;
                    self.slots[*slot as usize] = v;
                }
                Mask::Drawing {
                    drawn: self.drawing(tpl)?,
                    invert,
                }
            }
            (None, Some(v)) => {
                let side = self.w.max(self.h);
                Mask::Round {
                    radius: self.ranged(
                        v,
                        "mask",
                        "round",
                        0.0,
                        side,
                        " (the frame's larger side)",
                    )?,
                    invert,
                }
            }
            (None, None) => return fail(m.pos, "mask() needs a drawing or round="),
        };
        Ok(LayerOp::Mask(mask))
    }

    /// A number given to an operation.
    fn number(&mut self, (n, at): &(Node, Pos), op: &str, name: &str) -> R<f64> {
        match self.eval(n)? {
            V::Num(x) => Ok(x),
            V::Bool(b) => Ok(f64::from(u8::from(b))),
            other => fail(
                *at,
                format!("{op}: {name} must be a number, got {}", a(other.kind())),
            ),
        }
    }

    /// A number given to an operation, in `lo..=hi`.
    fn ranged(
        &mut self,
        v: &(Node, Pos),
        op: &str,
        name: &str,
        lo: f64,
        hi: f64,
        why: &str,
    ) -> R<f64> {
        let x = self.number(v, op, name)?;
        self.check(v, op, name, x, lo, hi, why)
    }

    /// `x` in `lo..=hi`; rounding error just outside it is clamped. `why`: what the limit is.
    #[allow(clippy::too_many_arguments)]
    fn check(
        &self,
        (_, at): &(Node, Pos),
        op: &str,
        name: &str,
        x: f64,
        lo: f64,
        hi: f64,
        why: &str,
    ) -> R<f64> {
        if x.is_finite() && x >= lo - 1e-9 && x <= hi + 1e-9 {
            return Ok(x.clamp(lo, hi));
        }
        fail(
            *at,
            format!(
                "{op}: {name} {} is outside {}..{}{why}",
                num_text(x),
                num_text(lo),
                num_text(hi)
            ),
        )
    }

    /// `N` numbers from a list of `N`; `one`: or one number for all of them.
    fn numbers<const N: usize>(
        &mut self,
        (n, at): &(Node, Pos),
        op: &str,
        name: &str,
        form: &str,
        one: bool,
    ) -> R<[f64; N]> {
        let wrong = |got: String| Fail::at(*at, format!("{op}: {name} must be {form}, got {got}"));
        match self.eval(n)? {
            V::Num(x) if one => Ok([x; N]),
            V::List(items) if items.len() == N => {
                let mut out = [0.0; N];
                for (o, item) in out.iter_mut().zip(items.iter()) {
                    *o = match item {
                        V::Num(x) => *x,
                        other => return Err(wrong(format!("a list with {}", a(other.kind())))),
                    };
                }
                Ok(out)
            }
            V::List(items) => Err(wrong(format!("a list of {}", items.len()))),
            other => Err(wrong(a(other.kind()).to_string())),
        }
    }

    /// The grade of `grade(...)` on a layer at this frame, every value checked.
    fn grade(&mut self, values: &[Option<(Node, Pos)>; 12]) -> R<Grade> {
        let mut g = Grade::default();
        let at = |name: &str| {
            super::compile::GRADE
                .iter()
                .position(|n| *n == name)
                .and_then(|i| values[i].as_ref())
        };
        let numbers = [
            &mut g.exposure,
            &mut g.contrast,
            &mut g.saturation,
            &mut g.temp,
            &mut g.tint,
        ];
        for (slot, v) in numbers.into_iter().zip(values.iter()) {
            if let Some((n, at)) = v {
                *slot = self.num(n, *at, "a grade value")?;
            }
        }
        for (i, name) in [(5, "lift"), (6, "gamma"), (7, "gain")] {
            if let Some(v) = &values[i] {
                let rgb = self.numbers::<3>(v, "grade", name, "a number or (r, g, b)", true)?;
                match name {
                    "lift" => g.lift = rgb,
                    "gamma" => g.gamma = rgb,
                    _ => g.gain = rgb,
                }
            }
        }
        for (i, name) in [
            (8, "curve"),
            (9, "curve_r"),
            (10, "curve_g"),
            (11, "curve_b"),
        ] {
            if let Some(v) = &values[i] {
                let points = self.points(v, name)?;
                match i {
                    8 => g.curve = points,
                    9 => g.curve_r = points,
                    10 => g.curve_g = points,
                    _ => g.curve_b = points,
                }
            }
        }
        if let Some((name, v, range)) = g.invalid() {
            return fail(
                at(name).map(|v| v.1).unwrap_or_default(),
                format!(
                    "grade: {name} {} is outside {range}",
                    super::value::num_text(v)
                ),
            );
        }
        if let Some((name, msg)) = g.fault() {
            return fail(
                at(name).map(|v| v.1).unwrap_or_default(),
                format!("grade: {msg}"),
            );
        }
        Ok(g)
    }

    /// Points `[(x, y), ...]` of a curve.
    fn points(&mut self, (n, at): &(Node, Pos), name: &str) -> R<Vec<[f64; 2]>> {
        let wrong = |got: String| {
            Fail::at(
                *at,
                format!("grade: {name} must be points [(x, y), ...], got {got}"),
            )
        };
        let items = match self.eval(n)? {
            V::List(items) => items,
            other => return Err(wrong(a(other.kind()).to_string())),
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items.iter() {
            match item {
                V::List(p) if p.len() == 2 => match (&p[0], &p[1]) {
                    (V::Num(x), V::Num(y)) => out.push([*x, *y]),
                    _ => return Err(wrong("a point that is not two numbers".into())),
                },
                other => return Err(wrong(format!("a list with {}", a(other.kind())))),
            }
        }
        Ok(out)
    }

    /// A number in 0..1 (rounding error just outside it is clamped).
    fn unit(&mut self, (n, at): &(Node, Pos), what: &str) -> R<f64> {
        let v = self.num(n, *at, what)?;
        if !(-1e-9..=1.0 + 1e-9).contains(&v) {
            return fail(
                *at,
                format!("{what} must be 0..1, got {}", super::value::num_text(v)),
            );
        }
        Ok(v.clamp(0.0, 1.0))
    }

    fn drawing(&mut self, tpl: &Template) -> R<Drawn> {
        let mut d = Draft::default();
        self.nodes(&tpl.nodes, tpl, &mut d)?;
        self.svg += d.svg.len();
        Ok(Drawn {
            svg: d.svg,
            images: d.images,
            fonts: d.fonts,
            map: SourceMap {
                source: Some(tpl.source.clone()),
                segs: d.segs,
            },
        })
    }

    fn nodes(&mut self, nodes: &[TNode], tpl: &Template, d: &mut Draft) -> R<()> {
        for n in nodes {
            match n {
                TNode::Text(from, to) => {
                    d.segs.push((d.svg.len(), Seg::Text(*from)));
                    d.svg
                        .push_str(tpl.source.text.get(*from..*to).unwrap_or(""));
                }
                TNode::Brace(c, at) => {
                    d.segs.push((d.svg.len(), Seg::Text(*at)));
                    d.svg.push(*c);
                }
                TNode::Put(x, at) => {
                    let v = self.eval(x)?;
                    d.segs.push((d.svg.len(), Seg::Put(*at)));
                    match &v {
                        V::Image(f) => {
                            if !d.images.contains(f) {
                                d.images.push((**f).clone());
                            }
                        }
                        V::Font(f) => {
                            if !d.fonts.contains(f) {
                                d.fonts.push((**f).clone());
                            }
                        }
                        V::List(_) => {
                            return fail(
                                x.pos,
                                "a list cannot be put into a drawing: join(list, sep) makes a text, {for x in list}…{end} repeats a part",
                            );
                        }
                        _ => {}
                    }
                    let text = v.to_text().map_err(|msg| Fail::at(x.pos, msg))?;
                    push_escaped(&mut d.svg, &text);
                }
                TNode::For {
                    index,
                    item,
                    list,
                    body,
                } => {
                    let items = match self.eval(list)? {
                        V::List(items) => items,
                        other => {
                            return fail(
                                list.pos,
                                format!(
                                    "{{for}} needs a list, got {} (words(s), chars(s), lines(s) and range(n) make lists)",
                                    a(other.kind())
                                ),
                            );
                        }
                    };
                    for (i, x) in items.iter().enumerate() {
                        // Each round costs a step, also with a body that computes nothing.
                        self.tick(list.pos)?;
                        if let Some(slot) = index {
                            self.slots[*slot as usize] = V::Num(i as f64);
                        }
                        self.slots[*item as usize] = x.clone();
                        self.nodes(body, tpl, d)?;
                    }
                }
                TNode::If { cond, then, other } => {
                    let branch = if self.cond(cond, "{if}")? {
                        then
                    } else {
                        other
                    };
                    self.nodes(branch, tpl, d)?;
                }
            }
            if self.svg + d.svg.len() > MAX_SVG {
                let at = match n {
                    TNode::Put(x, _) => x.pos,
                    TNode::For { list, .. } => list.pos,
                    TNode::If { cond, .. } => cond.pos,
                    TNode::Text(at, _) | TNode::Brace(_, at) => Pos {
                        file: tpl.file,
                        span: tpl.source.map.span(&tpl.source.text, *at),
                    },
                };
                return fail(
                    at,
                    format!("the drawings of this frame are larger than {MAX_SVG} bytes"),
                );
            }
        }
        Ok(())
    }
}

/// A drawing being written.
#[derive(Default)]
struct Draft {
    svg: String,
    segs: Vec<(usize, Seg)>,
    images: Vec<ImageFile>,
    fonts: Vec<FontFile>,
}

pub(crate) fn place(fx: &Inner, pos: Pos) -> Place {
    Place {
        file: fx.files.get(pos.file as usize).cloned().flatten(),
        span: pos.span,
    }
}

/// `a op b` for arithmetic and comparisons.
fn binary(op: BinOp, x: &V, y: &V) -> Result<V, String> {
    let n = |v: &V| match v {
        V::Num(n) => Some(*n),
        V::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    let finite = |v: f64| {
        if v.is_finite() {
            Ok(V::Num(v))
        } else {
            Err("the result is not a finite number".to_string())
        }
    };
    match op {
        BinOp::Add if matches!(x, V::Text(_)) || matches!(y, V::Text(_)) => {
            for v in [x, y] {
                if matches!(v, V::List(_) | V::Image(_) | V::Font(_)) {
                    return Err(format!(
                        "'+' cannot join {} to a text{}",
                        a(v.kind()),
                        if matches!(v, V::List(_)) {
                            " (join(list, sep) makes a text)"
                        } else {
                            " (put it into the drawing with {name})"
                        }
                    ));
                }
            }
            let (p, q) = (x.to_text()?, y.to_text()?);
            if p.len() + q.len() > MAX_TEXT {
                return Err(format!("text longer than {MAX_TEXT} bytes"));
            }
            Ok(V::Text((p + &q).into()))
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
            let (Some(p), Some(q)) = (n(x), n(y)) else {
                return Err(format!(
                    "'{}' cannot combine {} and {}",
                    op.symbol(),
                    a(x.kind()),
                    a(y.kind())
                ));
            };
            match op {
                BinOp::Add => finite(p + q),
                BinOp::Sub => finite(p - q),
                BinOp::Mul => finite(p * q),
                _ if q == 0.0 => Err("division by zero".into()),
                _ => finite(p / q),
            }
        }
        BinOp::Eq | BinOp::Ne => {
            if x.kind() != y.kind() {
                return Err(format!(
                    "'{}' compares values of one kind, not {} and {}",
                    op.symbol(),
                    a(x.kind()),
                    a(y.kind())
                ));
            }
            Ok(V::Bool((x == y) == (op == BinOp::Eq)))
        }
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let (V::Num(p), V::Num(q)) = (x, y) else {
                return Err(format!(
                    "'{}' compares numbers, not {} and {}",
                    op.symbol(),
                    a(x.kind()),
                    a(y.kind())
                ));
            };
            Ok(V::Bool(match op {
                BinOp::Lt => p < q,
                BinOp::Le => p <= q,
                BinOp::Gt => p > q,
                _ => p >= q,
            }))
        }
        BinOp::And | BinOp::Or => Err("internal: and/or".into()),
    }
}
