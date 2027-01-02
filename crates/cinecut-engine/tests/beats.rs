//! Beats against real FFmpeg: a 120 BPM click track (AAC) is analyzed to its tempo and beats,
//! and `beat()` of a bed placed at 1 s lands on the timeline where the click is. Bars: a
//! synthetic song in 4/4 (`common::make_song`) has its metre and downbeats, `bar()` lands on
//! them, and an analysis kept from before bars keeps its beats until it is made again.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq};
use cinecut_media::CancelToken;
use cinecut_model::Time;
use std::process::Command;

#[test]
fn click_tracks_have_their_beats_on_the_timeline() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("beats");
    // A 1.5 kHz click (15 ms) every 0.5 s from 0, over a quiet pad, as AAC.
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("aevalsrc='0.8*sin(2*PI*1500*t)*lt(mod(t\\,0.5)\\,0.015)+0.05*sin(2*PI*220*t)':s=48000:d=10")
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(dir.join("click.m4a"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nclick = load(\"click.m4a\")\ntimeline(red, red)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    // Not analyzed yet: beat() says how to get the analysis.
    let r = e.eval(
        "bed = music(click, at=1s)\nx = beat(bed, 1)",
        &EvalOpts::default(),
        &c,
    );
    assert!(!r.ok && r.text.contains("analyze=true"), "{}", r.text);
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("click".into()),
            analyze: true,
            ..Default::default()
        },
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let bpm: f64 = r
        .text
        .split("beats: ")
        .nth(1)
        .and_then(|s| s.split(" BPM").next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("{}", r.text));
    assert!((bpm - 120.0).abs() < 1.5, "{}", r.text);
    let r = e.eval(
        "bed = music(click, at=1s)\nmarker(beat(bed, 3), \"third\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let at = e.project().markers[0].at;
    assert!(
        at.saturating_sub(Time::from_secs(2)).0.abs() <= Time::from_millis(20).0,
        "the third click of a bed at 1 s is at 2 s: {at}"
    );
}

fn asset(e: &mut Engine, id: &str, analyze: bool) -> cinecut_engine::Reply {
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some(id.into()),
            analyze,
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r
}

#[test]
fn a_song_has_its_bars_on_the_timeline() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("bars");
    common::make_song(&dir, "song.m4a");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nsong = load(\"song.m4a\")\ntimeline(red, red)\nbed = music(song, at=1s)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let r = e.eval("x = bar(bed, 1)", &EvalOpts::default(), &c);
    assert!(!r.ok && r.text.contains("analyze=true"), "{}", r.text);
    let r = asset(&mut e, "song", true);
    assert!(r.text.contains("\nbars: 4 beats a bar"), "{}", r.text);
    let a = &r.data["audio_analysis"];
    assert!((a["tempo"].as_f64().unwrap() - 120.0).abs() < 1.5, "{a}");
    let bars = &a["bars"];
    assert_eq!(bars["metre"], 4, "{a}");
    let downbeats: Vec<f64> = (bars["downbeats"].as_array().unwrap().iter())
        .map(|v| v.as_f64().unwrap())
        .collect();
    // Every 2 s from 0.5 s, each where the tracker put that beat (within a tenth of a beat).
    assert!(downbeats.len() >= 19, "{downbeats:?}");
    for (k, d) in downbeats.iter().enumerate() {
        assert!((d - (0.5 + 2.0 * k as f64)).abs() <= 0.06, "{downbeats:?}");
    }
    assert!(bars["confidence"].as_f64().unwrap() >= 0.8, "{a}");
    // On the timeline: the bed starts at 1 s.
    let r = e.eval(
        "marker(bar(bed, 1), \"one\")\nmarker(bar(bed, 3), \"three\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let at: Vec<f64> = e
        .project()
        .markers
        .iter()
        .map(|m| m.at.as_secs_f64())
        .collect();
    assert!(
        (at[0] - 1.5).abs() <= 0.06 && (at[1] - 5.5).abs() <= 0.06,
        "{at:?}"
    );
}

#[test]
fn an_analysis_from_before_bars_keeps_its_beats_until_it_is_made_again() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("bars_old");
    common::make_song(&dir, "song.m4a");
    let config = || Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    };
    let mut e = Engine::new(config()).unwrap();
    let c = CancelToken::new();
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nsong = load(\"song.m4a\")\ntimeline(red, red)\nbed = music(song, at=1s)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let new = asset(&mut e, "song", true);
    // The analysis as 0.10.0 kept it: version 3, no bars, in a file of its own name.
    let media = std::fs::read_dir(dir.join(".cache/v1/media"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let file = std::fs::read_dir(&media)
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("audio-a4")
        })
        .unwrap();
    let mut old: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    old["version"] = 3.into();
    old.as_object_mut().unwrap().remove("bars");
    let name = file
        .file_name()
        .unwrap()
        .to_string_lossy()
        .replace("audio-a4", "audio-a3");
    std::fs::write(media.join(name), old.to_string()).unwrap();
    std::fs::remove_file(&file).unwrap();
    let mut e = Engine::new(config()).unwrap();
    let r = e.eval(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nsong = load(\"song.m4a\")\ntimeline(red, red)\nbed = music(song, at=1s)\nmarker(beat(bed, 3), \"b\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "beats are kept: {}", r.text);
    let r = e.eval("x = bar(bed, 1)", &EvalOpts::default(), &c);
    assert!(!r.ok && r.text.contains("analyze=true"), "{}", r.text);
    let r = asset(&mut e, "song", false);
    assert!(r.text.contains("\nbars: not read"), "{}", r.text);
    assert!(r.data["audio_analysis"].get("bars").is_none(), "{}", r.data);
    assert_eq!(
        r.data["audio_analysis"]["beats"],
        new.data["audio_analysis"]["beats"]
    );
    // analyze=true reads them, and the beats stay the same.
    let r = asset(&mut e, "song", true);
    assert!(r.text.contains("\nbars: 4 beats a bar"), "{}", r.text);
    assert_eq!(r.data["audio_analysis"], new.data["audio_analysis"]);
    let r = e.eval("x = bar(bed, 1)", &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
}
