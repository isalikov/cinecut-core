//! The stable interface of the MCP server against its recorded list (docs/schema/contract.txt,
//! docs/API.md): the tools and their arguments as `tools/list` gives them, the version a client
//! reads, and every field of `structuredContent` a session that asks for everything gets back.
//!
//! The session runs the real server (`serve`) over every query, mode and kind, with synthetic
//! footage and a stand-in for whisper.cpp. A field is recorded as its path in the reply and the
//! JSON types seen there (`integer` and `number` apart: times are seconds, never flicks).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

#[path = "../../cinecut-engine/tests/common/mod.rs"]
mod common;
mod recorded;
#[path = "../../cinecut-model/tests/schema_check/mod.rs"]
mod schema_check;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine};
use cinecut_media::{CancelToken, MediaError, Transcriber};
use cinecut_model::entry::Entries;
use cinecut_model::hearing::Pass;
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const HOW: &str = "cargo test -p cinecut-mcp --test contract";

/// Fields that are not promised (docs/API.md): left out of the list.
const NOT_STABLE: &[&str] = &["inspect(q=doctor) caps"];
/// Objects whose fields the project schema describes (docs/schema/project.schema.json): the
/// list holds the object, not its fields.
const FILE_OBJECTS: &[&str] = &["inspect(q=asset) asset", "inspect(q=assets) asset"];

#[test]
fn tools_and_arguments_are_as_recorded() {
    let mut found = BTreeSet::new();
    for t in cinecut_mcp::tools().as_array().unwrap() {
        let name = t["name"].as_str().unwrap();
        found.insert(format!("tool {name}"));
        let schema = &t["inputSchema"];
        let required: Vec<&str> = (schema["required"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .collect();
        for (arg, p) in schema["properties"].as_object().unwrap() {
            let mut line = format!("arg {name}.{arg} {}", type_of(p));
            if required.contains(&arg.as_str()) {
                line.push_str(" required");
            }
            if let Some(e) = p["enum"].as_array() {
                let values: Vec<&str> = e.iter().filter_map(Value::as_str).collect();
                line.push_str(&format!(" enum {}", values.join("|")));
            }
            found.insert(line);
        }
    }
    recorded::check(env!("CARGO_MANIFEST_DIR"), &["tool", "arg"], &found, HOW);
}

/// A schema type: `string`, `string|number`, `array<string|number>`.
fn type_of(p: &Value) -> String {
    let t = match &p["type"] {
        Value::Array(v) => v
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("|"),
        v => v.as_str().unwrap_or("any").to_string(),
    };
    if t == "array" {
        format!("array<{}>", type_of(&p["items"]))
    } else {
        t
    }
}

struct Mock;

impl Transcriber for Mock {
    fn model(&self) -> &str {
        "mock 1.0"
    }
    fn key(&self) -> &str {
        "mock1"
    }
    fn describe(&self) -> String {
        "mock 1.0".into()
    }
    fn transcribe(
        &self,
        _: &Path,
        _: Option<&Entries>,
        regions: &[(Time, Time)],
        _: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        Ok(Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "mock 1.0".into(),
            language: Some("en".into()),
            regions: regions.to_vec(),
            words: words(),
        })
    }
    /// Six passes; the fourth hears another word, so the check has something to say.
    fn hear(
        &self,
        _: &Path,
        _: Option<&Entries>,
        _: Time,
        _: Time,
        _: Time,
        _: &CancelToken,
    ) -> Result<Vec<Pass>, MediaError> {
        Ok((0..6)
            .map(|i| {
                let mut words = words();
                if i == 3 {
                    words[1].text = "too".into();
                }
                Pass {
                    dropped: 0,
                    name: format!("p{i}"),
                    words,
                }
            })
            .collect())
    }
}

fn words() -> Vec<Word> {
    let w = |a: &str, b: &str, t: &str| Word {
        start: Time::parse_secs(a).unwrap(),
        end: Time::parse_secs(b).unwrap(),
        text: t.into(),
        conf: Some(0.9),
    };
    vec![
        w("0.2", "0.6", "One,"),
        w("0.8", "1.2", "two"),
        w("1.5", "2", "three."),
    ]
}

/// The edit the session works on: every kind of item, an effect, a drawing, a follow.
const FILM: &str = r##"project("Contract", fps=30, size=(320,180), loudness=-16)
red = load("red.mp4")
blue = load("blue.mp4")
reel = load("shots.mp4")
pal = load("pal43.mp4")
tone = load("tone660.m4a")
song = load("song.m4a")
effect dim(amount=0.3) {
  picture | opacity(1 - amount)
}
c1 = red | trim(0s, 2s)
c2 = pal | trim(0s, 1s) | dim(amount=0.2)
c3 = reel | trim(3s, 5s)
timeline(c1, dissolve(0.5s), c2, c3)
card = draw("""<svg viewBox="0 0 320 180"><rect x="10" y="10" width="100" height="40" fill="#336699"/></svg>""", dur=end())
over = place(blue | trim(0s, 1s) | transform(scale=0.5), at=start(c1) + 0.5s)
band = place(card, at=0s, track="V3")
t = title("Hi", at=start(c3), dur=1s)
m = music(tone, at=start(c2), track="A2")
marker(1s, "beat")
subtitles("subs.srt")
annotate(reel, 0s, 1s, "moving pattern", tags=["test"])
spot = follow(reel, box=(0.5, 0.5, 0.3, 0.3), at=1s, from=0s, to=2s)
"##;

/// Calls of the session: the name a reply is recorded under, the tool and its arguments.
fn session() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("eval", "eval", json!({ "code": FILM })),
        (
            "eval",
            "eval",
            json!({ "code": "c3 = c3 | fade_in(0.5s)", "preview": true }),
        ),
        (
            "eval(stopped)",
            "eval",
            json!({ "code": "c1 = c1 | fade_in(50s)" }),
        ),
        ("inspect(q=status)", "inspect", json!({ "q": "status" })),
        ("inspect(q=assets)", "inspect", json!({ "q": "assets" })),
        (
            "inspect(q=asset)",
            "inspect",
            json!({ "q": "asset", "id": "reel", "analyze": true }),
        ),
        (
            "inspect(q=asset)",
            "inspect",
            json!({ "q": "asset", "id": "d1" }),
        ),
        (
            "inspect(q=asset)",
            "inspect",
            json!({ "q": "asset", "id": "song", "analyze": true }),
        ),
        (
            "inspect(q=asset)",
            "inspect",
            json!({ "q": "asset", "id": "tone", "analyze": true }),
        ),
        ("inspect(q=timeline)", "inspect", json!({ "q": "timeline" })),
        (
            "inspect(q=annotations)",
            "inspect",
            json!({ "q": "annotations" }),
        ),
        (
            "inspect(q=transcript)",
            "inspect",
            json!({ "q": "transcript", "id": "red" }),
        ),
        (
            "inspect(q=transcript,verify=true)",
            "inspect",
            json!({ "q": "transcript", "id": "red", "from": 0, "to": "2.5s", "verify": true }),
        ),
        (
            "inspect(q=search)",
            "inspect",
            json!({ "q": "search", "text": "two" }),
        ),
        (
            "inspect(q=proxy)",
            "inspect",
            json!({ "q": "proxy", "id": "red" }),
        ),
        ("inspect(q=effects)", "inspect", json!({ "q": "effects" })),
        (
            "inspect(q=effects,id=EFFECT)",
            "inspect",
            json!({ "q": "effects", "id": "dim" }),
        ),
        (
            "inspect(q=effects,id=FOLLOW)",
            "inspect",
            json!({ "q": "effects", "id": "spot" }),
        ),
        ("inspect(q=lint)", "inspect", json!({ "q": "lint" })),
        (
            "inspect(q=spec)",
            "inspect",
            json!({ "q": "spec", "topic": "time" }),
        ),
        ("inspect(q=doctor)", "inspect", json!({ "q": "doctor" })),
        (
            "watch(mode=sheet)",
            "watch",
            json!({ "target": "reel", "n": 4 }),
        ),
        (
            "watch(mode=sheet)",
            "watch",
            json!({ "target": "c2", "n": 2 }),
        ),
        (
            "watch(mode=sheet)",
            "watch",
            json!({ "target": "card", "n": 2 }),
        ),
        (
            "watch(mode=sheet)",
            "watch",
            json!({ "target": "effect:dim", "n": 2 }),
        ),
        (
            "watch(mode=sheet)",
            "watch",
            json!({ "target": "spot", "n": 3 }),
        ),
        (
            "watch(mode=sheet)",
            "watch",
            json!({ "target": "timeline", "n": 3 }),
        ),
        (
            "watch(mode=shots)",
            "watch",
            json!({ "target": "reel", "mode": "shots" }),
        ),
        (
            "watch(mode=shots)",
            "watch",
            json!({ "target": "timeline", "mode": "shots" }),
        ),
        (
            "watch(mode=frames)",
            "watch",
            json!({ "target": "red", "mode": "frames", "times": ["0.5s", 1] }),
        ),
        (
            "watch(mode=frames)",
            "watch",
            json!({ "target": "c1", "mode": "frames", "times": [0.5], "format": "png" }),
        ),
        (
            "watch(mode=audio)",
            "watch",
            json!({ "target": "reel", "mode": "audio" }),
        ),
        (
            "watch(mode=colour)",
            "watch",
            json!({ "target": "c2", "mode": "colour", "n": 2 }),
        ),
        (
            "watch(mode=colour)",
            "watch",
            json!({ "target": "timeline", "mode": "colour", "times": [0.5, "2.5s"] }),
        ),
        (
            "watch(mode=audio)",
            "watch",
            json!({ "target": "timeline", "mode": "audio" }),
        ),
        ("tx", "tx", json!({ "action": "checkpoint", "name": "one" })),
        ("tx", "tx", json!({ "action": "status" })),
        (
            "export(kind=preview)",
            "export",
            json!({ "kind": "preview", "from": 0, "to": "1s" }),
        ),
        (
            "export(kind=final)",
            "export",
            json!({ "kind": "final", "out": "film.mp4" }),
        ),
        (
            "export(kind=project)",
            "export",
            json!({ "kind": "project", "out": "copy.cinecut" }),
        ),
        (
            "export(kind=otio)",
            "export",
            json!({ "kind": "otio", "out": "film.otio" }),
        ),
        (
            "export(kind=edl)",
            "export",
            json!({ "kind": "edl", "out": "film.edl" }),
        ),
        (
            "export(kind=subtitles)",
            "export",
            json!({ "kind": "subtitles", "out": "film.srt" }),
        ),
        (
            "export(kind=fcpxml)",
            "export",
            json!({ "kind": "fcpxml", "out": "film.fcpxml" }),
        ),
        // An error kept without strict: what lint stopped says why in its data.
        (
            "eval",
            "eval",
            json!({ "code": "c1 = c1 | fade_in(50s)", "strict": false }),
        ),
        (
            "export(stopped)",
            "export",
            json!({ "kind": "final", "out": "never.mp4" }),
        ),
        ("watch(stopped)", "watch", json!({ "target": "timeline" })),
        (
            "eval(stopped)",
            "eval",
            json!({ "code": "x = 1s", "strict": false, "preview": true }),
        ),
        ("tx", "tx", json!({ "action": "undo" })),
    ]
}

#[test]
fn replies_are_as_recorded() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("contract");
    common::make_song(&dir, "song.m4a");
    std::fs::write(
        dir.join("subs.srt"),
        "1\n00:00:00,500 --> 00:00:01,500\nHello\n",
    )
    .unwrap();
    let mut engine = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    engine.set_transcriber(Some(Box::new(Mock)));
    let calls = session();
    // One call at a time, each sent once the last is answered: read-only calls would otherwise
    // run beside each other and the replies depend on which came first.
    let (to_server, input) = std::sync::mpsc::channel::<String>();
    let (output, from_server) = std::sync::mpsc::channel::<String>();
    let server = std::thread::spawn(move || {
        let opts = cinecut_mcp::Options {
            save_images: None,
            log: None,
        };
        let input = std::io::BufReader::new(Lines {
            rx: input,
            buf: Vec::new(),
            at: 0,
        });
        cinecut_mcp::serve(
            engine,
            opts,
            input,
            Sink {
                tx: output,
                line: Vec::new(),
            },
        )
    });
    let ask = |id: usize, m: Value| -> Value {
        to_server.send(format!("{m}\n")).unwrap();
        loop {
            let line = from_server.recv().unwrap();
            let v: Value = serde_json::from_str(line.trim()).unwrap();
            if v["id"] == json!(id) {
                return v;
            }
        }
    };
    let mut answers: BTreeMap<i64, Value> = BTreeMap::new();
    let init = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } });
    answers.insert(0, ask(0, init));
    for (i, (_, tool, args)) in calls.iter().enumerate() {
        let m = json!({ "jsonrpc": "2.0", "id": i + 1, "method": "tools/call",
            "params": { "name": tool, "arguments": args } });
        answers.insert(i as i64 + 1, ask(i + 1, m));
    }
    drop(to_server);
    server.join().unwrap().unwrap();
    // How a client learns the version.
    let mut found = BTreeSet::new();
    let version = &answers[&0]["result"]["serverInfo"]["version"];
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    found.insert("version mcp initialize serverInfo.version".to_string());
    let mut types: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
    for (i, (label, _, _)) in calls.iter().enumerate() {
        let r = &answers[&(i as i64 + 1)]["result"];
        let stopped = label.ends_with("(stopped)");
        assert_eq!(
            r["isError"],
            stopped,
            "{label} (call {}): {}",
            i + 1,
            r["content"][0]["text"]
        );
        if let Some(data) = r.get("structuredContent") {
            walk(label, "", data, &mut types);
        }
    }
    for (path, t) in types {
        let real: Vec<&str> = t.iter().copied().filter(|t| *t != "null").collect();
        let t = if real.is_empty() {
            "null".to_string()
        } else {
            real.join("|")
        };
        found.insert(format!("reply {path} {t}"));
    }
    // The project the session wrote holds to the schema of project files.
    let copy: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("copy.cinecut")).unwrap()).unwrap();
    let schema = schema_check::schema(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(schema_check::check(&schema, &copy), None);
    assert_eq!(copy["version"], 5);
    recorded::check(
        env!("CARGO_MANIFEST_DIR"),
        &["reply", "version"],
        &found,
        HOW,
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The JSON type of `v` as the list names it.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Record the type of every field below `at` of reply `label`.
fn walk(label: &str, at: &str, v: &Value, out: &mut BTreeMap<String, BTreeSet<&'static str>>) {
    let children: Vec<(String, &Value)> = match v {
        Value::Object(m) => m
            .iter()
            .map(|(k, x)| {
                (
                    if at.is_empty() {
                        k.clone()
                    } else {
                        format!("{at}.{k}")
                    },
                    x,
                )
            })
            .collect(),
        Value::Array(a) => a.iter().map(|x| (format!("{at}[]"), x)).collect(),
        _ => return,
    };
    for (path, x) in children {
        let full = format!("{label} {path}");
        if NOT_STABLE.contains(&full.as_str()) {
            continue;
        }
        out.entry(full.clone()).or_default().insert(kind(x));
        if !FILE_OBJECTS.contains(&full.as_str()) {
            walk(label, &path, x, out);
        }
    }
}

/// Lines from a channel as a reader: the end of input when the sender is dropped.
struct Lines {
    rx: std::sync::mpsc::Receiver<String>,
    buf: Vec<u8>,
    at: usize,
}

impl std::io::Read for Lines {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.buf.len() {
            match self.rx.recv() {
                Ok(line) => (self.buf, self.at) = (line.into_bytes(), 0),
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A writer that sends each line written to a channel.
struct Sink {
    tx: std::sync::mpsc::Sender<String>,
    line: Vec<u8>,
}

impl std::io::Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        for &c in b {
            if c == b'\n' {
                let line = String::from_utf8_lossy(&self.line).into_owned();
                self.line.clear();
                if !line.trim().is_empty() {
                    let _ = self.tx.send(line);
                }
            } else {
                self.line.push(c);
            }
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
