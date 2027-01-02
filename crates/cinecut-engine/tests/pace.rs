//! Time maps against real FFmpeg: speed ramps and freezes. Every output frame's frame code is the
//! source frame the model says it shows (the `fps` rule on the exact map: the latest source frame
//! whose timeline time rounds to at most the frame), for V1, overlays and clips with effects; a
//! range or a part that starts inside a ramp or a hold, and the halves of a split, show the frames
//! of the whole. The sound follows the map: clicks come out where the map puts them (within 10 ms,
//! once each), a freeze is silent, and ranges, parts and A2 beds hear the same.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_model::PlacedKind;
use cinecut_model::pace::Pace;
use cinecut_model::time::{FLICKS, Time};
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("pace.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> String {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// (color, frame code) of every frame of a 320x180 file.
fn codes(file: &Path) -> Vec<(&'static str, u32)> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args([
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "320x180", "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
        .as_chunks::<{ 320 * 180 * 3 }>()
        .0
        .iter()
        .map(|c| {
            let img = cinecut_perception::Image::from_rgb(320, 180, c.to_vec()).unwrap();
            (common::read_color(&img), common::read_framecode(&img))
        })
        .collect()
}

/// The source frame (of a 30 fps source whose frame j starts at j / 30 s) that clip frame `k`
/// shows: the latest source frame whose timeline time rounds to at most its motion frame.
fn shown(p: &Pace, k: i64) -> u32 {
    let m = p.motion_frame(k) as i128;
    let first = (p.src_in.0 as i128 * 30).div_euclid(FLICKS as i128) - 20;
    let mut best = first.max(0);
    for j in first.max(0)..first.max(0) + 2000 {
        let t = p.motion_timeline(Time((j * FLICKS as i128 / 30) as i64));
        // round(t · 30) ≤ m (halves away from zero), t in flicks.
        if (t.0 as i128) * 60 < (2 * m + 1) * FLICKS as i128 {
            best = j;
        } else {
            break;
        }
    }
    best as u32
}

/// The (color, code) every frame shows by the model: V1's, or a full-frame overlay's.
fn expected(e: &Engine) -> Vec<(&'static str, u32)> {
    let p = e.project();
    let color = |asset: &str| if asset == "red" { "red" } else { "blue" };
    let mut out = Vec::new();
    for x in p.layout() {
        let PlacedKind::Clip { asset, pace, .. } = &x.kind else {
            panic!("only clips here");
        };
        out.extend((0..x.frames).map(|k| (color(asset), shown(pace, k))));
    }
    for o in p.overlay_layout() {
        for k in 0..o.frames {
            out[(o.start + k) as usize] = (color(&o.asset), shown(&o.pace, k));
        }
    }
    out
}

fn same(got: &[(&str, u32)], want: &[(&str, u32)], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: frame count");
    let bad: Vec<String> = (got.iter().zip(want).enumerate())
        .filter(|(_, (g, w))| g != w)
        .map(|(k, (g, w))| format!("{k}: {g:?} != {w:?}"))
        .collect();
    assert!(
        bad.is_empty(),
        "{what}: {} frames differ: {:?}",
        bad.len(),
        &bad[..bad.len().min(12)]
    );
}

const SCRIPT: &str = r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
ramp = red | trim(0.5s, 3.5s) | speed(keys=[(1s, 1), (1.5s, 0.25), (2.5s, 0.25), (3s, 1)])
held = blue | trim(1s, 2s) | freeze(at=1.5s, dur=0.5s) | freeze(dur=0.2s)
fast = red | trim(0, 2s) | speed(2) | freeze(at=1s, dur=10f)
both = blue | trim(0, 2s) | speed(keys=[(0.5s, 1), (1s, 0.5)]) | freeze(at=0.8s, dur=5f)
timeline(ramp, held, fast, both)
"#;

#[test]
fn ramps_and_freezes_show_the_frames_of_the_map() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("pace");
    let mut e = engine(&dir);
    let text = eval(&mut e, SCRIPT);
    // 0.5 + 0.8 + 4 + 0.8 + 0.5 s; 1 s + 0.5 s + 0.2 s; 1 s + 10 f; 0.5 + 2/3 + 2 s + 5 f.
    assert!(
        text.contains("ramp[00:00.000+198f ramp 1x→0.25x→1x]")
            && text.contains("held[00:06.600+51f 2 freezes 0.7s]")
            && text.contains("fast[00:08.300+40f 2x freeze 0.333s@1s]")
            && text.contains("both[00:09.633+100f ramp 1x→0.5x freeze 0.167s@0.8s]"),
        "{text}"
    );
    assert!(text.contains("lint: clean"), "{text}");
    export(&mut e, "whole.mp4", None);
    let whole = codes(&dir.join("whole.mp4"));
    let want = expected(&e);
    same(&whole, &want, "whole");

    // Ranges that start inside the ramp's slow stretch, inside a hold, and inside a ramp with a
    // freeze show the whole's frames.
    for (from, to) in [(37, 61), (215, 230), (268, 290), (316, 340)] {
        let out = format!("range{from}.mp4");
        export(&mut e, &out, Some((&format!("{from}f"), &format!("{to}f"))));
        same(&codes(&dir.join(&out)), &whole[from..to], &out);
    }

    // The preview's labels name the source frame, and a frame a freeze repeats says so.
    let w = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("1s"), json!("7.2s")]),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(
        w.ok && w.text.contains("ramp@00:01.383\n") && w.text.contains("held@00:01.500 held"),
        "{}",
        w.text
    );

    // A preview from proxies of both sources shows the same frames.
    for id in ["red", "blue"] {
        let r = e.inspect(
            &InspectReq {
                q: Some("proxy".into()),
                id: Some(id.into()),
                ..Default::default()
            },
            &CancelToken::new(),
        );
        assert!(r.ok, "{}", r.text);
    }
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("preview.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok && r.text.contains("from proxies"), "{}", r.text);
    same(
        &codes(&dir.join("preview.mp4")),
        &whole,
        "preview from proxies",
    );

    // Split inside the slow stretch and inside a hold: the same frames.
    eval(&mut e, "split(ramp, at=2s)\nsplit(held, at=20f)");
    export(&mut e, "split.mp4", None);
    same(&codes(&dir.join("split.mp4")), &whole, "split");

    // Interchange says what it could not carry exactly.
    for (kind, out, says) in [
        ("edl", "cut.edl", "one average speed (M2) and comments"),
        ("fcpxml", "cut.fcpxml", "timeMaps of linear pieces"),
        ("otio", "cut.otio", "freezes as FreezeFrame pieces"),
    ] {
        let r = e.export(
            &ExportReq {
                kind: Some(kind.into()),
                out: Some(out.into()),
                from: None,
                to: None,
            },
            &CancelToken::new(),
        );
        assert!(r.ok && r.text.contains(says), "{}", r.text);
    }
}

#[test]
fn overlays_effects_and_parts_follow_the_map() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("pace_more");
    let mut e = engine(&dir);
    eval(&mut e, SCRIPT);
    // A ramp and a ramp with a freeze as full-frame overlays over a slow blue V1.
    eval(
        &mut e,
        r#"
timeline(blue | trim(0, 4s) | speed(0.5), blue | trim(0, 2s))
pip = place(ramp, at=0s)
pip2 = place(both, at=6.6s)
"#,
    );
    export(&mut e, "overlays.mp4", None);
    same(&codes(&dir.join("overlays.mp4")), &expected(&e), "overlays");
    // A range from inside the overlay's slow stretch decodes it from its start.
    export(&mut e, "overlay_range.mp4", Some(("100f", "120f")));
    same(
        &codes(&dir.join("overlay_range.mp4")),
        &codes(&dir.join("overlays.mp4"))[100..120],
        "overlay range",
    );

    // With an effect that changes nothing, the painted picture is decoded through the same map.
    eval(
        &mut e,
        r#"
effect same() { picture }
remove(pip)
remove(pip2)
timeline(ramp | same(), held | same(), fast, both | same())
"#,
    );
    export(&mut e, "painted.mp4", None);
    let painted = codes(&dir.join("painted.mp4"));
    same(&painted, &expected(&e), "painted");
    export(&mut e, "painted_range.mp4", Some(("215f", "230f")));
    same(
        &codes(&dir.join("painted_range.mp4")),
        &painted[215..230],
        "painted range",
    );

    // In parts: small overlays (away from the frame code and the colour) make part boundaries
    // inside the ramp's slow stretch.
    eval(&mut e, "timeline(ramp, held)");
    let v1 = expected(&e);
    eval(
        &mut e,
        r#"
o1 = place(blue | trim(0, 0.5s) | transform(scale=0.2, pos=(0.9, 0.9)), at=1s)
o2 = place(blue | trim(0, 0.5s) | transform(scale=0.2, pos=(0.9, 0.9)), at=5s)
"#,
    );
    // Cut by the input limit only, and without the cache of parts (D74), whose cuts follow the
    // content of the sources, which each encoder makes another.
    e.set_final_cache_limit(0);
    export(&mut e, "one.mp4", None);
    e.set_render_input_limit(3);
    let text = export(&mut e, "parts.mp4", None);
    assert!(text.contains(" parts, joined and verified"), "{text}");
    let one = codes(&dir.join("one.mp4"));
    assert_eq!(one.len(), 249);
    same(&codes(&dir.join("parts.mp4")), &one, "parts");
    // The small overlays leave the frame code and the colour to V1: the frames of the map.
    same(&one, &v1, "one");
}

/// `clicks.mov`: 10 s of a red frame code at 30 fps and uncompressed stereo sound with clicks (2 ms
/// bursts of 3 kHz, peak 0.8) every 250 ms from 100 ms.
fn click_clip(dir: &Path) {
    let picture = "color=c=red:s=320x180:r=30:d=10,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'";
    let sound = "aevalsrc='0.8*sin(2*PI*3000*t)*(0.5-0.5*cos(2*PI*mod(t-0.1\\,0.25)/0.002))*lt(mod(t-0.1\\,0.25)\\,0.002)':s=48000:c=stereo:d=10";
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound])
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p",
        ])
        .args(["-c:a", "pcm_s16le", "-shortest"])
        .arg(dir.join("clicks.mov"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// Times (s) where a file's sound first reaches 0.2, each followed by 50 ms of rest.
fn heard_clicks(file: &Path) -> Vec<f64> {
    let x = common::decode_audio(file, 0.0, 600.0);
    let mut out = Vec::new();
    let mut i = 0;
    while i < x.len() {
        if x[i].abs() > 0.2 {
            out.push(i as f64 / 48_000.0);
            i += 2400;
        } else {
            i += 1;
        }
    }
    out
}

/// Where the timeline's clicks are heard by the model: each clip's source clicks through its map
/// (none under a frozen frame), from the clip's start on V1, A2 or an overlay track, up to the end
/// of V1.
fn mapped_clicks(e: &Engine) -> Vec<f64> {
    let p = e.project();
    let fps = p.settings.fps;
    let end = (p
        .layout()
        .iter()
        .map(|x| fps.frames_to_time(x.start + x.frames)))
    .max()
    .unwrap_or(Time::ZERO);
    let mut clips: Vec<(Time, Pace)> = Vec::new();
    for x in p.layout() {
        if let PlacedKind::Clip { clip, pace, .. } = &x.kind
            && !p.clips[clip].mute
        {
            clips.push((fps.frames_to_time(x.start), (**pace).clone()));
        }
    }
    for a in p.audio_layout() {
        clips.push((a.start, p.clips[&a.clip].pace(fps)));
    }
    for o in p.overlay_layout() {
        clips.push((fps.frames_to_time(o.start), (*o.pace).clone()));
    }
    let mut out = Vec::new();
    for (start, pace) in clips {
        for k in 0..40 {
            let c = Time::from_millis(100 + 250 * k);
            if c < pace.src_in || c >= pace.src_out {
                continue;
            }
            let (a, b) = (pace.heard(c, false), pace.heard(c, true));
            if a == b && start.saturating_add(a) < end {
                out.push(start.saturating_add(a).as_secs_f64());
            }
        }
    }
    out.sort_by(f64::total_cmp);
    out
}

/// Every click heard once, within 10 ms of where the map puts it; the largest error.
fn on_time(got: &[f64], want: &[f64], what: &str) -> f64 {
    assert_eq!(
        got.len(),
        want.len(),
        "{what}: heard {got:?}, mapped {want:?}"
    );
    let err = (got.iter().zip(want)).fold(0.0f64, |m, (g, w)| m.max((g - w).abs()));
    assert!(
        err <= 0.010,
        "{what}: {:.1} ms off: {got:?} vs {want:?}",
        err * 1000.0
    );
    err
}

#[test]
fn the_sound_follows_the_map() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("pace_sound");
    click_clip(&dir);
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
k = load("clicks.mov")
slow = k | trim(0, 10s) | speed(keys=[(2s, 1), (4s, 0.25), (6s, 0.25), (8s, 1)])
stop = k | trim(1s, 3s) | freeze(at=2s, dur=0.5s)
fast = k | trim(0, 10s) | speed(keys=[(1s, 1), (5s, 3)])
timeline(slow, stop, fast)
"#,
    );
    export(&mut e, "whole.mp4", None);
    let whole = heard_clicks(&dir.join("whole.mp4"));
    let want = mapped_clicks(&e);
    let err = on_time(&whole, &want, "whole");
    eprintln!(
        "clicks: {} on time, largest error {:.2} ms",
        want.len(),
        err * 1000.0
    );

    // The freeze is silent, with 5 ms ramps outside: stop starts at 18.4 s; its frozen frame
    // (clip time 1 s) and the 15 frames after it are silent.
    let x = common::decode_audio(&dir.join("whole.mp4"), 19.41, 0.5);
    let rms = (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
    assert!(rms < 1e-3, "rms in the freeze {rms}");

    // A range from inside the slow stretch, and a part boundary there, hear the same.
    export(&mut e, "range.mp4", Some(("200f", "330f")));
    let range: Vec<f64> = whole
        .iter()
        .filter(|&&t| (200.0 / 30.0..330.0 / 30.0).contains(&t))
        .map(|t| t - 200.0 / 30.0)
        .collect();
    on_time(&heard_clicks(&dir.join("range.mp4")), &range, "range");
    eval(
        &mut e,
        r#"
o1 = place(k | trim(0, 0.5s) | mute | transform(scale=0.2, pos=(0.9, 0.9)), at=5s)
o2 = place(k | trim(0, 0.5s) | mute | transform(scale=0.2, pos=(0.9, 0.9)), at=9s)
"#,
    );
    e.set_final_cache_limit(0);
    e.set_render_input_limit(2);
    let text = export(&mut e, "parts.mp4", None);
    assert!(text.contains(" parts, joined and verified"), "{text}");
    let (a, b) = (
        common::decode_audio(&dir.join("whole.mp4"), 0.0, 60.0),
        common::decode_audio(&dir.join("parts.mp4"), 0.0, 60.0),
    );
    assert_eq!(a.len(), b.len());
    let max = (a.iter().zip(&b)).fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
    assert!(max < 1e-3, "parts differ from the whole by {max}");
    e.set_render_input_limit(300);
    e.set_final_cache_limit(cinecut_engine::FINAL_CACHE_BYTES);

    // Split inside the slow stretch and inside the hold: each half is stretched from its own
    // start along the same map, so the clicks stay on time and the hold stays silent.
    eval(&mut e, "split(slow, at=3s)\nsplit(stop, at=40f)");
    export(&mut e, "split.mp4", None);
    let err = on_time(&heard_clicks(&dir.join("split.mp4")), &want, "split");
    eprintln!("after split: largest error {:.2} ms", err * 1000.0);
    let x = common::decode_audio(&dir.join("split.mp4"), 19.41, 0.5);
    let rms = (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
    assert!(rms < 1e-3, "rms in the freeze after split {rms}");

    // An A2 bed of a ramp and the sound of an overlay with a ramp and a freeze, over a muted V1,
    // are heard where their maps put them.
    eval(
        &mut e,
        r#"
remove(o1)
remove(o2)
timeline(k | trim(0, 10s) | mute, k | trim(0, 10s) | mute)
bed = music(k | trim(0, 6s) | speed(keys=[(1s, 1), (2s, 0.5)]), at=0.5s, volume=0db)
pip = place(k | trim(2s, 5s) | speed(keys=[(3s, 1), (4s, 0.5)]) | freeze(at=4.5s, dur=0.3s) | transform(scale=0.3), at=12s)
"#,
    );
    export(&mut e, "layers.mp4", None);
    let want = mapped_clicks(&e);
    assert!(want.iter().filter(|&&t| t > 12.0).count() >= 10, "{want:?}");
    on_time(
        &heard_clicks(&dir.join("layers.mp4")),
        &want,
        "bed and overlay",
    );

    // A loudness target measures the mix the render hears (stretched sounds included).
    eval(&mut e, "project(fps=30, size=(320,180), loudness=-30)");
    export(&mut e, "loud.mp4", None);
    let (lufs, _) = common::ebur128(&dir.join("loud.mp4"));
    assert!((lufs + 30.0).abs() < 1.0, "{lufs:.2} LUFS");
}

#[test]
fn the_most_keys_and_freezes_a_clip_may_have_render_exactly() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("pace_most");
    let mut e = engine(&dir);
    // 64 keys alternating 0.5x and 2x every 1/16 s of source, and 64 one-frame freezes: FFmpeg
    // takes the expressions, and every frame is the model's.
    let keys: Vec<String> = (0..64)
        .map(|i| {
            format!(
                "({}s, {})",
                i as f64 / 16.0,
                if i % 2 == 0 { "0.5" } else { "2" }
            )
        })
        .collect();
    let freezes: String = (0..64)
        .map(|j| format!(" | freeze(at={:.2}s, dur=1f)", 0.03 + 0.06 * j as f64))
        .collect();
    let text = eval(
        &mut e,
        &format!(
            "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nm = red | speed(keys=[{}]){freezes}\ntimeline(m)",
            keys.join(", ")
        ),
    );
    assert!(
        text.contains("m[00:00.000+") && text.contains("64 freezes"),
        "{text}"
    );
    export(&mut e, "most.mp4", None);
    let whole = codes(&dir.join("most.mp4"));
    same(&whole, &expected(&e), "64 keys and 64 freezes");
    export(&mut e, "range.mp4", Some(("50f", "90f")));
    same(&codes(&dir.join("range.mp4")), &whole[50..90], "range");
}

#[test]
fn reopened_undone_and_hand_edited_projects() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("pace_file");
    let file = dir.join("pace.cinecut");
    let mut e = engine(&dir);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nm = red | trim(0, 3s)\ntimeline(m)",
    );
    // The file without its session revision, which an undo moves on.
    let text_of = |f: &Path| {
        let s = std::fs::read_to_string(f).unwrap();
        (s.lines())
            .filter(|l| !l.trim_start().starts_with("\"saved_rev\""))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let plain = text_of(&file);
    let plain_id = e.project().content_id();
    let text = eval(
        &mut e,
        "m = m | speed(keys=[(1s, 1), (2s, 0.5)]) | freeze(at=1.5s, dur=0.5s)",
    );
    assert!(text.contains("m[00:00.000+"), "{text}");
    let id = e.project().content_id();
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["version"], 3);
    // Another session on the file has the same clip and map.
    drop(e);
    let mut e = engine(&dir);
    assert_eq!(e.project().content_id(), id);
    let pace = e.project().clips["m"].pace(e.project().settings.fps);
    // 1 s at 1x, 2 / 1.5 s slowing to 0.5x, 2 s at 0.5x: 130 frames, and 15 held.
    assert_eq!((pace.frames(), pace.holds().len()), (145, 1));
    // Undo gives back the plain clip and its file byte for byte (version 1 again).
    let r = e.tx("undo", None, None);
    assert!(r.ok, "{}", r.text);
    assert_eq!(e.project().content_id(), plain_id);
    assert!(text_of(&file) == plain, "the file after undo differs");
    drop(e);

    // A file edited by hand with keys and freezes no validation allows is opened, refused by
    // lint and never rendered.
    let mut v = v;
    let cases = [
        (
            json!([{"at": 0, "speed": {"num": 0, "den": 0}}, {"at": i64::MAX, "speed": {"num": u32::MAX, "den": 1}}]),
            json!([{"at": i64::MIN, "dur": i64::MAX}, {"dur": -5}]),
        ),
        (
            json!([{"at": 705600000, "speed": {"num": 1, "den": 3}}, {"at": 705600000, "speed": {"num": 2, "den": 1}}]),
            json!([{"dur": i64::MAX}]),
        ),
        (
            json!(
                (0..65)
                    .map(|i| json!({"at": i * 1000, "speed": {"num": 1 + i % 2, "den": 1}}))
                    .collect::<Vec<_>>()
            ),
            json!((0..65).map(|_| json!({"dur": 1})).collect::<Vec<_>>()),
        ),
    ];
    for (keys, freezes) in cases {
        v["clips"]["m"]["speed_keys"] = keys;
        v["clips"]["m"]["freezes"] = freezes;
        std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
        let mut e = engine(&dir);
        let lint = e
            .inspect(
                &InspectReq {
                    q: Some("lint".into()),
                    ..Default::default()
                },
                &CancelToken::new(),
            )
            .text;
        assert!(
            lint.contains("BAD_SPEED") && lint.contains("BAD_FREEZE"),
            "{lint}"
        );
        let r = e.export(
            &ExportReq {
                kind: Some("final".into()),
                out: Some("bad.mp4".into()),
                from: None,
                to: None,
            },
            &CancelToken::new(),
        );
        assert!(!r.ok, "{}", r.text);
        assert!(!dir.join("bad.mp4").exists());
    }
}

#[test]
fn a_cancelled_render_of_a_ramp_leaves_nothing() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("pace_cancel");
    click_clip(&dir);
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
k = load("clicks.mov")
timeline(k | speed(keys=[(1s, 1), (2s, 0.1)]) | freeze(at=5s, dur=3s))
"#,
    );
    let before: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        c.cancel();
    });
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("film.mp4".into()),
            from: None,
            to: None,
        },
        &cancel,
    );
    t.join().unwrap();
    assert!(!r.ok && r.text.contains("cancel"), "{}", r.text);
    let after: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(after, before, "no output and no working folder");
}
