use std::{any::type_name, time::Duration};

use rten_simd::{
    Isa, SimdOp,
    isa::GenericIsa,
    ops::{BitOps, FloatOps, NumOps},
};

use crate::buffer::AudioBuffer;

/// Shared live A/V buffering and limiter lookahead. Rebuild after changing it.
pub const LIVE_LATENCY: Duration = Duration::from_millis(10);
pub const TRUE_PEAK_FUTURE_SAMPLES: usize = 6;
const HISTORY_SAMPLES: usize = 5;
const RELEASE_SECONDS: f64 = 0.05;
// Leave a little room for interpolation of the changing gain envelope.
const PEAK_HEADROOM_DB: f64 = 0.2;

// ITU-R BS.1770 Annex 2, four polyphase filters with twelve taps each.
// https://www.itu.int/rec/R-REC-BS.1770
const COEFFS: [[f32; 12]; 4] = [
    // phase 0
    [
        0.001_708_984_4,
        0.010_986_328,
        -0.019_653_32,
        0.033_203_125,
        -0.059_448_242,
        0.137_329_1,
        0.972_167_97,
        -0.102_294_92,
        0.047_607_422,
        -0.026_611_328,
        0.014_892_578,
        -0.008_300_781,
    ],
    // phase 1
    [
        -0.029_174_805,
        0.029_296_875,
        -0.051_757_813,
        0.089_111_33,
        -0.166_503_9,
        0.465_087_9,
        0.779_785_16,
        -0.200_317_38,
        0.101_562_5,
        -0.058_227_54,
        0.033_081_055,
        -0.018_920_898,
    ],
    // phase 2 (= phase 1 reversed by symmetry)
    [
        -0.018_920_898,
        0.033_081_055,
        -0.058_227_54,
        0.101_562_5,
        -0.200_317_38,
        0.779_785_16,
        0.465_087_9,
        -0.166_503_9,
        0.089_111_33,
        -0.051_757_813,
        0.029_296_875,
        -0.029_174_805,
    ],
    // phase 3 (= phase 0 reversed by symmetry)
    [
        -0.008_300_781,
        0.014_892_578,
        -0.026_611_328,
        0.047_607_422,
        -0.102_294_92,
        0.972_167_97,
        0.137_329_1,
        -0.059_448_242,
        0.033_203_125,
        -0.019_653_32,
        0.010_986_328,
        0.001_708_984_4,
    ],
];

pub(crate) struct LookaheadLimiter {
    history: Vec<[f32; HISTORY_SAMPLES]>,
    gain: f64,
    release: f64,
    lookahead: usize,
    channels: Vec<Vec<f32>>,
    peaks: Vec<f32>,
    additional_peaks: Vec<f32>,
    envelope: Vec<f64>,
}

impl LookaheadLimiter {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self::new_for_channels(sample_rate, 2)
    }

    pub(crate) fn new_for_channels(sample_rate: u32, channels: usize) -> Self {
        Self {
            history: vec![[0.0; HISTORY_SAMPLES]; channels],
            gain: 1.0,
            release: 1.0 - (-1.0 / (RELEASE_SECONDS * f64::from(sample_rate))).exp(),
            lookahead: lookahead_samples(sample_rate),
            channels: vec![Vec::new(); channels],
            peaks: Vec::new(),
            additional_peaks: Vec::new(),
            envelope: Vec::new(),
        }
    }

    /// Future samples are a preview only: no samples are inserted, removed or
    /// shifted. The live event buffer holds the frames until preview is ready.
    pub(crate) fn process<const N: usize>(
        &mut self,
        frame: &mut (impl AudioBuffer + ?Sized),
        future: &[[f32; N]],
        future_gain: f64,
        ceiling_db: f64,
    ) -> f64 {
        let samples = frame.samples();
        let preview_len = self.lookahead + TRUE_PEAK_FUTURE_SAMPLES;
        debug_assert_eq!(frame.planes(), N);
        debug_assert_eq!(self.channels.len(), N);

        for (channel, (signal, history)) in
            self.channels.iter_mut().zip(&mut self.history).enumerate()
        {
            signal.clear();
            signal.extend_from_slice(history);
            signal.extend_from_slice(frame.plane(channel));
            signal.extend(future.iter().take(preview_len).map(|sample| {
                let value = sample[channel];
                if value.is_finite() {
                    (f64::from(value) * future_gain) as f32
                } else {
                    0.0
                }
            }));

            // Absent future audio is silence. History bridges packet boundaries.
            signal.resize(HISTORY_SAMPLES + samples + preview_len, 0.0);
            history.copy_from_slice(&signal[samples..samples + HISTORY_SAMPLES]);
        }

        let peaks = &mut self.peaks;
        peaks.resize(samples + self.lookahead, 0.0);
        let mut pairs = self.channels.chunks(2);
        let pair = pairs
            .next()
            .expect("limiter requires at least one audio channel");

        true_peaks(&pair[0], pair.get(1).unwrap_or(&pair[0]), peaks);

        for pair in pairs {
            self.additional_peaks.resize(peaks.len(), 0.0);
            true_peaks(
                &pair[0],
                pair.get(1).unwrap_or(&pair[0]),
                &mut self.additional_peaks,
            );

            for (peak, &additional) in peaks.iter_mut().zip(&self.additional_peaks) {
                *peak = peak.max(additional);
            }
        }
        let envelope = &mut self.envelope;
        envelope.clear();
        envelope.extend(peaks.iter().map(|&peak| f64::from(peak)));

        let ceiling = 10.0_f64.powf((ceiling_db - PEAK_HEADROOM_DB) / 20.0);
        // Propagate every peak's gain requirement backwards. A later, larger
        // peak must not postpone the attenuation needed by an earlier peak.
        // Reserve the interpolation support so gain has already settled for
        // samples contributing to a true peak. The full attack still fits in
        // the preview window and is independent of packet boundaries.
        let attack_samples = self
            .lookahead
            .saturating_sub(TRUE_PEAK_FUTURE_SAMPLES)
            .max(1);
        let attack_step = 1.0 / attack_samples as f64;
        for peak in envelope.iter_mut() {
            *peak = if *peak > ceiling {
                ceiling / *peak
            } else {
                1.0
            };
        }

        for index in (0..envelope.len().saturating_sub(1)).rev() {
            envelope[index] = envelope[index].min(envelope[index + 1] + attack_step);
        }

        let mut minimum_gain: f64 = 1.0;

        for index in 0..samples {
            let support_end = (index + TRUE_PEAK_FUTURE_SAMPLES + 1).min(envelope.len());
            let required = envelope[index..support_end]
                .iter()
                .copied()
                .fold(1.0_f64, f64::min);
            // Recover in dB: an additive step towards unity would produce
            // a large relative jump after strong attenuation, creating new
            // intersample peaks between adjacent output samples.
            let released = if self.gain == 1.0 {
                1.0
            } else {
                self.gain.max(f64::MIN_POSITIVE).powf(1.0 - self.release)
            };
            self.gain = released.min(required);

            let sample_peak = self
                .channels
                .iter()
                .map(|signal| f64::from(signal[HISTORY_SAMPLES + index].abs()))
                .fold(0.0, f64::max);

            if sample_peak * self.gain > ceiling {
                self.gain = ceiling / sample_peak;
            }

            minimum_gain = minimum_gain.min(self.gain);

            envelope[index] = self.gain;
        }

        for (channel, signal) in self.channels.iter().enumerate() {
            let output = frame.plane_mut(channel);

            for (index, sample) in output.iter_mut().enumerate() {
                *sample = (f64::from(signal[HISTORY_SAMPLES + index]) * envelope[index]) as f32;
            }
        }

        -20.0 * minimum_gain.log10()
    }
}

/// Four interpolation phases for both channels. The scalar and SIMD paths use
/// identical `f32` operations in identical order (no fused multiply-add), so
/// every ISA returns the same peaks. SIMD lanes run across adjacent samples.
fn true_peaks(left: &[f32], right: &[f32], peaks: &mut [f32]) {
    assert!(left.len() == right.len());
    assert!(left.len() >= peaks.len() + HISTORY_SAMPLES + TRUE_PEAK_FUTURE_SAMPLES);

    TruePeaks { left, right, peaks }.dispatch();
}

struct TruePeaks<'a> {
    left: &'a [f32],
    right: &'a [f32],
    peaks: &'a mut [f32],
}

impl SimdOp for TruePeaks<'_> {
    type Output = ();

    #[inline(always)]
    fn eval<I: Isa>(self, isa: I) {
        if type_name::<I>() == type_name::<GenericIsa>() {
            true_peaks_scalar(self.left, self.right, self.peaks);
            return;
        }

        let ops = isa.f32();
        let lanes = ops.len();
        let end = self.peaks.len() / lanes * lanes;

        for index in (0..end).step_by(lanes) {
            let mut peak = ops.zero();

            for channel in [self.left, self.right] {
                peak = ops.max(peak, ops.abs(ops.load(&channel[index + HISTORY_SAMPLES..])));

                for coefficients in COEFFS {
                    let mut reconstructed = ops.zero();

                    for (tap, coefficient) in coefficients.iter().enumerate() {
                        let values = ops.load(&channel[index + 11 - tap..]);

                        reconstructed =
                            ops.add(reconstructed, ops.mul(ops.splat(*coefficient), values));
                    }

                    peak = ops.max(peak, ops.abs(reconstructed));
                }
            }

            ops.store(peak, &mut self.peaks[index..]);
        }

        true_peaks_scalar_from(self.left, self.right, self.peaks, end);
    }
}

fn true_peaks_scalar(left: &[f32], right: &[f32], peaks: &mut [f32]) {
    true_peaks_scalar_from(left, right, peaks, 0);
}

fn true_peaks_scalar_from(left: &[f32], right: &[f32], peaks: &mut [f32], first: usize) {
    for (index, peak) in peaks.iter_mut().enumerate().skip(first) {
        let mut maximum = 0.0_f32;

        for channel in [left, right] {
            let window = &channel[index..index + 12];

            maximum = maximum.max(window[HISTORY_SAMPLES].abs());

            for coefficients in COEFFS {
                let mut reconstructed = 0.0_f32;

                for (tap, coefficient) in coefficients.iter().enumerate() {
                    reconstructed += coefficient * window[11 - tap];
                }

                maximum = maximum.max(reconstructed.abs());
            }
        }

        *peak = maximum;
    }
}

pub fn lookahead_samples(sample_rate: u32) -> usize {
    (LIVE_LATENCY.as_secs_f64() * f64::from(sample_rate)).ceil() as usize
}

#[cfg(test)]
mod tests {
    use crate::buffer::AudioBuffer;
    use crate::test_support::Audio as TestAudio;

    use crate::analysis::loudness::LoudnessAnalyzer;

    use super::*;

    fn process_packets(signal: &[[f32; 2]], sizes: &[usize]) -> Vec<[f32; 2]> {
        let mut limiter = LookaheadLimiter::new(48_000);
        let mut output = Vec::new();
        let mut offset = 0;
        let mut packet = 0;

        while offset < signal.len() {
            let end = (offset + sizes[packet % sizes.len()]).min(signal.len());
            let mut frame = TestAudio::new(end - offset);
            frame.set_rate(48_000);
            frame.set_pts(Some(offset as i64));

            for channel in 0..2 {
                for (sample, input) in frame
                    .plane_mut(channel)
                    .iter_mut()
                    .zip(&signal[offset..end])
                {
                    *sample = input[channel];
                }
            }

            limiter.process(&mut frame, &signal[end..], 1.0, -1.0);
            assert_eq!(frame.pts(), Some(offset as i64));
            assert_eq!(frame.samples(), end - offset);

            for index in 0..frame.samples() {
                output.push([frame.plane(0)[index], frame.plane(1)[index]]);
            }

            offset = end;
            packet += 1;
        }

        output
    }

    #[test]
    fn dispatched_true_peaks_match_scalar_for_odd_sizes_and_stereo_transients() {
        for count in [0, 1, 2, 3, 17, 1024, 1505] {
            let (left, right): (Vec<f32>, Vec<f32>) =
                (0..count + HISTORY_SAMPLES + TRUE_PEAK_FUTURE_SAMPLES)
                    .map(|index| {
                        let left = ((index as f64 * 0.713).sin() * 3.0)
                            + if index % 7 == 0 { 2.0 } else { 0.0 };
                        let right = (index as f64 * 2.931).cos() * 0.01;
                        (left as f32, right as f32)
                    })
                    .unzip();
            let mut scalar = vec![0.0; count];
            let mut dispatched = vec![0.0; count];
            true_peaks_scalar(&left, &right, &mut scalar);
            true_peaks(&left, &right, &mut dispatched);
            assert_eq!(
                scalar, dispatched,
                "SIMD changed a true peak for {count} samples"
            );
        }
    }

    #[test]
    fn anticipates_a_peak_in_the_next_packet_without_shifting_audio() {
        let mut input = vec![[0.1, -0.025]; 5_000];
        input[960] = [2.0, -0.5];
        let output = process_packets(&input, &[960]);

        assert_eq!(output.len(), input.len());
        assert_eq!(output[0][0], 0.1);
        assert!(
            output[800][0] < 0.09,
            "gain must fall before the future peak"
        );
        assert!(output[950][0] < output[800][0]);
        assert!(output[960][0] <= 10.0_f32.powf(-1.0 / 20.0));
        assert!(output[4_999][0] > output[970][0]);

        for sample in output {
            assert!((sample[1] + sample[0] * 0.25).abs() < 1e-7);
        }
    }

    #[test]
    fn packet_boundaries_do_not_change_the_limiter_envelope() {
        let input: Vec<_> = (0..12_000)
            .map(|index| {
                let amplitude = if index % 1_021 == 0 { 2.0 } else { 0.2 };
                [amplitude, -amplitude * 0.3]
            })
            .collect();
        let whole = process_packets(&input, &[input.len()]);
        let packets = process_packets(&input, &[1, 333, 1_024, 777]);

        assert_eq!(whole, packets);
    }

    #[test]
    fn later_larger_peaks_do_not_mask_earlier_intersample_peaks() {
        for (amplitude, later_peak) in [(1.8, 2.0), (100.0, 100.0), (100.0, 10.0)] {
            for distance in [1, 2, 10, 50, 100, 200, 400] {
                let mut input = vec![[0.0; 2]; 3_000];

                for (index, sample) in input[1_000..1_016].iter_mut().enumerate() {
                    let phase = std::f64::consts::TAU * 12_000.0 * index as f64 / 48_000.0
                        + std::f64::consts::FRAC_PI_4;
                    *sample = [(amplitude * phase.sin()) as f32; 2];
                }

                input[1_000 + distance] = [later_peak; 2];
                let output = process_packets(&input, &[1_024]);
                let left: Vec<_> = output.iter().map(|sample| sample[0]).collect();
                let mut analyzer = LoudnessAnalyzer::new(48_000).unwrap();
                let peak = analyzer
                    .process_samples(&left, &left)
                    .true_peak_dbtp
                    .unwrap();

                assert!(
                    peak <= -1.0,
                    "amplitude {amplitude}, later {later_peak}, distance {distance}: {peak} dBTP exceeds ceiling"
                );
            }
        }
    }

    #[test]
    fn limits_intersample_peaks_measured_by_an_independent_analyzer() {
        for frequency in [997.0, 12_000.0, 19_000.0] {
            let input: Vec<_> = (0..24_000)
                .map(|index| {
                    let phase = std::f64::consts::TAU * frequency * index as f64 / 48_000.0
                        + std::f64::consts::FRAC_PI_4;
                    let amplitude = if index < 4_000 { 0.2 } else { 1.2 };
                    let sample = (phase.sin() * amplitude) as f32;
                    [sample, sample * -0.4]
                })
                .collect();
            let output = process_packets(&input, &[1_024]);
            let left: Vec<_> = output.iter().map(|sample| sample[0]).collect();
            let right: Vec<_> = output.iter().map(|sample| sample[1]).collect();
            let mut analyzer = LoudnessAnalyzer::new(48_000).unwrap();
            let metrics = analyzer.process_samples(&left, &right);

            assert!(
                metrics.true_peak_dbtp.unwrap() <= -1.0,
                "{frequency} Hz: {:?}",
                metrics.true_peak_dbtp
            );
        }
    }
}
