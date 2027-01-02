//! End-to-end tests against real FFmpeg: import, perceive, edit, roll back, render, verify
//! frame-accurate content and audio, persist.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Time;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).expect("fs policy"),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .expect("engine")
}

#[test]
fn frame_accurate_edit_render_and_audio() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("accurate");
    let mut e = engine(&dir, None);
    let c = CancelToken::new();
    let script = r#"
project("Accuracy", fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
r1 = red | trim(1s, 2s)
b1 = blue | trim(15f, 45f)
timeline(r1, b1)
"#;
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("OK rev=1") && r.text.contains("+red") && r.text.contains("V1: 2 clips"),
        "{}",
        r.text
    );
    assert!(r.text.contains("preview: none"), "{}", r.text);

    let out = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("out.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(out.ok, "{}", out.text);
    assert_eq!(out.data["frames"], json!(60), "{}", out.text);
    assert!(out.text.contains("verified"));
    // Times in replies are seconds; the parts from the cache are named.
    assert_eq!(out.data["expected_duration"], json!(2.0), "{}", out.data);
    let d = out.data["duration"].as_f64().unwrap();
    assert!((d - 2.0).abs() < 0.05, "{}", out.data);
    assert_eq!(out.data["reused"], json!({ "pictures": 0, "sounds": 0 }));
    let file = dir.join("out.mp4");
    let backend = e.backend().unwrap().clone();
    // Golden frames: timeline frame k shows the expected source frame of the expected file.
    for (k, color, code) in [
        (0, "red", 30),
        (29, "red", 59),
        (30, "blue", 15),
        (59, "blue", 44),
    ] {
        let t = cinecut_model::Rate::fps(30).frames_to_time(k);
        let img = extract_frame(&backend, &file, t, 320, 180, &c).unwrap();
        assert_eq!(common::read_color(&img), color, "frame {k}");
        assert_eq!(common::read_framecode(&img), code, "frame {k}");
    }
    // Audio: first second is the 440 Hz source, second second the 880 Hz source.
    let a = common::decode_audio(&file, 0.1, 0.8);
    let b = common::decode_audio(&file, 1.1, 0.8);
    let (fa, fb) = (
        common::zero_cross_hz(&a, 48000),
        common::zero_cross_hz(&b, 48000),
    );
    assert!((fa - 440.0).abs() < 15.0, "first half {fa} Hz");
    assert!((fb - 880.0).abs() < 15.0, "second half {fb} Hz");
    assert!(
        e.tx("status", None, None)
            .text
            .contains("export: fresh (out.mp4)")
    );

    // Revise: the export becomes stale.
    let r = e.eval("b1 = blue | trim(2s, 3s)", &EvalOpts::default(), &c);
    assert!(r.ok && r.text.contains("diff: ~b1"), "{}", r.text);
    assert!(
        r.text.contains("export: stale (out.mp4, rev 1)"),
        "{}",
        r.text
    );
}

fn status(e: &mut Engine) -> String {
    let r = e.inspect(
        &InspectReq {
            q: Some("status".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// The status of the export is what the disk shows: after a restart, after the edit changed
/// and back, and once the file is deleted or replaced. The preview of the current state is found
/// in the cache by a new process too.
#[test]
fn export_state_is_told_from_the_disk() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("export-state");
    let c = CancelToken::new();
    let final_out = |e: &mut Engine| {
        let r = e.export(
            &ExportReq {
                kind: Some("final".into()),
                out: Some("out.mp4".into()),
                ..Default::default()
            },
            &c,
        );
        assert!(r.ok, "{}", r.text);
    };
    let script = "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nr1 = red | trim(1s, 2s)\ntimeline(r1)";
    {
        let mut e = engine(&dir, Some("edit.cinecut"));
        assert!(e.eval(script, &EvalOpts::default(), &c).ok);
        final_out(&mut e);
        let r = e.export(
            &ExportReq {
                kind: Some("preview".into()),
                ..Default::default()
            },
            &c,
        );
        assert!(r.ok, "{}", r.text);
        assert!(status(&mut e).contains("export: fresh (out.mp4)"));
    }
    // A new process: the export noted beside the project, the preview found in the cache.
    let mut e = engine(&dir, Some("edit.cinecut"));
    let s = status(&mut e);
    assert!(s.contains("export: fresh (out.mp4)"), "{s}");
    assert!(s.contains("preview: fresh ("), "{s}");
    let r = e.eval("r1 = red | trim(1s, 1.5s)", &EvalOpts::default(), &c);
    assert!(
        r.text.contains("export: stale (out.mp4, rev 1)"),
        "{}",
        r.text
    );
    drop(e);
    let mut e = engine(&dir, Some("edit.cinecut"));
    assert!(status(&mut e).contains("export: stale (out.mp4, rev 1)"));
    assert!(
        e.tx("undo", None, None)
            .text
            .contains("export: fresh (out.mp4)")
    );
    // Deleted, then replaced by another file: no export any more, in this process and the next.
    std::fs::remove_file(dir.join("out.mp4")).unwrap();
    assert!(status(&mut e).contains("export: none (out.mp4 is gone)"));
    final_out(&mut e);
    std::fs::copy(dir.join("blue.mp4"), dir.join("out.mp4")).unwrap();
    let s = status(&mut e);
    assert!(
        s.contains("export: none (out.mp4 changed after it was written)"),
        "{s}"
    );
    drop(e);
    let mut e = engine(&dir, Some("edit.cinecut"));
    let s = status(&mut e);
    assert!(
        s.contains("export: none (out.mp4 changed after it was written)"),
        "{s}"
    );
    // The project file's bytes do not depend on the export.
    let before = std::fs::read(dir.join("edit.cinecut")).unwrap();
    final_out(&mut e);
    assert_eq!(std::fs::read(dir.join("edit.cinecut")).unwrap(), before);
    assert!(status(&mut e).contains("export: fresh (out.mp4)"));
    drop(e);
    // An export made before a fix of the renderer is stale, and so is one whose note does not
    // say what made it; a fix of drawings does not concern a film without any.
    let note = dir.join("edit.cinecut.history/export.json");
    let text = std::fs::read_to_string(&note).unwrap();
    let noted = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut n: serde_json::Value = serde_json::from_str(&text).unwrap();
        change(&mut n);
        std::fs::write(&note, n.to_string()).unwrap();
        status(&mut engine(&dir, Some("edit.cinecut")))
    };
    let before = "export: stale (out.mp4, made before a fix of the renderer)";
    let s = noted(&|n| n["renderer"]["render"] = json!(1));
    assert!(s.contains(before), "{s}");
    let s = noted(&|n| {
        n.as_object_mut().unwrap().remove("renderer").unwrap();
    });
    assert!(s.contains(before), "{s}");
    let s = noted(&|n| n["renderer"]["drawings"] = json!(0));
    assert!(s.contains("export: fresh (out.mp4)"), "{s}");
    // The renderer before looks were baked exactly (D69): a film without a look is told stale
    // too, as after every fix (the line cannot tell whether a fix shows in a film), and so is a
    // graded one.
    let last = json!(cinecut_media::render::RENDER_VERSION - 1);
    let s = noted(&|n| n["renderer"]["render"] = last.clone());
    assert!(s.contains(before), "{s}");
    let mut e = engine(&dir, Some("edit.cinecut"));
    let graded = "r1 = red | trim(1s, 2s) | grade(exposure=0.3, contrast=1.1, saturation=1.2)";
    assert!(e.eval(graded, &EvalOpts::default(), &c).ok);
    final_out(&mut e);
    assert!(status(&mut e).contains("export: fresh (out.mp4)"));
    drop(e);
    let text = std::fs::read_to_string(&note).unwrap();
    let mut n: serde_json::Value = serde_json::from_str(&text).unwrap();
    n["renderer"]["render"] = last;
    std::fs::write(&note, n.to_string()).unwrap();
    let s = status(&mut engine(&dir, Some("edit.cinecut")));
    assert!(s.contains(before), "{s}");
    std::fs::write(&note, &text).unwrap();
    // A note that names a file outside the allowed roots is not followed.
    let inside = dir.canonicalize().unwrap().join("out.mp4");
    let moved = text.replace(&inside.display().to_string(), "/etc/hosts.mp4");
    assert_ne!(text, moved);
    std::fs::write(&note, moved).unwrap();
    let mut e = engine(&dir, Some("edit.cinecut"));
    let s = status(&mut e);
    assert!(s.contains("export: none") && !s.contains("hosts"), "{s}");
}

/// The previews folder has a limit: an older state's preview makes room for a new one, the
/// current state's stays however little room there is, and the older state is rendered again
/// when it is back.
#[test]
fn old_previews_make_room_for_new_ones() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("preview-room");
    let c = CancelToken::new();
    let mut e = engine(&dir, None);
    e.set_preview_cache_limit(1);
    let preview = |e: &mut Engine, end: &str| -> std::path::PathBuf {
        let script = format!(
            "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nr1 = red | trim(1s, {end})\ntimeline(r1)"
        );
        assert!(e.eval(&script, &EvalOpts::default(), &c).ok);
        let r = e.export(
            &ExportReq {
                kind: Some("preview".into()),
                ..Default::default()
            },
            &c,
        );
        assert!(r.ok && r.text.contains("preview: fresh ("), "{}", r.text);
        r.data["path"].as_str().unwrap().into()
    };
    let first = preview(&mut e, "1.5s");
    let second = preview(&mut e, "1.8s");
    // Both were used just now.
    assert!(first.is_file() && second.is_file());
    let hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    for f in [&first, &second] {
        let f = std::fs::File::options().append(true).open(f).unwrap();
        f.set_modified(hours_ago).unwrap();
    }
    let third = preview(&mut e, "2s");
    assert!(!first.is_file() && !second.is_file() && third.is_file());
    assert_eq!(preview(&mut e, "1.5s"), first);
    assert!(first.is_file());
}

#[test]
fn invalid_edits_roll_back() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("rollback");
    let mut e = engine(&dir, None);
    let c = CancelToken::new();
    assert!(
        e.eval(
            "red = load(\"red.mp4\")\nr1 = red | trim(0, 2s)\ntimeline(r1)",
            &EvalOpts::default(),
            &c
        )
        .ok
    );
    let before = e.project().clone();
    // Out of the source range: rejected by the evaluator.
    let r = e.eval(
        "r2 = red | trim(1s, 9s)\ntimeline(r1, r2)",
        &EvalOpts::default(),
        &c,
    );
    assert!(
        !r.ok && r.text.contains("outside the source") && r.text.contains("rolled back: rev=1"),
        "{}",
        r.text
    );
    // A later statement fails: earlier statements in the same script are undone too.
    let r = e.eval(
        "r3 = red | trim(0, 1s)\nappend(r3)\nnope(1)",
        &EvalOpts::default(),
        &c,
    );
    assert!(
        !r.ok && r.text.contains("unknown function 'nope'"),
        "{}",
        r.text
    );
    // Strict validation: a fade longer than the clip. The diagnostics that stopped it are in the
    // data too.
    let r = e.eval("r1 = r1 | fade_in(5s)", &EvalOpts::default(), &c);
    assert!(!r.ok && r.text.contains("BAD_FADE"), "{}", r.text);
    let bad = (r.data["diagnostics"].as_array().unwrap().iter())
        .find(|d| d["code"] == "BAD_FADE")
        .unwrap_or_else(|| panic!("{}", r.data));
    assert_eq!(
        (&bad["severity"], &bad["object"], &bad["range"]),
        (&json!("error"), &json!("r1"), &json!(null)),
        "{bad}"
    );
    // Paths outside the roots are refused.
    let r = e.eval("x = load(\"/etc/hosts.mp4\")", &EvalOpts::default(), &c);
    assert!(!r.ok, "{}", r.text);
    assert_eq!(*e.project(), before);
    assert_eq!(e.rev(), 1);
    // Undo/redo/checkpoints.
    assert!(e.tx("checkpoint", Some("one"), None).ok);
    assert!(
        e.eval("r1 = red | trim(0, 1s)", &EvalOpts::default(), &c)
            .ok
    );
    assert!(e.tx("undo", None, None).ok);
    assert_eq!(e.project().clips["r1"].src_out, Time::from_secs(2));
    assert!(e.tx("redo", None, None).ok);
    assert_eq!(e.project().clips["r1"].src_out, Time::from_secs(1));
    let r = e.tx("rollback", Some("one"), None);
    assert!(r.ok && r.text.contains("~r1"), "{}", r.text);
    assert_eq!(e.project().clips["r1"].src_out, Time::from_secs(2));
    // Refuses to overwrite source media.
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("red.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        !r.ok && r.text.contains("refusing to overwrite"),
        "{}",
        r.text
    );
    // Without strict the edit is kept, and a render of it is refused with the same data.
    let loose = EvalOpts {
        strict: false,
        ..EvalOpts::default()
    };
    assert!(e.eval("r1 = r1 | fade_in(5s)", &loose, &c).ok);
    let w = e.watch(
        &WatchReq {
            target: "timeline".into(),
            ..Default::default()
        },
        &c,
    );
    assert!(
        !w.ok && w.text.contains("timeline has errors"),
        "{}",
        w.text
    );
    assert_eq!(w.data["diagnostics"][0]["code"], "BAD_FADE", "{}", w.data);
    let x = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some("never.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(!x.ok && !dir.join("never.mp4").exists(), "{}", x.text);
    assert_eq!(x.data["diagnostics"][0]["code"], "BAD_FADE", "{}", x.data);
    let l = e.inspect(
        &InspectReq {
            q: Some("lint".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        l.ok && l.data["diagnostics"]
            .as_array()
            .is_some_and(|d| d.iter().any(|d| d["code"] == "BAD_FADE")),
        "{}",
        l.data
    );
}

#[test]
fn perception_sheets_shots_audio_and_timeline() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("perception");
    let mut e = engine(&dir, None);
    let c = CancelToken::new();
    assert!(
        e.eval(
            "reel = load(\"shots.mp4\")\npal = load(\"pal43.mp4\")",
            &EvalOpts::default(),
            &c
        )
        .ok
    );

    let r = e.watch(
        &WatchReq {
            target: "reel".into(),
            n: Some(8),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.images.len(), 1);
    assert_eq!(&r.images[0].data[..2], &[0xFF, 0xD8], "JPEG");
    assert!(r.text.contains("#1 reel 00:00.500"), "{}", r.text);
    assert_eq!(r.data["frames"].as_array().unwrap().len(), 8);

    let r = e.watch(
        &WatchReq {
            target: "reel".into(),
            mode: Some("shots".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let frames = r.data["frames"].as_array().unwrap();
    let starts: Vec<&str> = frames
        .iter()
        .map(|f| f["shot_start"].as_str().unwrap())
        .collect();
    assert_eq!(
        starts,
        vec!["00:00.000", "00:02.000", "00:03.000", "00:05.000"],
        "{}",
        r.text
    );

    let info = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("reel".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        info.text.contains("black: 00:02.000-00:03.000"),
        "{}",
        info.text
    );
    assert!(
        info.text.contains("frozen: 00:03.000-00:05.000"),
        "{}",
        info.text
    );
    // The analysis in seconds; the asset as the project file has it (flicks).
    let v = &info.data["video_analysis"];
    assert_eq!(
        (&v["black"], &v["frozen"]),
        (&json!([[2.0, 3.0]]), &json!([[3.0, 5.0]])),
        "{v}"
    );
    assert_eq!(v["shots"][0]["start"], json!(0.0), "{v}");
    assert!(v.get("version").is_none(), "{v}");
    assert_eq!(
        info.data["asset"]["media"]["duration"],
        json!(e.project().assets["reel"].media.duration.0)
    );

    let r = e.watch(
        &WatchReq {
            target: "reel".into(),
            mode: Some("audio".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.contains("silence (< -45 dBFS, >= 0.4s): 00:02.0"),
        "{}",
        r.text
    );

    let r = e.watch(
        &WatchReq {
            target: "pal".into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("1.2s"), json!(2)]),
            size: Some(640),
            format: Some("png".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.images.len(), 2);
    assert_eq!((r.images[0].width, r.images[0].height), (640, 480));
    assert_eq!(&r.images[0].data[1..4], b"PNG");
    assert!(r.text.contains("#1 pal 00:01.200"), "{}", r.text);

    // Semantic selection from the shot index, an analysis-aware lint, and the rendered timeline.
    let script = "project(fps=30, size=(320,180))\nbars = reel | shot(3)\nopen = reel | shot(1)\ntimeline(open, bars, pal | trim(0, 1s))";
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("FROZEN_FRAMES bars"), "{}", r.text);
    // Lint in the data, timed in seconds of the timeline.
    let l = e.inspect(
        &InspectReq {
            q: Some("lint".into()),
            ..Default::default()
        },
        &c,
    );
    let frozen = (l.data["diagnostics"].as_array().unwrap().iter())
        .find(|d| d["code"] == "FROZEN_FRAMES")
        .unwrap_or_else(|| panic!("{}", l.data));
    let range: Vec<f64> = (frozen["range"].as_array().unwrap().iter())
        .map(|t| t.as_f64().unwrap())
        .collect();
    assert!(
        range.len() == 2 && 0.0 <= range[0] && range[0] < range[1] && range[1] < 10.0,
        "{frozen}"
    );
    assert_eq!(e.project().clips["bars"].src_in, Time::from_secs(3));
    let r = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("shots".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("rendered a preview"), "{}", r.text);
    assert!(
        r.text.contains("| open@00:01.000") && r.text.contains("| bars@00:04.000"),
        "{}",
        r.text
    );
    assert!(e.tx("status", None, None).text.contains("preview: fresh"));
    let r = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("audio".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    // The pal43 clip has no audio: the rendered mix is silent from 4 s to 5 s.
    assert!(r.text.contains("00:04.000-00:05.000"), "{}", r.text);

    // Annotations persist and are searchable.
    assert!(e.eval("best = annotate(reel, 3s, 5s, \"color bars, static\", tags=[\"slate\"], evidence=[4s])", &EvalOpts::default(), &c).ok);
    let r = e.inspect(
        &InspectReq {
            q: Some("annotations".into()),
            tag: Some("slate".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(
        r.text
            .contains("best reel 00:03.000-00:05.000 \"color bars, static\""),
        "{}",
        r.text
    );
}

#[test]
fn project_persists_and_reopens() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("persist");
    let c = CancelToken::new();
    {
        let mut e = engine(&dir, Some("edit.cinecut"));
        assert!(e.eval("red = load(\"red.mp4\")\nr1 = red | trim(0.5s, 1.5s) | fade_out(0.2s)\ntimeline(r1, gap(500ms), red | trim(3s, 4s) | mute)", &EvalOpts::default(), &c).ok);
    }
    let text = std::fs::read_to_string(dir.join("edit.cinecut")).unwrap();
    assert!(text.contains("\"format\": \"cinecut-project\""));
    let mut e = engine(&dir, Some("edit.cinecut"));
    assert_eq!(e.project().main_track().items.len(), 3);
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("preview.mp4".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.data["frames"], json!(75));
    assert_eq!(r.data["width"], json!(640));
    // Range render of the middle of the timeline.
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("range.mp4".into()),
            from: Some(json!("0.5s")),
            to: Some(json!("2s")),
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(r.data["frames"], json!(45));
}

/// The footage a script loads by name is probed side by side before the script runs (P14.5):
/// here the script stops on its first line, and the three files inside the roots are kept all
/// the same; the loads of the next script find them, with the fingerprints of the files.
#[test]
fn footage_a_script_loads_is_probed_before_it_runs() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("probe-ahead");
    let mut e = engine(&dir, None);
    let probes = || {
        std::fs::read_dir(dir.join(".cache/v1/probe"))
            .map(|d| d.count())
            .unwrap_or(0)
    };
    let r = e.eval(
        "x = nothing_of_that_name()\na = load(\"red.mp4\")\nb = load(\"blue.mp4\")\nc = load(\"shots.mp4\")\nd = load(\"/nowhere/else.mp4\")\nf = load(\"missing.mp4\")",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(!r.ok, "{}", r.text);
    assert_eq!(probes(), 3, "{}", r.text);
    let r = e.eval(
        "a = load(\"red.mp4\")\nb = load(\"blue.mp4\")\nc = load(\"shots.mp4\")",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    for (id, file) in [("a", "red.mp4"), ("b", "blue.mp4"), ("c", "shots.mp4")] {
        let fp = cinecut_media::probe::fingerprint(&dir.join(file)).unwrap();
        assert_eq!(e.project().assets[id].fingerprint, fp);
    }
    assert_eq!(probes(), 3);
}
