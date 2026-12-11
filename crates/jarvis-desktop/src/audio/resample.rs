//! Streaming linear-interpolation resampler for mono f32.
//! Good enough for speech, AEC reference and level metering; keeps state across chunks.

pub struct LinearResampler {
    /// Input samples advanced per output sample.
    step: f64,
    /// Read position relative to the current chunk; -1.0 refers to `last`.
    pos: f64,
    last: f32,
}

impl LinearResampler {
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        Self {
            step: from_rate as f64 / to_rate as f64,
            pos: 0.0,
            last: 0.0,
        }
    }

    pub fn is_identity(&self) -> bool {
        (self.step - 1.0).abs() < f64::EPSILON
    }

    /// Resample `input`, appending to `out`.
    pub fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        loop {
            let floor = self.pos.floor();
            let i = floor as isize; // >= -1
            let b_idx = (i + 1) as usize;
            if b_idx >= input.len() {
                break;
            }
            let a = if i < 0 { self.last } else { input[i as usize] };
            let b = input[b_idx];
            let frac = (self.pos - floor) as f32;
            out.push(a + (b - a) * frac);
            self.pos += self.step;
        }
        self.pos -= input.len() as f64;
        self.last = *input.last().unwrap();
    }
}

/// 48 kHz → 16 kHz with a windowed-sinc low-pass first, so 8–24 kHz content
/// (keyboard clicks, hiss) does not alias down into the speech band.
pub struct Decimator3 {
    taps: Vec<f32>,
    history: Vec<f32>,
    phase: usize,
}

impl Default for Decimator3 {
    fn default() -> Self {
        Self::new()
    }
}

impl Decimator3 {
    const TAPS: usize = 63;

    pub fn new() -> Self {
        let n = Self::TAPS;
        let cutoff = 7_000.0 / 48_000.0; // normalised (cycles/sample)
        let mid = (n - 1) as f32 / 2.0;
        let mut taps: Vec<f32> = (0..n)
            .map(|i| {
                let x = i as f32 - mid;
                let sinc = if x == 0.0 {
                    2.0 * cutoff
                } else {
                    (2.0 * std::f32::consts::PI * cutoff * x).sin() / (std::f32::consts::PI * x)
                };
                // Blackman window
                let w = 0.42
                    - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (n - 1) as f32).cos()
                    + 0.08 * (4.0 * std::f32::consts::PI * i as f32 / (n - 1) as f32).cos();
                sinc * w
            })
            .collect();
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Self {
            taps,
            history: vec![0.0; n],
            phase: 0,
        }
    }

    pub fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = self.taps.len();
        for &x in input {
            self.history.rotate_left(1);
            self.history[n - 1] = x;
            self.phase += 1;
            if self.phase == 3 {
                self.phase = 0;
                out.push(self.history.iter().zip(&self.taps).map(|(h, t)| h * t).sum());
            }
        }
    }
}

/// f32 [-1, 1] → 16-bit PCM.
pub fn to_i16(x: &[f32]) -> Vec<i16> {
    x.iter().map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_passes_through() {
        let mut r = LinearResampler::new(48_000, 48_000);
        let mut out = Vec::new();
        r.process_into(&[0.1, 0.2, 0.3], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
    }

    #[test]
    fn ratio_is_kept_across_chunks() {
        for (from, to) in [(24_000u32, 48_000u32), (44_100, 48_000), (48_000, 16_000)] {
            let mut r = LinearResampler::new(from, to);
            let mut out = Vec::new();
            let chunk = vec![0.5f32; 441];
            for _ in 0..100 {
                r.process_into(&chunk, &mut out);
            }
            let expected = 441.0 * 100.0 * to as f64 / from as f64;
            assert!(
                (out.len() as f64 - expected).abs() <= 2.0,
                "{from}->{to}: got {} expected {expected}",
                out.len()
            );
            assert!(out.iter().all(|v| (v - 0.5).abs() < 1e-6 || out.len() < 2));
        }
    }

    #[test]
    fn interpolates_between_chunks() {
        let mut r = LinearResampler::new(1, 2);
        let mut out = Vec::new();
        r.process_into(&[0.0, 1.0], &mut out);
        r.process_into(&[2.0], &mut out);
        assert_eq!(out, vec![0.0, 0.5, 1.0, 1.5]);
    }

    fn tone(freq: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / 48_000.0).sin() * 0.5)
            .collect()
    }

    #[test]
    fn decimator_keeps_speech_and_removes_alias_band() {
        use crate::audio::levels::{dbfs, rms};
        for (freq, keep) in [(1_000.0, true), (3_000.0, true), (12_000.0, false), (17_000.0, false)] {
            let mut d = Decimator3::new();
            let mut out = Vec::new();
            d.process_into(&tone(freq, 48_000), &mut out);
            assert_eq!(out.len(), 16_000);
            let level = dbfs(rms(&out[1000..]));
            if keep {
                assert!(level > -10.0, "{freq} Hz lost: {level:.1} dBFS");
            } else {
                assert!(level < -50.0, "{freq} Hz aliased: {level:.1} dBFS");
            }
        }
    }
}
