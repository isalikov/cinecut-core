//! Watching the timeline renders only what is looked at, by the faster route: sparse frames one
//! by one, close or many frames as one range, none when all of the revision is rendered, and
//! the audio of the requested range — with timeline times shown. A printed time names its
//! frame again.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use serde_json::json;

#[test]
fn timeline_watch_renders_only_the_frames_it_shows() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("watch-range");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    // 12 clips of 3 s, alternating red and blue: 36 s.
    let mut src = String::from(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n",
    );
    let mut names = Vec::new();
    for i in 0..12 {
        src.push_str(&format!(
            "c{i} = {} | trim(0.5s, 3.5s)\n",
            if i % 2 == 0 { "red" } else { "blue" }
        ));
        names.push(format!("c{i}"));
    }
    src.push_str(&format!("timeline({})", names.join(", ")));
    let r = e.eval(&src, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);

    let watch = |e: &mut Engine, v: serde_json::Value| {
        let req: WatchReq = serde_json::from_value(v).unwrap();
        let r = e.watch(&req, &c);
        assert!(r.ok, "{}", r.text);
        r
    };
    // A sheet over the whole timeline: one frame per pick.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "sheet", "n": 4}),
    );
    assert!(r.text.contains("rendered 4 single frames"), "{}", r.text);
    // Frames close together: one short range.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "frames", "times": ["7s", "8s"]}),
    );
    assert!(
        r.text.contains("rendered a preview of 00:07.000-00:08.033"),
        "{}",
        r.text
    );
    let clips: Vec<&str> = r.data["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["clip"].as_str().unwrap())
        .collect();
    assert_eq!(clips, vec!["c2", "c2"], "{}", r.data);
    // Audio of a range, shown on the timeline clock.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "audio", "from": "10s", "to": "12s"}),
    );
    assert!(r.text.contains("00:10.000-00:12.000"), "{}", r.text);
    // Many frames over the whole timeline: one range is faster than 12 renders of a frame.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "sheet", "n": 12}),
    );
    assert!(
        r.text.contains("rendered a preview of 00:01.500-00:34.533"),
        "{}",
        r.text
    );
    // Once all of the revision is rendered (for its sound), frames far apart come from it.
    watch(&mut e, json!({"target": "timeline", "mode": "audio"}));
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "frames", "times": ["2s", "30s"]}),
    );
    assert!(!r.text.contains("rendered"), "{}", r.text);
}

/// The printed start of a clip, `MM:SS.mmm`, from `inspect q=timeline`.
fn printed_start(timeline: &str, clip: &str) -> String {
    let line = timeline
        .lines()
        .find(|l| l.contains(&format!(". {clip} T ")))
        .unwrap_or_else(|| panic!("{clip} in {timeline}"));
    line.split(" T ").nth(1).unwrap()[..9].to_string()
}

#[test]
fn a_printed_time_names_its_frame_again() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("printed-times");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    // red.mp4 is 30 fps; its frame 37 starts at 1.2333 s, printed 1.233 (just before it).
    for rate in ["30", "29.97", "59.94", "23.976"] {
        let r = e.eval(
            &format!(
                "project(fps={rate}, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n\
                 a = blue | trim(0s, 1.4s)\nb = red | trim(1.233s, 2.5s)\ntimeline(a, b)"
            ),
            &EvalOpts {
                replace: true,
                ..EvalOpts::default()
            },
            &c,
        );
        assert!(r.ok, "{rate}: {}", r.text);
        let t = e.inspect(
            &serde_json::from_value(json!({"q": "timeline"})).unwrap(),
            &c,
        );
        let at = printed_start(&t.text, "b");
        let mins: f64 = at[..2].parse().unwrap();
        let secs = mins * 60.0 + at[3..].parse::<f64>().unwrap();
        // The printed start of b, given back: b's first frame, labelled with the same time.
        let req: WatchReq = serde_json::from_value(json!({
            "target": "timeline", "mode": "frames", "times": [format!("{secs}s")],
            "size": 320, "format": "png"
        }))
        .unwrap();
        let r = e.watch(&req, &c);
        assert!(r.ok, "{rate}: {}", r.text);
        assert!(
            r.text.contains(&format!("T {at} | b@00:01.233")),
            "{rate}: {at} gives\n{}",
            r.text
        );
        // trim(1.233s) starts b on source frame 37.
        let png = dir.join("b.png");
        std::fs::write(&png, &r.images[0].data).unwrap();
        let img = cinecut_media::decode::extract_frame(
            e.backend().unwrap(),
            &png,
            cinecut_model::Time::ZERO,
            320,
            180,
            &c,
        )
        .unwrap();
        assert_eq!(common::read_framecode(&img), 37, "{rate}");
        // at= and an export from that time start there too.
        let r = e.eval(
            &format!("p = place(blue | trim(0s, 0.5s), at={secs}s)"),
            &EvalOpts::default(),
            &c,
        );
        assert!(r.ok, "{rate}: {}", r.text);
        let t = e.inspect(
            &serde_json::from_value(json!({"q": "timeline"})).unwrap(),
            &c,
        );
        assert_eq!(printed_start(&t.text, "p"), at, "{rate}: {}", t.text);
        if rate == "29.97" {
            let r = e.export(
                &cinecut_engine::ExportReq {
                    kind: Some("final".into()),
                    out: Some("from_b.mp4".into()),
                    from: Some(json!(format!("{secs}s"))),
                    to: None,
                },
                &c,
            );
            assert!(r.ok, "{}", r.text);
            let frames = e.project().total_frames() - 42;
            assert!(r.text.contains(&format!(" {frames} frames ")), "{}", r.text);
        }
    }
}

#[test]
fn a_preview_cached_by_an_older_build_is_not_shown() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("watch-old-preview");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\ntimeline(red | trim(0, 2s))",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    // A build before the renderer's last fixes kept the preview of this state under its content
    // alone: a blue film there must not be shown as the red timeline.
    let id: String = (e.project().content_id().chars())
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let old = dir.join(".cache/v1/previews").join(format!("{id}.mp4"));
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::copy(dir.join("blue.mp4"), &old).unwrap();
    let req: WatchReq = serde_json::from_value(
        json!({"target": "timeline", "mode": "frames", "times": ["1s"], "format": "png"}),
    )
    .unwrap();
    let r = e.watch(&req, &c);
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("rendered a preview of all of the current revision"),
        "{}",
        r.text
    );
    let png = dir.join("seen.png");
    std::fs::write(&png, &r.images[0].data).unwrap();
    let img = extract_frame(
        e.backend().unwrap(),
        &png,
        cinecut_model::Time::ZERO,
        320,
        180,
        &c,
    )
    .unwrap();
    assert_eq!(common::read_color(&img), "red");
    let _ = std::fs::remove_dir_all(&dir);
}
