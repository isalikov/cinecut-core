//! The compiled form of a definition: names resolved to slots, functions to [`Func`], files to
//! their values, every node with its place.

use super::funcs::Func;
use super::text::TextMap;
use super::value::V;
use super::{Kind, Param};
use crate::ast::{BinOp, Span};
use cinecut_model::fx::{ImageFile, LutFile};
use cinecut_model::text::FontFile;
use std::sync::Arc;

/// A place: a file of the effect (0: the definition, or the drawing of `Effect::drawing`) and a
/// line:col in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Pos {
    pub file: u16,
    pub span: Span,
}

#[derive(Debug)]
pub(crate) struct Node {
    pub k: K,
    pub pos: Pos,
}

#[derive(Debug)]
pub(crate) enum K {
    Const(V),
    /// `10f`: frames at the stage's rate.
    Frames(f64),
    Var(u32),
    T,
    Dur,
    P,
    Frame,
    Fps,
    W,
    H,
    List(Vec<Node>),
    Neg(Box<Node>),
    Not(Box<Node>),
    /// `and` and `or` stop early.
    Bin(BinOp, Box<Node>, Box<Node>),
    /// Only the chosen side is evaluated.
    If(Box<[Node; 3]>),
    /// Arguments in parameter order; `None`: not given.
    Call(Func, Vec<Option<Node>>),
    /// Values by position.
    Many(Func, Vec<Node>),
    /// A member of the follow in a slot, at the frame.
    Member(u32, Member),
}

/// What a follow gives at a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Member {
    X,
    Y,
    W,
    H,
    Seen,
}

impl Member {
    pub(crate) fn of(field: &str) -> Option<Member> {
        Some(match field {
            "x" => Member::X,
            "y" => Member::Y,
            "w" => Member::W,
            "h" => Member::H,
            "seen" => Member::Seen,
            _ => return None,
        })
    }
}

/// A line of the body, in order.
#[derive(Debug)]
pub(crate) enum Item {
    Local(u32, Node),
    Layer(LayerDef),
}

#[derive(Debug)]
pub(crate) struct LayerDef {
    pub src: Src,
    pub ops: Vec<Op>,
    pub pos: Pos,
}

#[derive(Debug)]
pub(crate) enum Src {
    /// A picture: 0 the clip's own, `i` the clip `Inner::inputs[i - 1]`.
    Picture(usize),
    Draw {
        tpl: Template,
        /// The named values of `draw(…)`, set before the template runs.
        names: Vec<(u32, Node)>,
    },
    Fill(Node),
}

/// Operations, each value with the place of its argument.
#[derive(Debug)]
pub(crate) enum Op {
    Opacity((Node, Pos)),
    /// The values of `compile::GRADE`, in its order.
    Grade(Box<[Option<(Node, Pos)>; 12]>),
    Lut(Arc<LutFile>, Option<(Node, Pos)>),
    /// An operation on the pixels of a layer: its values in the order of its parameters, and
    /// the place of the call.
    Treat(Treat, Vec<Option<(Node, Pos)>>, Pos),
    Mask(Box<MaskDef>),
}

/// The operations of [`Op::Treat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Treat {
    Transform,
    Blend,
    Blur,
    Sharpen,
    Pixelate,
    Vignette,
    Grain,
    Shift,
}

/// `mask(svg, name=value…, invert=)` or `mask(round=, invert=)`.
#[derive(Debug)]
pub(crate) struct MaskDef {
    /// The drawing, with its named values (set before the template runs).
    pub tpl: Option<(Template, Vec<(u32, Node)>)>,
    pub round: Option<(Node, Pos)>,
    pub invert: Option<(Node, Pos)>,
    pub pos: Pos,
}

/// The text of a template and where its bytes stand, for `Drawn::locate`.
#[derive(Debug, PartialEq)]
pub(crate) struct Source {
    pub text: String,
    pub map: TextMap,
    pub file: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Template {
    pub source: Arc<Source>,
    /// Its file, as in [`Pos::file`].
    pub file: u16,
    pub nodes: Vec<TNode>,
}

#[derive(Debug)]
pub(crate) enum TNode {
    /// Bytes of the template, as they are.
    Text(usize, usize),
    /// `{{` or `}}` at a byte of the template.
    Brace(char, usize),
    /// `{expr}`; the place is that of the `{`.
    Put(Node, Span),
    For {
        index: Option<u32>,
        item: u32,
        list: Node,
        body: Vec<TNode>,
    },
    If {
        cond: Node,
        then: Vec<TNode>,
        other: Vec<TNode>,
    },
}

/// A compiled effect.
#[derive(Debug)]
pub(crate) struct Inner {
    pub name: String,
    pub params: Vec<Param>,
    pub defaults: Vec<Option<Node>>,
    pub kinds: Vec<Option<Kind>>,
    pub items: Vec<Item>,
    /// Slots for parameters (first), locals, named values and loop variables.
    pub slots: usize,
    pub uses_picture: bool,
    /// The clips it shows besides its own picture (clip parameters, `from`, `to`), in order of
    /// first use as a layer.
    pub inputs: Vec<String>,
    /// It shows `from` or `to`: a transition.
    pub transition: bool,
    /// File names by [`Pos::file`]; `None`: the definition itself.
    pub files: Vec<Option<String>>,
    /// The pictures and fonts its `image()` and `font()` name, each once.
    pub images: Vec<ImageFile>,
    pub fonts: Vec<FontFile>,
    /// The LUT files of its `lut()` operations, each once, in order of first use.
    pub luts: Vec<LutFile>,
}
