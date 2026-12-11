//! Lock-free audio meters shared between the audio threads and the GUI.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[derive(Default)]
pub struct Levels {
    out_rms: AtomicU32,
    mic_raw_rms: AtomicU32,
    mic_clean_rms: AtomicU32,
    playing: AtomicBool,
    wake_score: AtomicU32,
    /// The assistant is thinking or running tools (counts as activity, not silence).
    busy: AtomicBool,
}

fn load(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}
fn store(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

impl Levels {
    pub fn out(&self) -> f32 {
        load(&self.out_rms)
    }
    pub fn mic_raw(&self) -> f32 {
        load(&self.mic_raw_rms)
    }
    pub fn mic_clean(&self) -> f32 {
        load(&self.mic_clean_rms)
    }
    pub fn playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }
    pub fn set_out(&self, rms: f32, playing: bool) {
        store(&self.out_rms, rms);
        self.playing.store(playing, Ordering::Relaxed);
    }
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }
    pub fn set_busy(&self, v: bool) {
        self.busy.store(v, Ordering::Relaxed);
    }
    /// Latest wake-word detector score (0..1).
    pub fn wake_score(&self) -> f32 {
        load(&self.wake_score)
    }
    pub fn set_wake_score(&self, v: f32) {
        store(&self.wake_score, v);
    }
    pub fn set_mic(&self, raw: f32, clean: f32) {
        // Light smoothing so the meters do not flicker.
        store(&self.mic_raw_rms, load(&self.mic_raw_rms) * 0.6 + raw * 0.4);
        store(&self.mic_clean_rms, load(&self.mic_clean_rms) * 0.6 + clean * 0.4);
    }
}

/// RMS of a block.
pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

/// RMS in dBFS, floored at -100.
pub fn dbfs(rms: f32) -> f32 {
    (20.0 * rms.max(1e-5).log10()).max(-100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbfs_of_full_scale_sine_is_about_minus_3() {
        let x: Vec<f32> = (0..4800)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 48000.0).sin())
            .collect();
        let d = dbfs(rms(&x));
        assert!((d + 3.01).abs() < 0.1, "{d}");
        assert_eq!(dbfs(0.0), -100.0);
    }
}
