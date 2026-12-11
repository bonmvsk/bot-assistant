//! Audio device lookup by name.

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait};

fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_else(|_| "?".into())
}

pub fn input_names() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|it| it.map(|d| device_name(&d)).collect())
        .unwrap_or_default()
}

pub fn output_names() -> Vec<String> {
    cpal::default_host()
        .output_devices()
        .map(|it| it.map(|d| device_name(&d)).collect())
        .unwrap_or_default()
}

/// Empty name, or a name that is no longer present, falls back to the default device.
pub fn find_input(name: &str) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if !name.is_empty() {
        if let Ok(mut it) = host.input_devices() {
            if let Some(d) = it.find(|d| device_name(d) == name) {
                return Ok(d);
            }
        }
        tracing::warn!("microphone '{name}' not found, using the default");
    }
    host.default_input_device().context("ไม่พบไมโครโฟน")
}

pub fn find_output(name: &str) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if !name.is_empty() {
        if let Ok(mut it) = host.output_devices() {
            if let Some(d) = it.find(|d| device_name(d) == name) {
                return Ok(d);
            }
        }
        tracing::warn!("speaker '{name}' not found, using the default");
    }
    host.default_output_device().context("ไม่พบลำโพง/อุปกรณ์เสียงขาออก")
}
