//! Xciter's player for Windows, macOS and Linux.
#![warn(missing_docs)]
pub use xciter_license as license;
pub use xciter_sound::{dither, dsp, sound};
pub mod engine;
pub mod library;
pub mod now_playing;
pub mod player;
pub mod remote;
pub mod share;
pub mod song_details;
pub mod sync;
pub mod tour;
