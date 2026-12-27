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
    /// How far before the time asked for a seek of this source may be made so that it lands
    /// before it with every timestamp its own (Ogg whose only stream is Opus). `None`: it may land
    /// anywhere after it, or give the packets read first other times, and the source is read
    /// from a row or from its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<i64>,
    /// Bytes where reading may start (MPEG-TS), ascending: each at a video key frame (at an audio
    /// packet in a file without video), with where the first video and audio packets from there
    /// on start. Only bytes where FFmpeg, told to read from the start of what follows, stays
    /// there, and whose first packets have times of their own: a row whose first sound has none
    /// is kept without it, for the picture alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Row>,
}

/// A byte where reading may start, and the first video and audio times read from there (`None`:
/// that stream is not read from there).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    #[serde(rename = "p")]
    pub pos: u64,
    #[serde(rename = "v", default, skip_serializing_if = "Option::is_none")]
    pub video: Option<i64>,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<i64>,
}

/// The clock of a source's first video stream as FFmpeg reckons it (D58): its time base (seconds
/// per unit, as a fraction) and the container's start (whole microseconds of the file's clock,
/// source time 0). FFmpeg moves the timestamps of a seek by whole units of the time base, rounded,
/// and `setpts` cuts them to whole units again: a graph times the frames of a source whose time
/// base is coarser than 1/600 s from these numbers instead (`coarse`). Learnt once, kept in the
/// cache under the source's fingerprint, never in the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    pub tb: (i64, i64),
    pub start: i64,
}

impl Clock {
    /// Whether the time base is coarser than 1/600 s (AVI, MXF, Ogg Theora, MP4 written with a
    /// time scale of the frame rate): graphs then time its frames exactly. Finer ones keep the
    /// graphs they had, whose rounding moves a frame only where it lies within a unit of the time
    /// base of where the rule changes frames (docs/STATUS.md, Known limitations).
    pub fn coarse(&self) -> bool {
        let (num, den) = self.tb;
        num > 0 && den > 0 && num as i128 * 600 > den as i128
    }
}

#[cfg(test)]
mod tests {
    use super::Clock;

    #[test]
    fn coarse_clocks_are_coarser_than_1_600_s() {
        let c = |num, den| Clock {
            tb: (num, den),
            start: 0,
        };
        // A frame (AVI, MXF, Ogg Theora, MP4 with the rate as its time scale), 1/240 s.
        for tb in [(1, 25), (1001, 30000), (1, 24), (1, 50), (1, 240), (1, 599)] {
            assert!(c(tb.0, tb.1).coarse(), "{tb:?}");
        }
        // QuickTime's 1/600, milliseconds (Matroska), MP4 and MPEG-TS, and nonsense.
        for tb in [(1, 600), (1, 1000), (1, 12800), (1, 90000), (0, 1), (1, 0)] {
            assert!(!c(tb.0, tb.1).coarse(), "{tb:?}");
        }
    }
}
