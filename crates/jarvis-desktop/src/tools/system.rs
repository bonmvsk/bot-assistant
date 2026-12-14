//! Computer tools: volume, media keys, allow-listed app launcher, system info.
//! Everything here runs on a blocking thread (COM / Win32 calls).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Master volume of the default speaker, 0..=100.
#[cfg(windows)]
mod volume {
    use anyhow::Result;
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};

    fn endpoint() -> Result<IAudioEndpointVolume> {
        unsafe {
            // S_FALSE (already initialised on this thread) is fine.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            Ok(device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?)
        }
    }

    pub fn get() -> Result<(u32, bool)> {
        let ep = endpoint()?;
        unsafe {
            let level = ep.GetMasterVolumeLevelScalar()?;
            let muted = ep.GetMute()?.as_bool();
            Ok(((level * 100.0).round() as u32, muted))
        }
    }

    pub fn set(level: Option<u32>, mute: Option<bool>) -> Result<()> {
        let ep = endpoint()?;
        unsafe {
            if let Some(l) = level {
                ep.SetMasterVolumeLevelScalar(l.min(100) as f32 / 100.0, std::ptr::null())?;
            }
            if let Some(m) = mute {
                ep.SetMute(m, std::ptr::null())?;
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn press_media_key(action: &str) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let vk = match action {
        "play_pause" => VK_MEDIA_PLAY_PAUSE,
        "next" => VK_MEDIA_NEXT_TRACK,
        "previous" => VK_MEDIA_PREV_TRACK,
        "stop" => VK_MEDIA_STOP,
        other => bail!("ไม่รู้จักคำสั่งเพลง {other}"),
    };
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        bail!("ส่งปุ่มสื่อไม่สำเร็จ");
    }
    Ok(())
}

/// Launch a target from the allow-list via the Windows shell (exe in PATH / App Paths, URL, ms-settings: …).
#[cfg(windows)]
fn shell_open(target: &str) -> Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR};
    let file = HSTRING::from(target);
    let op = HSTRING::from("open");
    let h = unsafe { ShellExecuteW(None, &op, &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    // ShellExecute returns a value > 32 on success.
    if (h.0 as isize) <= 32 {
        bail!("เปิด {target} ไม่ได้ (รหัส {})", h.0 as isize);
    }
    Ok(())
}

// ponytail: non-Windows stubs so the app builds and runs elsewhere; these tools just
// report an error. Swap for osascript / `open` if macOS becomes a real target.
#[cfg(not(windows))]
mod volume {
    use anyhow::{Result, bail};

    pub fn get() -> Result<(u32, bool)> {
        bail!("ปรับเสียงได้เฉพาะบน Windows")
    }

    pub fn set(_level: Option<u32>, _mute: Option<bool>) -> Result<()> {
        bail!("ปรับเสียงได้เฉพาะบน Windows")
    }
}

#[cfg(not(windows))]
fn press_media_key(_action: &str) -> Result<()> {
    bail!("ควบคุมเพลงได้เฉพาะบน Windows")
}

#[cfg(not(windows))]
fn shell_open(_target: &str) -> Result<()> {
    bail!("เปิดแอปได้เฉพาะบน Windows")
}

pub fn get_volume() -> Result<Value> {
    let (level, muted) = volume::get()?;
    Ok(json!({"ok": true, "level": level, "muted": muted}))
}

/// `level` = absolute 0..100, `change` = relative (e.g. -10), `mute` = true/false.
pub fn set_volume(args: &Value) -> Result<Value> {
    let (current, _) = volume::get()?;
    let level = if let Some(l) = args["level"].as_i64() {
        Some(l.clamp(0, 100) as u32)
    } else {
        args["change"]
            .as_i64()
            .map(|c| (current as i64 + c).clamp(0, 100) as u32)
    };
    let mute = args["mute"].as_bool();
    if level.is_none() && mute.is_none() {
        bail!("ต้องระบุ level, change หรือ mute");
    }
    // Unmute when the user asks for a level.
    let mute = mute.or(level.map(|_| false));
    volume::set(level, mute)?;
    let (now, muted) = volume::get()?;
    Ok(json!({"ok": true, "before": current, "level": now, "muted": muted}))
}

pub fn media_control(args: &Value) -> Result<Value> {
    let action = args["action"].as_str().unwrap_or_default();
    press_media_key(action)?;
    Ok(json!({"ok": true, "action": action}))
}

/// Only names configured in settings can be opened; the model never supplies a path.
pub fn open_app(apps: &BTreeMap<String, String>, args: &Value) -> Result<Value> {
    let name = args["name"].as_str().unwrap_or_default().trim();
    let target = apps
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
        .with_context(|| {
            format!(
                "'{name}' ไม่อยู่ในรายการแอปที่อนุญาต ({})",
                apps.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?;
    shell_open(&target)?;
    Ok(json!({"ok": true, "opened": name}))
}

pub fn system_info() -> Result<Value> {
    use sysinfo::System;
    let mut sys = System::new().map_err(|e| anyhow::anyhow!("sysinfo: {e:?}"))?;
    sys.refresh_memory();
    sys.refresh_cpu_usage();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(std::time::Duration::from_millis(200)));
    sys.refresh_cpu_usage();
    let gb = |b: u64| (b as f64 / 1_073_741_824.0 * 10.0).round() / 10.0;
    let up = System::uptime().unwrap_or(0);
    Ok(json!({
        "ok": true,
        "cpu_percent": sys.global_cpu_usage().round(),
        "memory_used_gb": gb(sys.used_memory()),
        "memory_total_gb": gb(sys.total_memory()),
        "uptime": format!("{} ชม. {} นาที", up / 3600, (up % 3600) / 60),
        "os": System::long_os_version().unwrap_or_default(),
        "computer": System::host_name().unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_app_rejects_names_not_in_allow_list() {
        let mut apps = BTreeMap::new();
        apps.insert("notepad".to_string(), "notepad.exe".to_string());
        let err = open_app(&apps, &json!({"name": "C:\\\\Windows\\\\System32\\\\cmd.exe"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ไม่อยู่ในรายการ"), "{err}");
        assert!(open_app(&apps, &json!({"name": "powershell"})).is_err());
    }

    #[test]
    fn media_control_rejects_unknown_action() {
        assert!(media_control(&json!({"action": "format_c"})).is_err());
    }

    #[test]
    fn system_info_reports_memory() {
        let v = system_info().unwrap();
        assert!(v["memory_total_gb"].as_f64().unwrap() > 0.0);
    }

    #[cfg(windows)]
    #[test]
    fn get_volume_reads_default_speaker() {
        // Read-only: must not change the user's volume.
        let v = get_volume().unwrap();
        assert!(v["level"].as_u64().unwrap() <= 100);
    }
}
