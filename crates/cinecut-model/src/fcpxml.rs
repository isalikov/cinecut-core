//! Final Cut Pro XML (FCPXML 1.10) export. Pure: no I/O.
//!
//! V1 (sequences expanded) becomes the primary storyline: `asset-clip`s and `gap`s, a dissolve
//! a `Cross Dissolve` transition centred on a cut placed `floor(d/2)` frames into Cinecut's
//! overlap (as in the OTIO export, so the blended frames are the same). Overlay tracks V2..V9
//! become connected clips on lanes 1..8 and A2..A9 items connected clips on lanes -1..-8, each attached
//! to the storyline element under its start. Markers go into the storyline element that
//! contains them. Speed becomes a two-point linear `timeMap`; speed keys and freezes a `timeMap`
//! of linear pieces along the picture's map, flat where a freeze holds a frame
//! (`Pace::map_points`). Times are exact rational seconds. Fades, gain, transforms, keyframes and
//! titles are not exported.
//!
//! A drawn clip has no file: on V1 it becomes a gap of its length with a note naming it; on
//! other tracks it is left out and named in a note on the storyline element under its start.
//! Effects on a clip are named in a note on it. A picture file is a still: an `asset` of no
//! duration with a format of its size, shown by `video` elements as long as its clips last.

use crate::project::{Asset, Clip, PlacedKind, Project, TransitionKind};
use crate::time::{FLICKS, Rate, Time, gcd};
use std::fmt::Write;

/// Exact rational seconds, `N/Ds` (or `Ns`).
fn secs(t: Time) -> String {
    let (n, d) = (t.0, FLICKS);
    let g = gcd(n.unsigned_abs(), d as u64) as i64;
    let (n, d) = (n / g.max(1), d / g.max(1));
    if d == 1 {
        format!("{n}s")
    } else {
        format!("{n}/{d}s")
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// One storyline element: where it sits on the timeline and how to write it.
struct Spine {
    offset: Time,
    duration: Time,
    /// Source time at `offset` (the element's own time base).
    start: Time,
    /// The opening tag, and what follows the note inside the element.
    open: String,
    inner: String,
    /// Joined into the element's one `note`.
    notes: Vec<String>,
    attached: Vec<String>,
}

/// The storyline element under timeline time `t` (or the last one before it).
fn under(spine: &[Spine], t: Time) -> Option<usize> {
    (spine.iter())
        .position(|s| s.offset <= t && t < s.offset.saturating_add(s.duration))
        .or_else(|| spine.iter().rposition(|s| s.offset <= t))
}

fn note(notes: &[String]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    format!("<note>{}</note>", esc(&notes.join("; ")))
}

/// What FCPXML cannot show of a clip: its effects.
fn fx_note(c: &Clip) -> Vec<String> {
    if c.fx.is_empty() {
        return Vec::new();
    }
    let calls: Vec<String> = c.fx.iter().map(|u| u.call()).collect();
    vec![format!("Cinecut effects: {}", calls.join(", "))]
}

/// The note that stands for a drawn clip.
fn drawing_note(c: &Clip, a: &Asset, where_: &str) -> String {
    let label = a.drawing.as_ref().map(|d| d.label()).unwrap_or_default();
    format!("{}{where_}: Cinecut drawing {} ({label})", c.id, a.id)
}

/// The clip's `timeMap` over its clip frames `[from, from + frames)`: none at normal speed, two
/// points at a constant speed, the picture's map in linear pieces with speed keys or freezes.
fn time_map(c: &Clip, fps: Rate, from: i64, frames: i64, dur: Time) -> String {
    if c.is_paced() {
        let pace = c.pace(fps);
        let pts = pace.map_points(from, from + frames);
        let start = pts.first().map_or(c.src_in, |p| p.1);
        let mut out = String::from("<timeMap>");
        for (t, s) in pts {
            let _ = write!(
                out,
                "<timept time=\"{}\" value=\"{}\" interp=\"linear\"/>",
                secs(t),
                secs(s.saturating_sub(start))
            );
        }
        out.push_str("</timeMap>");
        return out;
    }
    if c.speed.is_one() {
        return String::new();
    }
    format!(
        "<timeMap><timept time=\"0s\" value=\"0s\" interp=\"linear\"/><timept time=\"{}\" value=\"{}\" interp=\"linear\"/></timeMap>",
        secs(dur),
        secs(c.speed.src(dur))
    )
}

/// The project as an FCPXML 1.10 document.
pub fn to_fcpxml(p: &Project) -> String {
    let fps = p.settings.fps;
    let f = |n: i64| fps.frames_to_time(n);
    let mut assets: Vec<(&str, String)> = Vec::new();
    let mut asset_ref = |id: &str| -> String {
        match assets.iter().position(|(a, _)| *a == id) {
            Some(i) => assets[i].1.clone(),
            None => {
                let r = format!("r{}", assets.len() + 2);
                assets.push((
                    p.assets.get_key_value(id).map_or("", |(k, _)| k.as_str()),
                    r.clone(),
                ));
                r
            }
        }
    };
    // The storyline, with each clip trimmed to the cuts placed inside dissolves.
    let layout = p.layout();
    let mut lo: Vec<i64> = layout.iter().map(|x| x.start).collect();
    let mut hi: Vec<i64> = layout.iter().map(|x| x.end()).collect();
    for (i, x) in layout.iter().enumerate() {
        if let PlacedKind::Transition { .. } = x.kind {
            let cut = x.start + x.frames / 2;
            if i > 0 {
                hi[i - 1] = cut;
            }
            if i + 1 < layout.len() {
                lo[i + 1] = cut;
            }
        }
    }
    let mut spine: Vec<Spine> = Vec::new();
    let mut transitions: Vec<(usize, String)> = Vec::new();
    for (i, x) in layout.iter().enumerate() {
        match &x.kind {
            PlacedKind::Clip { clip, pace, .. } => {
                let c = &p.clips[clip];
                let start = pace.frame_src(lo[i] - x.start);
                let dur = f(hi[i] - lo[i]);
                let mut notes = fx_note(c);
                // A drawing has no file: a gap of its length stands for it.
                if let Some(a) = p.assets.get(&c.asset).filter(|a| a.is_drawn()) {
                    notes.insert(0, drawing_note(c, a, ""));
                    spine.push(Spine {
                        offset: f(lo[i]),
                        duration: dur,
                        start: Time::from_secs(3600),
                        open: format!(
                            "<gap name=\"{}\" offset=\"{}\" start=\"3600s\" duration=\"{}\">",
                            esc(clip),
                            secs(f(lo[i])),
                            secs(dur)
                        ),
                        inner: String::new(),
                        notes,
                        attached: Vec::new(),
                    });
                    continue;
                }
                let r = asset_ref(&c.asset);
                if p.assets.get(&c.asset).is_some_and(Asset::is_picture) {
                    spine.push(Spine {
                        offset: f(lo[i]),
                        duration: dur,
                        start: Time::ZERO,
                        open: format!(
                            "<video ref=\"{r}\" name=\"{}\" offset=\"{}\" start=\"0s\" duration=\"{}\">",
                            esc(clip),
                            secs(f(lo[i])),
                            secs(dur),
                        ),
                        inner: String::new(),
                        notes,
                        attached: Vec::new(),
                    });
                    continue;
                }
                spine.push(Spine {
                    offset: f(lo[i]),
                    duration: dur,
                    start,
                    open: format!(
                        "<asset-clip ref=\"{r}\" name=\"{}\" offset=\"{}\" start=\"{}\" duration=\"{}\">",
                        esc(clip),
                        secs(f(lo[i])),
                        secs(start),
                        secs(dur),
                    ),
                    inner: time_map(c, fps, lo[i] - x.start, hi[i] - lo[i], dur),
                    notes,
                    attached: Vec::new(),
                });
            }
            PlacedKind::Gap => spine.push(Spine {
                offset: f(x.start),
                duration: f(x.frames),
                start: Time::from_secs(3600),
                open: format!(
                    "<gap name=\"Gap\" offset=\"{}\" start=\"3600s\" duration=\"{}\">",
                    secs(f(x.start)),
                    secs(f(x.frames))
                ),
                inner: String::new(),
                notes: Vec::new(),
                attached: Vec::new(),
            }),
            PlacedKind::Transition {
                kind, effect, to, ..
            } => {
                // One drawn by an effect is a cross dissolve of its length here; a note on the
                // clip it leaves names the effect.
                if let (Some(u), Some(s)) = (effect, spine.last_mut()) {
                    s.notes.push(format!(
                        "Cinecut transition into {to}: {} (written as a cross dissolve)",
                        u.call()
                    ));
                }
                transitions.push((
                    spine.len(),
                    format!(
                        // Other kinds keep their timing and name; NLEs draw them as their default
                        // (cross dissolve) transition.
                        "<transition name=\"{}\" offset=\"{}\" duration=\"{}\"/>",
                        if *kind == TransitionKind::Dissolve {
                            "Cross Dissolve"
                        } else {
                            kind.name()
                        },
                        secs(f(x.start)),
                        secs(f(x.frames))
                    ),
                ));
            }
        }
    }
    // Attach a connected item to the storyline element under timeline time `t`, at the
    // matching time in that element's time base.
    let attach = |spine: &mut Vec<Spine>, t: Time, make: &dyn Fn(Time) -> String| {
        if let Some(s) = under(spine, t).map(|i| &mut spine[i]) {
            let local = s.start.saturating_add(t.saturating_sub(s.offset));
            s.attached.push(make(local));
        }
    };
    // A drawing off the storyline has no file and no gap to stand for it: a note names it.
    let leave_out = |spine: &mut Vec<Spine>, c: &Clip, track: &str, t: Time, dur: Time| {
        let a = p.assets.get(&c.asset).filter(|a| a.is_drawn())?;
        let at = format!(" on {track} at {} for {}", secs(t), secs(dur));
        if let Some(s) = under(spine, t).map(|i| &mut spine[i]) {
            s.notes
                .push(format!("{}, left out", drawing_note(c, a, &at)));
        }
        Some(())
    };
    for o in p.overlay_layout() {
        let c = &p.clips[&o.clip];
        let lane = crate::project::overlay_track_number(&o.track).unwrap_or(2) - 1;
        let dur = f(o.frames);
        if leave_out(&mut spine, c, &o.track, f(o.start), dur).is_some() {
            continue;
        }
        let r = asset_ref(&c.asset);
        if p.assets.get(&c.asset).is_some_and(Asset::is_picture) {
            attach(&mut spine, f(o.start), &|local| {
                format!(
                    "<video ref=\"{r}\" lane=\"{lane}\" name=\"{}\" offset=\"{}\" start=\"0s\" duration=\"{}\">{}</video>",
                    esc(&c.id),
                    secs(local),
                    secs(dur),
                    note(&fx_note(c)),
                )
            });
            continue;
        }
        attach(&mut spine, f(o.start), &|local| {
            format!(
                "<asset-clip ref=\"{r}\" lane=\"{lane}\" name=\"{}\" offset=\"{}\" start=\"{}\" duration=\"{}\">{}{}</asset-clip>",
                esc(&c.id),
                secs(local),
                secs(o.src_in),
                secs(dur),
                note(&fx_note(c)),
                time_map(c, fps, 0, o.frames, dur)
            )
        });
    }
    for x in p.audio_layout() {
        let c = &p.clips[&x.clip];
        if leave_out(
            &mut spine,
            c,
            &x.track,
            x.start,
            x.end.saturating_sub(x.start),
        )
        .is_some()
        {
            continue;
        }
        let r = asset_ref(&c.asset);
        let dur = x.end.saturating_sub(x.start);
        // A2 on lane -1, A3 on -2, ...
        let lane = -(crate::project::audio_track_number(&x.track).unwrap_or(2) as i64 - 1);
        attach(&mut spine, x.start, &|local| {
            format!(
                "<asset-clip ref=\"{r}\" lane=\"{lane}\" name=\"{}\" offset=\"{}\" start=\"{}\" duration=\"{}\" audioRole=\"music\">{}</asset-clip>",
                esc(&c.id),
                secs(local),
                secs(x.src_in),
                secs(dur),
                time_map(c, fps, 0, c.frames(fps), dur)
            )
        });
    }
    for m in &p.markers {
        attach(&mut spine, m.at, &|local| {
            format!(
                "<marker start=\"{}\" duration=\"{}\" value=\"{}\"/>",
                secs(local),
                secs(fps.frame_duration()),
                esc(&m.label)
            )
        });
    }
    let total = f(p.total_frames());
    let fd = secs(fps.frame_duration());
    let mut x = String::new();
    let _ = writeln!(
        x,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>"
    );
    let _ = writeln!(x, "<fcpxml version=\"1.10\">\n  <resources>");
    let _ = writeln!(
        x,
        "    <format id=\"r1\" name=\"FFVideoFormatRateUndefined\" frameDuration=\"{fd}\" width=\"{}\" height=\"{}\"/>",
        p.settings.width, p.settings.height
    );
    for (id, r) in &assets {
        let a = &p.assets[*id];
        if let Some(pic) = &a.picture {
            let _ = writeln!(
                x,
                "    <format id=\"{r}f\" name=\"FFVideoFormatRateUndefined\" width=\"{}\" height=\"{}\"/>\n    <asset id=\"{r}\" name=\"{}\" start=\"0s\" duration=\"0s\" hasVideo=\"1\" format=\"{r}f\"><media-rep kind=\"original-media\" src=\"{}\"/></asset>",
                pic.width,
                pic.height,
                esc(a.file_name()),
                file_url(&a.path)
            );
            continue;
        }
        let _ = writeln!(
            x,
            "    <asset id=\"{r}\" name=\"{}\" start=\"0s\" duration=\"{}\" hasVideo=\"{}\" hasAudio=\"{}\" format=\"r1\"><media-rep kind=\"original-media\" src=\"{}\"/></asset>",
            esc(a.file_name()),
            secs(a.media.duration),
            u8::from(a.media.video.is_some()),
            u8::from(a.media.audio.is_some()),
            file_url(&a.path)
        );
    }
    let _ = writeln!(
        x,
        "  </resources>\n  <library>\n    <event name=\"Cinecut\">"
    );
    let _ = writeln!(
        x,
        "      <project name=\"{}\">\n        <sequence format=\"r1\" duration=\"{}\" tcStart=\"0s\" tcFormat=\"NDF\" audioLayout=\"stereo\" audioRate=\"{}k\">\n          <spine>",
        esc(&p.name),
        secs(total),
        p.settings.sample_rate / 1000
    );
    for (i, s) in spine.iter().enumerate() {
        for (_, t) in transitions.iter().filter(|(k, _)| *k == i) {
            let _ = writeln!(x, "            {t}");
        }
        let close = if s.open.starts_with("<gap") {
            "</gap>"
        } else if s.open.starts_with("<video") {
            "</video>"
        } else {
            "</asset-clip>"
        };
        let _ = writeln!(
            x,
            "            {}{}{}{}{close}",
            s.open,
            note(&s.notes),
            s.inner,
            s.attached.concat()
        );
    }
    let _ = writeln!(
        x,
        "          </spine>\n        </sequence>\n      </project>\n    </event>\n  </library>\n</fcpxml>"
    );
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::Rate;

    #[test]
    fn rational_seconds_are_exact() {
        assert_eq!(secs(Time::from_secs(2)), "2s");
        assert_eq!(secs(Rate::fps(30).frames_to_time(45)), "3/2s");
        assert_eq!(
            secs(Rate::new(30000, 1001).unwrap().frames_to_time(1)),
            "1001/30000s"
        );
        assert_eq!(esc("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
    }
}
