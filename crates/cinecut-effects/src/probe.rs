//! A second reading of a drawing, for what the renderer itself would not tell.
//!
//! The probe is the drawing's text with an id on every element that has none, naming the byte
//! where the element starts (`__cc<byte>`): what `usvg` resolved can then be traced back to the
//! element it came from, for errors the first reading could not place (`draw::place`).
//!
//! It also reads patterns in objectBoundingBox units (the default) in user units, so that the
//! parse converts nothing. `usvg` turns such a tile into user units with
//! `NonZeroRect::bbox_transform`, which panics when the tile has no width or height in single
//! precision at its place: a pattern on a shape of 1e-5 units at x=100, a tile of 1e-7 of its
//! shape. With the boxes of the probe, the same arithmetic finds such a tile first, and the
//! drawing is refused at the shape instead.

use crate::check::Rewrite;
use crate::draw::Fault;
use resvg::tiny_skia::{NonZeroRect, Rect};
use resvg::usvg;
use resvg::usvg::roxmltree::{Document, Node};
use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;
use usvg::filtra_types::Primitive;

const PLANTED: &str = "__cc";
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
/// How many `href` links a pattern's attributes are followed through.
const LINKS: usize = 32;

/// The byte of the drawing that an id planted by [`text`] stands for.
pub(crate) fn planted(id: &str) -> Option<usize> {
    id.strip_prefix(PLANTED)?.parse().ok()
}

/// The byte of the element with id `id`: where it starts for an id the probe planted, its `id`
/// attribute for one written in `svg`.
pub(crate) fn element(svg: &str, id: &str) -> Option<usize> {
    if id.is_empty() {
        return None;
    }
    planted(id)
        .or_else(|| (svg.find(&format!("id=\"{id}\""))).or_else(|| svg.find(&format!("id='{id}'"))))
}

/// The patterns of `doc` whose tiles are in objectBoundingBox units, with their ids.
pub(crate) fn bbox_patterns<'a, 'i>(doc: &'a Document<'i>) -> Vec<(Node<'a, 'i>, &'a str)> {
    (doc.descendants())
        .filter(|n| is_svg(n, "pattern"))
        .filter(|n| units(doc, *n, "patternUnits") != Some("userSpaceOnUse"))
        .filter_map(|n| Some((n, n.attribute("id").filter(|id| !id.is_empty())?)))
        .collect()
}

/// An SVG element named `name` (written without a namespace, as the check allows, or in SVG's).
fn is_svg(n: &Node, name: &str) -> bool {
    n.is_element()
        && n.tag_name().name() == name
        && matches!(n.tag_name().namespace(), None | Some(SVG_NS))
}

/// The pattern element `n` and the patterns its `href` leads to, as `usvg` follows them.
fn chain<'a, 'i>(doc: &'a Document<'i>, n: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    let mut out = vec![n];
    let mut at = n;
    while out.len() < LINKS {
        let link = (at.attribute((XLINK_NS, "href")))
            .or_else(|| at.attribute("href"))
            .and_then(|h| h.trim().strip_prefix('#'));
        let Some(next) = link.and_then(|id| {
            doc.descendants()
                .find(|d| d.is_element() && d.attribute("id") == Some(id))
        }) else {
            break;
        };
        if !is_svg(&next, "pattern") || out.contains(&next) {
            break;
        }
        out.push(next);
        at = next;
    }
    out
}

/// A units attribute of a pattern, from the first pattern of its chain that has a valid one.
fn units<'a>(doc: &'a Document, n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    chain(doc, n).into_iter().find_map(|p| {
        p.attribute(name)
            .filter(|v| matches!(*v, "userSpaceOnUse" | "objectBoundingBox"))
    })
}

/// The probe's text: `doc` with the check's `rewrites`, an id on every element without one and
/// the patterns `bbox` in user units, their percentages as the fractions they stand for. `None`
/// when the changes would overlap (they do not, for a drawing the check passed).
pub(crate) fn text(doc: &Document, rewrites: &[Rewrite], bbox: &[(Node, &str)]) -> Option<String> {
    let svg = doc.input_text();
    let mut inserts: BTreeMap<usize, String> = BTreeMap::new();
    let mut changes: Vec<Rewrite> = rewrites.to_vec();
    for n in doc.descendants().filter(|n| n.is_element()) {
        let start = n.range().start;
        let after_name = start
            + 1
            + svg[start + 1..]
                .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
                .unwrap_or(0);
        if n.attribute("id").is_none() {
            inserts
                .entry(after_name)
                .or_default()
                .push_str(&format!(" id=\"{PLANTED}{start}\""));
        }
        if !bbox.iter().any(|(p, _)| *p == n) {
            continue;
        }
        let mut set = |name: &str, value: String| match n.attributes().find(|a| a.name() == name) {
            Some(a) => changes.push(Rewrite {
                start: a.range_value().start,
                end: a.range_value().end,
                text: value,
            }),
            None => inserts
                .entry(after_name)
                .or_default()
                .push_str(&format!(" {name}=\"{value}\"")),
        };
        set("patternUnits", "userSpaceOnUse".into());
        set("patternContentUnits", "userSpaceOnUse".into());
        for name in ["x", "y", "width", "height"] {
            // The first valid length of the chain, read as `usvg` reads a percentage in
            // objectBoundingBox units: the number as f32, divided by 100.
            let length = chain(doc, n).into_iter().find_map(|p| {
                p.attribute(name)
                    .and_then(|v| svgtypes::Length::from_str(v).ok())
            });
            if let Some(l) = length.filter(|l| l.unit == svgtypes::LengthUnit::Percent) {
                set(name, format!("{}", f64::from(l.number as f32 / 100.0)));
            }
        }
    }
    changes.extend(inserts.into_iter().map(|(at, text)| Rewrite {
        start: at,
        end: at,
        text,
    }));
    changes.sort_by_key(|r| (r.start, r.end));
    let overlap = changes.windows(2).any(|w| w[1].start < w[0].end);
    (!overlap).then(|| crate::check::rewritten(svg, &changes))
}

/// Refuses a pattern tile that `usvg` could not convert to user units (see the module), at the
/// shape it fills. `tree`: the probe's; `ids`: the patterns in objectBoundingBox units; `svg`:
/// the drawing.
pub(crate) fn tiles(tree: &usvg::Tree, ids: &[&str], svg: &str) -> Result<(), Fault> {
    let mut walk = Tiles {
        ids: ids.iter().copied().collect(),
        svg,
        seen: HashSet::new(),
    };
    walk.group(tree.root(), None)
}

struct Tiles<'a> {
    ids: HashSet<&'a str>,
    svg: &'a str,
    /// Patterns whose content was walked.
    seen: HashSet<String>,
}

impl Tiles<'_> {
    /// `text`: inside the outlines of a text, whose paints use the text's box. Clip paths are
    /// left out: their paints are never converted (nor drawn).
    fn group(&mut self, g: &usvg::Group, text: Option<(&str, Rect)>) -> Result<(), Fault> {
        let mut mask = g.mask();
        while let Some(m) = mask {
            self.group(m.root(), None)?;
            mask = m.mask();
        }
        for f in g.filters() {
            for node in f.nodes() {
                if let Primitive::Image(root) = &node.primitive {
                    self.group(root, None)?;
                }
            }
        }
        for node in g.children() {
            match node {
                usvg::Node::Group(g) => self.group(g, text)?,
                usvg::Node::Path(p) => {
                    let (id, bbox) =
                        text.map_or((p.id(), p.bounding_box()), |(id, b)| (id, Some(b)));
                    self.paints(
                        id,
                        [p.fill().map(|f| f.paint()), p.stroke().map(|s| s.paint())],
                        bbox,
                    )?;
                }
                usvg::Node::Text(t) => {
                    let bbox = t.bounding_box();
                    for span in t.chunks().iter().flat_map(|c| c.spans()) {
                        let d = span.decoration();
                        let styles = [d.underline(), d.overline(), d.line_through()];
                        let paints = [
                            span.fill().map(|f| f.paint()),
                            span.stroke().map(|s| s.paint()),
                        ]
                        .into_iter()
                        .chain(styles.into_iter().flatten().flat_map(|s| {
                            [s.fill().map(|f| f.paint()), s.stroke().map(|s| s.paint())]
                        }));
                        for paint in paints.flatten() {
                            self.paints(t.id(), [Some(paint), None], Some(bbox))?;
                        }
                    }
                    self.group(t.flattened(), Some((t.id(), bbox)))?;
                }
                usvg::Node::Image(i) => {
                    if let usvg::ImageKind::SVG(tree) = i.kind() {
                        self.group(tree.root(), None)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn paints(
        &mut self,
        id: &str,
        paints: [Option<&usvg::Paint>; 2],
        bbox: Option<Rect>,
    ) -> Result<(), Fault> {
        for paint in paints.into_iter().flatten() {
            let usvg::Paint::Pattern(p) = paint else {
                continue;
            };
            if self.ids.contains(p.id())
                && let Some(b) = bbox.and_then(|b| b.to_non_zero_rect())
            {
                self.tile(id, p, b)?;
            }
            if self.seen.insert(p.id().to_string()) {
                self.group(p.root(), None)?;
            }
        }
        Ok(())
    }

    /// The tile of pattern `p` on the shape `id` whose box is `b`, as `bbox_transform` computes
    /// it. A tile within a factor of two of having no width or height there is refused too, so
    /// that the probe's own rounding cannot let one through.
    fn tile(&self, id: &str, p: &usvg::Pattern, b: NonZeroRect) -> Result<(), Fault> {
        let r = p.rect();
        let x = r.x() * b.width() + b.x();
        let y = r.y() * b.height() + b.y();
        let w = r.width() * b.width();
        let h = r.height() * b.height();
        let fits = |w: f32, h: f32| NonZeroRect::from_xywh(x, y, w, h).is_some();
        if fits(w, h) && fits(w / 2.0, h / 2.0) {
            return Ok(());
        }
        let name = p.id();
        let message = if [x, y, w, h].iter().all(|v| v.is_finite()) {
            format!(
                "the tile of pattern #{name} on this shape would be {w:.1e} x {h:.1e} units at \
                 ({x}, {y}), too small to be placed so far from 0, and the SVG renderer cannot \
                 draw that: make the shape larger, or the pattern's width and height"
            )
        } else {
            format!(
                "the tile of pattern #{name} on this shape would be too large to place: give the \
                 pattern a smaller x, y, width and height"
            )
        };
        Err(Fault {
            byte: element(self.svg, id),
            message,
        })
    }
}
