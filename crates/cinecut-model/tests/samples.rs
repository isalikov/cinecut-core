//! A render in parts holds the samples of the whole render (P13.2, D60): whatever the cuts, a
//! part of frames `[a, b)` has the whole's samples `F(b) - F(a)` (F(k): the samples of the first
//! k frames of the whole), and everything in it lies on the whole's samples: segments, dissolves,
//! the pre-roll, the samples of a clip before a part, layers on A2..A9, the sound of overlays,
//! stretched sound and ducked beds. Random films and cuts with a fixed seed, at 23.976 to 60 fps,
//! at 48 and 44.1 kHz. Where a frame is a whole number of samples, every number is the one parts
//! had before, so such films keep the arguments of their renders.
//!
//! The sound itself, rendered in parts and whole, is compared in `cinecut-media/tests/samples.rs`.

use cinecut_model::duck::{Duck, duck_keys};
use cinecut_model::pace::Freeze;
use cinecut_model::plan::{RenderPlan, Seek, plan};
use cinecut_model::project::{Key, Track, TrackKind, TransitionKind};
use cinecut_model::time::Speed;
use cinecut_model::{Asset, AudioInfo, Clip, Item, MediaInfo, Project, Rate, Time, VideoInfo};

/// splitmix64: random numbers that are the same on every machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `lo..hi`.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo) as u64) as i64
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const RATES: [(u32, u32); 8] = [
    (24000, 1001),
    (30000, 1001),
    (60000, 1001),
    (24, 1),
    (25, 1),
    (30, 1),
    (50, 1),
    (60, 1),
];

fn rate((num, den): (u32, u32)) -> Rate {
    Rate::new(num, den).expect("a rate")
}

/// Footage of 10 minutes: a picture at `rate` (variable when `vfr`) with sound, or sound alone.
fn asset(id: &str, picture: Option<(Rate, bool)>, sample_rate: u32) -> Asset {
    let long = Time::from_secs(600);
    Asset {
        id: id.into(),
        path: format!("/m/{id}.mov"),
        fingerprint: id.into(),
        drawing: None,
        picture: None,
        media: MediaInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            duration: long,
            start: Time::ZERO,
            size_bytes: 1,
            bit_rate: None,
            video: picture.map(|(rate, vfr)| VideoInfo {
                codec: "h264".into(),
                width: 320,
                height: 180,
                display_width: 320,
                display_height: 180,
                rotation: 0,
                rate,
                vfr,
                duration: Some(long),
                frames: None,
                pix_fmt: None,
                color_space: None,
                color_transfer: None,
                color_primaries: None,
                color_range: None,
            }),
            audio: Some(AudioInfo {
                codec: "pcm_s16le".into(),
                sample_rate,
                channels: 2,
                layout: None,
                duration: Some(long),
            }),
            audio_streams: 1,
        },
    }
}

/// An in point: on a frame of the film, or anywhere (whole milliseconds or not), from under half
/// a second (read from the file's start) to later.
fn in_point(r: &mut Rng, fps: Rate) -> Time {
    match r.range(0, 4) {
        0 => fps.frames_to_time(r.range(0, 12)),
        1 => fps.frames_to_time(r.range(12, 2000)),
        2 => Time::from_millis(r.range(0, 4000)),
        _ => Time(r.range(0, 4 * 705_600_000)),
    }
}

/// A random film at `fps` and `sample_rate`: clips on V1 of footage at its rate (sought to a
/// frame), at another (`Seek::Kept`) and at a variable one, sped up and with held frames
/// (stretched sound), with fades, volume keys, gaps and dissolves; beds on A2 and A3, one of them
/// ducked, with fades and keys; an overlay with its sound.
fn film(r: &mut Rng, fps: Rate, sample_rate: u32) -> Project {
    let mut p = Project::new("samples");
    p.settings.fps = fps;
    p.settings.sample_rate = sample_rate;
    p.settings.width = 320;
    p.settings.height = 180;
    let other = if fps == Rate::fps(25) {
        Rate::fps(30)
    } else {
        Rate::fps(25)
    };
    for (id, picture) in [
        ("same", Some((fps, false))),
        ("other", Some((other, false))),
        ("vfr", Some((fps, true))),
        ("song", None),
    ] {
        let source_rate = if r.chance(50) { sample_rate } else { 48_000 };
        p.assets.insert(id.into(), asset(id, picture, source_rate));
    }
    let frame = |n: i64| fps.frames_to_time(n);
    let mut items = Vec::new();
    let n = r.range(3, 8);
    let mut last_len = 0;
    for i in 0..n {
        let id = format!("c{i}");
        let source = match r.range(0, 10) {
            0..=5 => "same",
            6 | 7 => "other",
            _ => "vfr",
        };
        let len = r.range(4, 80);
        let src_in = in_point(r, fps);
        let mut c = Clip::new(&id, source, src_in, src_in.saturating_add(frame(len)));
        if r.chance(15) {
            c.speed = Speed::new(3, 2).expect("a speed");
        } else if r.chance(15) {
            let at = src_in.saturating_add(frame(r.range(0, len)));
            c.freezes = vec![Freeze {
                at: Some(at),
                dur: frame(r.range(1, 20)),
            }];
        }
        let shown = c.frames(fps);
        if r.chance(40) {
            c.fade_in = frame(r.range(1, shown / 2 + 1));
        }
        if r.chance(40) {
            c.fade_out = frame(r.range(1, shown / 2 + 1));
        }
        if r.chance(20) {
            c.keys.volume = vec![Key::new(Time::ZERO, -6.0), Key::new(frame(shown), 0.0)];
        } else if r.chance(30) {
            c.gain_db = -3.5;
        }
        p.clips.insert(id.clone(), c);
        // A dissolve between two clips, at most a third of either.
        let d = last_len.min(shown) / 3;
        if i > 0 && d >= 1 && r.chance(40) {
            items.push(Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: frame(r.range(1, d + 1)),
                effect: None,
            });
        } else if i > 0 && r.chance(20) {
            items.push(Item::Gap {
                duration: frame(r.range(1, 20)),
            });
        }
        items.push(Item::Clip { clip: id });
        last_len = shown;
    }
    p.main_track_mut().items = items;
    // Beds: items one after another on A2 and A3, at times that are no frame.
    let ms = Time::from_millis;
    for track in ["A2", "A3"] {
        let mut at = ms(r.range(0, 1500));
        let mut placed = Vec::new();
        for j in 0..r.range(1, 3) {
            let id = format!("{track}-{j}");
            let src_in = in_point(r, fps);
            let len = ms(r.range(300, 3000));
            let mut c = Clip::new(&id, "song", src_in, src_in.saturating_add(len));
            if r.chance(50) {
                c.fade_in = ms(r.range(1, 150));
                c.fade_out = ms(r.range(1, 150));
            }
            if r.chance(30) {
                c.keys.volume = vec![Key::new(ms(100), -9.0), Key::new(ms(250), -1.0)];
            }
            if track == "A2" && j == 0 {
                c.duck = Some(Box::new(Duck {
                    db: -12.0,
                    fade: ms(250),
                }));
            }
            let mut held = Time::ZERO;
            if r.chance(20) {
                held = frame(r.range(1, 10));
                c.freezes = vec![Freeze {
                    at: Some(src_in.saturating_add(ms(100))),
                    dur: held,
                }];
            }
            p.clips.insert(id.clone(), c);
            placed.push(Item::Placed { clip: id, at });
            let next = len.saturating_add(held).saturating_add(frame(1));
            at = at.saturating_add(next).saturating_add(ms(r.range(0, 700)));
        }
        p.timeline.tracks.push(Track {
            id: track.into(),
            kind: TrackKind::Audio,
            items: placed,
        });
    }
    // An overlay heard with its footage's sound.
    let src_in = in_point(r, fps);
    let mut o = Clip::new(
        "o",
        "same",
        src_in,
        src_in.saturating_add(frame(r.range(5, 60))),
    );
    o.fade_in = frame(2);
    p.clips.insert("o".into(), o);
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "o".into(),
        at: frame(r.range(0, 40)),
    });
    p
}

/// The plan of `range` as the engine gives it to a render: the ducked bed's keys made from where
/// V1 is heard (here: made-up times), the same for every plan.
fn planned(p: &Project, range: Option<(i64, i64)>) -> RenderPlan {
    let mut plan = plan(p, range).unwrap_or_else(|d| panic!("{range:?}: {d:?}"));
    let heard = [(Time::from_millis(300), Time::from_millis(1400))];
    for l in &mut plan.audio_layers {
        let Some(duck) = p.clips[&l.clip].duck.as_deref() else {
            continue;
        };
        let bed = p.audio_layout().into_iter().find(|x| x.clip == l.clip);
        let (start, end) = bed.map(|x| (x.start, x.end)).expect("the bed is placed");
        let local = heard.map(|(a, b)| (a.saturating_sub(start), b.saturating_sub(start)));
        let len = end.saturating_sub(start);
        if let Some(keys) = duck_keys(l.gain_db, &l.volume_keys, &local, duck, len) {
            l.volume_keys = keys;
        }
    }
    plan
}

/// Random cut points: parts of one frame to most of the film.
fn cuts(r: &mut Rng, frames: i64) -> Vec<(i64, i64)> {
    let mut at: Vec<i64> = (0..r.range(1, 7)).map(|_| r.range(1, frames)).collect();
    if r.chance(30) {
        // Parts of a frame or two at the start.
        at.extend([1, 2]);
    }
    at.extend([0, frames]);
    at.sort_unstable();
    at.dedup();
    at.retain(|&k| (0..=frames).contains(&k));
    at.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Checks that the parts `parts` of `whole` lie on its samples; returns how many segments and
/// layers it looked at.
fn lie_on_the_whole(whole: &RenderPlan, parts: &[(i64, i64)], plans: &[RenderPlan]) -> usize {
    let fps = whole.fps;
    let sr = whole.sample_rate;
    let f = |k: i64| fps.frames_to_samples(k, sr);
    let what = |r: (i64, i64)| format!("{fps} fps, {sr} Hz, part {r:?} of {parts:?}");
    let mut sum = 0;
    let mut seen = 0;
    for (&(a, b), part) in parts.iter().zip(plans) {
        let at = what((a, b));
        assert_eq!(part.total_samples, f(b) - f(a), "{at}: samples");
        sum += part.total_samples;
        let first = a - part.pre_roll;
        assert_eq!(part.pre_roll_samples, f(a) - f(first), "{at}: pre-roll");
        // Segments follow each other, a dissolve's overlap counted once: each starts on the
        // whole's sample of its first frame, and its clip's samples are those the whole has there.
        let mut next = f(first);
        for s in &part.segments {
            next -= s.dissolve_in_samples;
            let start = s.timeline_start;
            assert_eq!(next, f(start), "{at}: segment at frame {start}");
            assert_eq!(s.samples, f(start + s.frames) - f(start), "{at}: {start}");
            assert_eq!(
                s.dissolve_in_samples,
                f(start + s.dissolve_in) - f(start),
                "{at}: dissolve at {start}"
            );
            next += s.samples;
            if let Some(clip) = &s.clip {
                let w = (whole.segments.iter())
                    .find(|w| w.clip.as_ref() == Some(clip))
                    .expect("the clip in the whole");
                assert_eq!(
                    w.skip_samples, 0,
                    "{at}: the whole has the clip from its start"
                );
                assert_eq!(
                    s.skip_samples,
                    f(start) - f(w.timeline_start),
                    "{at}: samples of {clip} before frame {start}"
                );
                assert_eq!(s.key_offset, Time::from_samples(s.skip_samples, sr), "{at}");
            }
            seen += 1;
        }
        assert_eq!(
            next,
            f(b + part.post_roll),
            "{at}: the segments end with the part"
        );
        // Layers: the same samples of the item at the same samples of the whole.
        for l in &part.audio_layers {
            let w = (whole.audio_layers.iter())
                .find(|w| w.clip == l.clip)
                .expect("the layer in the whole");
            let item = w.offset - w.head;
            assert_eq!(f(a) + l.offset - l.head, item, "{at}: layer {}", l.clip);
            let (lo, hi) = (f(a).max(item), f(b).min(item + w.item_samples));
            assert_eq!(
                (l.samples, l.item_samples),
                (hi - lo, w.item_samples),
                "{at}"
            );
            assert!(
                l.offset + l.samples <= part.total_samples,
                "{at}: {}",
                l.clip
            );
            assert_eq!(l.volume_keys, w.volume_keys, "{at}: keys of {}", l.clip);
            seen += 1;
        }
    }
    assert_eq!(
        sum,
        whole.total_samples,
        "{}: the parts add up",
        what((0, 0))
    );
    seen
}

/// Where a frame is a whole number of samples, the numbers of a part are those it had when
/// counted from its own start: its renders keep their arguments.
fn as_before(parts: &[(i64, i64)], plans: &[RenderPlan]) {
    for (&(a, b), part) in parts.iter().zip(plans) {
        let (fps, sr) = (part.fps, part.sample_rate);
        let f = |k: i64| fps.frames_to_samples(k, sr);
        assert_eq!(part.total_samples, f(b - a), "{fps} fps, part {a}..{b}");
        assert_eq!(part.pre_roll_samples, f(part.pre_roll));
        for s in &part.segments {
            assert_eq!(
                (s.samples, s.dissolve_in_samples),
                (f(s.frames), f(s.dissolve_in))
            );
            let skip = match s.seek {
                Seek::Frame => 0,
                _ => s.skip_samples,
            };
            let start = s.timeline_start - s.clip_frame;
            assert_eq!(
                skip,
                f(start + s.skip) - f(start),
                "{fps} fps, part {a}..{b}"
            );
            assert_eq!(s.key_offset, fps.frames_to_time(s.clip_frame));
        }
    }
}

#[test]
fn parts_lie_on_the_samples_of_the_whole_at_any_cut() {
    let mut r = Rng(0x5EED_0013_0002);
    let (mut films, mut sets, mut seen, mut frame_seeks) = (0, 0, 0, 0);
    for sample_rate in [48_000, 44_100] {
        for &fr in &RATES {
            let fps = rate(fr);
            let whole_samples = |n: i64| n * i64::from(sample_rate) * i64::from(fps.den);
            let exact = whole_samples(1) % i64::from(fps.num) == 0;
            for _ in 0..12 {
                let p = film(&mut r, fps, sample_rate);
                let whole = planned(&p, None);
                films += 1;
                for _ in 0..10 {
                    let parts = cuts(&mut r, whole.total_frames);
                    let plans: Vec<RenderPlan> =
                        parts.iter().map(|&c| planned(&p, Some(c))).collect();
                    seen += lie_on_the_whole(&whole, &parts, &plans);
                    frame_seeks += (plans.iter().flat_map(|p| &p.segments))
                        .filter(|s| s.seek == Seek::Frame && s.clip_frame > 0)
                        .count();
                    if exact {
                        as_before(&parts, &plans);
                    }
                    sets += 1;
                }
            }
        }
    }
    // Enough of every kind to mean something.
    assert_eq!((films, sets), (192, 1920));
    assert!(
        seen > 20_000 && frame_seeks > 1000,
        "{seen} items, {frame_seeks} sought"
    );
}

/// The measured cases of the plan: each part rounded its own samples, and the joined sound had
/// one more or two fewer than the whole.
#[test]
fn the_measured_parts_add_up() {
    for (fps, parts, whole) in [
        (rate((30000, 1001)), vec![(0, 1), (1, 2), (2, 60)], 96_096),
        (
            rate((60000, 1001)),
            vec![(0, 18), (18, 36), (36, 120)],
            96_096,
        ),
    ] {
        let mut p = Project::new("measured");
        p.settings.fps = fps;
        p.main_track_mut().items = vec![Item::Gap {
            duration: fps.frames_to_time(parts[2].1),
        }];
        let sum: i64 = (parts.iter())
            .map(|&c| plan(&p, Some(c)).expect("a part").total_samples)
            .sum();
        assert_eq!(
            (sum, plan(&p, None).expect("the whole").total_samples),
            (whole, whole)
        );
    }
    // 24 fps at 44.1 kHz: 1837.5 samples a frame.
    let mut p = Project::new("measured");
    p.settings.fps = Rate::fps(24);
    p.settings.sample_rate = 44_100;
    p.main_track_mut().items = vec![Item::Gap {
        duration: Time::from_secs(1),
    }];
    let sum: i64 = [(0, 1), (1, 2), (2, 3), (3, 24)]
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part").total_samples)
        .sum();
    assert_eq!(sum, 44_100);
}
