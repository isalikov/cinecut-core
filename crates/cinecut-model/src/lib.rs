//! cinecut-model: the timeline kernel.
//!
//! Exact time (`time`), the versioned project model (`project`), transactional history
//! (`history`), structural validation and analysis-free lint (`validate`), state diffs
//! (`diff`), backend-independent render planning (`plan`) and where it starts reading sources
//! FFmpeg does not seek exactly (`entry`), the time map of a clip (`pace`: speed, speed keys,
//! freezes), speech transcripts (`transcript`),
//! agreement between repeated recognitions (`hearing`), the stored form of drawings and
//! effects (`effect`, `fx`) and of objects followed (`follow`). No I/O, no processes, no media
//! backend: everything here is deterministic and unit-testable.

pub mod diff;
pub mod duck;
pub mod edl;
pub mod effect;
pub mod entry;
pub mod fcpxml;
pub mod follow;
pub mod fx;
pub mod hearing;
pub mod history;
pub mod look;
pub mod otio;
pub mod pace;
pub mod plan;
pub mod project;
pub mod subtitle;
pub mod text;
pub mod time;
pub mod transcript;
pub mod validate;

pub use history::Session;
pub use plan::{RenderPlan, Segment, SegmentSource};
pub use project::{
    Annotation, Asset, AudioInfo, Clip, Item, MediaInfo, Placed, PlacedKind, Project, Scalar,
    Settings, VideoInfo,
};
pub use time::{FLICKS, Rate, Time};
pub use validate::{Diagnostic, Severity};
