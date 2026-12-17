//! User settings, edited from the GUI and stored as TOML.
//! Secrets (API keys, tokens) are NOT part of this struct; they live in the OS keyring.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MODELS: &[&str] = &[
    "gemini-3.8-live",
    "gemini-4-live",
    // Older live models; useful when a key has no quota for the newer ones.
    "gemini-3.1-flash-live-preview",
    "gemini-2.5-flash-native-audio-preview-12-2025",
];

/// Prebuilt voices commonly offered by Gemini Live (the field stays free text in the GUI).
pub const VOICES: &[&str] = &[
    "Zephyr", "Puck", "Charon", "Kore", "Fenrir", "Leda", "Orus", "Aoede", "Callirrhoe",
    "Autonoe", "Enceladus", "Iapetus", "Umbriel", "Algieba", "Despina", "Erinome", "Algenib",
    "Rasalgethi", "Laomedeia", "Achernar", "Alnilam", "Schedar", "Gacrux", "Pulcherrima",
    "Achird", "Zubenelgenubi", "Vindemiatrix", "Sadachbia", "Sadaltager", "Sulafat",
];

pub const LANGUAGES: &[(&str, &str)] = &[("th-TH", "ไทย"), ("en-US", "English")];

/// Domains Jarvis may control without asking.
pub const DEFAULT_ALLOWED_DOMAINS: &[&str] = &[
    "light", "switch", "fan", "climate", "cover", "media_player", "scene", "script",
    "input_boolean", "vacuum", "humidifier", "water_heater",
];
/// Domains that need a spoken confirmation first.
pub const DEFAULT_CONFIRM_DOMAINS: &[&str] = &["lock", "alarm_control_panel"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub voice: Voice,
    pub home_assistant: HomeAssistant,
    pub tools: Tools,
    pub audio: Audio,
    pub wake: Wake,
    pub alerts: Alerts,
    pub mcp: Vec<McpServer>,
    /// Set once the first-run wizard is finished.
    pub setup_done: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: General::default(),
            voice: Voice::default(),
            home_assistant: HomeAssistant::default(),
            tools: Tools::default(),
            audio: Audio::default(),
            wake: Wake::default(),
            alerts: Alerts::default(),
            mcp: Vec::new(),
            setup_done: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct General {
    pub assistant_name: String,
    /// How the assistant addresses the user, e.g. "ท่าน".
    pub user_title: String,
    /// BCP-47 code used for speech, e.g. "th-TH".
    pub language: String,
    /// Extra persona instructions appended to the built-in prompt.
    pub persona_extra: String,
    /// Global hotkey: tap = start/stop listening, hold = push-to-talk. Empty = none.
    pub hotkey: String,
}

impl Default for General {
    fn default() -> Self {
        Self {
            assistant_name: "Jarvis".into(),
            user_title: "ท่าน".into(),
            language: "th-TH".into(),
            persona_extra: String::new(),
            hotkey: "Ctrl+Alt+J".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Voice {
    pub provider: String,
    pub model: String,
    pub voice_name: String,
    /// Silence (ms) before Gemini's VAD decides the user finished speaking.
    pub vad_silence_ms: u32,
    /// Seconds of no conversation before the session is closed (used from M5).
    pub idle_close_secs: u32,
    /// Output volume multiplier 0.0..=2.0.
    pub output_gain: f32,
    /// Stop listening after this many seconds with no speech (limits cost). 0 = never.
    pub listen_timeout_secs: u32,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            provider: "gemini".into(),
            model: MODELS[0].into(),
            voice_name: "Zephyr".into(),
            vad_silence_ms: 600,
            idle_close_secs: 8,
            output_gain: 1.0,
            listen_timeout_secs: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HomeAssistant {
    pub enabled: bool,
    /// e.g. http://homeassistant.local:8123
    pub url: String,
    pub allowed_domains: Vec<String>,
    pub confirm_domains: Vec<String>,
    /// Entities Jarvis must not see or control.
    pub hidden_entities: Vec<String>,
    /// Thai nickname -> entity_id, e.g. "ไฟโต๊ะ" -> "light.desk_lamp".
    pub aliases: BTreeMap<String, String>,
    /// Smart bulb entity_id -> the smart switch that powers it.
    pub power_sources: BTreeMap<String, String>,
    /// Turning such a bulb off cuts power at the switch (true) or only turns the bulb
    /// off and keeps it powered (false: next on/colour change is ~1 s instead of ~7 s).
    pub power_off_at_switch: bool,
    /// Electricity price in baht per kWh (unit), used to estimate bills.
    pub electricity_rate: f64,
    /// Energy sensor (kWh, total) of the whole-house meter; empty = let the model find it.
    pub main_energy_entity: String,
    /// Day of month the electricity billing cycle starts (1 = calendar month).
    pub billing_day: u32,
}

impl Default for HomeAssistant {
    fn default() -> Self {
        Self {
            enabled: true,
            url: "http://homeassistant.local:8123".into(),
            allowed_domains: DEFAULT_ALLOWED_DOMAINS.iter().map(|s| s.to_string()).collect(),
            confirm_domains: DEFAULT_CONFIRM_DOMAINS.iter().map(|s| s.to_string()).collect(),
            hidden_entities: Vec::new(),
            aliases: BTreeMap::new(),
            power_sources: BTreeMap::new(),
            power_off_at_switch: true,
            electricity_rate: 4.5,
            main_energy_entity: String::new(),
            billing_day: 1,
        }
    }
}

impl HomeAssistant {
    /// URL without a trailing slash.
    pub fn base_url(&self) -> &str {
        self.url.trim().trim_end_matches('/')
    }
    pub fn is_hidden(&self, entity_id: &str) -> bool {
        self.hidden_entities.iter().any(|e| e == entity_id)
    }
}

/// Things the assistant brings up by itself (the Nest Mini never does).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Alerts {
    /// Warn when the whole house draws more than this many watts (0 = off).
    pub power_watts: u32,
    /// Warn when the projected bill of this billing cycle passes this many baht (0 = off).
    pub bill_baht: u32,
    /// Say alerts aloud (otherwise they only show on screen). Timers are always spoken.
    pub speak: bool,
}

impl Default for Alerts {
    fn default() -> Self {
        Self {
            power_watts: 4500,
            bill_baht: 0,
            speak: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Tools {
    pub google_search: bool,
    pub system_tools: bool,
    /// Weather via Open-Meteo (free, no key).
    pub weather: bool,
    /// Thai fuel prices, gold prices and news headlines (free sources, no key).
    pub daily_info: bool,
    /// `web_search` tool: looks things up through a second Live model that has Google
    /// Search (for keys whose main model has no search quota). Used when
    /// `google_search` is off.
    pub web_search: bool,
    /// Live model used by `web_search` (empty = the 2.5 native-audio model).
    pub web_search_model: String,
    /// Place name that overrides auto-detection, e.g. "Bangkok". Empty = use Home
    /// Assistant's home coordinates, then this computer's position.
    pub weather_location: String,
    /// Fall back to the Windows Location service when Home Assistant has no position.
    pub weather_device_location: bool,
    /// Apps the assistant may open: spoken name -> exe / URL / ms-settings: URI.
    /// Only these can be launched; the model never passes a path itself.
    pub apps: BTreeMap<String, String>,
}

impl Default for Tools {
    fn default() -> Self {
        let apps = [
            ("notepad", "notepad.exe"),
            ("calculator", "calc.exe"),
            ("edge", "msedge.exe"),
            ("file explorer", "explorer.exe"),
            ("windows settings", "ms-settings:"),
            ("youtube", "https://www.youtube.com"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        Self {
            google_search: true,
            system_tools: true,
            weather: true,
            daily_info: true,
            web_search: true,
            web_search_model: String::new(),
            weather_location: String::new(),
            weather_device_location: true,
            apps,
        }
    }
}

/// Noise-suppression levels offered in the GUI (value, Thai label).
pub const NS_LEVELS: &[(&str, &str)] = &[
    ("off", "ปิด"),
    ("low", "ต่ำ (~6 dB)"),
    ("moderate", "ปานกลาง (~12 dB)"),
    ("high", "สูง (~18 dB)"),
    ("very_high", "สูงมาก (~21 dB)"),
];

/// Microphone/speaker and the echo/noise front-end.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Audio {
    /// Device name; empty = system default.
    pub input_device: String,
    /// Device name; empty = system default.
    pub output_device: String,
    /// Acoustic echo cancellation (needed when using speakers instead of headphones).
    pub aec: bool,
    /// One of `NS_LEVELS` values.
    pub noise_suppression: String,
    /// Automatic gain control for quiet/far voices.
    pub agc: bool,
    /// Mute the mic while the assistant speaks (last resort if AEC is not enough).
    pub half_duplex: bool,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            input_device: String::new(),
            output_device: String::new(),
            aec: true,
            noise_suppression: "high".into(),
            // Off by default: it lifts room noise between words (measured +13 dB in a real room).
            agc: false,
            half_duplex: false,
        }
    }
}

/// Hands-free activation by a spoken wake word (detected locally).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Wake {
    pub enabled: bool,
    /// Bundled openWakeWord model: "hey_jarvis", "alexa", "hey_mycroft";
    /// or "file:<name>" for a user-trained `<data dir>/wakewords/<name>.onnx`.
    pub keyword: String,
    /// Detection score needed (0..1). Lower = wakes more easily, more false wakes.
    pub threshold: f32,
    /// Play a short chime when woken.
    pub chime: bool,
}

impl Default for Wake {
    fn default() -> Self {
        Self {
            enabled: true,
            keyword: "hey_jarvis".into(),
            threshold: 0.5,
            chime: true,
        }
    }
}

/// One MCP server the assistant may use tools from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct McpServer {
    /// Short unique name (used in tool names, e.g. "ha" -> mcp_ha_...).
    pub name: String,
    pub enabled: bool,
    /// "stdio" (spawn a local program) or "http" (Streamable HTTP URL).
    pub transport: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: String,
    /// Tools the user ticked; nothing else is exposed to the model.
    pub allowed_tools: Vec<String>,
}

impl Default for McpServer {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            transport: "stdio".into(),
            command: String::new(),
            args: Vec::new(),
            url: String::new(),
            allowed_tools: Vec::new(),
        }
    }
}

/// Secret part of an MCP server: environment variables and HTTP headers
/// (API keys, tokens). Stored in the OS keyring.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSecret {
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

impl McpSecret {
    pub fn is_empty(&self) -> bool {
        self.env.is_empty() && self.headers.is_empty()
    }
}

/// Secrets edited in the GUI; persisted to the OS keyring, never to TOML.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Secrets {
    pub gemini_api_key: String,
    pub ha_token: String,
    /// Per MCP server name.
    pub mcp: BTreeMap<String, McpSecret>,
}

impl Secrets {
    pub const GEMINI_API_KEY: &'static str = "gemini_api_key";
    pub const HA_TOKEN: &'static str = "ha_token";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_through_toml() {
        let mut c = Config::default();
        c.general.assistant_name = "Friday".into();
        c.home_assistant.aliases.insert("ไฟโต๊ะ".into(), "light.desk".into());
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let c: Config = toml::from_str("[general]\nassistant_name = \"Friday\"\n").unwrap();
        assert_eq!(c.general.assistant_name, "Friday");
        assert_eq!(c.general.language, "th-TH");
        assert_eq!(c.voice.model, MODELS[0]);
        assert!(c.home_assistant.allowed_domains.contains(&"light".to_string()));
    }

    #[test]
    fn base_url_trims_slash() {
        let ha = HomeAssistant {
            url: " http://ha:8123/ ".into(),
            ..Default::default()
        };
        assert_eq!(ha.base_url(), "http://ha:8123");
    }
}
