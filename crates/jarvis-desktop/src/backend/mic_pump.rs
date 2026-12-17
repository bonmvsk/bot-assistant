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
/// Held-back 10 ms frames replayed when a barge-in opens the echo gate (120 ms:
/// covers the 100 ms it takes to open, so the first syllable is not clipped).
const PRE_ROLL_FRAMES: usize = 12;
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
    /// Clean-mic levels of the last ~10 s of playback while the gate was shut, kept
    /// across answers. Its 95th percentile is how loud leftover echo *bursts* get
    /// (syllable onsets the canceller misses): the median alone cannot see them, and
    /// each burst that slipped through made the model interrupt and restart its answer.
    bursts: std::collections::VecDeque<f32>,
    /// Frames (10 ms) above threshold in a row.
    loud_run: u32,
    /// Frames the gate stays open after the last loud frame.
    hold: u32,
    /// Frames since the speaker last played something.
    since_playing: u32,
    /// Frames of the current stretch of playback (0 while quiet).
    playing_run: u32,
    /// Loud frames not yet judged (see `pass`), and loud frames since the gate opened.
    pending: Vec<f32>,
    open_loud: u32,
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
    /// Loud frames in a row needed to open (100 ms): ignores clicks, a ticking clock
    /// and echo peaks.
    const OPEN_FRAMES: u32 = 10;
    const HOLD_FRAMES: u32 = 60;
    /// Keep gating this long after playback stops (room reverb tail).
    const TAIL_FRAMES: u32 = 40;
    const HISTORY: usize = 200;
    /// Echo samples needed before a barge-in can open the gate.
    const MIN_HISTORY: usize = 15;
    const BURSTS: usize = 1000;
    /// A barge-in must be this much louder than the usual echo bursts.
    const BURST_MARGIN_DB: f32 = 6.0;
    /// Forget the burst level after this long without playback (1 min).
    const BURST_FORGET_FRAMES: u32 = 6000;
    /// The echo canceller needs a moment to lock on when an answer starts; what leaks
    /// then is as loud as a voice (-19 dBFS measured), so nothing opens the gate during
    /// the first 0.8 s of playback. Saying the wake word still stops the answer.
    const ONSET_GUARD_FRAMES: u32 = 80;
    /// An opening with fewer loud frames than this (0.4 s) was a noise burst, not speech.
    const SPEECH_FRAMES: u32 = 40;

    pub fn new() -> Self {
        Self {
            history: std::collections::VecDeque::with_capacity(Self::HISTORY),
            bursts: std::collections::VecDeque::with_capacity(Self::BURSTS),
            loud_run: 0,
            hold: 0,
            since_playing: u32::MAX / 2,
            playing_run: 0,
            pending: Vec::new(),
            open_loud: 0,
        }
    }

    /// True while the gate is held open by the user's voice (a barge-in), as opposed
    /// to being open because the assistant is quiet.
    pub fn opened_by_voice(&self) -> bool {
        self.hold > 0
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

    /// 97th percentile of the gated playback frames (dBFS), once there are enough:
    /// catches anything that recurs for 30 ms or more per second (echo bursts, clock ticks).
    fn burst_db(&self) -> f32 {
        if self.bursts.len() < 100 {
            return -90.0;
        }
        let mut v: Vec<f32> = self.bursts.iter().copied().collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() * 97 / 100]
    }

    fn push_burst(&mut self, db: f32) {
        if self.bursts.len() == Self::BURSTS {
            self.bursts.pop_front();
        }
        self.bursts.push_back(db.max(-90.0));
    }

    fn flush_pending(&mut self) {
        for db in std::mem::take(&mut self.pending) {
            self.push_burst(db);
        }
    }

    /// Level a frame must exceed to count as the user talking over the assistant.
    pub fn threshold(&self) -> f32 {
        Self::OPEN_DBFS
            .max(self.echo_db() + Self::MARGIN_DB)
            // Never demand more than a normal speaking voice at the mic.
            .max((self.burst_db() + Self::BURST_MARGIN_DB).min(-20.0))
    }

    /// Returns true if this frame may go to the model.
    pub fn pass(&mut self, clean_dbfs: f32, playing: bool) -> bool {
        self.since_playing = if playing { 0 } else { self.since_playing.saturating_add(1) };
        let assistant_audible = self.since_playing <= Self::TAIL_FRAMES;
        self.playing_run = if assistant_audible { self.playing_run.saturating_add(1) } else { 0 };
        let onset = assistant_audible && self.playing_run <= Self::ONSET_GUARD_FRAMES;
        if playing {
            if self.history.len() == Self::HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(clean_dbfs.max(-90.0));
        }
        if self.since_playing > Self::BURST_FORGET_FRAMES {
            self.bursts.clear();
        }
        if !assistant_audible {
            // Assistant quiet: forget the echo of the previous answer.
            self.history.clear();
            self.loud_run = 0;
            self.hold = 0;
            self.pending.clear();
            self.open_loud = 0;
            return true;
        }
        let learned = self.history.len() >= Self::MIN_HISTORY;
        let loud = learned && !onset && clean_dbfs > self.threshold();
        let was_open = self.hold > 0;
        if loud {
            self.loud_run += 1;
        } else {
            self.loud_run = 0;
        }
        // Burst statistics. Loud frames wait in `pending` until we know what they were:
        // a run too short to open the gate (a tick) or an opening with little sound in
        // it (an echo burst) is noise to learn from; a real barge-in is the user's
        // voice and must not raise the bar. The answer's onset is left out: the guard
        // handles it, and it would only push the barge-in level up for no reason.
        if playing && !onset {
            if was_open {
                if loud {
                    self.open_loud += 1;
                }
            } else if loud {
                self.pending.push(clean_dbfs);
            } else {
                self.flush_pending();
                self.push_burst(clean_dbfs);
            }
        }
        if self.loud_run >= Self::OPEN_FRAMES {
            self.hold = Self::HOLD_FRAMES;
        } else if self.hold > 0 {
            self.hold -= 1;
        }
        if was_open && self.hold == 0 {
            // The gate just shut again: was that speech or a burst?
            if self.open_loud < Self::SPEECH_FRAMES {
                self.flush_pending();
            } else {
                self.pending.clear();
            }
            self.open_loud = 0;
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
    // Last frames the gate held back. When a barge-in opens the gate they are sent
    // first, so the start of the user's first word is not cut off (a clipped onset made
    // Gemini mishear Thai as "Buenas", "Samsung", …).
    let mut held_back: std::collections::VecDeque<Vec<f32>> = std::collections::VecDeque::new();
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
            let mut out = Vec::new();
            if gated > 0 && gate.opened_by_voice() {
                for f in held_back.drain(..) {
                    out.extend(f);
                }
            }
            held_back.clear();
            out.extend(frame.clean);
            if gated > 0 {
                tracing::info!(
                    "echo gate: muted {gated} frames · loudest {gated_peak:.0} dBFS · echo≈{gated_echo:.0} dBFS · threshold up to {gated_thr:.0} dBFS"
                );
                gated = 0;
                gated_peak = -100.0;
                gated_thr = -100.0;
                gated_echo = -100.0;
            }
            out
        } else {
            if held_back.len() == PRE_ROLL_FRAMES {
                held_back.pop_front();
            }
            held_back.push_back(frame.clean.clone());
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
        for _ in 0..100 {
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
    fn repeated_echo_bursts_stop_opening_the_gate() {
        let mut g = EchoGate::new();
        // Leftover echo: quiet most of the time, a 100 ms burst at -28 dBFS every second
        // (what a mis-aligned canceller leaves of each syllable onset).
        let mut opened = Vec::new();
        for second in 0..12 {
            let mut hit = false;
            for f in 0..100 {
                let level = if (85..95).contains(&f) { -28.0 } else { -64.0 };
                hit |= g.pass(level, true);
            }
            opened.push((second, hit));
        }
        // The first bursts may get through; once learned, they no longer do.
        assert!(opened[0].1, "the first burst opens the gate before it has learned: {opened:?}");
        assert!(opened[8..].iter().all(|o| !o.1), "{opened:?}");
        // A real voice at the mic still barges in.
        let voice = (0..12).map(|_| g.pass(-16.0, true)).collect::<Vec<_>>();
        assert!(voice[11]);
        // And with a healthy canceller (no bursts) the threshold stays at the floor.
        let mut g = EchoGate::new();
        for _ in 0..300 {
            g.pass(-62.0, true);
        }
        assert_eq!(g.threshold(), EchoGate::OPEN_DBFS);
    }

    #[test]
    fn leak_at_the_start_of_an_answer_does_not_interrupt_it() {
        // Fresh start, nothing learned: the canceller leaks -19 dBFS for the first 0.5 s.
        let mut g = EchoGate::new();
        let mut opened = false;
        for f in 0..300 {
            opened |= g.pass(if f < 50 { -19.0 } else { -66.0 }, true);
        }
        assert!(!opened);
        // The leak did not raise the barge-in level for the rest of the answer.
        assert_eq!(g.threshold(), EchoGate::OPEN_DBFS);
        assert!((0..12).map(|_| g.pass(-24.0, true)).last().unwrap());
    }

    #[test]
    fn a_real_barge_in_does_not_raise_the_bar() {
        let mut g = EchoGate::new();
        for _ in 0..200 {
            g.pass(-64.0, true);
        }
        // The user talks over the assistant for 1.5 s at -24 dBFS, twice.
        for _ in 0..2 {
            let open = (0..150).map(|_| g.pass(-24.0, true)).last().unwrap();
            assert!(open);
            for _ in 0..120 {
                g.pass(-64.0, true);
            }
        }
        assert_eq!(g.threshold(), EchoGate::OPEN_DBFS);
    }

    #[test]
    fn ticking_clock_never_opens_the_gate() {
        let mut g = EchoGate::new();
        // A tick near the mic: 60 ms at -25 dBFS once a second, over quiet residual echo.
        let mut opened = false;
        for _ in 0..15 {
            for f in 0..100 {
                opened |= g.pass(if (40..46).contains(&f) { -25.0 } else { -62.0 }, true);
            }
        }
        assert!(!opened);
        // The user still gets through by speaking up for a moment.
        assert!((0..14).map(|_| g.pass(-15.0, true)).last().unwrap());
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

    #[test]
    fn voice_open_is_distinguished_from_assistant_quiet() {
        let mut g = EchoGate::new();
        for _ in 0..100 {
            g.pass(-60.0, true);
        }
        // Barge-in: loud speech while playing opens the gate "by voice".
        for _ in 0..10 {
            g.pass(-20.0, true);
        }
        assert!(g.opened_by_voice());
        // Assistant finished and the tail passed: open, but not because of a voice.
        let mut g = EchoGate::new();
        g.pass(-60.0, true);
        for _ in 0..50 {
            g.pass(-60.0, false);
        }
        assert!(g.pass(-60.0, false));
        assert!(!g.opened_by_voice());
    }
}
