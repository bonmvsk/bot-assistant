//! One Gemini Live WebSocket session.

use crate::audio::playback::Player;
use crate::messages::{AppEvent, Role, Service, ToolCard};
use crate::tools::ToolRegistry;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use gemini_live::*;
use jarvis_core::AssistantState;
use jarvis_core::config::Config;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub enum SessionInput {
    Text(String),
    /// Something the app itself wants said (timer due, house alert). Unlike `Text`
    /// it is not a user turn, so it can never satisfy a confirmation.
    Notice(String),
    /// 16 kHz mono PCM from the microphone.
    Audio(Vec<i16>),
    /// The mic stopped (button released / timeout): lets the server finish the turn.
    AudioEnd,
    Close,
}

pub struct SessionParams {
    pub cfg: Arc<Config>,
    /// Shared meters; the session marks itself busy while thinking / running tools.
    pub levels: Arc<crate::audio::levels::Levels>,
    pub api_key: String,
    pub system_prompt: String,
    pub tools: Arc<ToolRegistry>,
}

pub type Emit = Arc<dyn Fn(AppEvent) + Send + Sync>;

/// Build the `setup` message from settings.
pub fn build_setup(cfg: &Config, system_prompt: String, tools: Vec<Tool>) -> Setup {
    Setup {
        model: format!("models/{}", cfg.voice.model.trim()),
        generation_config: Some(GenerationConfig {
            response_modalities: vec!["AUDIO".into()],
            speech_config: Some(SpeechConfig {
                voice_config: Some(VoiceConfig {
                    prebuilt_voice_config: PrebuiltVoiceConfig {
                        voice_name: cfg.voice.voice_name.trim().to_string(),
                    },
                }),
                language_code: Some(cfg.general.language.clone()),
            }),
        }),
        system_instruction: Some(Content::system(system_prompt)),
        tools,
        realtime_input_config: Some(RealtimeInputConfig {
            automatic_activity_detection: Some(AutomaticActivityDetection {
                silence_duration_ms: Some(cfg.voice.vad_silence_ms),
                // Echo is handled locally (AEC + echo gate), so keep the default start
                // sensitivity: LOW made barge-in too hard.
                prefix_padding_ms: Some(100),
                ..Default::default()
            }),
        }),
        input_audio_transcription: Some(Empty {}),
        output_audio_transcription: Some(Empty {}),
        session_resumption: None,
        context_window_compression: Some(ContextWindowCompression::default()),
    }
}

type Ws = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// Connect, send `setup`, and wait for `setupComplete`.
pub async fn connect(api_key: &str, setup: Setup) -> Result<Ws> {
    if api_key.trim().is_empty() {
        bail!("ยังไม่ได้ใส่ Gemini API key (ตั้งค่า → โมเดลเสียง)");
    }
    let k = api_key.trim();
    tracing::info!(
        "connecting Gemini Live: {} (key …{})",
        setup.model,
        &k[k.len().saturating_sub(4)..]
    );
    let url = ws_url_with_key(k);
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(url.as_str()),
    )
    .await
    .context("เชื่อมต่อ Gemini นานเกินไป")?
    .map_err(|e| anyhow!("เชื่อมต่อ Gemini ไม่ได้: {}", redact(&e.to_string(), api_key)))?;

    ws.send(Message::text(ClientMessage::Setup(setup).to_json()))
        .await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let msg = tokio::time::timeout_at(deadline, ws.next())
            .await
            .context("Gemini ไม่ตอบ setupComplete")?;
        match msg {
            Some(Ok(Message::Text(t))) => {
                if parse(t.as_bytes())?.setup_complete.is_some() {
                    return Ok(ws);
                }
            }
            Some(Ok(Message::Binary(b))) => {
                if parse(&b)?.setup_complete.is_some() {
                    return Ok(ws);
                }
            }
            Some(Ok(Message::Close(frame))) => {
                let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                bail!("Gemini ปิดการเชื่อมต่อ: {}", explain_close(&reason));
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => bail!("Gemini error: {e}"),
            None => bail!("Gemini ปิดการเชื่อมต่อก่อน setup เสร็จ"),
        }
    }
}

fn parse(b: &[u8]) -> Result<ServerMessage> {
    ServerMessage::parse(b).context("อ่านข้อความจาก Gemini ไม่ได้")
}

fn redact(s: &str, key: &str) -> String {
    if key.trim().is_empty() {
        s.to_string()
    } else {
        s.replace(key.trim(), "***")
    }
}

/// Turn common close reasons into Thai hints.
/// WebSocket close reasons are capped at 123 bytes, so Google's message arrives cut off
/// (e.g. "...head to: h"). Map the known ones to a full Thai explanation.
fn explain_close(reason: &str) -> String {
    tracing::warn!("Gemini close reason: {reason}");
    let lower = reason.to_lowercase();
    if lower.contains("quota") || lower.contains("resource_exhausted") || lower.contains("rate limit") {
        return "API key นี้ใช้โควต้าของรุ่นโมเดลนี้หมดแล้ว หรือโปรเจกต์ไม่มีโควต้าสำหรับรุ่นนี้ \
(Google ตอบ: \"You exceeded your current quota\")\n\
วิธีแก้: 1) ดูโควต้าและ rate limit ที่ aistudio.google.com/usage \
2) ถ้าเป็น free tier ให้ลองเปลี่ยนรุ่นโมเดลในแท็บโมเดลเสียง (บางรุ่นมีโควต้าฟรี บางรุ่นไม่มี) \
3) หรือเปิด billing ให้โปรเจกต์ของ key นี้ใน AI Studio \
4) ถ้าเพิ่งใช้งานหนัก รอสักครู่แล้วลองใหม่"
            .into();
    }
    if lower.contains("prepayment") || lower.contains("credits are depleted") {
        return format!(
            "เครดิตแบบเติมเงินล่วงหน้า (prepayment) ของโปรเจกต์นี้หมดแล้ว ต้องเติมเครดิตที่ ai.studio/projects \
หรือใช้ key จากโปรเจกต์ที่ไม่ได้ผูก billing เพื่อใช้ free tier\n(Google ตอบ: {reason})"
        );
    }
    if lower.contains("billing") || lower.contains("outstanding balance") {
        return format!(
            "บัญชี billing ของโปรเจกต์ Google Cloud ที่ผูกกับ API key นี้มีปัญหาหรือมียอดค้างชำระ \
ต้องไปแก้ที่ console.cloud.google.com/billing ก่อน หรือใช้ API key จากโปรเจกต์อื่น\n(Google ตอบ: {reason})"
        );
    }
    let hint = if lower.contains("api key") || lower.contains("api_key") || lower.contains("permission") {
        " (ตรวจ API key)"
    } else if lower.contains("not found") || lower.contains("model") {
        " (ตรวจชื่อรุ่นโมเดล)"
    } else {
        ""
    };
    if reason.is_empty() {
        format!("ไม่ทราบสาเหตุ{hint}")
    } else {
        format!("{reason}{hint}")
    }
}

/// Run a connected session until it closes. Returns when the socket ends or `Close` arrives.
pub async fn run(
    params: SessionParams,
    mut input: mpsc::Receiver<SessionInput>,
    player: Option<Player>,
    emit: Emit,
) -> Result<()> {
    emit(AppEvent::State(AssistantState::Connecting));
    let tools = params.tools.gemini_tools();
    let uses_search = tools.iter().any(|t| t.google_search.is_some());
    let setup = build_setup(&params.cfg, params.system_prompt.clone(), tools.clone());
    let first = connect(&params.api_key, setup).await;
    // Free-tier projects may have no Google Search grounding quota; Google then rejects
    // the whole session as "exceeded your current quota". Retry once without search.
    let first = match first {
        Err(e) if uses_search && format!("{e:#}").contains("exceeded your current quota") => {
            tracing::warn!("google_search rejected ({e:#}); retrying without it");
            let without: Vec<_> = tools
                .into_iter()
                .filter(|t| t.google_search.is_none())
                .collect();
            let setup = build_setup(&params.cfg, params.system_prompt.clone(), without);
            let retry = connect(&params.api_key, setup).await;
            if retry.is_ok() {
                emit(AppEvent::Transcript {
                    role: Role::Info,
                    text: "ปิด Google Search ชั่วคราวใน session นี้ เพราะโควต้าของ API key ไม่รองรับ \
(ปิดถาวรได้ที่ ตั้งค่า → เครื่องมือ)"
                        .into(),
                });
                emit(AppEvent::TurnComplete);
            }
            retry
        }
        other => other,
    };
    let ws = match first {
        Ok(ws) => ws,
        Err(e) => {
            emit(AppEvent::Status {
                service: Service::Gemini,
                ok: false,
                message: format!("{e:#}"),
            });
            return Err(e);
        }
    };
    emit(AppEvent::Status {
        service: Service::Gemini,
        ok: true,
        message: format!("เชื่อมต่อ {} แล้ว", params.cfg.voice.model),
    });
    emit(AppEvent::State(AssistantState::Idle));

    let (mut sink, mut stream) = ws.split();
    // Tool results come back from spawned tasks through this channel.
    // One message per server `toolCall`: all its function results go back together,
    // otherwise the model answers once per result (duplicate spoken replies).
    let (tool_tx, mut tool_rx) = mpsc::channel::<Vec<FunctionResponse>>(16);
    let mut pending_tools = 0usize;
    // What the assistant said this turn, logged when the turn completes.
    let mut said = String::new();
    let user_turns = params.tools.user_turns();
    // A user turn is counted once, at its first input after the assistant's turn ended,
    // so late transcription chunks of the same sentence cannot count as a new answer.
    let mut user_turn_open = false;
    // Tools called since the user last spoke, and whether we already nudged the model
    // for claiming an action it never performed.
    let mut turn = TurnTrack::default();

    let result: Result<()> = loop {
        tokio::select! {
            cmd = input.recv() => match cmd {
                Some(SessionInput::Text(text)) => {
                    tracing::info!("user: {text}");
                    if !user_turn_open {
                        user_turns.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        user_turn_open = true;
                    }
                    turn = TurnTrack::default();
                    params.levels.set_busy(true);
                    if let Some(p) = &player { p.clear(); }
                    emit(AppEvent::State(AssistantState::Thinking));
                    let msg = ClientMessage::ClientContent(ClientContent {
                        turns: vec![Content::user_text(text)],
                        turn_complete: true,
                    });
                    if let Err(e) = sink.send(Message::text(msg.to_json())).await {
                        break Err(e.into());
                    }
                }
                Some(SessionInput::Notice(text)) => {
                    tracing::info!("notice: {text}");
                    turn = TurnTrack { notice: true, ..Default::default() };
                    params.levels.set_busy(true);
                    emit(AppEvent::State(AssistantState::Thinking));
                    let msg = ClientMessage::ClientContent(ClientContent {
                        turns: vec![Content::user_text(format!("[ระบบแจ้งเตือน] {text}"))],
                        turn_complete: true,
                    });
                    if let Err(e) = sink.send(Message::text(msg.to_json())).await {
                        break Err(e.into());
                    }
                }
                Some(SessionInput::Audio(samples)) => {
                    let msg = ClientMessage::RealtimeInput(RealtimeInput {
                        audio: Some(Blob::from_pcm16(&samples, INPUT_SAMPLE_RATE)),
                        ..Default::default()
                    });
                    if let Err(e) = sink.send(Message::text(msg.to_json())).await {
                        break Err(e.into());
                    }
                }
                Some(SessionInput::AudioEnd) => {
                    let msg = ClientMessage::RealtimeInput(RealtimeInput {
                        audio_stream_end: Some(true),
                        ..Default::default()
                    });
                    if let Err(e) = sink.send(Message::text(msg.to_json())).await {
                        break Err(e.into());
                    }
                }
                Some(SessionInput::Close) | None => {
                    let _ = sink.send(Message::Close(None)).await;
                    break Ok(());
                }
            },
            Some(batch) = tool_rx.recv() => {
                pending_tools = pending_tools.saturating_sub(batch.len());
                let msg = ClientMessage::ToolResponse(ToolResponse { function_responses: batch });
                if let Err(e) = sink.send(Message::text(msg.to_json())).await {
                    break Err(e.into());
                }
                if pending_tools == 0 {
                    emit(AppEvent::State(AssistantState::Thinking));
                }
            }
            msg = stream.next() => {
                let bytes = match msg {
                    Some(Ok(Message::Text(t))) => t.as_bytes().to_vec(),
                    Some(Ok(Message::Binary(b))) => b.to_vec(),
                    Some(Ok(Message::Close(frame))) => {
                        let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                        if reason.is_empty() || reason.to_lowercase().contains("inactivity") {
                            tracing::info!("Gemini closed idle session: {reason}");
                            break Ok(());
                        }
                        break Err(anyhow!("Gemini ปิดการเชื่อมต่อ: {}", explain_close(&reason)));
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break Err(anyhow!("การเชื่อมต่อ Gemini ขาด: {e}")),
                    None => break Ok(()),
                };
                let msg = match ServerMessage::parse(&bytes) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::warn!("unparsed server message: {e}");
                        continue;
                    }
                };
                let nudge = handle_server_message(msg, &params, &player, &emit, &tool_tx, &mut pending_tools, &mut said, &mut user_turn_open, &mut turn);
                if nudge {
                    tracing::warn!("assistant claimed an action without calling a tool; nudging");
                    let msg = ClientMessage::ClientContent(ClientContent {
                        turns: vec![Content::user_text(
                            "[ข้อความจากระบบ ไม่ใช่ผู้ใช้] คำตอบล่าสุดบอกว่าทำแล้ว แต่ยังไม่ได้เรียกเครื่องมือใดเลย \
จึงยังไม่มีอะไรเกิดขึ้นจริง ให้เรียกเครื่องมือที่ถูกต้องตอนนี้ แล้วรายงานผลตามจริงสั้นๆ",
                        )],
                        turn_complete: true,
                    });
                    if let Err(e) = sink.send(Message::text(msg.to_json())).await {
                        break Err(e.into());
                    }
                }
            }
        }
    };

    if let Some(p) = &player {
        p.clear();
    }
    params.levels.set_busy(false);
    emit(AppEvent::TurnComplete);
    emit(AppEvent::State(AssistantState::Offline));
    match &result {
        Ok(()) => emit(AppEvent::Status {
            service: Service::Gemini,
            ok: true,
            message: "ตัดการเชื่อมต่อแล้ว (จะต่อใหม่อัตโนมัติเมื่อสั่งงาน)".into(),
        }),
        Err(e) => emit(AppEvent::Status {
            service: Service::Gemini,
            ok: false,
            message: format!("{e:#}"),
        }),
    }
    result
}

#[derive(Default)]
struct TurnTrack {
    tools_called: bool,
    nudged: bool,
    /// This turn answers a notice from the app (timer due, alert), not the user:
    /// "the timer is done" is not a claimed action.
    notice: bool,
}

/// Returns true when the model claimed to have done something without calling a tool.
#[allow(clippy::too_many_arguments)]
fn handle_server_message(
    msg: ServerMessage,
    params: &SessionParams,
    player: &Option<Player>,
    emit: &Emit,
    tool_tx: &mpsc::Sender<Vec<FunctionResponse>>,
    pending_tools: &mut usize,
    said: &mut String,
    user_turn_open: &mut bool,
    turn: &mut TurnTrack,
) -> bool {
    let mut nudge = false;
    if let Some(sc) = msg.server_content {
        if sc.interrupted {
            if let Some(p) = player {
                p.clear();
            }
            emit(AppEvent::TurnComplete);
        }
        if let Some(t) = sc.input_transcription.filter(|t| !t.text.is_empty()) {
            tracing::info!("user (voice): {}", t.text);
            if !*user_turn_open {
                params.tools.user_turns().fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                *user_turn_open = true;
                *turn = TurnTrack::default();
            }
            params.levels.set_busy(true);
            emit(AppEvent::State(AssistantState::Listening));
            emit(AppEvent::Transcript { role: Role::User, text: t.text });
        }
        let mut got_transcript = false;
        if let Some(t) = sc.output_transcription.filter(|t| !t.text.is_empty()) {
            got_transcript = true;
            said.push_str(&t.text);
            emit(AppEvent::Transcript { role: Role::Assistant, text: t.text });
        }
        if let Some(turn) = sc.model_turn {
            for part in turn.parts {
                if part.thought == Some(true) {
                    continue;
                }
                if let Some(blob) = part.inline_data.filter(|b| b.is_audio()) {
                    if let (Some(p), Ok(samples)) = (player, blob.decode_pcm16()) {
                        p.push_pcm16(&samples, OUTPUT_SAMPLE_RATE);
                    }
                    emit(AppEvent::State(AssistantState::Speaking));
                }
                if let Some(text) = part.text.filter(|t| !t.is_empty()) {
                    // Text parts only appear when no audio transcription is sent.
                    if !got_transcript {
                        said.push_str(&text);
                        emit(AppEvent::Transcript { role: Role::Assistant, text });
                    }
                }
            }
        }
        if sc.interrupted && !said.is_empty() {
            tracing::info!("assistant (interrupted): {}", said.trim());
            said.clear();
        }
        if sc.turn_complete || sc.interrupted {
            *user_turn_open = false;
        }
        if sc.turn_complete {
            if !said.is_empty() {
                tracing::info!("assistant: {}", said.trim());
                if !turn.tools_called
                    && !turn.nudged
                    && !turn.notice
                    && jarvis_core::prompt::claims_action_done(said)
                {
                    turn.nudged = true;
                    nudge = true;
                }
                said.clear();
            }
            if *pending_tools == 0 && !nudge {
                params.levels.set_busy(false);
            }
            emit(AppEvent::TurnComplete);
            if *pending_tools == 0 {
                emit(AppEvent::State(AssistantState::Idle));
            }
        }
    }

    if let Some(tc) = msg.tool_call.filter(|tc| !tc.function_calls.is_empty()) {
        turn.tools_called = true;
        params.levels.set_busy(true);
        *pending_tools += tc.function_calls.len();
        emit(AppEvent::State(AssistantState::Working));
        let tools = params.tools.clone();
        let tx = tool_tx.clone();
        let emit = emit.clone();
        // Run the calls of this message concurrently, then answer them in one toolResponse.
        tokio::spawn(async move {
            let runs = tc.function_calls.into_iter().map(|call| {
                let (tools, emit) = (tools.clone(), emit.clone());
                async move {
                    let card = ToolCard {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        summary: ToolRegistry::summarize(&call.name, &call.args),
                        ok: None,
                        result: String::new(),
                        data: None,
                    };
                    emit(AppEvent::Tool(card.clone()));
                    tracing::info!("tool call {} {}", call.name, call.args);
                    let response = tools.call(&call.name, &call.args).await;
                    tracing::info!("tool result {} {}", call.name, clip(&response.to_string(), 600));
                    let ok = response["ok"].as_bool().unwrap_or(true);
                    emit(AppEvent::Tool(ToolCard {
                        ok: Some(ok),
                        result: describe_result(&response),
                        data: crate::ui::cards::has_card(&call.name).then(|| response.clone()),
                        ..card
                    }));
                    FunctionResponse {
                        id: call.id,
                        name: call.name,
                        response,
                    }
                }
            });
            let batch = futures_util::future::join_all(runs).await;
            let _ = tx.send(batch).await;
        });
    }

    if let Some(c) = msg.tool_call_cancellation {
        tracing::info!("tool calls cancelled: {:?}", c.ids);
    }
    if let Some(g) = msg.go_away {
        tracing::warn!("server goAway, time left {:?}", g.time_left);
    }
    if let Some(err) = msg.error {
        emit(AppEvent::Transcript {
            role: Role::Error,
            text: format!("Gemini error: {err}"),
        });
        emit(AppEvent::TurnComplete);
    }    nudge
}

/// Shorten long text for the log (tool results can be several KB).
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}… ({} chars)", s.chars().count())
    }
}

fn describe_result(v: &serde_json::Value) -> String {
    if let Some(n) = v["scheduled_in_seconds"].as_u64() {
        return format!("ตั้งเวลาแล้ว อีก {n} วินาที");
    }
    if let Some(e) = v["error"].as_str() {
        return e.to_string();
    }
    if v["needs_confirmation"].as_bool() == Some(true) {
        return "รอผู้ใช้ยืนยัน".into();
    }
    if let Some(results) = v["results"].as_array() {
        return results
            .iter()
            .map(|r| {
                let id = r["entity_id"].as_str().unwrap_or("?");
                let st = r["state"].as_str().or(r["error"].as_str()).unwrap_or("?");
                let d = r["detail"].as_str().unwrap_or("");
                if d.is_empty() { format!("{id}: {st}") } else { format!("{id}: {st} ({d})") }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(n) = v["count"].as_u64() {
        return format!("{n} รายการ");
    }
    if let Some(s) = v["speech"].as_str() {
        return s.to_string();
    }
    if let Some(s) = v["now"].as_str() {
        return s.to_string();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_uses_settings() {
        let mut cfg = Config::default();
        cfg.voice.model = "gemini-4-live".into();
        cfg.voice.voice_name = "Kore".into();
        let s = build_setup(&cfg, "hi".into(), vec![]);
        let v: serde_json::Value =
            serde_json::from_str(&ClientMessage::Setup(s).to_json()).unwrap();
        assert_eq!(v["setup"]["model"], "models/gemini-4-live");
        assert_eq!(
            v["setup"]["generationConfig"]["speechConfig"]["languageCode"],
            "th-TH"
        );
        assert_eq!(
            v["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"],
            600
        );
    }

    #[test]
    fn redacts_key() {
        assert_eq!(redact("bad url ?key=SECRET", "SECRET"), "bad url ?key=***");
    }
}
