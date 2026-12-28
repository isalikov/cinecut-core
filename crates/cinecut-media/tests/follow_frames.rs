//! The frames following an object reads (D67): every frame of a range, in order, each with its
//! source time exactly as the renderer's rule takes it (its timestamp times the time base, less
//! the container's start: what `ffprobe` gives, D58), whatever the container and time base: MP4
//! with the time base its muxer picks and with the frame rate as its time scale (coarse), 90 kHz
//! MP4 at 29.97 fps, Matroska, a transport stream read as its entries say (D57), B-frames. A range
//! starts with the frame shown at its start, ends before its end and says which frame comes next;
//! a range read alone gives the frames of the whole read, byte for byte, which the backward pass
//! of a follow relies on.

use cinecut_media::follow::{self, Source};
use cinecut_media::{Backend, CancelToken};
use cinecut_model::time::{FLICKS, Rate, Time};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const W: u32 = 160;
const H: u32 = 90;
const SECS: u32 = 6;

fn backend() -> Option<Backend> {
    match Backend::detect() {
        Ok(b) => Some(b),
        Err(e) if std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_some() => {
            panic!("CINECUT_REQUIRE_FFMPEG is set but FFmpeg is not usable: {e}")
        }
        Err(e) => {
            eprintln!("SKIPPED: {e} (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)");
            None
        }
    }
}

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg runs");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Grey footage whose top half shows the frame number in 12 blocks (bit 0 on the left).
fn coded(rate: &str) -> String {
    format!(
        "color=c=gray:s={W}x{H}:r={rate}:d={SECS},format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*12/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'"
    )
}

/// (file, rate, output options besides x264's).
const FOOTAGE: &[(&str, &str, &[&str])] = &[
    ("30.mp4", "30", &[]),
    ("24-coarse.mov", "24", &["-video_track_timescale", "24"]),
    (
        "2997-90k.mp4",
        "30000/1001",
        &["-video_track_timescale", "90000"],
    ),
    ("25.mkv", "25", &[]),
    ("25.ts", "25", &[]),
];

fn footage_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let jobs: Vec<Vec<String>> = (FOOTAGE.iter())
            .map(|(file, rate, extra)| {
                let mut args = vec!["-f".into(), "lavfi".into(), "-i".into(), coded(rate)];
                args.extend(
                    [
                        "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt",
                        "yuv420p", "-g", "24", "-bf", "2", "-threads", "2",
                    ]
                    .map(String::from),
                );
                args.extend(extra.iter().map(|a| a.to_string()));
                args.push(file.to_string());
                args
            })
            .collect();
        kept("follow-frames", &jobs)
    })
}

/// The folder of the footage that `jobs` make (FFmpeg's arguments, each writing the file its
/// last argument names in the folder it runs in), made once and found again by later runs and by
/// test programs running at once, as the engine's tests keep theirs (`common::kept`): named with
/// a hash of the jobs and of the FFmpeg, made under a name of its own and renamed into place, and
/// made again when it lost files.
fn kept(name: &str, jobs: &[Vec<String>]) -> PathBuf {
    let version = Command::new("ffmpeg").arg("-version").output();
    let mut recipe = version.expect("ffmpeg runs").stdout;
    for j in jobs {
        recipe.extend(j.join("\u{1f}").bytes());
        recipe.push(b'\n');
    }
    let key = cinecut_model::project::fnv1a64(&recipe);
    let root = std::env::temp_dir();
    let at = |what: &str| root.join(format!("cinecut-{name}-{key:016x}{what}"));
    let dir = at("");
    let whole = |d: &Path| (jobs.iter()).all(|j| j.last().is_some_and(|f| d.join(f).is_file()));
    if !whole(&dir) {
        let own = at(&format!(".{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&own);
        std::fs::create_dir_all(&own).expect("a folder");
        for args in jobs {
            let out = (Command::new("ffmpeg").current_dir(&own))
                .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                .args(args)
                .output()
                .expect("ffmpeg runs");
            assert!(
                out.status.success(),
                "ffmpeg {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let old = at(&format!(".old.{}", std::process::id()));
        if !whole(&dir) && std::fs::rename(&dir, &old).is_ok() {
            let _ = std::fs::remove_dir_all(&old);
        }
        if std::fs::rename(&own, &dir).is_err() {
            if !whole(&dir) {
                return own.canonicalize().expect("canonical");
            }
            let _ = std::fs::remove_dir_all(&own);
        }
    }
    dir.canonicalize().expect("canonical")
}

/// The value of `key` in a line of `ffprobe -of compact`.
fn field(line: &str, key: &str) -> String {
    (line.split('|'))
        .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_default()
        .to_string()
}

/// `1.458667` as microseconds.
fn micros(s: &str) -> i64 {
    let (sign, s) = match s.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, s),
    };
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let us = format!("{frac:0<6}")[..6].parse::<i64>().expect("digits");
    sign * (int.parse::<i64>().expect("digits") * 1_000_000 + us)
}

/// Each frame's source time in flicks, from its timestamp and time base less the container's
/// start, as `ffprobe` decodes them (rounded to the nearest flick).
fn probed_times(file: &Path) -> Vec<Time> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .arg("format=start_time:stream=time_base:frame=best_effort_timestamp")
        .args(["-of", "compact"])
        .arg(file)
        .output()
        .expect("ffprobe runs");
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).expect("text");
    let (mut start, mut tb, mut ts) = (0i64, (1i128, 1i128), Vec::new());
    for line in text.lines() {
        if line.starts_with("frame") {
            ts.push(
                field(line, "best_effort_timestamp")
                    .parse::<i128>()
                    .expect("a time"),
            );
        } else if line.starts_with("stream") {
            let v = field(line, "time_base");
            let (n, d) = v.split_once('/').expect("n/d");
            tb = (n.parse().expect("n"), d.parse().expect("d"));
        } else if line.starts_with("format") {
            start = micros(&field(line, "start_time"));
        }
    }
    let start = (start as i128 * 7056 * 2 + 10).div_euclid(20);
    let flicks = |t: i128| {
        let x = t * tb.0 * FLICKS as i128;
        (2 * x + tb.1).div_euclid(2 * tb.1)
    };
    ts.iter()
        .map(|&t| Time((flicks(t) - start) as i64))
        .collect()
}

/// The frame number a grey frame shows.
fn code(px: &[u8]) -> u32 {
    (0..12)
        .map(|bit| {
            let x = (bit * W as usize / 12) + W as usize / 24;
            let y = H as usize / 4;
            u32::from(px[y * W as usize + x] > 128) << bit
        })
        .sum()
}

struct Read {
    times: Vec<Time>,
    frames: Vec<Vec<u8>>,
    ended: follow::Ended,
}

fn read(b: &Backend, src: &Source, range: (Time, Time)) -> Read {
    let (mut times, mut frames) = (Vec::new(), Vec::new());
    let ended = follow::frames(b, src, range, &CancelToken::new(), &mut |t, px| {
        times.push(t);
        frames.push(px.to_vec());
        true
    })
    .expect("frames");
    assert_eq!(ended.frames, times.len());
    Read {
        times,
        frames,
        ended,
    }
}

#[test]
fn frames_come_with_their_exact_times_and_ranges_read_alone_give_the_same() {
    let Some(b) = backend() else { return };
    let cancel = CancelToken::new();
    for (file, rate, _) in FOOTAGE {
        let path = footage_dir().join(file);
        let container = cinecut_media::probe::probe(&b, &path, &cancel).expect("probe");
        let entries = (cinecut_media::entry::needed(&container.container)).then(|| {
            cinecut_media::entry::scan(
                &b,
                &path,
                &container.container,
                container.size_bytes,
                &cancel,
            )
            .expect("entries")
        });
        let clock = cinecut_media::entry::clock(&b, &path, &cancel)
            .expect("clock")
            .expect("video");
        let (num, den) = rate.split_once('/').unwrap_or((rate, "1"));
        let rate = Rate::new(num.parse().expect("n"), den.parse().expect("d")).expect("rate");
        let src = Source {
            path: &path,
            entries: entries.as_ref(),
            clock,
            rate,
            size: (W, H),
            hwaccel: None,
        };
        let want = probed_times(&path);
        let n = want.len();
        assert!(n as u32 >= SECS * 20, "{file}: {n} frames");
        // The whole source.
        let whole = read(&b, &src, (Time::ZERO, Time(i64::MAX / 4)));
        assert_eq!(whole.times, want, "{file}");
        assert!(whole.ended.starts && whole.ended.next.is_none(), "{file}");
        for (i, f) in whole.frames.iter().enumerate() {
            assert_eq!(code(f) as usize, i, "{file}: frame {i}");
        }
        // Ranges from inside a frame, from a frame's start, and across where reading is sought.
        for (a, z, inside) in [
            (1, 9, true),
            (40, 75, false),
            (70, 71, true),
            (n - 9, n, false),
        ] {
            let from = match inside {
                true => Time((want[a].0 + want[a + 1].0) / 2),
                false => want[a],
            };
            let to = want.get(z).copied().unwrap_or(Time(i64::MAX / 4));
            let r = read(&b, &src, (from, to));
            assert_eq!(r.times, want[a..z], "{file}: frames {a}..{z}");
            assert_eq!(r.frames, whole.frames[a..z], "{file}: frames {a}..{z}");
            assert_eq!(r.ended.next, want.get(z).copied(), "{file}: after {z}");
            assert_eq!(r.ended.starts, a == 0, "{file}");
        }
        // Before the first frame: the first is shown there.
        let r = read(&b, &src, (Time::ZERO, want[3]));
        assert_eq!((r.times.len(), r.ended.starts), (3, true), "{file}");
        // Stopped by the caller.
        let mut seen = 0;
        let e = follow::frames(&b, &src, (want[5], want[50]), &cancel, &mut |_, _| {
            seen += 1;
            seen < 4
        })
        .expect("frames");
        assert!(e.stopped && e.frames == 4 && seen == 4, "{file}");
    }
}

#[test]
fn a_cancelled_read_stops() {
    let Some(b) = backend() else { return };
    let path = footage_dir().join("30.mp4");
    let cancel = CancelToken::new();
    let clock = cinecut_media::entry::clock(&b, &path, &cancel)
        .expect("clock")
        .expect("video");
    let src = Source {
        path: &path,
        entries: None,
        clock,
        rate: Rate::fps(30),
        size: (W, H),
        hwaccel: None,
    };
    let c = cancel.clone();
    let r = follow::frames(
        &b,
        &src,
        (Time::ZERO, Time(FLICKS * 5)),
        &cancel,
        &mut |_, _| {
            c.cancel();
            true
        },
    );
    assert!(
        matches!(r, Err(cinecut_media::MediaError::Cancelled)),
        "{r:?}"
    );
}

/// A hardware decoder gives the frames and times the software one gives, byte for byte, so the
/// places of a follow do not depend on which ran (or on a run started again in software). The
/// engine decodes 10-bit HEVC in hardware for a follow, as analysis does (D24, D67); H.264 and
/// 8-bit HEVC are checked as well, as D65 checked them for proxies.
#[test]
fn hardware_and_software_decoding_give_the_same_frames() {
    let Some(b) = backend() else { return };
    if !b.caps.hwaccels.iter().any(|h| h == "videotoolbox") {
        eprintln!("SKIPPED: this FFmpeg has no VideoToolbox");
        return;
    }
    assert_eq!(
        b.caps.analysis_hwaccel("hevc", Some("yuv420p10le")),
        Some("videotoolbox")
    );
    let cancel = CancelToken::new();
    let dir = std::env::temp_dir().join(format!("cinecut-follow-hw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a folder");
    for (file, codec, format) in [
        ("deep.mp4", "libx265", "yuv420p10le"),
        ("hevc.mp4", "libx265", "yuv420p"),
        ("avc.mp4", "libx264", "yuv420p"),
    ] {
        let path = dir.join(file);
        let out = path.to_string_lossy().into_owned();
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x360:r=30:d=2",
            "-c:v",
            codec,
            "-preset",
            "ultrafast",
            "-pix_fmt",
            format,
            "-x265-params",
            "log-level=error",
            &out,
        ]);
        let clock = cinecut_media::entry::clock(&b, &path, &cancel)
            .expect("clock")
            .expect("video");
        // Read at half size: the frames are scaled, as 4K footage is for a follow.
        let src = |hwaccel| Source {
            path: &path,
            entries: None,
            clock,
            rate: Rate::fps(30),
            size: (320, 180),
            hwaccel,
        };
        let all = (Time::ZERO, Time(i64::MAX / 4));
        let soft = read(&b, &src(None), all);
        let hard = read(&b, &src(Some("videotoolbox")), all);
        assert_eq!(soft.times.len(), 60, "{file}");
        assert_eq!(hard.times, soft.times, "{file}");
        let differ = (soft.frames.iter().zip(&hard.frames)).position(|(s, h)| s != h);
        assert_eq!(differ, None, "{file}: the first frame that differs");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
