//! The effects chain: exciter, bass lift, Even out and the Crystalizer, per stereo stream.

use super::*;

#[derive(Default, Clone, Copy)]
pub(super) struct Channel {
    pub(super) start: Biquad,
    pub(super) limit_a: Biquad,
    pub(super) limit_b: Biquad,
    pub(super) air: Air,
    pub(super) bass: Biquad,
    pub(super) envelope: f64,
    pub(super) previous: f64,
}

/// What both channels share for one frame of the chain.
#[derive(Clone, Copy)]
pub(super) struct FrameParams {
    pub(super) level: f64,
    pub(super) crystal: f64,
    pub(super) amount: f32,
    pub(super) smoothing: f64,
    pub(super) lifting: bool,
    pub(super) harmonics: f64,
}

/// What one channel makes of one frame: the music (after the Crystalizer), the music plus the exciter's air, and the bass lift.
pub(super) struct Made {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) lift: f64,
}

/// The overtones of the bass range, made band by band. The range is split into three bands by steep crossovers (8th-order
/// Linkwitz-Riley, with the all-pass that keeps the low band in step), and each band is divided by its own level, shaped
/// (Chebyshev 2nd to 4th) and added to the others.
pub(super) struct BandShapers {
    /// Six filters of four stages each: low and high of the first split, the low band's all-pass for the second split,
    /// then the second split.
    filters: [Biquad; 24],
    envelope: [f64; 3],
    decay: f64,
}

impl BandShapers {
    pub(super) fn new(rate: f64) -> Self {
        let qs = [Q1, Q2, Q1, Q2];
        let (first, second) = (HARMONIC_SPLIT_HZ[0], HARMONIC_SPLIT_HZ[1]);
        let edges = [first, first, second, second, second, second];
        let high = [false, true, false, true, false, true];
        let mut filters = [Biquad::default(); 24];
        for f in 0..6 {
            for (stage, q) in qs.iter().enumerate() {
                let b = &mut filters[4 * f + stage];
                if high[f] {
                    b.high_pass(edges[f], *q, rate);
                } else {
                    b.low_pass(edges[f], *q, rate);
                }
            }
        }
        Self {
            filters,
            envelope: [0.0; 3],
            decay: (-1.0 / (HARMONIC_RELEASE_S * rate)).exp(),
        }
    }

    pub(super) fn reset(&mut self) {
        for b in &mut self.filters {
            b.reset();
        }
        self.envelope = [0.0; 3];
    }

    #[inline(always)]
    fn run(&mut self, from: usize, x: f64) -> f64 {
        let mut v = x;
        for b in &mut self.filters[from..from + 4] {
            v = b.next(v);
        }
        v
    }

    /// With a near-sine band held at a peak of 1, Chebyshev polynomials give pure harmonics.
    #[inline(always)]
    fn shape(&mut self, i: usize, band: f64) -> f64 {
        self.envelope[i] = band.abs().max(self.envelope[i] * self.decay);
        if self.envelope[i] < 1e-9 {
            return 0.0;
        }
        let u = (band / self.envelope[i]).clamp(-1.0, 1.0);
        let square = u * u;
        self.envelope[i]
            * (HARMONIC_2 * (2.0 * square - 1.0)
                + HARMONIC_3 * u * (4.0 * square - 3.0)
                + HARMONIC_4 * (8.0 * square * square - 8.0 * square + 1.0))
    }

    /// The overtones of the bass range of one sample (the range's own filters have already been applied).
    #[inline(always)]
    pub(super) fn next(&mut self, x: f64) -> f64 {
        let mut low = self.run(0, x);
        let rest = self.run(4, x);
        low = self.run(8, low) + self.run(12, low);
        let mid = self.run(16, rest);
        let high = self.run(20, rest);
        let mut sum = self.shape(0, low);
        sum += self.shape(1, mid);
        sum + self.shape(2, high)
    }
}

/// The running effects for one stereo stream.
///
/// Per channel: high-pass at the start frequency (2nd order) → low-pass at 0.2 of the sample rate (at most
/// 6 kHz, 4th order) → the band over its own level through the oversampled soft clipper → high-pass at the
/// chosen "harmonics from" frequency (4th order), so only the air is added.
pub struct EffectsChain {
    /// What the chain is running with now.
    pub settings: EffectSettings,
    /// The music in the frame `process` just returned, before any effect added to it.
    pub music: f64,
    pub(super) rate: f64,
    pub(super) smoothing: f64,
    pub(super) span: usize,
    pub(super) pre: f32,
    /// What the bass share of the turn-down is given back as, at the end of the chain.
    pub(super) makeup: f64,
    pub(super) left: Channel,
    pub(super) right: Channel,
    pub(super) harmonic_low: Biquad,
    pub(super) harmonic_high_a: Biquad,
    pub(super) harmonic_high_b: Biquad,
    pub(super) harmonic_keep_a: Biquad,
    pub(super) harmonic_keep_b: Biquad,
    pub(super) harmonic_top: Biquad,
    pub(super) shapers: BandShapers,
    pub(super) harmonic_wet: f32,
    /// The music is held back by `HARMONIC_HOLD_S`: the last frames of each channel, oldest at `held_at`.
    pub(super) held_l: Vec<f32>,
    pub(super) held_r: Vec<f32>,
    pub(super) held_at: usize,
    pub(super) eased: LookAheadGain,
    pub(super) music_l: Vec<f64>,
    pub(super) music_r: Vec<f64>,
    pub(super) exciter_l: Vec<f64>,
    pub(super) exciter_r: Vec<f64>,
    pub(super) bass_l: Vec<f64>,
    pub(super) bass_r: Vec<f64>,
    pub(super) at: usize,
    pub(super) even_attack: f64,
    pub(super) even_release: f64,
    pub(super) even_smoothing: f64,
    pub(super) even_power: f64,
    pub(super) even_target: f64,
    pub(super) even_gain: f64,
    pub(super) even_count: usize,
}

impl EffectsChain {
    /// An idle chain at the given sample rate, with every effect off.
    pub fn new(rate: f64) -> Self {
        let span = ((BASS_LOOK_AHEAD_S * rate).round() as usize).max(1);
        let zero = vec![0.0; span];
        let air = Air::new(rate);
        let mut chain = Self {
            settings: EffectSettings::off(),
            music: 0.0,
            rate,
            smoothing: 1.0 - (-1.0 / (ENVELOPE_S * rate)).exp(),
            span,
            pre: 1.0,
            makeup: 1.0,
            left: Channel {
                air,
                ..Channel::default()
            },
            right: Channel {
                air,
                ..Channel::default()
            },
            harmonic_low: Biquad::default(),
            harmonic_high_a: Biquad::default(),
            harmonic_high_b: Biquad::default(),
            harmonic_keep_a: Biquad::default(),
            harmonic_keep_b: Biquad::default(),
            harmonic_top: Biquad::default(),
            shapers: BandShapers::new(rate),
            harmonic_wet: 0.0,
            held_l: vec![0.0; (HARMONIC_HOLD_S * rate).round() as usize],
            held_r: vec![0.0; (HARMONIC_HOLD_S * rate).round() as usize],
            held_at: 0,
            eased: LookAheadGain::new(span, 1.0 - (-1.0 / (BASS_RELEASE_S * rate)).exp()),
            music_l: zero.clone(),
            music_r: zero.clone(),
            exciter_l: zero.clone(),
            exciter_r: zero.clone(),
            bass_l: zero.clone(),
            bass_r: zero,
            at: 0,
            even_attack: 1.0 - (-1.0 / (EVEN_ATTACK_S * rate)).exp(),
            even_release: 1.0 - (-1.0 / (EVEN_RELEASE_S * rate)).exp(),
            even_smoothing: 1.0 - (-1.0 / (EVEN_GAIN_S * rate)).exp(),
            even_power: 0.0,
            even_target: 1.0,
            even_gain: 1.0,
            even_count: 0,
        };
        chain
            .harmonic_low
            .high_pass(BASS_BAND_DEFAULT_HZ as f64, BUTTERWORTH_Q, rate);
        chain.harmonic_high_a.low_pass(HARMONIC_HIGH_HZ, Q1, rate);
        chain.harmonic_high_b.low_pass(HARMONIC_HIGH_HZ, Q2, rate);
        chain
            .harmonic_keep_a
            .high_pass(BASS_AIR_DEFAULT_HZ as f64, Q1, rate);
        chain
            .harmonic_keep_b
            .high_pass(BASS_AIR_DEFAULT_HZ as f64, Q2, rate);
        chain
            .harmonic_top
            .low_pass(HARMONIC_TOP_HZ, BUTTERWORTH_Q, rate);
        chain.configure(EffectSettings::off());
        chain
    }

    /// A new level or frequency; filter memories are kept so a change mid-song doesn't click.
    pub fn configure(&mut self, next: EffectSettings) {
        self.settings = next;
        self.pre = next.pre_gain();
        self.makeup = next.bass_makeup();
        let rate = self.rate;
        let top = (rate * 0.20).min(EXCITER_SOURCE_TOP_HZ);
        for c in [&mut self.left, &mut self.right] {
            c.start
                .high_pass(next.exciter_hz as f64, BUTTERWORTH_Q, rate);
            c.air.keep_from(next.air_hz as f64);
            c.limit_a.low_pass(top, Q1, rate);
            c.limit_b.low_pass(top, Q2, rate);
            c.bass
                .peaking(BASS_HZ, BASS_Q, (next.bass_db * BASS_BELL) as f64, rate);
        }
        self.harmonic_wet = next.bass_db / BASS_MAX_DB * HARMONIC_MAX;
        self.harmonic_low
            .high_pass(next.bass_band_hz as f64, BUTTERWORTH_Q, rate);
        self.harmonic_keep_a
            .high_pass(next.bass_air_hz as f64, Q1, rate);
        self.harmonic_keep_b
            .high_pass(next.bass_air_hz as f64, Q2, rate);
    }

    /// Clears every filter, envelope and look-ahead, as after a seek.
    pub fn reset(&mut self) {
        self.even_power = 0.0;
        self.even_target = 1.0;
        self.even_gain = 1.0;
        self.even_count = 0;
        for c in [&mut self.left, &mut self.right] {
            c.start.reset();
            c.limit_a.reset();
            c.limit_b.reset();
            c.air.reset();
            c.bass.reset();
            c.envelope = 0.0;
            c.previous = 0.0;
        }
        self.music_l.fill(0.0);
        self.music_r.fill(0.0);
        self.exciter_l.fill(0.0);
        self.exciter_r.fill(0.0);
        self.bass_l.fill(0.0);
        self.bass_r.fill(0.0);
        self.harmonic_low.reset();
        self.harmonic_high_a.reset();
        self.harmonic_high_b.reset();
        self.harmonic_keep_a.reset();
        self.harmonic_keep_b.reset();
        self.harmonic_top.reset();
        self.shapers.reset();
        self.held_l.fill(0.0);
        self.held_r.fill(0.0);
        self.held_at = 0;
        self.eased.reset();
        self.at = 0;
        self.music = 0.0;
    }

    /// Even out: one gain for both channels, from the song's loudness so far.
    #[inline(always)]
    pub(super) fn leveler(&mut self, l: f32, r: f32) -> f64 {
        let mut power = 0.0f64;
        power += l as f64 * l as f64;
        power += r as f64 * r as f64;
        power /= 2.0;
        self.even_power += (power - self.even_power)
            * (if power > self.even_power {
                self.even_attack
            } else {
                self.even_release
            });
        self.even_count += 1;
        if self.even_count >= EVEN_BLOCK {
            self.even_count = 0;
            let db = 10.0 * (self.even_power + 1e-12).log10();
            self.even_target = 10f64.powf(even_gain_db(db, self.settings.even) / 20.0);
        }
        self.even_gain += (self.even_target - self.even_gain) * self.even_smoothing;
        self.even_gain
    }

    #[inline(always)]
    pub(super) fn make(c: &mut Channel, sample: f32, frame: FrameParams) -> Made {
        let FrameParams {
            level,
            crystal,
            amount,
            smoothing,
            lifting,
            harmonics,
        } = frame;
        let raw = sample as f64 * level;
        // The Crystalizer: the change since the last sample added back, a clean treble lift.
        let x = raw + (raw - c.previous) * crystal;
        c.previous = raw;
        let mut y = x;
        if amount > 0.0 {
            let band = c.limit_b.next(c.limit_a.next(c.start.next(raw)));
            // The band's average level, smoothed over 10 ms: steady enough not to add its own
            // distortion, slow enough that a transient briefly gets more harmonics.
            c.envelope += (band.abs() - c.envelope) * smoothing;
            let u = if c.envelope < 1e-9 {
                0.0
            } else {
                (band / c.envelope).clamp(-U_MAX, U_MAX)
            };
            y += c.air.next(u) * c.envelope * AIR_GAIN * amount as f64;
        }
        let lift = if lifting {
            c.bass.next(x) - x + harmonics
        } else {
            0.0
        };
        Made { x, y, lift }
    }

    /// The low band's overtones. A narrow band is close to a sine, so with its peak held at 1 the
    /// Chebyshev polynomials give pure harmonics; the filters after them drop what isn't one.
    #[inline(always)]
    pub(super) fn harmonics(&mut self, mono: f64) -> f64 {
        let band = self
            .harmonic_high_b
            .next(self.harmonic_high_a.next(self.harmonic_low.next(mono)));
        let shaped = self.shapers.next(band);
        self.harmonic_top
            .next(self.harmonic_keep_b.next(self.harmonic_keep_a.next(shaped)))
    }

    /// One frame in place, samples in -1..1; `limited` false is for measuring only.
    #[inline(always)]
    pub fn process(&mut self, l: &mut f32, r: &mut f32, limited: bool) {
        let amount = self.settings.exciter * EXCITER_MAX;
        let crystal = (self.settings.crystal * CRYSTAL_MAX) as f64;
        let lifting = self.settings.bass_db > 0.0;
        let mut level = self.pre as f64;
        if self.settings.even > 0.0 {
            level *= self.leveler(*l, *r);
        }
        let mut harmonics = 0.0;
        if lifting {
            let mut mono = 0.0f64;
            mono += *l as f64 * level;
            mono += *r as f64 * level;
            harmonics = self.harmonics(mono / 2.0) * self.harmonic_wet as f64;
        }
        let frame = FrameParams {
            level,
            crystal,
            amount,
            smoothing: self.smoothing,
            lifting,
            harmonics,
        };
        // The music, the exciter and the bass share one clock: the music is held back (see `HARMONIC_HOLD_S`); the
        // overtones come from the song as it is now.
        let (mut held_l, mut held_r) = (*l, *r);
        if !self.held_l.is_empty() {
            held_l = self.held_l[self.held_at];
            held_r = self.held_r[self.held_at];
            self.held_l[self.held_at] = *l;
            self.held_r[self.held_at] = *r;
            self.held_at = (self.held_at + 1) % self.held_l.len();
        }
        let a = Self::make(&mut self.left, held_l, frame);
        let b = Self::make(&mut self.right, held_r, frame);
        // Only what the effects add can be eased off (the music itself is left alone), and the most of it
        // that still fits under the ceiling is the room this frame has. The exciter's air counts too.
        let mut room = 1.0f64;
        for m in [&a, &b] {
            let added = m.y - m.x + m.lift;
            if added != 0.0 {
                room = room.min((BASS_CEILING.copysign(added) - m.x) / added);
            }
        }
        let gain = self.eased.next(room.max(0.0));
        let at = self.at;
        let (old_l, old_r) = (self.music_l[at], self.music_r[at]);
        let y_l = (old_l + gain * (self.exciter_l[at] + self.bass_l[at])) * self.makeup;
        let y_r = (old_r + gain * (self.exciter_r[at] + self.bass_r[at])) * self.makeup;
        let mut mix = 0.0f64;
        mix += old_l * self.makeup;
        mix += old_r * self.makeup;
        self.music = mix / 2.0;
        self.music_l[at] = a.x;
        self.music_r[at] = b.x;
        self.exciter_l[at] = a.y - a.x;
        self.exciter_r[at] = b.y - b.x;
        self.bass_l[at] = a.lift;
        self.bass_r[at] = b.lift;
        *l = if limited {
            limit(y_l as f32)
        } else {
            y_l as f32
        };
        *r = if limited {
            limit(y_r as f32)
        } else {
            y_r as f32
        };
        self.at = (at + 1) % self.span;
    }
}
