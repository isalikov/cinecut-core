//! Where FFmpeg starts reading a source whose container it does not seek exactly (D57).
//!
//! Seeking an MPEG-TS file, FFmpeg lands where the timestamps of any packet pass the time asked
//! for and starts decoding at the next key frame, so it may start up to a key frame interval too
//! late; and in MPEG-TS, MPEG-PS and Ogg it moves the timestamps of a seek by where the streams
//! it reads start, differently in FFmpeg 6 and 7 than from 8 on. These facts, learnt once from a
//! source's packets (`cinecut_media::entry`), let the renderer start reading at a byte where a
//! key frame begins, or earlier than asked, or at the start of the file, and count timestamps
//! from the time asked for in its graph. They are kept in the cache under the source's
//! fingerprint, never in the project. Times are whole microseconds from the file's clock, as
//! FFmpeg counts start times and seeks.

use serde::{Deserialize, Serialize};

/// How to start reading one source exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entries {
    /// The container's start: source time 0.
    pub start: i64,
    /// FFmpeg moves the timestamps of a seek by where the streams it reads start (MPEG-TS,
    /// MPEG-PS, Ogg). Reading from where no seek is made moves them by that start in every
    /// version.
    pub discont: bool,
    /// Where the first video stream and the first audio stream start, as FFmpeg reckons it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<i64>,
    /// The time base of the first video stream (seconds per unit, as a fraction): a graph moves
    /// its timestamps by whole units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tb: Option<(i64, i64)>,
    /// How far before the time asked for a seek of this container may be made so that it lands
    /// before it (Ogg). `None`: it may land anywhere after it, and the source is read from a row
    /// or from its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<i64>,
    /// Bytes where reading may start (MPEG-TS), ascending: each at a video key frame (at an audio
    /// packet in a file without video), with where the first video and audio packets from there
    /// on start. Only bytes where FFmpeg, told to read from the start of what follows, stays
    /// there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Row>,
}

/// A byte where reading may start, and the first video and audio times read from there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    #[serde(rename = "p")]
    pub pos: u64,
    #[serde(rename = "v", default, skip_serializing_if = "Option::is_none")]
    pub video: Option<i64>,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<i64>,
}
