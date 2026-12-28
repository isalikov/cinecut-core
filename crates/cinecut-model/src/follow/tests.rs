use super::*;
use crate::effect::EffectUse;
use crate::fx::{FollowArg, FxValue};
use crate::pace::{Freeze, Pace};
use crate::project::{Asset, Clip, Item, MediaInfo, Project, Transform, VideoInfo};
use crate::time::{Rate, Speed};
use std::collections::BTreeMap;

/// Frames at `fps` from `first` for `n` frames, the source's own times (whole flicks).
fn frames_at(fps: Rate, first: i64, n: i64) -> Vec<Time> {
    (first..first + n).map(|i| fps.frames_to_time(i)).collect()
}

/// A place moving right by 1/1000 of the picture a frame, lost for frames 20..25 and outside for
/// 40..43.
fn moving(times: Vec<Time>, starts: bool, next: Option<Time>) -> Places {
    let seen = (0..times.len())
        .map(|i| match i {
            20..25 => Seen::Lost,
            40..43 => Seen::Outside,
            _ => Seen::place(0.25 + i as f64 / 1000.0, 0.5, 0.1, 0.2),
        })
        .collect();
    Places::new(PlacesData {
        times,
        seen,
        starts,
        next,
    })
    .unwrap()
}

fn follow(places: Places, from: Time, to: Time) -> Follow {
    Follow {
        asset: "a".into(),
        fingerprint: "f".into(),
        from,
        to,
        boxes: vec![FollowBox {
            at: from,
            rect: [0.25, 0.5, 0.1, 0.2],
        }],
        size: 640,
        version: 1,
        check: Vec::new(),
        disagree: Vec::new(),
        places,
    }
}

/// D58's rule by brute force: the last source frame whose time from the in point, at the speed,
/// lies before the middle of film frame `k`, the first when none does (the engine's time-base
/// tests check the renderer against the same rule).
fn shown(times: &[Time], in_point: Time, speed: Speed, fps: Rate, k: i64) -> usize {
    let at = (2 * k + 1) as i128 * speed.num as i128 * fps.den as i128 * FLICKS as i128;
    (times.iter())
        .rposition(|t| 2 * (t.0 - in_point.0) as i128 * speed.den as i128 * (fps.num as i128) < at)
        .unwrap_or(0)
}

#[test]
fn places_pack_small_and_come_back_whole() {
    let fps = Rate::new(30000, 1001).unwrap();
    for (starts, next) in [(true, None), (false, Some(fps.frames_to_time(130)))] {
        let p = moving(frames_at(fps, 30, 100), starts, next);
        let bytes = p.pack();
        // Times in two numbers and a run; a place of 4 small differences a frame.
        assert!(bytes.len() < 30 + 4 * 100, "{} bytes", bytes.len());
        assert_eq!(Places::unpack(&bytes).unwrap(), p);
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Places>(&text).unwrap(), p);
    }
    // A variable rate, from a frame before 0.
    let times = vec![
        Time(-5),
        Time(7),
        Time(20),
        Time(1_000_000),
        Time(1_000_013),
    ];
    let seen = vec![
        Seen::Outside,
        Seen::place(-0.2, 1.3, 0.01, 0.9),
        Seen::place(0.0, 0.0, 0.00001, 2.0),
        Seen::Lost,
        Seen::place(0.5, 0.5, 1.0, 1.0),
    ];
    let p = Places::new(PlacesData {
        times,
        seen,
        starts: false,
        next: Some(Time(1_000_100)),
    })
    .unwrap();
    assert_eq!(Places::unpack(&p.pack()).unwrap(), p);
    // A size is never 0: the smallest is one step.
    assert_eq!(p.seen()[2].rect().unwrap()[2], 1.0 / QUANTUM);
    let empty = Places::new(PlacesData::default()).unwrap();
    assert_eq!(Places::unpack(&empty.pack()).unwrap(), empty);
}

#[test]
fn damaged_places_are_refused() {
    let fps = Rate::fps(25);
    let p = moving(frames_at(fps, 0, 60), true, Some(fps.frames_to_time(60)));
    let bytes = p.pack();
    // Cut anywhere, or one byte more.
    for n in 0..bytes.len() {
        assert!(Places::unpack(&bytes[..n]).is_err(), "cut at {n}");
    }
    let mut more = bytes.clone();
    more.push(0);
    assert!(Places::unpack(&more).is_err());
    // Another layout or flags.
    for (i, v) in [(0, 2u8), (1, 4u8)] {
        let mut b = bytes.clone();
        b[i] = v;
        assert!(Places::unpack(&b).is_err());
    }
    // Every byte changed in turn: refused, or places that hold together.
    for i in 0..bytes.len() {
        for v in [0u8, 0x7F, 0x80, 0xFF] {
            let mut b = bytes.clone();
            b[i] = v;
            if let Ok(q) = Places::unpack(&b) {
                assert_eq!(q.times().len(), q.seen().len());
                assert!(q.times().windows(2).all(|w| w[0] < w[1]));
            }
        }
    }
    // Times that do not increase, a next frame before the last.
    let bad = PlacesData {
        times: vec![Time(5), Time(5)],
        seen: vec![Seen::Lost; 2],
        ..PlacesData::default()
    };
    assert!(Places::new(bad).is_err());
    let bad = PlacesData {
        times: vec![Time(5)],
        seen: vec![Seen::Lost],
        starts: false,
        next: Some(Time(5)),
    };
    assert!(Places::new(bad).is_err());
    assert!(serde_json::from_str::<Places>("\"AQ\"").is_err());
}

#[test]
fn base64_is_the_standard_one() {
    for (raw, text) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64(raw.as_bytes()), text);
        assert_eq!(unbase64(text).unwrap(), raw.as_bytes());
    }
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(unbase64(&base64(&all)).unwrap(), all);
    // Not canonical, not base64, padding inside.
    for bad in ["Zh==", "Zg=", "Z===", "Zg==Zg==", "Zm9v!", "Zm 9", "-_8="] {
        assert_eq!(unbase64(bad), None, "{bad}");
    }
}

#[test]
fn a_clip_frame_reads_the_source_frame_it_shows() {
    let film = Rate::fps(30);
    for (source, speed, src_in) in [
        (Rate::fps(30), Speed::ONE, Time(0)),
        (Rate::fps(30), Speed::ONE, Time(FLICKS / 7)),
        (Rate::fps(25), Speed::ONE, Time(FLICKS / 3)),
        (Rate::new(30000, 1001).unwrap(), Speed::ONE, Time(FLICKS)),
        (Rate::fps(60), Speed::new(2, 1).unwrap(), Time(FLICKS / 2)),
        (Rate::fps(30), Speed::new(1, 2).unwrap(), Time(FLICKS / 10)),
        (Rate::fps(24), Speed::new(3, 2).unwrap(), Time(5 * FLICKS)),
    ] {
        let times = frames_at(source, 0, 400);
        let src_out = src_in.saturating_add(Time(3 * FLICKS));
        let pace = Pace::new(speed, &[], &[], (src_in, src_out), film);
        for k in 0..pace.frames() {
            let want = shown(&times, src_in, speed, film, k);
            let got = pace.shown(&times, k).unwrap_or(0);
            assert_eq!(got, want, "{source:?} {speed:?} frame {k}");
        }
    }
    // A freeze shows its frame through the hold.
    let freezes = [Freeze {
        at: Some(Time(FLICKS / 2)),
        dur: Time(FLICKS / 3),
    }];
    let times = frames_at(film, 0, 200);
    let pace = Pace::new(Speed::ONE, &[], &freezes, (Time(0), Time(2 * FLICKS)), film);
    let shown: Vec<usize> = (0..pace.frames())
        .map(|k| pace.shown(&times, k).unwrap())
        .collect();
    assert_eq!(
        &shown[14..27],
        &[14, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 16]
    );
}

#[test]
fn places_follow_the_frames_shown_and_hold_where_none_is_seen() {
    let fps = Rate::fps(30);
    let (from, to) = (fps.frames_to_time(30), fps.frames_to_time(130));
    let f = follow(moving(frames_at(fps, 30, 100), false, Some(to)), from, to);
    let g = Geometry::new((1920, 1080), (1920, 1080), [0.0; 4], false);
    // As kept: in steps of 1/16384.
    let at = |i: usize| ((0.25 + i as f64 / 1000.0) * QUANTUM).round() / QUANTUM;
    // A clip from one second (frame 30 of the source) on: clip frame k is follow frame k.
    let pace = Pace::new(Speed::ONE, &[], &[], (from, to), fps);
    let p = f.on_clip(&pace, 100, &g, None);
    assert_eq!(p.len(), 100);
    assert!(p[0].seen() && (p[0].x - at(0)).abs() < 1e-9 && (p[0].h - 0.2).abs() < 1.0 / QUANTUM);
    assert!(p[19].seen() && (p[19].x - at(19)).abs() < 1e-9);
    // Lost: the place before holds.
    for k in 20..25 {
        assert_eq!((p[k].state, p[k].x), (FrameState::Lost, p[19].x));
    }
    assert_eq!(p[40].state, FrameState::Outside);
    assert!(p[43].seen() && p[99].seen());
    // Half a second earlier: the first 15 frames lie before the range, holding its first place.
    let pace = Pace::new(Speed::ONE, &[], &[], (Time(FLICKS / 2), to), fps);
    let p = f.on_clip(&pace, 115, &g, None);
    assert!(
        p[..15]
            .iter()
            .all(|q| q.state == FrameState::Beyond && q.x == at(0))
    );
    assert!(p[15].seen() && p[15].x == at(0));
    // Past the range: beyond it, holding the last place.
    let pace = Pace::new(
        Speed::ONE,
        &[],
        &[],
        (from, to.saturating_add(Time(FLICKS))),
        fps,
    );
    let p = f.on_clip(&pace, 130, &g, None);
    assert!(p[99].seen() && p[100..].iter().all(|q| q.state == FrameState::Beyond));
    assert_eq!(p[129].x, p[99].x);
    // From the source's start, frames before every frame read show its first.
    let f0 = follow(
        moving(frames_at(fps, 0, 50), true, None),
        Time(0),
        Time(FLICKS),
    );
    let pace = Pace::new(
        Speed::ONE,
        &[],
        &[],
        (Time(-FLICKS / 10), Time(FLICKS)),
        fps,
    );
    let p = f0.on_clip(&pace, 33, &g, None);
    assert!(p[0].seen() && p[0].x == at(0) && p[3].x == at(0));
    // No `next`: the source ends with the range, so its last frame stays shown.
    let p = f0.on_clip(
        &Pace::new(Speed::ONE, &[], &[], (Time(0), Time(2 * FLICKS)), fps),
        60,
        &g,
        None,
    );
    assert!(p[49].seen() && p[59].seen() && p[59].x == p[49].x);
}

#[test]
fn smoothing_keeps_steady_motion_and_reads_only_places_seen() {
    let fps = Rate::fps(30);
    let to = fps.frames_to_time(100);
    let f = follow(moving(frames_at(fps, 0, 100), true, None), Time(0), to);
    let g = Geometry::new((1920, 1080), (1920, 1080), [0.0; 4], false);
    let pace = Pace::new(Speed::ONE, &[], &[], (Time(0), to), fps);
    let raw = f.on_clip(&pace, 100, &g, None);
    let smooth = f.on_clip(&pace, 100, &g, Some(Time(FLICKS / 5)));
    // Away from the frames without a place, a straight motion stays where it is.
    for k in [5, 10, 60, 90] {
        assert!((smooth[k].x - raw[k].x).abs() < 1e-4, "{k}");
    }
    // Next to the lost frames, only the frames seen count: no pull towards the held place.
    assert!(smooth[18].x <= raw[18].x + 1e-9 && smooth[18].x > raw[15].x);
    assert_eq!(smooth[22].state, FrameState::Lost);
    // A whole window without a place holds.
    let mut seen = vec![Seen::place(0.5, 0.5, 0.1, 0.1); 100];
    seen[30..90].fill(Seen::Lost);
    let times = frames_at(fps, 0, 100);
    let mut f = f.clone();
    f.places = Places::new(PlacesData {
        times,
        seen,
        starts: true,
        next: None,
    })
    .unwrap();
    let p = f.on_clip(&pace, 100, &g, Some(Time(FLICKS)));
    assert!((p[60].x - 0.5).abs() < 1e-12);
}

#[test]
fn places_land_where_the_painter_puts_the_picture() {
    // 4:3 in a 16:9 frame: pillarboxed, 1440 wide from 240.
    let g = Geometry::new((1920, 1080), (1440, 1080), [0.0; 4], false);
    let [x, y, w, h] = g.place([0.0, 0.0, 1.0, 1.0]);
    assert_eq!(
        [x * 1920.0, y * 1080.0, w * 1920.0, h * 1080.0],
        [240.0, 0.0, 1440.0, 1080.0]
    );
    // A turned phone's picture (upright, 1080x1920) in a landscape film.
    let g = Geometry::new((1920, 1080), (1080, 1920), [0.0; 4], false);
    let [x, _, w, h] = g.place([0.5, 0.5, 1.0, 1.0]);
    assert!((x - 0.5).abs() < 1e-12 && (w * 1920.0 - 608.0).abs() < 1e-9 && h == 1.0);
    // An overlay's crop: the crop's corner is the picture's corner; the place keeps its size in
    // source pixels, scaled as the picture is.
    let crop = [0.25, 0.1, 0.25, 0.1];
    let g = Geometry::new((1920, 1080), (1920, 1080), crop, true);
    let r = (Transform {
        crop,
        ..Transform::default()
    })
    .rect((1920, 1080), (1920, 1080))
    .unwrap();
    let [x, y, ..] = g.place([0.25, 0.1, 0.0, 0.0]);
    assert_eq!((x * 1920.0, y * 1080.0), (r.x as f64, r.y as f64));
    let [_, _, w, _] = g.place([0.5, 0.5, 0.5, 0.5]);
    assert!((w * 1920.0 - f64::from(r.w)).abs() < 1e-9);
}

#[test]
fn ranges_and_frames_to_check() {
    let fps = Rate::fps(10);
    let (from, to) = (Time(FLICKS / 4), fps.frames_to_time(60));
    let f = follow(moving(frames_at(fps, 2, 58), false, None), from, to);
    let r = f.ranges();
    let t = |i: i64| fps.frames_to_time(i + 2);
    assert_eq!(r.followed, vec![(from, t(20)), (t(25), t(40)), (t(43), to)]);
    assert_eq!(
        (r.lost, r.outside),
        (vec![(t(20), t(25))], vec![(t(40), t(43))])
    );
    // Under 0.6 for 0.2 s or more; a frame without a place ends a stretch.
    let times = frames_at(fps, 0, 10);
    let low = Some(0.5f32);
    let sure = [low, Some(0.9), low, low, low, low, None, low, low, low];
    assert_eq!(
        check_spans(&times, &sure, Time(FLICKS)),
        vec![(times[2], times[6]), (times[7], Time(FLICKS))]
    );
    // A time printed to the millisecond names its frame again.
    let ntsc = frames_at(Rate::new(30000, 1001).unwrap(), 0, 100);
    for (i, t) in ntsc.iter().enumerate() {
        let printed = Time::parse_secs(&format!("{:.3}", t.as_secs_f64())).unwrap();
        assert_eq!(named(&ntsc, printed), Some(i));
    }
    assert_eq!(named(&ntsc, Time(-FLICKS)), None);
}

/// A project with footage `a` (1920x1080 at 30 fps, a minute) and a follow `face` of it from
/// 0 to 20 s.
fn project() -> Project {
    let fps = Rate::fps(30);
    let mut p = Project::new("follow");
    p.settings.fps = fps;
    let video = VideoInfo {
        codec: "h264".into(),
        width: 1920,
        height: 1080,
        display_width: 1920,
        display_height: 1080,
        rotation: 0,
        rate: fps,
        vfr: false,
        duration: Some(Time::from_secs(60)),
        frames: None,
        pix_fmt: None,
        color_space: None,
        color_transfer: None,
        color_primaries: None,
        color_range: None,
    };
    p.assets.insert(
        "a".into(),
        Asset {
            id: "a".into(),
            path: "/m/a.mp4".into(),
            fingerprint: "f".into(),
            drawing: None,
            picture: None,
            media: MediaInfo {
                container: "mp4".into(),
                duration: Time::from_secs(60),
                start: Time::ZERO,
                size_bytes: 1,
                bit_rate: None,
                video: Some(video),
                audio: None,
                audio_streams: 0,
            },
        },
    );
    let n = 600;
    let seen = (0..n)
        .map(|i| Seen::place(0.2 + i as f64 / 2000.0, 0.5, 0.1, 0.1))
        .collect();
    let places = Places::new(PlacesData {
        times: frames_at(fps, 0, n),
        seen,
        starts: true,
        next: Some(fps.frames_to_time(n)),
    })
    .unwrap();
    p.follows.insert(
        "face".into(),
        follow(places, Time::ZERO, Time::from_secs(20)),
    );
    p.effects.insert(
        "hide".into(),
        crate::effect::EffectDef::new("effect hide(obj) { picture }"),
    );
    p
}

fn with_follow(name: &str, smooth: Option<Time>) -> EffectUse {
    let mut args = BTreeMap::new();
    args.insert(
        "obj".to_string(),
        FxValue::Follow(FollowArg::new(name, smooth)),
    );
    EffectUse {
        effect: "hide".into(),
        args,
        part: None,
    }
}

fn places_of(paint: &crate::plan::Paint) -> std::sync::Arc<FramePlaces> {
    paint.fx[0].args["obj"]
        .follow()
        .unwrap()
        .places
        .clone()
        .unwrap()
}

#[test]
fn a_plan_gives_effects_the_places_of_their_frames() {
    let mut p = project();
    let mut c = Clip::new("c", "a", Time::from_secs(2), Time::from_secs(12));
    c.fx.push(with_follow("face", None));
    p.clips.insert("c".into(), c.clone());
    p.main_track_mut().items = vec![Item::Clip { clip: "c".into() }];
    let paint = crate::plan::paint_of(&p, &c).unwrap();
    let whole = places_of(&paint);
    assert_eq!((whole.first, whole.places.len()), (0, 300));
    assert!((whole.at(0).x - (0.2 + 60.0 / 2000.0)).abs() < 1e-4);
    // The places are in the paint's key, not in the project.
    let key = paint.key();
    p.follows.get_mut("face").unwrap().places = Places::new(PlacesData {
        times: frames_at(Rate::fps(30), 0, 600),
        seen: vec![Seen::place(0.5, 0.5, 0.1, 0.1); 600],
        starts: true,
        next: None,
    })
    .unwrap();
    let other = crate::plan::paint_of(&p, &c).unwrap();
    assert_ne!(other.key(), key);
    let text = p.to_json();
    assert!(!text.contains("\"places\":{") && text.contains("\"follows\""));
    assert_eq!(p.format_version(), 5);
    let back = Project::from_json(&text).unwrap();
    assert_eq!(back.follows, p.follows);
    // Split: each part reads what the whole read at those frames, on the whole's clock.
    let p = {
        let mut p = project();
        p.clips.insert("c".into(), c.clone());
        p
    };
    let (a, b) = c.split(100, p.settings.fps, ("c", "d")).unwrap();
    for (part, first) in [(a, 0i64), (b, 100)] {
        let paint = crate::plan::paint_of(&p, &part).unwrap();
        let got = places_of(&paint);
        assert_eq!(got.first, first);
        for i in 0..got.places.len() as i64 {
            assert_eq!(
                got.at(first + i),
                whole.at(first + i),
                "frame {}",
                first + i
            );
        }
    }
    // Another file at the asset's path, or another source: nothing is given.
    let mut q = project();
    q.clips.insert("c".into(), c.clone());
    q.assets.get_mut("a").unwrap().fingerprint = "g".into();
    let paint = crate::plan::paint_of(&q, &c).unwrap();
    assert!(paint.fx[0].args["obj"].follow().unwrap().places.is_none());
}

#[test]
fn a_follow_is_written_as_a_name() {
    let v = FxValue::Follow(FollowArg::new("face", Some(Time(FLICKS / 2))));
    let text = serde_json::to_string(&v).unwrap();
    assert_eq!(
        text,
        format!(
            r#"{{"type":"follow","value":{{"name":"face","smooth":{}}}}}"#,
            FLICKS / 2
        )
    );
    assert_eq!(serde_json::from_str::<FxValue>(&text).unwrap(), v);
    let plain = FxValue::Follow(FollowArg::new("face", None));
    assert_eq!(
        serde_json::to_string(&plain).unwrap(),
        r#"{"type":"follow","value":{"name":"face"}}"#
    );
    assert_eq!(crate::effect::bad_value(&plain), None);
    let long = FxValue::Follow(FollowArg::new("face", Some(Time(11 * FLICKS))));
    assert!(crate::effect::bad_value(&long).is_some());
}

/// The smoothing by brute force: for frame `j`, every place seen less than `half` from it,
/// weighing 1 less its distance over `half`.
fn direct(times: &[Time], seen: &[Seen], half: i64, j: usize) -> Option<[f64; 4]> {
    let (mut sum, mut weight) = ([0.0f64; 4], 0.0f64);
    for (u, s) in times.iter().zip(seen) {
        let d = (u.0 - times[j].0).abs();
        if let (Some(r), true) = (s.rect(), d < half) {
            let w = 1.0 - d as f64 / half as f64;
            for k in 0..4 {
                sum[k] += r[k] * w;
            }
            weight += w;
        }
    }
    (weight > 0.0).then(|| sum.map(|v| v / weight))
}

#[test]
fn smoothing_is_the_mean_of_its_window() {
    // Steps of a variable rate, places that wander, and runs without a place.
    let mut times = vec![Time(0)];
    for i in 1..400i64 {
        let step = [11_760_000, 23_520_000, 5_880_000, 1][(i * 7 % 11 % 4) as usize];
        times.push(Time(times[times.len() - 1].0 + step));
    }
    let seen: Vec<Seen> = (0..400)
        .map(|i| match i {
            0..3 | 100..130 | 250..251 => Seen::Lost,
            300..320 => Seen::Outside,
            _ => {
                let a = i as f64 / 37.0;
                Seen::place(0.5 + 0.3 * a.sin(), 0.4 * a.cos(), 0.1 + a / 900.0, 0.2)
            }
        })
        .collect();
    for half in [
        1,
        5_880_000,
        30_000_000,
        FLICKS / 2,
        10 * FLICKS,
        i64::MAX / 2,
    ] {
        let got = triangle(&times, &seen, half);
        for (j, g) in got.iter().enumerate() {
            let want = direct(&times, &seen, half, j);
            match (g, want) {
                (Some(g), Some(w)) => {
                    for k in 0..4 {
                        assert!((g[k] - w[k]).abs() < 1e-12, "{half} {j} {k}");
                    }
                }
                (g, w) => assert_eq!(g.is_some(), w.is_some(), "{half} {j}"),
            }
        }
    }
    // The same place everywhere is that place, exactly.
    let same = vec![Seen::place(0.3, 0.7, 0.1, 0.2); 400];
    let q = same[0].rect().unwrap();
    assert!(
        triangle(&times, &same, FLICKS)
            .iter()
            .all(|m| *m == Some(q))
    );
}

/// `project()` with clip `c` (2-12 s of `a`) on V1 hiding `face`, smoothed by `smooth`, as its
/// file says it, `face`'s places packed as `bytes`.
fn file_with_places(bytes: &[u8], smooth: Option<Time>) -> String {
    let mut p = project();
    let mut c = Clip::new("c", "a", Time::from_secs(2), Time::from_secs(12));
    c.fx.push(with_follow("face", smooth));
    p.clips.insert("c".into(), c);
    p.main_track_mut().items = vec![Item::Clip { clip: "c".into() }];
    let kept = base64(&p.follows["face"].places.pack());
    let text = p.to_json();
    assert!(text.contains(&kept));
    text.replace(&kept, &base64(bytes))
}

/// A project file opened as the engine opens one, then linted and planned: refused, or what it
/// holds goes through without a panic.
fn open(text: &str) -> Result<Project, String> {
    let p = Project::from_json(text)?;
    let _ = crate::validate::validate(&p);
    for c in p.clips.values() {
        let _ = crate::plan::paint_of(&p, c);
    }
    let _ = crate::plan::plan(&p, None);
    Ok(p)
}

/// Packed places: `n` frames (at least 2) a flick apart from `first`, each with one place, and
/// the step from the last to the next frame.
fn packed(first: i64, n: u64, next: Option<u64>) -> Vec<u8> {
    let mut b = vec![1, if next.is_some() { 2 } else { 0 }];
    varint(n, &mut b);
    varint(zigzag(first), &mut b);
    // A unit of a flick; one run of steps of one.
    b.extend([1, 1, 1]);
    varint(n - 1, &mut b);
    if let Some(s) = next {
        varint(s, &mut b);
    }
    // One run of places: the first whole, the rest the same.
    b.extend([1, 0]);
    varint(n, &mut b);
    for v in [8192, 8192, 1638, 1638] {
        varint(zigzag(v), &mut b);
    }
    b.resize(b.len() + 4 * (n as usize - 1), 0);
    b
}

/// One frame at 0 whose place's x is the zigzag `x`.
fn one_place(x: u64) -> Vec<u8> {
    let mut b = vec![1, 0, 1, 0, 1, 0, 1, 0, 1];
    for v in [x, 0, 2, 2] {
        varint(v, &mut b);
    }
    b
}

#[test]
fn a_place_of_the_least_number_is_refused() {
    // The difference i64::MIN, which has no absolute value.
    assert_eq!(zigzag(i64::MIN), u64::MAX);
    let err = open(&file_with_places(&one_place(u64::MAX), None)).unwrap_err();
    assert!(err.contains("a place out of range"), "{err}");
    // The ends of the range, and beyond them.
    for (x, fine) in [
        (MAX_STEP, true),
        (-MAX_STEP, true),
        (MAX_STEP + 1, false),
        (-MAX_STEP - 1, false),
    ] {
        let opened = open(&file_with_places(&one_place(zigzag(x)), None));
        assert_eq!(opened.is_ok(), fine, "{x}");
    }
}

#[test]
fn times_beyond_any_source_are_refused() {
    let smooth = Some(MAX_SMOOTH);
    let end = MAX_TIME.0;
    // Past the bound before 0 (the least time a file can give, then one flick) and after it, a
    // next frame past it.
    for (first, next) in [
        (i64::MIN, None),
        (-end - 1, None),
        (end - 1, None),
        (end - 2, Some(1)),
    ] {
        let err = open(&file_with_places(&packed(first, 3, next), smooth)).unwrap_err();
        assert!(
            err.contains("more than 1000 hours from 0"),
            "{first}: {err}"
        );
    }
    // At the bound either side, with the longest window or one no edit gives (lint refuses it).
    for (first, next) in [(-end, None), (end - 2, None), (end - 3, Some(1))] {
        for smooth in [MAX_SMOOTH, Time(i64::MAX)] {
            let p = open(&file_with_places(&packed(first, 3, next), Some(smooth))).unwrap();
            let errors = crate::validate::validate(&p)
                .into_iter()
                .filter(|d| d.severity == crate::validate::Severity::Error)
                .count();
            assert_eq!(errors, usize::from(smooth > MAX_SMOOTH));
            let d = p.follows["face"].places.data();
            let ends = (d.times[0], d.next.unwrap_or(d.times[2]));
            assert!(ends.0 == Time(-end) || ends.1 == MAX_TIME, "{ends:?}");
        }
    }
    // A definition that following never gives: a range, boxes, stretches to check.
    let good = file_with_places(&packed(0, 3, Some(1)), smooth);
    let v: serde_json::Value = serde_json::from_str(&good).unwrap();
    let rect = [0.5, 0.5, 0.1, 0.1];
    let (from, to) = (FLICKS, 2 * FLICKS);
    for (key, value, why) in [
        ("from", serde_json::json!(-1), "a range"),
        ("to", serde_json::json!(0), "a range"),
        ("to", serde_json::json!(601 * FLICKS), "a range"),
        ("to", serde_json::json!(end + 1), "a range"),
        ("boxes", serde_json::json!([]), "0 boxes"),
        (
            "boxes",
            serde_json::json!([{ "at": 20 * FLICKS, "box": rect }]),
            "boxes outside",
        ),
        (
            "boxes",
            serde_json::json!([{ "at": to, "box": rect }, { "at": from, "box": rect }]),
            "out of order",
        ),
        ("check", serde_json::json!([[to, from]]), "stretches"),
        ("check", serde_json::json!([[-end - 1, from]]), "stretches"),
        (
            "check",
            serde_json::json!([[from, 21 * FLICKS]]),
            "stretches",
        ),
        (
            "check",
            serde_json::json!([[from, to], [from + 1, to]]),
            "stretches",
        ),
        (
            "disagree",
            serde_json::json!([[to, from]]),
            "boxes disagree",
        ),
        (
            "disagree",
            serde_json::json!([[from, 21 * FLICKS]]),
            "boxes disagree",
        ),
    ] {
        let mut w = v.clone();
        w["follows"]["face"][key] = value;
        let err = open(&w.to_string()).unwrap_err();
        assert!(err.contains(why), "{key}: {err}");
    }
    assert!(open(&good).is_ok());
    // A stretch to check from a first frame before 0, which following can give.
    let mut w = v.clone();
    w["follows"]["face"]["check"] = serde_json::json!([[-1, from]]);
    assert!(open(&w.to_string()).is_ok());
}

#[test]
fn smoothing_takes_time_in_proportion_to_the_frames() {
    // As many frames as a follow holds, a flick apart, each in every other's window: weighed
    // frame by frame against each other, 2^40 sums.
    let n = MAX_FRAMES as u64;
    let text = file_with_places(&packed(0, n, Some(1)), Some(MAX_SMOOTH));
    let p = Project::from_json(&text).unwrap();
    assert_eq!(p.follows["face"].places.len(), MAX_FRAMES);
    // A plan lints first: both read the places smoothed.
    let plan = crate::plan::plan(&p, None).unwrap();
    let paint = plan.segments[0].paint.as_ref().unwrap();
    let want = Seen::Place([8192, 8192, 1638, 1638]).rect().unwrap();
    assert!(
        places_of(paint)
            .places
            .iter()
            .all(|q| [q.x, q.y, q.w, q.h] == want)
    );
}
