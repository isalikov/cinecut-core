//! Persistent, content-addressed media intelligence cache.
//!
//! ```text
//! <cache>/v1/probe/<hash(path)>.json        path, size, mtime -> fingerprint + MediaInfo
//! <cache>/v1/media/<fingerprint>/video-a<N>-ff<M>.json   structural video analysis
//! <cache>/v1/media/<fingerprint>/audio-a<N>-ff<M>.json   audio analysis
//! <cache>/v1/media/<fingerprint>/entries-e<N>-ff<M>.json where to start reading a source FFmpeg
//!                                                        does not seek exactly (MPEG-TS, ...)
//! <cache>/v1/media/<fingerprint>/clock-c<N>-ff<M>.json   the time base of its video and its
//!                                                        start (D58); proxy-v<P>-clock-...:
//!                                                        those of its proxy
//! <cache>/v1/media/<fingerprint>/transcript-<model key>.json   speech transcript
//! <cache>/v1/media/<fingerprint>/hearing-v<N>-<model key>-<from>-<to>.json   checked speech of a range (flicks)
//! <cache>/v1/media/<fingerprint>/frames/<t>_<w>x<h>_<look>.ppm  extracted frames
//! <cache>/v1/previews/<content_id>-g<N>.mp4              timeline previews by project state and
//!                                                        renderer version, up to a total size
//! <cache>/v1/loudness/<kind>-<key>-a<N>-ff<M>.json        mix loudness (before the master
//!                                                        stage) / loudness of a full render
//! <cache>/v1/media/<fingerprint>/picture-p<N>.json       what a picture file is (upright size,
//!                                                        kind, transparency, colour profile)
//! <cache>/v1/stills/<fingerprint>-<w>x<h>-p<N>.png       a picture prepared for renders: upright,
//!                                                        sRGB, within w x h, up to a total size
//! <cache>/v1/parts/<key>.{mp4,wav,mkv}[.sum]            parts of previews and their painted
//!                                                        pictures, by their FFmpeg run, each
//!                                                        with its sum (D36, D74)
//! <cache>/v1/finals/<key>.{mp4,wav}[.sum]               parts of finals, up to a size of their
//!                                                        own (D74)
//! ```
//! Analysis keys include the source fingerprint, the analysis algorithm version and the FFmpeg
//! major version, so a changed file, algorithm or decoder never reuses stale results.

use crate::fs::write_atomic;
use cinecut_model::entry::{Clock, Entries};
use cinecut_model::follow::Follow;
use cinecut_model::hearing::{HEARING_VERSION, Hearing};
use cinecut_model::project::{MediaInfo, fnv1a64};
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript};
use cinecut_perception::audio::{AUDIO_ANALYSIS_VERSION, AudioAnalysis};
use cinecut_perception::image::Image;
use cinecut_perception::track::TRACK_VERSION;
use cinecut_perception::video::{ANALYSIS_VERSION, VideoAnalysis};

/// The sound analysis before bars (version 3). Its files are still read (`Cache::audio`), and
/// measured loudness keeps its key: bars changed nothing that loudness is measured by.
const AUDIO_BEFORE_BARS: u32 = 3;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Integrated loudness (`None` when silent or too short) and sample peak of a sound mix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Loudness {
    pub lufs: Option<f32>,
    pub peak_db: f32,
}

/// An annotation in the library: written by `project` under its id there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryNote {
    pub project: String,
    pub id: String,
    pub start: Time,
    pub end: Time,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub confidence: Option<f64>,
    pub method: String,
    pub model: Option<String>,
    #[serde(default)]
    pub evidence: Vec<Time>,
}

#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
    backend_tag: String,
    /// `render::RENDER_VERSION`: what is kept of renders under the project's content (previews,
    /// measured loudness) was made by a renderer that shows the same.
    render_tag: String,
}

/// Version of the cached probe results; entries of another version are probed again
/// (2: the display size accounts for the sample aspect ratio; 3: the sound's length counts from
/// source time 0, as the picture's does, D61).
const PROBE_VERSION: u32 = 3;

/// Version of the cached `Entries` of sources FFmpeg does not seek exactly (learnt from their
/// packets, per FFmpeg major version, whose demuxers they describe). 2: with the video stream's
/// time base, and no rows in an MPEG-TS whose clock jumps by more than 5 s. 3: Ogg sought only
/// when its only stream is Opus and its clock runs on; MPEG-TS read from a row only where each
/// stream read begins there with a time of its own.
const ENTRIES_VERSION: u32 = 3;

/// Version of the cached `Clock`s of sources and their proxies (the time base of their video and
/// their start, per FFmpeg major version, whose demuxers report them).
const CLOCK_VERSION: u32 = 1;

/// Version of the cached starts of sources' sound (how far after its container's start the
/// first audio stream starts, per FFmpeg major version, whose demuxers report it).
const SOUND_VERSION: u32 = 1;

/// Version of what is kept of pictures: their facts and their prepared copies (`still`).
pub const STILL_VERSION: u32 = 1;

/// Where a source's sound starts, as kept.
#[derive(Serialize, Deserialize)]
struct SoundStart {
    after: Time,
}

/// A preview used within this time is never removed to make room.
const PREVIEW_IN_USE: Duration = Duration::from_secs(3600);

#[derive(Serialize, Deserialize)]
struct ProbeEntry {
    #[serde(default)]
    version: u32,
    path: String,
    size: u64,
    mtime_ns: u128,
    fingerprint: String,
    media: MediaInfo,
}

fn stat(path: &Path) -> Option<(u64, u128)> {
    let m = std::fs::metadata(path).ok()?;
    let mt = m
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((m.len(), mt))
}

impl Cache {
    /// `backend_version` is the FFmpeg version string; only its major number keys analyses.
    pub fn new(root: PathBuf, backend_version: &str) -> Cache {
        let major = backend_version
            .split(['.', '-'])
            .next()
            .unwrap_or("0")
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>();
        Cache {
            root: root.join("v1"),
            backend_tag: format!("ff{}", if major.is_empty() { "0" } else { &major }),
            render_tag: format!("g{}", cinecut_media::render::RENDER_VERSION),
        }
    }

    /// The same cache as a renderer of another version would use it.
    #[cfg(test)]
    fn with_render_version(mut self, v: u32) -> Cache {
        self.render_tag = format!("g{v}");
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure(dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create cache dir '{}': {e}", dir.display()))
    }

    fn probe_path(&self, path: &Path) -> PathBuf {
        self.root.join("probe").join(format!(
            "{:016x}.json",
            fnv1a64(path.to_string_lossy().as_bytes())
        ))
    }

    /// The cached entry when the file's size and mtime are unchanged (any version).
    fn probe_entry(&self, path: &Path) -> Option<ProbeEntry> {
        let (size, mt) = stat(path)?;
        let text = std::fs::read_to_string(self.probe_path(path)).ok()?;
        let e: ProbeEntry = serde_json::from_str(&text).ok()?;
        (e.path == path.to_string_lossy() && e.size == size && e.mtime_ns == mt).then_some(e)
    }

    /// Cached fingerprint + metadata when the file's size and mtime are unchanged and the
    /// entry is of the current version.
    pub fn probe_get(&self, path: &Path) -> Option<(String, MediaInfo)> {
        self.probe_entry(path)
            .filter(|e| e.version == PROBE_VERSION)
            .map(|e| (e.fingerprint, e.media))
    }

    pub fn probe_put(&self, path: &Path, fingerprint: &str, media: &MediaInfo) {
        let Some((size, mtime_ns)) = stat(path) else {
            return;
        };
        let p = self.probe_path(path);
        if let Some(dir) = p.parent()
            && Self::ensure(dir).is_err()
        {
            return;
        }
        let e = ProbeEntry {
            version: PROBE_VERSION,
            path: path.to_string_lossy().into_owned(),
            size,
            mtime_ns,
            fingerprint: fingerprint.to_string(),
            media: media.clone(),
        };
        if let Ok(json) = serde_json::to_vec(&e) {
            let _ = write_atomic(&p, &json);
        }
    }

    /// True when the file still matches its fingerprint (cheap stat check first).
    pub fn unchanged(&self, path: &Path, fingerprint: &str) -> Option<bool> {
        stat(path)?;
        if let Some(e) = self.probe_entry(path) {
            return Some(e.fingerprint == fingerprint);
        }
        cinecut_media::probe::fingerprint(path)
            .ok()
            .map(|fp| fp == fingerprint)
    }

    /// The directory of one source's cached results.
    pub fn media_path(&self, fingerprint: &str) -> PathBuf {
        self.media_dir(fingerprint)
    }

    fn media_dir(&self, fingerprint: &str) -> PathBuf {
        let safe: String = fingerprint
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        self.root.join("media").join(safe)
    }

    fn read_json<T: for<'de> Deserialize<'de>>(p: &Path) -> Option<T> {
        serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
    }

    fn write_json<T: Serialize>(p: &Path, v: &T) -> Result<(), String> {
        if let Some(dir) = p.parent() {
            Self::ensure(dir)?;
        }
        write_atomic(p, &serde_json::to_vec(v).map_err(|e| e.to_string())?)
    }

    fn video_path(&self, fp: &str, key: &str) -> PathBuf {
        self.media_dir(fp).join(format!(
            "video-a{ANALYSIS_VERSION}{key}-{}.json",
            self.backend_tag
        ))
    }

    fn audio_path(&self, fp: &str, key: &str, version: u32) -> PathBuf {
        self.media_dir(fp)
            .join(format!("audio-a{version}{key}-{}.json", self.backend_tag))
    }

    fn sound_path(&self, fp: &str) -> PathBuf {
        self.media_dir(fp)
            .join(format!("sound-s{SOUND_VERSION}-{}.json", self.backend_tag))
    }

    fn entries_path(&self, fp: &str) -> PathBuf {
        self.media_dir(fp).join(format!(
            "entries-e{ENTRIES_VERSION}-{}.json",
            self.backend_tag
        ))
    }

    /// Where to start reading a source FFmpeg does not seek exactly, as learnt before.
    pub fn entries(&self, fp: &str) -> Option<Entries> {
        Self::read_json(&self.entries_path(fp))
    }

    pub fn put_entries(&self, fp: &str, e: &Entries) -> Result<(), String> {
        Self::write_json(&self.entries_path(fp), e)
    }

    /// `proxy`: the version of the proxy whose clock it is.
    fn clock_path(&self, fp: &str, proxy: Option<u32>) -> PathBuf {
        let of = proxy.map_or(String::new(), |v| format!("proxy-v{v}-"));
        self.media_dir(fp).join(format!(
            "{of}clock-c{CLOCK_VERSION}-{}.json",
            self.backend_tag
        ))
    }

    /// The clock of a source's video, or of its proxy of version `proxy`, as learnt before.
    pub fn clock(&self, fp: &str, proxy: Option<u32>) -> Option<Clock> {
        Self::read_json(&self.clock_path(fp, proxy))
    }

    pub fn put_clock(&self, fp: &str, proxy: Option<u32>, c: &Clock) -> Result<(), String> {
        Self::write_json(&self.clock_path(fp, proxy), c)
    }

    /// Where the gains that even out the light of a source are kept (D79).
    pub fn light_file(&self, fp: &str) -> PathBuf {
        crate::light::files(self.media_dir(fp), &self.backend_tag).1
    }

    /// The flicker of a source as measured before (`Some(None)`: it has none).
    pub fn light(&self, fp: &str) -> Option<Option<cinecut_media::flicker::Found>> {
        Self::read_json(&crate::light::files(self.media_dir(fp), &self.backend_tag).0)
    }

    pub fn put_light(
        &self,
        fp: &str,
        f: &Option<cinecut_media::flicker::Found>,
    ) -> Result<(), String> {
        Self::write_json(
            &crate::light::files(self.media_dir(fp), &self.backend_tag).0,
            f,
        )
    }

    fn follow_path(&self, fp: &str, key: &str) -> PathBuf {
        // k2: with the stretches where the boxes disagree.
        self.media_dir(fp).join(format!(
            "follow-k2-t{TRACK_VERSION}-{key}-{}.json",
            self.backend_tag
        ))
    }

    /// An object followed through a source, as found before; `key` names its definition
    /// (`follow::find`).
    pub fn follow(&self, fp: &str, key: &str) -> Option<Follow> {
        Self::read_json(&self.follow_path(fp, key))
    }

    pub fn put_follow(&self, fp: &str, key: &str, f: &Follow) -> Result<(), String> {
        Self::write_json(&self.follow_path(fp, key), f)
    }

    /// The picture analysis of a source; `key` is `crate::analysis_key` of its asset.
    pub fn video(&self, fp: &str, key: &str) -> Option<VideoAnalysis> {
        Self::read_json(&self.video_path(fp, key))
    }

    pub fn put_video(&self, fp: &str, key: &str, a: &VideoAnalysis) -> Result<(), String> {
        Self::write_json(&self.video_path(fp, key), a)
    }

    /// The sound analysis of a source; `key` is `crate::sound_key` of its asset ("" for a render
    /// of the engine's own).
    ///
    /// One made by version 3, before bars, is read when there is none of this version: it
    /// measured everything else as this one does, so beats, levels and loudness stay as they
    /// were until the sound is analyzed again (`AudioAnalysis::downbeats` is `None` for it).
    pub fn audio(&self, fp: &str, key: &str) -> Option<AudioAnalysis> {
        Self::read_json(&self.audio_path(fp, key, AUDIO_ANALYSIS_VERSION))
            .or_else(|| Self::read_json(&self.audio_path(fp, key, AUDIO_BEFORE_BARS)))
            .filter(|a: &AudioAnalysis| a.version <= AUDIO_ANALYSIS_VERSION)
    }

    pub fn put_audio(&self, fp: &str, key: &str, a: &AudioAnalysis) -> Result<(), String> {
        Self::write_json(&self.audio_path(fp, key, AUDIO_ANALYSIS_VERSION), a)
    }

    /// How far after its container's start a source's sound starts, as learnt before.
    pub fn sound(&self, fp: &str) -> Option<Time> {
        Self::read_json::<SoundStart>(&self.sound_path(fp)).map(|s| s.after)
    }

    pub fn put_sound(&self, fp: &str, after: Time) -> Result<(), String> {
        Self::write_json(&self.sound_path(fp), &SoundStart { after })
    }

    /// Annotations of a source from every project that annotated it (the cross-project
    /// library), keyed by its fingerprint.
    pub fn notes(&self, fp: &str) -> Vec<LibraryNote> {
        Self::read_json(&self.media_dir(fp).join("notes.json")).unwrap_or_default()
    }

    pub fn put_notes(&self, fp: &str, notes: &[LibraryNote]) -> Result<(), String> {
        Self::write_json(&self.media_dir(fp).join("notes.json"), &notes)
    }

    fn transcript_path(&self, fp: &str, model_key: &str) -> PathBuf {
        let safe: String = model_key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        self.media_dir(fp).join(format!("transcript-{safe}.json"))
    }

    /// Transcript of a source by the model with this cache key (`Transcriber::key`).
    pub fn transcript(&self, fp: &str, model_key: &str) -> Option<Transcript> {
        Self::read_json::<Transcript>(&self.transcript_path(fp, model_key))
            .filter(|t| t.version == TRANSCRIPT_VERSION)
    }

    pub fn put_transcript(&self, fp: &str, model_key: &str, t: &Transcript) -> Result<(), String> {
        Self::write_json(&self.transcript_path(fp, model_key), t)
    }

    /// Start of the file names of all checks of a source by one model.
    fn hearing_prefix(model_key: &str) -> String {
        let safe: String = model_key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        format!("hearing-v{HEARING_VERSION}-{safe}-")
    }

    fn hearing_path(&self, fp: &str, model_key: &str, from: Time, to: Time) -> PathBuf {
        let prefix = Self::hearing_prefix(model_key);
        self.media_dir(fp)
            .join(format!("{prefix}{}-{}.json", from.0, to.0))
    }

    /// Checked speech of exactly this source range by the model with this cache key.
    pub fn hearing(&self, fp: &str, model_key: &str, from: Time, to: Time) -> Option<Hearing> {
        Self::read_json::<Hearing>(&self.hearing_path(fp, model_key, from, to))
            .filter(|h| h.version == HEARING_VERSION)
    }

    /// Every checked range of a source by this model, by start time.
    pub fn hearings(&self, fp: &str, model_key: &str) -> Vec<Hearing> {
        let prefix = Self::hearing_prefix(model_key);
        let Ok(dir) = std::fs::read_dir(self.media_dir(fp)) else {
            return Vec::new();
        };
        let mut all: Vec<Hearing> = dir
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name.starts_with(&prefix) && name.ends_with(".json")
            })
            .filter_map(|e| Self::read_json::<Hearing>(&e.path()))
            .filter(|h| h.version == HEARING_VERSION)
            .collect();
        all.sort_by_key(|h| (h.from, h.to));
        all
    }

    pub fn put_hearing(&self, fp: &str, model_key: &str, h: &Hearing) -> Result<(), String> {
        Self::write_json(&self.hearing_path(fp, model_key, h.from, h.to), h)
    }

    fn loudness_path(&self, kind: &str, key: &str) -> PathBuf {
        let safe: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        self.root.join("loudness").join(format!(
            "{kind}-{safe}-a{AUDIO_BEFORE_BARS}-{}-{}.json",
            self.render_tag, self.backend_tag
        ))
    }

    /// `kind` is `mix` (keyed by the content id without the loudness target) or `render`
    /// (a full render of a project state, keyed by its content id).
    pub fn loudness(&self, kind: &str, key: &str) -> Option<Loudness> {
        Self::read_json(&self.loudness_path(kind, key))
    }

    pub fn put_loudness(&self, kind: &str, key: &str, l: &Loudness) -> Result<(), String> {
        Self::write_json(&self.loudness_path(kind, key), l)
    }

    /// `look` keys the RGB conversion (`decode::Look::key`).
    fn frame_path(&self, fp: &str, t: Time, w: u32, h: u32, look: u64) -> PathBuf {
        self.media_dir(fp)
            .join("frames")
            .join(format!("{}_{w}x{h}_{look:016x}.ppm", t.0))
    }

    pub fn frame(&self, fp: &str, t: Time, w: u32, h: u32, look: u64) -> Option<Image> {
        let bytes = std::fs::read(self.frame_path(fp, t, w, h, look)).ok()?;
        let header = format!("P6\n{w} {h}\n255\n");
        let body = bytes.strip_prefix(header.as_bytes())?;
        Image::from_rgb(w, h, body.to_vec())
    }

    pub fn put_frame(&self, fp: &str, t: Time, look: u64, img: &Image) {
        let p = self.frame_path(fp, t, img.w, img.h, look);
        if let Some(dir) = p.parent()
            && Self::ensure(dir).is_err()
        {
            return;
        }
        let mut bytes = format!("P6\n{} {}\n255\n", img.w, img.h).into_bytes();
        bytes.extend_from_slice(&img.px);
        let _ = write_atomic(&p, &bytes);
    }

    fn picture_path(&self, fp: &str) -> PathBuf {
        self.media_dir(fp)
            .join(format!("picture-p{STILL_VERSION}.json"))
    }

    /// What the picture file of fingerprint `fp` is, as read before.
    pub fn picture(&self, fp: &str) -> Option<cinecut_model::project::Picture> {
        Self::read_json(&self.picture_path(fp))
    }

    pub fn put_picture(&self, fp: &str, p: &cinecut_model::project::Picture) -> Result<(), String> {
        Self::write_json(&self.picture_path(fp), p)
    }

    /// Where the copy of the picture of fingerprint `fp` prepared within `w` x `h` is kept; its
    /// folder is made.
    pub fn still_file(&self, fp: &str, (w, h): (u32, u32)) -> Result<PathBuf, String> {
        let dir = self.root.join("stills");
        Self::ensure(&dir)?;
        let safe: String = fp
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        Ok(dir.join(format!("{safe}-{w}x{h}-p{STILL_VERSION}.png")))
    }

    /// Remove the least recently used prepared pictures while their folder is larger than `cap`
    /// bytes; those used within the last hour stay (a render may be reading them), and so do
    /// files of preparations that are still being written.
    pub fn trim_stills(&self, cap: u64) {
        trim_lru(&self.root.join("stills"), cap, |name| {
            !name.starts_with('.') && name.ends_with(".png")
        });
    }

    pub fn preview_path(&self, content_id: &str) -> Result<PathBuf, String> {
        Self::ensure(&self.root.join("previews"))?;
        Ok(self.preview_file(content_id))
    }

    /// Where the preview of `content_id` is kept, without making the folder.
    pub fn preview_file(&self, content_id: &str) -> PathBuf {
        let safe: String = content_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        (self.root.join("previews")).join(format!("{safe}-{}.mp4", self.render_tag))
    }

    /// Whether the preview `path` is in the cache; marks it as just used.
    pub fn use_preview(&self, path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        if let Ok(f) = std::fs::File::options().append(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
        true
    }

    /// Remove the least recently used previews while the folder is larger than `cap` bytes, and
    /// unfinished files of renders that were killed. Previews of `content_id` made by this
    /// renderer stay, and so does everything used within the last hour: the call at work, another
    /// process or a person may be reading it.
    pub fn trim_previews(&self, content_id: &str, cap: u64) {
        let Ok(entries) = std::fs::read_dir(self.root.join("previews")) else {
            return;
        };
        let now = SystemTime::now();
        let current = format!("-{}.mp4", self.render_tag);
        let (mut total, mut old) = (0u64, Vec::new());
        for e in entries.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let used = m.modified().unwrap_or(now);
            let resting = now.duration_since(used).is_ok_and(|d| d > PREVIEW_IN_USE);
            if resting && name.ends_with(".part.mp4") && std::fs::remove_file(e.path()).is_ok() {
                continue;
            }
            total += m.len();
            if resting && !(name.starts_with(content_id) && name.ends_with(&current)) {
                old.push((used, m.len(), e.path()));
            }
        }
        old.sort();
        for (_, len, path) in old {
            if total <= cap {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }
}

/// Remove the files of `dir` that `ours` accepts, least recently used first, while those add up
/// to more than `cap` bytes; files used within the last hour stay.
fn trim_lru(dir: &Path, cap: u64, ours: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let (mut total, mut old) = (0u64, Vec::new());
    for e in entries.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        if !m.is_file() || !ours(&name) {
            continue;
        }
        total += m.len();
        let used = m.modified().unwrap_or(now);
        if now.duration_since(used).is_ok_and(|d| d > PREVIEW_IN_USE) {
            old.push((used, m.len(), e.path()));
        }
    }
    old.sort();
    for (_, len, path) in old {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

/// Marks `path` as just used (for `trim_lru`).
pub fn touch(path: &Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_perception::video::Shot;

    #[test]
    fn analysis_and_frames_round_trip() {
        let d = std::env::temp_dir().join(format!("cinecut-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let c = Cache::new(d.clone(), "9.0.2");
        assert!(c.video("abc-1", "").is_none());
        let v = VideoAnalysis {
            version: ANALYSIS_VERSION,
            frames: 3,
            duration: Time::from_secs(1),
            shots: vec![Shot {
                n: 1,
                start: Time::ZERO,
                end: Time::from_secs(1),
                rep: Time::ZERO,
                motion: 1.0,
                luma: 2.0,
                sharpness: Some(120.0),
            }],
            black: vec![],
            frozen: vec![],
            gradual: vec![],
        };
        c.put_video("abc-1", "", &v).unwrap();
        assert_eq!(c.video("abc-1", ""), Some(v));
        assert_eq!(c.video("abc-1", "-e1"), None);
        assert!(c.video_path("abc-1", "").to_string_lossy().contains("ff9"));
        let img = Image::new(4, 2, [1, 2, 3]);
        c.put_frame("abc-1", Time::from_secs(2), 7, &img);
        assert_eq!(c.frame("abc-1", Time::from_secs(2), 4, 2, 7), Some(img));
        assert!(c.frame("abc-1", Time::from_secs(2), 8, 2, 7).is_none());
        assert!(
            c.frame("abc-1", Time::from_secs(2), 4, 2, 0).is_none(),
            "decoded another way"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn renders_kept_by_content_belong_to_the_renderer_version() {
        let d = std::env::temp_dir().join(format!("cinecut-renders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let now = Cache::new(d.clone(), "9.0.2");
        let next = Cache::new(d.clone(), "9.0.2")
            .with_render_version(cinecut_media::render::RENDER_VERSION + 1);
        assert_ne!(now.preview_file("abc1"), next.preview_file("abc1"));
        let l = Loudness {
            lufs: Some(-20.0),
            peak_db: -3.0,
        };
        for kind in ["mix", "render"] {
            now.put_loudness(kind, "abc1", &l).unwrap();
            assert_eq!(now.loudness(kind, "abc1"), Some(l));
            assert_eq!(
                next.loudness(kind, "abc1"),
                None,
                "{kind} of the older renderer"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn previews_make_room_oldest_first_and_never_the_current_state() {
        let d = std::env::temp_dir().join(format!("cinecut-previews-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let c = Cache::new(d.clone(), "9.0.2");
        let old = c
            .clone()
            .with_render_version(cinecut_media::render::RENDER_VERSION - 1);
        let hours = |h: u64| SystemTime::now() - Duration::from_secs(h * 3600);
        let put = |path: PathBuf, used: SystemTime| {
            std::fs::write(&path, [0u8; 100]).unwrap();
            let f = std::fs::File::options().append(true).open(&path).unwrap();
            f.set_modified(used).unwrap();
            path
        };
        let a = put(c.preview_path("aaaa").unwrap(), hours(9));
        let a_range = put(c.preview_file("aaaar3x9"), hours(8));
        let a_before_a_fix = put(old.preview_file("aaaa"), hours(7));
        let b = put(c.preview_file("bbbb"), hours(6));
        let e = put(c.preview_file("eeee"), hours(5));
        let fresh = put(c.preview_file("ffff"), SystemTime::now());
        let killed = put(d.join("v1/previews/.bbbb.mp4.77-5.part.mp4"), hours(4));
        let at_work = put(
            d.join("v1/previews/.cccc.mp4.78-6.part.mp4"),
            SystemTime::now(),
        );
        let left = || {
            [
                &a,
                &a_range,
                &a_before_a_fix,
                &b,
                &e,
                &fresh,
                &killed,
                &at_work,
            ]
            .map(|p| p.is_file())
        };
        // Room for all but one: the oldest that is not of the current state goes, and the file
        // of a killed render whatever the size.
        c.trim_previews("aaaa", 600);
        assert_eq!(left(), [true, true, false, true, true, true, false, true]);
        // Used again: the other one is the oldest now.
        assert!(c.use_preview(&b) && !c.use_preview(&killed));
        c.trim_previews("aaaa", 500);
        assert_eq!(left(), [true, true, false, true, false, true, false, true]);
        // No room at all: the current state's and those in use stay.
        c.trim_previews("aaaa", 0);
        assert_eq!(left(), [true, true, false, true, false, true, false, true]);
        c.trim_previews("dddd", 0);
        assert_eq!(
            left(),
            [false, false, false, true, false, true, false, true]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn probe_entries_of_another_version_are_probed_again() {
        let d = std::env::temp_dir().join(format!("cinecut-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let file = d.join("a.mp4");
        std::fs::write(&file, b"not media").unwrap();
        let c = Cache::new(d.join("cache"), "9.0.2");
        let media = MediaInfo {
            container: "mov,mp4".into(),
            duration: Time::from_secs(1),
            start: Time::ZERO,
            size_bytes: 9,
            bit_rate: None,
            video: None,
            audio: None,
            audio_streams: 0,
        };
        c.probe_put(&file, "fp-1", &media);
        assert_eq!(c.probe_get(&file), Some(("fp-1".into(), media)));
        // An entry written before probe results were versioned.
        let entry = c.probe_path(&file);
        let old = std::fs::read_to_string(&entry)
            .unwrap()
            .replace(&format!("\"version\":{PROBE_VERSION},"), "");
        assert!(!old.contains("\"version\""), "{old}");
        std::fs::write(&entry, old).unwrap();
        assert!(c.probe_get(&file).is_none(), "metadata is probed again");
        assert_eq!(
            c.unchanged(&file, "fp-1"),
            Some(true),
            "its fingerprint still counts"
        );
        assert_eq!(c.unchanged(&file, "fp-2"), Some(false));
        let _ = std::fs::remove_dir_all(&d);
    }
}
