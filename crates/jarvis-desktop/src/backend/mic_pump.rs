//! Streams processed microphone audio (48 kHz → 16 kHz PCM) into the live session
//! while "listening" is on.

use super::session::SessionInput;
use crate::audio::engine::Frame;
use crate::audio::levels::{Levels, rms};
use crate::audio::resample::{Decimator3, to_i16};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;

/// 40 ms of 16 kHz audio per message.
const CHUNK: usize = 640;
/// Clean-mic level that counts as "someone is talking" (-50 dBFS).
const VOICE_RMS: f32 = 0.003_16;

/// Blocks residual echo of the assistant's own voice (and room noise) while it
/// speaks, so Gemini does not hear itself and "interrupt" with junk words.
/// Real barge-in speech close to the mic is much louder than leftover echo, so the
/// gate opens only for sustained loud input and stays open briefly afterwards.
pub struct EchoGate {
    /// Clean-mic levels (dBFS) of the last ~2 s while the assistant was playing.
    /// The median of these is the leftover-echo level; a barge-in is a short loud
    /// burst on top of it, so it barely moves the median.
    history: std::collections::VecDeque<f32>,
    /// Frames (10 ms) above threshold in a row.
    loud_run: u32,
    /// Frames the gate stays open after the last loud frame.
    hold: u32,
    /// Frames since the speaker last played something.
    since_playing: u32,
}

impl Default for EchoGate {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoGate {
    /// Minimum clean-mic level a barge-in must exceed while the assistant talks.
    pub const OPEN_DBFS: f32 = -46.0;
    /// Barge-in must also be this much louder than the measured echo.
    const MARGIN_DB: f32 = 10.0;
    /// Loud frames in a row needed to open (60 ms): ignores clicks and echo peaks.
    const OPEN_FRAMES: u32 = 6;
    const HOLD_FRAMES: u32 = 60;
    /// Keep gating this long after playback stops (room reverb tail).
    const TAIL_FRAMES: u32 = 40;
    const HISTORY: usize = 200;
    /// Echo samples needed before a barge-in can open the gate.
    const MIN_HISTORY: usize = 15;

    pub fn new() -> Self {
        Self {
            history: std::collections::VecDeque::with_capacity(Self::HISTORY),
            loud_run: 0,
            hold: 0,
            since_playing: u32::MAX / 2,
        }
    }

    /// Current estimate of the leftover echo level (dBFS).
    pub fn echo_level(&self) -> f32 {
        self.echo_db()
    }

    fn echo_db(&self) -> f32 {
        if self.history.is_empty() {
            return -90.0;
        }
        let mut v: Vec<f32> = self.history.iter().copied().collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() / 2]
    }

    /// Level a frame must exceed to count as the user talking over the assistant.
    pub fn threshold(&self) -> f32 {
        Self::OPEN_DBFS.max(self.echo_db() + Self::MARGIN_DB)
    }

    /// Returns true if this frame may go to the model.
    pub fn pass(&mut self, clean_dbfs: f32, playing: bool) -> bool {
        self.since_playing = if playing { 0 } else { self.since_playing.saturating_add(1) };
        let assistant_audible = self.since_playing <= Self::TAIL_FRAMES;
        if playing {
            if self.history.len() == Self::HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(clean_dbfs.max(-90.0));
        }
        if !assistant_audible {
            // Assistant quiet: forget the echo of the previous answer.
            self.history.clear();
            self.loud_run = 0;
            self.hold = 0;
            return true;
        }
        let learned = self.history.len() >= Self::MIN_HISTORY;
        if learned && clean_dbfs > self.threshold() {
            self.loud_run += 1;
        } else {
            self.loud_run = 0;
        }
        if self.loud_run >= Self::OPEN_FRAMES {
            self.hold = Self::HOLD_FRAMES;
        } else if self.hold > 0 {
            self.hold -= 1;
        }
        self.hold > 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Stopped,
    Timeout,
    SessionClosed,
    MicGone,
}

pub struct MicPump {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

impl MicPump {
    pub fn start(
        frames: Receiver<Frame>,
        session: Sender<SessionInput>,
        levels: Arc<Levels>,
        timeout: Option<Duration>,
        on_end: impl FnOnce(EndReason) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let (st, fin) = (stop.clone(), finished.clone());
        std::thread::Builder::new()
            .name("mic-pump".into())
            .spawn(move || {
                let reason = pump(frames, &session, &levels, timeout, &st);
                if reason == EndReason::Stopped || reason == EndReason::Timeout {
                    // Tell the server the user's turn is over so it can answer.
                    let _ = session.blocking_send(SessionInput::AudioEnd);
                }
                fin.store(true, Ordering::Relaxed);
                on_end(reason);
            })
            .expect("spawn mic-pump");
        Self { stop, finished }
    }

    pub fn is_running(&self) -> bool {
        !self.finished.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for MicPump {
    fn drop(&mut self) {
        self.stop();
    }
}

fn pump(
    frames: Receiver<Frame>,
    session: &Sender<SessionInput>,
    levels: &Levels,
    timeout: Option<Duration>,
    stop: &AtomicBool,
) -> EndReason {
    let mut dec = Decimator3::new();
    let mut buf: Vec<f32> = Vec::with_capacity(CHUNK * 2);
    let mut last_voice = Instant::now();
    let mut dropped = 0usize;
    let mut gate = EchoGate::new();
    let mut gated = 0u32;
    let mut gated_peak = -100.0f32;
    // Highest threshold / echo estimate seen while gating (they reset once playback ends).
    let mut gated_thr = -100.0f32;
    let mut gated_echo = -100.0f32;
    loop {
        if stop.load(Ordering::Relaxed) {
            return EndReason::Stopped;
        }
        let frame = match frames.recv_timeout(Duration::from_millis(300)) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return EndReason::MicGone,
        };
        // While the assistant talks we keep the session alive even if the user is quiet.
        if rms(&frame.clean) > VOICE_RMS || levels.playing() || levels.busy() {
            last_voice = Instant::now();
        }
        if let Some(t) = timeout {
            if last_voice.elapsed() > t {
                return EndReason::Timeout;
            }
        }
        let level = crate::audio::levels::dbfs(rms(&frame.clean));
        let samples: Vec<f32> = if gate.pass(level, levels.playing()) {
            if gated > 0 {
                tracing::info!(
                    "echo gate: muted {gated} frames · loudest {gated_peak:.0} dBFS · echo≈{gated_echo:.0} dBFS · threshold up to {gated_thr:.0} dBFS"
                );
                gated = 0;
                gated_peak = -100.0;
                gated_thr = -100.0;
                gated_echo = -100.0;
            }
            frame.clean
        } else {
            gated += 1;
            gated_peak = gated_peak.max(level);
            gated_thr = gated_thr.max(gate.threshold());
            gated_echo = gated_echo.max(gate.echo_level());
            // Keep timing: send silence instead of dropping audio.
            vec![0.0; frame.clean.len()]
        };
        dec.process_into(&samples, &mut buf);
        while buf.len() >= CHUNK {
            let chunk = to_i16(&buf[..CHUNK]);
            buf.drain(..CHUNK);
            match session.try_send(SessionInput::Audio(chunk)) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    dropped += 1;
                    if dropped % 25 == 1 {
                        tracing::warn!("session busy, dropped {dropped} mic chunks");
                    }
                }
                Err(TrySendError::Closed(_)) => return EndReason::SessionClosed,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_blocks_echo_but_lets_barge_in_through() {
        let mut g = EchoGate::new();
        // Assistant silent: everything passes, even quiet speech.
        assert!(g.pass(-55.0, false));
        // Assistant talking, residual echo around -45 dBFS: blocked.
        for _ in 0..50 {
            assert!(!g.pass(-45.0, true));
        }
        // A single loud click does not open it.
        assert!(!g.pass(-20.0, true));
        assert!(!g.pass(-45.0, true));
        // Sustained loud speech (barge-in) opens after 60 ms…
        let opened = (0..10).map(|_| g.pass(-25.0, true)).collect::<Vec<_>>();
        assert!(!opened[0] && opened[9]);
        // …and stays open briefly between words.
        assert!(g.pass(-50.0, true));
        // After playback stops, the reverb tail is still gated, then all passes.
        let mut g = EchoGate::new();
        assert!(!g.pass(-45.0, true));
        assert!(!g.pass(-45.0, false));
        for _ in 0..45 {
            g.pass(-45.0, false);
        }
        assert!(g.pass(-45.0, false));
    }

    #[test]
    fn gate_adapts_when_echo_is_loud() {
        // AEC off: echo arrives at about -30 dBFS, louder than the fixed -38 threshold.
        let mut g = EchoGate::new();
        let mut leaked = 0;
        for i in 0..300 {
            // speech-like echo fluctuating between -34 and -26 dBFS
            let level = -30.0 + 4.0 * ((i as f32) * 0.7).sin();
            if g.pass(level, true) {
                leaked += 1;
            }
        }
        assert!(leaked < 15, "echo leaked through {leaked} of 300 frames");
        assert!(g.threshold() > -25.0, "threshold {}", g.threshold());
        // Someone talking clearly louder than the echo still gets through.
        let through = (0..20).filter(|_| g.pass(-12.0, true)).count();
        assert!(through > 10);
    }
}
