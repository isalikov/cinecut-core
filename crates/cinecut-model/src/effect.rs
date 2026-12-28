//! Drawings and effects as a project stores them: definitions with every text they need, their
//! uses on clips, and the drawn sources Cinecut makes. The model only: compiling and evaluating
//! them is `cinecut_lang::fx`, drawing them the renderer.
//!
//! An effect belongs to its clip, not to the material: its clock (`t`, `p`, `frame`) runs from the
//! clip's first frame over the clip's length. `Clip::split` keeps that clock in both halves
//! (`EffectPart`), so a split stays render-identical; a trim, roll, slip or speed change restarts
//! it (`Clip::restart_effects`). A drawn source is different: its clock is its source time, so it
//! follows trims like footage does.

use crate::fx::{FollowArg, FxValue, ImageFile, LutFile};
use crate::text::FontFile;
use crate::time::Time;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Effects one clip may have.
pub const MAX_CLIP_EFFECTS: usize = 8;
/// Effect definitions one project may have.
pub const MAX_EFFECTS: usize = 500;
/// Drawn assets one project may have; they do not count towards `validate::MAX_ASSETS`.
pub const MAX_DRAWINGS: usize = 2_000;
/// Longest definition source or drawing template, in bytes.
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
/// Longest text value given to an effect or drawing, in bytes.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Most items in a list value.
pub const MAX_LIST_ITEMS: usize = 2_000;
/// Clips one effect may show besides `picture` (`from` and `to` count): each is a decoder.
pub const MAX_EFFECT_INPUTS: usize = 4;
/// Clips one clip may show through all its effects and theirs, nested ones included.
pub const MAX_CLIP_INPUTS: usize = 8;
/// How deep shown clips may nest: a clip shows a clip whose effect shows a clip, and so on.
pub const MAX_INPUT_DEPTH: usize = 3;

/// An effect definition, kept in the project with every text it needs, so that a changed or lost
/// file never changes an old film. Images, fonts and LUTs stay files with fingerprints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectDef {
    /// `effect name(…) { … }` as written.
    pub source: String,
    /// Texts of the template files it draws, by the path written in the source.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drawings: BTreeMap<String, String>,
    /// By the path written in the source.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, ImageFile>,
    /// By the path written in the source, followed by ` face=…` when a face is named (the
    /// language's `FontRef::key`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fonts: BTreeMap<String, FontFile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub luts: BTreeMap<String, LutFile>,
}

impl EffectDef {
    /// A definition that names no files.
    pub fn new(source: impl Into<String>) -> EffectDef {
        EffectDef {
            source: source.into(),
            drawings: BTreeMap::new(),
            images: BTreeMap::new(),
            fonts: BTreeMap::new(),
            luts: BTreeMap::new(),
        }
    }
}

/// An effect on a clip, with the arguments it was given.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectUse {
    /// Name of a definition in `Project::effects`.
    pub effect: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, FxValue>,
    /// Set by `Clip::split`: where this part lies on the clock of the clip it was cut from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<EffectPart>,
}

impl EffectUse {
    pub fn new(effect: impl Into<String>, args: BTreeMap<String, FxValue>) -> EffectUse {
        EffectUse {
            effect: effect.into(),
            args,
            part: None,
        }
    }

    /// The use as a Cine-Pipe call on one line, for notes in exports of other formats:
    /// `viewfinder(label="REC", k=0.5)`.
    pub fn call(&self) -> String {
        format!("{}({})", self.effect, args_text(&self.args))
    }
}

/// Arguments as Cine-Pipe writes them: `name=value, ...` on one line.
pub fn args_text(args: &BTreeMap<String, FxValue>) -> String {
    let args: Vec<String> = (args.iter())
        .map(|(k, v)| format!("{k}={}", written(v)))
        .collect();
    args.join(", ")
}

/// A value as Cine-Pipe writes it (texts quoted and escaped, so the result is one line).
fn written(v: &FxValue) -> String {
    let quoted = |s: &str| serde_json::to_string(s).unwrap_or_default();
    match v {
        FxValue::Time(t) => t.short(),
        FxValue::Number(x) => x.to_string(),
        FxValue::Text(s) => quoted(s),
        FxValue::Bool(b) => b.to_string(),
        FxValue::List(items) => {
            let items: Vec<String> = items.iter().map(written).collect();
            format!("[{}]", items.join(", "))
        }
        FxValue::Image(f) => format!("image({})", quoted(&f.path)),
        FxValue::Font(f) => format!("font({})", quoted(&f.path)),
        FxValue::Clip(id) => id.clone(),
        FxValue::Follow(f) => match f.smooth {
            Some(d) => format!("{} | smooth({})", f.name, d.short()),
            None => f.name.clone(),
        },
    }
}

/// Where a part of a split clip lies on the clock of the whole clip, so its effects go on as if
/// it had not been split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectPart {
    /// Timeline time of the whole clip before this part.
    pub offset: Time,
    /// Timeline length of the whole clip: the effect's `dur`.
    pub total: Time,
}

/// What a drawn asset shows: an SVG template, or an effect that uses no picture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Drawing {
    pub source: DrawingSource,
    /// The values given to the template or effect.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, FxValue>,
    /// A length given as a time that follows the cut (`dur=end()`, `dur=end(c) - 1s`): after
    /// every edit, clips that show the whole drawing get one of the length it gives then
    /// (`Project::follow_anchors`). Omitted when the length is fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<crate::project::Anchor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DrawingSource {
    /// An SVG template: written inline, or the text of `file` when the drawing was made.
    Svg {
        text: String,
        /// The path written in the script.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        /// The files it names, by the path written in it.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        images: BTreeMap<String, ImageFile>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        fonts: BTreeMap<String, FontFile>,
    },
    /// An effect of the project, drawn without a picture.
    Effect { name: String },
}

impl Drawing {
    /// A short description for messages and exports of other formats: the template's file, or
    /// the effect.
    pub fn label(&self) -> String {
        match &self.source {
            DrawingSource::Svg { file: Some(f), .. } => f.clone(),
            DrawingSource::Svg { file: None, .. } => "inline SVG".into(),
            DrawingSource::Effect { name } => format!("effect {name}"),
        }
    }

    /// The effect it draws, if any.
    pub fn effect(&self) -> Option<&str> {
        match &self.source {
            DrawingSource::Effect { name } => Some(name),
            DrawingSource::Svg { .. } => None,
        }
    }
}

/// The definitions `names` need: exactly those named. A definition never uses another effect
/// (effects are combined on the clip, `clip | a() | b()`), so redefining an effect changes only
/// the paints that name it. Unknown names are left out; validation reports them.
pub fn needed<'a>(
    effects: &BTreeMap<String, EffectDef>,
    names: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, EffectDef> {
    (names.into_iter())
        .filter_map(|n| effects.get_key_value(n))
        .map(|(k, d)| (k.clone(), d.clone()))
        .collect()
}

/// What kind of file a drawing or an effect names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileKind {
    Image,
    Font,
    Lut,
}

/// A file a drawing, an effect or the arguments given to one name, as it was when chosen.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NamedFile {
    /// Who names it: a drawn asset (its template and arguments), a clip (the arguments of its
    /// effects) or an effect definition.
    pub object: String,
    pub kind: FileKind,
    /// Canonical path.
    pub path: String,
    /// Content fingerprint when it was chosen.
    pub fingerprint: String,
    /// The face's name, for a font.
    pub name: Option<String>,
}

/// The files the render of `p` reads to draw: those named by the drawn clips and the clips with
/// effects that it shows (`Project::shown_clips`), by the effects of transitions, and by every
/// definition they need. Each once per object.
pub fn named_files(p: &crate::project::Project) -> Vec<NamedFile> {
    let shown = p.shown_clips();
    let mut out: BTreeSet<NamedFile> = BTreeSet::new();
    let mut names: BTreeSet<&str> = BTreeSet::new();
    let mut drawn: BTreeSet<&str> = BTreeSet::new();
    for u in p.transition_effects() {
        names.insert(&u.effect);
        values("transition", u.args.values(), &mut out);
    }
    for c in shown.iter().filter_map(|id| p.clips.get(*id)) {
        for u in &c.fx {
            names.insert(&u.effect);
            values(&c.id, u.args.values(), &mut out);
        }
        if let Some((id, a)) = p.assets.get_key_value(&c.asset)
            && a.is_drawn()
        {
            drawn.insert(id);
        }
    }
    let file = |object: &str, kind, path: &str, fingerprint: &str, name: Option<&str>| NamedFile {
        object: object.to_string(),
        kind,
        path: path.to_string(),
        fingerprint: fingerprint.to_string(),
        name: name.map(str::to_string),
    };
    for id in drawn {
        let Some(d) = p.assets.get(id).and_then(|a| a.drawing.as_deref()) else {
            continue;
        };
        values(id, d.args.values(), &mut out);
        match &d.source {
            DrawingSource::Svg { images, fonts, .. } => {
                out.extend(
                    images
                        .values()
                        .map(|f| file(id, FileKind::Image, &f.path, &f.fingerprint, None)),
                );
                out.extend(
                    fonts
                        .values()
                        .map(|f| file(id, FileKind::Font, &f.path, &f.fingerprint, Some(&f.name))),
                );
            }
            DrawingSource::Effect { name } => {
                names.insert(name);
            }
        }
    }
    for (name, def) in needed(&p.effects, names) {
        out.extend(
            def.images
                .values()
                .map(|f| file(&name, FileKind::Image, &f.path, &f.fingerprint, None)),
        );
        out.extend(def.fonts.values().map(|f| {
            file(
                &name,
                FileKind::Font,
                &f.path,
                &f.fingerprint,
                Some(&f.name),
            )
        }));
        out.extend(
            def.luts
                .values()
                .map(|f| file(&name, FileKind::Lut, &f.path, &f.fingerprint, None)),
        );
    }
    out.into_iter().collect()
}

/// The image and font files among values (inside lists too).
fn values<'v>(
    object: &str,
    vs: impl IntoIterator<Item = &'v FxValue>,
    out: &mut BTreeSet<NamedFile>,
) {
    for v in vs {
        let (kind, path, fingerprint, name) = match v {
            FxValue::Image(f) => (FileKind::Image, &f.path, &f.fingerprint, None),
            FxValue::Font(f) => (
                FileKind::Font,
                &f.path,
                &f.fingerprint,
                Some(f.name.clone()),
            ),
            FxValue::List(items) => {
                values(object, items, out);
                continue;
            }
            _ => continue,
        };
        out.insert(NamedFile {
            object: object.to_string(),
            kind,
            path: path.clone(),
            fingerprint: fingerprint.clone(),
            name,
        });
    }
}

/// What is wrong with a value given to an effect or drawing, if anything.
pub fn bad_value(v: &FxValue) -> Option<String> {
    match v {
        FxValue::Number(x) if !x.is_finite() => Some(format!("the number {x} is not finite")),
        FxValue::Text(s) if s.len() > MAX_TEXT_BYTES => Some(format!(
            "a text of {} bytes is longer than {MAX_TEXT_BYTES}",
            s.len()
        )),
        FxValue::List(items) if items.len() > MAX_LIST_ITEMS => Some(format!(
            "a list of {} items is longer than {MAX_LIST_ITEMS}",
            items.len()
        )),
        FxValue::List(items) => items.iter().find_map(bad_value),
        FxValue::Clip(id) if id.is_empty() => Some("a clip without a name".into()),
        FxValue::Follow(f) if f.name.is_empty() => Some("a follow without a name".into()),
        FxValue::Follow(FollowArg {
            smooth: Some(d), ..
        }) if d.0 <= 0 || *d > crate::follow::MAX_SMOOTH => Some(format!(
            "smooth({}) is outside 0..{}",
            d.short(),
            crate::follow::MAX_SMOOTH.short()
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_needed_are_exactly_those_named() {
        let mut fx = BTreeMap::new();
        fx.insert(
            "a".to_string(),
            EffectDef::new("effect a() {\n  picture | b(x=1)\n}"),
        );
        fx.insert("b".to_string(), EffectDef::new("effect b(x) { picture }"));
        fx.insert("c".to_string(), EffectDef::new("effect c() { picture }"));
        let names = |m: BTreeMap<String, EffectDef>| m.into_keys().collect::<Vec<_>>();
        assert_eq!(names(needed(&fx, ["a"])), ["a"], "a word is not a use");
        assert_eq!(names(needed(&fx, ["c", "a", "c"])), ["a", "c"]);
        assert!(needed(&fx, ["nope"]).is_empty());
    }

    #[test]
    fn values_beyond_the_limits_are_named() {
        assert!(bad_value(&FxValue::Number(1.5)).is_none());
        assert!(bad_value(&FxValue::Number(f64::NAN)).is_some());
        let long = FxValue::Text("x".repeat(MAX_TEXT_BYTES + 1));
        assert!(bad_value(&long).unwrap().contains("65536"));
        let nested = FxValue::List(vec![FxValue::List(vec![FxValue::Number(f64::INFINITY)])]);
        assert!(bad_value(&nested).is_some());
        let many = FxValue::List(vec![FxValue::Bool(true); MAX_LIST_ITEMS + 1]);
        assert!(bad_value(&many).unwrap().contains("2000"));
    }

    #[test]
    fn drawings_and_uses_are_written_only_with_what_is_set() {
        let d = Drawing {
            source: DrawingSource::Svg {
                text: "<svg/>".into(),
                file: None,
                images: BTreeMap::new(),
                fonts: BTreeMap::new(),
            },
            args: BTreeMap::new(),
            follows: None,
        };
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(json, r#"{"source":{"type":"svg","text":"<svg/>"}}"#);
        assert_eq!(serde_json::from_str::<Drawing>(&json).unwrap(), d);
        let e = Drawing {
            source: DrawingSource::Effect {
                name: "card".into(),
            },
            args: [("title".to_string(), FxValue::Text("Day two".into()))].into(),
            follows: None,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(
            json,
            r#"{"source":{"type":"effect","name":"card"},"args":{"title":{"type":"text","value":"Day two"}}}"#
        );
        assert_eq!(serde_json::from_str::<Drawing>(&json).unwrap(), e);
        assert_eq!(
            (d.label(), e.label()),
            ("inline SVG".into(), "effect card".into())
        );
        let u = EffectUse::new("card", BTreeMap::new());
        assert_eq!(serde_json::to_string(&u).unwrap(), r#"{"effect":"card"}"#);
        let def = EffectDef::new("effect card() { picture }");
        assert_eq!(
            serde_json::to_string(&def).unwrap(),
            r#"{"source":"effect card() { picture }"}"#
        );
    }
}
