//! The project file against its schema, `docs/schema/project.schema.json`.
//!
//! `every_field` builds a project that sets every field of every type a file holds, with struct
//! literals written out in full and every variant of every enum: a field or a variant added to
//! the model does not compile here until it is set, and the schema refuses the file until it
//! describes it. The projects of the tests and of the documents pass; broken ones fail, each
//! with the place the checker names.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod schema_check;

use cinecut_model::duck::Duck;
use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectPart, EffectUse};
use cinecut_model::follow::{Follow, FollowBox, Places, PlacesData, Seen};
use cinecut_model::fx::{FollowArg, FxValue, ImageFile, LutFile};
use cinecut_model::look::{Grade, Look, Lut};
use cinecut_model::pace::{Freeze, SpeedKey};
use cinecut_model::project::{
    Anchor, Annotation, Asset, AudioInfo, Clip, Counters, Curve, Ease, Item, Key, Keys, LintPolicy,
    Marker, MediaInfo, Picture, PosKey, Project, Scalar, Settings, Timeline, Title, TitlePos,
    Track, TrackKind, Transform, TransitionKind, VideoInfo,
};
use cinecut_model::subtitle::{Cue, SubtitleSource, Subtitles};
use cinecut_model::text::{FontFile, Preset, Shadow, TextLook, TextStyle, Weight};
use cinecut_model::time::{Rate, Speed, Time};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn s(t: i64) -> Time {
    Time::from_secs(t)
}

fn ms(t: i64) -> Time {
    Time::from_millis(t)
}

/// Every variant of an enum, each with a `match` without a wildcard: a new variant does not
/// compile until it is listed, and the count checks the list has each.
fn every<T>(list: Vec<T>, index: fn(&T) -> usize, n: usize) -> Vec<T> {
    let mut seen = vec![false; n];
    for x in &list {
        seen[index(x)] = true;
    }
    assert!(
        seen.iter().all(|s| *s),
        "a variant is missing from the list"
    );
    list
}

fn eases() -> Vec<Ease> {
    let i = |e: &Ease| match e {
        Ease::Linear => 0,
        Ease::Ease => 1,
        Ease::EaseIn => 2,
        Ease::EaseOut => 3,
        Ease::Hold => 4,
    };
    every(
        vec![
            Ease::Linear,
            Ease::Ease,
            Ease::EaseIn,
            Ease::EaseOut,
            Ease::Hold,
        ],
        i,
        5,
    )
}

fn transition_kinds() -> Vec<TransitionKind> {
    use TransitionKind as K;
    let i = |k: &K| match k {
        K::Dissolve => 0,
        K::DipBlack => 1,
        K::DipWhite => 2,
        K::WipeLeft => 3,
        K::WipeRight => 4,
        K::WipeUp => 5,
        K::WipeDown => 6,
        K::SlideLeft => 7,
        K::SlideRight => 8,
        K::SlideUp => 9,
        K::SlideDown => 10,
    };
    let all = vec![
        K::Dissolve,
        K::DipBlack,
        K::DipWhite,
        K::WipeLeft,
        K::WipeRight,
        K::WipeUp,
        K::WipeDown,
        K::SlideLeft,
        K::SlideRight,
        K::SlideUp,
        K::SlideDown,
    ];
    every(all, i, 11)
}

fn title_positions() -> Vec<TitlePos> {
    let i = |p: &TitlePos| match p {
        TitlePos::Center => 0,
        TitlePos::Top => 1,
        TitlePos::Bottom => 2,
        TitlePos::At { .. } => 3,
    };
    every(
        vec![
            TitlePos::Center,
            TitlePos::Top,
            TitlePos::Bottom,
            TitlePos::At { x: 0.5, y: 0.8 },
        ],
        i,
        4,
    )
}

fn presets() -> Vec<Preset> {
    let i = |p: &Preset| match p {
        Preset::Classic => 0,
        Preset::Clean => 1,
        Preset::Boxed => 2,
    };
    every(vec![Preset::Classic, Preset::Clean, Preset::Boxed], i, 3)
}

fn weights() -> Vec<Weight> {
    let i = |w: &Weight| match w {
        Weight::Regular => 0,
        Weight::Medium => 1,
        Weight::Semibold => 2,
        Weight::Bold => 3,
    };
    every(
        vec![
            Weight::Regular,
            Weight::Medium,
            Weight::Semibold,
            Weight::Bold,
        ],
        i,
        4,
    )
}

fn track_kinds() -> Vec<TrackKind> {
    let i = |k: &TrackKind| match k {
        TrackKind::Video => 0,
        TrackKind::Audio => 1,
        TrackKind::Text => 2,
    };
    every(
        vec![TrackKind::Video, TrackKind::Audio, TrackKind::Text],
        i,
        3,
    )
}

fn scalars() -> Vec<Scalar> {
    let i = |v: &Scalar| match v {
        Scalar::Time(_) => 0,
        Scalar::Number(_) => 1,
        Scalar::Text(_) => 2,
    };
    every(
        vec![
            Scalar::Time(s(8)),
            Scalar::Number(0.5),
            Scalar::Text("hello".into()),
        ],
        i,
        3,
    )
}

fn subtitle_sources() -> Vec<SubtitleSource> {
    let i = |v: &SubtitleSource| match v {
        SubtitleSource::File { .. } => 0,
        SubtitleSource::Transcripts { .. } => 1,
    };
    every(
        vec![
            SubtitleSource::File {
                path: "/abs/subs.srt".into(),
                offset: ms(500),
            },
            SubtitleSource::Transcripts {
                assets: vec!["talk".into()],
            },
        ],
        i,
        2,
    )
}

fn font() -> FontFile {
    FontFile {
        path: "/abs/Brand.ttf".into(),
        fingerprint: "f-1".into(),
        face: 2,
        name: "Brand Medium".into(),
    }
}

fn image() -> ImageFile {
    ImageFile {
        path: "/abs/logo.png".into(),
        fingerprint: "i-1".into(),
        width: 200,
        height: 100,
        prepared: true,
    }
}

fn fx_values() -> Vec<FxValue> {
    let i = |v: &FxValue| match v {
        FxValue::Time(_) => 0,
        FxValue::Number(_) => 1,
        FxValue::Text(_) => 2,
        FxValue::Bool(_) => 3,
        FxValue::List(_) => 4,
        FxValue::Image(_) => 5,
        FxValue::Font(_) => 6,
        FxValue::Clip(_) => 7,
        FxValue::Follow(_) => 8,
    };
    every(
        vec![
            FxValue::Time(s(1)),
            FxValue::Number(0.3),
            FxValue::Text("REC".into()),
            FxValue::Bool(true),
            FxValue::List(vec![FxValue::Number(1.0), FxValue::Text("a".into())]),
            FxValue::Image(image()),
            FxValue::Font(font()),
            FxValue::Clip("cam".into()),
            FxValue::Follow(FollowArg {
                name: "face".into(),
                smooth: Some(ms(500)),
                places: None,
            }),
        ],
        i,
        9,
    )
}

/// Arguments that hold every kind of value.
fn args() -> BTreeMap<String, FxValue> {
    (fx_values().into_iter().enumerate())
        .map(|(k, v)| (format!("a{k}"), v))
        .collect()
}

fn drawing_sources() -> Vec<DrawingSource> {
    let i = |d: &DrawingSource| match d {
        DrawingSource::Svg { .. } => 0,
        DrawingSource::Effect { .. } => 1,
    };
    every(
        vec![
            DrawingSource::Svg {
                text: "<svg viewBox=\"0 0 10 10\"/>".into(),
                file: Some("/abs/card.svg".into()),
                images: BTreeMap::from([("logo".to_string(), image())]),
                fonts: BTreeMap::from([("brand".to_string(), font())]),
            },
            DrawingSource::Effect {
                name: "count".into(),
            },
        ],
        i,
        2,
    )
}

fn items() -> Vec<Item> {
    let i = |x: &Item| match x {
        Item::Clip { .. } => 0,
        Item::Gap { .. } => 1,
        Item::Placed { .. } => 2,
        Item::Transition { .. } => 3,
        Item::Title { .. } => 4,
        Item::Sequence { .. } => 5,
    };
    let mut list = vec![
        Item::Clip { clip: "cam".into() },
        Item::Gap { duration: s(1) },
        Item::Placed {
            clip: "logo".into(),
            at: s(2),
        },
        Item::Title {
            title: "t1".into(),
            at: s(1),
        },
        Item::Sequence {
            sequence: "intro".into(),
        },
    ];
    for kind in transition_kinds() {
        list.push(Item::Transition {
            kind,
            duration: ms(500),
            effect: Some(Box::new(use_of("reveal"))),
        });
    }
    every(list, i, 6)
}

fn use_of(effect: &str) -> EffectUse {
    EffectUse {
        effect: effect.into(),
        args: args(),
        part: Some(EffectPart {
            offset: s(1),
            total: s(4),
        }),
    }
}

fn curve(ease: Ease) -> Curve {
    Curve {
        ease,
        span: Some((0.0, 0.5)),
    }
}

fn style(preset: Preset, weight: Weight) -> TextStyle {
    TextStyle {
        size: 0.06,
        color: [255, 255, 255, 255],
        bg: Some([0, 0, 0, 128]),
        look: TextLook {
            preset,
            weight: Some(weight),
            font: Some(font()),
            outline: Some(0.03),
            outline_color: Some([0, 0, 0, 255]),
            shadow: Some(Shadow {
                blur: 0.01,
                dy: 0.005,
                opacity: 0.5,
            }),
            radius: Some(0.2),
            padding: Some(0.4),
            line_height: Some(1.2),
            margin: Some(0.05),
        },
    }
}

fn look() -> Look {
    Look {
        grade: Grade {
            exposure: 0.5,
            contrast: 1.1,
            saturation: 1.2,
            temp: 0.1,
            tint: -0.1,
            lift: [0.0, 0.0, 0.02],
            gamma: [1.1, 1.0, 1.0],
            gain: [1.05, 1.0, 0.95],
            curve: vec![[0.25, 0.2], [0.75, 0.8]],
            curve_r: vec![[0.5, 0.55]],
            curve_g: vec![[0.0, 0.02], [1.0, 0.98]],
            curve_b: vec![[0.5, 0.45]],
        },
        lut: Some(Lut {
            path: "/abs/warm.cube".into(),
            fingerprint: "l-1".into(),
            mix: 0.8,
        }),
    }
}

fn media(picture: bool) -> MediaInfo {
    MediaInfo {
        container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
        duration: s(10),
        start: Time::ZERO,
        size_bytes: 1_000_000,
        bit_rate: Some(800_000),
        video: Some(VideoInfo {
            codec: "h264".into(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation: -90,
            rate: Rate { num: 30, den: 1 },
            vfr: false,
            duration: Some(s(10)),
            frames: Some(300),
            pix_fmt: Some("yuv420p".into()),
            color_space: Some("bt709".into()),
            color_transfer: Some("bt709".into()),
            color_primaries: Some("bt709".into()),
            color_range: Some("tv".into()),
        }),
        audio: (!picture).then(|| AudioInfo {
            codec: "aac".into(),
            sample_rate: 48_000,
            channels: 2,
            layout: Some("stereo".into()),
            duration: Some(s(10)),
        }),
        audio_streams: 1,
    }
}

fn clip(id: &str, asset: &str) -> Clip {
    Clip {
        id: id.into(),
        asset: asset.into(),
        src_in: s(1),
        src_out: s(5),
        gain_db: -3.0,
        mute: true,
        fade_in: ms(500),
        fade_out: ms(250),
        transform: Some(Transform {
            scale: 0.5,
            x: 0.25,
            y: 0.75,
            opacity: 0.9,
            crop: [0.0, 0.1, 0.0, 0.1],
            fill: true,
        }),
        speed: Speed { num: 2, den: 1 },
        speed_keys: vec![SpeedKey {
            at: s(2),
            speed: Speed { num: 1, den: 4 },
        }],
        freezes: vec![
            Freeze {
                at: Some(s(3)),
                dur: s(1),
            },
            Freeze {
                at: None,
                dur: ms(500),
            },
        ],
        keys: Box::new(Keys {
            volume: eases()
                .into_iter()
                .enumerate()
                .map(|(k, e)| Key {
                    at: ms(100 * k as i64),
                    v: -20.0,
                    curve: curve(e),
                })
                .collect(),
            scale: vec![Key {
                at: Time::ZERO,
                v: 1.2,
                curve: Curve::default(),
            }],
            pos: vec![PosKey {
                at: Time::ZERO,
                x: 0.25,
                y: 0.5,
                curve: curve(Ease::Ease),
            }],
            opacity: vec![Key {
                at: s(1),
                v: 0.5,
                curve: curve(Ease::Hold),
            }],
        }),
        look: Some(Box::new(look())),
        duck: Some(Box::new(Duck {
            db: -12.0,
            fade: ms(250),
        })),
        level: Some(-21.0),
        deflicker: true,
        fx: vec![use_of("tint")],
    }
}

/// A project that sets every field of every type in a file (format version 7).
fn every_field() -> Project {
    let mut assets = BTreeMap::new();
    assets.insert(
        "talk".to_string(),
        Asset {
            id: "talk".into(),
            path: "/abs/talk.mp4".into(),
            fingerprint: "t-1".into(),
            media: media(false),
            drawing: None,
            picture: None,
        },
    );
    for (k, source) in drawing_sources().into_iter().enumerate() {
        let id = format!("d{}", k + 1);
        assets.insert(
            id.clone(),
            Asset {
                id,
                path: String::new(),
                fingerprint: format!("drawing-{k}"),
                media: media(true),
                drawing: Some(Box::new(Drawing {
                    source,
                    args: args(),
                    follows: Some(Anchor {
                        clip: String::new(),
                        end: true,
                        offset: ms(-500),
                    }),
                })),
                picture: None,
            },
        );
    }
    assets.insert(
        "photo".to_string(),
        Asset {
            id: "photo".into(),
            path: "/abs/photo.heic".into(),
            fingerprint: "p-1".into(),
            media: media(true),
            drawing: None,
            picture: Some(Picture {
                kind: "heic".into(),
                width: 4032,
                height: 3024,
                alpha: true,
                profile: Some("Display P3".into()),
            }),
        },
    );
    let clips: BTreeMap<String, Clip> = [("cam", "talk"), ("logo", "photo"), ("bed", "talk")]
        .into_iter()
        .map(|(id, a)| (id.to_string(), clip(id, a)))
        .collect();
    let mut tracks = vec![Track {
        id: "V1".into(),
        kind: TrackKind::Video,
        items: items(),
    }];
    for (k, kind) in track_kinds().into_iter().enumerate() {
        tracks.push(Track {
            id: format!("X{k}"),
            kind,
            items: vec![Item::Placed {
                clip: "bed".into(),
                at: Time::ZERO,
            }],
        });
    }
    let titles: BTreeMap<String, Title> = (title_positions().into_iter().enumerate())
        .map(|(k, pos)| {
            let id = format!("t{k}");
            let presets = presets();
            let weights = weights();
            let title = Title {
                id: id.clone(),
                text: "Hello".into(),
                dur: s(2),
                pos,
                style: style(presets[k % presets.len()], weights[k % weights.len()]),
                fade_in: ms(200),
                fade_out: ms(300),
            };
            (id, title)
        })
        .collect();
    let mut subtitles = None;
    for source in subtitle_sources() {
        subtitles = Some(Subtitles {
            source,
            cues: vec![Cue {
                start: ms(500),
                end: ms(1500),
                text: "Hello".into(),
            }],
            burn: true,
            pos: TitlePos::Bottom,
            style: style(Preset::Boxed, Weight::Bold),
        });
    }
    let places = Places::new(PlacesData {
        times: vec![Time::ZERO, ms(33), ms(67)],
        seen: vec![Seen::place(0.5, 0.5, 0.2, 0.2), Seen::Lost, Seen::Outside],
        starts: true,
        next: Some(ms(100)),
    })
    .unwrap();
    let follow = Follow {
        asset: "talk".into(),
        fingerprint: "t-1".into(),
        from: Time::ZERO,
        to: s(2),
        boxes: vec![FollowBox {
            at: ms(500),
            rect: [0.16, 0.11, 0.31, 0.2],
        }],
        size: 320,
        version: 1,
        check: vec![(ms(100), ms(200))],
        disagree: vec![(ms(300), ms(400))],
        places,
    };
    let effect = EffectDef {
        source: "effect tint(amount=0.3) {\n  picture\n}".into(),
        drawings: BTreeMap::from([("badge".to_string(), "<svg/>".to_string())]),
        images: BTreeMap::from([("logo".to_string(), image())]),
        fonts: BTreeMap::from([("brand".to_string(), font())]),
        luts: BTreeMap::from([(
            "warm".to_string(),
            LutFile {
                path: "/abs/warm.cube".into(),
                fingerprint: "l-1".into(),
            },
        )]),
    };
    Project {
        format: "cinecut-project".into(),
        version: 7,
        name: "Every field".into(),
        settings: Settings {
            fps: Rate {
                num: 30000,
                den: 1001,
            },
            width: 1920,
            height: 1080,
            sample_rate: 48_000,
            lint: LintPolicy {
                min_clip: ms(500),
                ignore: vec!["SHORT_CLIP".into()],
            },
            loudness: Some(-14.0),
            look: Some(look()),
        },
        assets,
        clips,
        timeline: Timeline { tracks },
        annotations: BTreeMap::from([(
            "n1".to_string(),
            Annotation {
                id: "n1".into(),
                asset: "talk".into(),
                start: s(1),
                end: s(2),
                text: "a smile".into(),
                tags: vec!["hero".into()],
                confidence: Some(0.8),
                method: "agent".into(),
                model: Some("eyes".into()),
                evidence: vec![ms(1500)],
            },
        )]),
        titles,
        subtitles,
        markers: vec![Marker {
            at: s(3),
            label: "drop".into(),
        }],
        sequences: BTreeMap::from([("intro".to_string(), items())]),
        effects: BTreeMap::from([("tint".to_string(), effect)]),
        follows: BTreeMap::from([("face".to_string(), follow)]),
        values: (scalars().into_iter().enumerate())
            .map(|(k, v)| (format!("v{k}"), v))
            .collect(),
        anchors: BTreeMap::from([(
            "logo".to_string(),
            Anchor {
                clip: "cam".into(),
                end: false,
                offset: ms(300),
            },
        )]),
        counters: Counters {
            clip: 3,
            asset: 4,
            annotation: 1,
            title: 4,
            drawing: 2,
        },
        saved_rev: 7,
    }
}

fn schema() -> Value {
    schema_check::schema(env!("CARGO_MANIFEST_DIR"))
}

fn passes(v: &Value) {
    if let Some(e) = schema_check::check(&schema(), v) {
        panic!("the schema refuses it: {e}");
    }
}

fn fails(v: &Value, why: &str) {
    match schema_check::check(&schema(), v) {
        Some(e) => assert!(
            e.contains(why),
            "refused for another reason: {e} (expected {why})"
        ),
        None => panic!("the schema accepts it, but {why}"),
    }
}

#[test]
fn a_project_with_every_field_passes_and_reads_back() {
    let p = every_field();
    let text = p.to_json();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["version"], 7);
    passes(&v);
    // What is written is read back as it was.
    assert_eq!(Project::from_json(&text).unwrap(), p);
    // Every field the schema describes is written somewhere in it, so none is left out of
    // what the schema checks (a value equal to the default is not written).
    let mut written = std::collections::BTreeSet::new();
    keys(&v, &mut written);
    let mut described = std::collections::BTreeSet::new();
    properties(&schema(), &mut described);
    let missing: Vec<_> = described.difference(&written).collect();
    assert!(missing.is_empty(), "never written: {missing:?}");
}

fn keys(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::Object(o) => o.iter().for_each(|(k, x)| {
            out.insert(k.clone());
            keys(x, out);
        }),
        Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
        _ => {}
    }
}

fn properties(s: &Value, out: &mut std::collections::BTreeSet<String>) {
    match s {
        Value::Object(o) => o.iter().for_each(|(k, x)| {
            if k == "properties" {
                out.extend(x.as_object().unwrap().keys().cloned());
            }
            properties(x, out);
        }),
        Value::Array(a) => a.iter().for_each(|x| properties(x, out)),
        _ => {}
    }
}

#[test]
fn files_of_the_tests_and_documents_pass() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = 0;
    // Every project file the tests of the crates keep.
    for krate in std::fs::read_dir(root.join("crates")).unwrap() {
        let Ok(data) = std::fs::read_dir(krate.unwrap().path().join("tests/data")) else {
            continue;
        };
        for f in data {
            let path = f.unwrap().path();
            if path.extension().is_none_or(|e| e != "cinecut") {
                continue;
            }
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            if let Some(e) = schema_check::check(&schema(), &v) {
                panic!("{}: {e}", path.display());
            }
            files += 1;
        }
    }
    // The whole files in docs/PROJECT_FORMAT.md (the first leaves fields out with "...").
    let doc = std::fs::read_to_string(root.join("docs/PROJECT_FORMAT.md")).unwrap();
    for block in doc.split("```json\n").skip(1) {
        let text = block.split("```").next().unwrap();
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            continue; // a part of a file
        };
        if v.get("format").is_none() || text.contains("\"...\"") {
            continue;
        }
        if let Some(e) = schema_check::check(&schema(), &v) {
            panic!("docs/PROJECT_FORMAT.md: {e}");
        }
        files += 1;
    }
    assert!(files >= 2, "{files}");
    // A new project, and one in each version.
    passes(&serde_json::from_str(&Project::new("New").to_json()).unwrap());
}

/// The version gates: content a version did not know is refused in a file of that version.
#[test]
fn a_version_holds_only_what_it_knows() {
    let mut full: Value = serde_json::from_str(&every_field().to_json()).unwrap();
    let mut v = full.clone();
    v["version"] = json!(6);
    fails(&v, "deflicker: not allowed here");
    for c in full["clips"].as_object_mut().unwrap().values_mut() {
        c.as_object_mut().unwrap().remove("deflicker");
    }
    let mut v = full.clone();
    v["version"] = json!(5);
    fails(&v, "/clips/bed/look/grade/curve: not allowed here");
    v["clips"]["bed"].as_object_mut().unwrap().remove("look");
    fails(&v, "/clips/bed/transform/fill: not allowed here");
    // Without wheels, curves and `fill`, the next gate.
    let plain = |g: &mut Value| {
        if let Some(g) = g.as_object_mut() {
            g.retain(|k, _| {
                !["lift", "gamma", "gain"].contains(&k.as_str()) && !k.starts_with("curve")
            });
        }
    };
    let grade = |v: &mut Value| v.pointer_mut("/look/grade").map(plain);
    grade(&mut full["settings"]);
    for c in full["clips"].as_object_mut().unwrap().values_mut() {
        grade(c);
        if let Some(t) = c.get_mut("transform").and_then(Value::as_object_mut) {
            t.remove("fill");
        }
    }
    let mut v = full.clone();
    v["version"] = json!(4);
    fails(&v, "/follows: not allowed here");
    let mut v = full.clone();
    v.as_object_mut().unwrap().remove("follows");
    v["version"] = json!(3);
    fails(&v, "/assets/photo/picture: not allowed here");
    v["assets"].as_object_mut().unwrap().remove("photo");
    v["version"] = json!(2);
    fails(&v, "/clips/bed/freezes: not allowed here");
    v["version"] = json!(1);
    fails(&v, "not allowed here");
    // And what each version holds agrees with the version the model writes it with.
    for version in 1..=7 {
        let mut p = every_field();
        if version < 7 {
            p.clips.values_mut().for_each(|c| c.deflicker = false);
        }
        if version < 6 {
            let plain = |l: &mut Look| {
                l.grade = Grade {
                    lift: [0.0; 3],
                    gamma: [1.0; 3],
                    gain: [1.0; 3],
                    curve: Vec::new(),
                    curve_r: Vec::new(),
                    curve_g: Vec::new(),
                    curve_b: Vec::new(),
                    ..l.grade.clone()
                };
            };
            p.settings.look.iter_mut().for_each(plain);
            p.clips
                .values_mut()
                .filter_map(|c| c.look.as_deref_mut())
                .for_each(plain);
            // Neither `fill` nor a transform on V1 (or in a sequence).
            let v1: Vec<String> = (p.timeline.tracks.iter())
                .filter(|t| t.id == "V1")
                .flat_map(|t| t.items.iter())
                .chain(p.sequences.values().flatten())
                .filter_map(|x| match x {
                    Item::Clip { clip } => Some(clip.clone()),
                    _ => None,
                })
                .collect();
            for c in p.clips.values_mut() {
                if v1.contains(&c.id) {
                    c.transform = None;
                    (c.keys.scale, c.keys.pos, c.keys.opacity) =
                        (Vec::new(), Vec::new(), Vec::new());
                }
                if let Some(t) = c.transform.as_mut() {
                    t.fill = false;
                }
            }
        }
        if version < 5 {
            p.follows.clear();
            for c in p.clips.values_mut() {
                for u in &mut c.fx {
                    u.args.retain(|_, a| !matches!(a, FxValue::Follow(_)));
                }
            }
            for a in p.assets.values_mut() {
                if let Some(d) = a.drawing.as_mut() {
                    d.args.retain(|_, a| !matches!(a, FxValue::Follow(_)));
                }
            }
        }
        if version < 4 {
            p.assets.retain(|_, a| a.picture.is_none());
        }
        if version < 3 {
            let plain = |x: &mut Item| {
                if let Item::Transition { effect, .. } = x {
                    *effect = None;
                }
            };
            for t in &mut p.timeline.tracks {
                t.items.iter_mut().for_each(plain);
            }
            for s in p.sequences.values_mut() {
                s.iter_mut().for_each(plain);
            }
            for c in p.clips.values_mut() {
                (c.speed_keys, c.freezes) = (Vec::new(), Vec::new());
                for u in &mut c.fx {
                    u.args.retain(|_, a| !matches!(a, FxValue::Clip(_)));
                }
            }
            for a in p.assets.values_mut() {
                if let Some(d) = a.drawing.as_mut() {
                    d.args.retain(|_, a| !matches!(a, FxValue::Clip(_)));
                }
            }
        }
        if version < 2 {
            p.effects.clear();
            p.assets.retain(|_, a| a.drawing.is_none());
            for c in p.clips.values_mut() {
                c.fx.clear();
            }
        }
        assert_eq!(p.format_version(), version);
        let v: Value = serde_json::from_str(&p.to_json()).unwrap();
        assert_eq!(v["version"], version);
        passes(&v);
    }
}

#[test]
fn broken_files_fail() {
    let full: Value = serde_json::from_str(&every_field().to_json()).unwrap();
    let mut v = full.clone();
    v["settings"]["width"] = json!("1920");
    fails(&v, "/settings/width: \"1920\" is not of type");
    let mut v = full.clone();
    v["timeline"]["tracks"][0]["items"][0]["type"] = json!("clap");
    fails(&v, "/timeline/tracks/0/items/0: none of oneOf matches");
    let mut v = full.clone();
    v.as_object_mut().unwrap().remove("timeline");
    fails(&v, "'timeline' is missing");
    let mut v = full.clone();
    v["clips"]["cam"].as_object_mut().unwrap().remove("src_out");
    fails(&v, "/clips/cam: 'src_out' is missing");
    let mut v = full.clone();
    v["clips"]["cam"]["src_in"] = json!(1.5);
    fails(&v, "/clips/cam/src_in: 1.5 is not of type");
    let mut v = full.clone();
    v["clips"]["cam"]["sped"] = json!(true);
    fails(&v, "/clips/cam/sped: a field the schema does not know");
    let mut v = full.clone();
    v["format"] = json!("other");
    fails(&v, "/format");
    let mut v = full;
    v["version"] = json!(8);
    fails(&v, "/version: 8 is above 7");
}
