//! cinecut-engine: the single engine API shared by the CLI and the MCP server.
//!
//! An `Engine` owns one project session (transactional history), the filesystem policy, the
//! media backend and the analysis cache. Its operations — `eval`, `inspect`, `watch`, `tx`,
//! `export` — return a `Reply`: compact text for the agent, optional images (actual pixels),
//! and structured JSON. Interfaces only translate arguments and replies.

pub mod cache;
mod duck;
pub mod follow;
pub mod fs;
pub mod fx;
pub mod fx_lint;
pub mod hearing;
pub mod history;
pub mod host;
mod level;
mod light;
pub mod lint;
pub mod proxy;
pub mod speech;
pub mod watch;

use cache::Cache;
use cinecut_media::render::{self, Profile, RenderReport};
use cinecut_media::{Backend, CancelToken, Transcriber, VersionCheck, WhisperCpp};
use cinecut_model::entry::{Clock, Entries};
use cinecut_model::project::{Asset, Item, PlacedKind, Project};
use cinecut_model::time::Time;
use cinecut_model::validate::{self, Diagnostic, Severity};
use cinecut_model::{Session, plan};
use fs::FsPolicy;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use watch::WatchReq;

/// An image produced for the agent (already encoded).
#[derive(Debug, Clone)]
pub struct ImageOut {
    pub mime: &'static str,
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub ok: bool,
    pub text: String,
    pub images: Vec<ImageOut>,
    pub data: Value,
}

impl Reply {
    pub fn ok(text: impl Into<String>) -> Reply {
        Reply {
            ok: true,
            text: text.into(),
            images: Vec::new(),
            data: Value::Null,
        }
    }

    pub fn err(text: impl Into<String>) -> Reply {
        Reply {
            ok: false,
            text: text.into(),
            images: Vec::new(),
            data: Value::Null,
        }
    }

    pub fn with_data(mut self, data: Value) -> Reply {
        self.data = data;
        self
    }
}

pub struct Config {
    pub fs: FsPolicy,
    pub cache_dir: PathBuf,
    /// Project file to open/create and autosave to after every change.
    pub project: Option<PathBuf>,
    /// Directory relative paths resolve against when no project file is bound.
    pub base_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EvalOpts {
    #[serde(default = "yes")]
    pub strict: bool,
    /// Render a preview of the new state and attach a contact sheet of it.
    #[serde(default)]
    pub preview: bool,
    /// The script builds the whole edit: it runs on the project with its edit cleared
    /// (`Project::without_edit`), so nothing from earlier runs survives.
    #[serde(default)]
    pub replace: bool,
}

fn yes() -> bool {
    true
}

impl Default for EvalOpts {
    fn default() -> Self {
        EvalOpts {
            strict: true,
            preview: false,
            replace: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectReq {
    /// status | assets | asset | timeline | clips | annotations | effects | lint | spec | doctor
    pub q: Option<String>,
    pub id: Option<String>,
    pub tag: Option<String>,
    pub text: Option<String>,
    pub topic: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// Source range for `transcript` queries.
    pub from: Option<Value>,
    pub to: Option<Value>,
    /// `transcript` with `from` and `to`: recognise the range several times and say which words
    /// hold up.
    #[serde(default)]
    pub verify: bool,
    /// Run structural/audio analysis for `asset` queries when it is missing.
    #[serde(default)]
    pub analyze: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExportReq {
    /// final | preview | project
    pub kind: Option<String>,
    pub out: Option<String>,
    pub from: Option<Value>,
    pub to: Option<Value>,
}

#[derive(Debug, Clone)]
struct Artifact {
    path: PathBuf,
    content_id: String,
    rev: u64,
    /// Fingerprint of the file as it was written (`probe::fingerprint`): a file at `path` that
    /// no longer has it is no longer this render.
    fingerprint: Option<String>,
    renderer: Renderer,
    report: Option<RenderReport>,
}

/// The versions of what makes a render: both are raised when the same project gives another
/// picture or sound (a fix), so an older render may not show what this build would.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
struct Renderer {
    /// `render::RENDER_VERSION`.
    #[serde(default)]
    render: u32,
    /// `cinecut_effects::RENDERER_VERSION`, for films with drawings and effects.
    #[serde(default)]
    drawings: u32,
}

impl Renderer {
    const NOW: Renderer = Renderer {
        render: render::RENDER_VERSION,
        drawings: cinecut_effects::RENDERER_VERSION,
    };

    /// Whether what it made of `p` may differ from what this build makes of it.
    fn is_older(self, p: &Project) -> bool {
        self.render < Self::NOW.render
            || (self.drawings < Self::NOW.drawings && p.clips.values().any(|c| p.is_painted(c)))
    }
}

impl Artifact {
    /// A render of the state `content_id` (revision `rev`) written to `path`, fingerprinted now.
    fn written(path: &Path, content_id: String, rev: u64, report: Option<RenderReport>) -> Self {
        Artifact {
            path: path.to_path_buf(),
            content_id,
            rev,
            fingerprint: cinecut_media::probe::fingerprint(path).ok(),
            renderer: Renderer::NOW,
            report,
        }
    }

    fn file_name(&self) -> String {
        (self.path.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Whether the file is still the one written, checked on the disk now: `Err` says what
    /// happened to it.
    fn still_there(&self) -> Result<(), &'static str> {
        // Only a regular file is read: reading a pipe or a device put there might never end.
        if self.path.exists() && !self.path.is_file() {
            return Err("changed after it was written");
        }
        match cinecut_media::probe::fingerprint(&self.path) {
            Ok(now) if Some(&now) == self.fingerprint.as_ref() => Ok(()),
            Ok(_) => Err("changed after it was written"),
            Err(_) => Err("is gone"),
        }
    }
}

pub struct Engine {
    fs: FsPolicy,
    cache: Cache,
    backend: Option<Backend>,
    backend_err: String,
    session: Session,
    project_path: Option<PathBuf>,
    base_dir: PathBuf,
    preview: Option<Artifact>,
    export: Option<Artifact>,
    transcriber: Option<Arc<dyn Transcriber>>,
    transcriber_err: String,
    /// Size cap of the history kept next to the project file.
    history_cap: u64,
    /// FFmpeg inputs per render run; longer timelines render in parts.
    render_inputs: usize,
    /// Size cap of the preview part cache (`PART_CACHE_BYTES` unless a test lowers it).
    part_cache_bytes: u64,
    /// Size cap of the final part cache (`FINAL_CACHE_BYTES`; 0: finals in one piece, uncached).
    final_cache_bytes: u64,
    /// Size cap of the previews folder (`PREVIEW_CACHE_BYTES` unless a test lowers it).
    preview_cache_bytes: u64,
    /// Room the painted pictures of one part may take at once (`MAX_PAINTED_BYTES` unless a
    /// test lowers it); longer parts are split.
    painted_part_bytes: u64,
    /// Fonts and pictures of drawings and effects, kept between calls.
    shelf: fx::Shelf,
    /// Effect definitions compiled once.
    compiled: fx::Compiled,
    /// Answers of the lint of drawings and effects, kept between calls.
    fx_lint: fx_lint::Answers,
    /// Where to start reading the sources FFmpeg does not seek exactly, by fingerprint (D57):
    /// learnt from their packets once, kept here (shared with snapshots) and in the cache.
    entries: Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<Entries>>>>,
    /// The clocks of the video of sources (by fingerprint) and of their proxies (by path), D58:
    /// learnt once, kept here (shared with snapshots) and in the cache.
    clocks: Arc<std::sync::Mutex<std::collections::HashMap<String, Clock>>>,
    /// The diagnostics of the last render that lint stopped (`render_to`), for the reply.
    stopped: Option<Vec<Diagnostic>>,
}

const PROJECT_EXTS: &[&str] = &["cinecut", "json"];
/// Sample-peak ceiling of loudness-normalized renders.
pub const PEAK_LIMIT_DB: f64 = -1.0;
/// The share of an export with drawings or effects that the check of flashes takes before the
/// render (measured, D64).
const FLASH_CHECK: f64 = 0.02;
/// Shares of an analysis, per second of footage: decoding the picture and the sound.
const ANALYZE_PICTURE: f64 = 0.02;
pub(crate) const ANALYZE_SOUND: f64 = 0.002;
/// Inputs per FFmpeg run by default. Every input's video decoder runs about one thread per
/// core (FFmpeg caps automatic decoder threads at 16) plus a few for demuxing and filters, and
/// a macOS process gets at most 4096 threads: measured 15.3 threads per 4K HEVC input on 12
/// cores (3051 threads at 200 inputs), and 4K sources failed with `pthread_create()` at about
/// 170 inputs when sound was decoded in the same run. Half that budget leaves room for the
/// encoder, the filter graph and overlays.
fn default_render_inputs() -> usize {
    let cores = std::thread::available_parallelism()
        .map_or(8, |n| n.get())
        .min(16);
    (2048 / (cores + 4)).clamp(24, plan::MAX_RENDER_INPUTS)
}

/// FFmpeg failures that mean the run was too big for the machine, not that the edit is wrong.
fn out_of_resources(err: &str) -> bool {
    [
        "pthread_create",
        "Resource temporarily unavailable",
        "Cannot allocate memory",
        "Out of memory",
    ]
    .iter()
    .any(|m| err.contains(m))
}

/// The cache key of transcripts and hearings of `a` made with model key `key`. A source FFmpeg
/// does not seek exactly is read as its entries say (D57); what was heard of it before may be
/// timed by where reading landed, so it has keys of its own, new again where its reading changed
/// again (Ogg and MPEG-TS, `entry::reading`).
pub(crate) fn speech_key(key: &str, a: &Asset) -> String {
    match cinecut_media::entry::reading(&a.media.container) {
        n if n > 0 && a.is_footage() => format!("{key}-e{n}"),
        _ => key.to_string(),
    }
}

/// `sound_key` of sound that starts more than a millisecond after its container.
pub(crate) const LATE_SOUND: &str = "-s1";

/// The cache key of transcripts of `a` made with model key `key`; `sound` is its `sound_key`.
/// Hearings keep `speech_key`: what they hear was always placed by its timestamps.
pub(crate) fn transcript_key(key: &str, a: &Asset, sound: &str) -> String {
    format!("{}{sound}", speech_key(key, a))
}

/// The key of a source's sound analysis and transcript besides its fingerprint, from how far
/// after its container's start its sound starts (`sound_after`). Both count from the container's
/// start; those made before counted from the sound's first sample, which is the same where it
/// starts with its container (FFmpeg places it so within a millisecond), so they are kept there
/// and made again elsewhere (D61). Not known: what is kept is used, as before.
pub(crate) fn sound_key(after: Option<Time>) -> &'static str {
    match after {
        Some(t) if t.0.abs() > Time::from_millis(1).0 => LATE_SOUND,
        _ => "",
    }
}

/// How far after its container's start `a`'s sound starts: kept in the cache under the
/// fingerprint, learnt the first time it is needed, from its entries where it is read through
/// them (D57), otherwise with one ffprobe call. `None` for a drawing, a source without sound and
/// one whose start cannot be learnt now (no backend, the file is gone).
pub(crate) fn sound_after(
    backend: Option<&Backend>,
    cache: &Cache,
    a: &Asset,
    cancel: &CancelToken,
) -> Option<Time> {
    if !a.is_footage() || a.media.audio.is_none() {
        return None;
    }
    if let Some(t) = cache.sound(&a.fingerprint) {
        return Some(t);
    }
    let path = Path::new(&a.path);
    let us = if cinecut_media::entry::needed(&a.media.container) {
        let e = match cache.entries(&a.fingerprint) {
            Some(e) => e,
            None => {
                let (c, size) = (&a.media.container, a.media.size_bytes);
                let e = cinecut_media::entry::scan(backend?, path, c, size, cancel).ok()?;
                let _ = cache.put_entries(&a.fingerprint, &e);
                e
            }
        };
        // FFmpeg counts from the container's start a stream whose start it does not know.
        e.audio.map_or(0, |s| s - e.start)
    } else {
        cinecut_media::entry::sound_start(backend?, path, cancel)
            .ok()?
            .unwrap_or(0)
    };
    let after = Time((us as i128 * cinecut_model::time::FLICKS as i128 / 1_000_000) as i64);
    // Without the cache it is learnt again next time.
    let _ = cache.put_sound(&a.fingerprint, after);
    Some(after)
}

/// The key of a source's picture analysis besides its fingerprint. Analysis counted the times
/// of a source whose container starts after 0, or whose start FFmpeg corrects, from the wrong
/// point; those sources are analysed again (D57).
/// Where to start reading footage `a` that FFmpeg does not seek exactly (D57): from the cache,
/// or learnt from its packets and kept there.
pub(crate) fn learn_entries(
    backend: Option<&Backend>,
    backend_err: &str,
    cache: &Cache,
    a: &Asset,
    cancel: &CancelToken,
) -> Result<Entries, String> {
    if let Some(e) = cache.entries(&a.fingerprint) {
        return Ok(e);
    }
    let backend = backend.ok_or_else(|| format!("media backend unavailable: {backend_err}"))?;
    let e = cinecut_media::entry::scan(
        backend,
        Path::new(&a.path),
        &a.media.container,
        a.media.size_bytes,
        cancel,
    )
    .map_err(|e| format!("cannot read the packets of '{}': {e}", a.id))?;
    // Without the cache it is learnt again next time.
    let _ = cache.put_entries(&a.fingerprint, &e);
    Ok(e)
}

/// The clock of footage `a`'s video (D58): from its `entries` when it has them (they hold it),
/// from the cache, or learnt from its first video stream and kept there.
pub(crate) fn learn_clock(
    backend: Option<&Backend>,
    backend_err: &str,
    cache: &Cache,
    a: &Asset,
    entries: Option<&Entries>,
    cancel: &CancelToken,
) -> Result<Clock, String> {
    let held = entries.and_then(|e| e.tb.map(|tb| Clock { tb, start: e.start }));
    if let Some(c) = held.or_else(|| cache.clock(&a.fingerprint, None)) {
        return Ok(c);
    }
    let backend = backend.ok_or_else(|| format!("media backend unavailable: {backend_err}"))?;
    let c = cinecut_media::entry::clock(backend, Path::new(&a.path), cancel)
        .map_err(|e| format!("cannot read the time base of '{}': {e}", a.id))?
        .ok_or_else(|| format!("cannot read the time base of '{}': it has no video", a.id))?;
    // Without the cache it is learnt again next time.
    let _ = cache.put_clock(&a.fingerprint, None, &c);
    Ok(c)
}

pub(crate) fn analysis_key(a: &Asset) -> &'static str {
    if a.is_footage()
        && (a.media.start != Time::ZERO || cinecut_media::entry::needed(&a.media.container))
    {
        "-e1"
    } else {
        ""
    }
}

/// Size of the prepared pictures (`<cache>/stills`) above which the least recently used are
/// removed.
pub const STILL_CACHE_BYTES: u64 = 2 << 30;

/// The size of the copy of a picture of `upright` size for step `step` of a film of `frame`
/// (`plan::STILL_STEPS`): the picture covering `STILL_STEPS[step - 1]` times the frame, never
/// larger than the picture itself nor than `limits::STILL_PIXELS`.
pub(crate) fn still_size(upright: (u32, u32), frame: (u32, u32), step: u8) -> (u32, u32) {
    let (pw, ph) = (f64::from(upright.0.max(1)), f64::from(upright.1.max(1)));
    let cover = (f64::from(frame.0) / pw).max(f64::from(frame.1) / ph);
    let k = plan::STILL_STEPS
        .get(usize::from(step.max(1)) - 1)
        .copied()
        .unwrap_or(2.0);
    let cap = (cinecut_effects::limits::STILL_PIXELS as f64 / (pw * ph)).sqrt();
    let f = (cover * k).min(cap).min(1.0);
    let w = ((pw * f).ceil() as u32).clamp(1, upright.0.max(1));
    let h = ((ph * f).ceil() as u32).clamp(1, upright.1.max(1));
    (w, h)
}

/// Pictures prepared side by side: reading a 24 MP photo takes 90 to 240 MB of memory (a 48 MP
/// one up to 460 MB, an AVIF 550 MB) and 0.2 to 0.5 s (measured, D62).
const STILL_WORKERS: usize = 3;

/// The copy of picture `a` that renders of a film of frame size `frame` read at step `step`
/// (`plan::still_step`): upright, in sRGB, covering `STILL_STEPS[step - 1]` times the frame,
/// never larger than the picture itself (`still_size`); prepared once and kept in the cache.
fn still_of(
    cache: &cache::Cache,
    backend: Result<&Backend, String>,
    a: &Asset,
    frame: (u32, u32),
    step: u8,
    cancel: &CancelToken,
) -> Result<plan::PreparedStill, String> {
    let pic = (a.picture.as_ref()).ok_or_else(|| format!("'{}' is not a picture", a.id))?;
    let within = still_size((pic.width, pic.height), frame, step);
    let file = cache.still_file(&a.fingerprint, within)?;
    let size = match png_size(&file) {
        Some(size) => {
            cache::touch(&file);
            size
        }
        None => {
            let path = Path::new(&a.path);
            let info = cinecut_media::still::prepare(backend?, path, Some(within), &file, cancel)
                .map_err(|e| format!("cannot prepare the picture '{}': {e}", a.id))?;
            (info.width, info.height)
        }
    };
    Ok(plan::PreparedStill {
        file,
        size,
        upright: (pic.width, pic.height),
        alpha: pic.alpha,
    })
}

/// A copy of a picture a render reads (D62): its path, its step, its asset, and what preparing
/// it costs (`render::cost::estimate_still`; 0 when it is in the cache).
type StillJob<'p> = (String, u8, &'p Asset, f64);

/// `f` of every item of `items`, on at most `workers` threads, taking them in order. The first
/// error in the order of `items` is the answer; after an error or a cancel no item is started.
fn in_pool<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    cancel: &CancelToken,
    f: impl Fn(&T) -> Result<R, String> + Sync,
) -> Result<Vec<R>, String> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (next, failed) = (AtomicUsize::new(0), AtomicBool::new(false));
    let mut done: Vec<Option<Result<R, String>>> = (0..items.len()).map(|_| None).collect();
    std::thread::scope(|s| {
        let work = || {
            let mut got = Vec::new();
            while !failed.load(Ordering::Relaxed) && !cancel.is_cancelled() {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                let r = f(item);
                if r.is_err() {
                    failed.store(true, Ordering::Relaxed);
                }
                got.push((i, r));
            }
            got
        };
        let handles: Vec<_> = (0..workers.clamp(1, items.len().max(1)))
            .map(|_| s.spawn(work))
            .collect();
        for h in handles {
            match h.join() {
                Ok(got) => {
                    for (i, r) in got {
                        done[i] = Some(r);
                    }
                }
                Err(_) => failed.store(true, Ordering::Relaxed),
            }
        }
    });
    let mut out = Vec::with_capacity(items.len());
    for r in done {
        match r {
            Some(Ok(v)) => out.push(v),
            Some(Err(e)) => return Err(e),
            None if cancel.is_cancelled() => {
                return Err(cinecut_media::MediaError::Cancelled.to_string());
            }
            None => return Err("a preparation of pictures stopped".into()),
        }
    }
    Ok(out)
}

/// Width and height of the PNG file at `path`, from its header; `None` when there is none.
fn png_size(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut head = [0u8; 24];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head[..8] != b"\x89PNG\r\n\x1a\n" || &head[12..16] != b"IHDR" {
        return None;
    }
    let be = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    Some((be(16), be(20))).filter(|&(w, h)| w > 0 && h > 0)
}

/// Size of the preview part cache (`<cache>/parts`) above which the least recently used parts
/// are removed.
pub const PART_CACHE_BYTES: u64 = 2 << 30;

/// Size of the final part cache (`<cache>/finals`) above which the least recently used parts
/// are removed (D74).
pub const FINAL_CACHE_BYTES: u64 = 4 << 30;

/// Size of the previews folder (`<cache>/previews`) above which the least recently used previews
/// are removed: never one of the current state, nor one used within the last hour.
pub const PREVIEW_CACHE_BYTES: u64 = 2 << 30;

impl Engine {
    pub fn new(cfg: Config) -> Result<Engine, String> {
        let (backend, backend_err) = match Backend::detect() {
            Ok(b) => (Some(b), String::new()),
            Err(e) => (None, e.to_string()),
        };
        let version = backend
            .as_ref()
            .map(|b| b.caps.version.clone())
            .unwrap_or_default();
        let cache = Cache::new(cfg.cache_dir.clone(), &version);
        let (transcriber, transcriber_err): (Option<Arc<dyn Transcriber>>, String) = match &backend
        {
            Some(b) => match WhisperCpp::from_env(&b.ffmpeg) {
                Ok(w) => (Some(Arc::new(w)), String::new()),
                Err(e) => (None, e),
            },
            None => (None, "needs FFmpeg".into()),
        };
        let mut base_dir = cfg.base_dir.canonicalize().unwrap_or(cfg.base_dir.clone());
        let mut project = Project::new("Untitled");
        let mut project_path = None;
        let mut opened = false;
        if let Some(p) = &cfg.project {
            let path = cfg
                .fs
                .output(&base_dir, &p.to_string_lossy(), PROJECT_EXTS, &[])?;
            if path.is_file() {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read project '{}': {e}", path.display()))?;
                project = Project::from_json(&text)?;
                opened = true;
            } else {
                project.name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or(project.name);
            }
            if let Some(dir) = path.parent() {
                base_dir = dir.to_path_buf();
            }
            project_path = Some(path);
        }
        let shelf = match &backend {
            Some(b) => fx::Shelf::with_pictures(b.clone(), cache.clone()),
            None => fx::Shelf::new(),
        };
        let mut engine = Engine {
            fs: cfg.fs,
            cache,
            backend,
            backend_err,
            session: {
                let rev = project.saved_rev;
                Session::with_rev(project, rev)
            },
            project_path,
            base_dir,
            preview: None,
            export: None,
            transcriber,
            transcriber_err,
            history_cap: history::HISTORY_MAX_BYTES,
            render_inputs: default_render_inputs(),
            part_cache_bytes: PART_CACHE_BYTES,
            final_cache_bytes: FINAL_CACHE_BYTES,
            preview_cache_bytes: PREVIEW_CACHE_BYTES,
            painted_part_bytes: cinecut_media::painted::MAX_PAINTED_BYTES,
            shelf,
            compiled: fx::Compiled::default(),
            fx_lint: fx_lint::Answers::default(),
            entries: Default::default(),
            clocks: Default::default(),
            stopped: None,
        };
        if opened {
            // `tx status` shows what came back (undo/redo depth, checkpoints).
            let _ = engine.load_history();
            engine.load_export();
        }
        Ok(engine)
    }

    pub fn project(&self) -> &Project {
        self.session.project()
    }

    pub fn rev(&self) -> u64 {
        self.session.rev()
    }

    pub fn backend(&self) -> Option<&Backend> {
        self.backend.as_ref()
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    pub fn fs(&self) -> &FsPolicy {
        &self.fs
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    fn need_backend(&self) -> Result<&Backend, String> {
        self.backend
            .as_ref()
            .ok_or_else(|| format!("media backend unavailable: {}", self.backend_err))
    }

    /// A copy for read-only work on another thread while this engine runs a request. `inspect`
    /// and `watch` of anything but the timeline (`effect:NAME` too) on the copy answer exactly as
    /// this engine would, as long as its project does not change meanwhile — `export`,
    /// `inspect` and `watch` never change it; `eval` and `tx` do. Both may write the shared
    /// cache (atomically). Whatever the copy itself changes is discarded with it. Cheap: the
    /// project and its history are shared snapshots.
    pub fn snapshot(&self) -> Engine {
        Engine {
            fs: self.fs.clone(),
            cache: self.cache.clone(),
            backend: self.backend.clone(),
            backend_err: self.backend_err.clone(),
            session: self.session.clone(),
            project_path: self.project_path.clone(),
            base_dir: self.base_dir.clone(),
            preview: self.preview.clone(),
            export: self.export.clone(),
            transcriber: self.transcriber.clone(),
            transcriber_err: self.transcriber_err.clone(),
            history_cap: self.history_cap,
            render_inputs: self.render_inputs,
            part_cache_bytes: self.part_cache_bytes,
            final_cache_bytes: self.final_cache_bytes,
            preview_cache_bytes: self.preview_cache_bytes,
            painted_part_bytes: self.painted_part_bytes,
            shelf: self.shelf.clone(),
            compiled: self.compiled.clone(),
            fx_lint: self.fx_lint.clone(),
            entries: Arc::clone(&self.entries),
            clocks: Arc::clone(&self.clocks),
            stopped: None,
        }
    }

    /// Inputs per FFmpeg run before a render is split into parts (tests lower it).
    pub fn set_render_input_limit(&mut self, inputs: usize) {
        self.render_inputs = inputs.max(1);
    }

    /// Size cap of the preview part cache, above which the least recently used parts are
    /// removed (tests lower it).
    pub fn set_part_cache_limit(&mut self, bytes: u64) {
        self.part_cache_bytes = bytes;
    }

    /// Size cap of the final part cache, above which the least recently used parts are removed;
    /// 0 renders finals in one piece without it, as before 0.11.0.
    pub fn set_final_cache_limit(&mut self, bytes: u64) {
        self.final_cache_bytes = bytes;
    }

    /// Size cap of the previews folder, above which the least recently used previews are removed
    /// (tests lower it).
    pub fn set_preview_cache_limit(&mut self, bytes: u64) {
        self.preview_cache_bytes = bytes;
    }

    /// Room the painted pictures of one render part may take at once, above which a render is
    /// split into more parts (tests lower it).
    pub fn set_painted_part_limit(&mut self, bytes: u64) {
        self.painted_part_bytes = bytes;
    }

    /// The plans of a render: the whole range and its parts (one part when it fits one run,
    /// and, for the pictures of `painted`, when its painted pictures fit the room for them),
    /// with ducking beds given their volume keys.
    fn plans(
        &self,
        p: &Project,
        range: Option<(i64, i64)>,
        cached: bool,
        limit: usize,
        painted: Option<Profile>,
        cancel: &CancelToken,
    ) -> Result<(plan::RenderPlan, Vec<plan::RenderPlan>), String> {
        let joined = |d: Vec<Diagnostic>| {
            d.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let whole = plan::plan(p, range).map_err(joined)?;
        // Cached renders (previews, finals) are cut into content-defined parts so that unchanged
        // parts keep their plans across edits.
        let room = |pl: &plan::RenderPlan| match painted {
            Some(profile) => {
                cinecut_media::painted::painted_bytes(pl, profile) <= self.painted_part_bytes
            }
            None => true,
        };
        let ranges = if cached {
            plan::cache_parts_within(p, range, limit, &room)
        } else {
            plan::parts_within(p, range, limit, &room)
        }
        .map_err(joined)?;
        let parts = if ranges.len() == 1 {
            vec![whole.clone()]
        } else {
            ranges
                .iter()
                .map(|&r| plan::plan(p, Some(r)))
                .collect::<Result<Vec<_>, _>>()
                .map_err(joined)?
        };
        let (mut whole, mut parts) = (whole, parts);
        let mut all: Vec<&mut plan::RenderPlan> = vec![&mut whole];
        all.extend(parts.iter_mut());
        for plan in all.iter_mut() {
            self.give_sources(p, plan, cancel)?;
        }
        // Levels first: ducking works on the bed's level.
        self.apply_levels(p, &mut all, cancel)?;
        self.apply_ducking(p, &mut all, cancel)?;
        Ok((whole, parts))
    }

    /// Where to start reading `a` when FFmpeg does not seek its container exactly (D57), learnt
    /// from its packets the first time (`cinecut_media::entry::scan`); `None` when it does.
    pub(crate) fn entries_of(
        &self,
        a: &Asset,
        cancel: &CancelToken,
    ) -> Result<Option<Arc<Entries>>, String> {
        if !a.is_footage() || !cinecut_media::entry::needed(&a.media.container) {
            return Ok(None);
        }
        let known = (self.entries.lock().unwrap_or_else(|p| p.into_inner()))
            .get(&a.fingerprint)
            .cloned();
        if let Some(e) = known {
            return Ok(Some(e));
        }
        let e = Arc::new(learn_entries(
            self.backend.as_ref(),
            &self.backend_err,
            &self.cache,
            a,
            cancel,
        )?);
        (self.entries.lock().unwrap_or_else(|p| p.into_inner()))
            .insert(a.fingerprint.clone(), Arc::clone(&e));
        Ok(Some(e))
    }

    /// The clock of `a`'s video (D58), learnt the first time: from its entries when FFmpeg does
    /// not seek it exactly (they hold it), otherwise from its first video stream. `None` for a
    /// drawing and a source without video. One that cannot be learnt fails what needs it: its
    /// frames would be timed by a time base not known.
    pub(crate) fn clock_of(
        &self,
        a: &Asset,
        cancel: &CancelToken,
    ) -> Result<Option<Clock>, String> {
        if !a.is_footage() || a.media.video.is_none() {
            return Ok(None);
        }
        let known = (self.clocks.lock().unwrap_or_else(|p| p.into_inner()))
            .get(&a.fingerprint)
            .copied();
        if let Some(c) = known {
            return Ok(Some(c));
        }
        let entries = self.entries_of(a, cancel)?;
        let c = learn_clock(
            self.backend.as_ref(),
            &self.backend_err,
            &self.cache,
            a,
            entries.as_deref(),
            cancel,
        )?;
        (self.clocks.lock().unwrap_or_else(|p| p.into_inner())).insert(a.fingerprint.clone(), c);
        Ok(Some(c))
    }

    /// Give `plan` what it needs to read its sources exactly: the entries of those FFmpeg does
    /// not seek exactly (D57), the clocks of those whose time base is coarse (D58).
    pub(crate) fn give_sources(
        &self,
        p: &Project,
        plan: &mut plan::RenderPlan,
        cancel: &CancelToken,
    ) -> Result<(), String> {
        let paths: Vec<String> = plan.sources().into_iter().map(String::from).collect();
        let pictures: Vec<String> = (plan.picture_sources().into_iter())
            .map(String::from)
            .collect();
        for path in paths {
            let Some(a) = p.assets.values().find(|a| a.path == path) else {
                continue;
            };
            if a.is_picture() {
                continue;
            }
            if let Some(e) = self.entries_of(a, cancel)? {
                plan.entries.insert(path.clone(), e);
            }
            if pictures.contains(&path)
                && let Some(c) = self.clock_of(a, cancel)?.filter(Clock::coarse)
            {
                plan.clocks.insert(path, c);
            }
        }
        let quiet = cancel.reporting(cinecut_media::process::Progress::default());
        self.give_lights(p, plan, &quiet)?;
        // Copies are prepared first in a call that reports them (`prepare_stills_first`); one
        // made here is not reported, as it has no room in the call's progress.
        let jobs = self.still_jobs(p, plan);
        let copies = self.prepare_stills(p, &jobs, &quiet)?;
        for ((path, step, _, _), st) in jobs.iter().zip(copies) {
            plan.stills.insert(plan::still_key(path, *step), st);
        }
        Ok(())
    }

    /// The copies of pictures `plan` reads (`plan::still_uses`), in its order.
    fn still_jobs<'p>(&self, p: &'p Project, plan: &plan::RenderPlan) -> Vec<StillJob<'p>> {
        let frame = (p.settings.width, p.settings.height);
        (plan.still_uses().into_iter())
            .filter_map(|(path, step)| {
                let a = (p.assets.values()).find(|a| a.path == path && a.is_picture())?;
                let pic = a.picture.as_ref()?;
                let within = still_size((pic.width, pic.height), frame, step);
                let cached = (self.cache.still_file(&a.fingerprint, within).ok())
                    .is_some_and(|f| png_size(&f).is_some());
                let cost = match cached {
                    true => 0.0,
                    false => cinecut_media::render::cost::estimate_still(
                        &pic.kind,
                        (pic.width, pic.height),
                    ),
                };
                Some((path.to_string(), step, a, cost))
            })
            .collect()
    }

    /// The copies of `jobs` (`still_jobs`), from the cache or prepared into it side by side
    /// (`in_pool`), in their order. With a listener, those to prepare are the stage "preparing
    /// pictures" of `cancel`'s progress, which moves with each finished copy by its cost (D64).
    fn prepare_stills(
        &self,
        p: &Project,
        jobs: &[StillJob],
        cancel: &CancelToken,
    ) -> Result<Vec<plan::PreparedStill>, String> {
        let frame = (p.settings.width, p.settings.height);
        let total: f64 = jobs.iter().map(|j| j.3).sum();
        let progress = cancel.progress().named("preparing pictures");
        if total > 0.0 {
            progress.start();
        }
        let done = std::sync::Mutex::new(0.0);
        let (cache, backend) = (&self.cache, self.need_backend());
        let copies = in_pool(jobs, STILL_WORKERS, cancel, |(_, step, a, cost)| {
            let copy = still_of(cache, backend.clone(), a, frame, *step, cancel)?;
            if *cost > 0.0 {
                let mut d = done.lock().unwrap_or_else(|p| p.into_inner());
                *d += cost;
                progress.at(*d / total);
            }
            Ok(copy)
        })?;
        if total > 0.0 {
            cache.trim_stills(STILL_CACHE_BYTES);
        }
        Ok(copies)
    }

    /// Prepares the copies of pictures `plan` reads that are not in the cache and measures the
    /// flicker it takes out where that is not known yet, as the first steps of `cancel`'s progress, weighed against `rest`, what the rest of the call costs in the
    /// unit of `render::cost` (D64). The token for the rest of the call; nothing to prepare,
    /// nothing reported.
    pub(crate) fn prepare_stills_first(
        &self,
        p: &Project,
        plan: &plan::RenderPlan,
        rest: f64,
        cancel: &CancelToken,
    ) -> Result<CancelToken, String> {
        let jobs = self.still_jobs(p, plan);
        let cost: f64 = jobs.iter().map(|j| j.3).sum();
        let lights = self.light_jobs(p, plan);
        let light: f64 = lights.iter().map(|j| j.1).sum();
        if cost + light <= 0.0 {
            return Ok(cancel.clone());
        }
        let steps = cancel.progress().steps(&[
            ("measuring flicker", light),
            ("preparing pictures", cost),
            ("", rest),
        ]);
        self.measure_lights(&lights, &cancel.reporting(steps[0].clone()))?;
        if cost > 0.0 {
            self.prepare_stills(p, &jobs, &cancel.reporting(steps[1].clone()))?;
        }
        Ok(cancel.reporting(steps[2].clone()))
    }

    /// `prepare_stills_first` for a render of `range` of `p`, the rest of the call `times` the
    /// render's estimate.
    fn prepare_stills_for(
        &self,
        p: &Project,
        range: Option<(i64, i64)>,
        profile: Profile,
        times: f64,
        cancel: &CancelToken,
    ) -> Result<CancelToken, String> {
        match plan::plan(p, range) {
            Ok(whole) => {
                let rest = times * cinecut_media::render::cost::estimate_all(&whole, profile);
                self.prepare_stills_first(p, &whole, rest, cancel)
            }
            // The render says what is wrong with it.
            Err(_) => Ok(cancel.clone()),
        }
    }

    /// Lint as eval shows it: flashes are judged only by `inspect q=lint` and exports.
    fn lint_now(&mut self, p: &Project) -> Vec<Diagnostic> {
        self.lint_full(p)
    }

    fn saved_json(&self) -> String {
        let mut p = (**self.session.project()).clone();
        p.saved_rev = self.rev();
        p.to_json()
    }

    fn autosave(&self) -> Option<String> {
        let path = self.project_path.as_ref()?;
        match fs::write_atomic(path, self.saved_json().as_bytes()) {
            Ok(()) => None,
            Err(e) => Some(format!("WARN autosave failed: {e}")),
        }
    }

    // ---------------------------------------------------------------- eval

    /// `eval` of a script file (inside the allowed roots), so a long script is not sent
    /// through every call.
    /// Probes the footage a script names in `load("...")` side by side before it runs, so that
    /// its loads find them kept. A probe is mostly the start of FFprobe (about 55 ms of the
    /// 57 ms of a probe on an M2 Pro, P14.5) and the language loads one file after another: 1,000
    /// sources took 99 s. Only footage not kept already, inside the roots; whatever fails is
    /// left for the script to meet, with its own message.
    fn probe_ahead(&self, code: &str, cancel: &CancelToken) {
        use cinecut_lang::lexer::Tok;
        let Some(backend) = self.backend.as_ref() else {
            return;
        };
        let Ok(tokens) = cinecut_lang::lexer::tokenize(code) else {
            return;
        };
        let mut paths = std::collections::BTreeSet::new();
        for w in tokens.windows(3) {
            if let (Tok::Ident(f), Tok::LParen, Tok::Str(name)) = (&w[0].tok, &w[1].tok, &w[2].tok)
                && f == "load"
                && let Ok(p) = self.fs.input(&self.base_dir, name)
                && !cinecut_media::still::is_still(&p)
                && self.cache.probe_get(&p).is_none()
            {
                paths.insert(p);
            }
        }
        if paths.len() < 2 {
            return;
        }
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        let threads = std::thread::available_parallelism()
            .map_or(2, |n| n.get() / 2)
            .clamp(2, 8);
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(paths.len()) {
                s.spawn(|| {
                    loop {
                        let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if k >= paths.len() || cancel.is_cancelled() {
                            break;
                        }
                        let _ =
                            host::import_path(Some(backend), "", &self.cache, &paths[k], cancel);
                    }
                });
            }
        });
    }

    pub fn eval_file(&mut self, path: &str, opts: &EvalOpts, cancel: &CancelToken) -> Reply {
        let file = match self.fs.input(&self.base_dir, path) {
            Ok(f) => f,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        match std::fs::metadata(&file) {
            Ok(m) if m.len() > 4 << 20 => {
                return Reply::err(format!("ERR '{path}' is larger than 4 MB"));
            }
            Err(e) => return Reply::err(format!("ERR cannot read '{path}': {e}")),
            _ => {}
        }
        match std::fs::read_to_string(&file) {
            Ok(code) => self.eval(&code, opts, cancel),
            Err(e) => Reply::err(format!("ERR cannot read '{path}': {e}")),
        }
    }

    pub fn eval(&mut self, code: &str, opts: &EvalOpts, cancel: &CancelToken) -> Reply {
        self.probe_ahead(code, cancel);
        let before = std::sync::Arc::clone(self.session.project());
        let base = if opts.replace {
            self.session.working_copy().without_edit()
        } else {
            self.session.working_copy()
        };
        let outcome = {
            let mut host = host::EngineHost {
                backend: self.backend.as_ref(),
                backend_err: &self.backend_err,
                fs: &self.fs,
                base: &self.base_dir,
                cache: &self.cache,
                cancel,
                transcript_key: self.transcriber.as_ref().map(|t| t.key()),
                shelf: &mut self.shelf,
                follows: &before.follows,
            };
            cinecut_lang::eval_source(&base, code, &mut host)
        };
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                return Reply::err(format!(
                    "ERR {e}\nrolled back: rev={} unchanged",
                    self.rev()
                ));
            }
        };
        let diags = self.lint_now(&outcome.project);
        if opts.strict && validate::has_errors(&diags) {
            let what = format!("invalid result; rolled back: rev={} unchanged", self.rev());
            return stopped_by_lint(&diags, &what, "");
        }
        let follows: Vec<Value> = (outcome.follows.iter())
            .filter_map(|n| (outcome.project.follows.get(n)).map(|f| follow::data(n, f)))
            .collect();
        let rev = self.rev();
        self.session.commit(outcome.project);
        self.sync_library(&before);
        let mut text = self.observe(&before, &outcome.notes, &diags);
        if let Some(w) = self.autosave() {
            text.push('\n');
            text.push_str(&w);
        }
        if self.rev() != rev
            && let Some(w) = self.persist_history()
        {
            text.push('\n');
            text.push_str(&w);
        }
        let mut reply = Reply::ok(text);
        if opts.preview && !self.project().main_track().items.is_empty() {
            let w = WatchReq {
                target: "timeline".into(),
                mode: Some("sheet".into()),
                n: Some(8),
                ..Default::default()
            };
            let r = self.watch(&w, cancel);
            reply.text.push_str("\n--- preview\n");
            reply.text.push_str(&r.text);
            reply.images.extend(r.images);
            if r.ok {
                reply.text.push_str(&format!("\n{}", self.sync_line()));
            } else {
                reply.ok = false;
                reply.data = r.data;
            }
        }
        let mut data = json!({ "rev": self.rev(), "content_id": self.project().content_id() });
        if let Some(d) = reply.data.get("diagnostics") {
            data["diagnostics"] = d.clone();
        }
        reply.data = data;
        if !follows.is_empty() {
            reply.data["follows"] = Value::Array(follows);
        }
        reply
    }

    /// Delta-first observation of the current state relative to `before`.
    fn observe(&self, before: &Project, notes: &[String], diags: &[Diagnostic]) -> String {
        let p = self.project();
        let fps = p.settings.fps;
        let layout = p.layout();
        let count = |f: fn(&PlacedKind) -> bool| layout.iter().filter(|x| f(&x.kind)).count();
        let clips = count(|k| matches!(k, PlacedKind::Clip { .. }));
        let gaps = count(|k| matches!(k, PlacedKind::Gap));
        let dissolves = count(|k| matches!(k, PlacedKind::Transition { .. }));
        let only_dissolves = layout.iter().all(|x| {
            !matches!(&x.kind, PlacedKind::Transition { kind, effect, .. } if *kind != cinecut_model::project::TransitionKind::Dissolve || effect.is_some())
        });
        let total = layout.last().map(|x| x.end()).unwrap_or(0);
        let music: String = audio_counts(p)
            .iter()
            .map(|(track, n)| format!("; {track}: {n} item{}", if *n == 1 { "" } else { "s" }))
            .collect();
        let titles = p.title_layout().len();
        let overlays: String = overlay_counts(p)
            .iter()
            .map(|(track, n)| format!("; {track}: {n} clip{}", if *n == 1 { "" } else { "s" }))
            .collect();
        let mut t = format!(
            "OK rev={} dur={} ({total}f @{fps}fps {}x{}) V1: {clips} clip{}{}{}{overlays}{music}{}{}",
            self.rev(),
            fps.frames_to_time(total).clock_short(),
            p.settings.width,
            p.settings.height,
            if clips == 1 { "" } else { "s" },
            if gaps > 0 {
                format!(", {gaps} gap{}", if gaps == 1 { "" } else { "s" })
            } else {
                String::new()
            },
            if dissolves > 0 {
                format!(
                    ", {dissolves} {}{}",
                    if only_dissolves {
                        "dissolve"
                    } else {
                        "transition"
                    },
                    if dissolves == 1 { "" } else { "s" }
                )
            } else {
                String::new()
            },
            if titles > 0 {
                format!("; T1: {titles} title{}", if titles == 1 { "" } else { "s" })
            } else {
                String::new()
            },
            match &p.subtitles {
                Some(st) => format!("; subtitles: {} cues", st.cues.len()),
                None => String::new(),
            } + &if p.markers.is_empty() {
                String::new()
            } else {
                format!(
                    "; {} marker{}",
                    p.markers.len(),
                    if p.markers.len() == 1 { "" } else { "s" }
                )
            }
        );
        let d = cinecut_model::diff::diff(before, p);
        if d.is_empty() {
            t.push_str("\ndiff: none");
        } else {
            t.push_str(&format!("\ndiff: {}", d.join(" ")));
        }
        if (d.iter().any(|x| x.ends_with("subtitles"))
            || (p.subtitles.is_some() && d.iter().any(|x| x == "~timeline")))
            && let Some(line) = subtitles_line(p)
        {
            t.push_str(&format!("\n{line}"));
        }
        if d.iter().any(|x| x == "~markers")
            && let Some(line) = markers_line(p)
        {
            t.push_str(&format!("\n{line}"));
        }
        for id in d.iter().filter_map(|x| x.strip_prefix('+')) {
            if let Some(a) = p.assets.get(id) {
                t.push_str(&format!("\n  {}", asset_line(a)));
            }
        }
        if d.iter().any(|x| {
            let id = x.trim_start_matches(['+', '~']);
            x == "~timeline"
                || p.clips.contains_key(id)
                || p.titles.contains_key(id)
                || p.sequences.contains_key(id)
        }) {
            let line: Vec<String> = layout
                .iter()
                .take(12)
                .map(|x| match &x.kind {
                    PlacedKind::Clip { clip, .. } => format!(
                        "{}{clip}[{}+{}f{}]",
                        seq_prefix(p, x.index),
                        fps.frames_to_time(x.start).clock_short(),
                        x.frames,
                        (p.clips.get(clip).map(v1_flags))
                            .filter(|f| !f.is_empty())
                            .map_or(String::new(), |f| format!(" {}", f.join(", ")))
                    ),
                    PlacedKind::Gap => format!("gap[{}f]", x.frames),
                    PlacedKind::Transition { kind, effect, .. } => format!(
                        "{}[{}f]",
                        effect.as_deref().map_or(kind.name(), |u| u.effect.as_str()),
                        x.frames
                    ),
                })
                .collect();
            if !line.is_empty() {
                t.push_str(&format!(
                    "\nV1: {}{}",
                    line.join(" "),
                    if layout.len() > 12 {
                        format!(" …(+{})", layout.len() - 12)
                    } else {
                        String::new()
                    }
                ));
            }
            for line in overlay_lines(p) {
                t.push_str(&format!("\n{line}"));
            }
            if let Some(a2) = audio_line(p) {
                t.push_str(&format!("\n{a2}"));
            }
            if let Some(t1) = title_line(p) {
                t.push_str(&format!("\n{t1}"));
            }
        }
        for n in notes {
            t.push_str(&format!("\n{n}"));
        }
        t.push_str(&format!("\nlint: {}", validate::summary(diags)));
        for d in diags
            .iter()
            .filter(|d| d.severity != Severity::Info)
            .take(4)
        {
            t.push_str(&format!("\n  {d}"));
        }
        let warn_more = diags
            .iter()
            .filter(|d| d.severity != Severity::Info)
            .count()
            .saturating_sub(4);
        if warn_more > 0 {
            t.push_str(&format!("\n  …{warn_more} more (inspect q=lint)"));
        }
        t.push_str(&format!("\n{}", self.sync_line()));
        t
    }

    /// `preview: … | export: …`: whether the last whole preview and export show the current
    /// state. Told from the disk every time, never from memory alone: a file deleted or replaced
    /// since is no render of anything, and a preview of this state in the cache is fresh
    /// whichever process made it. An export made by an older renderer is stale: a fix since may
    /// show in it.
    fn sync_line(&self) -> String {
        let cid = self.project().content_id();
        let there = |a: &Option<Artifact>| a.clone().filter(|a| a.still_there().is_ok());
        let preview = match there(&self.preview) {
            Some(a) if a.content_id == cid => format!("fresh ({})", a.file_name()),
            older => match self.cached_preview() {
                Some(name) => format!("fresh ({name})"),
                None => older.map_or_else(|| "none".into(), |a| format!("stale (rev {})", a.rev)),
            },
        };
        let export = match &self.export {
            None => "none".to_string(),
            Some(a) => match a.still_there() {
                Err(what) => format!("none ({} {what})", a.file_name()),
                Ok(()) if a.content_id == cid && a.renderer.is_older(self.project()) => format!(
                    "stale ({}, made before a fix of the renderer)",
                    a.file_name()
                ),
                Ok(()) if a.content_id == cid => format!("fresh ({})", a.file_name()),
                Ok(()) => format!("stale ({}, rev {})", a.file_name(), a.rev),
            },
        };
        format!("preview: {preview} | export: {export}")
    }

    /// The file name of a preview of the current state that is in the cache, if one is.
    fn cached_preview(&self) -> Option<String> {
        let path = self.cache.preview_file(&self.preview_key(None));
        path.is_file()
            .then(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .flatten()
    }

    // ---------------------------------------------------------------- tx

    pub fn tx(&mut self, action: &str, name: Option<&str>, path: Option<&str>) -> Reply {
        let before = std::sync::Arc::clone(self.session.project());
        let res: Result<String, String> = match action {
            "checkpoint" => {
                let n = name.unwrap_or("");
                self.session
                    .checkpoint(n)
                    .map(|_| format!("OK checkpoint '{n}' at rev={}", self.rev()))
            }
            "rollback" => self
                .session
                .rollback(name.unwrap_or(""))
                .map(|r| format!("OK rolled back to '{}' rev={r}", name.unwrap_or(""))),
            "undo" => self.session.undo().map(|r| format!("OK undo rev={r}")),
            "redo" => self.session.redo().map(|r| format!("OK redo rev={r}")),
            "save" => self.save(path),
            "open" => self.open(path),
            "new" => {
                let mut p = Project::new(name.unwrap_or("Untitled"));
                p.settings = self.project().settings.clone();
                self.session.commit(p);
                Ok(format!("OK new project rev={}", self.rev()))
            }
            "status" | "history" => {
                let (u, r) = self.session.depth();
                let cps: Vec<String> = self
                    .session
                    .checkpoints()
                    .into_iter()
                    .map(|(n, r)| format!("{n}@{r}"))
                    .collect();
                let mut t = format!(
                    "rev={} undo={u} redo={r} checkpoints: {}\nproject: {}\n{}\n{}",
                    self.rev(),
                    if cps.is_empty() {
                        "none".into()
                    } else {
                        cps.join(" ")
                    },
                    self.project_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "(unsaved, in memory)".into()),
                    self.history_line(),
                    self.sync_line()
                );
                if let Some(r) = self.export.as_ref().and_then(|a| a.report.as_ref()) {
                    t.push_str(&format!("\nlast export: {}", report_line(r)));
                }
                Ok(t)
            }
            other => Err(format!(
                "unknown tx action '{other}' (checkpoint, rollback, undo, redo, save, open, new, status)"
            )),
        };
        match res {
            Ok(mut t) => {
                let changed = !std::sync::Arc::ptr_eq(&before, self.session.project());
                if changed {
                    self.sync_library(&before);
                }
                if changed && !matches!(action, "save" | "open") {
                    let d = cinecut_model::diff::diff(&before, self.project());
                    if !d.is_empty() {
                        t.push_str(&format!("\ndiff: {}", d.join(" ")));
                    }
                    t.push_str(&format!("\n{}", self.sync_line()));
                    if let Some(w) = self.autosave() {
                        t.push_str(&format!("\n{w}"));
                    }
                }
                // The history changes with every action but status and open (which loads it).
                if !matches!(action, "status" | "history" | "open")
                    && let Some(w) = self.persist_history()
                {
                    t.push_str(&format!("\n{w}"));
                }
                Reply::ok(t).with_data(json!({ "rev": self.rev() }))
            }
            Err(e) => Reply::err(format!("ERR {e}")),
        }
    }

    /// The name this project's annotations carry in the library.
    fn library_key(&self) -> String {
        self.project_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("(unsaved) {}", self.project().name))
    }

    /// Mirror this project's annotations of every asset whose annotations changed since
    /// `before` into the library of that asset's fingerprint (deleted ones are removed).
    fn sync_library(&self, before: &Project) {
        let p = self.project();
        if before.annotations == p.annotations && before.assets == p.assets {
            return;
        }
        let key = self.library_key();
        fn notes_of<'p>(proj: &'p Project, asset: &str) -> Vec<&'p cinecut_model::Annotation> {
            proj.annotations
                .values()
                .filter(|n| n.asset == asset)
                .collect()
        }
        // Drawings are not files: other projects cannot share notes about them.
        for (id, a) in p.assets.iter().filter(|(_, a)| !a.is_drawn()) {
            if notes_of(before, id) == notes_of(p, id) && before.assets.get(id) == Some(a) {
                continue;
            }
            let mut lib = self.cache.notes(&a.fingerprint);
            let old = lib.clone();
            lib.retain(|n| n.project != key);
            lib.extend(notes_of(p, id).into_iter().map(|n| cache::LibraryNote {
                project: key.clone(),
                id: n.id.clone(),
                start: n.start,
                end: n.end,
                text: n.text.clone(),
                tags: n.tags.clone(),
                confidence: n.confidence,
                method: n.method.clone(),
                model: n.model.clone(),
                evidence: n.evidence.clone(),
            }));
            if lib != old {
                // The library is a convenience; a failed write never fails the edit.
                let _ = self.cache.put_notes(&a.fingerprint, &lib);
            }
        }
    }

    fn save(&mut self, path: Option<&str>) -> Result<String, String> {
        let target = match path {
            Some(p) => self.fs.output(&self.base_dir, p, PROJECT_EXTS, &[])?,
            None => self
                .project_path
                .clone()
                .ok_or("no project file bound; pass path=\"name.cinecut\"")?,
        };
        fs::write_atomic(&target, self.saved_json().as_bytes())?;
        if self.project_path.is_none() || path.is_some() {
            self.project_path = Some(target.clone());
            self.persist_export();
        }
        Ok(format!(
            "OK saved {} (rev={}); later changes autosave there",
            target.display(),
            self.rev()
        ))
    }

    fn open(&mut self, path: Option<&str>) -> Result<String, String> {
        let p = path.ok_or("open needs path=\"name.cinecut\"")?;
        let target = self.fs.input(&self.base_dir, p)?;
        let text = std::fs::read_to_string(&target).map_err(|e| e.to_string())?;
        let project = Project::from_json(&text)?;
        let rev = project.saved_rev.max(self.rev() + 1);
        self.session = Session::with_rev(project, rev);
        self.project_path = Some(target.clone());
        if let Some(dir) = target.parent() {
            self.base_dir = dir.to_path_buf();
        }
        self.preview = None;
        self.export = None;
        let restored = self.load_history();
        self.load_export();
        let opened = Arc::clone(self.session.project());
        let diags = self.lint_now(&opened);
        let mut t = format!(
            "OK opened {} rev={}\n{}\nlint: {}",
            target.display(),
            self.rev(),
            self.summary_line(),
            validate::summary(&diags)
        );
        if let Some(r) = restored {
            t.push_str(&format!("\n{r}"));
        }
        Ok(t)
    }

    fn summary_line(&self) -> String {
        let p = self.project();
        let music = p.audio_layout().len();
        let overlays = p.overlay_layout().len();
        let mut tracks = String::new();
        if overlays > 0 {
            tracks.push_str(&format!(", {overlays} on V2+"));
        }
        if music > 0 {
            tracks.push_str(&format!(", {music} on A2"));
        }
        let loud = p
            .settings
            .loudness
            .map(|l| format!(", loudness target {l} LUFS"))
            .unwrap_or_default();
        let drawn = p.assets.values().filter(|a| a.is_drawn()).count();
        let drawings = match drawn {
            0 => String::new(),
            1 => ", 1 drawing".into(),
            n => format!(", {n} drawings"),
        };
        let drawings = match p.assets.values().filter(|a| a.is_picture()).count() {
            0 => drawings,
            1 => format!(" (1 picture){drawings}"),
            n => format!(" ({n} pictures){drawings}"),
        };
        format!(
            "'{}' {}x{} @{}fps{loud}: {} assets{drawings}, {} clips, {} timeline items ({}){}, {} annotations",
            p.name,
            p.settings.width,
            p.settings.height,
            p.settings.fps,
            p.assets.len() - drawn,
            p.clips.len(),
            p.main_track().items.len(),
            p.duration().clock_short(),
            tracks,
            p.annotations.len()
        )
    }

    // ---------------------------------------------------------------- export

    fn frame_range(
        &self,
        from: &Option<Value>,
        to: &Option<Value>,
    ) -> Result<Option<(i64, i64)>, String> {
        let fps = self.project().settings.fps;
        let total = self.project().total_frames();
        let f = from.as_ref().map(|v| watch::time_arg(v, fps)).transpose()?;
        let t = to.as_ref().map(|v| watch::time_arg(v, fps)).transpose()?;
        Ok(match (f, t) {
            (None, None) => None,
            (a, b) => Some((
                a.map(|x| fps.frame_named(x)).unwrap_or(0),
                b.map(|x| fps.time_to_frames_round(x)).unwrap_or(total),
            )),
        })
    }

    pub fn export(&mut self, req: &ExportReq, cancel: &CancelToken) -> Reply {
        let kind = req.kind.as_deref().unwrap_or("final");
        if kind == "project" {
            return match self.save(req.out.as_deref()) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "subtitles" {
            return match self.export_subtitles(req) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "edl" {
            return match self.export_text(req, "edl", cinecut_model::edl::to_edl(self.project())) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "fcpxml" {
            return match self.export_text(
                req,
                "fcpxml",
                cinecut_model::fcpxml::to_fcpxml(self.project()),
            ) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        if kind == "otio" {
            return match self.export_otio(req) {
                Ok(t) => Reply::ok(t),
                Err(e) => Reply::err(format!("ERR {e}")),
            };
        }
        let profile = match kind {
            "final" => Profile::Final,
            "preview" => Profile::Preview,
            other => {
                return Reply::err(format!(
                    "ERR unknown export kind '{other}' (final, preview, project, subtitles, otio, edl, fcpxml)"
                ));
            }
        };
        let range = match self.frame_range(&req.from, &req.to) {
            Ok(r) => r,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let out = match req.out.as_deref() {
            Some(o) => {
                let protected: Vec<PathBuf> = self
                    .project()
                    .assets
                    .values()
                    .filter(|a| !a.is_drawn())
                    .map(|a| PathBuf::from(&a.path))
                    .collect();
                match self.fs.output(&self.base_dir, o, &["mp4"], &protected) {
                    Ok(p) => p,
                    Err(e) => return Reply::err(format!("ERR {e}")),
                }
            }
            None if profile == Profile::Preview => {
                match self.cache.preview_path(&self.preview_key(range)) {
                    Ok(p) => p,
                    Err(e) => return Reply::err(format!("ERR {e}")),
                }
            }
            None => return Reply::err("ERR export kind=final needs out=\"name.mp4\""),
        };
        // Flashes are judged before an export: a warning does not stop it, a frame that cannot
        // be drawn does, before anything is written.
        let snapshot = Arc::clone(self.session.project());
        // Progress (D64): the check of flashes draws the painted frames once, as the render does.
        let painted = snapshot.assets.values().any(|a| a.is_drawn())
            || snapshot.clips.values().any(|c| !c.fx.is_empty())
            || snapshot.transition_effects().next().is_some();
        let check = if painted { FLASH_CHECK } else { 0.0 };
        // Pictures first: their copies, then flashes and the render share what is left.
        let rest = match self.prepare_stills_for(&snapshot, range, profile, 1.0 + check, cancel) {
            Ok(rest) => rest,
            Err(e) => {
                return Reply::err(format!(
                    "ERR {e}\n(no file was written to {})",
                    out.display()
                ));
            }
        };
        let progress = rest.progress().clone();
        let steps = progress.steps(&[("checking flashes", check), ("rendering", 1.0)]);
        if painted {
            steps[0].start();
        }
        let checking = cancel.reporting(steps[0].clone());
        let flashing = match self.lint_flashing(&snapshot, range, &checking) {
            Ok(d) => d,
            Err(_) => {
                return Reply::err(format!(
                    "ERR cancelled\n(no file was written to {})",
                    out.display()
                ));
            }
        };
        if validate::has_errors(&flashing) {
            let after = format!("\n(no file was written to {})", out.display());
            return stopped_by_lint(&flashing, "timeline has errors:", &after);
        }
        self.stopped = None;
        match self.render_to(profile, range, &out, &cancel.reporting(steps[1].clone())) {
            Ok(report) => {
                progress.finish();
                let mut text = format!("OK {}\n{}", report_line(&report), self.sync_line());
                for d in flashing {
                    text.push_str(&format!("\n{d}"));
                }
                Reply::ok(text).with_data(report_data(&report))
            }
            Err(e) => {
                let r = Reply::err(format!(
                    "ERR {e}\n(no file was written to {})",
                    out.display()
                ));
                match self.stopped.take() {
                    Some(d) => r.with_data(diagnostics_data(&d)),
                    None => r,
                }
            }
        }
    }

    /// Write the subtitle cues as SubRip or WebVTT (by the extension of `out`), shifted to the
    /// range start when `from`/`to` are given.
    /// Write an interchange text (`ext` is the only extension accepted for `out`).
    fn export_text(&self, req: &ExportReq, ext: &str, text: String) -> Result<String, String> {
        let out = req
            .out
            .as_deref()
            .ok_or_else(|| format!("export kind={ext} needs out=\"name.{ext}\""))?;
        let path = self.fs.output(&self.base_dir, out, &[ext], &[])?;
        fs::write_atomic(&path, text.as_bytes())?;
        let paced = self.timeline_is_paced();
        let two = self.project().has_two_pictures();
        Ok(if ext == "edl" {
            let events = text
                .lines()
                .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
                .count();
            format!(
                "OK wrote {} ({events} event lines; overlay tracks, titles, fades, gain and keyframes are not in EDLs{}{}{})",
                path.display(),
                self.grades_note(true),
                if paced {
                    "; speed keys and freezes as one average speed (M2) and comments"
                } else {
                    ""
                },
                if two {
                    "; transitions drawn by effects as dissolves of their length, and clips that effects show, only in comments"
                } else {
                    ""
                }
            )
        } else {
            format!(
                "OK wrote {} (FCPXML 1.10; fades, gain, transforms, keyframes and titles are not exported{}{})",
                path.display(),
                if paced {
                    "; speed keys and freezes as timeMaps of linear pieces"
                } else {
                    ""
                },
                if two {
                    "; transitions drawn by effects as cross dissolves of their length, and clips that effects show, only in notes"
                } else {
                    ""
                }
            )
        })
    }

    /// What an exchange file does with grades (D73), for its reply: how many graded clips are
    /// written as an ASC CDL and how many are not; empty when nothing is graded. `v1_only` for
    /// EDLs, which hold V1 alone.
    fn grades_note(&self, v1_only: bool) -> String {
        let p = self.project();
        let mut ids: Vec<String> = (p.layout().into_iter())
            .filter_map(|x| match x.kind {
                PlacedKind::Clip { clip, .. } => Some(clip),
                _ => None,
            })
            .collect();
        if !v1_only {
            ids.extend(p.overlay_layout().into_iter().map(|o| o.clip));
        }
        ids.sort_unstable();
        ids.dedup();
        let looks = ids.iter().filter_map(|id| p.clips.get(id)?.look.as_ref());
        let (cdl, not) = looks.fold((0, 0), |(y, n), l| {
            if l.cdl().is_ok() {
                (y + 1, n)
            } else {
                (y, n + 1)
            }
        });
        let frame = p.settings.look.is_some();
        if cdl + not == 0 && !frame {
            return String::new();
        }
        let mut parts = Vec::new();
        if cdl + not > 0 {
            parts.push(if v1_only {
                format!("{cdl} clip grade(s) as ASC CDL, {not} not a CDL (what it cannot carry in a comment)")
            } else {
                format!("{cdl} clip grade(s) also as an ASC CDL in metadata.cdl, {not} not a CDL")
            });
        }
        if frame && v1_only {
            parts.push("the frame's grade left out".into());
        }
        if parts.is_empty() {
            return String::new();
        }
        format!("; grades: {}", parts.join(", "))
    }

    /// True when a clip on the timeline has speed keys or freezes.
    fn timeline_is_paced(&self) -> bool {
        let p = self.project();
        let paced = |id: &str| p.clips.get(id).is_some_and(|c| c.is_paced());
        (p.layout().iter()).any(|x| matches!(&x.kind, PlacedKind::Clip { clip, .. } if paced(clip)))
            || p.overlay_layout().iter().any(|o| paced(&o.clip))
            || p.audio_layout().iter().any(|a| paced(&a.clip))
    }

    /// Write the timeline as OpenTimelineIO (`.otio` JSON).
    fn export_otio(&self, req: &ExportReq) -> Result<String, String> {
        let out = req
            .out
            .as_deref()
            .ok_or("export kind=otio needs out=\"name.otio\"")?;
        let path = self.fs.output(&self.base_dir, out, &["otio"], &[])?;
        let doc = cinecut_model::otio::to_otio(self.project());
        let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        fs::write_atomic(&path, text.as_bytes())?;
        let tracks = doc["tracks"]["children"].as_array().map_or(0, |t| t.len());
        Ok(format!(
            "OK wrote OpenTimelineIO to {} ({tracks} tracks, {} markers; fades, gain, transforms and keyframes in metadata.cinecut, titles in the timeline metadata{}{}{})",
            path.display(),
            self.project().markers.len(),
            self.grades_note(false),
            if self.timeline_is_paced() {
                "; speed keys as average speeds and freezes as FreezeFrame pieces, both also in metadata.cinecut"
            } else {
                ""
            },
            if self.project().has_two_pictures() {
                "; transitions drawn by effects as dissolves of their length, and clips that effects show, only in metadata.cinecut"
            } else {
                ""
            }
        ))
    }

    fn export_subtitles(&self, req: &ExportReq) -> Result<String, String> {
        let st = self.project().subtitles.as_ref().ok_or(
            "the project has no subtitles; add them with subtitles(\"file.srt\") or subtitles(from=asset)",
        )?;
        let out = req
            .out
            .as_deref()
            .ok_or("export kind=subtitles needs out=\"name.srt\" or \"name.vtt\"")?;
        let path = self.fs.output(&self.base_dir, out, &["srt", "vtt"], &[])?;
        let fps = self.project().settings.fps;
        let (origin, end) = match self.frame_range(&req.from, &req.to)? {
            Some((a, b)) => (fps.frames_to_time(a), fps.frames_to_time(b)),
            None => (Time::ZERO, self.project().duration()),
        };
        let vtt = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("vtt"));
        let text = if vtt {
            cinecut_model::subtitle::to_vtt(&st.cues, origin, end)
        } else {
            cinecut_model::subtitle::to_srt(&st.cues, origin, end)
        };
        let n = st
            .cues
            .iter()
            .filter(|c| c.end > origin && c.start < end)
            .count();
        fs::write_atomic(&path, text.as_bytes())?;
        Ok(format!(
            "OK wrote {n} cues to {} ({})",
            path.display(),
            if vtt { "WebVTT" } else { "SubRip" }
        ))
    }

    /// The project state, the range, and any font or image file whose content is no longer the
    /// one the project recorded (`FONT_CHANGED` and `IMAGE_CHANGED` are warnings, so such a
    /// preview is rendered). The cache adds the renderer's version.
    fn preview_key(&self, range: Option<(i64, i64)>) -> String {
        let p = self.project();
        let mut key = p.content_id();
        if let Some((a, b)) = range {
            key.push_str(&format!("r{a}x{b}"));
        }
        let fonts: std::collections::BTreeSet<(&str, &str)> = p
            .titles
            .values()
            .map(|t| &t.style)
            .chain(p.subtitles.as_ref().map(|s| &s.style))
            .filter_map(|s| s.look.font.as_ref())
            .map(|f| (f.path.as_str(), f.fingerprint.as_str()))
            .collect();
        let drawn = cinecut_model::effect::named_files(p);
        let drawn = drawn
            .iter()
            .filter(|f| f.kind != cinecut_model::effect::FileKind::Lut)
            .map(|f| (f.path.as_str(), f.fingerprint.as_str()));
        let files: std::collections::BTreeSet<(&str, &str)> =
            fonts.into_iter().chain(drawn).collect();
        // Pictures drawn by Cinecut are drawn by its renderer: a new one draws them anew.
        if p.clips.values().any(|c| p.is_painted(c)) {
            key.push_str(&format!("d{}", cinecut_effects::RENDERER_VERSION));
        }
        for (path, chosen) in files {
            match cinecut_media::probe::fingerprint(Path::new(path)) {
                Ok(now) if now != chosen => key.push_str(&format!("f{now}")),
                _ => {}
            }
        }
        key
    }

    /// Plan and render the current revision. The plan is built from an immutable snapshot,
    /// so later edits never affect a render in progress.
    fn render_to(
        &mut self,
        profile: Profile,
        range: Option<(i64, i64)>,
        out: &Path,
        cancel: &CancelToken,
    ) -> Result<RenderReport, String> {
        let snapshot = std::sync::Arc::clone(self.session.project());
        let rev = self.rev();
        let diags = self.lint_now(&snapshot);
        if validate::has_errors(&diags) {
            let lines: Vec<String> = diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .take(6)
                .map(|d| d.to_string())
                .collect();
            self.stopped = Some(diags);
            return Err(format!("timeline has errors:\n{}", lines.join("\n")));
        }
        // Previews and finals keep their parts, each in a cache of its own (D36, D74).
        let root = self.cache.root();
        let cache = match profile {
            Profile::Preview => Some(render::PartCache::new(
                root.join("parts"),
                self.part_cache_bytes,
            )),
            Profile::Final if self.final_cache_bytes > 0 => Some(render::PartCache::parts_only(
                root.join("finals"),
                self.final_cache_bytes,
            )),
            Profile::Final => None,
        };
        let backend = self.need_backend()?.clone();
        let backend = &backend;
        let target = snapshot.settings.loudness;
        // Pictures first (an export has prepared them before its check of flashes).
        let cancel = &self.prepare_stills_for(&snapshot, range, profile, 1.0, cancel)?;
        let progress = cancel.progress().clone();
        // A run that runs out of threads or memory (many heavy inputs) is planned again with
        // half as many inputs per run.
        let mut limit = self.render_inputs;
        let (mut plan, mut parts, painters, mut report, measuring) = loop {
            let (mut plan, mut parts) = self.plans(
                &snapshot,
                range,
                cache.is_some(),
                limit,
                Some(profile),
                cancel,
            )?;
            // Progress: the render and the measurements of loudness by their estimated costs.
            let steps = match progress.is_on() {
                false => vec![Default::default(); 3],
                true => {
                    let mix = match target {
                        Some(_) if !self.mix_measured(&snapshot) => {
                            cinecut_media::render::cost::estimate_mix(&parts)
                        }
                        _ => 0.0,
                    };
                    let measure = match target {
                        Some(_) => cinecut_media::render::cost::estimate_measure(&plan),
                        None => 0.0,
                    };
                    let render = cinecut_media::render::cost::estimate(&parts, profile);
                    progress.rest().steps(&[
                        ("measuring the mix", mix),
                        ("rendering", render),
                        ("measuring loudness", measure),
                    ])
                }
            };
            let measuring = cancel.reporting(steps[2].clone());
            // Loudness target: one gain from the measured mix of the whole timeline (so range
            // renders get the same gain), then a -1 dBFS sample-peak limiter.
            if let Some(t) = target
                && let Some(l) = self
                    .mix_loudness(&snapshot, &cancel.reporting(steps[0].clone()))?
                    .lufs
            {
                let master = Some(plan::Master {
                    gain_db: t - l as f64,
                    limit_db: PEAK_LIMIT_DB,
                });
                plan.master = master;
                for p in &mut parts {
                    p.master = master;
                }
            }
            // Previews read proxies where they exist; exports never do.
            let mut proxies = 0;
            if profile == Profile::Preview {
                proxies = self.use_proxies(&snapshot, &mut plan, cancel);
                for p in &mut parts {
                    self.use_proxies(&snapshot, p, cancel);
                }
            }
            // Drawings and effects: their files loaded as they are now, before any FFmpeg run.
            self.shelf.cancel_with(Some(cancel));
            let painters = self.painters(&parts);
            self.shelf.cancel_with(None);
            let painters = painters?;
            match render::render_parts_painted(
                backend,
                &plan,
                &parts,
                profile,
                out,
                cache.as_ref(),
                &painters,
                &cancel.reporting(steps[1].clone()),
            ) {
                Ok(mut r) => {
                    r.proxies = proxies;
                    break (plan, parts, painters, r, measuring);
                }
                Err(e) if out_of_resources(&e.to_string()) && limit > 8 => limit /= 2,
                Err(e) => return Err(e.to_string()),
            }
        };
        if let Some(t) = target {
            let measure = |plan: &plan::RenderPlan, cancel: &CancelToken| {
                cancel.progress().start();
                cinecut_media::decode::analyze_audio(
                    backend,
                    out,
                    None,
                    plan.sample_rate,
                    2,
                    plan.duration(),
                    cancel,
                )
                .map_err(|e| format!("rendered, but measuring its loudness failed: {e}"))
            };
            let mut measured = measure(&plan, &measuring)?;
            // The mix is measured before encoding; a codec that drops energy (AAC cuts the
            // highest frequencies, which K-weighting favours) can leave the export short.
            // One corrective pass for a full final render, unless the limiter is the cause.
            if let (Profile::Final, None, Some(l), Some(m)) =
                (profile, range, measured.lufs, plan.master)
            {
                let off = t - l as f64;
                if off.abs() > 0.5 && (measured.peak_db as f64) < PEAK_LIMIT_DB - 0.5 {
                    plan.master = Some(plan::Master {
                        gain_db: m.gain_db + off,
                        ..m
                    });
                    for p in &mut parts {
                        p.master = plan.master;
                    }
                    // Work found on the way: it shares what is left of the call.
                    let again = progress.rest().steps(&[
                        (
                            "rendering again",
                            cinecut_media::render::cost::estimate(&parts, profile),
                        ),
                        (
                            "measuring loudness",
                            cinecut_media::render::cost::estimate_measure(&plan),
                        ),
                    ]);
                    report = render::render_parts_painted(
                        backend,
                        &plan,
                        &parts,
                        profile,
                        out,
                        cache.as_ref(),
                        &painters,
                        &cancel.reporting(again[0].clone()),
                    )
                    .map_err(|e| e.to_string())?;
                    measured = measure(&plan, &cancel.reporting(again[1].clone()))?;
                }
            }
            report.loudness = measured.lufs;
            report.peak_db = Some(measured.peak_db);
            report.gain_db = plan.master.map(|m| m.gain_db);
            if range.is_none() {
                self.cache.put_loudness(
                    "render",
                    &snapshot.content_id(),
                    &cache::Loudness {
                        lufs: measured.lufs,
                        peak_db: measured.peak_db,
                    },
                )?;
            }
        }
        if range.is_none() {
            let art = Artifact::written(out, snapshot.content_id(), rev, Some(report.clone()));
            match profile {
                Profile::Preview => self.preview = Some(art),
                Profile::Final => {
                    self.export = Some(art);
                    // Kept beside the project file, so that a new process knows it too.
                    self.persist_export();
                }
            }
        }
        if profile == Profile::Preview {
            (self.cache).trim_previews(&snapshot.content_id(), self.preview_cache_bytes);
        }
        Ok(report)
    }

    /// The painters of a render's parts: the files of their paints loaded into the shelf's
    /// library as they are now, and the pictures keyed by them.
    fn painters(&mut self, parts: &[plan::RenderPlan]) -> Result<fx::FxPainters, String> {
        let paints = parts.iter().flat_map(|p| p.paints());
        let prepared = self.shelf.prepare(&self.fs, &self.base_dir, paints)?;
        let stills = parts.iter().flat_map(|p| p.stills.clone()).collect();
        Ok(fx::FxPainters::new(prepared, stills))
    }

    /// Whether the loudness of `p`'s mix is kept (`mix_loudness` then measures nothing).
    fn mix_measured(&self, p: &Project) -> bool {
        let mut keyed = p.clone();
        keyed.settings.loudness = None;
        self.cache.loudness("mix", &keyed.content_id()).is_some()
    }

    /// Loudness of the whole timeline's sound mix before the master stage, measured once per
    /// mix (the cache key ignores the loudness target, so changing it re-uses the measure).
    fn mix_loudness(&self, p: &Project, cancel: &CancelToken) -> Result<cache::Loudness, String> {
        let mut keyed = p.clone();
        keyed.settings.loudness = None;
        let key = keyed.content_id();
        if let Some(l) = self.cache.loudness("mix", &key) {
            return Ok(l);
        }
        let (_, parts) = self.plans(p, None, false, self.render_inputs, None, cancel)?;
        let a = render::measure_mix(self.need_backend()?, &parts, cancel)
            .map_err(|e| format!("measuring the mix failed: {e}"))?;
        let l = cache::Loudness {
            lufs: a.lufs,
            peak_db: a.peak_db,
        };
        self.cache.put_loudness("mix", &key, &l)?;
        Ok(l)
    }

    /// The assets whose sound V1 plays and that have no transcript: CUT_IN_SPEECH cannot
    /// judge the cuts in them.
    fn untranscribed(&self, p: &Project) -> Vec<String> {
        let key = self.transcriber.as_ref().map(|t| t.key());
        let mut out: Vec<String> = Vec::new();
        for placed in p.layout() {
            let PlacedKind::Clip { clip, asset, .. } = &placed.kind else {
                continue;
            };
            let (Some(c), Some(a)) = (p.clips.get(clip), p.assets.get(asset)) else {
                continue;
            };
            if c.mute || a.media.audio.is_none() || out.contains(asset) {
                continue;
            }
            let sound = sound_key(self.cache.sound(&a.fingerprint));
            if key
                .and_then(|k| (self.cache).transcript(&a.fingerprint, &transcript_key(k, a, sound)))
                .is_none()
            {
                out.push(asset.clone());
            }
        }
        out
    }

    /// Whether the preview of all of the current revision is in the cache.
    pub(crate) fn whole_preview_made(&self) -> bool {
        self.cache.preview_file(&self.preview_key(None)).is_file()
    }

    /// Ensure a preview of the current state (or of a frame range) exists; returns its path.
    pub(crate) fn ensure_preview(
        &mut self,
        range: Option<(i64, i64)>,
        cancel: &CancelToken,
    ) -> Result<(PathBuf, bool), String> {
        let key = self.preview_key(range);
        let path = self.cache.preview_path(&key)?;
        if self.cache.use_preview(&path) {
            if range.is_none()
                && self
                    .preview
                    .as_ref()
                    .map(|a| a.content_id != self.project().content_id())
                    .unwrap_or(true)
            {
                self.preview = Some(Artifact::written(
                    &path,
                    self.project().content_id(),
                    self.rev(),
                    None,
                ));
            }
            return Ok((path, false));
        }
        self.render_to(Profile::Preview, range, &path, cancel)?;
        Ok((path, true))
    }

    // ---------------------------------------------------------------- inspect

    pub fn inspect(&mut self, req: &InspectReq, cancel: &CancelToken) -> Reply {
        let q = req.q.as_deref().unwrap_or("status");
        if req.verify && q != "transcript" {
            return Reply::err(format!(
                "ERR verify=true checks speech and goes with q=transcript, not q={q}: {}",
                hearing::EXAMPLE
            ));
        }
        let limit = req.limit.unwrap_or(50).clamp(1, 500);
        let offset = req.offset.unwrap_or(0);
        let p = std::sync::Arc::clone(self.session.project());
        match q {
            "status" => {
                let diags = self.lint_now(&p);
                let mut t = format!(
                    "rev={} {}\nlint: {}",
                    self.rev(),
                    self.summary_line(),
                    validate::summary(&diags)
                );
                t.push_str(&format!("\n{}", self.sync_line()));
                t.push_str(&format!(
                    "\nroots: {} | cache: {}",
                    self.fs.describe(),
                    self.cache.root().display()
                ));
                Reply::ok(t)
            }
            "assets" => {
                let mut lines = Vec::new();
                for a in p.assets.values().skip(offset).take(limit) {
                    if a.is_drawn() {
                        lines.push(asset_line(a));
                        continue;
                    }
                    let sound = sound_key(self.cache.sound(&a.fingerprint));
                    let analyzed = match (
                        self.cache.video(&a.fingerprint, analysis_key(a)),
                        self.cache.audio(&a.fingerprint, sound),
                    ) {
                        (Some(v), _) => format!(" shots={}", v.shots.len()),
                        (None, Some(_)) => " audio-analyzed".into(),
                        _ => " (not analyzed)".into(),
                    };
                    lines.push(format!("{}{analyzed}", asset_line(a)));
                }
                Reply::ok(page("assets", p.assets.len(), offset, lines))
            }
            "asset" => self.inspect_asset(req, cancel),
            "timeline" | "clips" => {
                let fps = p.settings.fps;
                let layout = p.layout();
                let mut lines = Vec::new();
                for x in layout.iter().skip(offset).take(limit) {
                    let start = fps.frames_to_time(x.start);
                    let end = fps.frames_to_time(x.end());
                    match &x.kind {
                        PlacedKind::Clip {
                            clip,
                            asset,
                            src_in,
                            src_out,
                            ..
                        } => {
                            let c = &p.clips[clip];
                            let mut extra = Vec::new();
                            extra.extend(c.pace_label());
                            extra.extend(key_flags(c));
                            if c.mute {
                                extra.push("mute".to_string());
                            } else if let Some(l) = c.level {
                                extra.push(format!("loudness {l} LUFS"));
                            } else if c.gain_db != 0.0 && c.keys.volume.is_empty() {
                                extra.push(format!("{:+.1}dB", c.gain_db));
                            }
                            if c.fade_in.0 > 0 {
                                extra.push(format!("fade_in {}", c.fade_in));
                            }
                            if c.fade_out.0 > 0 {
                                extra.push(format!("fade_out {}", c.fade_out));
                            }
                            lines.push(format!(
                                "{}. {}{clip} T {}-{} ({}f) <- {asset} {}-{}{}",
                                x.index + 1,
                                seq_prefix(&p, x.index),
                                start.clock_short(),
                                end.clock_short(),
                                x.frames,
                                src_in.clock_short(),
                                src_out.clock_short(),
                                if extra.is_empty() {
                                    String::new()
                                } else {
                                    format!(" [{}]", extra.join(", "))
                                }
                            ));
                        }
                        PlacedKind::Gap => lines.push(format!(
                            "{}. gap T {}-{} ({}f)",
                            x.index + 1,
                            start.clock_short(),
                            end.clock_short(),
                            x.frames
                        )),
                        PlacedKind::Transition {
                            kind,
                            from,
                            to,
                            effect,
                        } => lines.push(format!(
                            "{}. {} T {}-{} ({}f) {from} -> {to}",
                            x.index + 1,
                            effect
                                .as_deref()
                                .map_or_else(|| kind.name().to_string(), |u| u.call()),
                            start.clock_short(),
                            end.clock_short(),
                            x.frames
                        )),
                    }
                }
                let audio = p.audio_layout();
                let overlays = p.overlay_layout();
                let v1_clips: std::collections::BTreeSet<String> = p
                    .v1_flat()
                    .into_iter()
                    .filter_map(|(_, i)| match i {
                        Item::Clip { clip } => Some(clip),
                        _ => None,
                    })
                    .collect();
                // Clips that effects show are in use too.
                let shown = p.shown_clips();
                let unused: Vec<&str> = p
                    .clips
                    .keys()
                    .filter(|k| {
                        !v1_clips.contains(k.as_str())
                            && !audio.iter().any(|x| x.clip == **k)
                            && !overlays.iter().any(|x| x.clip == **k)
                            && !shown.contains(k.as_str())
                    })
                    .map(|s| s.as_str())
                    .collect();
                let mut t = page("V1", layout.len(), offset, lines);
                for (track, n) in overlay_counts(&p) {
                    t.push_str(&format!("\n{track}: {n}"));
                    for (i, x) in overlays.iter().filter(|x| x.track == track).enumerate() {
                        let c = &p.clips[&x.clip];
                        t.push_str(&format!(
                            "\n{}. {} T {}-{} ({}f) <- {} {}-{} [{}]",
                            i + 1,
                            x.clip,
                            fps.frames_to_time(x.start).clock_short(),
                            fps.frames_to_time(x.end()).clock_short(),
                            x.frames,
                            x.asset,
                            x.src_in.clock_short(),
                            x.pace.src(fps.frames_to_time(x.frames)).clock_short(),
                            overlay_flags(c).join(", ")
                        ));
                        t.push_str(&anchor_note(&p, &x.clip));
                        if let Some(a) = p.length_anchor(&x.clip) {
                            t.push_str(&format!(" dur follows {}", anchor_text(a)));
                        }
                    }
                }
                for (track, n) in audio_counts(&p) {
                    t.push_str(&format!("\n{track}: {n}"));
                    for (i, x) in audio.iter().filter(|x| x.track == track).enumerate() {
                        let c = &p.clips[&x.clip];
                        t.push_str(&format!(
                            "\n{}. {} T {}-{} <- {} {}-{} [{}]",
                            i + 1,
                            x.clip,
                            x.start.clock_short(),
                            x.end.clock_short(),
                            x.asset,
                            x.src_in.clock_short(),
                            x.src_out.clock_short(),
                            audio_flags(c).join(", ")
                        ));
                        t.push_str(&anchor_note(&p, &x.clip));
                    }
                }
                let titles = p.title_layout();
                if !titles.is_empty() {
                    t.push_str(&format!("\nT1: {}", titles.len()));
                    for (i, x) in titles.iter().enumerate() {
                        let tt = &p.titles[&x.title];
                        t.push_str(&format!(
                            "\n{}. {} T {}-{} \"{}\" [{}]",
                            i + 1,
                            x.title,
                            fps.frames_to_time(x.start).clock_short(),
                            fps.frames_to_time(x.start + x.frames).clock_short(),
                            tt.text.replace('\n', " / "),
                            title_flags(tt).join(", ")
                        ));
                        t.push_str(&anchor_note(&p, &x.title));
                    }
                }
                if !p.markers.is_empty() {
                    t.push_str(&format!("\nmarkers: {}", p.markers.len()));
                    for (i, m) in p.markers.iter().enumerate() {
                        t.push_str(&format!("\n{}. {} {}", i + 1, m.at.clock_short(), m.label));
                    }
                }
                if let (Some(line), Some(st)) = (subtitles_line(&p), &p.subtitles) {
                    t.push_str(&format!("\n{line}"));
                    for (i, c) in st.cues.iter().enumerate().take(10) {
                        t.push_str(&format!(
                            "\n{}. {}-{} {}",
                            i + 1,
                            c.start.clock_short(),
                            c.end.clock_short(),
                            c.text.replace('\n', " / ")
                        ));
                    }
                    if st.cues.len() > 10 {
                        t.push_str(&format!(
                            "\n…(+{} cues; export kind=subtitles to read them all)",
                            st.cues.len() - 10
                        ));
                    }
                }
                if !unused.is_empty() {
                    t.push_str(&format!("\noff-timeline clips: {}", unused.join(", ")));
                }
                t.push_str(&format!(
                    "\ntotal {} ({}f @{}fps)",
                    p.duration().clock_short(),
                    p.total_frames(),
                    fps
                ));
                // The same as data: items with timeline times in seconds.
                let secs = |f: i64| fps.frames_to_time(f).as_secs_f64();
                let v1: Vec<Value> = layout
                    .iter()
                    .map(|x| {
                        let mut v = json!({"kind": x.label(), "start": secs(x.start), "end": secs(x.end())});
                        if let PlacedKind::Clip { clip, asset, src_in, src_out, .. } = &x.kind {
                            v = json!({"kind": "clip", "clip": clip, "asset": asset, "start": secs(x.start), "end": secs(x.end()), "src_in": src_in.as_secs_f64(), "src_out": src_out.as_secs_f64()});
                        }
                        v
                    })
                    .collect();
                // Anchors in seconds, `end` always there.
                let anchor = |a: Option<&cinecut_model::project::Anchor>| {
                    a.map(|a| json!({ "clip": a.clip, "end": a.end, "offset": a.offset.as_secs_f64() }))
                };
                let data = json!({
                    "v1": v1,
                    "overlays": overlays.iter().map(|x| json!({"track": x.track, "clip": x.clip, "start": secs(x.start), "end": secs(x.end()), "follows": anchor(p.anchors.get(&x.clip)), "dur_follows": anchor(p.length_anchor(&x.clip))})).collect::<Vec<_>>(),
                    "audio": audio.iter().map(|x| json!({"track": x.track, "clip": x.clip, "start": x.start.as_secs_f64(), "end": x.end.as_secs_f64(), "follows": anchor(p.anchors.get(&x.clip))})).collect::<Vec<_>>(),
                    "titles": titles.iter().map(|x| json!({"title": x.title, "start": secs(x.start), "end": secs(x.start + x.frames), "follows": anchor(p.anchors.get(&x.title))})).collect::<Vec<_>>(),
                    "duration": p.duration().as_secs_f64(),
                });
                Reply {
                    ok: true,
                    text: t,
                    images: Vec::new(),
                    data,
                }
            }
            "annotations" => {
                let tag = req.tag.as_deref().map(|s| s.to_lowercase());
                let text = req.text.as_deref().map(|s| s.to_lowercase());
                let hits: Vec<_> = p
                    .annotations
                    .values()
                    .filter(|n| req.id.as_deref().is_none_or(|id| n.asset == id))
                    .filter(|n| tag.as_deref().is_none_or(|t| n.tags.iter().any(|x| x == t)))
                    .filter(|n| {
                        text.as_deref()
                            .is_none_or(|t| n.text.to_lowercase().contains(t))
                    })
                    .collect();
                // Notes other projects wrote about the same files (by fingerprint).
                let key = self.library_key();
                let mut library: Vec<String> = Vec::new();
                for (aid, a) in p.assets.iter().filter(|(_, a)| !a.is_drawn()) {
                    if req.id.as_deref().is_some_and(|id| id != aid) {
                        continue;
                    }
                    for n in self.cache.notes(&a.fingerprint) {
                        let dup = p.annotations.values().any(|m| {
                            m.asset == *aid
                                && m.start == n.start
                                && m.end == n.end
                                && m.text == n.text
                        });
                        if n.project == key
                            || dup
                            || tag
                                .as_deref()
                                .is_some_and(|t| !n.tags.iter().any(|x| x == t))
                            || text
                                .as_deref()
                                .is_some_and(|t| !n.text.to_lowercase().contains(t))
                        {
                            continue;
                        }
                        let from = n.project.rsplit(['/', '\\']).next().unwrap_or(&n.project);
                        library.push(format!(
                            "{aid} {}-{} \"{}\"{} by {}{} source=library ({from} #{})",
                            n.start.clock_short(),
                            n.end.clock_short(),
                            n.text,
                            if n.tags.is_empty() {
                                String::new()
                            } else {
                                format!(" #{}", n.tags.join(" #"))
                            },
                            n.method,
                            n.model
                                .as_deref()
                                .map(|m| format!("/{m}"))
                                .unwrap_or_default(),
                            n.id
                        ));
                    }
                }
                let total = hits.len() + library.len();
                let lines: Vec<String> = hits
                    .iter()
                    .map(|n| {
                        format!(
                            "{} {} {}-{} \"{}\"{}{} by {}{}",
                            n.id,
                            n.asset,
                            n.start.clock_short(),
                            n.end.clock_short(),
                            n.text,
                            if n.tags.is_empty() {
                                String::new()
                            } else {
                                format!(" #{}", n.tags.join(" #"))
                            },
                            n.confidence
                                .map(|c| format!(" conf={c:.2}"))
                                .unwrap_or_default(),
                            n.method,
                            n.model
                                .as_deref()
                                .map(|m| format!("/{m}"))
                                .unwrap_or_default()
                        )
                    })
                    .chain(library)
                    .skip(offset)
                    .take(limit)
                    .collect();
                Reply::ok(page("annotations", total, offset, lines))
            }
            "lint" => {
                let Ok(diags) = self.lint_with_flashes(&p, cancel) else {
                    return Reply::err("ERR cancelled");
                };
                let lines: Vec<String> = diags
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|d| d.to_string())
                    .collect();
                let compared = self
                    .transcriber
                    .as_ref()
                    .and_then(|t| hearing::coverage(&p, &self.cache, t.key()))
                    .map(|line| format!("{line}\n"))
                    .unwrap_or_default();
                // Not a finding: says what "clean" does not cover.
                let unheard = self.untranscribed(&p);
                let unheard = if unheard.is_empty() {
                    String::new()
                } else {
                    format!(
                        "cuts in speech: not checked (no transcript of {})\n",
                        unheard.join(", ")
                    )
                };
                Reply::ok(
                    format!(
                        "lint: {}\n{compared}{unheard}{}",
                        validate::summary(&diags),
                        lines.join("\n")
                    )
                    .trim_end()
                    .to_string(),
                )
                .with_data(diagnostics_data(&diags))
            }
            "spec" => match req.topic.as_deref() {
                None => Reply::ok(cinecut_lang::SPEC),
                Some(t) => match cinecut_lang::topic(t) {
                    Some(s) => Reply::ok(s),
                    None => Reply::err(format!(
                        "ERR unknown topic '{t}' (topics: {})",
                        cinecut_lang::TOPICS.join(", ")
                    )),
                },
            },
            "doctor" | "caps" => self.doctor(),
            "transcript" if req.verify => self.inspect_hearing(req, cancel),
            "transcript" => self.inspect_transcript(req, cancel),
            "search" => self.inspect_search(req),
            "proxy" => self.inspect_proxy(req.id.as_deref(), cancel),
            "effects" => self.inspect_effects(req),
            other => Reply::err(format!(
                "ERR unknown query '{other}' (status, assets, asset, timeline, annotations, transcript, search, proxy, effects, lint, spec, doctor)"
            )),
        }
    }

    fn inspect_asset(&mut self, req: &InspectReq, cancel: &CancelToken) -> Reply {
        let Some(id) = req.id.clone() else {
            return Reply::err("ERR q=asset needs id=<asset id>");
        };
        let Some(a) = self.project().assets.get(&id).cloned() else {
            let known: Vec<&str> = self.project().assets.keys().map(|s| s.as_str()).collect();
            return Reply::err(format!(
                "ERR no asset '{id}' (assets: {})",
                if known.is_empty() {
                    "none".into()
                } else {
                    known.join(", ")
                }
            ));
        };
        if let Some(d) = &a.drawing {
            return self.inspect_drawing(&a, d);
        }
        let mut t = asset_line(&a);
        t.push_str(&format!(
            "\npath: {}\nfingerprint: {}",
            a.path, a.fingerprint
        ));
        if let Some(p) = &a.picture {
            t.push_str(&format!(
                "\n{}: no length and no sound of its own; a clip of it lasts {}, trimmed any length",
                picture_text(p),
                cinecut_model::project::PICTURE_LENGTH
            ));
        } else if let Some(v) = &a.media.video {
            t.push_str(&format!(
                "\nvideo: {} {}x{} (display {}x{}, rotation {}) {}fps{} pix={} color={}/{}/{}",
                v.codec,
                v.width,
                v.height,
                v.display_width,
                v.display_height,
                v.rotation,
                v.rate,
                if v.vfr { " VFR" } else { "" },
                v.pix_fmt.as_deref().unwrap_or("?"),
                v.color_space.as_deref().unwrap_or("?"),
                v.color_transfer.as_deref().unwrap_or("?"),
                v.color_primaries.as_deref().unwrap_or("?")
            ));
        }
        if let Some(au) = &a.media.audio {
            t.push_str(&format!(
                "\naudio: {} {}Hz {}ch {}",
                au.codec,
                au.sample_rate,
                au.channels,
                au.layout.as_deref().unwrap_or("")
            ));
        }
        if req.analyze {
            match self.analyze(&id, cancel) {
                Ok(s) => t.push_str(&format!("\n{s}")),
                Err(e) => t.push_str(&format!("\nanalysis failed: {e}")),
            }
        }
        let mut data = json!({ "asset": a });
        match self.cache.video(&a.fingerprint, analysis_key(&a)) {
            Some(v) => {
                t.push_str(&format!("\nshots ({}):", v.shots.len()));
                for s in v.shots.iter().take(req.limit.unwrap_or(40)) {
                    t.push_str(&format!(
                        "\n  #{} {}-{} rep {} motion {:.1} luma {:.0}{}",
                        s.n,
                        s.start.clock_short(),
                        s.end.clock_short(),
                        s.rep.clock_short(),
                        s.motion,
                        s.luma,
                        s.sharpness
                            .map(|v| format!(" sharpness {v:.0}"))
                            .unwrap_or_default()
                    ));
                }
                if !v.black.is_empty() {
                    t.push_str(&format!("\nblack: {}", ranges(&v.black)));
                }
                if !v.gradual.is_empty() {
                    let g: Vec<String> = v
                        .gradual
                        .iter()
                        .take(12)
                        .map(|g| {
                            format!(
                                "{} {}-{}",
                                g.kind.name(),
                                g.start.clock_short(),
                                g.end.clock_short()
                            )
                        })
                        .collect();
                    t.push_str(&format!("\ngradual: {}", g.join(", ")));
                    // A dissolve is read from frame statistics alone (docs/PERCEPTION.md).
                    let dissolve = cinecut_perception::video::GradualKind::Dissolve;
                    if v.gradual.iter().any(|g| g.kind == dissolve) {
                        t.push_str(
                            " (dissolves are estimates: a steady change within one take, like \
                             something large entering the frame, can look like one)",
                        );
                    }
                }
                if !v.frozen.is_empty() {
                    t.push_str(&format!("\nfrozen: {}", ranges(&v.frozen)));
                }
                data["video_analysis"] = analysis_data(&v);
            }
            None => {
                t.push_str("\nshots: not analyzed (inspect with analyze=true, or watch mode=shots)")
            }
        }
        let sound = self.sound_key_of(&a, cancel);
        match self.cache.audio(&a.fingerprint, sound) {
            Some(au) => {
                t.push_str(&format!(
                    "\naudio levels: peak {:.1} dBFS, {} | silence: {}",
                    au.peak_db,
                    au.lufs
                        .map(|l| format!("{l:.1} LUFS"))
                        .unwrap_or_else(|| "LUFS n/a".into()),
                    if au.silence.is_empty() {
                        "none".into()
                    } else {
                        ranges(&au.silence)
                    }
                ));
                match au.tempo {
                    Some(bpm) => {
                        let first: Vec<String> =
                            au.beats.iter().take(8).map(|b| b.clock_short()).collect();
                        t.push_str(&format!(
                            "\nbeats: {bpm:.1} BPM, {} beats: {}{} (beat(x, n) gives the n-th as a time)",
                            au.beats.len(),
                            first.join(" "),
                            if au.beats.len() > 8 { " …" } else { "" }
                        ));
                    }
                    None => t.push_str("\nbeats: no clear pulse"),
                }
                if au.tempo.is_some() {
                    t.push_str(&bars_line(&au));
                }
                data["audio_analysis"] = audio_data(&au);
            }
            None if a.media.audio.is_some() => t.push_str("\naudio levels: not analyzed"),
            None => {}
        }
        if let (Some(tr), true) = (&self.transcriber, a.media.audio.is_some()) {
            match (self.cache).transcript(&a.fingerprint, &transcript_key(tr.key(), &a, sound)) {
                Some(tx) => t.push_str(&format!(
                    "\ntranscript: {} words{} by {} (inspect q=transcript)",
                    tx.words.len(),
                    tx.language
                        .as_deref()
                        .map(|l| format!(", language {l}"))
                        .unwrap_or_default(),
                    tx.model
                )),
                None => t.push_str("\ntranscript: not transcribed yet (inspect q=transcript)"),
            }
        }
        let notes: Vec<String> = self
            .project()
            .annotations
            .values()
            .filter(|n| n.asset == id)
            .map(|n| {
                format!(
                    "{} {}-{} \"{}\"",
                    n.id,
                    n.start.clock_short(),
                    n.end.clock_short(),
                    n.text
                )
            })
            .collect();
        if !notes.is_empty() {
            t.push_str(&format!("\nannotations: {}", notes.join("; ")));
        }
        Reply::ok(t).with_data(data)
    }

    /// `inspect q=asset` of a drawing: what draws it, its arguments and files, its uses. Never a
    /// path: it has no file.
    fn inspect_drawing(
        &self,
        a: &cinecut_model::Asset,
        d: &cinecut_model::effect::Drawing,
    ) -> Reply {
        use cinecut_model::effect::DrawingSource;
        let p = self.project();
        let mut t = asset_line(a);
        match &d.source {
            DrawingSource::Svg {
                text,
                file,
                images,
                fonts,
            } => {
                t.push_str(&format!(
                    "\ndrawn by Cinecut from {} ({} bytes of SVG, kept in the project)",
                    file.as_deref()
                        .map(|f| format!("the SVG template {f}"))
                        .unwrap_or_else(|| "an inline SVG template".into()),
                    text.len()
                ));
                let mut named: Vec<String> = images
                    .iter()
                    .map(|(k, f)| format!("image {k} = {}", f.path))
                    .collect();
                named.extend(
                    fonts
                        .iter()
                        .map(|(k, f)| format!("font {k} = {} ({})", f.path, f.name)),
                );
                if !named.is_empty() {
                    t.push_str(&format!("\nfiles: {}", named.join("; ")));
                }
            }
            DrawingSource::Effect { name } => {
                t.push_str(&format!("\ndrawn by Cinecut from effect {name}"));
            }
        }
        if !d.args.is_empty() {
            t.push_str(&format!(
                "\narguments: {}",
                clipped(&cinecut_model::effect::args_text(&d.args), 400)
            ));
        }
        t.push_str("\nno sound; drawn at the size of the render, so it needs no proxy or analysis");
        let uses: Vec<&str> = p
            .clips
            .values()
            .filter(|c| c.asset == a.id)
            .map(|c| c.id.as_str())
            .collect();
        if !uses.is_empty() {
            t.push_str(&format!("\nclips: {}", uses.join(", ")));
        }
        // The asset object as the file has it, but the text of its drawing.
        let mut data = json!({ "asset": a });
        if let Some(text) = data.pointer_mut("/asset/drawing/source/text") {
            *text = json!(format!("({} bytes)", text.as_str().map_or(0, str::len)));
        }
        Reply::ok(t).with_data(data)
    }

    /// `sound_key` of `a`, learning where its sound starts the first time.
    pub(crate) fn sound_key_of(&self, a: &Asset, cancel: &CancelToken) -> &'static str {
        sound_key(sound_after(self.backend.as_ref(), &self.cache, a, cancel))
    }

    /// Cached audio analysis of an asset, computed on first use. `true` when computed now.
    pub(crate) fn audio_analysis(
        &self,
        a: &cinecut_model::Asset,
        cancel: &CancelToken,
    ) -> Result<(cinecut_perception::audio::AudioAnalysis, bool), String> {
        self.audio_analysis_of(a, false, cancel)
    }

    /// As [`Engine::audio_analysis`]; `current`: one made by an older version (before bars) is
    /// made again, as `analyze=true` asks for.
    fn audio_analysis_of(
        &self,
        a: &cinecut_model::Asset,
        current: bool,
        cancel: &CancelToken,
    ) -> Result<(cinecut_perception::audio::AudioAnalysis, bool), String> {
        use cinecut_perception::audio::AUDIO_ANALYSIS_VERSION;
        let key = self.sound_key_of(a, cancel);
        if let Some(r) = self.cache.audio(&a.fingerprint, key)
            && (!current || r.version == AUDIO_ANALYSIS_VERSION)
        {
            return Ok((r, false));
        }
        let au = a.media.audio.as_ref().ok_or_else(|| no_audio(a))?;
        let entries = self.entries_of(a, cancel)?;
        let r = cinecut_media::decode::analyze_audio(
            self.need_backend()?,
            Path::new(&a.path),
            entries.as_deref(),
            au.sample_rate,
            au.channels,
            a.media.duration,
            cancel,
        )
        .map_err(|e| e.to_string())?;
        self.cache.put_audio(&a.fingerprint, key, &r)?;
        Ok((r, true))
    }

    /// Run (or reuse) structural video analysis and audio analysis for an asset.
    pub fn analyze(&mut self, id: &str, cancel: &CancelToken) -> Result<String, String> {
        let a = self
            .project()
            .assets
            .get(id)
            .cloned()
            .ok_or_else(|| format!("no asset '{id}'"))?;
        if a.is_drawn() {
            return Err(format!(
                "'{id}' is a drawing, not footage: there is nothing to analyze"
            ));
        }
        let mut parts = Vec::new();
        let t0 = std::time::Instant::now();
        if a.is_picture() {
            // A picture is one shot that does not move: its brightness and sharpness are
            // measured on it at 320 px, as the representative frames of footage are.
            if self.cache.video(&a.fingerprint, "").is_none() {
                let backend = self.need_backend()?;
                cancel.progress().named("preparing pictures").start();
                let s = cinecut_media::still::read(
                    backend,
                    Path::new(&a.path),
                    Some((320, 320)),
                    cancel,
                )
                .map_err(|e| e.to_string())?;
                let img = cinecut_perception::Image::from_rgb(
                    s.width,
                    s.height,
                    (s.rgba.as_chunks::<4>().0.iter())
                        .flat_map(|p| [p[0], p[1], p[2]])
                        .collect(),
                )
                .ok_or("the picture could not be read")?;
                let luma = (img.px.as_chunks::<3>().0.iter())
                    .map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32)
                    .sum::<f32>()
                    / (img.w as f32 * img.h as f32).max(1.0);
                let r = cinecut_perception::video::VideoAnalysis {
                    version: cinecut_perception::video::ANALYSIS_VERSION,
                    frames: 1,
                    duration: a.media.duration,
                    shots: vec![cinecut_perception::video::Shot {
                        n: 1,
                        start: Time::ZERO,
                        end: a.media.duration,
                        rep: Time::ZERO,
                        motion: 0.0,
                        luma,
                        sharpness: cinecut_perception::video::sharpness(&img),
                    }],
                    black: Vec::new(),
                    frozen: Vec::new(),
                    gradual: Vec::new(),
                };
                self.cache.put_video(&a.fingerprint, "", &r)?;
                parts.push("a picture: one shot".to_string());
            }
            return Ok(match parts.is_empty() {
                true => "analysis: cached".into(),
                false => format!(
                    "analyzed in {} ms ({})",
                    t0.elapsed().as_millis(),
                    parts.join("; ")
                ),
            });
        }
        // Progress: the picture and the sound by the time their decoding takes (measured, D64).
        let picture =
            a.media.video.is_some() && self.cache.video(&a.fingerprint, analysis_key(&a)).is_none();
        // An analysis made before bars is made again.
        let sound = a.media.audio.is_some()
            && self
                .cache
                .audio(&a.fingerprint, self.sound_key_of(&a, cancel))
                .is_none_or(|r| r.version != cinecut_perception::audio::AUDIO_ANALYSIS_VERSION);
        let secs = a.media.duration.as_secs_f64();
        let steps = cancel.progress().steps(&[
            (
                "analyzing the picture",
                if picture { secs * ANALYZE_PICTURE } else { 0.0 },
            ),
            (
                "analyzing the sound",
                if sound { secs * ANALYZE_SOUND } else { 0.0 },
            ),
        ]);
        let (cancel_all, cancel) = (cancel, &cancel.reporting(steps[0].clone()));
        if let Some(v) = &a.media.video
            && self.cache.video(&a.fingerprint, analysis_key(&a)).is_none()
        {
            let proxy = self.proxy_of(&a);
            // A proxy is H.264 at 720p, timed like Cinecut's source time.
            let entries = match &proxy {
                Some(_) => None,
                None => self.entries_of(&a, cancel)?,
            };
            let backend = self.need_backend()?;
            let (file, hw, display) = match &proxy {
                Some(p) => (
                    p.clone(),
                    None,
                    cinecut_media::proxy::proxy_size((v.display_width, v.display_height)),
                ),
                None => (
                    PathBuf::from(&a.path),
                    backend
                        .caps
                        .analysis_hwaccel(&v.codec, v.pix_fmt.as_deref()),
                    (v.display_width, v.display_height),
                ),
            };
            let r = cinecut_media::decode::analyze_video(
                backend,
                &file,
                entries.as_deref(),
                a.video_duration(),
                v.rate,
                hw,
                cancel,
            )
            .map_err(|e| e.to_string())?;
            let mut r = r;
            cinecut_media::decode::measure_sharpness(
                self.need_backend()?,
                &file,
                entries.as_deref(),
                &mut r.shots,
                display,
                cancel,
            );
            if proxy.is_some() {
                parts.push("from its proxy".to_string());
            }
            self.cache.put_video(&a.fingerprint, analysis_key(&a), &r)?;
            parts.push(format!(
                "video: {} frames, {} shots",
                r.frames,
                r.shots.len()
            ));
        }
        if a.media.audio.is_some() {
            let cancel = &cancel_all.reporting(steps[1].clone());
            cancel.progress().start();
            let (r, computed) = self.audio_analysis_of(&a, true, cancel)?;
            if computed {
                parts.push(format!(
                    "audio: {} windows, {} silences",
                    r.rms_db10.len(),
                    r.silence.len()
                ));
            }
        }
        Ok(if parts.is_empty() {
            "analysis: cached".into()
        } else {
            format!(
                "analyzed in {} ms ({})",
                t0.elapsed().as_millis(),
                parts.join("; ")
            )
        })
    }

    pub fn doctor(&self) -> Reply {
        // Cinecut's own version first: an agent learns from it what this build can do.
        let mut t = format!("cinecut-core {}\n", env!("CARGO_PKG_VERSION"));
        match &self.backend {
            Some(b) => {
                let c = &b.caps;
                t.push_str(&format!(
                    "ffmpeg {} at {}\nffprobe at {}\n",
                    c.version, c.ffmpeg, c.ffprobe
                ));
                let (min_major, min_minor) = cinecut_media::MIN_FFMPEG;
                match c.version_check() {
                    VersionCheck::Supported => {}
                    VersionCheck::TooOld => t.push_str(&format!(
                        "WARN ffmpeg {} is older than the minimum supported {min_major}.{min_minor}; \
                         renders or analysis may fail (upgrade FFmpeg)\n",
                        c.version
                    )),
                    VersionCheck::Unknown => t.push_str(&format!(
                        "note: ffmpeg version '{}' is not a release number (development build?); \
                         cannot check the {min_major}.{min_minor} minimum\n",
                        c.version
                    )),
                }
                t.push_str(&format!(
                    "video encoder: {}\naac: {}\n",
                    c.video_encoder.as_deref().unwrap_or("NONE"),
                    if c.aac { "yes" } else { "NO" }
                ));
                if c.missing_filters.is_empty() {
                    t.push_str("filters: all required present\n");
                } else {
                    t.push_str(&format!(
                        "missing filters: {}\n",
                        c.missing_filters.join(", ")
                    ));
                }
                t.push_str(if c.can_render() {
                    "render: OK\n"
                } else {
                    "render: UNAVAILABLE\n"
                });
                t.push_str(&format!(
                    "hardware decode: {}\n",
                    if c.hwaccels.iter().any(|h| h == "videotoolbox") {
                        "videotoolbox (analysis of 10-bit HEVC; CINECUT_HWACCEL=off disables)"
                    } else {
                        "not used"
                    }
                ));
                t.push_str(if c.tonemap {
                    "HDR tone mapping: yes (zscale, tonemap: PQ/HLG sources render as SDR BT.709)\n"
                } else {
                    "HDR tone mapping: NO (no zscale/libzimg: HDR sources give HDR_UNSUPPORTED)\n"
                });
            }
            None => t.push_str(&format!(
                "media backend: UNAVAILABLE ({})\n",
                self.backend_err
            )),
        }
        match &self.transcriber {
            Some(tr) => t.push_str(&format!("transcription: {}\n", tr.describe())),
            None => t.push_str(&format!(
                "transcription: unavailable ({})\n",
                self.transcriber_err
            )),
        }
        if let Some(c) = cinecut_media::config::loaded() {
            t.push_str(&format!("config: {}\n", c.display()));
        }
        let cache_ok = std::fs::create_dir_all(self.cache.root()).is_ok();
        t.push_str(&format!(
            "cache: {} ({})\nroots: {}",
            self.cache.root().display(),
            if cache_ok { "writable" } else { "NOT writable" },
            self.fs.describe()
        ));
        let ok = self.backend.as_ref().is_some_and(|b| b.caps.can_render()) && cache_ok;
        let (min_major, min_minor) = cinecut_media::MIN_FFMPEG;
        let version_ok = self
            .backend
            .as_ref()
            .and_then(|b| match b.caps.version_check() {
                VersionCheck::Supported => Some(true),
                VersionCheck::TooOld => Some(false),
                VersionCheck::Unknown => None,
            });
        let data = json!({
            "ok": ok,
            "version": env!("CARGO_PKG_VERSION"),
            "caps": self.backend.as_ref().map(|b| &b.caps),
            "ffmpeg_min": format!("{min_major}.{min_minor}"),
            "ffmpeg_version_ok": version_ok,
            "transcriber": self.transcriber.as_ref().map(|t| t.model()),
        });
        Reply {
            ok,
            text: t,
            images: Vec::new(),
            data,
        }
    }
}

/// Gain, mute and fades of a positioned audio clip, e.g. `["-18.0dB", "fade_in 1s"]`.
/// Keyframed properties of a clip, e.g. `["volume -20.0→0.0dB (2 keys)", "keys: scale, pos"]`.
fn key_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let k = &c.keys;
    let mut f = Vec::new();
    if let (Some(a), Some(b)) = (k.volume.first(), k.volume.last()) {
        f.push(format!(
            "volume {:.1}→{:.1}dB ({} keys)",
            a.v,
            b.v,
            k.volume.len()
        ));
    }
    let picture: Vec<&str> = [
        ("scale", k.scale.is_empty()),
        ("pos", k.pos.is_empty()),
        ("opacity", k.opacity.is_empty()),
    ]
    .iter()
    .filter(|(_, empty)| !empty)
    .map(|(n, _)| *n)
    .collect();
    if !picture.is_empty() {
        f.push(format!("keys: {}", picture.join(", ")));
    }
    f
}

/// What sets an audio item's level, and how it plays: only what applies (a loudness target
/// replaces the constant gain, and keeps the keys' shape; muted, neither counts).
fn audio_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let mut f = Vec::new();
    if c.mute {
        f.push("mute".to_string());
    } else if !c.keys.volume.is_empty() {
        f.push(key_flags(c).remove(0));
    } else if c.level.is_none() {
        f.push(format!("{:+.1}dB", c.gain_db));
    }
    f.extend(c.pace_label());
    if let Some(l) = c.level.filter(|_| !c.mute) {
        f.push(format!("loudness {l} LUFS"));
    }
    if c.fade_in.0 > 0 {
        f.push(format!("fade_in {}", c.fade_in.short()));
    }
    if c.fade_out.0 > 0 {
        f.push(format!("fade_out {}", c.fade_out.short()));
    }
    if let Some(d) = &c.duck {
        f.push(format!("duck {:+.1}dB/{}", d.db, d.fade.short()));
    }
    f
}

/// `s/` when V1 item `index` is sequence `s` (its clips are shown as `s/clip`).
fn seq_prefix(p: &Project, index: usize) -> String {
    match p.main_track().items.get(index) {
        Some(Item::Sequence { sequence }) => format!("{sequence}/"),
        _ => String::new(),
    }
}

/// `markers: 00:12.000 drop, 00:20.000 outro` (at most 12).
fn markers_line(p: &Project) -> Option<String> {
    if p.markers.is_empty() {
        return None;
    }
    let items: Vec<String> = p
        .markers
        .iter()
        .take(12)
        .map(|m| format!("{} {}", m.at.clock_short(), m.label))
        .collect();
    Some(format!(
        "markers: {}{}",
        items.join(", "),
        if p.markers.len() > 12 {
            format!(" …(+{})", p.markers.len() - 12)
        } else {
            String::new()
        }
    ))
}

/// Items per audio track, in track order: `[("A2", 3), ("A3", 1)]`.
fn audio_counts(p: &Project) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for x in p.audio_layout() {
        match out.last_mut() {
            Some((t, n)) if *t == x.track => *n += 1,
            _ => out.push((x.track, 1)),
        }
    }
    out
}

/// Overlay items per track, in drawing order: `[("V2", 2), ("V3", 1)]`.
fn overlay_counts(p: &Project) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for x in p.overlay_layout() {
        match out.last_mut() {
            Some((t, n)) if *t == x.track => *n += 1,
            _ => out.push((x.track, 1)),
        }
    }
    out
}

/// `40%` or `33.3%`.
fn pct(v: f64) -> String {
    let p = (v * 1000.0).round() / 10.0;
    if p.fract() == 0.0 {
        format!("{p:.0}%")
    } else {
        format!("{p:.1}%")
    }
}

/// How a V1 clip plays and, with a transform or picture keys, where its picture lies, e.g.
/// `["200%", "(0.6, 0.4)", "fill", "keys: scale"]`; nothing for a plain clip.
fn v1_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let mut f = Vec::new();
    let k = &c.keys;
    if c.transform.is_some() || k.animates_picture() {
        f.extend(transform_flags(&c.transform.unwrap_or_default()));
    }
    f.extend(c.pace_label());
    if c.deflicker {
        f.push("deflicker".into());
    }
    f.extend(key_flags(c).into_iter().filter(|x| x.starts_with("keys: ")));
    f
}

/// Scale, position, fill, opacity and crop of a transform, e.g. `["40%", "(0.75, 0.25)"]`.
fn transform_flags(t: &cinecut_model::project::Transform) -> Vec<String> {
    let mut f = vec![pct(t.scale), format!("({}, {})", t.x, t.y)];
    if t.fill {
        f.push("fill".into());
    }
    if t.opacity < 1.0 {
        f.push(format!("opacity {}", pct(t.opacity)));
    }
    if t.crop != [0.0; 4] {
        let [l, tp, r, b] = t.crop;
        f.push(format!("crop ({l}, {tp}, {r}, {b})"));
    }
    f
}

/// Transform, sound and fades of an overlay clip, e.g.
/// `["40%", "(0.75, 0.25)", "opacity 50%", "mute"]`; without a transform, `full frame`.
fn overlay_flags(c: &cinecut_model::Clip) -> Vec<String> {
    let mut f = Vec::new();
    match &c.transform {
        None => f.push("full frame".to_string()),
        Some(t) => f.extend(transform_flags(t)),
    }
    f.extend(c.pace_label());
    if c.deflicker {
        f.push("deflicker".into());
    }
    f.extend(key_flags(c));
    if c.mute {
        f.push("mute".into());
    } else if let Some(l) = c.level {
        f.push(format!("loudness {l} LUFS"));
    } else if c.gain_db != 0.0 && c.keys.volume.is_empty() {
        f.push(format!("{:+.1}dB", c.gain_db));
    }
    if c.fade_in.0 > 0 {
        f.push(format!("fade_in {}", c.fade_in.short()));
    }
    if c.fade_out.0 > 0 {
        f.push(format!("fade_out {}", c.fade_out.short()));
    }
    f
}

/// One line per overlay track: `V2: pip[00:01.000+90f 40%, (0.75, 0.25)]`.
fn overlay_lines(p: &Project) -> Vec<String> {
    let fps = p.settings.fps;
    let overlays = p.overlay_layout();
    overlay_counts(p)
        .into_iter()
        .map(|(track, n)| {
            let items: Vec<String> = overlays
                .iter()
                .filter(|x| x.track == track)
                .take(12)
                .map(|x| {
                    format!(
                        "{}[{}+{}f {}]",
                        x.clip,
                        fps.frames_to_time(x.start).clock_short(),
                        x.frames,
                        overlay_flags(&p.clips[&x.clip]).join(", ")
                    )
                })
                .collect();
            format!(
                "{track}: {}{}",
                items.join(" "),
                if n > 12 {
                    format!(" …(+{})", n - 12)
                } else {
                    String::new()
                }
            )
        })
        .collect()
}

/// The ready-made style and the font of a text, when they are not the defaults.
fn style_flags(s: &cinecut_model::text::TextStyle) -> Vec<String> {
    use cinecut_model::text::Preset;
    let preset = s.look.preset;
    let mut f = Vec::new();
    if preset != Preset::Classic {
        f.push(preset.name().to_string());
    }
    f.extend(s.look.font.as_ref().map(|font| font.name.clone()));
    f
}

/// Position, size, box and fades of a title, e.g. `["bottom", "7.0%", "box", "fade 0.3s"]`.
fn title_flags(t: &cinecut_model::project::Title) -> Vec<String> {
    use cinecut_model::project::TitlePos;
    let mut f = vec![
        match t.pos {
            TitlePos::Center => "center".to_string(),
            TitlePos::Top => "top".into(),
            TitlePos::Bottom => "bottom".into(),
            TitlePos::At { x, y } => format!("({x}, {y})"),
        },
        format!("{:.1}%", t.style.size * 100.0),
    ];
    f.extend(style_flags(&t.style));
    if t.style.bg.is_some() {
        f.push("box".into());
    }
    if t.fade_in.0 > 0 || t.fade_out.0 > 0 {
        f.push(if t.fade_in == t.fade_out {
            format!("fade {}", t.fade_in.short())
        } else {
            format!("fade {}/{}", t.fade_in.short(), t.fade_out.short())
        });
    }
    f
}

/// `subtitles: 12 cues from the transcripts of V1 (burned in, 5.5%)`.
fn subtitles_line(p: &Project) -> Option<String> {
    use cinecut_model::subtitle::SubtitleSource;
    let st = p.subtitles.as_ref()?;
    let source = match &st.source {
        SubtitleSource::File { path, offset } => format!(
            "file {}{}",
            path.rsplit(['/', '\\']).next().unwrap_or(path),
            if offset.0 != 0 {
                format!(" (offset {})", offset.short())
            } else {
                String::new()
            }
        ),
        SubtitleSource::Transcripts { assets } if assets.is_empty() => {
            "the transcripts of V1".to_string()
        }
        SubtitleSource::Transcripts { assets } => {
            format!("the transcript of {}", assets.join(", "))
        }
    };
    Some(format!(
        "subtitles: {} cues from {source} ({}, {:.1}%{})",
        st.cues.len(),
        if st.burn { "burned in" } else { "export only" },
        st.style.size * 100.0,
        style_flags(&st.style)
            .iter()
            .map(|f| format!(", {f}"))
            .collect::<String>()
    ))
}

/// One-line view of the title track: `T1: t1[00:02.000+3s "Hello"]`.
fn title_line(p: &Project) -> Option<String> {
    let fps = p.settings.fps;
    let titles = p.title_layout();
    if titles.is_empty() {
        return None;
    }
    let items: Vec<String> = titles
        .iter()
        .take(12)
        .map(|x| {
            let text = p.titles[&x.title].text.replace('\n', " / ");
            let short: String = text.chars().take(24).collect();
            format!(
                "{}[{}+{} \"{}{}\"]",
                x.title,
                fps.frames_to_time(x.start).clock_short(),
                fps.frames_to_time(x.frames).short(),
                short,
                if text.chars().count() > 24 { "…" } else { "" }
            )
        })
        .collect();
    Some(format!(
        "T1: {}{}",
        items.join(" "),
        if titles.len() > 12 {
            format!(" …(+{})", titles.len() - 12)
        } else {
            String::new()
        }
    ))
}

/// One-line view of the audio track: `A2: bed[00:00.500+13s -18.0dB, fade_out 2s]`.
fn audio_line(p: &Project) -> Option<String> {
    let audio = p.audio_layout();
    let mut lines = Vec::new();
    let mut ids: Vec<&str> = audio.iter().map(|x| x.track.as_str()).collect();
    ids.dedup();
    for id in ids {
        let on: Vec<_> = audio.iter().filter(|x| x.track == id).collect();
        let items: Vec<String> = on
            .iter()
            .take(12)
            .map(|x| {
                format!(
                    "{}[{}+{} {}]",
                    x.clip,
                    x.start.clock_short(),
                    x.end.saturating_sub(x.start).short(),
                    audio_flags(&p.clips[&x.clip]).join(", ")
                )
            })
            .collect();
        lines.push(format!(
            "{id}: {}{}",
            items.join(" "),
            if on.len() > 12 {
                format!(" …(+{})", on.len() - 12)
            } else {
                String::new()
            }
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn ranges(r: &[(Time, Time)]) -> String {
    let mut v: Vec<String> = r
        .iter()
        .take(12)
        .map(|(a, b)| format!("{}-{}", a.clock_short(), b.clock_short()))
        .collect();
    if r.len() > 12 {
        v.push(format!("…(+{})", r.len() - 12));
    }
    v.join(" ")
}

pub(crate) fn page(what: &str, total: usize, offset: usize, lines: Vec<String>) -> String {
    let shown = lines.len();
    let mut t = format!("{what}: {total}");
    if offset > 0 || shown < total {
        t.push_str(&format!(" (showing {}-{})", offset + 1, offset + shown));
    }
    for l in lines {
        t.push('\n');
        t.push_str(&l);
    }
    t
}

/// Why an asset has no sound to work with.
pub(crate) fn no_audio(a: &cinecut_model::Asset) -> String {
    if a.is_drawn() {
        format!("'{}' is a drawing and has no sound", a.id)
    } else if a.is_picture() {
        format!("'{}' is a picture and has no sound", a.id)
    } else {
        format!("asset '{}' has no audio stream", a.id)
    }
}

/// What a picture is: `picture png 4032x3024 upright, transparent, Display P3`.
pub fn picture_text(p: &cinecut_model::project::Picture) -> String {
    let mut t = format!("picture {} {}x{} upright", p.kind, p.width, p.height);
    if p.alpha {
        t.push_str(", transparent");
    }
    if let Some(profile) = &p.profile {
        t.push_str(&format!(", {profile}"));
    }
    t
}

/// At most `max` bytes of `s` (on a character boundary), with `…` when cut.
fn clipped(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

pub fn asset_line(a: &cinecut_model::Asset) -> String {
    if let Some(p) = &a.picture {
        return format!(
            "{}: {} | {} | no audio",
            a.id,
            a.file_name(),
            picture_text(p)
        );
    }
    if let Some(d) = &a.drawing {
        let v = a
            .media
            .video
            .as_ref()
            .map(|v| format!("{}x{} {}fps", v.display_width, v.display_height, v.rate))
            .unwrap_or_default();
        return format!(
            "{}: drawing ({}) {} | {v} | no audio",
            a.id,
            d.label(),
            a.media.duration.clock_short()
        );
    }
    let v = a
        .media
        .video
        .as_ref()
        .map(|v| {
            format!(
                "{}x{} {}fps {}",
                v.display_width, v.display_height, v.rate, v.codec
            )
        })
        .unwrap_or_else(|| "no video".into());
    let au = a
        .media
        .audio
        .as_ref()
        .map(|x| format!("{} {}Hz {}ch", x.codec, x.sample_rate, x.channels))
        .unwrap_or_else(|| "no audio".into());
    format!(
        "{}: {} {} | {} | {}",
        a.id,
        a.file_name(),
        a.media.duration.clock_short(),
        v,
        au
    )
}

/// Diagnostics as replies give them (`inspect q=lint`, and a call that lint stopped): times in
/// seconds, as everywhere in replies but the asset object.
pub fn diagnostics_data(diags: &[Diagnostic]) -> Value {
    let list: Vec<Value> = (diags.iter())
        .map(|d| {
            json!({
                "severity": d.severity,
                "code": d.code,
                "object": d.object,
                "range": d.range.map(|(a, b)| [a.as_secs_f64(), b.as_secs_f64()]),
                "message": d.message,
            })
        })
        .collect();
    json!({ "diagnostics": list })
}

/// The error of a call that lint stopped before it did anything: the first errors in the text,
/// every diagnostic in the data, so that a client need not read the text.
fn stopped_by_lint(diags: &[Diagnostic], what: &str, after: &str) -> Reply {
    let lines: Vec<String> = (diags.iter())
        .filter(|d| d.severity == Severity::Error)
        .take(8)
        .map(|d| d.to_string())
        .collect();
    Reply::err(format!("ERR {what}\n{}{after}", lines.join("\n")))
        .with_data(diagnostics_data(diags))
}

/// The cached analysis of a video as `inspect q=asset` gives it: its own shape, times in
/// seconds (the cache's type may change with the analysis).
fn analysis_data(v: &cinecut_perception::video::VideoAnalysis) -> Value {
    let spans = |r: &[(Time, Time)]| -> Vec<[f64; 2]> {
        r.iter()
            .map(|(a, b)| [a.as_secs_f64(), b.as_secs_f64()])
            .collect()
    };
    json!({
        "frames": v.frames,
        "duration": v.duration.as_secs_f64(),
        "shots": v.shots.iter().map(|s| json!({
            "n": s.n,
            "start": s.start.as_secs_f64(),
            "end": s.end.as_secs_f64(),
            "rep": s.rep.as_secs_f64(),
            "motion": s.motion,
            "luma": s.luma,
            "sharpness": s.sharpness,
        })).collect::<Vec<_>>(),
        "black": spans(&v.black),
        "frozen": spans(&v.frozen),
        "gradual": v.gradual.iter().map(|g| json!({
            "kind": g.kind,
            "start": g.start.as_secs_f64(),
            "end": g.end.as_secs_f64(),
        })).collect::<Vec<_>>(),
    })
}

/// What `inspect q=asset` says of the bars of a sound with beats.
fn bars_line(au: &cinecut_perception::audio::AudioAnalysis) -> String {
    match (au.downbeats(), &au.bars) {
        (None, _) => "\nbars: not read (analyzed before bars were; analyze=true reads them)".into(),
        (Some(d), Some(b)) => {
            let first: Vec<String> = d.iter().take(8).map(|t| t.clock_short()).collect();
            format!(
                "\nbars: {} beats a bar, {} downbeats from beat {}: {}{}, confidence {:.2} (bar(x, n) gives the n-th as a time)",
                b.metre,
                d.len(),
                b.first + 1,
                first.join(" "),
                if d.len() > 8 { " …" } else { "" },
                b.confidence
            )
        }
        (Some(_), None) => "\nbars: no clear metre".into(),
    }
}

/// The sound analysis as `inspect q=asset` gives it: times in seconds. `bars` is left out for
/// an analysis made before bars were read, and `null` when they are not clear.
fn audio_data(au: &cinecut_perception::audio::AudioAnalysis) -> Value {
    let secs = |t: &[Time]| t.iter().map(|t| t.as_secs_f64()).collect::<Vec<_>>();
    let mut v = json!({
        "duration": au.duration.as_secs_f64(),
        "peak_db": au.peak_db,
        "lufs": au.lufs,
        "silence": au.silence.iter().map(|(a, b)| [a.as_secs_f64(), b.as_secs_f64()]).collect::<Vec<_>>(),
        "tempo": au.tempo,
        "beats": secs(&au.beats),
    });
    if let Some(d) = au.downbeats() {
        v["bars"] = match &au.bars {
            Some(b) => json!({
                "metre": b.metre,
                "first_beat": b.first + 1,
                "confidence": b.confidence,
                "downbeats": secs(&d),
            }),
            None => Value::Null,
        };
    }
    v
}

/// A render report as `export` gives it: times in seconds.
pub fn report_data(r: &RenderReport) -> Value {
    json!({
        "path": r.path,
        "profile": r.profile,
        "width": r.width,
        "height": r.height,
        "expected_frames": r.expected_frames,
        "frames": r.frames,
        "expected_duration": r.expected_duration.as_secs_f64(),
        "duration": r.duration.map(Time::as_secs_f64),
        "has_audio": r.has_audio,
        "sample_rate": r.sample_rate,
        "size_bytes": r.size_bytes,
        "encoder": r.encoder,
        "elapsed_ms": r.elapsed_ms,
        "problems": r.problems,
        "loudness": r.loudness,
        "peak_db": r.peak_db,
        "gain_db": r.gain_db,
        "parts": r.parts,
        "reused": { "pictures": r.reused.0, "sounds": r.reused.1 },
        "proxies": r.proxies,
    })
}

pub fn report_line(r: &RenderReport) -> String {
    let loud = match (r.loudness, r.peak_db) {
        (Some(l), Some(p)) => format!(
            "\nloudness {l:.1} LUFS, peak {p:.1} dBFS ({})",
            r.gain_db
                .map(|g| format!("gain {g:+.1} dB, limit {PEAK_LIMIT_DB} dBFS"))
                .unwrap_or_else(|| "silent mix, no gain".into())
        ),
        _ => String::new(),
    };
    let parts = match (r.parts, r.reused) {
        (n, (0, 0)) if n > 1 => format!(" in {n} parts, joined and"),
        (n, (pic, snd)) if pic + snd > 0 => format!(
            " in {n} part{} ({pic} picture{} and {snd} sound{} from the part cache), joined and",
            if n == 1 { "" } else { "s" },
            if pic == 1 { "" } else { "s" },
            if snd == 1 { "" } else { "s" }
        ),
        _ => String::new(),
    };
    let parts = if r.proxies > 0 {
        format!(" from proxies ({} inputs){parts}", r.proxies)
    } else {
        parts
    };
    format!(
        "rendered {} {}x{} {} frames {} audio {}Hz {:.1} MB in {} ms ({}){parts} verified{loud}",
        r.path,
        r.width,
        r.height,
        r.frames
            .map(|f| f.to_string())
            .unwrap_or_else(|| "?".into()),
        r.duration.unwrap_or(r.expected_duration).clock_short(),
        r.sample_rate.unwrap_or(0),
        r.size_bytes as f64 / 1e6,
        r.elapsed_ms,
        r.encoder
    )
}

/// ` follows start(c3) + 0.3s` for an anchored item, otherwise nothing.
fn anchor_note(p: &Project, id: &str) -> String {
    match p.anchors.get(id) {
        Some(a) => format!(" follows {}", anchor_text(a)),
        None => String::new(),
    }
}

/// `start(c3) + 0.3s`, `end() - 1s`.
fn anchor_text(a: &cinecut_model::project::Anchor) -> String {
    format!(
        "{}({}){}",
        if a.end { "end" } else { "start" },
        a.clip,
        match a.offset.0 {
            0 => String::new(),
            o if o < 0 => format!(" - {}", Time(-o)),
            _ => format!(" + {}", a.offset),
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_keeps_the_order_and_answers_the_first_error() {
        let items: Vec<u32> = (0..20).collect();
        let cancel = CancelToken::new();
        let all = in_pool(&items, 3, &cancel, |i| Ok(i * 2));
        assert_eq!(all, Ok(items.iter().map(|i| i * 2).collect()));
        let bad = in_pool(&items, 3, &cancel, |i| match i {
            7 | 12 => Err(format!("bad {i}")),
            _ => Ok(*i),
        });
        assert_eq!(bad, Err("bad 7".into()));
        assert_eq!(in_pool(&[] as &[u32], 3, &cancel, |i| Ok(*i)), Ok(vec![]));
        cancel.cancel();
        let stopped = in_pool(&items, 3, &cancel, |i| Ok(*i));
        assert_eq!(
            stopped,
            Err(cinecut_media::MediaError::Cancelled.to_string())
        );
    }

    #[test]
    fn render_runs_fit_the_machine() {
        let n = default_render_inputs();
        assert!((24..=plan::MAX_RENDER_INPUTS).contains(&n), "{n}");
        assert!(out_of_resources(
            "render failed (exit 221): [in#172/mov] pthread_create() failed: Resource temporarily unavailable"
        ));
        assert!(!out_of_resources("No such filter: 'drawtext'"));
    }
}
