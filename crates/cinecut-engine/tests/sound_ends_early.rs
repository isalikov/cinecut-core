//! Footage whose sound ends before its picture: a clip from after that end has no samples of its
//! own and is silent, wherever it stands in a film. The filters then pad nothing at all, and
//! FFmpeg before 9 refused the whole film when another clip followed ("Invalid data found when
//! processing input"): times were counted from a first sample that was not there.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use serde_json::json;
use std::path::Path;
use std::process::Command;

/// `file`: 6 s of picture, 4 s of a 440 Hz sine (-18.1 dBFS).
fn footage(dir: &Path, file: &str, codec: &str) {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=6"])
        .args(["-f", "lavfi", "-i", "sine=f=440:sample_rate=48000:d=4"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", codec])
        .arg(dir.join(file))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// What of a film is heard: `(at, heard)` for windows of 0.2 s from `at` seconds.
type Heard = &'static [(f64, bool)];

/// Films of `a`; `head`, `tail` (from after the end of the sound) and `more` are clips of a second.
const FILMS: &[(&str, &str, Heard)] = &[
    (
        "between",
        "timeline(head, tail, more)",
        &[(0.4, true), (1.05, false), (1.75, false), (2.4, true)],
    ),
    (
        "first",
        "timeline(tail, tail | trim(0s, 0.5s), head)",
        &[(0.4, false), (1.2, false), (2.0, true)],
    ),
    ("last", "timeline(head, tail)", &[(0.4, true), (1.4, false)]),
    ("alone", "timeline(tail)", &[(0.4, false)]),
    // Sound that ends inside a clip.
    (
        "across",
        "timeline(a | trim(3.5s, 4.5s), more)",
        &[(0.1, true), (0.7, false), (1.4, true)],
    ),
    (
        "dissolves",
        "timeline(head, dissolve(0.4s), tail, dissolve(0.4s), more)",
        &[(0.2, true), (1.0, false), (1.7, true)],
    ),
    (
        "speeds",
        "timeline(head, tail | speed(2), more, tail | speed(0.5), head | trim(0s, 0.5s))",
        &[
            (0.4, true),
            (1.15, false),
            (1.9, true),
            (3.0, false),
            (4.65, true),
        ],
    ),
    (
        "keys",
        "timeline(head, a | trim(4.5s, 5.5s) | speed(keys=[(4.6s, 1), (5s, 2)]), more)",
        &[(0.4, true), (1.2, false), (1.9, true)],
    ),
    (
        "freeze",
        "timeline(head, tail | freeze(at=0.5s, dur=0.5s), more)",
        &[(0.4, true), (1.6, false), (2.9, true)],
    ),
    (
        "fades",
        "timeline(head, tail | volume(-6db) | fade_in(0.2s) | fade_out(0.2s), more)",
        &[(0.4, true), (1.4, false), (2.4, true)],
    ),
    (
        "bed",
        "timeline(head | mute, more | mute, head | trim(0s, 0.5s) | mute)\nmusic(a | trim(3s, 4s), at=0s, volume=0db)\nmusic(tail, at=1s, volume=0db, fade_in=0.2s, fade_out=0.2s, track=\"A3\")\nmusic(head | trim(0s, 0.5s), at=2s, volume=0db)",
        &[(0.4, true), (1.4, false), (2.2, true)],
    ),
    (
        "bed_first",
        "timeline(head, more)\nmusic(tail, at=0s, volume=0db)",
        &[(0.4, true), (1.4, true)],
    ),
];

#[test]
fn clips_from_after_the_end_of_the_sound_are_silent_wherever_they_stand() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("sound-ends-early");
    footage(&dir, "short.mp4", "aac");
    // Without a length of its own for the sound in the file.
    footage(&dir, "short.mkv", "pcm_s16le");
    let mut bad = Vec::new();
    for file in ["short.mp4", "short.mkv"] {
        for (name, film, heard) in FILMS {
            let stem = format!("{name}_{}", file.replace('.', "_"));
            let mut e = Engine::new(Config {
                fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
                cache_dir: dir.join(".cache"),
                project: None,
                base_dir: dir.clone(),
            })
            .unwrap();
            let code = format!(
                "project(fps=30, size=(320,180))\na = load(\"{file}\")\nhead = a | trim(0.5s, 1.5s)\ntail = a | trim(4.5s, 5.5s)\nmore = a | trim(2s, 3s)\n{film}"
            );
            let r = e.eval(&code, &EvalOpts::default(), &CancelToken::new());
            // On an audio track a clip needs sound, where the file says how long that is.
            if name.starts_with("bed") && r.text.contains("exceeds 'a' duration") {
                continue;
            }
            assert!(r.ok, "{stem}: {}", r.text);
            let out = format!("{stem}.mp4");
            let r = e.export(
                &ExportReq {
                    kind: Some("final".into()),
                    out: Some(out.clone()),
                    from: None,
                    to: None,
                },
                &CancelToken::new(),
            );
            if !r.ok {
                bad.push(format!("{stem}: {}", r.text));
                continue;
            }
            for &(at, tone) in *heard {
                let samples = common::decode_audio(&dir.join(&out), at, 0.2);
                let db = common::tone_db(&samples, 48_000, 440.0);
                if tone != (db > -21.0) || (!tone && db > -60.0) {
                    bad.push(format!("{stem}: {db:.1} dB at {at} s, heard: {tone}"));
                }
            }
        }
        // A range that begins in the silent clip, and one that ends in it.
        let mut e = Engine::new(Config {
            fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
            cache_dir: dir.join(".cache"),
            project: None,
            base_dir: dir.clone(),
        })
        .unwrap();
        let code = format!(
            "project(fps=30, size=(320,180))\na = load(\"{file}\")\ntimeline(a | trim(0.5s, 1.5s), a | trim(4.5s, 5.5s), a | trim(2s, 3s))"
        );
        assert!(e.eval(&code, &EvalOpts::default(), &CancelToken::new()).ok);
        for (from, to, first, last) in [("1.5s", "3s", false, true), ("0s", "1.5s", true, false)] {
            let out = format!("range_{}_{first}.mp4", file.replace('.', "_"));
            let r = e.export(
                &ExportReq {
                    kind: Some("final".into()),
                    out: Some(out.clone()),
                    from: Some(json!(from)),
                    to: Some(json!(to)),
                },
                &CancelToken::new(),
            );
            if !r.ok {
                bad.push(format!("{file} {from}..{to}: {}", r.text));
                continue;
            }
            for (at, tone) in [(0.1, first), (1.2, last)] {
                let samples = common::decode_audio(&dir.join(&out), at, 0.2);
                if tone != (common::tone_db(&samples, 48_000, 440.0) > -21.0) {
                    bad.push(format!("{file} {from}..{to}: at {at} s, heard: {tone}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{} wrong:\n{}", bad.len(), bad.join("\n"));
}
