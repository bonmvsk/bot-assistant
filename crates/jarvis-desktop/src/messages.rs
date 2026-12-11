//! Messages between the GUI thread and the tokio backend.

use jarvis_core::AssistantState;
use jarvis_core::config::{Config, Secrets};

#[derive(Debug)]
pub enum AppCommand {
    /// A typed command from the HUD input box.
    SendText(String),
    /// Persist settings and restart what depends on them.
    ApplySettings { config: Config, secrets: Secrets },
    Connect,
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
}

/// One entity row for the Home Assistant device browser in settings.
#[derive(Debug, Clone)]
pub struct HaEntityRow {
    pub area: String,
    pub entity_id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub enum AppEvent {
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
