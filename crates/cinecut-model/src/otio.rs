//! OpenTimelineIO export: a project as an `.otio` JSON document (OTIO's file format,
//! `Timeline.1`). Pure: no I/O.
//!
//! Mapping:
//! - V1 (sequences expanded) becomes a video track of `Clip.2`/`Gap.1`; every time is a
//!   `RationalTime.1` at the project frame rate.
//! - A dissolve of d frames, which in Cinecut overlaps its two clips, becomes an OTIO
//!   `Transition.1` (`SMPTE_Dissolve`) centred on a cut placed `floor(d/2)` frames into the
//!   overlap, with `in_offset = floor(d/2)` and `out_offset = d - floor(d/2)`: the frames
//!   blended are exactly Cinecut's.
//! - Overlay tracks V2..V9 and A2 become tracks with gaps between their positioned items.
//! - Timeline markers become `Marker.2` on the top-level stack.
//! - Speed becomes a `LinearTimeWarp.1` effect with the clip's timeline duration as its source
//!   range duration. A clip with speed keys or freezes becomes pieces: what moves, with its
//!   average speed (OTIO has no ramps), and each freeze's held frames, with `FreezeFrame.1`; its
//!   keys and freezes as Cinecut stores them go to every piece's `metadata.cinecut`, with the
//!   piece's number. Fades, gain, mute, transform, keyframes and the grade/LUT go to the
//!   clip's `metadata.cinecut`; titles, subtitles and the whole frame's grade/LUT to the
//!   timeline's `metadata.cinecut` (OTIO has no representation for them). A clip's grade that
//!   is exactly an ASC CDL (`Look::cdl`, D73) is also its `metadata.cdl` (`asc_sop` with
//!   `slope`, `offset`, `power`; `asc_sat`), as OTIO's CMX 3600 adapter keeps it; one that is not
//!   has none.
//! - A drawn clip has no file: its media reference is a `GeneratorReference.1` of kind
//!   `cinecut.drawing`, with the drawing's arguments as `parameters` and what it draws (template
//!   file or effect) in its `metadata.cinecut`. Effects on a clip go to the clip's
//!   `metadata.cinecut.fx` as Cinecut stores them.
//! - A picture file is an `ExternalReference.1` without an `available_range`: it has no length
//!   of its own, and a clip of it any.

use crate::fx::FxValue;
use crate::pace::Pace;
use crate::project::{Asset, Clip, Item, PlacedKind, Project, TransitionKind};
use crate::time::{FLICKS, Rate, Time};
use serde_json::{Value, json};

fn rate_f(fps: Rate) -> f64 {
    fps.num as f64 / fps.den as f64
}

/// A time in frames at the project rate (fractional when it falls between frames).
fn rt(t: Time, fps: Rate) -> Value {
    let v = t.0 as f64 * fps.num as f64 / (FLICKS as f64 * fps.den as f64);
    json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": rate_f(fps), "value": v })
}

fn rt_frames(n: i64, fps: Rate) -> Value {
    json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": rate_f(fps), "value": n as f64 })
}

fn range(start: Value, duration: Value) -> Value {
    json!({ "OTIO_SCHEMA": "TimeRange.1", "start_time": start, "duration": duration })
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

/// What OTIO cannot express about a clip, for `metadata.cinecut`.
fn clip_meta(c: &Clip) -> Value {
    let mut m = json!({ "clip": c.id });
    if c.fade_in.0 > 0 {
        m["fade_in_s"] = json!(c.fade_in.as_secs_f64());
    }
    if c.fade_out.0 > 0 {
        m["fade_out_s"] = json!(c.fade_out.as_secs_f64());
    }
    if c.gain_db != 0.0 {
        m["gain_db"] = json!(c.gain_db);
    }
    if c.mute {
        m["mute"] = json!(true);
    }
    if let Some(t) = &c.transform {
        m["transform"] = json!(t);
    }
    if !c.keys.is_empty() {
        m["keys"] = json!(c.keys);
    }
    if c.deflicker {
        m["deflicker"] = json!(true);
    }
    if let Some(l) = &c.look {
        m["look"] = json!(l);
    }
    if let Some(d) = &c.duck {
        m["duck"] = json!(d);
    }
    if !c.fx.is_empty() {
        m["fx"] = json!(c.fx);
    }
    if !c.speed_keys.is_empty() {
        m["speed_keys"] = json!(c.speed_keys);
    }
    if !c.freezes.is_empty() {
        m["freezes"] = json!(c.freezes);
    }
    m
}

/// A value as a plain OTIO parameter: times in seconds, files by path.
fn plain(v: &FxValue) -> Value {
    match v {
        FxValue::Time(t) => json!(t.as_secs_f64()),
        FxValue::Number(x) => json!(x),
        FxValue::Text(s) => json!(s),
        FxValue::Bool(b) => json!(b),
        FxValue::List(items) => items.iter().map(plain).collect(),
        FxValue::Image(f) => json!(f.path),
        FxValue::Font(f) => json!(f.path),
        FxValue::Clip(id) => json!(id),
        FxValue::Follow(f) => json!(f.name),
    }
}

/// The media reference of an asset: its file, or the generator of a drawing.
fn media_reference(a: &Asset, fps: Rate) -> Value {
    let available = range(rt(Time::ZERO, fps), rt(a.media.duration, fps));
    // A picture has no length of its own: any range of it is available.
    if a.is_picture() {
        return json!({
            "OTIO_SCHEMA": "ExternalReference.1",
            "name": a.file_name(),
            "target_url": file_url(&a.path),
            "available_range": null,
            "metadata": {}
        });
    }
    let Some(d) = &a.drawing else {
        return json!({
            "OTIO_SCHEMA": "ExternalReference.1",
            "name": a.file_name(),
            "target_url": file_url(&a.path),
            "available_range": available,
            "metadata": {}
        });
    };
    let params: serde_json::Map<String, Value> = (d.args.iter())
        .map(|(k, v)| (k.clone(), plain(v)))
        .collect();
    let mut what = json!({ "asset": a.id });
    match &d.source {
        crate::effect::DrawingSource::Svg { file, .. } => {
            what["svg"] = json!(file.as_deref().unwrap_or("inline"));
        }
        crate::effect::DrawingSource::Effect { name } => what["effect"] = json!(name),
    }
    json!({
        "OTIO_SCHEMA": "GeneratorReference.1",
        "name": a.id,
        "generator_kind": "cinecut.drawing",
        "parameters": params,
        "available_range": available,
        "metadata": { "cinecut": what }
    })
}

fn clip_item(p: &Project, c: &Clip, src_start: Time, frames: Value, fps: Rate) -> Value {
    let a = &p.assets[&c.asset];
    let mut effects = Vec::new();
    if !c.speed.is_one() {
        effects.push(json!({
            "OTIO_SCHEMA": "LinearTimeWarp.1",
            "name": "speed",
            "effect_name": "LinearTimeWarp",
            "time_scalar": c.speed.as_f64(),
            "metadata": {}
        }));
    }
    item(a, c, (src_start, frames), fps, effects, clip_meta(c))
}

/// The OTIO items of clip frames `[from, to)` of a clip, `len` of timeline: one, or with speed keys
/// or freezes its pieces (see the module documentation), the last one ending at `len` exactly.
fn clip_items(
    p: &Project,
    c: &Clip,
    (from, to, len): (i64, i64, Time),
    src_start: Time,
    frames: Value,
    fps: Rate,
) -> Vec<Value> {
    if !c.is_paced() {
        return vec![clip_item(p, c, src_start, frames, fps)];
    }
    let pace = c.pace(fps);
    let mut pieces: Vec<(i64, i64, bool)> = Vec::new();
    let mut k = from;
    for (a, b) in pace.held_frames() {
        let (a, b) = (a.max(from), b.min(to));
        if a >= b {
            continue;
        }
        if a > k {
            pieces.push((k, a, false));
        }
        pieces.push((a, b, true));
        k = b;
    }
    if to > k {
        pieces.push((k, to, false));
    }
    let n = pieces.len();
    let a = &p.assets[&c.asset];
    (pieces.into_iter().enumerate())
        .map(|(i, (k0, k1, held))| {
            let effect = if held {
                Some(json!({
                    "OTIO_SCHEMA": "FreezeFrame.1",
                    "name": "freeze",
                    "effect_name": "FreezeFrame",
                    "time_scalar": 0.0,
                    "metadata": {}
                }))
            } else {
                let v = average_speed(&pace, k0, k1);
                ((v - 1.0).abs() > 1e-9).then(|| {
                    json!({
                        "OTIO_SCHEMA": "LinearTimeWarp.1",
                        "name": "speed",
                        "effect_name": "LinearTimeWarp",
                        "time_scalar": v,
                        "metadata": {}
                    })
                })
            };
            let mut meta = clip_meta(c);
            if n > 1 {
                meta["piece"] = json!([i + 1, n]);
            }
            let effects: Vec<Value> = effect.into_iter().collect();
            let src = pace.frame_src(k0);
            let dur = if i + 1 == n {
                rt(len.saturating_sub(fps.frames_to_time(k0 - from)), fps)
            } else {
                rt_frames(k1 - k0, fps)
            };
            item(a, c, (src, dur), fps, effects, meta)
        })
        .collect()
}

/// Source played per timeline second over clip frames `[k0, k1)` of a piece that moves.
fn average_speed(pace: &Pace, k0: i64, k1: i64) -> f64 {
    if let Some(s) = pace.speed() {
        return s.as_f64();
    }
    let f = |k: i64| pace.fps.frames_to_time(k);
    let m0 = pace.motion_frame(k0);
    let src = (pace.motion_src(f(m0 + k1 - k0))).saturating_sub(pace.motion_src(f(m0)));
    src.0 as f64 / f(k1 - k0).0.max(1) as f64
}

/// An OTIO clip of asset `a` from `src_start`, `frames` long.
fn item(
    a: &Asset,
    c: &Clip,
    (src_start, frames): (Time, Value),
    fps: Rate,
    effects: Vec<Value>,
    meta: Value,
) -> Value {
    json!({
        "OTIO_SCHEMA": "Clip.2",
        "name": c.id,
        "source_range": range(rt(src_start, fps), frames),
        "media_references": { "DEFAULT_MEDIA": media_reference(a, fps) },
        "active_media_reference_key": "DEFAULT_MEDIA",
        "effects": effects,
        "markers": [],
        "enabled": true,
        "metadata": clip_metadata(c, meta)
    })
}

/// A clip's metadata: `cinecut`, and `cdl` when its grade is exactly an ASC CDL (D73), as
/// OTIO's CMX 3600 adapter keeps `*ASC_SOP` and `*ASC_SAT`.
fn clip_metadata(c: &Clip, meta: Value) -> Value {
    let mut m = json!({ "cinecut": meta });
    if let Some(cdl) = c.look.as_ref().and_then(|l| l.cdl().ok()) {
        m["cdl"] = json!({
            "asc_sop": { "slope": cdl.slope, "offset": cdl.offset, "power": cdl.power },
            "asc_sat": cdl.saturation,
        });
    }
    m
}

fn gap(frames: Value) -> Value {
    json!({
        "OTIO_SCHEMA": "Gap.1",
        "name": "",
        "source_range": range(json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": frames["rate"], "value": 0.0 }), frames),
        "effects": [],
        "markers": [],
        "enabled": true,
        "metadata": {}
    })
}

fn track(name: &str, kind: &str, children: Vec<Value>) -> Value {
    json!({
        "OTIO_SCHEMA": "Track.1",
        "name": name,
        "kind": kind,
        "children": children,
        "effects": [],
        "markers": [],
        "enabled": true,
        "source_range": null,
        "metadata": {}
    })
}

/// V1 as OTIO items: clips trimmed to the cuts placed inside dissolves, gaps and transitions.
fn v1_items(p: &Project) -> Vec<Value> {
    let fps = p.settings.fps;
    let layout = p.layout();
    // Where each placed clip's OTIO item starts and ends (a dissolve moves both).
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
    let mut out = Vec::new();
    for (i, x) in layout.iter().enumerate() {
        match &x.kind {
            PlacedKind::Clip { clip, pace, .. } => {
                let c = &p.clips[clip];
                out.extend(clip_items(
                    p,
                    c,
                    (
                        lo[i] - x.start,
                        hi[i] - x.start,
                        fps.frames_to_time(hi[i] - lo[i]),
                    ),
                    pace.frame_src(lo[i] - x.start),
                    rt_frames(hi[i] - lo[i], fps),
                    fps,
                ));
            }
            PlacedKind::Gap => out.push(gap(rt_frames(x.frames, fps))),
            PlacedKind::Transition { kind, effect, .. } => {
                let h = x.frames / 2;
                // One drawn by an effect stays a dissolve of its length here; the effect goes
                // into the metadata.
                let mut meta = json!({ "kind": kind.name() });
                if let Some(u) = effect {
                    meta["effect"] = json!(u);
                }
                out.push(json!({
                    "OTIO_SCHEMA": "Transition.1",
                    "name": kind.name(),
                    "transition_type": if *kind == TransitionKind::Dissolve {
                        "SMPTE_Dissolve"
                    } else {
                        "Custom_Transition"
                    },
                    "in_offset": rt_frames(h, fps),
                    "out_offset": rt_frames(x.frames - h, fps),
                    "parameters": {},
                    "enabled": true,
                    "metadata": { "cinecut": meta }
                }));
            }
        }
    }
    out
}

/// The project as an OTIO `Timeline.1` document.
pub fn to_otio(p: &Project) -> Value {
    let fps = p.settings.fps;
    let mut tracks = vec![track("V1", "Video", v1_items(p))];
    // Overlay video tracks, in drawing order, with gaps between their items.
    let overlays = p.overlay_layout();
    let mut names: Vec<String> = overlays.iter().map(|o| o.track.clone()).collect();
    names.dedup();
    for name in names {
        let mut children = Vec::new();
        let mut cursor = 0;
        for o in overlays.iter().filter(|o| o.track == name) {
            if o.start > cursor {
                children.push(gap(rt_frames(o.start - cursor, fps)));
            }
            children.extend(clip_items(
                p,
                &p.clips[&o.clip],
                (0, o.frames, fps.frames_to_time(o.frames)),
                o.src_in,
                rt_frames(o.frames, fps),
                fps,
            ));
            cursor = o.end();
        }
        tracks.push(track(&name, "Video", children));
    }
    // A2..A9: positioned audio, exact times, one OTIO track each.
    let audio = p.audio_layout();
    let mut ids: Vec<&str> = audio.iter().map(|x| x.track.as_str()).collect();
    ids.dedup();
    for id in ids {
        let mut children = Vec::new();
        let mut cursor = Time::ZERO;
        for x in audio.iter().filter(|x| x.track == id) {
            if x.start > cursor {
                children.push(gap(rt(x.start.saturating_sub(cursor), fps)));
            }
            let c = &p.clips[&x.clip];
            children.extend(clip_items(
                p,
                c,
                (0, c.frames(fps), x.end.saturating_sub(x.start)),
                x.src_in,
                rt(x.end.saturating_sub(x.start), fps),
                fps,
            ));
            cursor = x.end;
        }
        tracks.push(track(id, "Audio", children));
    }
    let markers: Vec<Value> = p
        .markers
        .iter()
        .map(|m| {
            json!({
                "OTIO_SCHEMA": "Marker.2",
                "name": m.label,
                "marked_range": range(rt(m.at, fps), rt_frames(0, fps)),
                "color": "RED",
                "comment": "",
                "metadata": {}
            })
        })
        .collect();
    let mut meta = json!({ "version": 1, "fps": format!("{}/{}", fps.num, fps.den),
        "size": [p.settings.width, p.settings.height] });
    if !p.titles.is_empty() {
        meta["titles"] = json!(p
            .title_layout()
            .iter()
            .map(|t| {
                let tt = &p.titles[&t.title];
                json!({ "id": tt.id, "text": tt.text, "start_frame": t.start, "frames": t.frames })
            })
            .collect::<Vec<_>>());
    }
    if let Some(st) = &p.subtitles {
        meta["subtitle_cues"] = json!(st.cues.len());
    }
    if let Some(l) = &p.settings.look {
        meta["look"] = json!(l);
    }
    if p.main_track()
        .items
        .iter()
        .any(|i| matches!(i, Item::Sequence { .. }))
    {
        meta["sequences_expanded"] = json!(true);
    }
    json!({
        "OTIO_SCHEMA": "Timeline.1",
        "name": p.name,
        "global_start_time": null,
        "metadata": { "cinecut": meta },
        "tracks": {
            "OTIO_SCHEMA": "Stack.1",
            "name": "tracks",
            "children": tracks,
            "effects": [],
            "markers": markers,
            "enabled": true,
            "source_range": null,
            "metadata": {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, Marker, MediaInfo, TransitionKind, VideoInfo};
    use crate::time::Speed;

    fn project() -> Project {
        let mut p = Project::new("Cut");
        p.settings.fps = Rate::fps(30);
        p.assets.insert(
            "a".into(),
            Asset {
                id: "a".into(),
                path: "/m/my clip.mp4".into(),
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
                    audio: None,
                    audio_streams: 0,
                },
            },
        );
        let mut c1 = Clip::new("c1", "a", Time::from_secs(1), Time::from_secs(3));
        c1.fade_in = Time::from_millis(500);
        let mut c2 = Clip::new("c2", "a", Time::from_secs(10), Time::from_secs(12));
        c2.speed = Speed::new(2, 1).unwrap();
        p.clips.insert("c1".into(), c1);
        p.clips.insert("c2".into(), c2);
        p.clips.insert(
            "c3".into(),
            Clip::new("c3", "a", Time::from_secs(20), Time::from_secs(22)),
        );
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip { clip: "c3".into() },
            Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: Time::from_millis(500),
                effect: None,
            },
            Item::Clip { clip: "c2".into() },
        ];
        p.markers.push(Marker {
            at: Time::from_secs(2),
            label: "drop".into(),
        });
        p
    }

    /// c3 (20..22 s, before a dissolve): 1x to 0.5x between 20.5 s and 21 s, and a freeze of
    /// 0.5 s at 21.5 s (motion frame 65, then 15 held frames).
    fn paced() -> Project {
        use crate::pace::{Freeze, SpeedKey};
        let mut p = project();
        let c3 = p.clips.get_mut("c3").unwrap();
        c3.speed_keys = vec![
            SpeedKey {
                at: Time::from_millis(20_500),
                speed: Speed::ONE,
            },
            SpeedKey {
                at: Time::from_secs(21),
                speed: Speed::new(1, 2).unwrap(),
            },
        ];
        c3.freezes = vec![Freeze {
            at: Some(Time::from_millis(21_500)),
            dur: Time::from_millis(500),
        }];
        p
    }

    #[test]
    fn ramps_and_freezes_go_out_as_each_format_can_say() {
        let p = paced();
        let c3 = &p.clips["c3"];
        assert_eq!(c3.frames(Rate::fps(30)), 110);
        // OTIO: what moves, then the held frames with FreezeFrame, then the rest (to the cut 7
        // frames into the dissolve), the keys and freezes in each piece's metadata.
        let v = to_otio(&p);
        let v1 = v["tracks"]["children"][0]["children"].as_array().unwrap();
        let pieces: Vec<&Value> = v1.iter().filter(|x| x["name"] == "c3").collect();
        let frames: Vec<f64> = (pieces.iter())
            .map(|x| x["source_range"]["duration"]["value"].as_f64().unwrap())
            .collect();
        assert_eq!(frames, [66.0, 15.0, 21.0]);
        assert_eq!(pieces[1]["effects"][0]["OTIO_SCHEMA"], "FreezeFrame.1");
        assert_eq!(
            pieces[1]["source_range"]["start_time"],
            rt(
                p.clips["c3"].pace(Rate::fps(30)).frame_src(65),
                Rate::fps(30)
            )
        );
        let v0 = pieces[0]["effects"][0]["time_scalar"].as_f64().unwrap();
        assert!(v0 > 0.5 && v0 < 1.0, "{v0}");
        assert_eq!(pieces[2]["effects"][0]["time_scalar"], json!(0.5));
        let meta = &pieces[2]["metadata"]["cinecut"];
        assert_eq!(meta["speed_keys"], json!(c3.speed_keys));
        assert_eq!(meta["freezes"], json!(c3.freezes));
        assert_eq!(meta["piece"], json!([3, 3]));
        // FCPXML: one timeMap of linear pieces, flat where the frame is held.
        let x = crate::fcpxml::to_fcpxml(&p);
        let clip = &x[x.find("name=\"c3\"").unwrap()..];
        let map = &clip[clip.find("<timeMap>").unwrap()..clip.find("</timeMap>").unwrap()];
        let values: Vec<&str> = (map.split("value=\"").skip(1))
            .map(|s| &s[..s.find('"').unwrap()])
            .collect();
        assert!(values.len() > 10, "{map}");
        assert_eq!(
            values.windows(2).filter(|w| w[0] == w[1]).count(),
            1,
            "{map}"
        );
        // EDL: one factor (the average) and the rest in comments.
        let edl = crate::edl::to_edl(&p);
        assert!(
            edl.contains("* CINECUT SPEED KEYS: (20.5s, 1), (21s, 0.5)")
                && edl.contains("* CINECUT FREEZE: at 21.5s for 0.5s"),
            "{edl}"
        );
        // A project without keys and freezes writes what it wrote before.
        let plain = to_otio(&project());
        assert!(!plain.to_string().contains("FreezeFrame") && !plain.to_string().contains("piece"));
    }

    #[test]
    fn v1_maps_clips_gaps_and_centred_dissolves() {
        let p = project();
        let v = to_otio(&p);
        assert_eq!(v["OTIO_SCHEMA"], "Timeline.1");
        let v1 = &v["tracks"]["children"][0];
        assert_eq!(
            (v1["name"].as_str(), v1["kind"].as_str()),
            (Some("V1"), Some("Video"))
        );
        let kids = v1["children"].as_array().unwrap();
        let schema: Vec<&str> = kids
            .iter()
            .map(|k| k["OTIO_SCHEMA"].as_str().unwrap())
            .collect();
        assert_eq!(
            schema,
            vec!["Clip.2", "Gap.1", "Clip.2", "Transition.1", "Clip.2"]
        );
        let val = |x: &Value| x["value"].as_f64().unwrap();
        // c1: 60 frames from source frame 30, with its fade in the metadata.
        assert_eq!(val(&kids[0]["source_range"]["start_time"]), 30.0);
        assert_eq!(val(&kids[0]["source_range"]["duration"]), 60.0);
        assert_eq!(kids[0]["metadata"]["cinecut"]["fade_in_s"], 0.5);
        assert_eq!(
            kids[0]["media_references"]["DEFAULT_MEDIA"]["target_url"],
            "file:///m/my%20clip.mp4"
        );
        // c3 (60f) dissolves into c2 (2 s at 2x = 30f) over 15 frames: the cut sits 7 frames
        // into the overlap, so c3 keeps 52 frames and c2 starts 7 frames (14 of source) in.
        assert_eq!(val(&kids[2]["source_range"]["duration"]), 52.0);
        assert_eq!(
            (val(&kids[3]["in_offset"]), val(&kids[3]["out_offset"])),
            (7.0, 8.0)
        );
        assert_eq!(val(&kids[4]["source_range"]["start_time"]), 300.0 + 14.0);
        assert_eq!(val(&kids[4]["source_range"]["duration"]), 23.0);
        assert_eq!(kids[4]["effects"][0]["time_scalar"], 2.0);
        // Item durations add up to the timeline: 60 + 30 + 52 + 23 = 165 = 60+30+60+30-15.
        let total: f64 = kids
            .iter()
            .filter(|k| k["OTIO_SCHEMA"] != "Transition.1")
            .map(|k| val(&k["source_range"]["duration"]))
            .sum();
        assert_eq!(total, p.total_frames() as f64);
        let m = &v["tracks"]["markers"][0];
        assert_eq!(
            (m["name"].as_str(), val(&m["marked_range"]["start_time"])),
            (Some("drop"), 60.0)
        );
        // It is valid JSON text.
        let text = serde_json::to_string_pretty(&v).unwrap();
        assert!(serde_json::from_str::<Value>(&text).is_ok());
    }

    #[test]
    fn a_grade_that_is_a_cdl_is_the_clips_cdl() {
        use crate::look::{Grade, Look};
        let mut p = project();
        p.clips.get_mut("c1").unwrap().look = Some(Box::new(Look {
            grade: Grade {
                saturation: 1.2,
                gamma: [1.0, 2.0, 1.0],
                ..Grade::default()
            },
            lut: None,
        }));
        p.clips.get_mut("c3").unwrap().look = Some(Box::new(Look {
            grade: Grade {
                exposure: 1.0,
                ..Grade::default()
            },
            lut: None,
        }));
        let v = to_otio(&p);
        let kids = v["tracks"]["children"][0]["children"].as_array().unwrap();
        assert_eq!(
            kids[0]["metadata"]["cdl"],
            json!({
                "asc_sop": { "slope": [1.0, 1.0, 1.0], "offset": [0.0, 0.0, 0.0], "power": [1.0, 0.5, 1.0] },
                "asc_sat": 1.2
            })
        );
        // The grade stays in metadata.cinecut as Cinecut keeps it, CDL or not.
        assert_eq!(
            kids[0]["metadata"]["cinecut"]["look"]["grade"]["saturation"],
            1.2
        );
        assert!(kids[2]["metadata"].get("cdl").is_none());
        assert_eq!(
            kids[2]["metadata"]["cinecut"]["look"]["grade"]["exposure"],
            1.0
        );
    }
}
