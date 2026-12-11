//! Audio engine: speaker + microphone + echo/noise front-end (WebRTC APM via `sonora`).
//!
//! ```text
//! mic ─► resample 48k ─► [APM capture: HPF → AEC3 → NS → AGC2] ─► Frame{raw, clean} ─► subscribers
//!                              ▲ reference
//! speaker tap ─► resample 48k ─┘ [APM render]
//! ```
//! Everything runs in 10 ms frames (480 samples at 48 kHz).

use super::capture::Mic;
use super::levels::{Levels, rms};
use super::playback::{FarEndTap, Player};
use super::resample::LinearResampler;
use jarvis_core::config::Audio;
use sonora::config::{
    AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression,
    NoiseSuppressionLevel,
};
use sonora::{AudioProcessing, Config as ApmConfig, StreamConfig};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const RATE: u32 = 48_000;
pub const FRAME: usize = 480;

/// One 10 ms block of microphone audio at 48 kHz, before and after processing.
#[derive(Clone)]
pub struct Frame {
    pub raw: Vec<f32>,
    pub clean: Vec<f32>,
}

pub struct AudioEngine {
    player: Option<Player>,
    mic_ok: bool,
    subscribers: Arc<Mutex<Vec<Sender<Frame>>>>,
    stop: Arc<AtomicBool>,
    _mic: Option<Mic>,
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Build the WebRTC APM settings from the user's audio settings.
pub fn apm_config(a: &Audio) -> ApmConfig {
    let ns = match a.noise_suppression.as_str() {
        "low" => Some(NoiseSuppressionLevel::Low),
        "moderate" => Some(NoiseSuppressionLevel::Moderate),
        "high" => Some(NoiseSuppressionLevel::High),
        "very_high" => Some(NoiseSuppressionLevel::VeryHigh),
        _ => None,
    };
    ApmConfig {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: a.aec.then(EchoCanceller::default),
        noise_suppression: ns.map(|level| NoiseSuppression {
            level,
            ..Default::default()
        }),
        // Conservative AGC: WebRTC's defaults (start +15 dB, up to +50 dB) also lift
        // room noise between words, which undoes NS and can trip the model's VAD.
        gain_controller2: a.agc.then(|| GainController2 {
            adaptive_digital: Some(AdaptiveDigital {
                initial_gain_db: 0.0,
                max_gain_db: 12.0,
                max_output_noise_level_dbfs: -60.0,
                ..AdaptiveDigital::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

impl AudioEngine {
    /// Open speaker and mic per settings. Missing devices are reported in the
    /// returned warnings instead of failing the whole engine.
    pub fn start(settings: &Audio, levels: Arc<Levels>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let player = match Player::open(&settings.output_device, levels.clone()) {
            Ok(p) => Some(p),
            Err(e) => {
                warnings.push(format!("ลำโพง: {e:#}"));
                None
            }
        };
        let mic = match Mic::open(&settings.input_device) {
            Ok(m) => Some(m),
            Err(e) => {
                warnings.push(format!("ไมค์: {e:#}"));
                None
            }
        };
        let subscribers: Arc<Mutex<Vec<Sender<Frame>>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(m) = &mic {
            let ctx = ProcCtx {
                mic_queue: m.queue.clone(),
                mic_rate: m.rate,
                tap: player.as_ref().map(|p| (p.far_end_tap(), p.device_rate())),
                settings: settings.clone(),
                levels,
                subscribers: subscribers.clone(),
                stop: stop.clone(),
            };
            if let Err(e) = std::thread::Builder::new()
                .name("audio-fe".into())
                .spawn(move || process_loop(ctx))
            {
                warnings.push(format!("เริ่ม audio thread ไม่ได้: {e}"));
            }
        }
        (
            Self {
                player,
                mic_ok: mic.is_some(),
                subscribers,
                stop,
                _mic: mic,
            },
            warnings,
        )
    }

    pub fn player(&self) -> Option<Player> {
        self.player.clone()
    }

    pub fn mic_ok(&self) -> bool {
        self.mic_ok
    }

    /// Receive every processed 10 ms frame from now on (until the receiver is dropped).
    pub fn subscribe(&self) -> Receiver<Frame> {
        let (tx, rx) = channel();
        self.subscribers.lock().unwrap().push(tx);
        rx
    }
}

struct ProcCtx {
    mic_queue: super::capture::MicQueue,
    mic_rate: u32,
    tap: Option<(FarEndTap, u32)>,
    settings: Audio,
    levels: Arc<Levels>,
    subscribers: Arc<Mutex<Vec<Sender<Frame>>>>,
    stop: Arc<AtomicBool>,
}

fn process_loop(ctx: ProcCtx) {
    let s = &ctx.settings;
    let use_apm = s.aec || s.agc || s.noise_suppression != "off";
    let mut apm = AudioProcessing::builder()
        .config(apm_config(s))
        .capture_config(StreamConfig::new(RATE, 1))
        .render_config(StreamConfig::new(RATE, 1))
        .build();

    let mut mic_rs = LinearResampler::new(ctx.mic_rate, RATE);
    let mut far_rs = ctx.tap.as_ref().map(|(_, r)| LinearResampler::new(*r, RATE));
    let mut cap: Vec<f32> = Vec::with_capacity(FRAME * 8);
    let mut far: Vec<f32> = Vec::with_capacity(FRAME * 8);
    let mut tmp: Vec<f32> = Vec::new();
    let mut render_out = vec![0.0f32; FRAME];
    let mut stats_tick = 0u32;

    while !ctx.stop.load(Ordering::Relaxed) {
        // Pull new mic + speaker-reference audio and bring both to 48 kHz.
        tmp.clear();
        tmp.extend(ctx.mic_queue.lock().unwrap().drain(..));
        mic_rs.process_into(&tmp, &mut cap);
        if let (Some((tap, _)), Some(rs)) = (&ctx.tap, far_rs.as_mut()) {
            tmp.clear();
            tmp.extend(tap.lock().unwrap().drain(..));
            rs.process_into(&tmp, &mut far);
            // Never let the reference run far ahead of the mic (clock drift / stalls).
            let max_far = FRAME * 50;
            if far.len() > max_far {
                far.drain(..far.len() - max_far);
            }
        }

        let mut consumed = 0;
        while cap.len() - consumed >= FRAME {
            let raw = cap[consumed..consumed + FRAME].to_vec();
            consumed += FRAME;
            let mut clean = vec![0.0f32; FRAME];
            if use_apm {
                if s.aec {
                    let render: Vec<f32> = if far.len() >= FRAME {
                        far.drain(..FRAME).collect()
                    } else {
                        vec![0.0; FRAME]
                    };
                    let _ = apm.process_render_f32(&[&render], &mut [&mut render_out]);
                }
                if apm.process_capture_f32(&[&raw], &mut [&mut clean]).is_err() {
                    clean.copy_from_slice(&raw);
                }
            } else {
                clean.copy_from_slice(&raw);
            }
            if s.half_duplex && ctx.levels.playing() {
                clean.fill(0.0);
            }
            ctx.levels.set_mic(rms(&raw), rms(&clean));

            let frame = Frame { raw, clean };
            ctx.subscribers
                .lock()
                .unwrap()
                .retain(|tx| tx.send(frame.clone()).is_ok());

            stats_tick += 1;
            // Only interesting while the speaker is actually playing.
            if s.aec && ctx.levels.playing() && stats_tick % 300 == 0 {
                let st = apm.statistics();
                tracing::debug!(
                    "AEC stats: ERLE {:?} dB, delay {:?} ms",
                    st.echo_return_loss_enhancement,
                    st.delay_ms
                );
            }
        }
        cap.drain(..consumed);
        std::thread::sleep(Duration::from_millis(4));
    }
}

/// Convenience used by tests and the audio test: process a whole signal offline.
#[cfg(test)]
pub fn process_offline(settings: &Audio, mic: &[f32], far: &[f32]) -> Vec<f32> {
    let mut apm = AudioProcessing::builder()
        .config(apm_config(settings))
        .capture_config(StreamConfig::new(RATE, 1))
        .render_config(StreamConfig::new(RATE, 1))
        .build();
    let mut out = Vec::with_capacity(mic.len());
    let mut r = vec![0.0f32; FRAME];
    let mut c = vec![0.0f32; FRAME];
    for (i, m) in mic.chunks_exact(FRAME).enumerate() {
        let f = far.get(i * FRAME..(i + 1) * FRAME).unwrap_or(&[0.0; FRAME]);
        let _ = apm.process_render_f32(&[f], &mut [&mut r]);
        apm.process_capture_f32(&[m], &mut [&mut c]).unwrap();
        out.extend_from_slice(&c);
    }
    out
}

/// Pseudo-speech test signal: voiced harmonics with a moving pitch and syllable envelope.
pub fn speech_like_signal(rate: u32, seconds: f32) -> Vec<f32> {
    let n = (rate as f32 * seconds) as usize;
    let mut phase = 0.0f32;
    let mut seed = 0x1234_5678u32;
    (0..n)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let f0 = 140.0 + 60.0 * (t * 1.3).sin() + 25.0 * (t * 5.1).sin();
            phase += 2.0 * std::f32::consts::PI * f0 / rate as f32;
            let mut v = 0.0;
            for h in 1..=12 {
                let formant = 1.0 / (1.0 + ((h as f32 * f0 - 700.0) / 500.0).powi(2))
                    + 0.6 / (1.0 + ((h as f32 * f0 - 1800.0) / 700.0).powi(2));
                v += (phase * h as f32).sin() * formant / h as f32;
            }
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = (seed as f32 / u32::MAX as f32 - 0.5) * 0.15;
            let syllable = (0.5 - 0.5 * (2.0 * std::f32::consts::PI * 3.5 * t).cos()).powf(0.7);
            (v * 0.45 + noise) * syllable
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::levels::dbfs;

    /// Simulated room: the mic hears a delayed, attenuated copy of the speaker.
    #[test]
    fn aec_removes_simulated_echo() {
        let far = speech_like_signal(RATE, 8.0);
        let delay = 48 * 40; // 40 ms acoustic path
        let mut mic = vec![0.0f32; far.len()];
        for i in delay..far.len() {
            mic[i] = far[i - delay] * 0.5;
        }
        let settings = Audio {
            agc: false,
            noise_suppression: "off".into(),
            ..Audio::default()
        };
        let clean = process_offline(&settings, &mic, &far);
        // Measure after 3 s of convergence.
        let from = RATE as usize * 3;
        let before = dbfs(rms(&mic[from..]));
        let after = dbfs(rms(&clean[from..clean.len()]));
        eprintln!("simulated echo: {before:.1} -> {after:.1} dBFS (ERLE {:.1} dB)", before - after);
        assert!(
            before - after > 20.0,
            "echo only reduced by {:.1} dB ({before:.1} -> {after:.1})",
            before - after
        );
    }

    #[test]
    fn ns_reduces_stationary_noise() {
        let mut seed = 42u32;
        let noise: Vec<f32> = (0..RATE as usize * 4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.05
            })
            .collect();
        let settings = Audio {
            aec: false,
            agc: false,
            noise_suppression: "high".into(),
            ..Audio::default()
        };
        let clean = process_offline(&settings, &noise, &[]);
        let from = RATE as usize * 2;
        let before = dbfs(rms(&noise[from..]));
        let after = dbfs(rms(&clean[from..]));
        eprintln!("stationary noise: {before:.1} -> {after:.1} dBFS ({:.1} dB less)", before - after);
        assert!(before - after > 6.0, "noise only reduced by {:.1} dB", before - after);
    }

    /// Room-like background noise (-43 dBFS, like the real audio test) must not get
    /// louder after processing with the default settings (NS high + AGC on).
    #[test]
    fn default_chain_does_not_amplify_room_noise() {
        let mut seed = 7u32;
        let mut lp = 0.0f32;
        let noise: Vec<f32> = (0..RATE as usize * 12)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                // Pinkish (low-passed) noise, closer to fans/AC than white noise.
                lp = lp * 0.9 + (seed as f32 / u32::MAX as f32 - 0.5) * 0.1;
                lp * 0.11
            })
            .collect();
        let from = RATE as usize * 3;
        for (agc, ns) in [(false, "high"), (true, "high"), (true, "off")] {
            let settings = Audio { aec: false, agc, noise_suppression: ns.into(), ..Audio::default() };
            let clean = process_offline(&settings, &noise, &[]);
            let before = dbfs(rms(&noise[from..]));
            let after = dbfs(rms(&clean[from..]));
            eprintln!("agc={agc} ns={ns}: {before:.1} -> {after:.1} dBFS");
        }
        let clean = process_offline(&Audio { aec: false, ..Audio::default() }, &noise, &[]);
        let before = dbfs(rms(&noise[from..]));
        let after = dbfs(rms(&clean[from..]));
        assert!(after < before - 10.0, "default chain: {before:.1} -> {after:.1} dBFS");
        let agc_on = Audio { aec: false, agc: true, ..Audio::default() };
        let clean = process_offline(&agc_on, &noise, &[]);
        let after_agc = dbfs(rms(&clean[from..]));
        eprintln!("conservative agc + ns high: {before:.1} -> {after_agc:.1} dBFS");
        assert!(after_agc < before - 6.0, "AGC lifted noise: {before:.1} -> {after_agc:.1} dBFS");
    }
}
