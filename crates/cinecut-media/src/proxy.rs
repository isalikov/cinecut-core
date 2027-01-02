//! Proxies: light copies of heavy sources (4K, 10-bit HEVC) for looking and previewing.
//!
//! A proxy is the source as Cinecut's renders see it — the conversions of `render` applied
//! (non-square pixels stretched, BT.601 and full range converted, HDR tone-mapped), tagged SDR
//! BT.709 — fitted into `PROXY_MAX`, with every frame kept at its timestamp in the source's time
//! base (source time 0 at the container's start, like Cinecut's source time). H.264 with a key
//! frame every 12 frames and no B-frames makes frame extraction cheap; the sound is AAC. Final
//! renders never use proxies.

use crate::backend::Backend;
use crate::entry::{self, Stream};
use crate::error::MediaError;
use crate::process::{self, CancelToken, Count, Limits};
use crate::render::{SDR709, convert, stretch, tonemap};
use cinecut_model::entry::Entries;
use cinecut_model::plan::SourcePicture;
use cinecut_model::project::AudioInfo;
use cinecut_model::time::Time;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// Proxies fit into this size.
pub const PROXY_MAX: (u32, u32) = (1280, 720);
/// Bump when the proxy recipe changes (cached proxies are rebuilt).
/// 2: the picture keeps the source's time base (before, its timestamps were rounded to the frame
/// rate, which moved MPEG-TS footage, whose picture starts off that grid, by up to half a frame).
pub const PROXY_VERSION: u32 = 2;

/// The size of a source's proxy: its display size fitted into `PROXY_MAX`, even.
pub fn proxy_size(display: (u32, u32)) -> (u32, u32) {
    crate::decode::fit_size(display.0, display.1, PROXY_MAX.0, PROXY_MAX.1)
}

fn os(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Bits a second for the sound of a proxy: 192k; mono 2 bits a sample, at most 96k, what a channel
/// of stereo gets. FFmpeg 9.1's AAC encoder never ends on mono sound that begins after silence at
/// about 4 bits a sample (192k at 44.1 and 48 kHz, 128k at 32 kHz). Renders are stereo, where it
/// ends at every rate tried.
fn sound_rate(sound: Option<&AudioInfo>) -> u32 {
    match sound {
        Some(a) if a.channels == 1 => (a.sample_rate * 2).min(96_000),
        _ => 192_000,
    }
}

/// Write the proxy of `src` (display size `display`, converted as `picture` says) to `out`,
/// through a temporary sibling, so a failed or cancelled build leaves nothing. Its timestamps
/// count from the source's container start, as source times do (`entries`, `entry::whole`).
/// The picture is decoded by `hwaccel` when given (`Capabilities::proxy_hwaccel`), and again in
/// software if that fails.
#[allow(clippy::too_many_arguments)]
pub fn make_proxy(
    backend: &Backend,
    src: &Path,
    entries: Option<&Entries>,
    picture: &SourcePicture,
    display: (u32, u32),
    sound: Option<&AudioInfo>,
    duration: Time,
    hwaccel: Option<&str>,
    out: &Path,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    if picture.hdr.is_some() && !backend.caps.tonemap {
        return Err(MediaError::Unsupported(
            "an HDR source needs FFmpeg's zscale (libzimg) to be tone-mapped into a proxy".into(),
        ));
    }
    let (w, h) = proxy_size(display);
    let abr = sound_rate(sound).to_string();
    let tmp = out.with_extension("part.mp4");
    let mut args = os(&["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    args.extend(os(&["-protocol_whitelist", "file"]));
    // Where FFmpeg corrects the clock of a source, picture and sound are read apart, as every
    // other reader reads them: where the clock jumps, it moves the streams it reads together by
    // what the first of them jumped, and the other would lie a few hundredths of a second from
    // where it lies when read alone.
    let apart = entries.is_some_and(|e| e.discont);
    let (video, audio) = match apart {
        true => (
            entry::whole(entries, &[Stream::Video]),
            entry::whole(entries, &[Stream::Audio]),
        ),
        false => {
            let read = entry::whole(entries, &[Stream::Video, Stream::Audio]);
            (read.clone(), read)
        }
    };
    // Where the options of the picture's input begin.
    let reader = args.len();
    args.extend(video.args);
    args.push("-i".into());
    args.push(Backend::input(src));
    if apart {
        args.extend(audio.args);
        args.push("-i".into());
        args.push(Backend::input(src));
    }
    let sound_of = if apart { "1:a:0?" } else { "0:a:0?" };
    args.extend(os(&["-map", "0:v:0", "-map", sound_of, "-vf"]));
    args.push(
        format!(
            "{}{}scale={w}:{h}:flags=bicubic{},{}setsar=1,format=yuv420p,{SDR709}",
            video.video.filters(),
            stretch(picture),
            convert(picture),
            tonemap(picture)
        )
        .into(),
    );
    let sound = audio.audio.filters();
    if let Some(chain) = sound.strip_suffix(',') {
        args.extend(["-af".into(), chain.into()]);
    }
    let video: &[&str] = if backend.caps.video_encoder.as_deref() == Some("libx264") {
        &["-c:v", "libx264", "-preset", "veryfast", "-crf", "20"]
    } else {
        &["-b:v", "8M"]
    };
    if video[0] != "-c:v" {
        let enc = backend.caps.video_encoder.clone().ok_or_else(|| {
            MediaError::Unsupported("no usable video encoder in this FFmpeg build".into())
        })?;
        args.extend(["-c:v".into(), enc.into()]);
    }
    args.extend(os(video));
    args.extend(os(&[
        "-g",
        "12",
        "-bf",
        "0",
        "-pix_fmt",
        "yuv420p",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
        "-enc_time_base:v",
        "demux",
        "-fps_mode",
        "passthrough",
        "-c:a",
        "aac",
        "-b:a",
        &abr,
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
    ]));
    args.push(tmp.as_os_str().to_os_string());
    let secs = duration.as_secs_f64().max(1.0);
    let attempt = |args: &[OsString]| {
        process::run_counted(
            &backend.ffmpeg,
            args,
            Limits {
                timeout: Duration::from_secs(120 + (secs * 20.0) as u64),
                max_stdout: 1 << 20,
            },
            cancel,
            Count::Micros((duration.as_secs_f64() * 1e6) as i64),
        )
        .and_then(|(_, fin)| process::check(&fin, "proxy"))
    };
    let mut fast = args.clone();
    args.splice(reader..reader, crate::decode::threads());
    let run = match hwaccel {
        Some(hw) => {
            fast.splice(reader..reader, ["-hwaccel".into(), hw.into()]);
            match attempt(&fast) {
                Err(e) if !matches!(e, MediaError::Cancelled) => {
                    let _ = std::fs::remove_file(&tmp);
                    attempt(&args)
                }
                r => r,
            }
        }
        None => attempt(&args),
    };
    if let Err(e) = run {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        MediaError::Io(format!("cannot move the proxy into place: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxies_fit_into_720p() {
        assert_eq!(proxy_size((3840, 2160)), (1280, 720));
        assert_eq!(proxy_size((2160, 3840)), (404, 720));
        assert_eq!(proxy_size((1280, 720)), (1280, 720));
    }

    #[test]
    fn mono_sound_gets_two_bits_a_sample() {
        let sound = |sample_rate, channels| AudioInfo {
            codec: "pcm_s16le".into(),
            sample_rate,
            channels,
            layout: None,
            duration: None,
        };
        let rate = |hz, channels| sound_rate(Some(&sound(hz, channels)));
        assert_eq!([rate(48_000, 1), rate(96_000, 1)], [96_000, 96_000]);
        assert_eq!([rate(44_100, 1), rate(8_000, 1)], [88_200, 16_000]);
        assert_eq!([rate(48_000, 2), rate(32_000, 6)], [192_000, 192_000]);
        assert_eq!(sound_rate(None), 192_000);
    }
}
