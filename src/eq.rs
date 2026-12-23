//! Real-time 5-band graphic equalizer DSP.
//!
//! 需求对应：R-070（5 段频段）、R-071（真实 DSP）、R-072（实时生效）、
//! R-074（前置放大）、R-077（seek 清状态）。详见 `需求文档.md`。
//!
//! Groove's equalizer has five bands: LOW, LOW MID, MID, MID HIGH and HIGH.
//! This module implements those bands as a cascade of RBJ-cookbook biquad
//! filters that wraps any rodio [`Source`]:
//!
//! - band 0 (LOW)      -> low-shelf  @ 60 Hz
//! - band 1 (LOW MID)  -> peaking    @ 230 Hz
//! - band 2 (MID)      -> peaking    @ 910 Hz
//! - band 3 (MID HIGH) -> peaking    @ 3.6 kHz
//! - band 4 (HIGH)     -> high-shelf @ 14 kHz
//!
//! A shared [`EqController`] lets the UI push new gain values to the audio
//! callback while a track is playing, without restarting playback.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rodio::{ChannelCount, SampleRate, Source};
use rodio::source::SeekError;

/// Center frequencies (Hz) of the five Groove EQ bands.
pub const EQ_FREQUENCIES: [f32; 5] = [60.0, 230.0, 910.0, 3600.0, 14000.0];
/// Human readable band names matching the original Groove equalizer dialog.
pub const EQ_LABELS: [&str; 5] = ["LOW", "LOW MID", "MID", "MID HIGH", "HIGH"];
/// Number of seconds used as the Q reference for peaking bands (~1 octave).
const PEAKING_Q: f32 = 1.0;

/// Snapshot of equalizer parameters, safe to copy across threads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqSnapshot {
    pub enabled: bool,
    /// Per-band gain in dB, order matches [`EQ_FREQUENCIES`].
    pub bands: [f32; 5],
    /// Pre-amplification in dB applied before the filter bank.
    pub preamp: f32,
}

impl Default for EqSnapshot {
    fn default() -> Self {
        Self {
            enabled: false,
            bands: [0.0; 5],
            preamp: 0.0,
        }
    }
}

/// Shared handle used by the UI to read and update EQ parameters at runtime.
#[derive(Clone)]
pub struct EqController {
    snapshot: Arc<Mutex<EqSnapshot>>,
    /// Bumped on every change so the audio source knows to rebuild filters.
    generation: Arc<AtomicU64>,
}

impl EqController {
    pub fn new(snapshot: EqSnapshot) -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(snapshot)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Publish a new set of parameters. Cheap enough to call on every slider tick.
    pub fn set(&self, mut snapshot: EqSnapshot) {
        // Never let a NaN/extreme gain reach the audio callback.
        for band in snapshot.bands.iter_mut() {
            *band = if band.is_finite() { band.clamp(-12.0, 12.0) } else { 0.0 };
        }
        snapshot.preamp = if snapshot.preamp.is_finite() {
            snapshot.preamp.clamp(-12.0, 12.0)
        } else {
            0.0
        };
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn get(&self) -> EqSnapshot {
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

/// RBJ Audio EQ Cookbook biquad, transposed direct-form II.
#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

#[derive(Clone, Copy)]
enum BandKind {
    LowShelf,
    Peaking,
    HighShelf,
}

impl Biquad {
    /// Unity filter.
    fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Design a filter for one of the five EQ bands at the given sample rate.
    fn design(index: usize, gain_db: f32, sample_rate: f32) -> Self {
        let kind = match index {
            0 => BandKind::LowShelf,
            4 => BandKind::HighShelf,
            _ => BandKind::Peaking,
        };
        let f0 = EQ_FREQUENCIES[index].min(sample_rate * 0.45);
        let w0 = 2.0 * std::f32::consts::PI * f0 / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10f32.powf(gain_db / 40.0);
        let sqrt_a = a.sqrt();

        let (b0, b1, b2, a0, a1, a2) = match kind {
            BandKind::Peaking => {
                let alpha = sin_w0 / (2.0 * PEAKING_Q);
                (
                    1.0 + alpha * a,
                    -2.0 * cos_w0,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos_w0,
                    1.0 - alpha / a,
                )
            }
            BandKind::LowShelf => {
                // S = 1 shelf slope
                let alpha = sin_w0 / 2.0 * ((a + 1.0 / a) * (1.0 - 1.0) + 2.0).sqrt();
                let two_sqrt_a_alpha = 2.0 * sqrt_a * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            BandKind::HighShelf => {
                let alpha = sin_w0 / 2.0 * ((a + 1.0 / a) * (1.0 - 1.0) + 2.0).sqrt();
                let two_sqrt_a_alpha = 2.0 * sqrt_a * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
        };

        // Normalize by a0 so the filter's overall gain is determined by `a`.
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if !y.is_finite() {
            // Extreme gain stacking can drive the state to inf/NaN; without
            // this reset every following sample stays NaN (silence/crackle)
            // until the track changes.
            self.z1 = 0.0;
            self.z2 = 0.0;
            return 0.0;
        }
        y
    }

    /// Frequency magnitude response in dB at frequency `freq` (used by the UI curve).
    fn response_db(&self, freq: f32, sample_rate: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * freq / sample_rate;
        let (sin_w, cos_w) = w.sin_cos();
        let sin_2w = 2.0 * sin_w * cos_w;
        let cos_2w = cos_w * cos_w - sin_w * sin_w;
        // |H(e^jw)| for a biquad, computed from the real/imaginary parts.
        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -(self.b1 * sin_w + self.b2 * sin_2w);
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -(self.a1 * sin_w + self.a2 * sin_2w);
        let num2 = num_re * num_re + num_im * num_im;
        let den2 = den_re * den_re + den_im * den_im;
        10.0 * ((num2 + 1e-12) / (den2 + 1e-12)).log10()
    }
}

/// Compute the combined frequency response (dB) of the current EQ settings.
/// Used by the UI to draw a live response curve behind the band sliders.
pub fn response_db(snapshot: &EqSnapshot, freq: f32, sample_rate: f32) -> f32 {
    // Always compute the shape so the UI can preview it (dimmed) while off.
    // The audio path independently honours `enabled`.
    let mut total = snapshot.preamp;
    for i in 0..5 {
        total += Biquad::design(i, snapshot.bands[i], sample_rate).response_db(freq, sample_rate);
    }
    total
}

/// A rodio source wrapper that applies the equalizer cascade to every sample.
pub struct EqSource<S> {
    inner: S,
    controller: EqController,
    channels: ChannelCount,
    sample_rate: SampleRate,
    /// One independent 5-band filter cascade per interleaved channel.
    filters: Vec<[Biquad; 5]>,
    preamp_gain: f32,
    enabled: bool,
    generation: u64,
    /// Interleaved sample cursor, used to route a sample to its channel's filters.
    sample_index: usize,
}

impl<S: Source> EqSource<S> {
    pub fn new(inner: S, controller: EqController) -> Self {
        let channels = inner.channels();
        let sample_rate = inner.sample_rate();
        let filters = vec![[Biquad::identity(); 5]; channels.get() as usize];
        let mut this = Self {
            inner,
            controller,
            channels,
            sample_rate,
            filters,
            preamp_gain: 1.0,
            enabled: false,
            generation: u64::MAX,
            sample_index: 0,
        };
        this.refresh();
        this
    }

    fn refresh(&mut self) {
        let gen = self.controller.generation();
        if gen == self.generation {
            return;
        }
        self.generation = gen;
        let snapshot = self.controller.get();
        self.enabled = snapshot.enabled;
        self.preamp_gain = 10f32.powf(snapshot.preamp / 20.0);
        let sr = self.sample_rate.get() as f32;
        for chain in self.filters.iter_mut() {
            for (i, filter) in chain.iter_mut().enumerate() {
                // Keep z1/z2: rebuilding coefficients on every slider tick
                // must not zero the filter memory (audible clicks).
                let (z1, z2) = (filter.z1, filter.z2);
                *filter = Biquad::design(i, snapshot.bands[i], sr);
                filter.z1 = z1;
                filter.z2 = z2;
            }
        }
    }

    fn reset_state(&mut self) {
        for chain in self.filters.iter_mut() {
            for filter in chain.iter_mut() {
                filter.z1 = 0.0;
                filter.z2 = 0.0;
            }
        }
        self.sample_index = 0;
    }
}

impl<S: Source> Iterator for EqSource<S> {
    type Item = S::Item;

    fn next(&mut self) -> Option<Self::Item> {
        // rodio::Sample is f32, so Source::Item is always f32.
        let mut value: f32 = self.inner.next()?;
        // Checking the generation counter every sample is wasteful; every
        // 256 samples is ~5 ms at 48 kHz, still inaudibly responsive.
        if self.sample_index % 256 == 0 {
            self.refresh();
        }
        if self.enabled {
            // Preamp first (its job is headroom management before the bank),
            // then the cascade, then a soft limiter instead of hard clipping.
            value *= self.preamp_gain;
            let ch = self.sample_index % self.filters.len().max(1);
            for filter in self.filters[ch].iter_mut() {
                value = filter.process(value);
            }
            value = soft_limit(value);
        }
        self.sample_index = self.sample_index.wrapping_add(1);
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

/// Soft limiter: linear below 0.95, smoothly saturating above it.
fn soft_limit(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let a = v.abs();
    if a <= 0.95 {
        v
    } else {
        v.signum() * (0.95 + 0.05 * ((a - 0.95) / 0.05).tanh())
    }
}

impl<S: Source> ExactSizeIterator for EqSource<S> where S: ExactSizeIterator {}

impl<S: Source> Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)?;
        // Clear filter memory so seeking does not produce a click/pop.
        self.reset_state();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_response_is_near_zero() {
        let snap = EqSnapshot { enabled: true, bands: [0.0; 5], preamp: 0.0 };
        for f in [60.0, 230.0, 910.0, 3600.0, 14000.0] {
            assert!(response_db(&snap, f, 48000.0).abs() < 0.1, "f={f}");
        }
    }

    #[test]
    fn bass_boost_lifts_low_end() {
        let snap = EqSnapshot { enabled: true, bands: [6.0, 4.0, 0.0, 0.0, 0.0], preamp: -3.0 };
        // Shelf corner sits at half gain; below it the full boost applies.
        assert!(response_db(&snap, 30.0, 48000.0) > 1.0);
        assert!(response_db(&snap, 60.0, 48000.0) > 0.0);
        assert!(response_db(&snap, 14000.0, 48000.0).abs() < 3.5);
    }

    #[test]
    fn nan_input_does_not_poison_output() {
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        let mut f = Biquad::design(0, 12.0, 48000.0);
        for _ in 0..100 {
            assert!(f.process(f32::NAN).is_finite());
        }
        assert!(f.process(0.5).is_finite());
    }

    #[test]
    fn soft_limit_bounds_output() {
        assert_eq!(soft_limit(0.5), 0.5);
        assert!(soft_limit(4.0) <= 1.0 && soft_limit(4.0) > 0.99);
        assert!(soft_limit(-4.0) >= -1.0);
    }
}
