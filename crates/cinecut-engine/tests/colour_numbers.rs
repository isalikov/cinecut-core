//! Numbers to judge colour by (`watch mode=colour`, D72) against real FFmpeg: a frame half dark
//! blue and half light orange has the one as its darkest tenth and the other as its brightest;
//! a clip is measured before its grade and the timeline after it; the picks are those of a sheet
//! or the times given; no image is returned.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, WatchReq};
use cinecut_media::CancelToken;
use serde_json::{Value, json};
use std::process::Command;

const DARK: [f64; 3] = [20.0, 30.0, 60.0];
const LIGHT: [f64; 3] = [230.0, 200.0, 150.0];

fn near(v: &Value, want: [f64; 3], within: f64) -> bool {
    (0..3).all(|c| (v[c].as_f64().unwrap() - want[c]).abs() <= within)
}

fn colour(
    e: &mut Engine,
    target: &str,
    times: Option<Vec<Value>>,
    n: Option<u32>,
) -> cinecut_engine::Reply {
    let r = e.watch(
        &WatchReq {
            target: target.into(),
            mode: Some("colour".into()),
            times,
            n,
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.images.is_empty(), "numbers only");
    r
}

#[test]
fn colour_numbers_are_measured_before_and_after_the_grade() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("colour_numbers");
    // Left half (20, 30, 60), right half (230, 200, 150), 3 s, BT.709 tagged, nearly lossless.
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=0x141E3C:s=320x180:r=30:d=3,drawbox=x=160:y=0:w=160:h=180:color=0xE6C896:t=fill,format=yuv444p")
        .args(["-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"])
        .args(["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709"])
        .args(["-c:v", "libx264", "-qp", "0"])
        .arg(dir.join("halves.mp4"))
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
    let r = e.eval(
        "project(fps=30, size=(320,180))\nh = load(\"halves.mp4\")\nc = h | trim(0s, 2s) | grade(saturation=0)\ntimeline(c)",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);

    // The source: its two halves, nothing clipped.
    let r = colour(&mut e, "h", Some(vec![json!("1s")]), None);
    assert_eq!(r.data["measured"], "source");
    let f = &r.data["frames"][0]["colour"];
    assert!(near(&f["dark"], DARK, 3.0), "{f}");
    assert!(near(&f["bright"], LIGHT, 3.0), "{f}");
    assert_eq!(f["clipped_low"], json!([0.0, 0.0, 0.0]), "{f}");
    assert_eq!(f["clipped_high"], json!([0.0, 0.0, 0.0]), "{f}");
    assert!(
        r.text
            .contains("measured at 320x180: the source as renders convert it"),
        "{}",
        r.text
    );

    // The clip: its source before its grade, at the sheet's picks.
    let r = colour(&mut e, "c", None, Some(3));
    assert_eq!(r.data["measured"], "source");
    assert_eq!(r.data["frames"].as_array().unwrap().len(), 3);
    assert!(
        near(&r.data["frames"][1]["colour"]["bright"], LIGHT, 3.0),
        "{}",
        r.data
    );
    assert!(r.text.contains("before its grade"), "{}", r.text);

    // The timeline: after the grade, grey where the source is orange (BT.709 luma, encoded),
    // from the preview render, which is lossy: within 4 levels.
    let r = colour(
        &mut e,
        "timeline",
        Some(vec![json!("0.5s"), json!("1.5s")]),
        None,
    );
    assert_eq!(r.data["measured"], "timeline");
    for f in r.data["frames"].as_array().unwrap() {
        let luma = |v: [f64; 3]| 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
        let bright = &f["colour"]["bright"];
        assert!(near(bright, [luma(LIGHT); 3], 4.0), "{f}");
        assert!(near(&f["colour"]["dark"], [luma(DARK); 3], 4.0), "{f}");
    }

    // More times than watch shows frames, fewer than a sheet holds.
    let times: Vec<Value> = (0..12)
        .map(|k| json!(format!("{}ms", 100 + 200 * k)))
        .collect();
    let r = colour(&mut e, "h", Some(times), None);
    assert_eq!(r.data["frames"].as_array().unwrap().len(), 12);
}
