//! "audio-test": measure room noise and how much echo the front-end removes.
//!
//! 1. 1.5 s of silence  → noise floor (raw vs clean)
//! 2. 5 s of pseudo-speech through the speaker → echo level (raw vs clean)
//!    measured after 1.5 s so the echo canceller has converged.
//! Both recordings are saved as WAV so the user can listen to them.

use super::engine::{AudioEngine, FRAME, RATE, speech_like_signal};
use super::levels::{dbfs, rms};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct AudioTestReport {
    pub noise_raw_db: f32,
    pub noise_clean_db: f32,
    pub echo_raw_db: f32,
    pub echo_clean_db: f32,
    /// Echo removed, in dB (raw echo level minus processed level).
    pub erle_db: f32,
    pub dir: PathBuf,
    pub note: String,
}

const SILENCE_S: f32 = 1.5;
const PLAY_S: f32 = 5.0;
const CONVERGE_S: f32 = 1.5;
/// ERLE we aim for (plan: ≥ 25 dB).
pub const ERLE_TARGET_DB: f32 = 25.0;

pub fn run(engine: &AudioEngine, out_dir: &Path) -> Result<AudioTestReport> {
    if !engine.mic_ok() {
        bail!("ไม่มีไมค์ให้ทดสอบ");
    }
    let player = engine.player().context("ไม่มีลำโพงให้ทดสอบ")?;
    let rx = engine.subscribe();
    let frames_per_s = (RATE as usize / FRAME) as f32;
    let collect = |n: usize, raw: &mut Vec<f32>, clean: &mut Vec<f32>| -> Result<()> {
        for _ in 0..n {
            let f = rx
                .recv_timeout(Duration::from_secs(2))
                .context("ไมค์ไม่ส่งเสียงเข้ามา (ตรวจสิทธิ์ไมค์ของ Windows)")?;
            raw.extend(f.raw);
            clean.extend(f.clean);
        }
        Ok(())
    };

    // Drop anything buffered before the test started.
    while rx.try_recv().is_ok() {}
    let (mut raw, mut clean) = (Vec::new(), Vec::new());
    collect((SILENCE_S * frames_per_s) as usize, &mut raw, &mut clean)?;
    let silence_len = raw.len();

    player.clear();
    player.push_f32(&speech_like_signal(RATE, PLAY_S), RATE);
    collect(((PLAY_S + 0.3) * frames_per_s) as usize, &mut raw, &mut clean)?;
    player.clear();

    let noise_raw_db = dbfs(rms(&raw[..silence_len]));
    let noise_clean_db = dbfs(rms(&clean[..silence_len]));
    let from = silence_len + (CONVERGE_S * RATE as f32) as usize;
    let to = silence_len + (PLAY_S * RATE as f32) as usize;
    let to = to.min(raw.len());
    let echo_raw_db = dbfs(rms(&raw[from..to]));
    let echo_clean_db = dbfs(rms(&clean[from..to]));
    let erle_db = echo_raw_db - echo_clean_db;

    let note = if echo_raw_db - noise_raw_db < 6.0 {
        "ไมค์แทบไม่ได้ยินเสียงจากลำโพง (ใช้หูฟังอยู่ หรือเปิดเสียงเบา) จึงวัดการตัดเสียงสะท้อนไม่ได้ \
ลองเปิดลำโพงให้ดังขึ้นแล้วทดสอบใหม่"
            .to_string()
    } else if erle_db >= ERLE_TARGET_DB {
        format!("ผ่าน: ตัดเสียงสะท้อนได้ {erle_db:.0} dB (เป้าหมาย ≥ {ERLE_TARGET_DB:.0} dB)")
    } else {
        format!(
            "ยังไม่ถึงเป้า: ตัดได้ {erle_db:.0} dB (เป้าหมาย ≥ {ERLE_TARGET_DB:.0} dB) \
ลองลดเสียงลำโพง ขยับไมค์ให้ห่างลำโพง หรือเปิด half-duplex"
        )
    };

    std::fs::create_dir_all(out_dir)?;
    write_wav(&out_dir.join("raw.wav"), &raw)?;
    write_wav(&out_dir.join("clean.wav"), &clean)?;

    Ok(AudioTestReport {
        noise_raw_db,
        noise_clean_db,
        echo_raw_db,
        echo_clean_db,
        erle_db,
        dir: out_dir.to_path_buf(),
        note,
    })
}

pub fn write_wav(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}

/// Read a mono 16-bit WAV written by `write_wav` (for "listen" buttons).
pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut r = hound::WavReader::open(path)
        .with_context(|| format!("เปิด {} ไม่ได้ (ยังไม่ได้ทดสอบ?)", path.display()))?;
    let rate = r.spec().sample_rate;
    let samples = r
        .samples::<i16>()
        .map(|s| s.map(|v| v as f32 / 32768.0))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((samples, rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_round_trip() {
        let dir = std::env::temp_dir().join(format!("jarvis-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.wav");
        let x: Vec<f32> = (0..480).map(|i| (i as f32 / 480.0) - 0.5).collect();
        write_wav(&p, &x).unwrap();
        let (y, rate) = read_wav(&p).unwrap();
        assert_eq!(rate, RATE);
        assert_eq!(y.len(), x.len());
        assert!(x.iter().zip(&y).all(|(a, b)| (a - b).abs() < 1e-3));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
