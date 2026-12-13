//! The desktop **DSP chain**: an ordered list of parametric-EQ units (each a
//! cascade of bell / shelf / cut / notch bands), applied at the output sink after
//! the deck's ReplayGain + resample. The `no_std` core provides the real-time
//! biquad primitive ([`soul_audio_core::Equalizer`]); the shared `soul-audio-eq`
//! crate designs the coefficients; this host module wraps the device sink in a
//! [`DspSink`] that runs the units in order and feeds the spectrum analyzer.
//!
//! An empty / flat / off chain is a **bit-exact passthrough**, the frames go
//! straight to the device, so a bypassed chain restores an untouched signal path.
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use soul_audio_core::{Biquad, Equalizer, Sink, SinkError, StreamInfo};
// The DSP-chain + audio-profile model, the band model and the parametric-EQ *design*
// all live in shared **no_std** crates (`soul-audio-dsp` over `soul-audio-eq`), so the
// DAP firmware reuses the exact same pipeline. This host module is only the std half:
// the shared live handle, and the `Sink` decorator that applies the chain + feeds the
// spectrum analyzer. Re-exported here so callers keep reaching them through the host.
pub use soul_audio_dsp::{
    Band, BandKind, DspChain, DspKind, DspUnit, EqUnit, FREQ_MAX, FREQ_MIN, GAIN_LIMIT_DB,
    LimiterConfig, MAX_BANDS, Profile, ProfileSet, Q_MAX, Q_MIN, band_magnitude_db,
    chain_with_headroom, default_bands, design, eq_magnitude_db, format_autoeq, headroom_db,
    parse_autoeq,
};

use soul_audio_loudness::{LiveLoudnessMeter, TruePeakLimiter};

use crate::analyzer::{Analyzer, LiveLoudnessFrame, LiveLoudnessShared, SpectrumShared};

/// Canonical sample bound: the deck normalises to signed 24-bit (±2²³).
const CANONICAL_MAX: f32 = 8_388_607.0;

/// A shared handle to the live [`DspChain`]: the `PlayerHandle` writes it, the
/// [`DspSink`] (on the pump thread) reads it and redesigns when `generation` moves.
pub type DspShared = Arc<Mutex<DspChain>>;

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// A [`Sink`] decorator that applies the DSP **chain** (a series of EQ units) to
/// each block before handing it to the inner (device) sink. Runs at the device
/// rate (fixed), so the band coefficients are stable. Reads [`DspShared`] each
/// block and redesigns when it changes; an empty/flat/off chain is a bit-exact
/// passthrough. The analyzer always taps the pre-chain (track) signal.
pub struct DspSink<K: Sink> {
    inner: K,
    /// One equalizer per chain unit, in order.
    units: Vec<Equalizer<MAX_BANDS>>,
    /// Each unit's linear preamp (1.0 for a disabled unit, so it's a passthrough).
    preamps: Vec<f32>,
    shared: DspShared,
    applied_gen: Option<u64>,
    rate: u32,
    channels: usize,
    buf_f32: Vec<f32>,
    buf_i32: Vec<i32>,
    analyzer: Analyzer,
    /// Kept so [`reopen`](Sink::reopen) can rebuild the analyzer for a new device rate
    /// (its bin→frequency map is rate-dependent).
    spectrum: SpectrumShared,
    /// Live loudness meter fed the same pre-chain signal as the spectrum analyzer; its
    /// momentary/short-term/peak readings are published to `live_shared` each block.
    live_meter: LiveLoudnessMeter,
    live_shared: LiveLoudnessShared,
    live_seq: u64,
    /// The chain's output-stage true-peak limiter (safety net), rebuilt when its config
    /// or the device rate / channel count changes. `None` when the chain has no limiter.
    limiter: Option<TruePeakLimiter>,
    /// The limiter config last applied, so a chain edit only rebuilds the limiter when
    /// its config actually moved (not on every band tweak). `None` until the first sync.
    limiter_cfg: Option<LimiterConfig>,
    /// xorshift32 state for the output dither (see the f32 -> i32 conversion). A fixed
    /// non-zero seed: the dither only needs to be decorrelated noise, not unpredictable,
    /// and a deterministic sequence keeps tests reproducible.
    dither_state: u32,
}

/// One TPDF (triangular) dither sample in `(-1, 1)` LSB: the difference of two
/// independent uniform `[0, 1)` draws from a cheap xorshift32. TPDF is the standard
/// dither for transparent requantization, it fully decorrelates the quantization error
/// (no signal-dependent distortion) for a flat, benign noise floor.
#[inline]
fn tpdf_dither(rng: &mut u32) -> f32 {
    let mut draw = || -> f32 {
        *rng ^= *rng << 13;
        *rng ^= *rng >> 17;
        *rng ^= *rng << 5;
        (*rng >> 8) as f32 / (1u32 << 24) as f32
    };
    draw() - draw()
}

impl<K: Sink> DspSink<K> {
    /// Wrap `inner`, reading the chain from `shared`, publishing the analyzer spectrum to
    /// `spectrum` and the live loudness to `live`. The filters, analyzer, and meter are set up
    /// for `inner`'s sample rate.
    pub fn new(
        inner: K,
        shared: DspShared,
        spectrum: SpectrumShared,
        live: LiveLoudnessShared,
    ) -> Self {
        let info = inner.stream_info();
        let rate = info.sample_rate;
        let channels = usize::from(info.channels.max(1));
        Self {
            inner,
            units: Vec::new(),
            preamps: Vec::new(),
            shared,
            applied_gen: None,
            rate,
            channels,
            buf_f32: Vec::new(),
            buf_i32: Vec::new(),
            dither_state: 0x9e37_79b9,
            analyzer: Analyzer::new(rate as f32, spectrum.clone()),
            spectrum,
            live_meter: LiveLoudnessMeter::new(rate, channels as u8),
            live_shared: live,
            live_seq: 0,
            limiter: None,
            limiter_cfg: None,
        }
    }

    /// The shared chain cloned ONLY if its generation moved since the last applied one
    /// (else `None`), paired with whether the chain is currently active. The clone is
    /// the costly part, a `Vec` of units, each a `Vec` of bands plus an
    /// `Option<String>` name, so gating it on the generation keeps the per-block
    /// [`sync`](Self::sync) path allocation-free in steady state; an edit (which bumps
    /// the generation) is rare. The lock is held only to read the generation + active
    /// flag (and to clone on the rare change), never across the filter-bank rebuild.
    fn chain_if_changed(&self) -> (Option<DspChain>, bool) {
        // Poison-tolerant, like the `live_shared` lock in `write`: if the UI thread ever
        // panicked while holding this lock, keep the audio feeder running on the recovered
        // chain instead of panicking the feeder too. `set_dsp_chain`'s critical section is
        // two assignments, so a recovered read is at worst a missed update, not torn data.
        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.is_active();
        let changed = (self.applied_gen != Some(guard.generation)).then(|| guard.clone());
        (changed, active)
    }

    /// Redesign from the shared chain if it changed since the last block; returns
    /// whether the chain is currently active (so `write` can fast-path passthrough).
    /// On the steady-state path (unchanged generation) this neither clones nor
    /// reallocates, critical, since it runs on the audio feeder thread every block.
    fn sync(&mut self) -> bool {
        let (changed, active) = self.chain_if_changed();
        let Some(chain) = changed else {
            return active;
        };
        self.applied_gen = Some(chain.generation);
        // Grow/shrink the equalizer bank to match the chain (keeping existing
        // units' filter state so an edit doesn't click).
        self.units.resize_with(chain.units.len(), Equalizer::new);
        self.preamps.resize(chain.units.len(), 1.0);
        for (i, unit) in chain.units.iter().enumerate() {
            match unit {
                DspUnit::Eq(eq) => {
                    for b in 0..MAX_BANDS {
                        let filter = match eq.bands.get(b) {
                            Some(band) => design(band, self.rate as f32),
                            None => Biquad::bypass(),
                        };
                        self.units[i].set_band(b, filter);
                    }
                    self.units[i].set_enabled(eq.enabled);
                    // A disabled unit is a full passthrough, no preamp either.
                    self.preamps[i] = if eq.enabled {
                        db_to_lin(eq.preamp_db)
                    } else {
                        1.0
                    };
                }
            }
        }
        // Rebuild the output limiter only when its config moved (not on every band edit),
        // so an EQ tweak doesn't clear the limiter's delay line mid-stream.
        if self.limiter_cfg != Some(chain.limiter) {
            self.limiter_cfg = Some(chain.limiter);
            self.limiter = chain.limiter.enabled.then(|| {
                TruePeakLimiter::new(self.rate, self.channels as u8, chain.limiter.ceiling_dbtp)
            });
        }
        active
    }

    /// Publish the live-loudness frame (meter readings + the limiter's per-block gain
    /// reduction) to the shared handle the UI polls. Poison-tolerant like the read path.
    fn publish_live(&mut self, limiter_gr_db: f32) {
        if let Ok(mut f) = self.live_shared.lock() {
            *f = LiveLoudnessFrame {
                momentary_lufs: self.live_meter.momentary_lufs(),
                short_term_lufs: self.live_meter.short_term_lufs(),
                peak_dbfs: self.live_meter.peak_dbfs(),
                limiter_gr_db,
                seq: self.live_seq,
            };
        }
    }
}

impl<K: Sink> Sink for DspSink<K> {
    fn stream_info(&self) -> StreamInfo {
        self.inner.stream_info()
    }

    /// Forward the wrapped device's exclusive flag, the DSP chain doesn't change
    /// how the device is driven, and the engine reads this to decide native-rate
    /// switching, so it must reflect the real (inner) sink, not the trait default.
    fn exclusive(&self) -> bool {
        self.inner.exclusive()
    }

    /// Reopen the wrapped device at `rate` (native-rate switching), then re-set up the
    /// DSP chain for the device's NEW rate: the EQ filters are designed per sample rate
    /// and the analyzer's bin→frequency map is rate-dependent, so a stale rate would
    /// mis-design both. The filter bank is rebuilt fresh (no stale state across the
    /// rate change) on the next block.
    fn reopen(&mut self, rate: u32) -> Result<(), SinkError> {
        self.inner.reopen(rate)?;
        let info = self.inner.stream_info();
        let new_channels = usize::from(info.channels.max(1));
        let rate_changed = info.sample_rate != self.rate;
        // A reopen can change the channel count (a different device), not just the rate.
        // The analyzer tap and the loudness meter deinterleave by `self.channels`, so a
        // stale count would mis-read the signal; refresh it (and the channel-dependent
        // meter) whenever either moves, independent of the rate-driven filter redesign.
        if rate_changed || new_channels != self.channels {
            self.channels = new_channels;
            self.live_meter = LiveLoudnessMeter::new(info.sample_rate, self.channels as u8);
        }
        if rate_changed {
            self.rate = info.sample_rate;
            // Force `sync()` to redesign every unit for the new rate (clearing the old
            // filter bank so no stale history carries across the rate change).
            self.units.clear();
            self.preamps.clear();
            self.applied_gen = None;
            self.analyzer = Analyzer::new(self.rate as f32, self.spectrum.clone());
        }
        // Rebuild the output limiter for the (possibly new) rate / channel count so its
        // oversampler and look-ahead match the device. A `None` config means the chain
        // hasn't synced yet, so `sync()` will build it on the next block.
        if let Some(cfg) = self.limiter_cfg {
            self.limiter = cfg
                .enabled
                .then(|| TruePeakLimiter::new(self.rate, self.channels as u8, cfg.ceiling_dbtp));
        }
        Ok(())
    }

    fn write(&mut self, frames: &[i32]) -> Result<(), SinkError> {
        // Feed the analyzer the pre-chain signal (the track's own content) whether
        // or not the chain is engaged, the UI overlays the response to show it.
        self.analyzer.feed(frames, self.channels);
        // The same tap drives the live loudness meter: publish its momentary / short-term /
        // peak readings to the shared frame each block for the UI's real-time meter.
        self.live_meter.feed(frames);
        self.live_seq += 1;
        if !self.sync() {
            // Empty/flat/off → bit-exact passthrough (no i32↔f32 round-trip). The limiter
            // isn't in the path, so its gain reduction is reported as 0.
            self.publish_live(0.0);
            return self.inner.write(frames);
        }
        self.buf_f32.clear();
        self.buf_f32.extend(frames.iter().map(|&x| x as f32));
        // Apply each unit in order: its preamp, then its band cascade.
        for (eq, &preamp) in self.units.iter_mut().zip(&self.preamps) {
            if (preamp - 1.0).abs() > 1e-9 {
                for x in &mut self.buf_f32 {
                    *x *= preamp;
                }
            }
            eq.process(&mut self.buf_f32, self.channels);
        }
        // Output-stage true-peak safety net: hold the post-EQ true-peak under the ceiling
        // so a boost (or an inter-sample peak the headroom estimate under-counted) can't
        // clip. Normalize to [-1, 1] by 2^23 (a power of two, so the scale round-trip is
        // bit-exact and an idle limiter stays transparent), limit, then scale back. Its
        // per-block gain reduction is published so the UI can show the net engaging.
        let gr_db = if let Some(lim) = &mut self.limiter {
            const FULL: f32 = 8_388_608.0; // 2^23: canonical full scale
            for x in &mut self.buf_f32 {
                *x /= FULL;
            }
            lim.process(&mut self.buf_f32);
            for x in &mut self.buf_f32 {
                *x *= FULL;
            }
            lim.take_gain_reduction_db()
        } else {
            0.0
        };
        self.publish_live(gr_db);
        // Requantize the processed f32 back to canonical 24-bit with TPDF dither (1 LSB):
        // the EQ/limiter math leaves values off the 24-bit grid, and rounding that without
        // dither correlates the quantization error with the signal (low-level distortion).
        // A flat/bypassed chain never reaches here (it is a bit-exact passthrough above),
        // so dither only touches the already-processed path, at a ~-138 dBFS noise floor.
        let mut rng = self.dither_state;
        self.buf_i32.clear();
        self.buf_i32.reserve(self.buf_f32.len());
        for &y in &self.buf_f32 {
            // Exact digital black carries no quantization error to decorrelate, so leave
            // it untouched: a silent passage (or a silent channel) stays truly silent
            // instead of gaining a dither hiss, and no inter-channel bleed is introduced.
            let out = if y == 0.0 {
                0.0
            } else {
                y + tpdf_dither(&mut rng)
            };
            self.buf_i32
                .push(out.round().clamp(-CANONICAL_MAX - 1.0, CANONICAL_MAX) as i32);
        }
        self.dither_state = rng;
        self.inner.write(&self.buf_i32)
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        self.inner.flush()
    }

    fn discard(&mut self) -> Result<(), SinkError> {
        // A seek is a discontinuity, drop every unit's filter tail so it can't ring
        // into the new position, and clear the limiter's look-ahead so stale samples
        // from before the seek don't leak across.
        for eq in &mut self.units {
            eq.reset();
        }
        if let Some(lim) = &mut self.limiter {
            lim.reset();
        }
        self.inner.discard()
    }

    fn set_volume(&mut self, volume: f32) {
        self.inner.set_volume(volume);
    }
}

/// Lowest legal preamp. A *positive* preamp is the blast hazard this guard exists for, so
/// the ceiling stays at [`GAIN_LIMIT_DB`]; the floor only has to stay above negative
/// infinity. Auto-headroom folds a transparent attenuation into the preamp (a fully boosted
/// cascade can need tens of dB of pull-down), so the floor must clear the worst case: every
/// band is itself clamped to ±[`GAIN_LIMIT_DB`] and a unit holds at most [`MAX_BANDS`], so
/// their magnitudes sum to at most `GAIN_LIMIT_DB * MAX_BANDS` dB. A preamp that deep just
/// makes the unit silent, which is harmless, so this bound never clips a legitimate headroom
/// pull-down while a NaN/inf still falls back to 0.
const PREAMP_FLOOR_DB: f32 = -GAIN_LIMIT_DB * MAX_BANDS as f32;

/// Clamp every EQ unit's bands and preamp into the legal gain/freq/Q envelope, strip any
/// non-finite value, and truncate bands to [`MAX_BANDS`]. Live edits and AutoEQ import
/// already clamp, but a chain loaded from a hand-edited or corrupt config reaches the
/// real-time biquad unvalidated: an out-of-range gain or preamp drives a full-scale blast
/// on the next block, and a NaN/inf poisons the filter delay lines until the next seek.
/// `f32::clamp` passes NaN straight through, so the finite check is load-bearing here, not
/// redundant. The per-unit preamp is the sharpest edge: it bypasses the core's own band
/// realizability guard entirely, so this is its only backstop. The preamp floor is relaxed
/// below `-GAIN_LIMIT_DB` (see [`PREAMP_FLOOR_DB`]) so auto-headroom's pull-down survives.
pub(crate) fn sanitize_chain(units: &mut [DspUnit]) {
    let clamp_finite = |v: f32, lo: f32, hi: f32, fallback: f32| {
        if v.is_finite() {
            v.clamp(lo, hi)
        } else {
            fallback
        }
    };
    for unit in units {
        let Some(eq) = unit.as_eq_mut() else {
            continue;
        };
        eq.bands.truncate(MAX_BANDS);
        for b in &mut eq.bands {
            b.freq = clamp_finite(b.freq, FREQ_MIN, FREQ_MAX, FREQ_MIN);
            b.gain_db = clamp_finite(b.gain_db, -GAIN_LIMIT_DB, GAIN_LIMIT_DB, 0.0);
            b.q = clamp_finite(b.q, Q_MIN, Q_MAX, Q_MIN);
        }
        eq.preamp_db = clamp_finite(eq.preamp_db, PREAMP_FLOOR_DB, GAIN_LIMIT_DB, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::SpectrumFrame;
    use soul_audio_core::SampleFormat;
    use std::f32::consts::PI;

    const FS: f32 = 48_000.0;

    /// EQ-behavior tests isolate the EQ unit, so they build chains with the output
    /// limiter OFF: its look-ahead latency and peak attenuation would otherwise skew the
    /// level / alignment assertions. The limiter's own wiring is covered by
    /// `the_output_limiter_keeps_a_boosted_chain_under_full_scale`.
    const NO_LIMITER: LimiterConfig = LimiterConfig {
        enabled: false,
        ceiling_dbtp: -0.3,
    };

    fn bell(freq: f32, gain_db: f32, q: f32) -> Band {
        Band {
            kind: BandKind::Peaking,
            freq,
            gain_db,
            q,
            enabled: true,
        }
    }

    /// The output dither is proper TPDF: bounded to ±1 LSB, zero-mean (so it adds no DC),
    /// reaches both signs and near the full ±1 (triangular), the standard for transparent
    /// requantization. A biased or clipped dither would colour the noise floor.
    #[test]
    fn output_dither_is_bounded_zero_mean_tpdf() {
        let mut rng = 0x1234_5678u32;
        let mut sum = 0.0f64;
        let mut max_abs = 0.0f32;
        let (mut pos, mut neg) = (0u32, 0u32);
        const N: usize = 200_000;
        for _ in 0..N {
            let d = tpdf_dither(&mut rng);
            assert!(d > -1.0 && d < 1.0, "dither left (-1, 1): {d}");
            sum += f64::from(d);
            max_abs = max_abs.max(d.abs());
            if d > 0.0 {
                pos += 1;
            } else if d < 0.0 {
                neg += 1;
            }
        }
        let mean = sum / N as f64;
        assert!(
            mean.abs() < 0.01,
            "dither must be ~zero-mean (no DC): {mean}"
        );
        assert!(max_abs > 0.9, "TPDF should reach near ±1 LSB: {max_abs}");
        assert!(
            pos > N as u32 / 3 && neg > N as u32 / 3,
            "dither must take both signs ({pos} +, {neg} -)"
        );
    }

    #[test]
    fn sanitize_chain_clamps_out_of_range_and_strips_non_finite() {
        // A chain as it could arrive from a hand-edited / corrupt config.toml: a wild
        // preamp, a NaN/inf band, and an all-out-of-range band.
        let unit = EqUnit {
            enabled: true,
            preamp_db: 100.0, // far past +GAIN_LIMIT_DB: a full-scale blast if unclamped
            bands: vec![
                bell(f32::NAN, f32::INFINITY, -5.0), // non-finite freq+gain, negative Q
                bell(500_000.0, 80.0, 1.0e6),        // freq/gain/Q all out of range
            ],
            ..EqUnit::default()
        };
        let mut units = vec![DspUnit::Eq(unit)];
        sanitize_chain(&mut units);

        // `DspUnit` currently has the single `Eq` variant, so this destructuring is
        // irrefutable (an `else`/`if let` would be a denied `irrefutable_let_patterns`).
        let DspUnit::Eq(eq) = &units[0];
        assert!(
            eq.preamp_db.is_finite() && eq.preamp_db.abs() <= GAIN_LIMIT_DB,
            "preamp must be clamped and finite, got {}",
            eq.preamp_db
        );
        for b in &eq.bands {
            assert!(
                b.freq.is_finite() && (FREQ_MIN..=FREQ_MAX).contains(&b.freq),
                "freq out of range: {}",
                b.freq
            );
            assert!(
                b.gain_db.is_finite() && b.gain_db.abs() <= GAIN_LIMIT_DB,
                "gain out of range: {}",
                b.gain_db
            );
            assert!(
                b.q.is_finite() && (Q_MIN..=Q_MAX).contains(&b.q),
                "q out of range: {}",
                b.q
            );
        }
    }

    /// A sink that captures everything written to it.
    struct Capture {
        info: StreamInfo,
        out: Vec<i32>,
    }
    impl Sink for Capture {
        fn stream_info(&self) -> StreamInfo {
            self.info
        }
        fn write(&mut self, frames: &[i32]) -> Result<(), SinkError> {
            self.out.extend_from_slice(frames);
            Ok(())
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            Ok(())
        }
        fn reopen(&mut self, rate: u32) -> Result<(), SinkError> {
            // Model an in-place device reopen at a new rate (what `DspSink::reopen`
            // forwards to) and forget prior output so a test can see only post-reopen.
            self.info.sample_rate = rate;
            self.out.clear();
            Ok(())
        }
    }

    /// A sink whose device reports a DIFFERENT channel count after a reopen (a device
    /// swap, not just a rate change). Used to prove `DspSink::reopen` refreshes its own
    /// channel count (the #582 fix); see `dsp_sink_reopen_refreshes_the_channel_count`.
    struct ChannelSwitch {
        info: StreamInfo,
        next_channels: u16,
        out: Vec<i32>,
    }
    impl Sink for ChannelSwitch {
        fn stream_info(&self) -> StreamInfo {
            self.info
        }
        fn write(&mut self, frames: &[i32]) -> Result<(), SinkError> {
            self.out.extend_from_slice(frames);
            Ok(())
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            Ok(())
        }
        fn reopen(&mut self, rate: u32) -> Result<(), SinkError> {
            // The reopened device has a new rate AND a new channel count.
            self.info.sample_rate = rate;
            self.info.channels = self.next_channels;
            self.out.clear();
            Ok(())
        }
    }

    fn info(rate: u32, channels: u16) -> StreamInfo {
        StreamInfo {
            sample_rate: rate,
            channels,
            format: SampleFormat::Int { bits: 24 },
        }
    }

    /// A mono `freq`-Hz sine of `n` samples at amplitude `amp` (24-bit scale).
    fn sine(freq: f32, fs: f32, n: usize, amp: f32) -> Vec<i32> {
        (0..n)
            .map(|i| (amp * (2.0 * PI * freq * i as f32 / fs).sin()).round() as i32)
            .collect()
    }

    /// Peak magnitude over the steady-state tail (second half, past the transient).
    fn tail_peak(samples: &[i32]) -> f32 {
        samples[samples.len() / 2..]
            .iter()
            .map(|&x| x.unsigned_abs())
            .max()
            .unwrap_or(0) as f32
    }

    /// Build a [`DspSink`] over `inner` with a throwaway analyzer buffer (the tests
    /// assert on the audio path, not the spectrum).
    fn dsp_sink(inner: Capture, shared: DspShared) -> DspSink<Capture> {
        DspSink::new(
            inner,
            shared,
            Arc::new(Mutex::new(SpectrumFrame::default())),
            Arc::new(Mutex::new(LiveLoudnessFrame::default())),
        )
    }

    /// A one-unit chain (the EQ unit enabled); `edit` tweaks that unit.
    fn chain_with(edit: impl FnOnce(&mut EqUnit)) -> DspShared {
        let mut unit = EqUnit::default();
        edit(&mut unit);
        Arc::new(Mutex::new(DspChain {
            units: vec![DspUnit::Eq(unit)],
            generation: 1,
            limiter: NO_LIMITER,
        }))
    }

    /// END-TO-END: the output limiter, wired into the real [`DspSink`], keeps a boosted
    /// chain off the 24-bit clamp boundary. A -6 dBFS tone through a +12 dB bell lands at
    /// ~+6 dBFS pre-limit and would hard-clip the conversion; with the default limiter on,
    /// no output sample reaches full scale. The same chain with the limiter OFF clips,
    /// proving it's the safety net (not the EQ) that holds the line.
    #[test]
    fn the_output_limiter_keeps_a_boosted_chain_under_full_scale() {
        let boosted = |limiter: LimiterConfig| {
            let mut unit = EqUnit::default();
            unit.bands[3] = bell(1_000.0, 12.0, 1.0);
            Arc::new(Mutex::new(DspChain {
                units: vec![DspUnit::Eq(unit)],
                generation: 1,
                limiter,
            }))
        };
        // A -6 dBFS 1 kHz tone, interleaved stereo; +12 dB at 1 kHz pushes it to ~+6 dBFS.
        let mono = sine(1_000.0, FS, 8_192, 0.5 * CANONICAL_MAX);
        let stereo: Vec<i32> = mono.iter().flat_map(|&x| [x, x]).collect();
        let clamp_hits = |out: &[i32]| {
            out.iter()
                .filter(|&&x| x.unsigned_abs() >= CANONICAL_MAX as u32)
                .count()
        };

        // Limiter ON (the default safety net): nothing reaches the clamp boundary.
        let mut on = dsp_sink(
            Capture {
                info: info(48_000, 2),
                out: Vec::new(),
            },
            boosted(LimiterConfig::default()),
        );
        on.write(&stereo).unwrap();
        assert_eq!(
            clamp_hits(&on.inner.out),
            0,
            "the limiter must keep a boosted chain off the full-scale clamp"
        );
        assert!(
            tail_peak(&on.inner.out) > 0.2 * CANONICAL_MAX,
            "the tone must still play (the limiter attenuates, it doesn't mute)"
        );

        // Limiter OFF: the same chain clips, so the limiter is what prevents it.
        let mut off = dsp_sink(
            Capture {
                info: info(48_000, 2),
                out: Vec::new(),
            },
            boosted(NO_LIMITER),
        );
        off.write(&stereo).unwrap();
        assert!(
            clamp_hits(&off.inner.out) > 0,
            "without the limiter the boosted chain must clip (control case)"
        );
    }

    /// A sink that discards everything (no capture buffer), so a benchmark of
    /// `DspSink`'s own per-block cost isn't dominated by an inner sink growing a Vec.
    struct Discard {
        info: StreamInfo,
    }
    impl Sink for Discard {
        fn stream_info(&self) -> StreamInfo {
            self.info
        }
        fn write(&mut self, _frames: &[i32]) -> Result<(), SinkError> {
            Ok(())
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            Ok(())
        }
    }

    /// The per-audio-block `sync` must clone the chain ONLY when the generation moved
    /// (a UI edit), never on the steady-state path, otherwise it heap-allocates a Vec
    /// of units (each a Vec of bands + a name) on the audio feeder thread every block,
    /// under the UI-shared chain lock. `chain_if_changed` encodes that decision, so the
    /// unchanged path returns `None` (no clone).
    #[test]
    fn sync_clones_the_chain_only_when_the_generation_changes() {
        let shared = chain_with(|eq| eq.enabled = true); // generation 1
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 2),
                out: Vec::new(),
            },
            shared.clone(),
        );
        let frames = sine(1_000.0, FS, 256, 0.3 * 8_388_607.0);

        // The first block applies generation 1: a clone to build the bank is expected.
        assert!(
            sink.chain_if_changed().0.is_some(),
            "the first sync clones to apply the chain"
        );
        sink.write(&frames).unwrap();

        // Steady state: the generation hasn't moved, so no clone per block.
        assert!(
            sink.chain_if_changed().0.is_none(),
            "an unchanged generation must not re-clone the chain every block"
        );

        // A UI edit bumps the generation → a clone is needed again to rebuild the bank.
        shared.lock().unwrap().generation = 2;
        assert!(
            sink.chain_if_changed().0.is_some(),
            "a bumped generation re-clones to rebuild the filter bank"
        );
    }

    /// Sanity: the `alloc-probe` counting allocator really IS installed for this test
    /// build, so a zero count in the constraint test below means "no allocation", not
    /// "the probe isn't wired up" (a false green).
    #[test]
    fn alloc_probe_is_installed_for_the_host_test_build() {
        let (_, probe) = alloc_probe::measure(|| Vec::<u8>::with_capacity(4096));
        assert!(
            probe.allocs >= 1 && probe.bytes >= 4096,
            "the counting allocator must be installed (measured {probe:?})"
        );
    }

    /// Memory constraint (constraint-driven, via the `alloc-probe` counting allocator):
    /// steady-state `DspSink::write` must not allocate PER BLOCK on the audio feeder
    /// thread. This is the teeth behind `chain_if_changed` and the reused scratch
    /// buffers: it fails loudly if a future change reintroduces a per-block clone/alloc
    /// on the real-time path (which risks an underrun).
    ///
    /// The real constraint is "allocation does not grow with the number of blocks", so
    /// it is measured as a SECOND batch allocating zero after a first batch has absorbed
    /// any one-time setup (a lazy init, e.g. the analyzer's first FFT scratch, can land
    /// on a different block per platform; what must never happen is a per-block alloc).
    #[test]
    fn dsp_sink_write_does_not_allocate_per_steady_state_block() {
        let shared = chain_with(|eq| {
            eq.enabled = true;
            eq.bands = vec![bell(1_000.0, 6.0, 1.0)];
        });
        let mut sink = DspSink::new(
            Discard {
                info: info(48_000, 2),
            },
            shared,
            Arc::new(Mutex::new(SpectrumFrame::default())),
            Arc::new(Mutex::new(LiveLoudnessFrame::default())),
        );
        let frames = sine(1_000.0, FS, 512, 0.3 * 8_388_607.0);
        // Warm: build the filter bank + scratch buffers and trigger the first FFT hops.
        for _ in 0..16 {
            sink.write(&frames).unwrap();
        }
        let batch = |sink: &mut DspSink<Discard>| {
            alloc_probe::measure(|| {
                for _ in 0..256 {
                    sink.write(&frames).unwrap();
                }
            })
            .1
        };
        // First batch absorbs any lingering one-time setup; the second is pure steady
        // state and must allocate nothing (allocation did not grow with block count).
        let first = batch(&mut sink);
        let second = batch(&mut sink);
        assert_eq!(
            second.allocs, 0,
            "steady-state audio blocks must not allocate per block \
             (first batch {} allocations, second batch {})",
            first.allocs, second.allocs
        );
    }

    /// Microbenchmark (ignored): the steady-state per-block `write` cost with an active
    /// one-unit EQ chain, over a discarding sink. Run with
    /// `cargo test -p soul-player-host bench_dsp_sink_write -- --ignored --nocapture`.
    /// After the `sync` fix the hot path no longer clones the chain per block, so the
    /// cost is just the i32↔f32 conversions + the biquad cascade.
    #[test]
    #[ignore = "timing benchmark; run with --ignored --nocapture"]
    fn bench_dsp_sink_write_per_block() {
        let shared = chain_with(|eq| {
            eq.enabled = true;
            eq.bands = vec![bell(1_000.0, 6.0, 1.0)];
        });
        let mut sink = DspSink::new(
            Discard {
                info: info(48_000, 2),
            },
            shared,
            Arc::new(Mutex::new(SpectrumFrame::default())),
            Arc::new(Mutex::new(LiveLoudnessFrame::default())),
        );
        let frames = sine(1_000.0, FS, 512, 0.3 * 8_388_607.0);
        for _ in 0..10 {
            sink.write(&frames).unwrap();
        }
        let n = 100_000u32;
        let t = std::time::Instant::now();
        for _ in 0..n {
            sink.write(&frames).unwrap();
        }
        let per = t.elapsed() / n;
        eprintln!("DspSink::write steady-state = {per:?}/block (512 stereo frames, 1-unit EQ)");
    }

    // ---- DspSink behaviour ----------------------------------------------------

    #[test]
    fn dsp_sink_forwards_exclusive_from_the_wrapped_sink() {
        // Regression: the engine reads `Sink::exclusive()` THROUGH this DSP wrapper to
        // decide native-rate switching. If `DspSink` used the trait default (`false`),
        // the whole bit-perfect / exclusive-output feature would be silently inert.
        struct Inner(bool);
        impl Sink for Inner {
            fn stream_info(&self) -> StreamInfo {
                info(48_000, 2)
            }
            fn exclusive(&self) -> bool {
                self.0
            }
            fn write(&mut self, _: &[i32]) -> Result<(), SinkError> {
                Ok(())
            }
            fn flush(&mut self) -> Result<(), SinkError> {
                Ok(())
            }
        }
        let spectrum = || Arc::new(Mutex::new(SpectrumFrame::default()));
        let live = || Arc::new(Mutex::new(LiveLoudnessFrame::default()));
        let exclusive = DspSink::new(
            Inner(true),
            Arc::new(Mutex::new(DspChain::default())),
            spectrum(),
            live(),
        );
        assert!(
            exclusive.exclusive(),
            "an exclusive inner sink reports exclusive through the wrapper"
        );
        let shared = DspSink::new(
            Inner(false),
            Arc::new(Mutex::new(DspChain::default())),
            spectrum(),
            live(),
        );
        assert!(
            !shared.exclusive(),
            "a shared inner sink reports shared through the wrapper"
        );
    }

    /// The DSP sink's live meter publishes the current loudness/peak of the pre-chain signal:
    /// after a few seconds of a known tone the shared frame carries a finite short-term LUFS
    /// and a peak near the tone's level.
    #[test]
    fn dsp_sink_publishes_live_loudness() {
        let live = Arc::new(Mutex::new(LiveLoudnessFrame::default()));
        let mut sink = DspSink::new(
            Capture {
                info: info(48_000, 2),
                out: Vec::new(),
            },
            Arc::new(Mutex::new(DspChain::default())), // empty chain = passthrough
            Arc::new(Mutex::new(SpectrumFrame::default())),
            live.clone(),
        );
        // ~4 s of a -6 dBFS 1 kHz stereo tone fills the 3 s short-term window.
        let dph = 2.0 * PI * 1_000.0 / 48_000.0;
        let n = 48_000 * 4;
        let mut buf = Vec::with_capacity(n * 2);
        for i in 0..n {
            let s = (0.5 * 8_388_607.0 * (i as f32 * dph).sin()) as i32;
            buf.push(s);
            buf.push(s);
        }
        sink.write(&buf).unwrap();

        let f = *live.lock().unwrap();
        assert!(f.seq > 0, "the meter published frames");
        assert!(
            f.short_term_lufs.is_finite() && f.short_term_lufs < 0.0,
            "a steady tone yields a finite (negative) short-term LUFS, got {}",
            f.short_term_lufs
        );
        assert!(
            (f.peak_dbfs - (-6.02)).abs() < 1.0,
            "a half-scale tone peaks near -6 dBFS, got {}",
            f.peak_dbfs
        );
        assert_eq!(
            f.limiter_gr_db, 0.0,
            "a passthrough chain reports no limiter gain reduction"
        );
    }

    /// The DspSink publishes the limiter's per-block gain reduction, so the UI's
    /// clip/overload indicator shows the safety net engaging. A boosted chain on a hot
    /// tone reports a negative reduction (vs the zero a passthrough reports above).
    #[test]
    fn dsp_sink_publishes_limiter_gain_reduction() {
        let live = Arc::new(Mutex::new(LiveLoudnessFrame::default()));
        let mut unit = EqUnit::default();
        unit.bands[3] = bell(1_000.0, 12.0, 1.0);
        let shared = Arc::new(Mutex::new(DspChain {
            units: vec![DspUnit::Eq(unit)],
            generation: 1,
            limiter: LimiterConfig::default(), // enabled, -0.3 dBTP
        }));
        let mut sink = DspSink::new(
            Capture {
                info: info(48_000, 2),
                out: Vec::new(),
            },
            shared,
            Arc::new(Mutex::new(SpectrumFrame::default())),
            live.clone(),
        );
        // A -3 dBFS 1 kHz stereo tone through a +12 dB bell at 1 kHz drives it well over
        // the ceiling, so the limiter must pull it down.
        let dph = 2.0 * PI * 1_000.0 / 48_000.0;
        let n = 48_000;
        let mut buf = Vec::with_capacity(n * 2);
        for i in 0..n {
            let s = (0.7 * 8_388_607.0 * (i as f32 * dph).sin()) as i32;
            buf.push(s);
            buf.push(s);
        }
        sink.write(&buf).unwrap();
        let f = *live.lock().unwrap();
        assert!(
            f.limiter_gr_db < -0.5,
            "the engaged limiter publishes its gain reduction, got {}",
            f.limiter_gr_db
        );
    }

    #[test]
    fn a_dsp_unit_eq_applies_the_same_gain_as_the_bare_eq_unit() {
        // The typed-unit wrapper must be behaviour-identical to the old EQ-only
        // chain: a `DspUnit::Eq` built from the same `EqUnit` boosts its band by the
        // same gain. Guards the enum generalization against a regression.
        let n = 24_000; // 0.5 s
        let amp = 3_000_000.0; // ~0.36 FS, headroom for a +6 dB boost
        let mut unit = EqUnit::default();
        unit.bands[3] = bell(1000.0, 6.0, 1.0);
        let shared = Arc::new(Mutex::new(DspChain {
            units: vec![DspUnit::Eq(unit)],
            generation: 1,
            limiter: NO_LIMITER,
        }));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );
        let input = sine(1000.0, FS, n, amp);
        let in_peak = tail_peak(&input);
        sink.write(&input).unwrap();
        let gain = tail_peak(&sink.inner.out) / in_peak;
        let want = db_to_lin(6.0); // ≈1.995×
        assert!(
            (gain / want - 1.0).abs() < 0.08,
            "a DspUnit::Eq +6 dB band should ~double the 1 kHz amplitude: gain {gain:.3}, want {want:.3}"
        );
    }

    #[test]
    fn dsp_sink_reopen_redesigns_the_eq_for_the_new_rate() {
        // After a native-rate reopen, the EQ must be RE-designed for the device's NEW
        // rate. A bell at 1 kHz boosts a 1 kHz tone at 48k; after reopening at 96k, a
        // 1 kHz tone (generated at 96k) must STILL be boosted, if the filter kept its
        // 48k coefficients, that tone would land at the wrong normalized frequency and
        // NOT be boosted (the staleness bug this guards against).
        let n = 24_000;
        let amp = 3_000_000.0;
        let mut unit = EqUnit::default();
        unit.bands[3] = bell(1000.0, 6.0, 1.0);
        let shared = Arc::new(Mutex::new(DspChain {
            units: vec![DspUnit::Eq(unit)],
            generation: 1,
            limiter: NO_LIMITER,
        }));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );

        // At 48k: the 1 kHz tone is boosted ~+6 dB.
        let in48 = sine(1000.0, 48_000.0, n, amp);
        let in_peak = tail_peak(&in48);
        sink.write(&in48).unwrap();
        let gain48 = tail_peak(&sink.inner.out) / in_peak;
        assert!(
            (gain48 / db_to_lin(6.0) - 1.0).abs() < 0.1,
            "1 kHz boosted at 48k: gain {gain48:.3}"
        );

        // Reopen the device at 96k (Capture::reopen changes its rate + clears output).
        sink.reopen(96_000).unwrap();
        assert_eq!(
            sink.stream_info().sample_rate,
            96_000,
            "reopen forwards the new device rate"
        );

        // At 96k: a 1 kHz tone (generated at 96k) is STILL boosted, EQ redesigned.
        let in96 = sine(1000.0, 96_000.0, n, amp);
        let in_peak96 = tail_peak(&in96);
        sink.write(&in96).unwrap();
        let gain96 = tail_peak(&sink.inner.out) / in_peak96;
        assert!(
            (gain96 / db_to_lin(6.0) - 1.0).abs() < 0.15,
            "the 1 kHz band must follow the rate change (redesigned for 96k): gain {gain96:.3}"
        );
    }

    #[test]
    fn dsp_sink_reopen_refreshes_the_channel_count() {
        // A reopen can land on a device with a DIFFERENT channel count, not only a new
        // rate (#582). DspSink deinterleaves the EQ, analyzer, and loudness meter by its
        // OWN channel count, so a reopen must refresh it. Start stereo, reopen onto a MONO
        // device, then feed a mono 1 kHz tone: a +6 dB bell must still boost it. If the
        // stale stereo count survived, DspSink would split the mono buffer into two
        // half-rate "channels" and filter the wrong frequency, so the boost would be off.
        let n = 24_000;
        let amp = 3_000_000.0;
        let shared = chain_with(|c| c.bands[3] = bell(1000.0, 6.0, 1.0));
        let mut sink = DspSink::new(
            ChannelSwitch {
                info: info(48_000, 2),
                next_channels: 1,
                out: Vec::new(),
            },
            shared,
            Arc::new(Mutex::new(SpectrumFrame::default())),
            Arc::new(Mutex::new(LiveLoudnessFrame::default())),
        );

        // Reopen onto the mono device at 96k.
        sink.reopen(96_000).unwrap();
        assert_eq!(
            sink.stream_info().channels,
            1,
            "reopen forwards the device's new channel count"
        );

        // A mono 1 kHz tone at the new rate must be boosted ~+6 dB: proof the EQ
        // deinterleaves by the refreshed mono count (and was redesigned for 96k).
        let input = sine(1000.0, 96_000.0, n, amp);
        let in_peak = tail_peak(&input);
        sink.write(&input).unwrap();
        let gain = tail_peak(&sink.inner.out) / in_peak;
        assert!(
            (gain / db_to_lin(6.0) - 1.0).abs() < 0.15,
            "after a reopen to mono the 1 kHz band must still boost the mono tone \
             (channels refreshed): gain {gain:.3}"
        );
    }

    #[test]
    fn disabled_or_flat_is_a_bit_exact_passthrough() {
        let input = sine(1000.0, FS, 4096, 3_000_000.0);
        // Disabled.
        let off = Arc::new(Mutex::new(DspChain::default()));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            off,
        );
        sink.write(&input).unwrap();
        assert_eq!(sink.inner.out, input, "a disabled EQ is bit-exact");
        // Enabled but all-flat (default bands, 0 dB everywhere).
        let flat = chain_with(|_| {});
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            flat,
        );
        sink.write(&input).unwrap();
        assert_eq!(sink.inner.out, input, "an all-flat EQ is bit-exact");
    }

    #[test]
    fn boosting_a_band_raises_its_center_frequency_by_that_gain() {
        let n = 24_000; // 0.5 s
        let amp = 3_000_000.0; // ~0.36 FS, headroom for a +6 dB boost
        // +6 dB bell at 1 kHz on band index 3 (retune it to 1 kHz).
        let shared = chain_with(|c| {
            c.bands[3] = bell(1000.0, 6.0, 1.0);
        });
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );
        let input = sine(1000.0, FS, n, amp);
        let in_peak = tail_peak(&input);
        sink.write(&input).unwrap();
        let out_peak = tail_peak(&sink.inner.out);
        let gain = out_peak / in_peak;
        let want = db_to_lin(6.0); // ≈1.995×
        assert!(
            (gain / want - 1.0).abs() < 0.08,
            "a +6 dB band should ~double the 1 kHz amplitude: gain {gain:.3}, want {want:.3}"
        );
    }

    #[test]
    fn a_distant_frequency_is_left_alone() {
        let n = 24_000;
        let amp = 3_000_000.0;
        // +10 dB narrow bell at 1 kHz, but drive a 100 Hz tone.
        let shared = chain_with(|c| c.bands[3] = bell(1000.0, 10.0, 2.0));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );
        let input = sine(100.0, FS, n, amp);
        let in_peak = tail_peak(&input);
        sink.write(&input).unwrap();
        let out_peak = tail_peak(&sink.inner.out);
        let gain = out_peak / in_peak;
        assert!(
            (gain - 1.0).abs() < 0.06,
            "a 1 kHz band should barely touch 100 Hz: gain {gain:.3}"
        );
    }

    #[test]
    fn stereo_channels_are_filtered_independently() {
        let n = 12_000;
        let amp = 3_000_000.0;
        let left = sine(1000.0, FS, n, amp);
        let mut interleaved = Vec::with_capacity(n * 2);
        for &l in &left {
            interleaved.push(l);
            interleaved.push(0); // right silent
        }
        let shared = chain_with(|c| c.bands[3] = bell(1000.0, 6.0, 1.0));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 2),
                out: Vec::new(),
            },
            shared,
        );
        sink.write(&interleaved).unwrap();
        let out = &sink.inner.out;
        assert!(
            out.iter().skip(1).step_by(2).all(|&r| r == 0),
            "the silent right channel must stay silent (no inter-channel bleed)"
        );
        let out_left: Vec<i32> = out.iter().step_by(2).copied().collect();
        assert!(
            tail_peak(&out_left) > amp * 1.8,
            "the left channel's 1 kHz tone should be boosted ~+6 dB"
        );
    }

    #[test]
    fn a_generation_bump_is_picked_up_live() {
        let input = sine(1000.0, FS, 24_000, 3_000_000.0);
        let shared = Arc::new(Mutex::new(DspChain::default())); // starts off
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared.clone(),
        );
        sink.write(&input).unwrap();
        let flat_peak = tail_peak(&sink.inner.out);
        // Flip on a +6 dB boost at 1 kHz without rebuilding the sink.
        {
            let mut c = shared.lock().unwrap();
            let mut unit = EqUnit::default();
            unit.bands[3] = bell(1000.0, 6.0, 1.0);
            c.units = vec![DspUnit::Eq(unit)];
            c.generation += 1;
        }
        sink.inner.out.clear();
        sink.write(&input).unwrap();
        assert!(
            tail_peak(&sink.inner.out) > flat_peak * 1.5,
            "a live generation bump must take effect on the next block"
        );
    }

    #[test]
    fn two_units_apply_in_series() {
        let n = 24_000;
        let amp = 2_000_000.0; // ~0.24 FS, headroom for +6 dB total
        // Two units, each a +3 dB bell at 1 kHz → +6 dB overall (cascade adds in dB).
        let a = {
            let mut u = EqUnit::default();
            u.bands[3] = bell(1000.0, 3.0, 1.0);
            u
        };
        let b = {
            let mut u = EqUnit::default();
            u.bands[3] = bell(1000.0, 3.0, 1.0);
            u
        };
        let shared = Arc::new(Mutex::new(DspChain {
            units: vec![DspUnit::Eq(a), DspUnit::Eq(b)],
            generation: 1,
            limiter: NO_LIMITER,
        }));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );
        let input = sine(1000.0, FS, n, amp);
        let in_peak = tail_peak(&input);
        sink.write(&input).unwrap();
        let gain = tail_peak(&sink.inner.out) / in_peak;
        let want = db_to_lin(6.0); // ≈1.995×
        assert!(
            (gain / want - 1.0).abs() < 0.1,
            "two +3 dB units in series should give ~+6 dB: gain {gain:.3}, want {want:.3}"
        );
    }

    #[test]
    fn a_disabled_unit_in_the_chain_is_a_passthrough() {
        let n = 12_000;
        let amp = 3_000_000.0;
        // One enabled +6 dB bell, then a disabled unit with a big boost that must
        // NOT apply.
        let on = {
            let mut u = EqUnit::default();
            u.bands[3] = bell(1000.0, 6.0, 1.0);
            u
        };
        let off = {
            let mut u = EqUnit::default();
            u.bands[3] = bell(1000.0, 12.0, 1.0);
            u.enabled = false;
            u
        };
        let shared = Arc::new(Mutex::new(DspChain {
            units: vec![DspUnit::Eq(on), DspUnit::Eq(off)],
            generation: 1,
            limiter: NO_LIMITER,
        }));
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );
        let input = sine(1000.0, FS, n, amp);
        let gain = {
            let in_peak = tail_peak(&input);
            sink.write(&input).unwrap();
            tail_peak(&sink.inner.out) / in_peak
        };
        let want = db_to_lin(6.0); // only the enabled +6 dB unit applies
        assert!(
            (gain / want - 1.0).abs() < 0.1,
            "the disabled unit must not add gain: gain {gain:.3}, want {want:.3}"
        );
    }

    // ---- End-to-end: EQ applied to RESAMPLED audio (the previously untested seam) --

    use soul_audio_core::{Deck, DecodeError, Decoder, Progress, Quality, SeekableDecoder};

    /// A synthetic interleaved sine source at `rate` Hz, 24-bit, so a real `Deck` can
    /// decode → resample → (EQ) exactly as it does for a 44.1 kHz file into a 48 kHz
    /// device.
    struct SineDecoder {
        rate: u32,
        ch: usize,
        freq: f32,
        amp: f32,
        frames: u64,
        pos: u64,
    }
    impl Decoder for SineDecoder {
        fn stream_info(&self) -> StreamInfo {
            StreamInfo {
                sample_rate: self.rate,
                channels: self.ch as u16,
                format: SampleFormat::Int { bits: 24 },
            }
        }
        fn decode_into(&mut self, out: &mut [i32]) -> Result<usize, DecodeError> {
            let want = ((out.len() / self.ch) as u64).min(self.frames - self.pos) as usize;
            for f in 0..want {
                let t = (self.pos + f as u64) as f32 / self.rate as f32;
                let v = (self.amp * (2.0 * PI * self.freq * t).sin()).round() as i32;
                for c in 0..self.ch {
                    out[f * self.ch + c] = v;
                }
            }
            self.pos += want as u64;
            Ok(want * self.ch)
        }
    }
    impl SeekableDecoder for SineDecoder {
        fn seek_to(&mut self, sample: u64) -> Result<u64, DecodeError> {
            self.pos = sample.min(self.frames);
            Ok(self.pos)
        }
        fn total_frames(&self) -> Option<u64> {
            Some(self.frames)
        }
    }

    /// Goertzel magnitude of `freq` over one (deinterleaved) channel.
    fn goertzel(x: &[f32], freq: f32, fs: f32) -> f32 {
        let w = 2.0 * PI * freq / fs;
        let coeff = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for &v in x {
            let s0 = v + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        (s1 * s1 + s2 * s2 - coeff * s1 * s2).sqrt()
    }

    /// The left channel of interleaved stereo i32, as f32.
    fn left(interleaved: &[i32]) -> Vec<f32> {
        interleaved.iter().step_by(2).map(|&x| x as f32).collect()
    }

    /// Render ~1 s of a 1 kHz tone at `src_rate` through a real resampling `Deck` into
    /// a 48 kHz `DspSink` carrying `chain`, returning the captured device output.
    fn render_resampled(src_rate: u32, amp: f32, chain: DspShared) -> Vec<i32> {
        let cap = Capture {
            info: info(48_000, 2),
            out: Vec::new(),
        };
        let mut deck: Deck<_, _, 1> = Deck::new(dsp_sink(cap, chain), Quality::Hq);
        deck.load(SineDecoder {
            rate: src_rate,
            ch: 2,
            freq: 1000.0,
            amp,
            frames: u64::from(src_rate),
            pos: 0,
        })
        .unwrap();
        deck.play();
        loop {
            match deck.pump().unwrap() {
                Progress::Ended | Progress::Idle => break,
                _ => {}
            }
        }
        deck.sink().inner.out.clone()
    }

    /// THE regression for the resample→EQ seam: a 44.1 kHz tone into a 48 kHz device
    /// WITH an active EQ band must come out at the right SPEED (frame count scales by
    /// 48000/44100), the right PITCH (still 1 kHz, not shifted), and boosted at the
    /// correct POST-resample frequency, never slower / distorted.
    #[test]
    fn eq_on_a_resampled_tone_keeps_speed_pitch_and_boosts_correctly() {
        let amp = CANONICAL_MAX * 0.45; // headroom for a +6 dB boost without clipping
        let flat = chain_with(|u| {
            u.enabled = true;
            u.bands = default_bands().to_vec();
        });
        let boosted = chain_with(|u| {
            u.enabled = true;
            u.bands = vec![bell(1000.0, 6.0, 1.0)];
        });

        let flat_out = render_resampled(44_100, amp, flat);
        let boost_out = render_resampled(44_100, amp, boosted);
        let fs = 48_000.0;

        // SPEED: 44.1k → 48k stretches the frame count by 48000/44100. The slack
        // (±1024, as in the engine's single_track_plays_once_and_ends) absorbs the HQ
        // resampler's latency tail + 256-frame block padding, a wrong SPEED (e.g. not
        // resampling at all → ~44100 frames, or ×2 → ~24000) is far outside it.
        let want_frames = 44_100f64 * 48_000.0 / 44_100.0;
        let got_frames = (flat_out.len() / 2) as f64;
        assert!(
            (got_frames - want_frames).abs() <= 1024.0,
            "resampled output is the wrong length (wrong speed): got {got_frames}, want ~{want_frames}"
        );

        // PITCH: 1 kHz dominates; the wrong-speed candidates stay far below it.
        let l = left(&flat_out);
        let at_1k = goertzel(&l, 1000.0, fs);
        for cand in [500.0, 2000.0, 1000.0 * 48.0 / 44.1, 1000.0 * 44.1 / 48.0] {
            let other = goertzel(&l, cand, fs);
            assert!(
                other < at_1k * 0.1,
                "wrong-speed pitch candidate {cand:.0} Hz too strong: {other:.0} vs 1k {at_1k:.0}"
            );
        }

        // BOOST hits the right POST-resample frequency: +6 dB ≈ ×2 at 1 kHz.
        let boost_1k = goertzel(&left(&boost_out), 1000.0, fs);
        let ratio = boost_1k / at_1k;
        assert!(
            (ratio / 2.0 - 1.0).abs() < 0.15,
            "the +6 dB band should ~double 1 kHz on resampled audio: ratio {ratio:.2}"
        );

        // No gross clipping at this headroom (the boosted peak stays in 24-bit range).
        let peak = boost_out.iter().map(|&x| x.unsigned_abs()).max().unwrap() as f32;
        assert!(
            peak <= CANONICAL_MAX + 1.0,
            "unexpected clip at safe headroom: peak {peak}"
        );
    }

    /// Documents the ONE real distortion source in the EQ path: a boost beyond
    /// headroom hard-clips at the 24-bit sink, independent of resampling. The user's
    /// saved unit carried a +7.2 dB preamp (×2.29), which clips hot audio. (Not a
    /// pipeline bug; this pins the behavior that motivates clip-headroom UX.)
    #[test]
    fn a_boosting_preamp_clips_hot_audio() {
        let hot = sine(1000.0, FS, 4_800, CANONICAL_MAX * 0.95);
        let shared = chain_with(|u| {
            u.enabled = true;
            u.preamp_db = 7.2;
        });
        let mut sink = dsp_sink(
            Capture {
                info: info(48_000, 1),
                out: Vec::new(),
            },
            shared,
        );
        sink.write(&hot).unwrap();
        let peak = sink
            .inner
            .out
            .iter()
            .map(|&x| x.unsigned_abs())
            .max()
            .unwrap() as f32;
        assert!(
            (peak - CANONICAL_MAX).abs() < 2.0,
            "a +7.2 dB preamp clips hot audio to full scale (peak {peak})"
        );
    }

    /// Reproduces the reported fault end-to-end through the REAL resampling `Deck`:
    /// the user's saved unit (a big +7.2 dB preamp + a modest band) clips a hot
    /// 44.1 kHz tone played into a 48 kHz device, while the SAME bands at 0 dB preamp
    /// stay within full scale. This pins "weird audio when EQ is applied" to the
    /// configured gain (clipping), not the resample→EQ pipeline, and proves dropping
    /// the preamp is the fix, without touching a live device.
    #[test]
    fn configured_gain_drives_clipping_through_the_resample_path() {
        let amp = CANONICAL_MAX * 0.7; // a realistically hot (~-3 dBFS) source

        // The user's unit: +7.2 dB preamp (×2.29) → pushes the signal past full scale.
        let user_cfg = chain_with(|u| {
            u.enabled = true;
            u.preamp_db = 7.2;
            u.bands = vec![bell(349.0, 2.1, 1.0)];
        });
        let clipped = render_resampled(44_100, amp, user_cfg);
        let clamp = CANONICAL_MAX as i32;
        let n_clipped = clipped.iter().filter(|&&x| x.abs() >= clamp).count();
        assert!(
            n_clipped > 100,
            "the +7.2 dB preamp must hard-clip the resampled signal (clipped samples: {n_clipped})"
        );

        // The same bands at 0 dB preamp are within headroom → no clipping (clean).
        let safe_cfg = chain_with(|u| {
            u.enabled = true;
            u.preamp_db = 0.0;
            u.bands = vec![bell(349.0, 2.1, 1.0)];
        });
        let clean = render_resampled(44_100, amp, safe_cfg);
        let peak = clean.iter().map(|&x| x.unsigned_abs()).max().unwrap() as f32;
        assert!(
            peak < CANONICAL_MAX,
            "at 0 dB preamp the resampled signal stays within full scale (peak {peak})"
        );
    }
}
