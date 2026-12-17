//! Wake word ("Hey Jarvis") detection, running locally on the processed mic audio.
//! Nothing is sent anywhere until the wake word is heard.

use crate::audio::engine::Frame;
use crate::audio::resample::Decimator3;
use anyhow::{Result, anyhow};
use oww_rs::config::SpeechUnlockType;
use oww_rs::oww::{OWW_MODEL_CHUNK_SIZE, OwwModel};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Wake words available from the bundled openWakeWord models: (config value, label).
pub const KEYWORDS: &[(&str, &str)] = &[
    ("hey_jarvis", "Hey Jarvis"),
    ("alexa", "Alexa"),
    ("hey_mycroft", "Hey Mycroft"),
];

/// Prefix of `wake.keyword` for a user-trained model: `file:<stem>` loads
/// `<wakeword_dir>/<stem>.onnx`.
pub const FILE_PREFIX: &str = "file:";

/// Folder for user-trained openWakeWord models (`*.onnx`).
pub fn wakeword_dir() -> std::path::PathBuf {
    crate::config_store::data_dir().join("wakewords")
}

/// User-trained models found in [`wakeword_dir`]: (config value, label).
pub fn custom_keywords() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::fs::read_dir(wakeword_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let is_onnx = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("onnx"));
            let stem = p.file_stem()?.to_str()?.to_string();
            is_onnx.then(|| (format!("{FILE_PREFIX}{stem}"), label_from_stem(&stem)))
        })
        .collect();
    out.sort();
    out
}

/// "my_home_v0.1" -> "my home".
fn label_from_stem(stem: &str) -> String {
    let base = match stem.rfind("_v") {
        Some(i) if stem[i + 2..].starts_with(|c: char| c.is_ascii_digit()) => &stem[..i],
        _ => stem,
    };
    base.replace(['_', '-'], " ").trim().to_string()
}

/// What to say for a `wake.keyword` value.
pub fn keyword_label(keyword: &str) -> String {
    if let Some(stem) = keyword.strip_prefix(FILE_PREFIX) {
        return label_from_stem(stem);
    }
    KEYWORDS
        .iter()
        .find(|(k, _)| *k == keyword)
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| "Hey Jarvis".into())
}

/// Common interface so other engines (Porcupine, ESP-SR on ESP32 …) can be added later.
pub trait WakeWordEngine: Send {
    /// Samples per call at 16 kHz.
    fn chunk_len(&self) -> usize;
    /// Feed one chunk of 16 kHz mono audio in [-1, 1]; returns (detected, score 0..1).
    fn process(&mut self, chunk: &[f32]) -> (bool, f32);
}

pub struct OpenWakeWord {
    model: OwwModel,
    threshold: f32,
    /// Chunks (80 ms) in a row above threshold; 1 is enough but kept for tuning.
    above: u32,
}

impl OpenWakeWord {
    pub fn new(keyword: &str, threshold: f32) -> Result<Self> {
        let threshold = threshold.clamp(0.05, 0.95);
        if let Some(stem) = keyword.strip_prefix(FILE_PREFIX) {
            return Self::from_file(&wakeword_dir().join(format!("{stem}.onnx")), threshold);
        }
        let kind = match keyword {
            "alexa" => SpeechUnlockType::OpenWakeWordAlexa,
            "hey_mycroft" => SpeechUnlockType::OpenWakeWordHeyMycroft,
            _ => SpeechUnlockType::OpenWakeWordHeyJarvis,
        };
        let model = OwwModel::new(kind, threshold).map_err(|e| anyhow!("โหลดโมเดลคำปลุกไม่ได้: {e}"))?;
        Ok(Self { model, threshold, above: 0 })
    }

    /// A user-trained openWakeWord model (`.onnx`, input [1, 16, 96]).
    pub fn from_file(path: &std::path::Path, threshold: f32) -> Result<Self> {
        let threshold = threshold.clamp(0.05, 0.95);
        if !path.is_file() {
            anyhow::bail!("ไม่พบไฟล์โมเดลคำปลุก {}", path.display());
        }
        let label = path.file_stem().and_then(|s| s.to_str()).map(label_from_stem).unwrap_or_default();
        // oww-rs unwraps while parsing: a broken or incompatible file would panic.
        let p = path.to_path_buf();
        let mut model = std::panic::catch_unwind(move || OwwModel::from_file(&p, label, threshold))
            .map_err(|_| {
                anyhow!(
                    "ไฟล์ {} ไม่ใช่โมเดล openWakeWord ที่ใช้ได้ (ต้องเป็น .onnx จาก notebook ของ openWakeWord)",
                    path.display()
                )
            })?
            .map_err(|e| anyhow!("อ่านไฟล์ {} ไม่ได้: {e}", path.display()))?;
        // Running it can still panic on a wrong input shape: try one silent chunk now.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            model.detection(vec![0.0; OWW_MODEL_CHUNK_SIZE]);
        }))
        .map_err(|_| anyhow!("โมเดล {} รูปแบบ input ไม่ตรงกับ openWakeWord", path.display()))?;
        Ok(Self { model, threshold, above: 0 })
    }
}

impl WakeWordEngine for OpenWakeWord {
    fn chunk_len(&self) -> usize {
        OWW_MODEL_CHUNK_SIZE
    }
    fn process(&mut self, chunk: &[f32]) -> (bool, f32) {
        // Our own threshold on the raw score: the crate's `detected` flag has a
        // refractory window that starts at model creation and is hard to tune.
        let p = self.model.detection(chunk.to_vec()).probability;
        if p >= self.threshold {
            self.above += 1;
        } else {
            self.above = 0;
        }
        (self.above == 1, p)
    }
}

/// Runs a wake-word engine on processed mic frames in its own thread.
pub struct WakeListener {
    stop: Arc<AtomicBool>,
}

impl Drop for WakeListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl WakeListener {
    pub fn start(
        mut engine: Box<dyn WakeWordEngine>,
        frames: Receiver<Frame>,
        levels: Arc<crate::audio::levels::Levels>,
        on_wake: impl Fn(f32) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        std::thread::Builder::new()
            .name("wake-word".into())
            .spawn(move || {
                let mut dec = Decimator3::new();
                let mut buf: Vec<f32> = Vec::with_capacity(engine.chunk_len() * 2);
                // Ignore re-triggers right after a detection.
                let mut last_fire: Option<Instant> = None;
                let mut peak = 0.0f32;
                while !st.load(Ordering::Relaxed) {
                    let frame = match frames.recv_timeout(Duration::from_millis(300)) {
                        Ok(f) => f,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    dec.process_into(&frame.clean, &mut buf);
                    let n = engine.chunk_len();
                    while buf.len() >= n {
                        let chunk: Vec<f32> = buf.drain(..n).collect();
                        let (hit, p) = engine.process(&chunk);
                        // Meter shows a slowly decaying peak so short spikes are visible.
                        peak = (peak * 0.85).max(p);
                        levels.set_wake_score(peak);
                        let cooled = last_fire.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
                        if hit && cooled {
                            last_fire = Some(Instant::now());
                            tracing::info!("wake word detected (p={p:.2})");
                            on_wake(p);
                        }
                    }
                }
            })
            .expect("spawn wake-word thread");
        Self { stop }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed a 48 kHz stereo WAV through the same path as the live mic
    /// (downmix → Decimator3 → 1280-sample chunks) and count detections.
    fn detections(path: &str) -> usize {
        count(path, OpenWakeWord::new("hey_jarvis", 0.5).unwrap())
    }

    fn count(path: &str, mut engine: OpenWakeWord) -> usize {
        let mut r = hound::WavReader::open(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let spec = r.spec();
        assert_eq!(spec.sample_rate, 48_000);
        let ch = spec.channels as usize;
        let samples: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => r.samples::<f32>().map(|s| s.unwrap()).collect(),
            hound::SampleFormat::Int => r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect(),
        };
        let mono: Vec<f32> = samples.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect();
        let mut dec = Decimator3::new();
        let mut pcm16 = Vec::new();
        dec.process_into(&mono, &mut pcm16);
        // Add a second of silence so the detector's falling edge can fire.
        pcm16.extend(std::iter::repeat_n(0.0, 16_000));
        let mut hits = 0;
        let mut best = 0.0f32;
        for chunk in pcm16.chunks_exact(engine.chunk_len()) {
            let (hit, p) = engine.process(chunk);
            best = best.max(p);
            if hit {
                hits += 1;
            }
        }
        eprintln!("{path}: {hits} detections, best p={best:.2}");
        hits
    }

    #[test]
    fn detects_hey_jarvis_through_our_pipeline() {
        assert!(detections("tests_data/hey_jarvis_48k_stereo.wav") >= 1);
    }

    #[test]
    fn ignores_other_speech() {
        assert_eq!(detections("tests_data/negative_48k_stereo.wav"), 0);
    }

    #[test]
    fn labels() {
        assert_eq!(label_from_stem("my_home"), "my home");
        assert_eq!(label_from_stem("hey_my_home_v0.1"), "hey my home");
        assert_eq!(label_from_stem("ok-vince"), "ok vince");
        assert_eq!(keyword_label("file:hey_my_home"), "hey my home");
        assert_eq!(keyword_label("alexa"), "Alexa");
    }

    #[test]
    fn rejects_bad_model_file() {
        let dir = std::env::temp_dir().join("jarvis-wake-test");
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("broken.onnx");
        std::fs::write(&bad, b"not a model").unwrap();
        assert!(OpenWakeWord::from_file(&bad, 0.5).is_err());
        assert!(OpenWakeWord::from_file(&dir.join("missing.onnx"), 0.5).is_err());
    }

    /// Loads a model from a file the same way as a user-trained one:
    /// `OWW_MODEL=<path to hey_jarvis_v0.1.onnx> cargo test -p jarvis-desktop custom_model -- --ignored`
    #[test]
    #[ignore]
    fn custom_model_from_file() {
        let path = std::env::var("OWW_MODEL").expect("set OWW_MODEL");
        let engine = OpenWakeWord::from_file(std::path::Path::new(&path), 0.5).unwrap();
        assert!(count("tests_data/hey_jarvis_48k_stereo.wav", engine) >= 1);
        let engine = OpenWakeWord::from_file(std::path::Path::new(&path), 0.5).unwrap();
        assert_eq!(count("tests_data/negative_48k_stereo.wav", engine), 0);
    }
}