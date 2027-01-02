//! cinecut-media: the replaceable media backend (FFmpeg/FFprobe subprocesses).
//!
//! Cinecut owns timeline semantics, validation and render planning (`cinecut-model`); this
//! crate only executes: probing (`probe`), where reading starts in sources FFmpeg does not seek
//! exactly (`entry`), frame and sample decoding for perception (`decode`), the frames following
//! an object reads (`follow`), the flicker of artificial light (`flicker`),
//! compiling/executing/verifying render plans (`render`), pictures painted before
//! a render (`painted`: drawn sources and effects, through painters the engine provides), the
//! sound of clips with speed keys or freezes (`stretched`), and optional speech transcription
//! (`transcribe`, whisper.cpp). All processes run
//! through `process`, which never uses a shell and enforces timeouts and cancellation.

pub mod backend;
pub mod config;
pub mod decode;
pub mod entry;
pub mod error;
pub mod flicker;
pub mod follow;
pub mod fonts;
mod lock;
pub mod painted;
pub mod pictures;
pub mod probe;
pub mod process;
pub mod proxy;
pub mod render;
pub mod still;
pub mod stretched;
mod tmp;
pub mod transcribe;

pub use backend::{Backend, Capabilities, MIN_FFMPEG, VersionCheck};
pub use error::MediaError;
pub use painted::{NoPainters, Painter, Painters, Picture};
pub use process::CancelToken;
pub use render::{Profile, RenderReport};
pub use transcribe::{Transcriber, WhisperCpp};
