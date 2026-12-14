//! System-wide hotkey: tap = toggle listening, hold (> 400 ms) = push-to-talk.

use crate::messages::AppCommand;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const HOLD: Duration = Duration::from_millis(400);

#[derive(Default)]
struct Shared {
    listening: AtomicBool,
    /// Hotkey id currently registered (0 = none).
    id: AtomicU32,
    pressed_at: Mutex<Option<Instant>>,
    started_by_press: AtomicBool,
}

#[derive(Default)]
pub struct HotkeyState {
    manager: Option<GlobalHotKeyManager>,
    current: Option<HotKey>,
    shared: Arc<Shared>,
    /// Last registration error, shown in settings.
    pub error: Option<String>,
}

/// Check a hotkey string such as "Ctrl+Alt+J" (empty = disabled).
pub fn validate(s: &str) -> Result<(), String> {
    if s.trim().is_empty() {
        return Ok(());
    }
    HotKey::from_str(s.trim())
        .map(|_| ())
        .map_err(|e| format!("รูปแบบ hotkey ไม่ถูกต้อง: {e}"))
}

/// Hotkey as shown to the user: modifier symbols on a Mac, the stored string elsewhere.
pub fn display(s: &str) -> String {
    if cfg!(target_os = "macos") { mac_symbols(s) } else { s.to_string() }
}

fn mac_symbols(s: &str) -> String {
    s.split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "⌃".to_string(),
            "alt" | "option" => "⌥".to_string(),
            "shift" => "⇧".to_string(),
            "cmd" | "command" | "super" | "meta" => "⌘".to_string(),
            _ => part.trim().to_string(),
        })
        .collect()
}

impl HotkeyState {
    /// Must run on the GUI (main) thread.
    pub fn init(&mut self, cmd: UnboundedSender<AppCommand>, hotkey: &str) {
        match GlobalHotKeyManager::new() {
            Ok(m) => self.manager = Some(m),
            Err(e) => {
                self.error = Some(format!("ใช้ hotkey ไม่ได้: {e}"));
                return;
            }
        }
        let shared = self.shared.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
            if ev.id != shared.id.load(Ordering::Relaxed) {
                return;
            }
            let mut pressed = shared.pressed_at.lock().unwrap();
            match ev.state {
                HotKeyState::Pressed => {
                    if pressed.is_some() {
                        return; // key repeat
                    }
                    *pressed = Some(Instant::now());
                    let was_listening = shared.listening.load(Ordering::Relaxed);
                    shared.started_by_press.store(!was_listening, Ordering::Relaxed);
                    if !was_listening {
                        shared.listening.store(true, Ordering::Relaxed);
                        let _ = cmd.send(AppCommand::SetListening(true));
                    }
                }
                HotKeyState::Released => {
                    let held = pressed.take().map(|t| t.elapsed()).unwrap_or_default();
                    let started = shared.started_by_press.load(Ordering::Relaxed);
                    // Started by this press: a hold means push-to-talk (stop on release),
                    // a tap leaves listening on. Already listening: a tap stops it.
                    if (started && held >= HOLD) || !started {
                        shared.listening.store(false, Ordering::Relaxed);
                        let _ = cmd.send(AppCommand::SetListening(false));
                    }
                }
            }
        }));
        self.register(hotkey);
    }

    pub fn register(&mut self, hotkey: &str) {
        let Some(manager) = &self.manager else { return };
        if let Some(old) = self.current.take() {
            let _ = manager.unregister(old);
        }
        self.shared.id.store(0, Ordering::Relaxed);
        self.error = None;
        let s = hotkey.trim();
        if s.is_empty() {
            return;
        }
        match HotKey::from_str(s) {
            Ok(hk) => match manager.register(hk) {
                Ok(()) => {
                    tracing::info!("global hotkey registered: {s}");
                    self.shared.id.store(hk.id(), Ordering::Relaxed);
                    self.current = Some(hk);
                }
                Err(e) => {
                    self.error = Some(format!("ลงทะเบียน {s} ไม่ได้ (อาจมีโปรแกรมอื่นใช้อยู่): {e}"));
                }
            },
            Err(e) => self.error = Some(format!("รูปแบบ hotkey ไม่ถูกต้อง: {e}")),
        }
        if let Some(e) = &self.error {
            tracing::warn!("{e}");
        }
    }

    pub fn set_listening(&self, on: bool) {
        self.shared.listening.store(on, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_hotkey_strings() {
        assert!(validate("Ctrl+Alt+J").is_ok());
        assert!(validate("").is_ok());
        assert!(validate("Ctrl+Nope").is_err());
    }

    #[test]
    fn mac_symbols_replace_modifiers_only() {
        assert_eq!(mac_symbols("Ctrl+Alt+J"), "⌃⌥J");
        assert_eq!(mac_symbols("Cmd+Shift+F5"), "⌘⇧F5");
    }
}
