//! Following an object in scripts (D67): `face = follow(src, box=, at=, from=, to=)`, which runs
//! the tracker through the host and keeps what it finds in the project, `face | smooth(d)`, and
//! the checks of an effect given a follow.

use super::{Args, ClipVal, Ev, Val};
use crate::ast::Span;
use crate::error::LangError;
use cinecut_model::effect::EffectUse;
use cinecut_model::follow::{self, Follow, FollowBox};
use cinecut_model::fx::FxValue;
use cinecut_model::project::Clip;
use cinecut_model::time::Time;
use std::collections::BTreeMap;

impl Ev<'_> {
    /// `follow(src, box=(x, y, w, h), at=, from=, to=)`: an object followed through the source
    /// of `src` (an asset, a clip, or a follow whose definition it changes) over `from`-`to` of
    /// source time, from the boxes given (centre and size as fractions of the upright picture,
    /// each on the frame shown at its `at`). A definition the project already has keeps its
    /// places.
    pub(super) fn follow(&mut self, a: Args, bind: Option<&str>) -> Result<Val, LangError> {
        a.check(1, &["src", "box", "at", "from", "to"])?;
        let (src, ssp) = a.req(0, "src")?;
        // A clip's frames are labelled first by their time in the clip (watch, D67).
        let clip_of = match &src {
            Val::Clip(ClipVal { clip, .. }) => Some(clip.clone()),
            _ => None,
        };
        let (asset, from, to, mut boxes, own) = match &src {
            Val::Asset(id) => (id.clone(), None, None, Vec::new(), None),
            Val::Clip(ClipVal { clip, .. }) => (
                clip.asset.clone(),
                Some(clip.src_in),
                Some(clip.src_out),
                Vec::new(),
                None,
            ),
            Val::Follow(name, None) => {
                let f = &self.p.follows[name];
                (
                    f.asset.clone(),
                    Some(f.from),
                    Some(f.to),
                    f.boxes.clone(),
                    Some(name.clone()),
                )
            }
            other => {
                return Err(LangError::new(
                    ssp,
                    format!(
                        "follow() follows the picture of an asset, a clip or a follow, got a {}",
                        match other {
                            Val::Follow(..) => "smoothed follow (smooth it where it is used)",
                            other => other.kind(),
                        }
                    ),
                ));
            }
        };
        let Some(name) = bind.map(str::to_string).or(own) else {
            return Err(LangError::new(
                a.span,
                "follow() needs a name to keep what it finds: face = follow(…)",
            ));
        };
        if self.taken(&name) && !self.p.follows.contains_key(&name) {
            return Err(LangError::new(
                a.span,
                format!(
                    "'{name}' already names something else; choose another name or del(\"{name}\") first"
                ),
            ));
        }
        let a_ = self.asset(&asset).clone();
        if a_.is_picture() || a_.is_drawn() || a_.media.video.is_none() {
            let why = if a_.is_picture() {
                "is a picture, which does not move"
            } else if a_.is_drawn() {
                "is drawn by Cinecut, which knows where everything in it is"
            } else {
                "has no picture"
            };
            return Err(LangError::new(
                ssp,
                format!("'{asset}' {why}: follow() follows footage"),
            ));
        }
        let time = |ev: &Self, key: &str, given: Option<Time>| -> Result<Time, LangError> {
            match a.kw(key) {
                Some((v, sp)) => ev.to_time(&v, sp, key),
                None => given.ok_or_else(|| {
                    LangError::new(
                        a.span,
                        format!(
                            "follow() of an asset needs from= and to=, the stretch of its source time to follow (at most {})",
                            follow::MAX_LEN
                        ),
                    )
                }),
            }
        };
        let (from, to) = (time(self, "from", from)?, time(self, "to", to)?);
        let len = a_.video_duration();
        let range_at = a.kw("to").or(a.kw("from")).map_or(a.span, |x| x.1);
        if from.is_negative() || to <= from || to > len {
            return Err(LangError::new(
                range_at,
                format!("from={from} to={to} is not a stretch of '{asset}', which runs 0-{len}"),
            ));
        }
        if to.saturating_sub(from) > follow::MAX_LEN {
            return Err(LangError::new(
                range_at,
                format!(
                    "{from}-{to} is longer than {}: follow it in parts, one follow for each",
                    follow::MAX_LEN
                ),
            ));
        }
        match (a.kw("box"), a.kw("at")) {
            (Some((bv, bsp)), Some((tv, tsp))) => {
                let rect = self.follow_box(&bv, bsp)?;
                let at = self.to_time(&tv, tsp, "at")?;
                if at < from || at >= to {
                    let fps = self.p.settings.fps;
                    let hint = (clip_of.as_ref())
                        .filter(|c| at < fps.frames_to_time(c.frames(fps)))
                        .map(|c| {
                            format!(
                                "; {at} into the clip shows source {} (watch target=<clip> gives both: the time into the clip after +, the source time below it)",
                                c.pace(fps).picture_src(at)
                            )
                        })
                        .unwrap_or_default();
                    return Err(LangError::new(
                        tsp,
                        format!(
                            "at={at} lies outside {from}-{to}: at is source time, like trim{hint}"
                        ),
                    ));
                }
                boxes.retain(|b| b.at != at);
                let k = boxes.partition_point(|b| b.at < at);
                boxes.insert(k, FollowBox { at, rect });
            }
            (None, None) if !boxes.is_empty() => {}
            (Some(_), None) | (None, None) => {
                return Err(LangError::new(
                    a.span,
                    "follow() needs box=(x, y, w, h) and at=: where the object is (its centre and size, as fractions of the picture) on the frame shown at that source time",
                ));
            }
            (None, Some((_, sp))) => {
                return Err(LangError::new(sp, "at= goes with box=: give both"));
            }
        }
        if boxes.len() > follow::MAX_BOXES {
            return Err(LangError::new(
                a.span,
                format!("a follow takes at most {} boxes", follow::MAX_BOXES),
            ));
        }
        if let Some(b) = boxes.iter().find(|b| b.at < from || b.at >= to) {
            return Err(LangError::new(
                range_at,
                format!(
                    "the box at {} lies outside {from}-{to}: give a range that holds it, or start a new follow",
                    b.at
                ),
            ));
        }
        // An unchanged definition keeps its places (also with another tracker or FFmpeg). A
        // new one is run when an effect uses it or the script ends (`run_follows`).
        let same = self.p.follows.get(&name).is_some_and(|f| {
            (f.asset == asset && f.fingerprint == a_.fingerprint)
                && (f.from, f.to) == (from, to)
                && f.boxes == boxes
        });
        if !same {
            let f = Follow::waiting(&asset, &a_.fingerprint, (from, to), boxes);
            self.p.follows.insert(name.clone(), f);
            self.waiting.insert(name.clone(), (a_, a.span));
        }
        if !self.follows.contains(&name) {
            self.follows.push(name.clone());
        }
        Ok(Val::Follow(name, None))
    }

    /// Runs the follows defined but not run yet: those named in `only`, or all.
    pub(super) fn run_follows(&mut self, only: Option<&[String]>) -> Result<(), LangError> {
        let names: Vec<String> = (self.waiting.keys())
            .filter(|n| only.is_none_or(|o| o.contains(n)))
            .cloned()
            .collect();
        for name in names {
            let (Some((asset, span)), Some(f)) =
                (self.waiting.remove(&name), self.p.follows.get(&name))
            else {
                continue;
            };
            let (from, to, boxes) = (f.from, f.to, f.boxes.clone());
            let f = (self.host.follow(&name, &asset, from, to, &boxes))
                .map_err(|m| LangError::new(span, format!("follow(): {m}")))?;
            self.p.follows.insert(name, f);
        }
        Ok(())
    }

    /// `box=(x, y, w, h)`: four finite numbers.
    fn follow_box(&self, v: &Val, sp: Span) -> Result<[f64; 4], LangError> {
        let bad = || {
            LangError::new(
                sp,
                "box must be (x, y, w, h): the centre and the size, as fractions of the picture, e.g. box=(0.44, 0.34, 0.08, 0.12)",
            )
        };
        let Val::List(items) = v else {
            return Err(bad());
        };
        if items.len() != 4 {
            return Err(bad());
        }
        let mut out = [0.0; 4];
        for (o, x) in out.iter_mut().zip(items) {
            *o = self.to_num(x, sp, "box")?;
            if !o.is_finite() {
                return Err(bad());
            }
        }
        Ok(out)
    }

    /// `face | smooth(d)`: the follow, its places each the mean of those seen within `d`.
    pub(super) fn smooth(&self, name: &str, rest: &Args) -> Result<Val, LangError> {
        rest.check(1, &["dur"])?;
        let (v, sp) = rest.req(0, "dur")?;
        let d = self.to_time(&v, sp, "smooth dur")?;
        if d <= Time::ZERO || d > follow::MAX_SMOOTH {
            return Err(LangError::new(
                sp,
                format!(
                    "smooth() takes a time over 0 and up to {}, e.g. smooth(1s)",
                    follow::MAX_SMOOTH
                ),
            ));
        }
        Ok(Val::Follow(name.to_string(), Some(d)))
    }

    /// The follows among `args` of an effect used on clip `c`: each must follow `c`'s source,
    /// made from the file it has now. With their places for `c`'s frames, for the effect's
    /// check.
    pub(super) fn follows_on(
        &mut self,
        c: &Clip,
        effect: &str,
        args: &BTreeMap<String, FxValue>,
        spans: &BTreeMap<String, Span>,
        call: Span,
    ) -> Result<BTreeMap<String, FxValue>, LangError> {
        let mut used = Vec::new();
        for (k, v) in args {
            let Some(f) = v.follow() else { continue };
            used.push(f.name.clone());
            let at = spans.get(k).copied().unwrap_or(call);
            let Some(made) = self.p.follows.get(&f.name) else {
                return Err(LangError::new(at, format!("unknown follow '{}'", f.name)));
            };
            if made.asset != c.asset {
                return Err(LangError::new(
                    at,
                    format!(
                        "{}: '{}' follows '{}', and the clip shows '{}': give an effect the follows of its own clip's source",
                        k, f.name, made.asset, c.asset
                    ),
                ));
            }
            if self.p.assets.get(&c.asset).map(|a| &a.fingerprint) != Some(&made.fingerprint) {
                return Err(LangError::new(
                    at,
                    format!(
                        "{k}: '{}' was made from another file than '{}' is now: follow it again",
                        f.name, c.asset
                    ),
                ));
            }
        }
        if used.is_empty() {
            return Ok(args.clone());
        }
        self.run_follows(Some(&used))?;
        let mut probe = c.clone();
        probe.fx = vec![EffectUse::new(effect.to_string(), args.clone())];
        let placed = cinecut_model::plan::effects_of(&self.p, &probe);
        Ok(placed
            .into_iter()
            .next()
            .map_or_else(|| args.clone(), |u| u.args))
    }

    /// An error when `args` give a follow to what has no source frames of its own (a drawing,
    /// an effect drawn as a clip, a transition).
    pub(super) fn no_follows(
        &self,
        args: &BTreeMap<String, FxValue>,
        spans: &BTreeMap<String, Span>,
        call: Span,
        what: &str,
    ) -> Result<(), LangError> {
        match args.iter().find_map(|(k, v)| Some((k, v.follow()?))) {
            Some((k, f)) => Err(LangError::new(
                spans.get(k).copied().unwrap_or(call),
                format!(
                    "{k}: {what} has no source frames to follow '{}' in: give it to an effect on a clip of '{}'",
                    f.name,
                    self.p
                        .follows
                        .get(&f.name)
                        .map_or("its source", |x| &x.asset)
                ),
            )),
            None => Ok(()),
        }
    }
}
