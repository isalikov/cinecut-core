//! Optional speech transcription.
//!
//! A `Transcriber` turns source ranges of a media file into words with source times. The
//! first backend runs the whisper.cpp CLI (`whisper-cli`) as a subprocess: FFmpeg cuts the
//! requested ranges (the caller passes speech regions, with long measured silences removed)
//! and joins them into a 16 kHz mono WAV in a temporary directory; whisper.cpp writes one
//! segment per word (`-ml 1 -sow`) with token probabilities (`-ojf`); times on the joined
//! audio are mapped back to source time. There is no fallback: without a configured model
//! there is no transcript.
//!
//! `hear` recognises one short range several times, with the sound treated differently and
//! more or less context around it, so that the caller can see which words hold up. Every run
//! of the model, for either purpose, holds the machine-wide lock (`lock`).

use crate::backend::{Backend, find_tool};
use crate::entry::{self, Stream};
use crate::error::MediaError;
use crate::lock::ModelLock;
use crate::probe;
use crate::process::{self, CancelToken, Count, Limits};
use crate::tmp::TempDir;
use cinecut_model::entry::Entries;
use cinecut_model::hearing::Pass;
use cinecut_model::project::fnv1a64;
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word, map_back};
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A speech-to-text backend.
pub trait Transcriber: Send + Sync {
    /// Backend, version and model file, recorded in every transcript.
    fn model(&self) -> &str;
    /// Cache identity: changes with the backend, the model file, the language setting and
    /// the transcript format.
    fn key(&self) -> &str;
    /// One line for `doctor`.
    fn describe(&self) -> String;
    /// Transcribe `regions` (sorted, disjoint source ranges) of the first audio stream of
    /// `path` (read as its `entries` say, when FFmpeg does not seek it exactly). Word times are
    /// source times.
    fn transcribe(
        &self,
        path: &Path,
        entries: Option<&Entries>,
        regions: &[(Time, Time)],
        cancel: &CancelToken,
    ) -> Result<Transcript, MediaError>;
    /// Recognise the source range `[from, to)` of the first audio stream of `path` several
    /// times under different conditions, one `Pass` each, always in the same order. Word
    /// times are source times; passes with more context also return words outside the range.
    /// `duration` is the length of the source, which the context never exceeds.
    fn hear(
        &self,
        path: &Path,
        entries: Option<&Entries>,
        from: Time,
        to: Time,
        duration: Time,
        cancel: &CancelToken,
    ) -> Result<Vec<Pass>, MediaError> {
        let _ = (path, entries, from, to, duration, cancel);
        Err(MediaError::Unsupported(format!(
            "{} cannot check speech with several passes",
            self.model()
        )))
    }
}

/// Treatments of the sound for `hear`, with their FFmpeg filters.
const SOUNDS: [(&str, &str); 3] = [
    ("raw", "anull"),
    (
        "denoised",
        "highpass=f=120,lowpass=f=7000,afftdn=nr=12:nf=-30,loudnorm=I=-16",
    ),
    ("speech band", "highpass=f=200,lowpass=f=4000,dynaudnorm"),
];
/// Context on each side of the range for `hear`, in milliseconds, with its name.
const CONTEXTS: [(&str, i64); 2] = [("+0.3s", 300), ("+2.5s", 2500)];
/// Beam size for `hear`: wider than whisper.cpp's default 5, affordable on short ranges.
const HEAR_BEAM: &str = "8";
/// Shares of a transcription's progress, per second of speech: extracting it, and the model's
/// run, which reports nothing while it works (the number waits at the start of that step until
/// the run ends). Guesses, not measured: only their ratio matters.
const EXTRACT_COST: f64 = 0.002;
const MODEL_COST: f64 = 0.05;
/// What one pass of `hear` listens to.
#[derive(Debug, Clone, PartialEq)]
struct Listen {
    name: String,
    filter: &'static str,
    from: Time,
    to: Time,
}

/// The passes over `[from, to)`, their context kept inside `[0, duration)`.
fn listens(from: Time, to: Time, duration: Time) -> Result<Vec<Listen>, MediaError> {
    let (from, to) = (from.max(Time::ZERO), to.min(duration));
    if from >= to {
        return Err(MediaError::Unsupported(
            "the range to check is empty or outside the source".into(),
        ));
    }
    let mut out = Vec::new();
    for (context, ms) in CONTEXTS {
        let pad = Time::from_millis(ms);
        for (sound, filter) in SOUNDS {
            out.push(Listen {
                name: format!("{sound} {context}"),
                filter,
                from: from.saturating_sub(pad).max(Time::ZERO),
                to: to.saturating_add(pad).min(duration),
            });
        }
    }
    Ok(out)
}

/// whisper.cpp through its `whisper-cli` program.
#[derive(Debug, Clone)]
pub struct WhisperCpp {
    binary: PathBuf,
    model_path: PathBuf,
    ffmpeg: PathBuf,
    language: String,
    threads: usize,
    model: String,
    key: String,
    /// Silero VAD model for whisper.cpp's `--vad`: `CINECUT_WHISPER_VAD_MODEL`, or a
    /// `ggml-silero*.bin` next to the speech model.
    vad: Option<PathBuf>,
    /// Lock file instead of the one shared by all processes of the user.
    lock: Option<PathBuf>,
}

impl WhisperCpp {
    /// Configure from the environment: `CINECUT_WHISPER_MODEL` (a ggml model file, required),
    /// `CINECUT_WHISPER` or `whisper-cli` on `PATH`, `CINECUT_WHISPER_LANG` (default `auto`).
    pub fn from_env(ffmpeg: &Path) -> Result<WhisperCpp, String> {
        let model = crate::config::var_os("CINECUT_WHISPER_MODEL").ok_or(
            "not configured: install whisper.cpp (whisper-cli) and set CINECUT_WHISPER_MODEL to a ggml model file, e.g. ggml-base.en.bin",
        )?;
        let binary = find_tool("whisper-cli", "CINECUT_WHISPER")
            .ok_or("whisper-cli not found on PATH (install whisper.cpp or set CINECUT_WHISPER)")?;
        let language = crate::config::var("CINECUT_WHISPER_LANG").unwrap_or_else(|| "auto".into());
        WhisperCpp::new(
            binary,
            PathBuf::from(model),
            ffmpeg.to_path_buf(),
            &language,
        )
    }

    pub fn new(
        binary: PathBuf,
        model_path: PathBuf,
        ffmpeg: PathBuf,
        language: &str,
    ) -> Result<WhisperCpp, String> {
        if !model_path.is_file() {
            return Err(format!(
                "whisper model '{}' does not exist",
                model_path.display()
            ));
        }
        let (out, fin) = process::run(
            &binary,
            &[OsString::from("--version")],
            Limits::secs(20),
            &CancelToken::new(),
        )
        .map_err(|e| format!("cannot run {}: {e}", binary.display()))?;
        // whisper-cli prints its version on stdout or stderr depending on the build.
        let text = format!("{}\n{}", String::from_utf8_lossy(&out), fin.stderr_tail);
        let version = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("whisper.cpp version:"))
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|| "(unknown version)".into());
        let file = model_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let model = format!("whisper.cpp {version} {file}");
        let fp = probe::fingerprint(&model_path).map_err(|e| e.to_string())?;
        let language = if language.trim().is_empty() {
            "auto".to_string()
        } else {
            language.trim().to_string()
        };
        let vad = crate::config::var_os("CINECUT_WHISPER_VAD_MODEL")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                let dir = model_path.parent()?;
                let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
                    .ok()?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("ggml-silero") && n.ends_with(".bin"))
                    })
                    .collect();
                found.sort();
                found.pop()
            });
        let vad_name = vad
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let model = match &vad_name {
            Some(v) => format!("{model} +vad {v}"),
            None => model,
        };
        let key = format!(
            "{:016x}",
            fnv1a64(format!("{model}|{fp}|{language}|t{TRANSCRIPT_VERSION}").as_bytes())
        );
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        Ok(WhisperCpp {
            binary,
            model_path,
            ffmpeg,
            language,
            threads,
            model,
            key,
            vad,
            lock: None,
        })
    }

    /// Use another lock file. For tests with a stub in place of the model: runs under
    /// different lock files do not wait for each other.
    pub fn with_lock(mut self, path: PathBuf) -> WhisperCpp {
        self.lock = Some(path);
        self
    }
}

/// FFmpeg arguments that join `regions` of the first audio stream into a 16 kHz mono WAV.
pub fn extract_args(
    input: &Path,
    entries: Option<&Entries>,
    regions: &[(Time, Time)],
    wav: &Path,
) -> Vec<OsString> {
    // Decoded whole: timestamps counted from the container's start. Placed by them, so that
    // every region is as long as it says where the sound starts later or has a hole (silence
    // fills them), and the words map back to where they are heard (D61).
    let read = entry::whole(entries, &[Stream::Audio]);
    let mut graph: Vec<String> = Vec::new();
    let mut ins = String::new();
    for (i, (a, b)) in regions.iter().enumerate() {
        graph.push(format!(
            "[0:a:0]{}aresample=async=1:first_pts=0,atrim=start={}:end={},asetpts=PTS-STARTPTS[s{i}]",
            read.audio.filters(),
            a.decimal_secs(),
            b.decimal_secs()
        ));
        ins.push_str(&format!("[s{i}]"));
    }
    graph.push(format!(
        "{ins}concat=n={}:v=0:a=1,aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono[speech]",
        regions.len()
    ));
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-protocol_whitelist",
        "file",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.extend(read.args);
    args.push("-i".into());
    args.push(Backend::input(input));
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        ["-map", "[speech]", "-c:a", "pcm_s16le"]
            .iter()
            .map(OsString::from),
    );
    args.push(wav.as_os_str().to_os_string());
    args
}

/// FFmpeg arguments that write the sound of every pass to its own 16 kHz mono WAV, decoding
/// the source once.
fn listen_args(
    input: &Path,
    entries: Option<&Entries>,
    passes: &[(Listen, PathBuf)],
) -> Vec<OsString> {
    let start = passes
        .iter()
        .map(|(l, _)| l.from)
        .min()
        .unwrap_or(Time::ZERO);
    let end = passes.iter().map(|(l, _)| l.to).max().unwrap_or(start);
    // Sound that starts late or ends early in the source keeps its place: silence fills the
    // rest, and FFmpeg does not fail over a cut without any sound.
    let length = end.saturating_sub(start).decimal_secs();
    let read = entry::seek(entries, &[Stream::Audio], start, start);
    let mut graph = format!(
        "[0:a:0]{}aresample=async=1:first_pts=0,apad=whole_dur={length},asetpts=N/SR/TB,asplit={}",
        read.audio.filters(),
        passes.len()
    );
    for i in 0..passes.len() {
        graph.push_str(&format!("[s{i}]"));
    }
    for (i, (l, _)) in passes.iter().enumerate() {
        graph.push_str(&format!(
            ";[s{i}]atrim=start={}:end={},asetpts=PTS-STARTPTS,{},aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono[p{i}]",
            l.from.saturating_sub(start).decimal_secs(),
            l.to.saturating_sub(start).decimal_secs(),
            l.filter
        ));
    }
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-protocol_whitelist",
        "file",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.extend(read.args);
    args.push("-t".into());
    args.push(
        end.saturating_sub(start)
            .saturating_add(read.head)
            .decimal_secs()
            .into(),
    );
    args.push("-i".into());
    args.push(Backend::input(input));
    args.push("-filter_complex".into());
    args.push(graph.into());
    for (i, (_, wav)) in passes.iter().enumerate() {
        args.push("-map".into());
        args.push(format!("[p{i}]").into());
        args.push("-c:a".into());
        args.push("pcm_s16le".into());
        // Nothing of the source's own text (title, comment) goes into the file.
        for a in ["-map_metadata", "-1", "-fflags", "+bitexact"] {
            args.push(a.into());
        }
        args.push(wav.as_os_str().to_os_string());
    }
    args
}

/// Whether a WAV file written by `listen_args` holds anything but digital silence, in which
/// a speech model could only invent words.
fn has_sound(wav: &Path) -> Result<bool, MediaError> {
    let bytes = std::fs::read(wav)
        .map_err(|e| MediaError::Io(format!("FFmpeg wrote no '{}': {e}", wav.display())))?;
    let samples = wav_samples(&bytes)
        .ok_or_else(|| MediaError::Parse(format!("'{}' is not a WAV file", wav.display())))?;
    Ok(samples.iter().any(|b| *b != 0))
}

/// The `data` chunk of a WAV file. Chunks are walked by size: other chunks may hold any text.
fn wav_samples(bytes: &[u8]) -> Option<&[u8]> {
    let body = bytes.strip_prefix(b"RIFF")?.get(4..)?;
    let mut rest = body.strip_prefix(b"WAVE")?;
    loop {
        let (id, after) = rest.split_first_chunk::<4>()?;
        let (size, after) = after.split_first_chunk::<4>()?;
        let size = u32::from_le_bytes(*size) as usize;
        if id == b"data" {
            return Some(&after[..size.min(after.len())]);
        }
        // Chunks are padded to an even size.
        rest = after.get(size.checked_add(size % 2)?..)?;
    }
}

/// Words of a pass in source time without sound labels and subtitle credits, and how
/// many words of the checked range `[from, to)` were dropped. Drops in the extra context do
/// not count: they say nothing about the range.
fn pass_words(raw: Vec<RawWord>, l: &Listen, from: Time, to: Time) -> (Vec<Word>, usize) {
    // whisper.cpp pads its input to 30 s and can place a word past the end of the sound.
    let at = |ms: i64| {
        l.from
            .saturating_add(Time::from_millis(ms.max(0)))
            .min(l.to)
    };
    let words: Vec<Word> = raw
        .into_iter()
        .map(|w| Word {
            start: at(w.from_ms),
            end: at(w.to_ms),
            text: w.text,
            conf: w.conf,
        })
        .collect();
    // The middle of a word decides, as in `hearing::agree`.
    let in_range = |words: &[Word]| {
        let middle = |w: &Word| Time(w.start.0 + (w.end.0 - w.start.0) / 2);
        words
            .iter()
            .filter(|w| (from..to).contains(&middle(w)))
            .count()
    };
    let heard = in_range(&words);
    let words = drop_credits(drop_sound_labels(words));
    let dropped = heard.saturating_sub(in_range(&words));
    (words, dropped)
}

/// Remove the subtitle credits that `transcript::drop_hallucinations` knows, up to the end of
/// their sentence. Its other two rules, for loops and for long words, are left out on purpose:
/// they depend on how much a pass hears around the range ("да … да, да" is a loop only with
/// the wide context) and on where it puts the edges of a word, so true words would go missing
/// from some passes and speak against the others. A real loop stays and finds no agreement.
fn drop_credits(words: Vec<Word>) -> Vec<Word> {
    // Without duration no word is too long, and a loop keeps its first word, so the first word
    // of a stretch is dropped only when credits begin there.
    let probe: Vec<Word> = words
        .iter()
        .map(|w| Word {
            end: w.start,
            ..w.clone()
        })
        .collect();
    let credits = |part: &[Word]| {
        let (kept, _) = cinecut_model::transcript::drop_hallucinations(part.to_vec());
        kept.first() != part.first()
    };
    let mut kept = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let longest = MAX_CREDIT.min(words.len() - i);
        match (1..=longest).find(|n| credits(&probe[i..i + n])) {
            None => {
                kept.push(words[i].clone());
                i += 1;
            }
            Some(phrase) => {
                let last = i + phrase - 1;
                let ends = |w: &Word| w.text.trim_end().ends_with(['.', '!', '?']);
                let rest = words[last..].iter().position(ends);
                i = rest.map_or(words.len(), |n| last + n + 1);
            }
        }
    }
    kept
}

/// Longest credit phrase, in words.
const MAX_CREDIT: usize = 4;
/// Sounds that subtitles describe in capitals; the last word of such a label.
const SOUND_NAMES: [&str; 11] = [
    "МУЗЫКА",
    "ПЕСНЯ",
    "СМЕХ",
    "АПЛОДИСМЕНТЫ",
    "ШУМ",
    "ТИШИНА",
    "MUSIC",
    "SONG",
    "LAUGHTER",
    "APPLAUSE",
    "SILENCE",
];
/// Longest label in brackets and in capitals, in words.
const MAX_BRACKETED: usize = 6;
const MAX_CAPITALS: usize = 3;

/// Remove descriptions of sounds, which are not speech: text in brackets or asterisks
/// (`[музыка]`, `(громкий смех)`, `*music*`) and a run of one to three words in capitals that
/// ends in the name of a sound (`ИНТРИГУЮЩАЯ МУЗЫКА`). An ordinary "музыка" stays.
fn drop_sound_labels(words: Vec<Word>) -> Vec<Word> {
    let mut label = vec![false; words.len()];
    let mut i = 0;
    while i < words.len() {
        let n = bracketed(&words[i..]).or_else(|| in_capitals(&words[i..]));
        if let Some(n) = n {
            label[i..i + n].fill(true);
            i += n;
        } else {
            // A run of capitals is judged whole, never from its middle.
            i += capitals(&words[i..]).max(1);
        }
    }
    let mut label = label.into_iter();
    words
        .into_iter()
        .filter(|_| !label.next().unwrap_or(false))
        .collect()
}

/// Length of a bracketed label that starts at the first word and closes at the end of a word.
fn bracketed(words: &[Word]) -> Option<usize> {
    let quotes = |c: char| c.is_whitespace() || "-–—\"«»".contains(c);
    let first = words.first()?.text.trim_start_matches(quotes);
    let close = match first.chars().next()? {
        '[' => ']',
        '(' => ')',
        '*' => '*',
        _ => return None,
    };
    let after = |c: char| quotes(c) || ".,!?…:;".contains(c);
    words
        .iter()
        .take(MAX_BRACKETED)
        .enumerate()
        .find_map(|(i, w)| {
            let text = if i == 0 { &first[1..] } else { w.text.as_str() };
            text.trim_end_matches(after)
                .ends_with(close)
                .then_some(i + 1)
        })
}

/// Number of words in capitals (two letters or more) at the start of `words`.
fn capitals(words: &[Word]) -> usize {
    let is_capital = |w: &&Word| {
        let mut letters = w.text.chars().filter(|c| c.is_alphabetic());
        letters.clone().count() >= 2 && letters.all(char::is_uppercase)
    };
    words.iter().take_while(is_capital).count()
}

fn in_capitals(words: &[Word]) -> Option<usize> {
    let n = capitals(words);
    let last = words.get(n.checked_sub(1)?)?;
    let name = last.text.trim_matches(|c: char| !c.is_alphanumeric());
    (n <= MAX_CAPITALS && SOUND_NAMES.contains(&name)).then_some(n)
}

fn read_words(json: &Path) -> Result<(Vec<RawWord>, Option<String>), MediaError> {
    let bytes = std::fs::read(json)
        .map_err(|e| MediaError::Io(format!("whisper.cpp wrote no '{}': {e}", json.display())))?;
    parse_whisper_json(&String::from_utf8_lossy(&bytes)).map_err(MediaError::Io)
}

/// A word as whisper.cpp reports it, in milliseconds of its input audio.
#[derive(Debug, Clone, PartialEq)]
pub struct RawWord {
    pub from_ms: i64,
    pub to_ms: i64,
    pub text: String,
    pub conf: Option<f32>,
}

/// Words of a whisper.cpp `-ojf` JSON file and the language it reports. Special tokens
/// (`[_BEG_]`, `[_TT_…]`) do not count towards the confidence; a segment of punctuation only
/// is attached to the previous word.
pub fn parse_whisper_json(text: &str) -> Result<(Vec<RawWord>, Option<String>), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("invalid whisper JSON: {e}"))?;
    let language = v["result"]["language"].as_str().map(String::from);
    let segments = v["transcription"]
        .as_array()
        .ok_or("whisper JSON has no transcription array")?;
    let mut words: Vec<RawWord> = Vec::new();
    for seg in segments {
        let text = seg["text"].as_str().unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        let from = seg["offsets"]["from"].as_i64().unwrap_or(0);
        let to = seg["offsets"]["to"].as_i64().unwrap_or(from).max(from);
        let probs: Vec<f64> = seg["tokens"]
            .as_array()
            .map(|t| {
                t.iter()
                    .filter(|tok| {
                        !tok["text"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("[_") && s.ends_with(']'))
                    })
                    .filter_map(|tok| tok["p"].as_f64())
                    .collect()
            })
            .unwrap_or_default();
        let conf =
            (!probs.is_empty()).then(|| (probs.iter().sum::<f64>() / probs.len() as f64) as f32);
        match words.last_mut() {
            Some(prev) if !text.chars().any(char::is_alphanumeric) => {
                prev.text.push_str(text);
                prev.to_ms = prev.to_ms.max(to);
            }
            _ => words.push(RawWord {
                from_ms: from,
                to_ms: to,
                text: text.to_string(),
                conf,
            }),
        }
    }
    Ok((words, language))
}

fn extract_limits(audio_secs: f64) -> Limits {
    Limits {
        timeout: Duration::from_secs(120 + (audio_secs * 2.0) as u64),
        max_stdout: 1 << 20,
    }
}

impl WhisperCpp {
    /// Arguments of every run: the model, and one JSON segment per word.
    fn model_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["-m".into(), self.model_path.clone().into()];
        // `-mc 0`: no text context carried between 30 s windows, which is what lets a
        // hallucinated line repeat for minutes over noise; `-sns`: no non-speech tokens.
        for a in [
            "-l",
            &self.language,
            "-ml",
            "1",
            "-sow",
            "-ojf",
            "-np",
            "-mc",
            "0",
            "-sns",
            "-t",
        ] {
            args.push(a.into());
        }
        args.push(self.threads.to_string().into());
        args
    }

    /// Arguments of `hear`: all `wavs` in one run, which loads the model once and gives the
    /// same result as separate runs; each file gets its own `<wav>.json`. No voice activity
    /// detection: it cuts quiet words out of every pass, and those are what is being checked.
    fn hear_args(&self, wavs: &[&Path]) -> Vec<OsString> {
        let mut args = self.model_args();
        args.push("-bs".into());
        args.push(HEAR_BEAM.into());
        for w in wavs {
            args.push("-f".into());
            args.push(w.as_os_str().to_os_string());
        }
        args
    }

    /// Run whisper.cpp under the machine-wide lock. The time limit starts with the run, not
    /// with the wait for other runs.
    fn run_model(
        &self,
        args: &[OsString],
        audio_secs: f64,
        cancel: &CancelToken,
        what: &str,
    ) -> Result<(), MediaError> {
        let lock = ModelLock::acquire(self.lock.as_deref(), cancel)?;
        let (_, fin) = process::run_holding(
            &self.binary,
            args,
            Limits {
                timeout: Duration::from_secs(300 + (audio_secs * 10.0) as u64),
                max_stdout: 64 << 20,
            },
            cancel,
            &lock,
        )?;
        process::check(&fin, what)
    }
}

impl Transcriber for WhisperCpp {
    fn model(&self) -> &str {
        &self.model
    }

    fn key(&self) -> &str {
        &self.key
    }

    fn describe(&self) -> String {
        let mb = std::fs::metadata(&self.model_path)
            .map(|m| m.len() as f64 / 1e6)
            .unwrap_or(0.0);
        format!(
            "{} at {} (model {}, {mb:.1} MB, language {})",
            self.model,
            self.binary.display(),
            self.model_path.display(),
            self.language
        )
    }

    fn transcribe(
        &self,
        path: &Path,
        entries: Option<&Entries>,
        regions: &[(Time, Time)],
        cancel: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        let mut transcript = Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: self.model.clone(),
            language: None,
            regions: regions.to_vec(),
            words: Vec::new(),
        };
        if regions.is_empty() {
            return Ok(transcript);
        }
        let speech: f64 = regions
            .iter()
            .map(|(a, b)| b.saturating_sub(*a).as_secs_f64())
            .sum();
        let dir = TempDir::new("whisper")?;
        let wav = dir.path().join("speech.wav");
        // Progress: the model's run says nothing while it works; its share is a guess.
        let steps = cancel.progress().steps(&[
            ("extracting speech", speech * EXTRACT_COST),
            ("transcribing", speech * MODEL_COST),
        ]);
        let (_, fin) = process::run_counted(
            &self.ffmpeg,
            &extract_args(path, entries, regions, &wav),
            extract_limits(speech),
            &cancel.reporting(steps[0].clone()),
            Count::Micros((speech * 1e6) as i64),
        )?;
        steps[1].start();
        process::check(&fin, "speech audio extraction")?;
        let prefix = dir.path().join("words");
        let mut args = self.model_args();
        if let Some(v) = &self.vad {
            args.push("--vad".into());
            args.push("-vm".into());
            args.push(v.clone().into());
        }
        args.push("-f".into());
        args.push(wav.into());
        args.push("-of".into());
        args.push(prefix.clone().into());
        self.run_model(&args, speech, cancel, "whisper.cpp transcription")?;
        let (words, language) = read_words(&prefix.with_extension("json"))?;
        transcript.language = language;
        let words: Vec<Word> = words
            .into_iter()
            .map(|w| {
                let start = map_back(regions, Time::from_millis(w.from_ms));
                let end = map_back(regions, Time::from_millis(w.to_ms)).max(start);
                Word {
                    start,
                    end,
                    text: w.text,
                    conf: w.conf,
                }
            })
            .collect();
        (transcript.words, transcript.dropped) =
            cinecut_model::transcript::drop_hallucinations(words);
        Ok(transcript)
    }

    fn hear(
        &self,
        path: &Path,
        entries: Option<&Entries>,
        from: Time,
        to: Time,
        duration: Time,
        cancel: &CancelToken,
    ) -> Result<Vec<Pass>, MediaError> {
        let dir = TempDir::new("hear")?;
        let passes: Vec<(Listen, PathBuf)> = listens(from, to, duration)?
            .into_iter()
            .enumerate()
            .map(|(i, l)| (l, dir.path().join(format!("pass{i}.wav"))))
            .collect();
        let audio: f64 = passes
            .iter()
            .map(|(l, _)| l.to.saturating_sub(l.from).as_secs_f64())
            .sum();
        let (_, fin) = process::run(
            &self.ffmpeg,
            &listen_args(path, entries, &passes),
            extract_limits(audio),
            cancel,
        )?;
        process::check(&fin, "speech audio extraction")?;
        let mut audible: Vec<&Path> = Vec::new();
        for (_, wav) in &passes {
            if has_sound(wav)? {
                audible.push(wav);
            }
        }
        if !audible.is_empty() {
            let args = self.hear_args(&audible);
            self.run_model(&args, audio, cancel, "whisper.cpp speech check")?;
        }
        passes
            .iter()
            .map(|(l, wav)| {
                let (words, dropped) = if audible.contains(&wav.as_path()) {
                    pass_words(read_words(&wav.with_extension("wav.json"))?.0, l, from, to)
                } else {
                    (Vec::new(), 0)
                };
                Ok(Pass {
                    name: l.name.clone(),
                    words,
                    dropped,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Output of whisper.cpp 1.9.6 (`ggml-tiny.en.bin`, `-ml 1 -sow -ojf`) for synthetic
    /// speech, trimmed to the fields Cinecut reads plus a few it ignores.
    const REAL: &str = r#"{"systeminfo":"WHISPER : CPU","model":{"type":"tiny","multilingual":false},
"params":{"model":"ggml-tiny.en.bin","language":"en","translate":false},"result":{"language":"en"},
"transcription":[
{"timestamps":{"from":"00:00:00,000","to":"00:00:00,160"},"offsets":{"from":0,"to":160},"text":"","tokens":[{"text":"[_BEG_]","offsets":{"from":0,"to":0},"id":50363,"p":0.978762,"t_dtw":-1}]},
{"timestamps":{"from":"00:00:00,160","to":"00:00:00,220"},"offsets":{"from":160,"to":220},"text":" The","tokens":[{"text":" The","offsets":{"from":160,"to":220},"id":383,"p":0.874886,"t_dtw":-1}]},
{"timestamps":{"from":"00:00:00,220","to":"00:00:00,590"},"offsets":{"from":220,"to":590},"text":" quick","tokens":[{"text":" quick","id":2068,"p":0.662109,"t_dtw":-1}]},
{"offsets":{"from":2370,"to":2950},"text":" dog,","tokens":[{"text":" dog","p":0.98},{"text":",","p":0.92}]},
{"offsets":{"from":2950,"to":3000},"text":".","tokens":[{"text":".","p":0.5}]},
{"offsets":{"from":3740,"to":4240},"text":" video.","tokens":[{"text":" video","p":0.97},{"text":".","p":0.59},{"text":"[_TT_300]","p":0.19}]}
]}"#;

    #[test]
    fn parses_real_whisper_output() {
        let (words, lang) = parse_whisper_json(REAL).unwrap();
        assert_eq!(lang.as_deref(), Some("en"));
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["The", "quick", "dog,.", "video."]);
        assert_eq!((words[0].from_ms, words[0].to_ms), (160, 220));
        assert_eq!(
            words[2].to_ms, 3000,
            "punctuation extends the previous word"
        );
        let conf = |i: usize| words[i].conf.unwrap();
        assert!((conf(0) - 0.874886).abs() < 1e-6);
        assert!((conf(2) - 0.95).abs() < 1e-6, "mean of the word's tokens");
        assert!((conf(3) - 0.78).abs() < 1e-6, "special tokens do not count");
        assert!(parse_whisper_json("{}").is_err());
        assert!(parse_whisper_json("not json").is_err());
    }

    #[test]
    fn extraction_joins_regions_at_16k_mono() {
        let s = |x: &str| Time::parse_secs(x).unwrap();
        let args = extract_args(
            Path::new("/m/a.mp4"),
            None,
            &[(s("1.8"), s("9.2")), (s("11.8"), s("18.7"))],
            Path::new("/tmp/x/speech.wav"),
        );
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(joined.contains(&"file:/m/a.mp4".to_string()));
        let g = &joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        // Placed by its timestamps, so that each region is as long as it says (D61).
        assert!(g.starts_with("[0:a:0]aresample=async=1:first_pts=0,atrim=start=1.800000000:end=9.200000000,asetpts=PTS-STARTPTS[s0];[0:a:0]aresample=async=1:first_pts=0,atrim=start=11.800000000:end=18.700000000"), "{g}");
        assert!(g.ends_with("[s0][s1]concat=n=2:v=0:a=1,aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono[speech]"), "{g}");
        assert_eq!(joined.last().unwrap(), "/tmp/x/speech.wav");
    }

    fn s(x: &str) -> Time {
        Time::parse_secs(x).unwrap()
    }

    #[test]
    fn six_passes_with_context_inside_the_source() {
        let l = listens(s("29.4"), s("32.8"), s("70")).unwrap();
        let names: Vec<&str> = l.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "raw +0.3s",
                "denoised +0.3s",
                "speech band +0.3s",
                "raw +2.5s",
                "denoised +2.5s",
                "speech band +2.5s"
            ]
        );
        assert_eq!((l[0].from, l[0].to), (s("29.1"), s("33.1")));
        assert_eq!((l[5].from, l[5].to), (s("26.9"), s("35.3")));
        // At the edges of the source, and a range that runs past its end.
        let l = listens(s("0.1"), s("3"), s("4")).unwrap();
        assert_eq!((l[0].from, l[0].to), (Time::ZERO, s("3.3")));
        assert_eq!((l[3].from, l[3].to), (Time::ZERO, s("4")));
        assert_eq!(listens(s("3"), s("9"), s("4")).unwrap()[0].to, s("4"));
        for (a, b) in [("2", "2"), ("3", "2"), ("4", "5")] {
            assert!(listens(s(a), s(b), s("4")).is_err(), "{a}..{b}");
        }
    }

    #[test]
    fn all_sounds_are_cut_in_one_decode() {
        let passes: Vec<(Listen, PathBuf)> = listens(s("29.4"), s("32.8"), s("70"))
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(i, l)| (l, PathBuf::from(format!("/t/pass{i}.wav"))))
            .collect();
        let args: Vec<String> = listen_args(Path::new("/m/-a.mp4"), None, &passes)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let i = args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(args[i - 4..i], ["-ss", "26.900000000", "-t", "8.400000000"]);
        assert_eq!(args[i + 1], "file:/m/-a.mp4");
        let g = &args[i + 3];
        assert!(g.starts_with("[0:a:0]aresample=async=1:first_pts=0,apad=whole_dur=8.400000000,asetpts=N/SR/TB,asplit=6[s0][s1][s2][s3][s4][s5];[s0]atrim=start=2.200000000:end=6.200000000,asetpts=PTS-STARTPTS,anull,aresample=16000,"), "{g}");
        assert!(g.contains("[s4]atrim=start=0.000000000:end=8.400000000,asetpts=PTS-STARTPTS,highpass=f=120,lowpass=f=7000,afftdn=nr=12:nf=-30,loudnorm=I=-16,aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono[p4]"), "{g}");
        assert_eq!(args.iter().filter(|a| *a == "-map").count(), 6);
        assert_eq!(args.last().unwrap(), "/t/pass5.wav");
    }

    #[test]
    fn pass_words_are_in_source_time() {
        let w = |from_ms, to_ms, text: &str| RawWord {
            from_ms,
            to_ms,
            text: text.into(),
            conf: None,
        };
        let l = &listens(s("29.4"), s("32.8"), s("70")).unwrap()[0];
        let (words, dropped) = pass_words(
            vec![w(500, 900, "Бегать"), w(3900, 5000, "неплохо.")],
            l,
            s("29.4"),
            s("32.8"),
        );
        assert_eq!(dropped, 0);
        assert_eq!((words[0].start, words[0].end), (s("29.6"), s("30")));
        assert_eq!((words[1].start, words[1].end), (s("33"), s("33.1")));
        let credits = vec![
            w(0, 500, "Субтитры"),
            w(500, 900, "делал"),
            w(900, 1500, "DimaTorzok"),
        ];
        let (words, dropped) = pass_words(credits.clone(), l, s("29.1"), s("32.8"));
        assert!(words.is_empty());
        assert_eq!(dropped, 3);
        // Only what was dropped inside the range counts (29.1..30.6 is before it).
        assert_eq!(pass_words(credits, l, s("31"), s("32.8")), (vec![], 0));
        // The label goes as a whole, its long first word too.
        let music = vec![w(0, 3000, "ИНТРИГУЮЩАЯ"), w(3000, 3600, "МУЗЫКА")];
        assert_eq!(pass_words(music, l, s("29.4"), s("32.8")), (vec![], 2));
    }

    #[test]
    fn samples_are_found_by_walking_the_chunks() {
        let chunk = |id: &[u8], body: &[u8]| {
            let mut c = [id, &(body.len() as u32).to_le_bytes(), body].concat();
            c.resize(c.len() + body.len() % 2, 0);
            c
        };
        let file = |samples: &[u8]| {
            let list = chunk(b"LIST", b"INFOINAM big data talk.");
            let body = [
                b"WAVE".to_vec(),
                chunk(b"fmt ", &[1; 16]),
                list,
                chunk(b"data", samples),
            ];
            chunk(b"RIFF", &body.concat())
        };
        assert_eq!(wav_samples(&file(&[0; 8])), Some(&[0u8; 8][..]));
        assert_eq!(wav_samples(&file(&[0, 7])), Some(&[0u8, 7][..]));
        assert_eq!(wav_samples(b"RIFF....WAVEfmt "), None);
        assert_eq!(wav_samples(b"data"), None);
        let dir = TempDir::new("wav").unwrap();
        let path = dir.path().join("a.wav");
        for (samples, sound) in [([0u8; 4], false), ([0, 0, 1, 0], true)] {
            std::fs::write(&path, file(&samples)).unwrap();
            assert_eq!(has_sound(&path).unwrap(), sound);
        }
        std::fs::write(&path, b"").unwrap();
        assert!(has_sound(&path).is_err());
    }

    #[test]
    fn repeats_and_long_words_stay_whatever_the_context() {
        let w = |from_ms, to_ms, text: &str| RawWord {
            from_ms,
            to_ms,
            text: text.into(),
            conf: None,
        };
        let l = &listens(s("10"), s("14"), s("70")).unwrap();
        let (narrow, wide) = (&l[0], &l[3]); // from 9.7 s and from 7.5 s
        let texts = |(words, dropped): (Vec<Word>, usize)| {
            let t: Vec<String> = words.into_iter().map(|w| w.text).collect();
            (t.join(" "), dropped)
        };
        let raw = vec![
            w(300, 700, "да,"),
            w(800, 1100, "да"),
            w(1200, 4000, "ладно"),
        ];
        assert_eq!(
            texts(pass_words(raw, narrow, s("10"), s("14"))),
            ("да, да ладно".into(), 0)
        );
        // The wide pass also hears a "да" before the range, and stretches the last word.
        let raw = vec![
            w(1500, 1900, "Да."),
            w(2500, 2900, "да,"),
            w(3000, 3300, "да"),
            w(3400, 6500, "ладно"),
        ];
        assert_eq!(
            texts(pass_words(raw, wide, s("10"), s("14"))),
            ("Да. да, да ладно".into(), 0)
        );
        // Credits go to the end of their sentence, wherever they stand.
        let raw = vec![
            w(2600, 2800, "Да."),
            w(2800, 3000, "Редактор"),
            w(3000, 3200, "субтитров"),
            w(3200, 3300, "А.Семкин"),
            w(3300, 3500, "Корректор"),
            w(3500, 3700, "А.Егорова"),
        ];
        assert_eq!(
            texts(pass_words(raw, wide, s("10"), s("14"))),
            ("Да.".into(), 5)
        );
        let raw = vec![w(2600, 2800, "DimaTorzok."), w(2800, 3000, "Пошли")];
        assert_eq!(
            texts(pass_words(raw, wide, s("10"), s("14"))),
            ("Пошли".into(), 1)
        );
    }

    #[test]
    fn sound_labels_are_not_words() {
        let left = |text: &str| {
            let words = text
                .split(' ')
                .map(|t| Word {
                    start: Time::ZERO,
                    end: Time::ZERO,
                    text: t.into(),
                    conf: None,
                })
                .collect();
            let kept = drop_sound_labels(words);
            let texts: Vec<&str> = kept.iter().map(|w| w.text.as_str()).collect();
            texts.join(" ")
        };
        for (text, want) in [
            ("[музыка]", ""),
            ("Да. (громкий смех). Пошли", "Да. Пошли"),
            ("-*music* Hello", "Hello"),
            ("* музыка * Да", "Да"),
            ("ИНТРИГУЮЩАЯ МУЗЫКА", ""),
            ("Привет. МУЗЫКА Пока.", "Привет. Пока."),
            ("АПЛОДИСМЕНТЫ!", ""),
        ] {
            assert_eq!(left(text), want, "{text}");
        }
        for speech in [
            "Включи, музыка хорошая.",
            "Музыка играет",
            "что РМК проводит",
            "Я НЕ СЛЫШУ ГДЕ МУЗЫКА",
            "МУЗЫКА ГРОМКАЯ СЛИШКОМ",
            "(незакрытая скобка и дальше обычная речь идёт",
            "2 * 2",
        ] {
            assert_eq!(left(speech), speech);
        }
    }

    /// A stub `whisper-cli` that answers like the real one: `<wav>.json` for every `-f`.
    #[cfg(unix)]
    fn stub(dir: &Path) -> Option<WhisperCpp> {
        use std::os::unix::fs::PermissionsExt;
        let Some(ffmpeg) = find_tool("ffmpeg", "CINECUT_FFMPEG") else {
            assert!(
                std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_none(),
                "no ffmpeg"
            );
            eprintln!("SKIPPED: ffmpeg not found");
            return None;
        };
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "whisper.cpp version: 0.0-stub"; exit 0; fi
echo "$@" >> "$0.args"
while [ $# -gt 0 ]; do
  if [ "$1" = -f ]; then
    cp "$2" "$0.$(basename "$2")"
    echo '{"transcription":[{"offsets":{"from":100,"to":300},"text":" word"}]}' > "$2.json"
    shift
  fi
  shift
done
"#;
        let bin = dir.join("whisper-cli");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Linux refuses to run a file that is open for writing, and another test that starts a
        // process in this moment holds it open until that process runs its own program.
        while (std::process::Command::new(&bin).arg("--version").output())
            .is_err_and(|e| e.kind() == std::io::ErrorKind::ExecutableFileBusy)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let model = dir.join("ggml-stub.bin");
        std::fs::write(&model, b"stub").unwrap();
        std::fs::write(dir.join("ggml-silero-stub.bin"), b"stub").unwrap();
        let w = WhisperCpp::new(bin, model, ffmpeg, "ru").unwrap();
        Some(w.with_lock(dir.join("whisper.lock")))
    }

    #[cfg(unix)]
    #[test]
    fn hear_runs_the_model_once_over_real_cuts() {
        let dir = TempDir::new("hear-stub").unwrap();
        let Some(w) = stub(dir.path()) else { return };
        // Sound from 2 s to 5 s in a container that starts at 0 (the picture starts first).
        let src = dir.path().join("late.mkv");
        let args: Vec<OsString> = "-loglevel error -y -f lavfi -i color=s=64x64:d=12 -itsoffset 2 -f lavfi -i sine=f=300:sample_rate=48000:d=3 -map 0:v -map 1:a -metadata title=big_data_talk -c:v mpeg4 -c:a pcm_s16le"
            .split(' ')
            .map(OsString::from)
            .chain([src.clone().into_os_string()])
            .collect();
        let none = CancelToken::new();
        let (_, fin) = process::run(&w.ffmpeg, &args, Limits::secs(60), &none).unwrap();
        process::check(&fin, "test media").unwrap();

        let passes = w
            .hear(&src, None, s("1.5"), s("3"), s("12"), &none)
            .unwrap();
        assert_eq!(passes.len(), 6);
        let start = |i: usize| passes[i].words[0].start;
        assert_eq!((start(0), start(5)), (s("1.3"), s("0.1")));
        let log = std::fs::read_to_string(dir.path().join("whisper-cli.args")).unwrap();
        assert_eq!(log.lines().count(), 1, "one run: {log}");
        assert_eq!(log.matches("-f ").count(), 6, "{log}");
        assert!(
            log.contains("-l ru -ml 1 -sow -ojf") && log.contains("-bs 8"),
            "{log}"
        );
        assert!(!log.contains("--vad"), "{log}");

        // The raw narrow cut is 1.2..3.3 s: 0.8 s of silence before the late sound.
        let wav = std::fs::read(dir.path().join("whisper-cli.pass0.wav")).unwrap();
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<i16> = wav[data..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        let secs = |n: usize| n as f64 / 16000.0;
        assert!(
            (secs(samples.len()) - 2.1).abs() < 0.05,
            "{}",
            secs(samples.len())
        );
        let onset = samples.iter().position(|v| v.abs() > 500).unwrap();
        assert!((secs(onset) - 0.8).abs() < 0.05, "{}", secs(onset));

        // After the sound has ended there is nothing to recognise in the narrow cuts.
        let passes = w.hear(&src, None, s("6"), s("7"), s("12"), &none).unwrap();
        assert!(passes[..3].iter().all(|p| p.words.is_empty()));
        assert!(passes[3..].iter().all(|p| p.words.len() == 1));

        // No sound even with the wide context: the model is not asked.
        let passes = w.hear(&src, None, s("9"), s("10"), s("12"), &none).unwrap();
        assert_eq!(passes.len(), 6);
        assert!(passes.iter().all(|p| p.words.is_empty()));
        let log = std::fs::read_to_string(dir.path().join("whisper-cli.args")).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");

        let cancelled = CancelToken::new();
        cancelled.cancel();
        let r = w.hear(&src, None, s("1.5"), s("3"), s("12"), &cancelled);
        assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
    }

    /// The real model on real footage, compared by eye:
    /// `CINECUT_HEAR="<file> <from> <to> <duration>" cargo test ... -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a whisper.cpp model and CINECUT_HEAR"]
    fn hear_with_the_real_model() {
        let spec = std::env::var("CINECUT_HEAR").unwrap();
        let v: Vec<&str> = spec.rsplitn(4, ' ').collect();
        let ffmpeg = find_tool("ffmpeg", "CINECUT_FFMPEG").unwrap();
        let w = WhisperCpp::from_env(&ffmpeg).unwrap();
        let t0 = std::time::Instant::now();
        let passes = w
            .hear(
                Path::new(v[3]),
                None,
                s(v[2]),
                s(v[1]),
                s(v[0]),
                &CancelToken::new(),
            )
            .unwrap();
        println!("{:.1} s", t0.elapsed().as_secs_f64());
        for p in &passes {
            let text: Vec<&str> = p.words.iter().map(|w| w.text.as_str()).collect();
            let from = p.words.first().map_or(0.0, |w| w.start.as_secs_f64());
            let (name, dropped) = (&p.name, p.dropped);
            println!(
                "{name:<18} {from:6.2} | {} | dropped {dropped}",
                text.join(" ")
            );
            for w in &p.words {
                let (a, b) = (w.start.as_secs_f64(), w.end.as_secs_f64());
                println!("  word|{name}|{a:.2}|{b:.2}|{}", w.text);
            }
        }
        for slot in cinecut_model::hearing::agree(&passes, s(v[2]), s(v[1])) {
            println!(
                "slot| {:.2}-{:.2} {:?} {}/{} {:?}",
                slot.start.as_secs_f64(),
                slot.end.as_secs_f64(),
                slot.confirmed,
                slot.agreed,
                slot.heard,
                slot.variants
            );
        }
    }

    /// Mono samples of a 16 kHz WAV file that `listen_args` or `extract_args` wrote.
    fn wav16(file: &Path) -> Vec<f32> {
        let bytes = std::fs::read(file).unwrap();
        (wav_samples(&bytes).unwrap().as_chunks::<2>().0.iter())
            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
            .collect()
    }

    /// The lag (in samples) at which `reference` (which starts `max` samples early) matches
    /// `got` best, and how well (normalized correlation).
    fn lag(got: &[f32], reference: &[f32], max: usize) -> (i64, f64) {
        let energy = |x: &[f32]| x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        let mut best = (0i64, f64::MIN);
        for l in 0..=2 * max {
            let r = &reference[l..l + got.len()];
            let dot: f64 = (got.iter().zip(r))
                .map(|(a, b)| f64::from(*a) * f64::from(*b))
                .sum();
            let c = dot / (energy(got) * energy(r)).sqrt().max(1e-12);
            if c > best.1 {
                best = (l as i64 - max as i64, c);
            }
        }
        best
    }

    /// Sound for speech late in sources that FFmpeg reads from far before the time asked for
    /// (D57): MPEG-PS from its start, MPEG-TS with a single key frame from that frame. Every pass
    /// of `hear` and every region of a transcription starts at its sample, as the source decoded
    /// from its beginning has it.
    #[test]
    fn speech_sound_late_in_sources_read_from_far_before_starts_at_its_sample() {
        let Some(b) = crate::backend::Backend::detect().ok() else {
            assert!(std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_none());
            return;
        };
        let dir = std::env::temp_dir().join(format!("cinecut-speech-at-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let noise = "anoisesrc=d=42:c=pink:r=48000:a=0.25:seed=7";
        let one_key = ["-g", "2000", "-keyint_min", "2000", "-sc_threshold", "0"];
        let files: [(&str, &str, Vec<&str>); 2] = [
            (
                "ps.mpg",
                "mpeg",
                vec!["-c:v", "mpeg2video", "-c:a", "mp2", "-f", "mpeg"],
            ),
            (
                "gop.ts",
                "mpegts",
                [&["-c:v", "libx264"][..], &one_key[..], &["-c:a", "aac"][..]].concat(),
            ),
        ];
        let mut bad = Vec::new();
        for (file, container, opts) in files {
            let path = dir.join(file);
            let st = std::process::Command::new(&b.ffmpeg)
                .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
                .args(["color=s=64x36:r=25:d=42", "-f", "lavfi", "-i", noise])
                .args(opts)
                .args(["-threads", "2", "-t", "42"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(st.success());
            let size = std::fs::metadata(&path).unwrap().len();
            let e = entry::scan(&b, &path, container, size, &CancelToken::new()).unwrap();
            // The source from `at` (microseconds of source time) on, 50 ms early.
            let source = |at: i64| -> Vec<f32> {
                let from = (e.start + at - 50_000) as f64 / 1e6;
                let out = std::process::Command::new(&b.ffmpeg)
                    .args(["-nostdin", "-loglevel", "error", "-copyts", "-i"])
                    .arg(&path)
                    .args(["-map", "0:a:0", "-af", &format!("atrim=start={from:.6}")])
                    .args(["-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1"])
                    .output()
                    .unwrap();
                (out.stdout.as_chunks::<4>().0.iter())
                    .map(|b| f32::from_le_bytes(*b))
                    .take(2_400)
                    .collect()
            };
            // 50 ms from 10 ms into `wav` from sample `from` on, which holds the source from
            // `at` on.
            let mut check = |what: &str, wav: &[f32], from: usize, at: i64| {
                let got = &wav[from + 160..from + 960];
                let (l, c) = lag(got, &source(at + 10_000), 800);
                if l != 0 || c < 0.9 {
                    bad.push(format!(
                        "{file} {what}: {l} samples from where it belongs (correlation {c:.3})"
                    ));
                }
            };
            let passes: Vec<(Listen, PathBuf)> = listens(s("30"), s("31"), s("42"))
                .unwrap()
                .into_iter()
                .enumerate()
                .map(|(i, l)| (l, dir.join(format!("{file}-pass{i}.wav"))))
                .collect();
            let st = std::process::Command::new(&b.ffmpeg)
                .args(listen_args(&path, Some(&e), &passes))
                .status()
                .unwrap();
            assert!(st.success());
            // The passes of the sound itself, from 29.7 s and 27.5 s.
            for i in [0, 3] {
                let at = crate::entry::micros(passes[i].0.from);
                check(&passes[i].0.name, &wav16(&passes[i].1), 0, at);
            }
            let wav = dir.join(format!("{file}-speech.wav"));
            let regions = [(s("12"), s("13")), (s("36"), s("37"))];
            let st = std::process::Command::new(&b.ffmpeg)
                .args(extract_args(&path, Some(&e), &regions, &wav))
                .status()
                .unwrap();
            assert!(st.success());
            let joined = wav16(&wav);
            check("region at 12 s", &joined, 0, 12_000_000);
            check("region at 36 s", &joined, 16_000, 36_000_000);
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Footage whose sound starts 0.6 s after its picture: a region that begins before the sound
    /// is as long as it says, so the words of every region map back to where they are heard
    /// (D61). Read from its first sample, the regions were 0.6 s short and what followed early.
    #[test]
    fn regions_of_sound_that_starts_late_keep_their_length() {
        let Some(b) = crate::backend::Backend::detect().ok() else {
            assert!(std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_none());
            return;
        };
        let dir = std::env::temp_dir().join(format!("cinecut-late-regions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("late.mp4");
        // Beeps of 0.1 s at 1, 2, 3 and 4 s of the footage.
        let beeps =
            "aevalsrc='0.5*sin(2*PI*1000*t)*lt(mod(t+0.6,1),0.1)*gte(t+0.6,1)':s=48000:d=5.4";
        let st = std::process::Command::new(&b.ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args([
                "-i",
                "color=s=64x36:r=25:d=6",
                "-itsoffset",
                "0.6",
                "-f",
                "lavfi",
            ])
            .args([
                "-i",
                beeps,
                "-map",
                "0:v",
                "-map",
                "1:a",
                // Frames pass as they are: no muxer evens out where the streams start.
                "-fps_mode",
                "passthrough",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(st.success());
        let wav = dir.join("speech.wav");
        let regions = [(s("0"), s("2.5")), (s("3.5"), s("4.5"))];
        let st = std::process::Command::new(&b.ffmpeg)
            .args(extract_args(&path, None, &regions, &wav))
            .status()
            .unwrap();
        assert!(st.success());
        let joined = wav16(&wav);
        let mut onsets = Vec::new();
        let mut last = -16_000i64;
        for (i, v) in joined.iter().enumerate() {
            if v.abs() > 0.2 {
                if i as i64 - last > 8000 {
                    onsets.push(i as i64);
                }
                last = i as i64;
            }
        }
        // 1 and 2 s in the first region; 4 s, half a second into the second, which begins at 2.5 s.
        let want = [16_000i64, 32_000, 48_000];
        assert_eq!(onsets.len(), want.len(), "{onsets:?}");
        for (got, want) in onsets.iter().zip(want) {
            assert!(
                (got - want).abs() <= 80,
                "beep at sample {got}, not {want}: {onsets:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
