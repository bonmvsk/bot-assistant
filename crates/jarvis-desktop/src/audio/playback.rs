//! Speaker output. The cpal stream is not `Send`, so it lives on its own thread;
//! callers push 16-bit mono PCM through a shared queue.
//!
//! Every sample actually sent to the speaker is also copied to a "far-end" tap,
//! which the echo canceller uses as its reference signal.

use super::devices::find_output;
use super::levels::{Levels, rms};
use super::resample::LinearResampler;
use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Far-end samples (mono, at the speaker's rate) waiting for the echo canceller.
pub type FarEndTap = Arc<Mutex<VecDeque<f32>>>;
/// Keep at most ~1 s of reference audio if nobody consumes it.
const MAX_TAP: usize = 48_000;

#[derive(Clone)]
pub struct Player {
    shared: Arc<Shared>,
    /// Stops the speaker thread when the last `Player` clone is dropped.
    _guard: Arc<StopGuard>,
}

struct StopGuard(Arc<AtomicBool>);

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Shared {
    queue: Mutex<VecDeque<f32>>,
    device_rate: u32,
    gain: AtomicU32,
    /// One resampler per source rate in use (24 kHz from Gemini, 48 kHz for WAVs …).
    resamplers: Mutex<Vec<(u32, LinearResampler)>>,
    levels: Arc<Levels>,
    tap: FarEndTap,
}

impl Player {
    /// Open an output device by name (empty = default).
    pub fn open(device_name: &str, levels: Arc<Levels>) -> Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<Arc<Shared>>>();
        let name = device_name.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        std::thread::Builder::new()
            .name("audio-out".into())
            .spawn(move || match build_stream(&name, levels) {
                Ok((stream, shared)) => {
                    if let Err(e) = stream.play() {
                        let _ = tx.send(Err(anyhow!("cannot start speaker stream: {e}")));
                        return;
                    }
                    let _ = tx.send(Ok(shared));
                    // Keep the stream alive while any Player handle exists.
                    while !stop_thread.load(Ordering::Relaxed) {
                        std::thread::park_timeout(std::time::Duration::from_millis(300));
                    }
                    drop(stream);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            })?;
        let shared = rx.recv().context("audio thread ended")??;
        Ok(Self {
            shared,
            _guard: Arc::new(StopGuard(stop)),
        })
    }

    pub fn device_rate(&self) -> u32 {
        self.shared.device_rate
    }

    pub fn far_end_tap(&self) -> FarEndTap {
        self.shared.tap.clone()
    }

    /// Queue mono 16-bit samples recorded at `rate`.
    pub fn push_pcm16(&self, samples: &[i16], rate: u32) {
        let f: Vec<f32> = samples.iter().map(|v| *v as f32 / 32768.0).collect();
        self.push_f32(&f, rate);
    }

    /// Queue mono f32 samples recorded at `rate`.
    pub fn push_f32(&self, samples: &[f32], rate: u32) {
        let s = &self.shared;
        let mut out = Vec::with_capacity(samples.len() * 2 + 2);
        {
            let mut rs = s.resamplers.lock().unwrap();
            let idx = match rs.iter().position(|(r, _)| *r == rate) {
                Some(i) => i,
                None => {
                    rs.push((rate, LinearResampler::new(rate, s.device_rate)));
                    rs.len() - 1
                }
            };
            rs[idx].1.process_into(samples, &mut out);
        }
        s.queue.lock().unwrap().extend(out);
    }

    /// Drop everything not yet played (barge-in / stop button).
    pub fn clear(&self) {
        self.shared.queue.lock().unwrap().clear();
    }

    pub fn set_gain(&self, gain: f32) {
        self.shared
            .gain
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    /// Quick rising "I'm listening" chime (~0.25 s).
    pub fn play_wake_chime(&self) {
        let rate = 24_000u32;
        let mut samples = Vec::new();
        for (freq, ms) in [(880.0f32, 90u32), (1320.0, 140)] {
            let n = rate * ms / 1000;
            for i in 0..n {
                let t = i as f32 / rate as f32;
                let env = ((i as f32 / n as f32) * std::f32::consts::PI).sin();
                samples.push((2.0 * std::f32::consts::PI * freq * t).sin() * env * 0.18);
            }
        }
        self.push_f32(&samples, rate);
    }

    /// A short two-tone chime, used by "ทดสอบลำโพง".
    pub fn play_test_tone(&self) {
        let rate = 24_000u32;
        let mut samples = Vec::new();
        for (freq, ms) in [(660.0f32, 180u32), (880.0, 260)] {
            let n = rate * ms / 1000;
            for i in 0..n {
                let t = i as f32 / rate as f32;
                let env = ((i as f32 / n as f32) * std::f32::consts::PI).sin();
                samples.push((2.0 * std::f32::consts::PI * freq * t).sin() * env * 0.28);
            }
        }
        self.push_f32(&samples, rate);
    }
}

fn build_stream(device_name: &str, levels: Arc<Levels>) -> Result<(cpal::Stream, Arc<Shared>)> {
    let device = find_output(device_name)?;
    let supported = device.default_output_config()?;
    let sample_format = supported.sample_format();
    let config = supported.config();
    let channels = config.channels as usize;
    let shared = Arc::new(Shared {
        queue: Mutex::new(VecDeque::new()),
        device_rate: config.sample_rate,
        gain: AtomicU32::new(1.0f32.to_bits()),
        resamplers: Mutex::new(Vec::new()),
        levels,
        tap: Arc::new(Mutex::new(VecDeque::new())),
    });
    tracing::info!(
        "speaker: {} Hz, {} ch, {:?}",
        config.sample_rate,
        channels,
        sample_format
    );

    let err_fn = |e| tracing::error!("speaker stream error: {e}");
    let s = shared.clone();
    let stream = match sample_format {
        cpal::SampleFormat::F32 => device.build_output_stream::<f32, _, _>(
            config,
            move |data, _| fill(&s, data, channels, |v| v),
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_output_stream::<i16, _, _>(
            config,
            move |data, _| fill(&s, data, channels, |v| (v * 32767.0) as i16),
            err_fn,
            None,
        )?,
        other => return Err(anyhow!("unsupported speaker sample format {other:?}")),
    };
    Ok((stream, shared))
}

fn fill<T: Copy>(s: &Shared, data: &mut [T], channels: usize, conv: impl Fn(f32) -> T) {
    let gain = f32::from_bits(s.gain.load(Ordering::Relaxed));
    let ch = channels.max(1);
    let frames = data.len() / ch;
    let mut played = Vec::with_capacity(frames);
    let playing;
    {
        let mut q = s.queue.lock().unwrap();
        playing = !q.is_empty();
        for frame in data.chunks_mut(ch) {
            let v = (q.pop_front().unwrap_or(0.0) * gain).clamp(-1.0, 1.0);
            played.push(v);
            for out in frame.iter_mut() {
                *out = conv(v);
            }
        }
    }
    s.levels.set_out(rms(&played), playing);
    let mut tap = s.tap.lock().unwrap();
    tap.extend(played);
    let excess = tap.len().saturating_sub(MAX_TAP);
    if excess > 0 {
        tap.drain(..excess);
    }
}
