//! Messages between the GUI thread and the tokio backend.

use jarvis_core::AssistantState;
use jarvis_core::config::{Config, Secrets};

#[derive(Debug)]
pub enum AppCommand {
    /// A typed command from the HUD input box.
    SendText(String),
    /// Persist settings and restart what depends on them.
    ApplySettings { config: Config, secrets: Secrets },
    /// Not used by the HUD any more (sessions open on demand); kept for tray/scripts.
    #[allow(dead_code)]
    Connect,
    #[allow(dead_code)]
    Disconnect,
    /// Stop the current spoken answer.
    StopSpeaking,
    /// Start/stop streaming the microphone to the assistant.
    SetListening(bool),
    TestGemini { api_key: String, model: String },
    TestHomeAssistant { url: String, token: String },
    /// Connect to one MCP server and list its tools.
    McpProbe {
        server: jarvis_core::config::McpServer,
        secret: jarvis_core::config::McpSecret,
    },
    TestSpeaker,
    /// Measure noise floor and echo removal; saves raw/clean WAVs.
    AudioTest,
    /// Play back the last audio-test recording.
    PlayRecording { clean: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Info,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    Gemini,
    HomeAssistant,
    Speaker,
    Microphone,
    Mcp,
}

#[derive(Debug, Clone)]
pub struct ToolCard {
    pub call_id: String,
    pub name: String,
    pub summary: String,
    /// None while running.
    pub ok: Option<bool>,
    pub result: String,
    /// The full result, kept for tools whose answer is shown as a card.
    pub data: Option<serde_json::Value>,
}

/// One entity row for the Home Assistant device browser in settings.
#[derive(Debug, Clone)]
pub struct HaEntityRow {
    pub area: String,
    pub entity_id: String,
    pub name: String,
}

/// One appliance / group in the live power breakdown.
#[derive(Debug, Clone, PartialEq)]
pub struct PowerRow {
    pub name: String,
    pub watts: f64,
    /// Reading is older than a couple of minutes (cloud-polled sensor).
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClimateRow {
    pub name: String,
    pub running: bool,
    pub target: Option<f64>,
    pub room_temp: Option<f64>,
}

/// Live picture of the house for the HUD's side panel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HomeSnapshot {
    pub power_w: Option<f64>,
    /// Part of the total comes from a sensor that reports only every few minutes.
    pub power_approx: bool,
    pub today_kwh: Option<f64>,
    pub cycle_kwh: Option<f64>,
    pub bill_baht: Option<f64>,
    pub projected_baht: Option<f64>,
    /// Bill computed with the progressive tariff sensors (else a flat rate).
    pub tiered: bool,
    pub cycle_day: u32,
    pub devices: Vec<PowerRow>,
    pub lights_on: Vec<String>,
    pub lights_total: usize,
    pub climates: Vec<ClimateRow>,
    /// Today's power: (hours since midnight, kW).
    pub chart: Vec<[f64; 2]>,
    /// (HH:MM, watts)
    pub peak: Option<(String, f64)>,
    /// Threshold for colouring the power figure.
    pub warn_watts: f64,
}

/// A running timer / reminder: (label, fires at).
pub type TimerRow = (String, chrono::DateTime<chrono::Local>);

#[derive(Debug, Clone)]
pub enum AppEvent {
    /// Fresh house telemetry (every few seconds while Home Assistant is reachable).
    Home(Box<HomeSnapshot>),
    Timers(Vec<TimerRow>),
    /// Something the assistant brings up by itself (shown as a banner).
    Alert(String),
    State(AssistantState),
    /// Streaming transcript text. Consecutive chunks with the same role are joined
    /// until `TurnComplete`.
    Transcript { role: Role, text: String },
    TurnComplete,
    /// Whether the mic is being streamed to the assistant.
    Listening(bool),
    /// Wake word heard.
    Woke,
    Tool(ToolCard),
    Status { service: Service, ok: bool, message: String },
    SettingsSaved(Result<(), String>),
    GeminiTest(Result<String, String>),
    HaTest(Result<(String, Vec<HaEntityRow>), String>),
    AudioTest(Result<crate::audio::test_run::AudioTestReport, String>),
    /// Tools of one MCP server: (name, description).
    McpProbe { name: String, result: Result<Vec<(String, String)>, String> },
}
