//! Platform-independent pieces of Jarvis: configuration schema, persona prompt,
//! the Home Assistant safety policy and the assistant state machine.
//! Shared by the desktop app and (later) the ESP32 firmware.

pub mod changes;
pub mod config;
pub mod ha_policy;
pub mod mcp_schema;
pub mod home;
pub mod power;
pub mod prompt;
pub mod tariff;

/// What the assistant is doing right now; drives the HUD orb.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssistantState {
    /// Not connected to the voice model.
    #[default]
    Offline,
    Connecting,
    /// Connected and waiting for the user.
    Idle,
    Listening,
    Thinking,
    /// Executing a tool call (e.g. Home Assistant).
    Working,
    Speaking,
    Error,
}

impl AssistantState {
    pub fn label_th(self) -> &'static str {
        match self {
            Self::Offline => "ออฟไลน์",
            Self::Connecting => "กำลังเชื่อมต่อ…",
            Self::Idle => "พร้อม",
            Self::Listening => "กำลังฟัง",
            Self::Thinking => "กำลังคิด",
            Self::Working => "กำลังสั่งงาน",
            Self::Speaking => "กำลังพูด",
            Self::Error => "ผิดพลาด",
        }
    }
}
