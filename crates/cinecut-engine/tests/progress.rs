//! Progress of an export (D64): one number that never goes back, 1 only when the result is
//! verified, with the stage at work; the same parts and the same bytes with and without a
//! listener; a cancelled export never reaches 1.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, Reply};
use cinecut_media::CancelToken;
use cinecut_media::process::Progress;
use std::path::Path;
use std::sync::{Arc, Mutex};

type Heard = Arc<Mutex<Vec<(f64, String)>>>;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir.to_path_buf())).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn listening() -> (CancelToken, Heard) {
    let heard: Heard = Arc::default();
    let h = heard.clone();
    let token = CancelToken::new().reporting(Progress::new(move |done, stage| {
        h.lock().unwrap().push((done, stage.to_string()));
    }));
    (token, heard)
}

fn export(e: &mut Engine, kind: &str, out: &str, token: &CancelToken) -> Reply {
    e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        token,
    )
}

/// Never back, 1 exactly once and last; the stages heard, in order, once each.
fn steady(heard: &Heard) -> Vec<String> {
    let heard = heard.lock().unwrap().clone();
    assert!(!heard.is_empty());
    assert!(
        heard.windows(2).all(|w| w[0].0 <= w[1].0),
        "never back: {heard:?}"
    );
    assert_eq!(heard.last().unwrap().0, 1.0, "{heard:?}");
    assert_eq!(heard.iter().filter(|h| h.0 >= 1.0).count(), 1, "{heard:?}");
    let mut stages: Vec<String> = Vec::new();
    for (_, s) in &heard {
        if stages.last() != Some(s) {
            stages.push(s.clone());
        }
    }
    stages
}

/// 16 clips of 0.6 s, red and blue in turn; with `fx`, clip 3 gets that effect.
fn film(e: &mut Engine, fx: Option<&str>) {
    let mut src = String::from(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n",
    );
    if fx.is_some() {
        src.push_str("effect dim() {\n  picture | grade(exposure=-1)\n}\n");
    }
    let mut names = Vec::new();
    for i in 0..16 {
        let asset = if i % 2 == 0 { "red" } else { "blue" };
        let from = (i * 2) % 30;
        let with = match fx {
            Some(f) if i == 3 => format!(" | {f}"),
            _ => String::new(),
        };
        src.push_str(&format!(
            "c{i} = {asset} | trim({}.{}s, {}.{}s){with}\n",
            from / 10,
            from % 10,
            (from + 6) / 10,
            (from + 6) % 10
        ));
        names.push(format!("c{i}"));
    }
    src.push_str(&format!("timeline({})\n", names.join(", ")));
    let r = e.eval(&src, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
}

#[test]
fn previews_in_parts_report_every_step_and_keep_their_parts() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("progress-parts");
    let mut e = engine(&dir);
    // At least 4 parts for 16 clips: boundaries chosen by content depend on the path of the
    // footage, which is another one in every run.
    e.set_render_input_limit(5);
    film(&mut e, None);
    let (token, heard) = listening();
    let r = export(&mut e, "preview", "preview.mp4", &token);
    assert!(r.ok, "{}", r.text);
    let n = r.data["parts"].as_u64().unwrap();
    assert!(n >= 3, "{}", r.data);
    let stages = steady(&heard);
    for want in [
        format!("picture (part 1 of {n})"),
        format!("sound (part {n} of {n})"),
        "joining".into(),
    ] {
        assert!(stages.contains(&want), "{want} in {stages:?}");
    }
    // Parts made with a listener are the parts made without one (the same keys), and the other
    // way round.
    let r = export(&mut e, "preview", "preview.mp4", &CancelToken::new());
    assert_eq!(
        r.data["reused"],
        serde_json::json!({ "pictures": n, "sounds": n }),
        "{}",
        r.data
    );
    let (token, heard) = listening();
    let r = export(&mut e, "preview", "preview.mp4", &token);
    assert_eq!(
        r.data["reused"],
        serde_json::json!({ "pictures": n, "sounds": n }),
        "{}",
        r.data
    );
    steady(&heard);
}

#[test]
fn an_export_is_the_same_with_and_without_a_listener() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("progress-same");
    let mut e = engine(&dir);
    film(&mut e, None);
    let r = export(&mut e, "final", "plain.mp4", &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    // Rendered again, not joined from the parts the first one kept (D74).
    std::fs::remove_dir_all(dir.join(".cache/v1/finals")).unwrap();
    let (token, heard) = listening();
    let r = export(&mut e, "final", "heard.mp4", &token);
    assert!(r.ok, "{}", r.text);
    let stages = steady(&heard);
    assert!(
        stages.iter().any(|s| s.starts_with("picture")),
        "{stages:?}"
    );
    let (a, b) = (
        std::fs::read(dir.join("plain.mp4")).unwrap(),
        std::fs::read(dir.join("heard.mp4")).unwrap(),
    );
    assert!(a == b, "the same bytes ({} and {})", a.len(), b.len());
}

#[test]
fn painted_pictures_are_a_step_of_their_own() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("progress-painted");
    let mut e = engine(&dir);
    film(&mut e, Some("dim()"));
    let (token, heard) = listening();
    let r = export(&mut e, "final", "painted.mp4", &token);
    assert!(r.ok, "{}", r.text);
    let stages = steady(&heard);
    // Before the picture it is painted for ("painting (part 3 of 4)", then "picture (part 3
    // of 4)": finals go in parts, D74).
    let at = |s: &str| stages.iter().position(|x| x == s);
    let painted: Vec<&String> = stages
        .iter()
        .filter(|s| s.starts_with("painting"))
        .collect();
    assert!(!painted.is_empty(), "{stages:?}");
    for p in painted {
        let picture = format!("picture{}", &p["painting".len()..]);
        assert!(at(p) < at(&picture) && at(&picture).is_some(), "{stages:?}");
    }
}

#[test]
fn a_cancelled_export_never_reaches_one() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("progress-cancel");
    let mut e = engine(&dir);
    let r = e.eval(
        "project(fps=60, size=(1920,1080))\nred = load(\"red.mp4\")\nc = red | trim(0, 4s)\ntimeline(c, c, c, c, c, c)",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let heard: Heard = Arc::default();
    let h = heard.clone();
    let flag = CancelToken::new();
    let stop = flag.clone();
    let token = flag.reporting(Progress::new(move |done, stage| {
        h.lock().unwrap().push((done, stage.to_string()));
        if done > 0.05 {
            stop.cancel();
        }
    }));
    let r = export(&mut e, "final", "cancelled.mp4", &token);
    assert!(!r.ok, "{}", r.text);
    let heard = heard.lock().unwrap().clone();
    assert!(heard.iter().any(|h| h.0 > 0.05), "{heard:?}");
    assert!(heard.iter().all(|h| h.0 < 1.0), "{heard:?}");
    assert!(!dir.join("cancelled.mp4").exists());
}

#[test]
fn analysis_and_proxies_report_their_stages() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("progress-inspect");
    let mut e = engine(&dir);
    film(&mut e, None);
    let ask = |q: &str| cinecut_engine::InspectReq {
        q: Some(q.into()),
        id: Some("red".into()),
        analyze: true,
        ..Default::default()
    };
    let (token, heard) = listening();
    let r = e.inspect(&ask("asset"), &token);
    assert!(r.ok, "{}", r.text);
    let (token2, heard2) = listening();
    let r = e.inspect(&ask("proxy"), &token2);
    assert!(r.ok, "{}", r.text);
    for (heard, want) in [
        (heard, &["analyzing the picture", "analyzing the sound"][..]),
        (heard2, &["making the proxy"][..]),
    ] {
        let heard = heard.lock().unwrap().clone();
        assert!(heard.windows(2).all(|w| w[0].0 <= w[1].0), "{heard:?}");
        assert!(
            heard.iter().all(|h| h.0 < 1.0),
            "the engine leaves 1 to its caller: {heard:?}"
        );
        for w in want {
            assert!(heard.iter().any(|h| h.1 == *w), "{w} in {heard:?}");
        }
    }
}

#[test]
fn pictures_are_prepared_first_and_only_once() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("progress-pictures");
    let mut src = String::from(
        "project(fps=30, size=(320,180))\neffect dim() {\n  picture | grade(exposure=-1)\n}\n",
    );
    let mut names = Vec::new();
    for (i, c) in ["red", "green", "blue", "white", "orange", "teal"]
        .iter()
        .enumerate()
    {
        let st = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("color=c={c}:s=1600x900"))
            .args(["-frames:v", "1"])
            .arg(dir.join(format!("p{i}.png")))
            .status()
            .unwrap();
        assert!(st.success());
        let fx = if i == 2 { " | dim()" } else { "" };
        src.push_str(&format!(
            "p{i} = load(\"p{i}.png\")\nc{i} = p{i} | trim(0s, 0.5s){fx}\n"
        ));
        names.push(format!("c{i}"));
    }
    src.push_str(&format!("timeline({})\n", names.join(", ")));
    let mut e = engine(&dir);
    let r = e.eval(&src, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    // Without a listener, then with one from an empty cache: the same bytes.
    let r = export(&mut e, "final", "plain.mp4", &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    std::fs::remove_dir_all(dir.join(".cache/v1/stills")).unwrap();
    let (token, heard) = listening();
    let r = export(&mut e, "final", "heard.mp4", &token);
    assert!(r.ok, "{}", r.text);
    let stages = steady(&heard);
    assert_eq!(stages[0], "preparing pictures", "{stages:?}");
    assert!(
        stages.iter().any(|s| s.starts_with("painting")),
        "{stages:?}"
    );
    let (a, b) = (
        std::fs::read(dir.join("plain.mp4")).unwrap(),
        std::fs::read(dir.join("heard.mp4")).unwrap(),
    );
    assert!(a == b, "the same bytes ({} and {})", a.len(), b.len());
    // The copies made, the next export has nothing to prepare.
    let (token, heard) = listening();
    let r = export(&mut e, "final", "again.mp4", &token);
    assert!(r.ok, "{}", r.text);
    let stages = steady(&heard);
    assert!(
        !stages.contains(&"preparing pictures".to_string()),
        "{stages:?}"
    );
    // Analysis of a picture reads it first.
    let (token, heard) = listening();
    let r = e.inspect(
        &cinecut_engine::InspectReq {
            q: Some("asset".into()),
            id: Some("p0".into()),
            analyze: true,
            ..Default::default()
        },
        &token,
    );
    assert!(r.ok, "{}", r.text);
    let heard = heard.lock().unwrap().clone();
    assert!(
        heard.iter().any(|h| h.1 == "preparing pictures"),
        "{heard:?}"
    );
}
