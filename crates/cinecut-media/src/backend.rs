//! FFmpeg/FFprobe discovery and capability detection.

use crate::error::MediaError;
use crate::process::{self, CancelToken, Limits};
use serde::Serialize;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Filters the render planner and analyzers rely on.
pub const REQUIRED_FILTERS: &[&str] = &[
    "fps",
    "scale",
    "pad",
    "setsar",
    "format",
    "trim",
    "atrim",
    "tpad",
    "apad",
    "aresample",
    "aformat",
    "concat",
    "fade",
    "afade",
    "volume",
    "color",
    "anullsrc",
    "setpts",
    "asetpts",
    "showinfo",
    "amix",
    "adelay",
    "xfade",
    "acrossfade",
    "settb",
    "alimiter",
    "overlay",
    "crop",
    "lut",
    "atempo",
    "asetnsamples",
    "geq",
    "setparams",
];

/// H.264 encoders in order of preference, then a universally available fallback.
pub const VIDEO_ENCODERS: &[&str] = &[
    "libx264",
    "h264_videotoolbox",
    "libopenh264",
    "h264_mf",
    "mpeg4",
];

/// Oldest FFmpeg release Cinecut supports, as (major, minor). CI tests 6.1 (Ubuntu 24.04) and
/// the current Homebrew release; older versions are not tested.
pub const MIN_FFMPEG: (u32, u32) = (6, 0);

/// `major.minor` of an `ffmpeg -version` token such as `6.1.1-3ubuntu5`, `7.0`, `n6.1.2` or
/// `6.0-full_build-www.gyan.dev`. Development snapshots (`N-112345-g…`, dates) give `None`.
pub fn parse_version(v: &str) -> Option<(u32, u32)> {
    let v = v.strip_prefix('n').unwrap_or(v);
    let (major, rest) = v.split_once('.')?;
    let minor: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) || minor.is_empty() {
        return None;
    }
    let major: u32 = major.parse().ok()?;
    // Release majors are small; a year-like number is a dated snapshot, not a release.
    if major >= 100 {
        return None;
    }
    Some((major, minor.parse().ok()?))
}

/// Result of comparing the detected FFmpeg version with [`MIN_FFMPEG`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionCheck {
    Supported,
    TooOld,
    /// The version string is not a release number (e.g. a git build), so it cannot be checked.
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub ffmpeg: String,
    pub ffprobe: String,
    pub version: String,
    pub video_encoder: Option<String>,
    pub aac: bool,
    pub missing_filters: Vec<String>,
    /// Hardware decoders this build offers (`ffmpeg -hwaccels`).
    pub hwaccels: Vec<String>,
    /// `zscale` and `tonemap` are present, so HDR sources can be tone-mapped.
    pub tonemap: bool,
}

impl Capabilities {
    /// The hardware decoder to use for analysis decodes of a stream, if any: VideoToolbox for
    /// HEVC with more than 8 bits per sample. Measured on Apple M3 Pro (FFmpeg 9.0.2, 64x36
    /// analysis decode): 10-bit HEVC 1.3-1.8x faster in hardware, 8-bit H.264 and HEVC
    /// 1.5-6.5x slower, so everything else stays in software. Other hardware decoders (VAAPI)
    /// are not used: not measured. `CINECUT_HWACCEL=off` turns it off.
    pub fn analysis_hwaccel(&self, codec: &str, pix_fmt: Option<&str>) -> Option<&'static str> {
        let deep = pix_fmt.is_some_and(|f| {
            f.contains("p10") || f.contains("p12") || f.starts_with("p010") || f.starts_with("p012")
        });
        (codec == "hevc" && deep).then_some(())?;
        self.videotoolbox()
    }

    /// The hardware decoder for the read of a proxy's source, if any: VideoToolbox for H.264 and
    /// HEVC in 4:2:0 at 8 and 10 bits. Measured on an Apple M2 Pro (FFmpeg 9.1, 4K at 59.94 fps
    /// to a 720p proxy, D65): 3.5x faster for 8-bit HEVC, 3.7x for 10-bit, 1.9x for H.264 (1.1x
    /// at 1080p), a third of the CPU, and frames the same bit for bit. Other codecs and formats
    /// are not measured.
    /// `CINECUT_HWACCEL=off` turns it off.
    pub fn proxy_hwaccel(&self, codec: &str, pix_fmt: Option<&str>) -> Option<&'static str> {
        let formats = ["yuv420p", "yuvj420p", "yuv420p10le"];
        let measured =
            matches!(codec, "h264" | "hevc") && pix_fmt.is_some_and(|f| formats.contains(&f));
        measured.then_some(())?;
        self.videotoolbox()
    }

    /// VideoToolbox, when this FFmpeg has it and `CINECUT_HWACCEL` does not turn it off.
    fn videotoolbox(&self) -> Option<&'static str> {
        if crate::config::var("CINECUT_HWACCEL").is_some_and(|v| v == "off" || v == "0") {
            return None;
        }
        self.hwaccels
            .iter()
            .any(|h| h == "videotoolbox")
            .then_some("videotoolbox")
    }

    pub fn can_render(&self) -> bool {
        self.video_encoder.is_some() && self.aac && self.missing_filters.is_empty()
    }

    pub fn version_check(&self) -> VersionCheck {
        match parse_version(&self.version) {
            Some(v) if v >= MIN_FFMPEG => VersionCheck::Supported,
            Some(_) => VersionCheck::TooOld,
            None => VersionCheck::Unknown,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Backend {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub caps: Capabilities,
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Locate an executable: explicit env override (`CINECUT_FFMPEG` / `CINECUT_FFPROBE`), then
/// `PATH`.
pub fn find_tool(base: &str, env_var: &str) -> Option<PathBuf> {
    if let Some(p) = crate::config::var_os(env_var) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let name = exe_name(base);
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(&name))
            .find(|p| p.is_file())
    })
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn text_of(program: &Path, list: &[&str]) -> Result<String, MediaError> {
    let (out, fin) = process::run(program, &args(list), Limits::secs(20), &CancelToken::new())?;
    process::check(&fin, &format!("{} {}", program.display(), list.join(" ")))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// What decides the bytes an FFmpeg build writes for the same arguments, as a text to key kept
/// output by (`Backend::build`).
fn build_of(ffmpeg: &Path, encoder: Option<&str>) -> String {
    let stat = std::fs::metadata(ffmpeg).ok().map(|m| {
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        (m.len(), mtime)
    });
    let hash = |b: &[u8]| format!("{:016x}", cinecut_model::project::fnv1a64(b));
    let quiet = |list: &[&str]| {
        process::run(ffmpeg, &args(list), Limits::secs(20), &CancelToken::new())
            .ok()
            .filter(|(_, fin)| process::check(fin, "").is_ok())
            .map_or_else(|| "?".to_string(), |(out, _)| hash(&out))
    };
    // The versions of its libraries and how it was built (beside the next run).
    let (version, encoder) = std::thread::scope(|s| {
        let version = s.spawn(|| quiet(&["-hide_banner", "-version"]));
        let encoder = encoder_of(&quiet, encoder);
        (version.join().unwrap_or_else(|_| "?".into()), encoder)
    });
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    format!("{version} {encoder} cores={cores} exe={stat:?}")
}

/// The encoder's part of `build_of`. libx264 is a library of its own, which can change under
/// the same FFmpeg: a frame of it holds its version and settings. Its output also depends on
/// the number of its threads, which follows the cores (measured: automatic threads and 4 give
/// other bytes), so `build_of` adds those.
fn encoder_of(quiet: &dyn Fn(&[&str]) -> String, encoder: Option<&str>) -> String {
    match encoder {
        Some("libx264") => quiet(&[
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=s=64x64:r=1:d=1",
            "-frames:v",
            "1",
            "-c:v",
            "libx264",
            "-f",
            "h264",
            "pipe:1",
        ]),
        Some(other) => other.to_string(),
        None => "-".to_string(),
    }
}

impl Backend {
    /// What decides the bytes this FFmpeg writes for given arguments, beyond its version: its
    /// libraries and build, the library of libx264 and the cores its threads follow. Learnt
    /// once per FFmpeg executable (two short runs) and kept for the process; an executable
    /// replaced on disk is learnt again.
    pub fn build(&self) -> String {
        use std::collections::BTreeMap;
        use std::sync::Mutex;
        type Known = BTreeMap<(PathBuf, String, Option<String>), String>;
        static KNOWN: Mutex<Known> = Mutex::new(BTreeMap::new());
        let stat = std::fs::metadata(&self.ffmpeg)
            .ok()
            .map(|m| format!("{} {:?}", m.len(), m.modified().ok()))
            .unwrap_or_default();
        let at = (self.ffmpeg.clone(), stat, self.caps.video_encoder.clone());
        if let Some(b) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&at) {
            return b.clone();
        }
        let b = build_of(&self.ffmpeg, self.caps.video_encoder.as_deref());
        (KNOWN.lock().unwrap_or_else(|e| e.into_inner())).insert(at, b.clone());
        b
    }

    pub fn detect() -> Result<Backend, MediaError> {
        let ffmpeg = find_tool("ffmpeg", "CINECUT_FFMPEG").ok_or_else(|| {
            MediaError::Missing(
                "ffmpeg not found on PATH (install FFmpeg or set CINECUT_FFMPEG)".into(),
            )
        })?;
        let ffprobe = find_tool("ffprobe", "CINECUT_FFPROBE").ok_or_else(|| {
            MediaError::Missing(
                "ffprobe not found on PATH (install FFmpeg or set CINECUT_FFPROBE)".into(),
            )
        })?;
        // Four short runs, side by side: each is mostly the start of FFmpeg (about 50 ms), and
        // every command of the CLI begins with them.
        let asks: [&[&str]; 4] = [
            &["-hide_banner", "-version"],
            &["-hide_banner", "-encoders"],
            &["-hide_banner", "-filters"],
            &["-hide_banner", "-hwaccels"],
        ];
        let [version_text, encoders, filters, hwaccels] = std::thread::scope(|s| {
            asks.map(|list| s.spawn(|| text_of(&ffmpeg, list)))
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(MediaError::Io("a detection run panicked".into())))
                })
        });
        let version_text = version_text?;
        let version = version_text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("ffmpeg version "))
            .map(|v| v.split_whitespace().next().unwrap_or(v).to_string())
            .unwrap_or_else(|| "unknown".into());
        let encoders = encoders?;
        let enc_names: BTreeSet<&str> = encoders
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        let filters = filters?;
        let filter_names: BTreeSet<&str> = filters
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        let video_encoder = VIDEO_ENCODERS
            .iter()
            .find(|e| enc_names.contains(**e))
            .map(|s| s.to_string());
        let missing_filters = REQUIRED_FILTERS
            .iter()
            .filter(|f| !filter_names.contains(**f))
            .map(|s| s.to_string())
            .collect();
        let hwaccels = hwaccels
            .map(|t| {
                t.lines()
                    .skip(1)
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let caps = Capabilities {
            ffmpeg: ffmpeg.display().to_string(),
            ffprobe: ffprobe.display().to_string(),
            version,
            video_encoder,
            aac: enc_names.contains("aac"),
            missing_filters,
            hwaccels,
            tonemap: filter_names.contains("zscale") && filter_names.contains("tonemap"),
        };
        Ok(Backend {
            ffmpeg,
            ffprobe,
            caps,
        })
    }

    /// Input argument for a local file. The `file:` protocol prefix stops FFmpeg from
    /// interpreting names such as `http://...`, `concat:...` or `-x` as URLs or options.
    pub fn input(path: &Path) -> OsString {
        let mut s = OsString::from("file:");
        s.push(path.as_os_str());
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(version: &str) -> Capabilities {
        Capabilities {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            version: version.into(),
            video_encoder: Some("libx264".into()),
            aac: true,
            missing_filters: Vec::new(),
            hwaccels: Vec::new(),
            tonemap: false,
        }
    }

    #[test]
    fn hardware_decode_only_for_deep_hevc() {
        let mut c = caps("9.0.2");
        assert_eq!(
            c.analysis_hwaccel("hevc", Some("yuv420p10le")),
            None,
            "not offered"
        );
        c.hwaccels = vec!["videotoolbox".into()];
        assert_eq!(
            c.analysis_hwaccel("hevc", Some("yuv420p10le")),
            Some("videotoolbox")
        );
        assert_eq!(
            c.analysis_hwaccel("hevc", Some("p010le")),
            Some("videotoolbox")
        );
        assert_eq!(c.analysis_hwaccel("hevc", Some("yuv420p")), None);
        assert_eq!(c.analysis_hwaccel("h264", Some("yuv420p10le")), None);
        assert_eq!(c.analysis_hwaccel("hevc", None), None);
    }

    #[test]
    fn proxies_decode_measured_h264_and_hevc_in_hardware() {
        let mut c = caps("9.1");
        assert_eq!(
            c.proxy_hwaccel("hevc", Some("yuv420p")),
            None,
            "not offered"
        );
        c.hwaccels = vec!["videotoolbox".into()];
        for (codec, format) in [
            ("hevc", "yuv420p"),
            ("hevc", "yuv420p10le"),
            ("h264", "yuv420p"),
            ("h264", "yuvj420p"),
        ] {
            assert_eq!(
                c.proxy_hwaccel(codec, Some(format)),
                Some("videotoolbox"),
                "{codec} {format}"
            );
        }
        for (codec, format) in [
            ("hevc", Some("yuv422p10le")),
            ("prores", Some("yuv422p10le")),
            ("vp9", Some("yuv420p")),
            ("h264", None),
        ] {
            assert_eq!(c.proxy_hwaccel(codec, format), None, "{codec} {format:?}");
        }
        c.hwaccels = vec!["vaapi".into()];
        assert_eq!(
            c.proxy_hwaccel("h264", Some("yuv420p")),
            None,
            "not measured"
        );
    }

    #[test]
    fn parses_release_versions() {
        assert_eq!(parse_version("6.1.1-3ubuntu5"), Some((6, 1)));
        assert_eq!(parse_version("9.0.2"), Some((9, 0)));
        assert_eq!(parse_version("7.0"), Some((7, 0)));
        assert_eq!(parse_version("n6.1.2"), Some((6, 1)));
        assert_eq!(parse_version("6.0-full_build-www.gyan.dev"), Some((6, 0)));
        assert_eq!(parse_version("4.4.2-0ubuntu0.22.04.1"), Some((4, 4)));
        assert_eq!(parse_version("5.1.4"), Some((5, 1)));
    }

    #[test]
    fn snapshots_are_unknown() {
        for v in [
            "N-112345-g1a2b3c4d5e",
            "2024-01-15-git-abcdef",
            "2024.01",
            "git-2023-06-01-abcdef",
            "unknown",
            "",
            "6",
            "6.x",
        ] {
            assert_eq!(parse_version(v), None, "{v}");
        }
    }

    #[test]
    fn checks_against_the_minimum() {
        assert_eq!(caps("6.0").version_check(), VersionCheck::Supported);
        assert_eq!(
            caps("6.1.1-3ubuntu5").version_check(),
            VersionCheck::Supported
        );
        assert_eq!(caps("9.0.2").version_check(), VersionCheck::Supported);
        assert_eq!(caps("5.1.4").version_check(), VersionCheck::TooOld);
        assert_eq!(caps("4.4.2").version_check(), VersionCheck::TooOld);
        assert_eq!(
            caps("N-112345-g1a2b3c").version_check(),
            VersionCheck::Unknown
        );
    }
}
