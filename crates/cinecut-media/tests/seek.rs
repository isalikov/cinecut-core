//! Footage at a constant rate other than the film's, decoded from near the frames a range or a
//! part needs (P13.1, D56). Its frames are those of the graph that decodes it from the clip's in
//! point, bit for bit: the render of the whole runs that graph, and every range gives the same
//! frames, for 24, 25, 29.97, 50 and 59.94 fps footage in films of 24, 25, 30 and 60 fps; MP4
//! with the time base its muxer picks and with 90 kHz, MOV and Matroska; B-frames, an open GOP
//! and a single key frame; in points on and between source frames; ranges from many frames
//! (every residue where the rates repeat within a few frames, and frames where `fps` meets a
//! tie); overlays with keys and fades; painted pictures of the clip's own footage, of a clip an
//! effect shows and of a transition drawn by an effect, in ranges and in parts. Ranges more
//! than a second into a clip are sought (`-itsoffset`), which the tests check. A transport
//! stream and footage the probe finds variable are decoded from the in point as before. Plans
//! here carry no entries, so a transport stream is still sought the old way and its ranges are
//! compared with a whole render read the same way; that its frames are the source's (D57) is
//! tested with the engine (`entries.rs`). A jittered and a gapped file the probe finds constant
//! are sought, with the same frames.

use cinecut_media::painted::{self, Painter, Painters, Picture};
use cinecut_media::render::{self, Profile};
use cinecut_media::{Backend, CancelToken};
use cinecut_model::Project;
use cinecut_model::effect::{EffectDef, EffectUse};
use cinecut_model::fx::FxValue;
use cinecut_model::plan::{Paint, RenderPlan, Seek, plan};
use cinecut_model::project::{Asset, Clip, Item, Key, PosKey, Transform, TransitionKind, fnv1a64};
use cinecut_model::time::{FLICKS, Rate, Time};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// The footage's size.
const W: u32 = 160;
const H: u32 = 90;
/// Seconds of footage.
const SECS: u32 = 14;
/// Frames of each range.
const LEN: i64 = 4;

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

/// Grey footage whose top half shows the source frame number in 12 blocks (bit 0 on the left).
fn coded(rate: &str) -> String {
    format!(
        "color=c=gray:s={W}x{H}:r={rate}:d={SECS},format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*12/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'"
    )
}

/// Timestamps up to 4 ms early or late, as a camera's may be.
const JITTER: &str = ",setpts='(N/25+if(eq(mod(N,7),3),0.004,0)-if(eq(mod(N,11),5),0.003,0))/TB'";
/// One frame (at 6 s) missing.
const GAP: &str = ",select='not(eq(n,150))'";

/// (file, rate, filters after the code, output options besides x264's): every rate in MP4 with
/// the time base its muxer picks; 90 kHz MP4, MOV and Matroska; an open GOP, a single key frame;
/// a transport stream; jittered and gapped timestamps.
const FOOTAGE: &[(&str, &str, &str, &[&str])] = &[
    ("24.mp4", "24", "", &[]),
    ("25.mp4", "25", "", &[]),
    ("2997.mp4", "30000/1001", "", &[]),
    ("50.mp4", "50", "", &[]),
    ("5994.mp4", "60000/1001", "", &[]),
    ("24-90k.mp4", "24", "", &["-video_track_timescale", "90000"]),
    (
        "5994-90k.mp4",
        "60000/1001",
        "",
        &["-video_track_timescale", "90000"],
    ),
    ("25.mov", "25", "", &[]),
    ("5994.mov", "60000/1001", "", &[]),
    ("24.mkv", "24", "", &[]),
    ("2997.mkv", "30000/1001", "", &[]),
    (
        "2997-open.mp4",
        "30000/1001",
        "",
        &["-x264-params", "open-gop=1"],
    ),
    ("50-long.mp4", "50", "", &["-g", "1000"]),
    ("25.ts", "25", "", &[]),
    ("jitter.mkv", "25", JITTER, &["-fps_mode", "passthrough"]),
    ("gap.mkv", "25", GAP, &["-fps_mode", "passthrough"]),
    (
        "jitter.mp4",
        "25",
        JITTER,
        &[
            "-fps_mode",
            "passthrough",
            "-video_track_timescale",
            "90000",
        ],
    ),
    ("gap.mp4", "25", GAP, &["-fps_mode", "passthrough"]),
];

/// The footage's folder, shared by the tests that hold it: made by the first that asks while no
/// test holds it, removed when the last lets go and none of them failed, kept to look into if
/// one did. It reads as its path.
struct Footage(Arc<Folder>);

struct Folder {
    dir: PathBuf,
    failed: AtomicBool,
}

impl std::ops::Deref for Footage {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0.dir
    }
}

impl Drop for Footage {
    fn drop(&mut self) {
        // A test fails by panicking; then this runs while it unwinds.
        if std::thread::panicking() {
            self.0.failed.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if *self.failed.get_mut() || std::thread::panicking() {
            eprintln!("kept to look into: {}", self.dir.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// The folder of the footage (`cinecut-seek-{process}-{n}`, a name no folder has).
fn footage_dir() -> Footage {
    static HELD: Mutex<Weak<Folder>> = Mutex::new(Weak::new());
    static MADE: AtomicUsize = AtomicUsize::new(0);
    // A test that failed while it held the lock leaves nothing behind it.
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(folder) = held.upgrade() {
        return Footage(folder);
    }
    let dir = loop {
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cinecut-seek-{}-{n}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => break dir.canonicalize().expect("canonical"),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("a folder for the footage: {e}"),
        }
    };
    // Should FFmpeg fail, the folder is dropped while the test unwinds: kept.
    let folder = Arc::new(Folder {
        dir,
        failed: AtomicBool::new(false),
    });
    for (file, rate, filters, extra) in FOOTAGE {
        let source = format!("{}{filters}", coded(rate));
        let out = folder.dir.join(file);
        let mut args = vec!["-f", "lavfi", "-i", source.as_str()];
        args.extend([
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p", "-g",
            "48", "-threads", "2",
        ]);
        args.extend(extra.iter().copied());
        let out = out.to_string_lossy();
        args.push(&out);
        ffmpeg(&args);
    }
    *held = Arc::downgrade(&folder);
    Footage(folder)
}

fn asset(b: &Backend, id: &str, file: &str) -> Asset {
    let footage = footage_dir();
    let path = footage.join(file);
    Asset {
        id: id.into(),
        path: path.to_string_lossy().into_owned(),
        fingerprint: cinecut_media::probe::fingerprint(&path).expect("fingerprint"),
        media: cinecut_media::probe::probe(b, &path, &CancelToken::new()).expect("probe"),
        drawing: None,
        picture: None,
    }
}

fn film(fps: u32, (w, h): (u32, u32)) -> Project {
    let mut p = Project::new("seek");
    p.settings.width = w;
    p.settings.height = h;
    p.settings.fps = Rate::fps(fps);
    p
}

fn add(p: &mut Project, c: Clip) {
    p.clips.insert(c.id.clone(), c);
}

fn ms(n: i64) -> Time {
    Time::from_millis(n)
}

/// `n` frames and `hundredths` of one of footage at `rate` from its start.
fn src_at(rate: Rate, n: i64, hundredths: i64) -> Time {
    let num = FLICKS * i64::from(rate.den) * (100 * n + hundredths);
    Time(num / (100 * i64::from(rate.num)))
}

/// The picture of `plan` as the render's graph gives it (yuv420p frames), with the arguments.
fn picture(
    b: &Backend,
    plan: &RenderPlan,
    files: &painted::PaintedFiles,
) -> (Vec<u8>, Vec<OsString>) {
    let dir = footage_dir();
    let looks = render::bake_looks(std::slice::from_ref(plan), &dir).expect("looks");
    let args = render::compile_part_picture_painted(
        plan,
        Profile::Final,
        "libx264",
        &dir.join("unused.mp4"),
        &[],
        &looks,
        files,
    )
    .expect("arguments");
    let at = args
        .windows(2)
        .position(|w| w[0] == "-map" && w[1] == "[vtag]")
        .expect("the picture is mapped");
    let mut run: Vec<OsString> = args[..at + 2].to_vec();
    run.extend(["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"].map(OsString::from));
    let out = Command::new(&b.ffmpeg).args(&run).output().expect("ffmpeg");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let size = render::output_size(plan, Profile::Final);
    assert_eq!(
        out.stdout.len(),
        plan.total_frames as usize * painted::frame_len(size, false)
    );
    (out.stdout, args)
}

/// The 12-block code at the middle of the top half of a frame's region `(x, y, w, h)`.
fn code_in(frame: &[u8], width: u32, (x, y, w, h): (u32, u32, u32, u32)) -> u32 {
    let row = (y + h / 4) as usize * width as usize;
    (0..12)
        .filter(|b| frame[row + (x + w * (2 * b + 1) / 24) as usize] > 128)
        .map(|b| 1 << b)
        .sum()
}

/// Panics unless `got` (the frames of a range from film frame `k`) are frames `k..` of `whole`,
/// naming the first frame that differs and the source frames each shows in `regions`.
fn same(
    got: &[u8],
    whole: &[u8],
    k: i64,
    size: (u32, u32),
    regions: &[(u32, u32, u32, u32)],
    what: &str,
) {
    let frame = painted::frame_len(size, false);
    let want = &whole[k as usize * frame..k as usize * frame + got.len()];
    if got == want {
        return;
    }
    let (i, (g, w)) = (got.chunks(frame).zip(want.chunks(frame)))
        .enumerate()
        .find(|(_, (g, w))| g != w)
        .expect("a frame differs");
    let codes = |f: &[u8]| -> Vec<u32> { regions.iter().map(|r| code_in(f, size.0, *r)).collect() };
    panic!(
        "{what}, range from frame {k}: frame {} shows source frames {:?}, the whole {:?}",
        k + i as i64,
        codes(g),
        codes(w)
    );
}

/// `-ss` and `-itsoffset` (seconds) of the input of `file` in `args`.
fn seek_of(args: &[OsString], file: &str) -> (f64, Option<f64>) {
    let at = (args.windows(2))
        .position(|w| w[0] == "-i" && w[1].to_string_lossy().ends_with(file))
        .unwrap_or_else(|| panic!("{file} is read: {args:?}"));
    let start = args[..at]
        .iter()
        .rposition(|a| a == "-protocol_whitelist")
        .expect("an input");
    let value = |name: &str| -> Option<f64> {
        let i = args[start..at].iter().position(|a| a == name)?;
        args[start + i + 1].to_string_lossy().parse().ok()
    };
    (value("-ss").expect("-ss"), value("-itsoffset"))
}

/// Panics unless the input of `file` starts decoding about a second before `first` (seconds)
/// when that is later than its seek point (`lead` before `src_in`), keeping its times.
fn sought(args: &[OsString], file: &str, src_in: f64, first: f64, what: &str) {
    let (ss, its) = seek_of(args, file);
    let point = (src_in - 0.5).max(0.0);
    if first - 1.0 - point < 0.002 {
        assert_eq!(its, None, "{what}: {file} from its seek point");
        return;
    }
    let its = its.unwrap_or_else(|| panic!("{what}: {file} is not sought later ({ss})"));
    assert!(
        (ss - its - point).abs() < 2e-6 && ss <= first - 1.0 + 1e-6 && ss > first - 1.002,
        "{what}: {file} sought to {ss} (itsoffset {its}) for source time {first} from {src_in}"
    );
}

/// The film frames ranges start from: near the start (not sought), five in a row (every residue
/// of rates that repeat within five or six frames), frames where `fps` met ties when 90 kHz
/// or Matroska footage was sought without keeping its times (in the films of 25, 30 and 60
/// fps), and the last.
fn starts(fps: u32, n: i64) -> Vec<i64> {
    let f = i64::from(fps);
    let mut ks = vec![
        f / 4,
        f + 3,
        f + 4,
        f + 5,
        f + 6,
        f + 7,
        61,
        89,
        149,
        151,
        211,
        299,
        301,
        401,
        444,
        n - LEN,
    ];
    ks.retain(|&k| k + LEN <= n);
    ks.sort_unstable();
    ks.dedup();
    ks
}

/// How each footage file is read in a film at `fps`.
fn expected_seek(a: &Asset, fps: u32) -> Seek {
    let v = a.media.video.as_ref().expect("video");
    if v.vfr || a.media.container == "mpegts" {
        Seek::Start
    } else if v.rate == Rate::fps(fps) {
        Seek::Frame
    } else {
        Seek::Kept
    }
}

/// V1 of a film at `fps`: 8 s of `file` from `src_in`; every range shows the frames of the whole.
fn v1_ranges(b: &Backend, file: &str, fps: u32, src_in: Time) {
    let mut p = film(fps, (W, H));
    let a = asset(b, "f", file);
    let seek = expected_seek(&a, fps);
    p.assets.insert("f".into(), a);
    add(
        &mut p,
        Clip::new("c", "f", src_in, src_in.saturating_add(Time::from_secs(8))),
    );
    p.main_track_mut().items = vec![Item::Clip { clip: "c".into() }];
    let whole = plan(&p, None).expect("a plan");
    assert_eq!(whole.segments[0].seek, seek, "{file} at {fps} fps");
    let none = painted::PaintedFiles::new();
    let (frames, args) = picture(b, &whole, &none);
    assert_eq!(
        seek_of(&args, file).1,
        None,
        "the whole is not sought later"
    );
    let what = format!("{file} at {fps} fps from {}", src_in.decimal_secs());
    let regions = [(0, 0, W, H)];
    for k in starts(fps, whole.total_frames) {
        let range = plan(&p, Some((k, k + LEN))).expect("a range");
        let (got, args) = picture(b, &range, &none);
        same(&got, &frames, k, (W, H), &regions, &what);
        let first = src_in.as_secs_f64() + k as f64 / f64::from(fps);
        match seek {
            Seek::Kept => sought(&args, file, src_in.as_secs_f64(), first, &what),
            _ => assert_eq!(seek_of(&args, file).1, None, "{what}"),
        }
    }
}

/// Each file in each film: an in point on a source frame (75) and one between two (4 s and
/// 0.37 of a frame), taken in turn.
fn v1_cases(cases: &[(&str, &[u32])]) {
    let Some(b) = backend() else { return };
    let _footage = footage_dir();
    let mut turn = 0;
    for (file, films) in cases {
        let rate = asset(&b, "f", file).media.video.expect("video").rate;
        for &fps in *films {
            let src_in = if turn % 2 == 0 {
                src_at(rate, 75, 0)
            } else {
                Time::from_secs(4).saturating_add(src_at(rate, 0, 37))
            };
            turn += 1;
            v1_ranges(&b, file, fps, src_in);
        }
    }
}

#[test]
fn every_rate_in_every_film_shows_the_frames_of_the_whole_in_ranges() {
    v1_cases(&[
        ("24.mp4", &[24, 25, 30, 60]),
        ("25.mp4", &[24, 25, 30, 60]),
        ("2997.mp4", &[24, 25, 30, 60]),
        ("50.mp4", &[24, 25, 30, 60]),
        ("5994.mp4", &[24, 25, 30, 60]),
    ]);
}

#[test]
fn other_containers_and_key_frames_show_the_frames_of_the_whole_in_ranges() {
    v1_cases(&[
        ("24-90k.mp4", &[25, 30, 60]),
        ("5994-90k.mp4", &[24, 30]),
        ("25.mov", &[24, 30]),
        ("5994.mov", &[30, 60]),
        ("24.mkv", &[25, 30, 60]),
        ("2997.mkv", &[24, 60]),
        ("2997-open.mp4", &[25, 60]),
        ("50-long.mp4", &[24, 30]),
    ]);
}

#[test]
fn odd_footage_shows_the_frames_of_the_whole_in_ranges() {
    let Some(b) = backend() else { return };
    let _footage = footage_dir();
    // A transport stream is not sought through an index: decoded from the in point.
    let ts = asset(&b, "f", "25.ts");
    assert_eq!(expected_seek(&ts, 30), Seek::Start);
    for file in ["25.ts", "jitter.mkv", "gap.mkv", "jitter.mp4", "gap.mp4"] {
        v1_ranges(&b, file, 30, src_at(Rate::fps(25), 78, 12));
    }
}

/// An overlay on `track` of the asset named as it (in lower case) from `src_in`, 7 s long, at
/// `at`, half the frame's size, centred on `(x, y)`.
fn overlay(p: &mut Project, track: &str, src_in: Time, at: Time, (x, y): (f64, f64)) -> String {
    let id = track.to_lowercase();
    let mut c = Clip::new(&id, &id, src_in, src_in.saturating_add(Time::from_secs(7)));
    c.transform = Some(Transform {
        scale: 0.5,
        x,
        y,
        ..Transform::default()
    });
    add(p, c);
    p.overlay_track_mut(track).items.push(Item::Placed {
        clip: id.clone(),
        at,
    });
    id
}

#[test]
fn overlays_of_other_rates_show_the_frames_of_the_whole_in_ranges() {
    let Some(b) = backend() else { return };
    let _footage = footage_dir();
    let size = (2 * W, 2 * H);
    for fps in [25, 60] {
        let mut p = film(fps, size);
        let files = [
            ("v", "2997.mp4"),
            ("v2", "24-90k.mp4"),
            ("v3", "25.mov"),
            ("v4", "5994.mov"),
            ("v5", "50-long.mp4"),
        ];
        for (id, file) in files {
            p.assets.insert(id.into(), asset(&b, id, file));
        }
        add(&mut p, Clip::new("v", "v", ms(1000), ms(9000)));
        p.main_track_mut().items = vec![Item::Clip { clip: "v".into() }];
        // Opacity keys and fades; position keys; a fade out; scale keys, between frames.
        let o = overlay(
            &mut p,
            "V2",
            src_at(Rate::fps(24), 75, 0),
            ms(200),
            (0.25, 0.25),
        );
        let c = p.clips.get_mut(&o).expect("o");
        c.keys.opacity = vec![Key::new(ms(0), 0.5), Key::new(ms(2000), 1.0)];
        c.fade_in = ms(500);
        c.fade_out = ms(500);
        let o = overlay(&mut p, "V3", ms(2000), ms(0), (0.75, 0.25));
        let c = p.clips.get_mut(&o).expect("o");
        c.keys.pos = vec![
            PosKey {
                at: ms(0),
                x: 0.75,
                y: 0.25,
                curve: Default::default(),
            },
            PosKey {
                at: ms(4000),
                x: 0.7,
                y: 0.3,
                curve: Default::default(),
            },
        ];
        let o = overlay(&mut p, "V4", ms(1500), ms(500), (0.25, 0.75));
        p.clips.get_mut(&o).expect("o").fade_out = ms(1000);
        let src = Time::from_secs(4).saturating_add(src_at(Rate::fps(50), 0, 37));
        let o = overlay(&mut p, "V5", src, ms(0), (0.75, 0.75));
        p.clips.get_mut(&o).expect("o").keys.scale =
            vec![Key::new(ms(0), 0.45), Key::new(ms(3000), 0.5)];
        let whole = plan(&p, None).expect("a plan");
        for o in &whole.overlays {
            let seek = expected_seek(&p.assets[&o.clip], fps);
            assert_eq!(o.seek, seek, "{} at {fps} fps", o.clip);
        }
        // Items with keys on position or size are the painter's: what it is given is compared.
        let work =
            std::env::temp_dir().join(format!("cinecut-seek-over-{fps}-{}", std::process::id()));
        let make = |plan: &RenderPlan| {
            let _ = std::fs::remove_dir_all(&work);
            std::fs::create_dir_all(&work).expect("a folder");
            let (r, none) = (Recorder::default(), CancelToken::new());
            let looks = render::bake_looks(std::slice::from_ref(plan), &work).expect("looks");
            let files = painted::make_pictures(&b, plan, Profile::Final, &looks, &work, &r, &none)
                .expect("painted pictures");
            let out = picture(&b, plan, &files);
            (out.0, out.1, r.seen.into_inner().expect("seen"))
        };
        let (frames, _, given) = make(&whole);
        assert!(given.keys().any(|k| k.0 == "v3") && given.keys().any(|k| k.0 == "v5"));
        let (w, h) = (W, H);
        let regions = [(0, 0, w, h), (w, 0, w, h), (0, h, w, h), (w, h, w, h)];
        let what = format!("overlays at {fps} fps");
        for k in starts(fps, whole.total_frames) {
            let range = plan(&p, Some((k, k + LEN))).expect("a range");
            let (got, args, seen) = make(&range);
            for (key, hashes) in &seen {
                assert_eq!(Some(hashes), given.get(key), "{what}, {k}: {key:?}");
            }
            same(&got, &frames, k, size, &regions, &what);
            for o in range.overlays.iter().filter(|o| o.paint.is_none()) {
                let file = &files
                    .iter()
                    .find(|(id, _)| *id == o.clip)
                    .expect("a file")
                    .1;
                let what = format!("{what}, {k}, {}", o.clip);
                if o.seek == Seek::Frame {
                    assert_eq!(seek_of(&args, file).1, None, "{what}");
                    continue;
                }
                // Decoded from the frame the range needs unless a fade reaches it.
                let from = render_skip(o);
                let first = o.src_in.as_secs_f64() + from as f64 / f64::from(fps);
                sought(&args, file, o.src_in.as_secs_f64(), first, &what);
            }
        }
        let _ = std::fs::remove_dir_all(&work);
    }
}

/// The item frame an overlay's picture is decoded from in a range: the first shown, or its
/// start while its fade in is shown, or the start of its fade out.
fn render_skip(o: &cinecut_model::plan::PlannedOverlay) -> i64 {
    let mut skip = if o.fade_in_frames > o.head { 0 } else { o.head };
    if o.fade_out_frames > 0 {
        skip = skip.min(o.total_frames - o.fade_out_frames).max(0);
    }
    skip
}

/// Hashes of the pictures painters were given: (clip, clip frame, 0 for its own picture or 1 +
/// the place of a shown clip in `Paint::shown_footage`).
#[derive(Default)]
struct Recorder {
    seen: Mutex<Seen>,
}

type Seen = BTreeMap<(String, i64, usize), BTreeSet<u64>>;

struct Recording<'a> {
    r: &'a Recorder,
    clip: String,
}

impl Painters for Recorder {
    fn painter(
        &self,
        paint: &Paint,
        _: (u32, u32),
        _: bool,
    ) -> Result<Box<dyn Painter + '_>, String> {
        Ok(Box::new(Recording {
            r: self,
            clip: paint.clip.clone(),
        }))
    }

    fn key(&self, paint: &Paint) -> String {
        format!("recorder-{}", paint.key())
    }
}

impl Painter for Recording<'_> {
    fn paint(
        &self,
        n: i64,
        picture: Option<Picture>,
        shown: &[Picture],
        out: &mut [u8],
    ) -> Result<(), String> {
        let mut seen = self.r.seen.lock().expect("seen");
        let pictures = picture
            .iter()
            .map(|p| (0, p))
            .chain(shown.iter().enumerate().map(|(i, p)| (i + 1, p)));
        for (i, p) in pictures {
            seen.entry((self.clip.clone(), n, i))
                .or_default()
                .insert(fnv1a64(p.yuv));
        }
        match (picture, shown.first()) {
            (Some(p), _) | (None, Some(&p)) if p.yuv.len() == out.len() => {
                out.copy_from_slice(p.yuv)
            }
            _ => out.fill(128),
        }
        Ok(())
    }
}

/// An effect of the painted test: it draws the picture, a clip it shows and a transition.
fn effects(p: &mut Project) {
    for (name, text) in [
        ("keep", "effect keep() {\n  picture\n}"),
        ("over", "effect over(other) {\n  picture\n  other\n}"),
        ("cross", "effect cross() {\n  from\n  to\n}"),
    ] {
        p.effects.insert(name.into(), EffectDef::new(text));
    }
}

/// A FFmpeg that writes its arguments into `log`, a line for each run.
fn logging(b: &Backend, dir: &Path) -> (Backend, PathBuf) {
    let log = dir.join("ffmpeg.log");
    let script = dir.join("ffmpeg-logged");
    let text = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
        log.display(),
        b.ffmpeg.display()
    );
    std::fs::write(&script, text).expect("a script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&script, mode).expect("mode");
    }
    // The system checks a new program once: before anything that has a deadline runs it.
    // Linux refuses to run a file that is open for writing, and another test that starts a process
    // in this moment holds it open until that process runs its own program: ask again.
    let out = (0..200)
        .find_map(|_| match Command::new(&script).arg("-version").output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(10));
                None
            }
            r => Some(r.expect("it runs")),
        })
        .expect("not busy for 2 s");
    assert!(out.status.success());
    let _ = std::fs::remove_file(&log);
    let logged = Backend {
        ffmpeg: script,
        ..b.clone()
    };
    (logged, log)
}

#[test]
fn painted_pictures_of_other_rates_are_the_same_in_ranges_and_parts() {
    let Some(b) = backend() else { return };
    let _footage = footage_dir();
    let dir = std::env::temp_dir().join(format!("cinecut-seek-painted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a folder");
    let (logged, log) = logging(&b, &dir);
    let mut p = film(30, (W, H));
    effects(&mut p);
    for (id, file) in [
        ("a", "5994.mp4"),
        ("b", "24-90k.mp4"),
        ("t", "25.mov"),
        ("o", "2997.mkv"),
    ] {
        p.assets.insert(id.into(), asset(&b, id, file));
    }
    // V1: a (59.94 fps) shows t (25 fps MOV); a transition drawn by an effect; b (24 fps, 90 kHz)
    // with an effect. V2: o (29.97 fps Matroska) with an effect and a fade in.
    let mut a = Clip::new(
        "a",
        "a",
        src_at(Rate::new(60000, 1001).expect("a rate"), 75, 0),
        ms(9000),
    );
    a.fx = vec![EffectUse::new(
        "over",
        BTreeMap::from([("other".to_string(), FxValue::Clip("t".into()))]),
    )];
    let mut bb = Clip::new("b", "b", ms(2000), ms(8000));
    bb.fx = vec![EffectUse::new("keep", BTreeMap::new())];
    let mut o = Clip::new("o", "o", ms(2500), ms(7500));
    o.fx = vec![EffectUse::new("keep", BTreeMap::new())];
    o.fade_in = ms(300);
    o.transform = Some(Transform {
        scale: 0.5,
        ..Transform::default()
    });
    for c in [a, bb, o, Clip::new("t", "t", ms(1370), ms(9370))] {
        add(&mut p, c);
    }
    p.main_track_mut().items = vec![
        Item::Clip { clip: "a".into() },
        Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: ms(500),
            effect: Some(Box::new(EffectUse::new("cross", BTreeMap::new()))),
        },
        Item::Clip { clip: "b".into() },
    ];
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "o".into(),
        at: ms(400),
    });
    let whole = plan(&p, None).expect("a plan");
    let n = whole.total_frames;
    let cancel = CancelToken::new();
    let make = |plan: &RenderPlan, r: &Recorder| -> (Vec<u8>, Vec<OsString>) {
        let work = dir.join("work");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).expect("a folder");
        let looks = render::bake_looks(std::slice::from_ref(plan), &work).expect("looks");
        let files =
            painted::make_pictures(&logged, plan, Profile::Final, &looks, &work, r, &cancel)
                .expect("painted pictures");
        picture(&b, plan, &files)
    };
    let all = Recorder::default();
    let (frames, _) = make(&whole, &all);
    let all = all.seen.into_inner().expect("seen");
    assert!(all.values().all(|h| h.len() == 1));
    let shown = all.keys().filter(|(_, _, i)| *i > 0).count();
    assert!(shown > 0, "the clips shown were decoded");
    let regions = [(0, 0, W, H)];
    // Ranges where every clip decoded starts more than a second in (from 230, the transition's
    // `to` and b start near their first frames).
    let deep = [100, 149, 151, 160, 200, n - LEN];
    for k in [10, 45, 70, 100, 149, 151, 160, 200, 230, n - LEN] {
        let range = plan(&p, Some((k, k + LEN))).expect("a range");
        let r = Recorder::default();
        let _ = std::fs::remove_file(&log);
        let (got, _) = make(&range, &r);
        same(&got, &frames, k, (W, H), &regions, "painted");
        let seen = r.seen.into_inner().expect("seen");
        assert!(!seen.is_empty());
        for (key, hashes) in &seen {
            assert_eq!(Some(hashes), all.get(key), "range from {k}: {key:?}");
        }
        let runs = std::fs::read_to_string(&log).unwrap_or_default();
        let decoders: Vec<&str> = runs.lines().filter(|l| l.ends_with("pipe:1")).collect();
        assert!(!decoders.is_empty());
        if deep.contains(&k) {
            for line in decoders {
                assert!(line.contains("-itsoffset"), "range from {k}: {line}");
            }
        }
    }
    // In parts, as a render makes them: the same pictures.
    let cuts = [(0, 100), (100, 170), (170, n)];
    let parts: Vec<RenderPlan> = cuts
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part"))
        .collect();
    let r = Recorder::default();
    let out = dir.join("parts.mp4");
    let report =
        render::render_parts_painted(&b, &whole, &parts, Profile::Final, &out, None, &r, &cancel)
            .expect("a render");
    assert!(report.ok(), "{:?}", report.problems);
    assert_eq!(r.seen.into_inner().expect("seen"), all);
    let _ = std::fs::remove_dir_all(&dir);
}
