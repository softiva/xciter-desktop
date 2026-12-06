//! Xciter's sound engine, shared by the desktop Player and Xciter DSP.
//!
//! It plays nothing and opens no device: [`dsp`] has the effects, the graphic equalizer and the output stage,
//! [`dither`] the noise-shaped rounding, and [`sound`] the saved sound with its profiles. The same arithmetic runs
//! in the phone apps, so changes to it must be discussed first, and `tests/golden` holds the output still.
#![warn(missing_docs)]
pub mod dither;
pub mod dsp;
pub mod sound;
