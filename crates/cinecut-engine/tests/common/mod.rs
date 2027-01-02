//! Synthetic, reproducible media fixtures generated with FFmpeg test sources.
//!
//! - `red.mp4` / `blue.mp4`: 320x180, 30 fps, 4 s. The top half encodes the source frame
//!   number as 8 black/white blocks (bit 0 on the left); the bottom half is a solid color that
//!   identifies the file. Audio: a 440 Hz (red) or 880 Hz (blue) sine at 48 kHz.
//! - `shots.mp4`: 320x180, 30 fps, 8 s with hard cuts at 2 s, 3 s and 5 s: moving test
//!   pattern [0,2), black [2,3), static bars [3,5), zooming fractal [5,8). Audio: 440 Hz,
//!   silence [2,3), 660 Hz.
//! - `pal43.mp4`: 640x480 (4:3), 25 fps, 3 s, no audio.
//! - `red25.mp4`: like `red.mp4` (frame code, 440 Hz) at 25 fps, for rate conversion.
//! - `tone660.m4a`: audio only, a 660 Hz sine at 48 kHz, 6 s (a "music" source). All sines
//!   have FFmpeg's default amplitude (1/8, -18.1 dBFS), so their levels compare directly.

#![allow(
    dead_code,
    reason = "each integration test binary uses a different subset"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

pub fn ffmpeg_available() -> bool {
    let ok = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        && Command::new("ffprobe")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    if !ok && std::env::var("CINECUT_REQUIRE_FFMPEG").is_ok() {
        panic!("CINECUT_REQUIRE_FFMPEG is set but ffmpeg/ffprobe are not available");
    }
    if !ok {
        eprintln!(
            "SKIPPED: ffmpeg/ffprobe not found (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)"
        );
    }
    ok
}

/// Whether this FFmpeg has every encoder that output options `opts` name (`-c`, `-c:v`, `-c:a`),
/// so that test footage `file` can be made with them. Footage that cannot is left out of its test
/// with a line that names it and the encoder (Homebrew's plain `ffmpeg` has no libtheora,
/// libvorbis or libspeex); with `CINECUT_EXPECT_ENCODERS=1` (Linux CI, scripts/ci_linux.sh) that
/// fails instead.
pub fn can_make(file: &str, opts: &[&str]) -> bool {
    static ENCODERS: OnceLock<String> = OnceLock::new();
    let list = ENCODERS.get_or_init(|| {
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .expect("spawn ffmpeg");
        String::from_utf8_lossy(&out.stdout).into_owned()
    });
    // " A....D flac   FLAC (Free Lossless Audio Codec)"
    let has = |name: &str| {
        list.lines()
            .any(|l| l.split_whitespace().nth(1) == Some(name))
    };
    let missing = (opts.windows(2))
        .filter(|w| matches!(w[0], "-c" | "-c:v" | "-c:a"))
        .map(|w| w[1])
        .find(|enc| *enc != "copy" && !has(enc));
    match missing {
        None => true,
        Some(enc) if std::env::var("CINECUT_EXPECT_ENCODERS").is_ok_and(|v| v == "1") => {
            panic!("CINECUT_EXPECT_ENCODERS=1 but FFmpeg has no encoder {enc} for {file}")
        }
        Some(enc) => {
            eprintln!(
                "SKIPPED {file}: FFmpeg has no encoder {enc} (set CINECUT_EXPECT_ENCODERS=1 to fail instead)"
            );
            false
        }
    }
}

/// FFmpeg's arguments for one file of test footage, which they write by its name (the last
/// argument) in the folder they run in.
pub type Job = Vec<String>;

/// A job of `args`.
pub fn job(args: &[&str]) -> Job {
    args.iter().map(|a| a.to_string()).collect()
}

fn run_in(dir: &Path, args: &[String]) {
    let out = Command::new("ffmpeg")
        .current_dir(dir)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("spawn ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The folder of the footage that `jobs` make, made once and found again by later runs and by
/// test programs running at once. Its name has a hash of the jobs and of the FFmpeg that runs
/// them, so other footage or another FFmpeg makes another folder. It is made under a name of its
/// own and renamed into place: a folder found by its name is whole. One that lost files (systems
/// clean their temporary folders) is made again.
pub fn kept(name: &str, jobs: &[Job]) -> PathBuf {
    let ffmpeg = Command::new("ffmpeg").arg("-version").output();
    let mut recipe = ffmpeg.expect("spawn ffmpeg").stdout;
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
        std::fs::create_dir_all(&own).expect("a folder for footage");
        for args in jobs {
            run_in(&own, args);
        }
        // One that lost files makes way; one another test program made meanwhile stays.
        let old = at(&format!(".old.{}", std::process::id()));
        if !whole(&dir) && std::fs::rename(&dir, &old).is_ok() {
            let _ = std::fs::remove_dir_all(&old);
        }
        if std::fs::rename(&own, &dir).is_err() {
            if !whole(&dir) {
                return own.canonicalize().expect("canonical footage folder");
            }
            let _ = std::fs::remove_dir_all(&own);
        }
    }
    dir.canonicalize().expect("canonical footage folder")
}

fn framecode(color: &str) -> String {
    framecode_at(color, 30)
}

fn framecode_at(color: &str, rate: u32) -> String {
    format!(
        "color=c={color}:s=320x180:r={rate}:d=4,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'"
    )
}

pub fn fixtures() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let enc = ["-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k"];
        let mut jobs: Vec<Job> = Vec::new();
        for (name, color, freq) in [("red", "red", 440), ("blue", "blue", 880)] {
            let mut args: Vec<String> = vec!["-f".into(), "lavfi".into(), "-i".into(), framecode(color), "-f".into(), "lavfi".into(), "-i".into()];
            args.push(format!("sine=f={freq}:sample_rate=48000:d=4"));
            args.extend(enc.iter().map(|s| s.to_string()));
            args.extend(["-shortest".into(), format!("{name}.mp4")]);
            jobs.push(args);
        }
        let graph = "[0:v][1:v][2:v][3:v]concat=n=4:v=1:a=0,format=yuv420p[v];[4:a][5:a][6:a]concat=n=3:v=0:a=1[a]";
        let mut args: Vec<String> = Vec::new();
        for src in [
            "testsrc2=s=320x180:r=30:d=2",
            "color=c=black:s=320x180:r=30:d=1",
            "smptebars=s=320x180:r=30:d=2",
        ] {
            args.extend(["-f".into(), "lavfi".into(), "-i".into(), src.into()]);
        }
        args.extend(["-f".into(), "lavfi".into(), "-t".into(), "3".into(), "-i".into(), "mandelbrot=s=320x180:r=30".into()]);
        for src in ["sine=f=440:sample_rate=48000:d=2", "anullsrc=r=48000:cl=mono:d=1", "sine=f=660:sample_rate=48000:d=5"] {
            args.extend(["-f".into(), "lavfi".into(), "-i".into(), src.into()]);
        }
        args.extend(["-filter_complex".into(), graph.into(), "-map".into(), "[v]".into(), "-map".into(), "[a]".into()]);
        args.extend(enc.iter().map(|s| s.to_string()));
        args.push("shots.mp4".into());
        jobs.push(args);
        let mut args: Vec<String> = vec!["-f".into(), "lavfi".into(), "-i".into(), framecode_at("red", 25), "-f".into(), "lavfi".into(), "-i".into(), "sine=f=440:sample_rate=48000:d=4".into()];
        args.extend(enc.iter().map(|s| s.to_string()));
        args.extend(["-shortest".into(), "red25.mp4".into()]);
        jobs.push(args);
        jobs.push(job(&["-f", "lavfi", "-i", "testsrc=s=640x480:r=25:d=3", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "pal43.mp4"]));
        jobs.push(job(&["-f", "lavfi", "-i", "sine=f=660:sample_rate=48000:d=6", "-c:a", "aac", "-b:a", "128k", "tone660.m4a"]));
        kept("fixtures", &jobs)
    })
}

/// A synthetic song at 120 BPM in 4/4, 40 s of AAC: a kick on 1 and 3, a snare on 2 and 4 louder
/// than the kick, a hi-hat on every beat, and a chord over each bar (C, F, G, A minor, its root
/// in the bass). It starts on the last beat of a bar, so the first downbeat is at 0.5 s.
pub const SONG: &str = "aevalsrc='st(0\\,t+1.5)\\;st(1\\,mod(ld(0)\\,1))\\;st(2\\,mod(floor(ld(0)/2)\\,4))\\;st(3\\,65.41+21.9*eq(ld(2)\\,1)+32.59*eq(ld(2)\\,2)+44.59*eq(ld(2)\\,3))\\;lt(ld(1)\\,0.5)*0.45*exp(-ld(1)/0.07)*sin(2*PI*(50+60*exp(-ld(1)/0.03))*ld(1))+gte(ld(1)\\,0.5)*0.9*exp(-(ld(1)-0.5)/0.05)*(0.8*(2*random(4)-1)+0.3*sin(2*PI*190*t))+0.12*(2*random(5)-1)*exp(-mod(ld(0)\\,0.5)/0.01)+0.07*min(1\\,mod(ld(0)\\,2)/0.01)*(1-0.15*mod(ld(0)\\,2))*(sin(2*PI*ld(3)*t)+sin(4*PI*ld(3)*t)+sin(2*PI*(2.5-0.1*eq(ld(2)\\,3))*ld(3)*t)+sin(6*PI*ld(3)*t)+sin(8*PI*ld(3)*t))':s=48000:d=40";

/// Makes `SONG` as `name` in `dir`.
pub fn make_song(dir: &Path, name: &str) {
    let o = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            SONG,
        ])
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(dir.join(name))
        .output()
        .expect("run ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// A fresh working directory of the test's own containing copies of the fixtures, removed when
/// the test passes.
pub fn workdir(tag: &str) -> TestDir {
    let src = fixtures();
    let dir = std::env::temp_dir().join(format!("cinecut-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("workdir");
    for f in [
        "red.mp4",
        "blue.mp4",
        "shots.mp4",
        "pal43.mp4",
        "red25.mp4",
        "tone660.m4a",
    ] {
        std::fs::copy(src.join(f), dir.join(f)).expect("copy fixture");
    }
    TestDir::own(dir.canonicalize().expect("canonical workdir"))
}

/// A folder of one test's own: removed when the test passes, kept to look into when it fails
/// (its path is printed then). It reads as its path.
pub struct TestDir(PathBuf);

impl TestDir {
    /// Looks after `dir`, a folder the test has just made.
    pub fn own(dir: PathBuf) -> TestDir {
        TestDir(dir)
    }
}

impl std::ops::Deref for TestDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TestDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // A test fails by panicking; then this runs while it unwinds.
        if std::thread::panicking() {
            eprintln!("kept to look into: {}", self.0.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Where a folder that the tests of one run share is found while one of them uses it: footage
/// made once, and what the tests write beside it.
pub struct Slot(Mutex<Weak<Shared>>);

/// What a [`SharedDir`] holds: the folder, and whether a test that held it failed.
pub struct Shared {
    dir: PathBuf,
    failed: AtomicBool,
}

/// A test's hold on a shared folder. It reads as the folder's path. The folder is removed when
/// the last test that holds it lets go and none of them failed, and kept to look into if one
/// did; a test that asks after that gets a new one.
pub struct SharedDir(Arc<Shared>);

impl Slot {
    pub const fn new() -> Slot {
        Slot(Mutex::new(Weak::new()))
    }

    /// The folder a test holds now, or a new one (`cinecut-{name}-{process}-{n}`, a name no
    /// folder has) that `build` fills.
    pub fn get(&self, name: &str, build: impl FnOnce(&Path)) -> SharedDir {
        // A test that failed while it held the lock leaves nothing behind it.
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = slot.upgrade() {
            return SharedDir(held);
        }
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let dir = loop {
            let n = MADE.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("cinecut-{name}-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => break dir.canonicalize().expect("a canonical folder"),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("a folder for {name}: {e}"),
            }
        };
        let held = Arc::new(Shared {
            dir,
            failed: AtomicBool::new(false),
        });
        // Should `build` fail, the folder is dropped while the test unwinds: kept.
        build(&held.dir);
        *slot = Arc::downgrade(&held);
        SharedDir(held)
    }
}

impl Default for Slot {
    fn default() -> Slot {
        Slot::new()
    }
}

impl std::ops::Deref for SharedDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0.dir
    }
}

impl AsRef<Path> for SharedDir {
    fn as_ref(&self) -> &Path {
        &self.0.dir
    }
}

impl Drop for SharedDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.failed.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if *self.failed.get_mut() || std::thread::panicking() {
            eprintln!("kept to look into: {}", self.dir.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// A stub `whisper-cli` and its model file for speech checks: it answers for the passes of a
/// check from 1 s ("we run home"; every second pass has "walk"), whose cuts start at 0.7 s
/// (three narrow passes) and 0 s (three wide ones), and logs one line per run to `runs.txt`.
/// While a file `slow` exists beside it, it hangs.
#[cfg(unix)]
pub fn whisper_stub(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "whisper.cpp version: 0.0-stub"; exit 0; fi
dir=$(dirname "$0")
echo run >> "$dir/runs.txt"
[ -e "$dir/slow" ] && exec sleep 60
word() { echo "{\"offsets\":{\"from\":$1,\"to\":$(($1 + 300))},\"text\":\" $2\"}"; }
while [ $# -gt 0 ]; do
  if [ "$1" = -f ]; then
    case "$2" in *pass[012].wav) at=400 ;; *) at=1100 ;; esac
    case "$2" in *pass[024].wav) verb=run ;; *) verb=walk ;; esac
    echo "{\"transcription\":[$(word $at we),$(word $((at + 400)) $verb),$(word $((at + 800)) home)]}" > "$2.json"
    shift
  fi
  shift
done
"#;
    let bin = dir.join("whisper-cli");
    std::fs::write(&bin, script).expect("stub");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("stub mode");
    first_run(&bin, "--version");
    let model = dir.join("ggml-stub.bin");
    std::fs::write(&model, b"not a real model").expect("stub model");
    (bin, model)
}

/// Runs a program a test has just written once, before the test itself does. Linux refuses to run a
/// file that is open for writing, and another test that starts a process in that moment holds it
/// open until that process runs its own program; after one run nothing does.
pub fn first_run(program: &Path, arg: &str) {
    for _ in 0..200 {
        match Command::new(program).arg(arg).output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            r => {
                assert!(r.expect("it runs").status.success());
                return;
            }
        }
    }
    panic!("{} is busy for 2 s", program.display());
}

/// Decode the frame code (top-half bit blocks) from an RGB frame.
pub fn read_framecode(img: &cinecut_perception::Image) -> u32 {
    let y = img.h / 4;
    let mut n = 0;
    for b in 0..8 {
        let x = img.w * (2 * b + 1) / 16;
        let [r, g, bl] = img.get(x, y);
        let luma = (r as u32 * 299 + g as u32 * 587 + bl as u32 * 114) / 1000;
        if luma > 128 {
            n |= 1 << b;
        }
    }
    n
}

/// "red", "blue" or "black" from the bottom-half color.
pub fn read_color(img: &cinecut_perception::Image) -> &'static str {
    let [r, g, b] = img.get(img.w / 2, img.h * 3 / 4);
    if r > 150 && g < 90 && b < 90 {
        "red"
    } else if b > 150 && r < 90 && g < 90 {
        "blue"
    } else if r < 40 && g < 40 && b < 40 {
        "black"
    } else {
        "other"
    }
}

/// Dominant frequency estimate from zero crossings of mono f32 samples.
pub fn zero_cross_hz(samples: &[f32], rate: u32) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|w| (w[0] <= 0.0) != (w[1] <= 0.0))
        .count();
    crossings as f64 / 2.0 / (samples.len() as f64 / rate as f64)
}

/// Level in dBFS of the `freq` component of mono f32 samples: the amplitude of a sine at that
/// frequency (Goertzel/DTFT at exactly `freq`, Hann window), so mixed tones are measured
/// separately. A full-scale sine reads 0 dB; FFmpeg's default `sine` source reads -18.1 dB.
pub fn tone_db(samples: &[f32], rate: u32, freq: f64) -> f64 {
    let n = samples.len();
    if n < 2 {
        return f64::NEG_INFINITY;
    }
    let (mut re, mut im, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
    for (i, &v) in samples.iter().enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (n - 1) as f64).cos();
        let ph = std::f64::consts::TAU * freq * i as f64 / rate as f64;
        re += v as f64 * w * ph.cos();
        im -= v as f64 * w * ph.sin();
        wsum += w;
    }
    let amp = 2.0 * re.hypot(im) / wsum;
    20.0 * amp.max(1e-12).log10()
}

/// Decode mono f32 audio of `[from, from+dur)` seconds from a file.
pub fn decode_audio(path: &Path, from: f64, dur: f64) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &format!("{from}"),
            "-t",
            &format!("{dur}"),
            "-i",
        ])
        .arg(path)
        .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .expect("decode audio");
    out.stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// Integrated loudness (LUFS) and sample peak (dBFS) of a file, measured by FFmpeg's own
/// `ebur128` filter (independent of Cinecut's analyzer).
pub fn ebur128(path: &Path) -> (f64, f64) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-nostats", "-hide_banner", "-i"])
        .arg(path)
        .args(["-filter_complex", "ebur128=peak=sample", "-f", "null", "-"])
        .output()
        .expect("run ebur128");
    let text = String::from_utf8_lossy(&out.stderr);
    let summary = text.rsplit("Summary:").next().unwrap_or("");
    let value = |key: &str| -> f64 {
        summary
            .lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("no '{key}' in ebur128 output:\n{text}"))
    };
    (value("I:"), value("Peak:"))
}
