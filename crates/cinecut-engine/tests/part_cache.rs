//! The part caches against real FFmpeg: a second preview or final of an unchanged timeline is
//! joined from cached parts, and after a local edit only the parts around it are rendered
//! again — with every frame where it belongs, and a final with the bytes it has without the
//! cache (D74).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_media::process::Progress;
use cinecut_model::Rate;
use cinecut_model::plan::cache_parts;
use serde_json::Value;
use std::path::Path;
use std::time::Instant;

fn preview(e: &mut Engine) -> (Value, f64) {
    let t = Instant::now();
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("preview.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    (r.data, t.elapsed().as_secs_f64())
}

fn final_to(e: &mut Engine, out: &str, cancel: &CancelToken) -> cinecut_engine::Reply {
    e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        cancel,
    )
}

/// 24 half-second clips, alternating red and blue, each from its own source range (no two
/// parts are the same, so the first render has nothing to reuse), named `<c>0` to `<c>23`.
fn film(c: &str) -> String {
    let mut src = String::from(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n",
    );
    let mut names = Vec::new();
    for i in 0..24 {
        // Starts in tenths of a second: 0.0, 0.2, … 3.2, then 0.2, 0.6, … again per colour.
        let (asset, from) = (if i % 2 == 0 { "red" } else { "blue" }, (i * 2) % 34);
        src.push_str(&format!(
            "{c}{i} = {asset} | trim({}.{}s, {}.{}s)\n",
            from / 10,
            from % 10,
            (from + 5) / 10,
            (from + 5) % 10
        ));
        names.push(format!("{c}{i}"));
    }
    src.push_str(&format!("timeline({})\n", names.join(", ")));
    src
}

/// An engine over `dir` with the film in at least 3 content-defined parts. Where parts begin
/// is chosen by content: clip names and the path of the footage, which is another one in every
/// run. About one film in 80 would have fewer than 3 parts; the next names are taken then.
fn engine_with_film(dir: &Path) -> (Engine, &'static str) {
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir.to_path_buf())).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap();
    let c = ["c", "d", "e", "f", "g", "h"]
        .into_iter()
        .find(|c| {
            let r = e.eval(&film(c), &EvalOpts::default(), &CancelToken::new());
            assert!(r.ok, "{}", r.text);
            cache_parts(e.project(), None, 1000).unwrap().len() >= 3
        })
        .expect("a film of 3 parts");
    (e, c)
}

fn code(e: &Engine, file: &Path, k: i64) -> (&'static str, u32) {
    let t = Rate::fps(30).frames_to_time(k);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    (common::read_color(&img), common::read_framecode(&img))
}

#[test]
fn previews_reuse_the_parts_an_edit_did_not_touch() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("part-cache");
    let (mut e, c) = engine_with_film(&dir);

    let (first, t1) = preview(&mut e);
    let n = first["parts"].as_u64().unwrap();
    assert!(n >= 3, "content-defined parts: {first}");
    assert_eq!(
        first["reused"],
        serde_json::json!({ "pictures": 0, "sounds": 0 }),
        "{first}"
    );
    let (again, t2) = preview(&mut e);
    assert_eq!(again["parts"].as_u64().unwrap(), n);
    assert_eq!(
        again["reused"],
        serde_json::json!({ "pictures": n, "sounds": n }),
        "nothing changed: {again}"
    );

    // A local edit: c12 becomes shorter. Only the parts around it are rendered again.
    let r = e.eval(
        &format!("{c}12 = red | trim(2.5s, 2.8s)"),
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let (edited, t3) = preview(&mut e);
    let m = edited["parts"].as_u64().unwrap();
    let reused = edited["reused"]["pictures"].as_u64().unwrap();
    assert!(
        reused >= 1 && reused + 2 >= m,
        "pictures reused after a local edit: {edited}"
    );
    eprintln!(
        "parts {n}: first {t1:.2}s, unchanged {t2:.2}s, after an edit {t3:.2}s ({reused} of {m} pictures reused)"
    );
    // Every frame where it belongs: 23 clips of 15 frames and c12 of 9.
    let out = dir.join("preview.mp4");
    assert_eq!(edited["frames"], 23 * 15 + 9, "{edited}");
    // c12 starts at frame 180 (source 2.5 s = frame 75 of red), c13 at 189 (blue from 2.6 s).
    assert_eq!(code(&e, &out, 180), ("red", 75));
    assert_eq!(code(&e, &out, 189), ("blue", 78));
    // The last frame: c23 (blue from 1.2 s), its 15th frame.
    assert_eq!(code(&e, &out, 23 * 15 + 9 - 1), ("blue", 50));
}

/// The kept files of the final part cache: parts (with their sums) and anything else.
fn kept(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir.join(".cache/v1/finals"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn finals_reuse_parts_and_keep_their_bytes() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("final-cache");
    let (mut e, c) = engine_with_film(&dir);
    let bytes = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let render = |e: &mut Engine, out: &str| {
        let r = final_to(e, out, &CancelToken::new());
        assert!(r.ok, "{}", r.text);
        r.data
    };

    let first = render(&mut e, "a.mp4");
    let n = first["parts"].as_u64().unwrap();
    assert!(n >= 3, "content-defined parts: {first}");
    assert_eq!(
        first["reused"],
        serde_json::json!({ "pictures": 0, "sounds": 0 })
    );
    // Each part's picture and sound, each with its sum; the preview cache is another.
    let files = kept(&dir);
    let sums = files
        .iter()
        .filter(|f| f.extension().is_some_and(|x| x == "sum"));
    assert_eq!(sums.count() as u64, 2 * n, "{files:?}");
    assert_eq!(files.len() as u64, 4 * n, "{files:?}");
    assert!(!dir.join(".cache/v1/parts").exists());

    let again = render(&mut e, "b.mp4");
    assert_eq!(
        again["reused"],
        serde_json::json!({ "pictures": n, "sounds": n })
    );
    assert_eq!(
        bytes("a.mp4"),
        bytes("b.mp4"),
        "the same bytes from the cache"
    );

    // A local edit: only the parts around it are rendered again, and the final has the bytes
    // of one rendered without the cache.
    let r = e.eval(
        &format!("{c}12 = red | trim(2.5s, 2.8s)"),
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let edited = render(&mut e, "c.mp4");
    let m = edited["parts"].as_u64().unwrap();
    let reused = edited["reused"]["pictures"].as_u64().unwrap();
    assert!(reused >= 1 && reused + 2 >= m, "{edited}");
    assert_eq!(edited["frames"], 23 * 15 + 9, "{edited}");
    let out = dir.join("c.mp4");
    assert_eq!(code(&e, &out, 180), ("red", 75));
    assert_eq!(code(&e, &out, 189), ("blue", 78));
    assert_eq!(code(&e, &out, 23 * 15 + 9 - 1), ("blue", 50));
    std::fs::remove_dir_all(dir.join(".cache/v1/finals")).unwrap();
    let cold = render(&mut e, "d.mp4");
    assert_eq!(
        cold["reused"],
        serde_json::json!({ "pictures": 0, "sounds": 0 })
    );
    assert_eq!(
        bytes("c.mp4"),
        bytes("d.mp4"),
        "the same bytes without the cache"
    );

    // A damaged part (a byte changed, the length kept) and a cut sound are never used: they are
    // made again, and the final is the same.
    let files = kept(&dir);
    let picture = files
        .iter()
        .find(|f| f.extension().is_some_and(|x| x == "mp4"));
    let sound = files
        .iter()
        .find(|f| f.extension().is_some_and(|x| x == "wav"));
    let (picture, sound) = (picture.unwrap(), sound.unwrap());
    let mut b = std::fs::read(picture).unwrap();
    let k = b.len() / 2;
    b[k] ^= 0x40;
    std::fs::write(picture, &b).unwrap();
    let b = std::fs::read(sound).unwrap();
    std::fs::write(sound, &b[..b.len() - 4096]).unwrap();
    let repaired = render(&mut e, "e.mp4");
    assert_eq!(
        repaired["reused"],
        serde_json::json!({ "pictures": m - 1, "sounds": m - 1 }),
        "{repaired}"
    );
    assert_eq!(bytes("c.mp4"), bytes("e.mp4"));

    // A cancelled final leaves nothing half written in the cache, and the next one is whole.
    std::fs::remove_dir_all(dir.join(".cache/v1/finals")).unwrap();
    let flag = CancelToken::new();
    let stop = flag.clone();
    let token = flag.reporting(Progress::new(move |done, _| {
        if done > 0.3 {
            stop.cancel();
        }
    }));
    let r = final_to(&mut e, "f.mp4", &token);
    assert!(!r.ok, "{}", r.text);
    assert!(!dir.join("f.mp4").exists());
    let files = kept(&dir);
    assert!(
        files
            .iter()
            .all(|f| !f.to_string_lossy().contains(".pending-")),
        "{files:?}"
    );
    render(&mut e, "f.mp4");
    assert_eq!(bytes("c.mp4"), bytes("f.mp4"));

    // Its own limit: trimmed to it after the final, which is whole all the same.
    e.set_final_cache_limit(1);
    render(&mut e, "g.mp4");
    assert_eq!(bytes("c.mp4"), bytes("g.mp4"));
    assert!(kept(&dir).is_empty(), "{:?}", kept(&dir));
    // Without it (0), finals are one piece, as before 0.11.0.
    e.set_final_cache_limit(0);
    let whole = render(&mut e, "h.mp4");
    assert_eq!(whole["parts"], 1, "{whole}");
}
