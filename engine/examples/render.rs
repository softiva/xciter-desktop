//! Renders audio through Xciter's sound, offline, for the website's before-and-after clips.
//!
//! `cargo run --release -p xciter-sound --example render -- <profile> <rate> <in.f32> <out.f32>`
//!
//! `<profile>` is `gentle`, `signature` or `bold`; the sound is the app's defaults with that profile (flat equalizer, Headroom
//! on). Input and output are raw interleaved stereo 32-bit float, little endian (ffmpeg's `f32le`). The output has the input's
//! length and lines up with it frame for frame: the chain's and the output stage's look-ahead is taken off the front.

use std::error::Error;
use std::fs;

use xciter_sound::dsp::{EffectsChain, GraphicEq, OutputStage};
use xciter_sound::sound::Sound;

/// Frames handed to the equalizer and output stage at a time.
const BLOCK: usize = 1024;
/// The bass look-ahead and the output limiter's look-ahead, each this long.
const LOOK_AHEAD_S: f64 = 0.005;
/// The profiles a clip can be rendered with.
const NAMED: [&str; 3] = ["gentle", "signature", "bold"];

/// How many frames the output lags the input: the two look-aheads, and the time the music is held for the bass.
fn latency(rate: f64) -> usize {
    2 * (LOOK_AHEAD_S * rate).round() as usize
        + (xciter_sound::dsp::HARMONIC_HOLD_S * rate).round() as usize
}

/// Runs stereo frames through the effects, the equalizer and the output stage, in the player's order, and lines the result up
/// with the input.
fn render(input: &[[f32; 2]], rate: f64, sound: &Sound) -> Vec<[f32; 2]> {
    let effects = sound.effects();
    let mut chain = EffectsChain::new(rate);
    chain.configure(effects);
    let mut eq = GraphicEq::new(rate);
    eq.configure(&sound.curve_array(), sound.eq_on, sound.headroom);
    let mut stage = OutputStage::new(rate);
    stage.configure(sound.master_db);

    let delay = latency(rate);
    let silence = std::iter::repeat_n([0.0f32; 2], delay);
    let padded: Vec<[f32; 2]> = input.iter().copied().chain(silence).collect();

    let mut output = Vec::with_capacity(padded.len());
    let (mut left, mut right) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    for block in padded.chunks(BLOCK) {
        let n = block.len();
        for (i, &[mut l, mut r]) in block.iter().enumerate() {
            chain.process(&mut l, &mut r, effects.active());
            left[i] = l;
            right[i] = r;
        }
        eq.process(&mut left[..n], &mut right[..n]);
        stage.process(&mut left[..n], &mut right[..n]);
        output.extend(left[..n].iter().zip(&right[..n]).map(|(&l, &r)| [l, r]));
    }
    output.split_off(delay)
}

fn read_frames(bytes: &[u8]) -> Result<Vec<[f32; 2]>, String> {
    let (frames, rest) = bytes.as_chunks::<8>();
    if !rest.is_empty() {
        return Err("the input is not whole stereo f32 frames".into());
    }
    Ok(frames
        .iter()
        .map(|&[a, b, c, d, e, f, g, h]| {
            [
                f32::from_le_bytes([a, b, c, d]),
                f32::from_le_bytes([e, f, g, h]),
            ]
        })
        .collect())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [profile, rate, input, output] = args.as_slice() else {
        return Err("usage: render <gentle|signature|bold> <rate> <in.f32> <out.f32>".into());
    };
    if !NAMED.contains(&profile.as_str()) {
        return Err(format!("unknown profile {profile}").into());
    }
    let rate: u32 = rate.parse()?;
    if !(8_000..=384_000).contains(&rate) {
        return Err(format!("unsupported sample rate {rate}").into());
    }
    let mut sound = Sound::default();
    sound.select_profile(profile);
    let frames = read_frames(&fs::read(input)?)?;
    let rendered = render(&frames, f64::from(rate), &sound);
    let bytes: Vec<u8> = rendered
        .iter()
        .flatten()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    fs::write(output, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    /// A quiet two-tone signal with a click, well under the limiter's ceiling.
    fn signal() -> Vec<[f32; 2]> {
        (0..4800)
            .map(|i| {
                let t = i as f64 / RATE;
                let tone = 0.2 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()
                    + 0.1 * (2.0 * std::f64::consts::PI * 3000.0 * t).sin();
                let click = if i == 1000 { 0.4 } else { 0.0 };
                [(tone + click) as f32, tone as f32]
            })
            .collect()
    }

    #[test]
    fn with_effects_and_equalizer_off_the_output_is_the_input_frame_for_frame() {
        let input = signal();
        let sound = Sound {
            effects_on: false,
            eq_on: false,
            ..Sound::default()
        };
        let output = render(&input, RATE, &sound);
        assert_eq!(output.len(), input.len());
        for (i, (a, b)) in input.iter().zip(&output).enumerate() {
            assert!(
                (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4,
                "frame {i}: {a:?} became {b:?}"
            );
        }
    }

    #[test]
    fn a_profile_changes_the_sound_and_keeps_the_length() {
        let input = signal();
        let mut sound = Sound::default();
        sound.select_profile("bold");
        let output = render(&input, RATE, &sound);
        assert_eq!(output.len(), input.len());
        assert!(input
            .iter()
            .zip(&output)
            .any(|(a, b)| (a[0] - b[0]).abs() > 1e-3));
        assert!(output.iter().flatten().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn a_torn_input_is_refused() {
        assert!(read_frames(&[0; 12]).is_err());
        assert_eq!(read_frames(&[0; 16]).map(|f| f.len()), Ok(2));
    }
}
