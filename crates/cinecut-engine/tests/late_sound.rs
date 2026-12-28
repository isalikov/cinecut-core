//! Footage whose sound starts after its picture (cameras and recorders that start the sound a
//! little later, MPEG-TS from a tuner) is heard where its timestamps put it (D61): on V1, A2..A9
//! and overlays, sped along keys and held under freezes, in ranges and in parts, from in points
//! before the sound starts, less than half a second after it and later, in MP4, MOV, Matroska,
//! MPEG-TS, MPEG-PS and Ogg with Opus. Before, a read that began before the first sound moved that
//! sound to its start: the beeps of a clip from in point 0 came 0.6 s early, for the whole clip.
//!
//! Footage whose picture starts after its sound (MP4, MOV, Matroska, MPEG-TS; FFmpeg's muxers of
//! MPEG-PS and Ogg do not keep a later start of the picture) was heard early by as much wherever a
//! read was sought before the picture's first frame: FFmpeg's seek lands the sound there. Its
//! sound and flashes are now where its timestamps put them, and the sound before the picture's
//! first frame is heard (MPEG-TS, read from its start through its entries, still loses what lies
//! before the picture's first packet in the file; D61).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use cinecut_model::PlacedKind;
use cinecut_model::pace::Pace;
use cinecut_model::time::Time;
use serde_json::json;
use std::path::Path;
use std::process::Command;

/// Which stream of the footage starts 0.6 s after the other.
#[derive(Clone, Copy, PartialEq)]
enum Late {
    Sound,
    Picture,
}

/// Seconds of footage; flashes and beeps at every whole second from 1 s to the end.
const LENGTH: f64 = 12.0;

/// `file`: 128x72 at 30 fps, white for 0.1 s at every whole second from 1 s, black otherwise; a
/// 1 kHz beep (amplitude 0.5) for 0.1 s at the same times, and a 440 Hz tone (amplitude 0.1) over
/// [0.1, 0.5) s, silence otherwise. The stream `late` names begins 0.6 s after the other. False
/// when this FFmpeg cannot write it.
fn footage(dir: &Path, file: &str, opts: &[&str], late: Late) -> bool {
    if !common::can_make(file, opts) {
        return false;
    }
    let shift = |s: Late| if s == late { 0.6 } else { 0.0 };
    let (v, a) = (shift(Late::Picture), shift(Late::Sound));
    let pic = format!(
        "color=c=black:s=128x72:r=30:d={},drawbox=c=white:t=fill:enable='lt(mod(t+{v},1),0.1)*gte(t+{v},1)'",
        LENGTH - v
    );
    let sound = format!(
        "aevalsrc='0.5*sin(2*PI*1000*t)*lt(mod(t+{a},1),0.1)*gte(t+{a},1)+0.1*sin(2*PI*440*t)*between(t+{a},0.1,0.5)':s=48000:d={}",
        LENGTH - a
    );
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-itsoffset", &v.to_string(), "-f", "lavfi", "-i", &pic])
        .args(["-itsoffset", &a.to_string(), "-f", "lavfi", "-i", &sound])
        // FFmpeg 6.1 fills a late start of the picture in MP4 and MOV with copies of its first
        // frame, unless frames pass as they are.
        .args(["-map", "0:v", "-map", "1:a", "-fps_mode", "passthrough"])
        .args(opts)
        .arg(dir.join(file))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    true
}

/// Where the footage's time 0 lies in source time (seconds from the container's start), from the
/// start of its picture: MPEG-TS starts with the sound's first packet, whose AAC priming lies
/// before it.
fn clock(file: &Path, late: Late) -> f64 {
    let o = Command::new("ffprobe")
        .args(["-v", "error", "-of", "csv=p=0", "-show_entries"])
        .args(["format=start_time:stream=codec_type,start_time"])
        .arg(file)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let mut video = None;
    let mut start = None;
    for line in text.lines() {
        // FFprobe 6 to 8 end the line of an MPEG-2 stream with a comma (its side data).
        match line.trim_end_matches(',').split(',').collect::<Vec<_>>()[..] {
            ["video", t] => video = t.parse::<f64>().ok(),
            [t] => start = t.parse::<f64>().ok(),
            _ => {}
        }
    }
    let late_by = if late == Late::Picture { 0.6 } else { 0.0 };
    video.unwrap() - start.unwrap() - late_by
}

const X264: [&str; 8] = [
    "-c:v",
    "libx264",
    "-preset",
    "ultrafast",
    "-g",
    "30",
    "-pix_fmt",
    "yuv420p",
];

/// The containers footage is written in, with its codecs.
fn containers(late: Late) -> Vec<(&'static str, Vec<&'static str>)> {
    let with = |a: &[&'static str]| X264.iter().chain(a).copied().collect::<Vec<_>>();
    let mut all = vec![
        ("mp4", with(&["-c:a", "aac"])),
        ("mov", with(&["-c:a", "pcm_s16le"])),
        ("mkv", with(&["-c:a", "aac"])),
        ("ts", with(&["-c:a", "aac"])),
    ];
    if late == Late::Sound {
        all.push((
            "mpg",
            vec![
                "-c:v",
                "mpeg2video",
                "-g",
                "15",
                "-b:v",
                "2M",
                "-c:a",
                "mp2",
            ],
        ));
        all.push((
            "ogg",
            vec![
                "-c:v",
                "libtheora",
                "-q:v",
                "6",
                "-g",
                "30",
                "-c:a",
                "libopus",
            ],
        ));
    }
    all
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
}

fn export(e: &mut Engine, out: &str, range: Option<(f64, f64)>) -> Result<(), String> {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(format!("{}s", r.0))),
            to: range.map(|r| json!(format!("{}s", r.1))),
        },
        &CancelToken::new(),
    );
    if r.ok { Ok(()) } else { Err(r.text) }
}

/// Where beeps begin in a file's sound, in seconds: the first sample above 0.4 of the loudest
/// after at least 0.15 s below it (the tone stays below).
fn beeps(file: &Path) -> Vec<f64> {
    let x = common::decode_audio(file, 0.0, 600.0);
    let top = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let mut out = Vec::new();
    let mut last = -1_000_000i64;
    for (i, v) in x.iter().enumerate() {
        if v.abs() > 0.4 * top {
            if i as i64 - last > 7200 {
                out.push(i as f64 / 48_000.0);
            }
            last = i as i64;
        }
    }
    out
}

/// Where flashes begin in a file's picture (30 fps), in seconds.
fn flashes(file: &Path) -> Vec<f64> {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-vf", "scale=1:1,format=gray", "-f", "rawvideo", "pipe:1"])
        .output()
        .unwrap();
    let g = o.stdout;
    (0..g.len())
        .filter(|&i| g[i] > 128 && (i == 0 || g[i - 1] <= 128))
        .map(|i| i as f64 / 30.0)
        .collect()
}

/// Where the model hears the beeps (or shows the flashes) at whole seconds of the footage, which
/// lie at `clock` + whole seconds of source time: through each clip's map (none under a frozen
/// frame), from the clip's start on V1, A2..A9 and overlay tracks, in `[from, to)` of the
/// timeline, counted from `from`. Flashes are on the first frame that shows them.
fn mapped(e: &Engine, (from, to): (f64, f64), clock: f64, sound: bool) -> Vec<f64> {
    let p = e.project();
    let fps = p.settings.fps;
    let mut clips: Vec<(Time, Pace)> = Vec::new();
    for x in p.layout() {
        if let PlacedKind::Clip { clip, pace, .. } = &x.kind
            && !(sound && p.clips[clip].mute)
        {
            clips.push((fps.frames_to_time(x.start), (**pace).clone()));
        }
    }
    if sound {
        for a in p.audio_layout() {
            clips.push((a.start, p.clips[&a.clip].pace(fps)));
        }
        for o in p.overlay_layout() {
            clips.push((fps.frames_to_time(o.start), (*o.pace).clone()));
        }
    }
    let mut out = Vec::new();
    for (start, pace) in clips {
        for k in 1..LENGTH as i64 {
            let s = Time::from_secs_f64(k as f64 + clock).unwrap();
            if s < pace.src_in || s >= pace.src_out {
                continue;
            }
            let (a, b) = (pace.heard(s, false), pace.heard(s, true));
            let mut t = start.saturating_add(a).as_secs_f64();
            if !sound {
                t = (t * 30.0).round() / 30.0;
            }
            if a == b && t >= from && t < to {
                out.push(t - from);
            }
        }
    }
    out.sort_by(f64::total_cmp);
    out
}

/// Each found where the model puts it, within `tol` seconds; what is wrong otherwise.
fn compare(what: &str, got: &[f64], want: &[f64], tol: f64) -> Option<String> {
    let ok = got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g - w).abs() <= tol);
    let ms = |v: &[f64]| {
        v.iter()
            .map(|x| (x * 1000.0).round() as i64)
            .collect::<Vec<_>>()
    };
    (!ok).then(|| format!("{what}: at {:?} ms, mapped {:?} ms", ms(got), ms(want)))
}

/// Clips from in points before the sound starts (0 s, 0.3 s), 0.2 s after (0.8 s) and later
/// (2.5 s: its seek point, half a second before, is a key frame, where Matroska begins a cluster).
const V1: &str = "timeline(a | trim(0s, 2.5s), a | trim(0.3s, 2.8s), a | trim(0.8s, 3.3s), a | trim(2.5s, 4.5s))";

/// The same in points on A2, A3 and an overlay track, over V1 without sound.
const LAYERS: &str = "timeline(a | trim(0s, 9.5s) | mute)
music(a | trim(0s, 2.5s), at=0s, volume=0db)
music(a | trim(0.3s, 2.8s), at=2.5s, volume=0db, track=\"A3\")
music(a | trim(0.8s, 3.3s), at=5s, volume=0db)
o = place(a | trim(2.5s, 4.5s), at=7.5s)";

/// Stretched sound: a freeze in a clip from 0 s, speed keys in one from 0.3 s, and a freeze on A2.
const STRETCHED: &str = "timeline(a | trim(0s, 2.5s) | freeze(at=0.8s, dur=0.5s), a | trim(0.3s, 3.3s) | speed(keys=[(1.2s, 1), (2.2s, 2)]), a | trim(0s, 3s) | mute)
music(a | trim(0.3s, 2.3s) | freeze(at=1.5s, dur=0.4s), at=5.5s, volume=0db)";

/// A film of footage `a`: its Cine-Pipe, a name, the ranges exported and the inputs a run of its
/// render in parts may have.
struct Film {
    code: &'static str,
    name: &'static str,
    ranges: &'static [(f64, f64)],
    inputs: usize,
}

const V1_FILM: Film = Film {
    code: V1,
    name: "v1",
    ranges: &[(0.2, 2.4), (3.0, 8.5)],
    inputs: 1,
};
const LAYERS_FILM: Film = Film {
    code: LAYERS,
    name: "layers",
    ranges: &[(2.6, 8.9)],
    inputs: 3,
};
const STRETCHED_FILM: Film = Film {
    code: STRETCHED,
    name: "stretched",
    ranges: &[(0.5, 4.0)],
    inputs: 2,
};

/// Exports `film` of footage `file` whole, in its ranges and in parts and checks where its beeps,
/// and with `picture` its flashes, are; with `tone`, that the tone of the footage's first half
/// second, which every film plays from 0.1 s, is heard.
fn check(
    dir: &Path,
    file: &str,
    clock: f64,
    film: &Film,
    (picture, tone): (bool, bool),
    bad: &mut Vec<String>,
) {
    let code = format!(
        "project(fps=30, size=(128,72))\na = load(\"{file}\")\n{}",
        film.code
    );
    let stem = format!("{}-{}", film.name, file.replace('.', "-"));
    let whole = (0.0, 1000.0);
    let mut runs: Vec<(String, (f64, f64), usize)> = vec![(stem.clone(), whole, 0)];
    runs.extend((film.ranges.iter()).map(|&r| (format!("{stem}-{}-{}", r.0, r.1), r, 0)));
    runs.push((format!("{stem}-parts"), whole, film.inputs));
    for (out, range, limit) in runs {
        let mut e = engine(dir);
        eval(&mut e, &code);
        if limit > 0 {
            e.set_render_input_limit(limit);
        }
        let path = dir.join(format!("{out}.mp4"));
        let r = (range != whole).then_some(range);
        if let Err(err) = export(&mut e, &format!("{out}.mp4"), r) {
            bad.push(format!("{out}: {err}"));
            continue;
        }
        let want = mapped(&e, range, clock, true);
        bad.extend(compare(&out, &beeps(&path), &want, 0.003));
        if picture {
            let want = mapped(&e, range, clock, false);
            bad.extend(compare(
                &format!("{out} picture"),
                &flashes(&path),
                &want,
                0.001,
            ));
        }
        if tone && range == whole {
            let x = common::decode_audio(&path, 0.15 + clock, 0.3);
            let db = common::tone_db(&x, 48_000, 440.0);
            if db < -26.0 {
                bad.push(format!(
                    "{out}: the tone before the picture at {db:.1} dBFS"
                ));
            }
        }
    }
}

#[test]
fn late_sound_is_heard_where_its_timestamps_put_it() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("late-sound");
    let mut bad = Vec::new();
    for (ext, opts) in containers(Late::Sound) {
        let file = format!("late.{ext}");
        if !footage(&dir, &file, &opts, Late::Sound) {
            continue;
        }
        let clock = clock(&dir.join(&file), Late::Sound);
        // Theora's picture is not checked: a clip of it from 0.8 s begins with a later frame,
        // whatever its sound (a fault of the picture, not of this).
        let picture = ext != "ogg";
        check(&dir, &file, clock, &V1_FILM, (picture, false), &mut bad);
        check(&dir, &file, clock, &LAYERS_FILM, (false, false), &mut bad);
        check(
            &dir,
            &file,
            clock,
            &STRETCHED_FILM,
            (false, false),
            &mut bad,
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn footage_whose_picture_starts_late_keeps_its_sound_in_place() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("late-picture");
    let mut bad = Vec::new();
    for (ext, opts) in containers(Late::Picture) {
        let file = format!("late.{ext}");
        if !footage(&dir, &file, &opts, Late::Picture) {
            continue;
        }
        let clock = clock(&dir.join(&file), Late::Picture);
        // MPEG-TS is read from its start through its entries, sought to 0: FFmpeg lands that
        // where the picture's first packet is, after part of the tone.
        let tone = ext != "ts";
        check(&dir, &file, clock, &V1_FILM, (true, tone), &mut bad);
        check(&dir, &file, clock, &LAYERS_FILM, (false, tone), &mut bad);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
