//! Wire types for the Gemini Live API (`BidiGenerateContent` over WebSocket).
//!
//! This crate is transport-free on purpose (only serde), so it can be reused on
//! the desktop (tokio) and later on ESP32 (esp-idf std).

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_HOST: &str = "generativelanguage.googleapis.com";
pub const WS_PATH: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Sample rate Gemini expects for microphone input (16-bit LE mono PCM).
pub const INPUT_SAMPLE_RATE: u32 = 16_000;
/// Sample rate of the audio Gemini sends back (16-bit LE mono PCM).
pub const OUTPUT_SAMPLE_RATE: u32 = 24_000;

/// Build the WebSocket URL authenticated with an API key (server/desktop use).
pub fn ws_url_with_key(api_key: &str) -> String {
    format!("wss://{DEFAULT_HOST}{WS_PATH}?key={api_key}")
}

/// Build the WebSocket URL authenticated with an ephemeral token (devices such as ESP32).
pub fn ws_url_with_ephemeral_token(token: &str) -> String {
    format!("wss://{DEFAULT_HOST}{WS_PATH}?access_token={token}")
}

// ---------------------------------------------------------------------------
// Shared content types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Content {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub parts: Vec<Part>,
}

impl Content {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Some("user".into()),
            parts: vec![Part::text(text)],
        }
    }
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: None,
            parts: vec![Part::text(text)],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_data: Option<Blob>,
    /// Present on model "thought" parts; we never speak or show these.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought: Option<bool>,
}

impl Part {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Blob {
    pub mime_type: String,
    /// Base64 encoded bytes.
    pub data: String,
}

impl Blob {
    /// Wrap 16-bit PCM samples as a base64 blob with the given sample rate.
    pub fn from_pcm16(samples: &[i16], sample_rate: u32) -> Self {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Self {
            mime_type: format!("audio/pcm;rate={sample_rate}"),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    /// Decode a base64 16-bit LE PCM blob into samples.
    pub fn decode_pcm16(&self) -> Result<Vec<i16>, base64::DecodeError> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(&self.data)?;
        Ok(bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect())
    }

    pub fn is_audio(&self) -> bool {
        self.mime_type.starts_with("audio/pcm")
    }
}

// ---------------------------------------------------------------------------
// Client -> server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ClientMessage {
    Setup(Setup),
    ClientContent(ClientContent),
    RealtimeInput(RealtimeInput),
    ToolResponse(ToolResponse),
}

impl ClientMessage {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("ClientMessage always serializes")
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    /// `models/{model}`
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<GenerationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<Content>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime_input_config: Option<RealtimeInputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_audio_transcription: Option<Empty>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_audio_transcription: Option<Empty>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_resumption: Option<SessionResumptionConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_compression: Option<ContextWindowCompression>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Empty {}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GenerationConfig {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub response_modalities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech_config: Option<SpeechConfig>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeechConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_config: Option<VoiceConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VoiceConfig {
    pub prebuilt_voice_config: PrebuiltVoiceConfig,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrebuiltVoiceConfig {
    pub voice_name: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub function_declarations: Vec<FunctionDeclaration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub google_search: Option<Empty>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FunctionDeclaration {
    pub name: String,
    pub description: String,
    /// OpenAPI-style JSON schema object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeInputConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic_activity_detection: Option<AutomaticActivityDetection>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AutomaticActivityDetection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_of_speech_sensitivity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_of_speech_sensitivity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_padding_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silence_duration_ms: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionResumptionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContextWindowCompression {
    pub sliding_window: Empty,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClientContent {
    pub turns: Vec<Content>,
    pub turn_complete: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<Blob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_stream_end: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolResponse {
    pub function_responses: Vec<FunctionResponse>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FunctionResponse {
    pub id: String,
    pub name: String,
    pub response: Value,
}

// ---------------------------------------------------------------------------
// Server -> client
// ---------------------------------------------------------------------------

/// One message from the server. Several fields may be present at once
/// (e.g. `serverContent` together with `usageMetadata`), so this is a struct
/// of optionals rather than an enum.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerMessage {
    pub setup_complete: Option<Value>,
    pub server_content: Option<ServerContent>,
    pub tool_call: Option<ToolCall>,
    pub tool_call_cancellation: Option<ToolCallCancellation>,
    pub go_away: Option<GoAway>,
    pub session_resumption_update: Option<SessionResumptionUpdate>,
    pub usage_metadata: Option<Value>,
    pub error: Option<Value>,
}

impl ServerMessage {
    pub fn parse(bytes_or_text: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes_or_text)
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerContent {
    pub model_turn: Option<Content>,
    #[serde(default)]
    pub turn_complete: bool,
    #[serde(default)]
    pub generation_complete: bool,
    #[serde(default)]
    pub interrupted: bool,
    pub input_transcription: Option<Transcription>,
    pub output_transcription: Option<Transcription>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Transcription {
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    #[serde(default)]
    pub function_calls: Vec<FunctionCall>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FunctionCall {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallCancellation {
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoAway {
    pub time_left: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionResumptionUpdate {
    pub new_handle: Option<String>,
    #[serde(default)]
    pub resumable: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn setup_serializes_with_camel_case_wrapper() {
        let msg = ClientMessage::Setup(Setup {
            model: "models/gemini-3.8-live".into(),
            generation_config: Some(GenerationConfig {
                response_modalities: vec!["AUDIO".into()],
                speech_config: Some(SpeechConfig {
                    voice_config: Some(VoiceConfig {
                        prebuilt_voice_config: PrebuiltVoiceConfig {
                            voice_name: "Zephyr".into(),
                        },
                    }),
                    language_code: Some("th-TH".into()),
                }),
            }),
            system_instruction: Some(Content::system("You are Jarvis")),
            tools: vec![
                Tool {
                    function_declarations: vec![FunctionDeclaration {
                        name: "get_time".into(),
                        description: "time".into(),
                        parameters: None,
                    }],
                    google_search: None,
                },
                Tool {
                    google_search: Some(Empty {}),
                    ..Default::default()
                },
            ],
            output_audio_transcription: Some(Empty {}),
            ..Default::default()
        });
        let v: Value = serde_json::from_str(&msg.to_json()).unwrap();
        assert_eq!(v["setup"]["model"], "models/gemini-3.8-live");
        assert_eq!(v["setup"]["generationConfig"]["responseModalities"][0], "AUDIO");
        assert_eq!(
            v["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]
                ["voiceName"],
            "Zephyr"
        );
        assert_eq!(v["setup"]["systemInstruction"]["parts"][0]["text"], "You are Jarvis");
        assert_eq!(v["setup"]["tools"][0]["functionDeclarations"][0]["name"], "get_time");
        assert_eq!(v["setup"]["tools"][1]["googleSearch"], json!({}));
        assert_eq!(v["setup"]["outputAudioTranscription"], json!({}));
        assert!(v["setup"].get("inputAudioTranscription").is_none());
    }

    #[test]
    fn client_content_and_tool_response() {
        let v: Value = serde_json::from_str(
            &ClientMessage::ClientContent(ClientContent {
                turns: vec![Content::user_text("เปิดไฟ")],
                turn_complete: true,
            })
            .to_json(),
        )
        .unwrap();
        assert_eq!(v["clientContent"]["turns"][0]["role"], "user");
        assert_eq!(v["clientContent"]["turnComplete"], true);

        let v: Value = serde_json::from_str(
            &ClientMessage::ToolResponse(ToolResponse {
                function_responses: vec![FunctionResponse {
                    id: "call-1".into(),
                    name: "ha_call_service".into(),
                    response: json!({"ok": true}),
                }],
            })
            .to_json(),
        )
        .unwrap();
        assert_eq!(v["toolResponse"]["functionResponses"][0]["id"], "call-1");
    }

    #[test]
    fn parses_server_content_with_audio_and_transcription() {
        let pcm = Blob::from_pcm16(&[0, 1, -1, i16::MAX], OUTPUT_SAMPLE_RATE);
        let raw = json!({
            "serverContent": {
                "modelTurn": {"parts": [{"inlineData": {"mimeType": pcm.mime_type, "data": pcm.data}}]},
                "outputTranscription": {"text": "สวัสดีครับ"},
                "turnComplete": true
            },
            "usageMetadata": {"totalTokenCount": 10}
        });
        let msg = ServerMessage::parse(raw.to_string().as_bytes()).unwrap();
        let sc = msg.server_content.unwrap();
        assert!(sc.turn_complete);
        assert!(!sc.interrupted);
        assert_eq!(sc.output_transcription.unwrap().text, "สวัสดีครับ");
        let blob = sc.model_turn.unwrap().parts[0].inline_data.clone().unwrap();
        assert!(blob.is_audio());
        assert_eq!(blob.decode_pcm16().unwrap(), vec![0, 1, -1, i16::MAX]);
    }

    #[test]
    fn parses_tool_call_and_setup_complete() {
        let msg = ServerMessage::parse(
            br#"{"toolCall":{"functionCalls":[{"id":"a1","name":"ha_get_states","args":{"domain":"light"}}]}}"#,
        )
        .unwrap();
        let call = &msg.tool_call.unwrap().function_calls[0];
        assert_eq!(call.name, "ha_get_states");
        assert_eq!(call.args["domain"], "light");

        let msg = ServerMessage::parse(br#"{"setupComplete":{}}"#).unwrap();
        assert!(msg.setup_complete.is_some());
    }
}
