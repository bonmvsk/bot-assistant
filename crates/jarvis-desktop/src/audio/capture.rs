//! Microphone input on its own thread (cpal streams are not `Send`).
//! Pushes mono f32 samples at the device rate into a shared queue.

use super::devices::find_input;
use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub type MicQueue = Arc<Mutex<VecDeque<f32>>>;
/// Drop audio older than ~2 s if the processing thread stalls.
const MAX_QUEUE: usize = 96_000;

pub struct Mic {
    pub queue: MicQueue,
    pub rate: u32,
    stop: Arc<AtomicBool>,
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Mic {
    pub fn open(device_name: &str) -> Result<Self> {
        let queue: MicQueue = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<Result<u32>>();
        let (name, q, st) = (device_name.to_string(), queue.clone(), stop.clone());
        std::thread::Builder::new()
            .name("audio-in".into())
            .spawn(move || match build_stream(&name, q) {
                Ok((stream, rate)) => {
                    if let Err(e) = stream.play() {
                        let _ = tx.send(Err(anyhow!("เปิดไมค์ไม่ได้: {e}")));
                        return;
                    }
                    let _ = tx.send(Ok(rate));
                    while !st.load(Ordering::Relaxed) {
                        std::thread::park_timeout(std::time::Duration::from_millis(200));
                    }
                    drop(stream);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            })?;
        let rate = rx.recv().context("mic thread ended")??;
        Ok(Self { queue, rate, stop })
    }
}

fn build_stream(device_name: &str, queue: MicQueue) -> Result<(cpal::Stream, u32)> {
    let device = find_input(device_name)?;
    let supported = device
        .default_input_config()
        .context(if cfg!(windows) {
            "อ่านค่าไมค์ไม่ได้ (ตรวจ Settings → Privacy → Microphone ของ Windows)"
        } else {
            "อ่านค่าไมค์ไม่ได้ (ตรวจว่าต่อไมโครโฟนอยู่ และอนุญาตใน System Settings → Privacy & Security → Microphone)"
        })?;
    let format = supported.sample_format();
    let config = supported.config();
    let ch = (config.channels as usize).max(1);
    let rate = config.sample_rate;
    tracing::info!("microphone: {} Hz, {} ch, {:?}", rate, ch, format);

    fn push(queue: &MicQueue, data: impl Iterator<Item = f32>, ch: usize) {
        let mut q = queue.lock().unwrap();
        let mut acc = 0.0f32;
        for (i, v) in data.enumerate() {
            acc += v;
            if (i + 1) % ch == 0 {
                q.push_back(acc / ch as f32);
                acc = 0.0;
            }
        }
        let excess = q.len().saturating_sub(MAX_QUEUE);
        if excess > 0 {
            q.drain(..excess);
        }
    }

    // WASAPI reports overruns when the CPU is busy (e.g. a big app starting); not fatal,
    // but log them sparingly.
    let overruns = std::sync::atomic::AtomicU32::new(0);
    let err_fn = move |e| {
        let n = overruns.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n == 1 || n % 50 == 0 {
            tracing::warn!("microphone stream ({n}x): {e}");
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
            config,
            move |data, _| push(&queue, data.iter().copied(), ch),
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
            config,
            move |data, _| push(&queue, data.iter().map(|v| *v as f32 / 32768.0), ch),
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I32 => device.build_input_stream::<i32, _, _>(
            config,
            move |data, _| push(&queue, data.iter().map(|v| *v as f32 / 2147483648.0), ch),
            err_fn,
            None,
        )?,
        other => return Err(anyhow!("ไมค์ใช้ sample format {other:?} ที่ยังไม่รองรับ")),
    };
    Ok((stream, rate))
}
