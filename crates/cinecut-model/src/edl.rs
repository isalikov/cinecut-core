//! CMX3600 EDL export. Pure: no I/O.
//!
//! V1 (sequences expanded) becomes cut events (`C`); a dissolve becomes a two-line event: the
//! outgoing clip at the point where the dissolve starts (zero length) and the incoming clip
//! with `D <frames>`, which in CMX3600 makes the outgoing clip continue for that many frames —
//! exactly the frames Cinecut blends in its overlap. Gaps are left out (the record times jump).
//! A2 items follow as `A2` events. Sped clips get an `M2` motion line (source frames per
//! second). Timecodes are non-drop-frame at the project's rounded integer rate, the record
//! side starting at 01:00:00:00. Reels are `AX` with the file name in a `FROM CLIP NAME`
//! comment. A drawn clip has no file: its event uses the black reel `BL`, with a `CINECUT
//! DRAWING` comment naming it. Effects on a clip are listed in `CINECUT EFFECT` comments.
//! A clip's grade that is exactly an ASC CDL (`Look::cdl`, D73) is written as `*ASC_SOP` and
//! `*ASC_SAT` (in a dissolve's event, those of the clip coming in); one that is not gets a
//! `CINECUT GRADE` comment naming what a CDL cannot carry, and no CDL. Overlay tracks, titles,
//! fades, gain, keyframes and the whole frame's grade are not representable and are left out.

use crate::project::{Asset, PlacedKind, Project, TransitionKind};
use crate::time::{Rate, Time};

/// The reel of an event: black for a drawing, otherwise any source.
fn reel(a: &Asset) -> &'static str {
    if a.is_drawn() { "BL" } else { "AX" }
}

/// The comment that names the source: its file, or the drawing.
fn source_name(a: &Asset) -> String {
    match &a.drawing {
        Some(d) => format!("* CINECUT DRAWING: {} ({})", a.id, d.label()),
        None => format!("* FROM CLIP NAME: {}", a.file_name()),
    }
}

/// `HH:MM:SS:FF` of a frame count at an integer timecode rate.
fn tc(frames: i64, base: i64) -> String {
    let f = frames.max(0);
    let (h, m, s, fr) = (
        f / (3600 * base),
        f / (60 * base) % 60,
        f / base % 60,
        f % base,
    );
    format!("{h:02}:{m:02}:{s:02}:{fr:02}")
}

/// A number of a CDL: six decimals at most, as many as it needs.
fn cdl_number(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0');
    let s = if s.ends_with('.') {
        format!("{s}0")
    } else {
        s.to_string()
    };
    if s == "-0.0" { "0.0".into() } else { s }
}

/// The lines of a clip's grade: its ASC CDL, or what keeps it from being one.
fn grade_lines(c: &crate::project::Clip) -> Vec<String> {
    let Some(look) = &c.look else {
        return Vec::new();
    };
    match look.cdl() {
        Ok(cdl) => {
            let three = |v: [f64; 3]| v.map(cdl_number).join(" ");
            vec![
                format!(
                    "*ASC_SOP ({})({})({})",
                    three(cdl.slope),
                    three(cdl.offset),
                    three(cdl.power)
                ),
                format!("*ASC_SAT {}", cdl_number(cdl.saturation)),
            ]
        }
        Err(not) => vec![format!(
            "* CINECUT GRADE: not written, an ASC CDL cannot carry {}",
            not.join(", ")
        )],
    }
}

/// The speed keys and freezes of a clip, which an EDL cannot carry, as comments.
fn pace_comments(c: &crate::project::Clip) -> Vec<String> {
    let mut out = Vec::new();
    if !c.speed_keys.is_empty() {
        let keys: Vec<String> = (c.speed_keys.iter())
            .map(|k| format!("({}, {})", k.at, k.speed.as_f64()))
            .collect();
        out.push(format!("* CINECUT SPEED KEYS: {}", keys.join(", ")));
    }
    for f in &c.freezes {
        let at = f.at.map_or("the last frame".to_string(), |t| t.to_string());
        out.push(format!("* CINECUT FREEZE: at {at} for {}", f.dur));
    }
    out
}

/// Frames of a source time at the project rate (nearest).
fn frames(t: Time, fps: Rate) -> i64 {
    fps.time_to_frames_round(t)
}

/// The project as a CMX3600 EDL.
pub fn to_edl(p: &Project) -> String {
    let fps = p.settings.fps;
    // Timecode counts whole frames at the rate rounded to an integer (29.97 counts as 30,
    // non-drop-frame).
    let base = ((fps.num as f64 / fps.den as f64).round() as i64).max(1);
    let rec0 = 3600 * base;
    let mut out = format!(
        "TITLE: {}\nFCM: NON-DROP FRAME\n\n",
        p.name.replace(['\n', '\r'], " ")
    );
    let mut n = 0;
    let mut event = |out: &mut String, lines: &[String], comment: &[String]| {
        n += 1;
        for l in lines {
            out.push_str(&format!("{n:03}  {l}\n"));
        }
        for c in comment {
            out.push_str(&format!("{c}\n"));
        }
        out.push('\n');
    };
    let layout = p.layout();
    for (i, x) in layout.iter().enumerate() {
        let PlacedKind::Clip {
            clip,
            asset,
            src_in,
            src_out,
            pace,
        } = &x.kind
        else {
            continue;
        };
        let a = &p.assets[asset];
        let r = reel(a);
        let track = if a.media.audio.is_some() { "B" } else { "V" };
        let s_in = frames(*src_in, fps);
        let s_out = s_in + frames(src_out.saturating_sub(*src_in), fps);
        // A dissolve into this clip: the previous clip is held from where the dissolve begins.
        let dissolve = i.checked_sub(1).and_then(|j| match &layout[j].kind {
            PlacedKind::Transition {
                from, kind, effect, ..
            } => Some((layout[j].frames, from, *kind, effect.as_deref())),
            _ => None,
        });
        // A dissolve out of this clip ends its own event early (the next event holds it).
        let tail = match layout.get(i + 1).map(|t| &t.kind) {
            Some(PlacedKind::Transition { .. }) => layout[i + 1].frames,
            _ => 0,
        };
        let rec_in = rec0 + x.start;
        let mut comment = vec![source_name(a)];
        let c = &p.clips[clip];
        // One factor: the clip's speed, or with keys and freezes the average over the clip (its
        // source length over its timeline length), with the keys and freezes in comments.
        let factor = match pace.speed().filter(|_| !c.is_paced()) {
            Some(s) => (!s.is_one()).then(|| s.as_f64()),
            None => {
                let len = fps.frames_to_time(x.frames).as_secs_f64();
                Some(src_out.saturating_sub(*src_in).as_secs_f64() / len.max(1e-9))
            }
        };
        if let Some(v) = factor {
            comment.insert(
                0,
                format!(
                    "M2   {r}       {:05.1}                {}",
                    a.media
                        .video
                        .as_ref()
                        .map(|v| v.rate.num as f64 / v.rate.den as f64)
                        .unwrap_or(base as f64)
                        * v,
                    tc(s_in, base)
                ),
            );
        }
        comment.extend(pace_comments(c));
        comment.push(format!("* CINECUT CLIP: {clip}"));
        comment.extend(
            c.fx.iter()
                .map(|u| format!("* CINECUT EFFECT: {}", u.call())),
        );
        comment.extend(grade_lines(c));
        match dissolve {
            // CMX 3600 has no dips, slides or drawn transitions; the event keeps its timing as a
            // dissolve.
            Some((_, _, _, Some(u))) => comment.push(format!(
                "* CINECUT TRANSITION: {} (written as a dissolve)",
                u.call()
            )),
            Some((_, _, kind, None)) if kind != TransitionKind::Dissolve => comment.push(format!(
                "* CINECUT TRANSITION: {} (written as a dissolve)",
                kind.name()
            )),
            _ => {}
        }
        match dissolve {
            Some((d, from, _, _)) => {
                let prev = &p.clips[from];
                let prev_reel = p.assets.get(&prev.asset).map_or("AX", reel);
                let prev_placed = layout
                    .iter()
                    .find(|y| matches!(&y.kind, PlacedKind::Clip { clip, .. } if clip == from));
                let held = prev_placed.map_or(0, |y| match &y.kind {
                    PlacedKind::Clip { pace, .. } => {
                        let at = pace.src(fps.frames_to_time(y.frames - d));
                        frames(prev.src_in, fps) + frames(at.saturating_sub(prev.src_in), fps)
                    }
                    _ => 0,
                });
                let lines = [
                    format!(
                        "{prev_reel}       {track:<5} C        {} {} {} {}",
                        tc(held, base),
                        tc(held, base),
                        tc(rec_in, base),
                        tc(rec_in, base)
                    ),
                    format!(
                        "{r}       {track:<5} D    {d:03} {} {} {} {}",
                        tc(s_in, base),
                        tc(s_out - tail, base),
                        tc(rec_in, base),
                        tc(rec_in + x.frames - tail, base)
                    ),
                ];
                event(&mut out, &lines, &comment);
            }
            None => {
                let line = format!(
                    "{r}       {track:<5} C        {} {} {} {}",
                    tc(s_in, base),
                    tc(s_out - tail, base),
                    tc(rec_in, base),
                    tc(rec_in + x.frames - tail, base)
                );
                event(&mut out, &[line], &comment);
            }
        }
    }
    // CMX3600 has one channel field for music: only A2 is written (other audio tracks are a
    // loss of the format).
    for x in p
        .audio_layout()
        .into_iter()
        .filter(|x| x.track == crate::project::AUDIO_TRACK)
    {
        let a = &p.assets[&x.asset];
        let (rin, rout) = (frames(x.start, fps), frames(x.end, fps));
        let s_in = frames(x.src_in, fps);
        let line = format!(
            "{}       A2    C        {} {} {} {}",
            reel(a),
            tc(s_in, base),
            tc(s_in + (rout - rin), base),
            tc(rec0 + rin, base),
            tc(rec0 + rout, base)
        );
        event(
            &mut out,
            &[line],
            &[source_name(a), format!("* CINECUT CLIP: {}", x.clip)],
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, AudioInfo, Clip, Item, MediaInfo, TransitionKind, VideoInfo};

    fn project() -> Project {
        let mut p = Project::new("Cut");
        p.settings.fps = Rate::fps(30);
        p.assets.insert(
            "a".into(),
            Asset {
                id: "a".into(),
                path: "/m/a.mp4".into(),
                fingerprint: "f".into(),
                drawing: None,
                picture: None,
                media: MediaInfo {
                    container: "mp4".into(),
                    duration: Time::from_secs(60),
                    start: Time::ZERO,
                    size_bytes: 1,
                    bit_rate: None,
                    video: Some(VideoInfo {
                        codec: "h264".into(),
                        width: 1280,
                        height: 720,
                        display_width: 1280,
                        display_height: 720,
                        rotation: 0,
                        rate: Rate::fps(30),
                        vfr: false,
                        duration: Some(Time::from_secs(60)),
                        frames: None,
                        pix_fmt: None,
                        color_space: None,
                        color_transfer: None,
                        color_primaries: None,
                        color_range: None,
                    }),
                    audio: Some(AudioInfo {
                        codec: "aac".into(),
                        sample_rate: 48000,
                        channels: 2,
                        layout: None,
                        duration: None,
                    }),
                    audio_streams: 1,
                },
            },
        );
        for (id, from) in [("c1", 1), ("c2", 10), ("c3", 20)] {
            p.clips.insert(
                id.into(),
                Clip::new(id, "a", Time::from_secs(from), Time::from_secs(from + 2)),
            );
        }
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip { clip: "c2".into() },
            Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: Time::from_millis(500),
                effect: None,
            },
            Item::Clip { clip: "c3".into() },
        ];
        p
    }

    #[test]
    fn cuts_gaps_and_dissolves() {
        let edl = to_edl(&project());
        let events: Vec<&str> = edl.lines().filter(|l| l.starts_with('0')).collect();
        assert_eq!(
            events,
            vec![
                "001  AX       B     C        00:00:01:00 00:00:03:00 01:00:00:00 01:00:02:00",
                // c2 ends where the dissolve starts; the gap is a jump in record time.
                "002  AX       B     C        00:00:10:00 00:00:11:15 01:00:03:00 01:00:04:15",
                // c2 is held from 00:00:11:15 for 15 frames while c3 comes in.
                "003  AX       B     C        00:00:11:15 00:00:11:15 01:00:04:15 01:00:04:15",
                "003  AX       B     D    015 00:00:20:00 00:00:22:00 01:00:04:15 01:00:06:15",
            ]
        );
        assert!(edl.starts_with("TITLE: Cut\nFCM: NON-DROP FRAME\n"));
        assert!(edl.contains("* FROM CLIP NAME: a.mp4"));
    }

    #[test]
    fn grades_that_are_a_cdl_are_written_as_one_and_others_are_named() {
        use crate::look::{Grade, Look, Lut};
        let mut p = project();
        let look = |grade: Grade, lut: Option<Lut>| Some(Box::new(Look { grade, lut }));
        p.clips.get_mut("c1").unwrap().look = look(
            Grade {
                saturation: 0.5,
                lift: [0.1, 0.0, 0.0],
                gamma: [1.0, 1.0, 0.8],
                gain: [1.1, 1.0, 1.0],
                ..Grade::default()
            },
            None,
        );
        p.clips.get_mut("c2").unwrap().look = look(
            Grade {
                exposure: 0.5,
                curve: vec![[0.5, 0.6]],
                ..Grade::default()
            },
            Some(Lut {
                path: "/l.cube".into(),
                fingerprint: "f".into(),
                mix: 1.0,
            }),
        );
        let edl = to_edl(&p);
        let event = |n: &str| -> Vec<&str> {
            (edl.split("\n\n"))
                .find(|e| e.starts_with(n))
                .unwrap()
                .lines()
                .collect()
        };
        let one = event("001");
        assert!(
            one.contains(&"*ASC_SOP (1.0 1.0 1.0)(0.1 0.0 0.0)(1.0 1.0 1.25)"),
            "{one:?}"
        );
        assert!(one.contains(&"*ASC_SAT 0.5"), "{one:?}");
        let two = event("002");
        assert!(
            two.contains(
                &"* CINECUT GRADE: not written, an ASC CDL cannot carry exposure, curve, lut"
            ),
            "{two:?}"
        );
        assert!(!two.iter().any(|l| l.starts_with("*ASC")), "{two:?}");
        // c3 has no grade: nothing is written for it.
        assert!(
            !event("003")
                .iter()
                .any(|l| l.contains("ASC") || l.contains("GRADE"))
        );
        assert_eq!(cdl_number(1.0 / 3.0), "0.333333");
        assert_eq!(cdl_number(-0.0000001), "0.0");
    }
}
