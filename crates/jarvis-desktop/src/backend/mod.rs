//! Background orchestrator: owns the settings, the speaker and the live session,
//! and answers commands from the GUI.

pub mod mic_pump;
pub mod session;

use crate::audio::engine::AudioEngine;
use crate::audio::levels::Levels;
use crate::audio::playback::Player;
use crate::audio::test_run;
use crate::config_store;
use crate::messages::{AppCommand, AppEvent, HaEntityRow, Role, Service};
use crate::tools::ToolRegistry;
use crate::tools::home_assistant::HaClient;
use jarvis_core::config::{Config, Secrets};
use jarvis_core::prompt::build_system_prompt;
use mic_pump::{EndReason, MicPump};
use session::{Emit, SessionInput, SessionParams};
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct Backend {
    cfg: Config,
    secrets: Secrets,
    levels: Arc<Levels>,
    engine: Option<Arc<AudioEngine>>,
    emit: Emit,
    session: Option<mpsc::Sender<SessionInput>>,
    /// Streams the mic into the session while listening.
    pump: Option<MicPump>,
    /// Local wake-word listener (runs while enabled and a mic is present).
    wake: Option<crate::wake::WakeListener>,
    wake_tx: mpsc::UnboundedSender<f32>,
    /// MCP connections, kept across sessions; rebuilt when MCP settings change.
    mcp: Option<(String, Arc<crate::tools::mcp::McpHub>)>,
    /// Signals the orchestrator that the session task ended.
    ended_tx: mpsc::UnboundedSender<()>,
}

impl Backend {
    pub async fn run(
        cfg: Config,
        secrets: Secrets,
        levels: Arc<Levels>,
        emit: Emit,
        mut commands: mpsc::UnboundedReceiver<AppCommand>,
    ) {
        let (ended_tx, mut ended_rx) = mpsc::unbounded_channel();
        let (wake_tx, mut wake_rx) = mpsc::unbounded_channel::<f32>();
        let mut me = Self {
            cfg,
            secrets,
            levels,
            engine: None,
            emit,
            session: None,
            pump: None,
            wake: None,
            wake_tx,
            mcp: None,
            ended_tx,
        };
        me.start_audio().await;
        me.start_wake();
        loop {
            tokio::select! {
                cmd = commands.recv() => match cmd {
                    Some(cmd) => me.handle(cmd).await,
                    None => break,
                },
                Some(()) = ended_rx.recv() => {
                    me.session = None;
                }
                Some(score) = wake_rx.recv() => me.on_wake(score).await,
            }
        }
    }

    fn player(&self) -> Option<Player> {
        self.engine.as_ref().and_then(|e| e.player())
    }

    /// (Re)open speaker + microphone + echo/noise front-end from the audio settings.
    async fn start_audio(&mut self) {
        // Close the old devices first so the new streams can open them.
        self.engine = None;
        let audio = self.cfg.audio.clone();
        let levels = self.levels.clone();
        let started =
            tokio::task::spawn_blocking(move || AudioEngine::start(&audio, levels)).await;
        let (engine, warnings) = match started {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("audio engine panicked: {e}");
                return;
            }
        };
        let speaker_err = warnings.iter().find(|w| w.starts_with("ลำโพง"));
        let mic_err = warnings.iter().find(|w| !w.starts_with("ลำโพง"));
        (self.emit)(AppEvent::Status {
            service: Service::Speaker,
            ok: speaker_err.is_none(),
            message: speaker_err.cloned().unwrap_or_else(|| "พร้อม".into()),
        });
        let a = &self.cfg.audio;
        (self.emit)(AppEvent::Status {
            service: Service::Microphone,
            ok: mic_err.is_none(),
            message: mic_err.cloned().unwrap_or_else(|| {
                format!(
                    "พร้อม · AEC {} · NS {} · AGC {}",
                    if a.aec { "เปิด" } else { "ปิด" },
                    a.noise_suppression,
                    if a.agc { "เปิด" } else { "ปิด" }
                )
            }),
        });
        if let Some(p) = engine.player() {
            p.set_gain(self.cfg.voice.output_gain);
        }
        self.engine = Some(Arc::new(engine));
    }

    async fn handle(&mut self, cmd: AppCommand) {
        match cmd {
            AppCommand::SendText(text) => {
                if self.session.as_ref().is_none_or(|s| s.is_closed()) {
                    self.start_session().await;
                }
                if let Some(s) = &self.session {
                    let _ = s.send(SessionInput::Text(text)).await;
                }
            }
            AppCommand::Connect => {
                if self.session.as_ref().is_none_or(|s| s.is_closed()) {
                    self.start_session().await;
                }
            }
            AppCommand::Disconnect => self.stop_session().await,
            AppCommand::SetListening(on) => {
                let secs = self.cfg.voice.listen_timeout_secs;
                self.set_listening(on, secs).await
            }
            AppCommand::StopSpeaking => {
                if let Some(p) = &self.player() {
                    p.clear();
                }
            }
            AppCommand::ApplySettings { config, secrets } => {
                let res = tokio::task::spawn_blocking({
                    let (c, s, old) = (config.clone(), secrets.clone(), self.cfg.clone());
                    move || -> anyhow::Result<()> {
                        config_store::save_config(&c)?;
                        config_store::save_secrets(&s, &c, &old)?;
                        Ok(())
                    }
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| format!("{e:#}")));
                if res.is_ok() {
                    let audio_changed = config.audio != self.cfg.audio;
                    let wake_changed = config.wake != self.cfg.wake;
                    self.cfg = config;
                    self.secrets = secrets;
                    // New settings take effect on the next session.
                    self.stop_session().await;
                    if audio_changed {
                        self.start_audio().await;
                    } else if let Some(p) = &self.player() {
                        p.set_gain(self.cfg.voice.output_gain);
                    }
                    if audio_changed || wake_changed {
                        self.start_wake();
                    }
                }
                (self.emit)(AppEvent::SettingsSaved(res));
            }
            AppCommand::TestGemini { api_key, model } => {
                let emit = self.emit.clone();
                let mut cfg = self.cfg.clone();
                cfg.voice.model = model;
                tokio::spawn(async move {
                    let setup = session::build_setup(&cfg, "Reply OK.".into(), vec![]);
                    let res = match session::connect(&api_key, setup).await {
                        Ok(mut ws) => {
                            let _ = ws.close(None).await;
                            Ok(format!("เชื่อมต่อ {} สำเร็จ", cfg.voice.model))
                        }
                        Err(e) => Err(format!("{e:#}")),
                    };
                    emit(AppEvent::GeminiTest(res));
                });
            }
            AppCommand::McpProbe { server, secret } => {
                let emit = self.emit.clone();
                tokio::spawn(async move {
                    let res = crate::tools::mcp::probe(&server, &secret)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    emit(AppEvent::McpProbe { name: server.name, result: res });
                });
            }
            AppCommand::TestHomeAssistant { url, token } => {
                let emit = self.emit.clone();
                tokio::spawn(async move {
                    emit(AppEvent::HaTest(test_ha(&url, &token).await));
                });
            }
            AppCommand::AudioTest => {
                let emit = self.emit.clone();
                let Some(engine) = self.engine.clone() else {
                    emit(AppEvent::AudioTest(Err("ระบบเสียงยังไม่พร้อม".into())));
                    return;
                };
                let dir = config_store::data_dir().join("audio-test");
                tokio::task::spawn_blocking(move || {
                    let res = test_run::run(&engine, &dir).map_err(|e| format!("{e:#}"));
                    if let Ok(r) = &res {
                        tracing::info!(
                            "audio test: noise raw {:.1} / clean {:.1} dBFS, echo raw {:.1} / clean {:.1} dBFS, ERLE {:.1} dB — {}",
                            r.noise_raw_db, r.noise_clean_db, r.echo_raw_db, r.echo_clean_db, r.erle_db, r.note
                        );
                    }
                    emit(AppEvent::AudioTest(res));
                });
            }
            AppCommand::PlayRecording { clean } => {
                let path = config_store::data_dir()
                    .join("audio-test")
                    .join(if clean { "clean.wav" } else { "raw.wav" });
                match (self.player(), test_run::read_wav(&path)) {
                    (Some(p), Ok((samples, rate))) => {
                        p.clear();
                        p.push_f32(&samples, rate);
                    }
                    (_, Err(e)) => (self.emit)(AppEvent::AudioTest(Err(format!("{e:#}")))),
                    (None, _) => {}
                }
            }
            AppCommand::TestSpeaker => match &self.player() {
                Some(p) => p.play_test_tone(),
                None => (self.emit)(AppEvent::Status {
                    service: Service::Speaker,
                    ok: false,
                    message: "ไม่พบลำโพง".into(),
                }),
            },
        }
    }

    fn listening(&self) -> bool {
        self.pump.as_ref().is_some_and(|p| p.is_running())
    }

    /// (Re)start the wake-word listener from the current settings.
    fn start_wake(&mut self) {
        self.wake = None;
        let w = &self.cfg.wake;
        if !w.enabled {
            return;
        }
        let Some(engine) = self.engine.clone().filter(|e| e.mic_ok()) else {
            return;
        };
        match crate::wake::OpenWakeWord::new(&w.keyword, w.threshold) {
            Ok(model) => {
                let tx = self.wake_tx.clone();
                self.wake = Some(crate::wake::WakeListener::start(
                    Box::new(model),
                    engine.subscribe(),
                    self.levels.clone(),
                    move |p| {
                        let _ = tx.send(p);
                    },
                ));
                tracing::info!("wake word listener on: {} (threshold {:.2})", w.keyword, w.threshold);
            }
            Err(e) => (self.emit)(AppEvent::Transcript {
                role: Role::Error,
                text: format!("{e:#}"),
            }),
        }
    }

    /// Wake word heard: start a hands-free turn, or stop the assistant talking.
    async fn on_wake(&mut self, score: f32) {
        tracing::debug!("on_wake score {score:.2}, listening={}", self.listening());
        (self.emit)(AppEvent::Woke);
        if self.listening() {
            // Already in a conversation: the name works as "stop talking", and the
            // chime confirms it was heard (otherwise the user keeps repeating it).
            if let Some(p) = self.player() {
                p.clear();
                if self.cfg.wake.chime {
                    p.play_wake_chime();
                }
            }
            return;
        }
        if self.cfg.wake.chime {
            if let Some(p) = self.player() {
                p.play_wake_chime();
            }
        }
        // Hands-free turns end after a short silence (not the long button timeout).
        let secs = self.cfg.voice.idle_close_secs.max(4);
        self.set_listening(true, secs).await;
    }

    async fn set_listening(&mut self, on: bool, timeout_secs: u32) {
        if !on {
            if let Some(p) = self.pump.take() {
                p.stop();
            }
            return;
        }
        if self.listening() {
            return;
        }
        let Some(engine) = self.engine.clone().filter(|e| e.mic_ok()) else {
            (self.emit)(AppEvent::Transcript {
                role: Role::Error,
                text: "ไม่มีไมค์ให้ใช้ (ดู ตั้งค่า → เสียง / ไมค์)".into(),
            });
            (self.emit)(AppEvent::TurnComplete);
            (self.emit)(AppEvent::Listening(false));
            return;
        };
        if self.session.as_ref().is_none_or(|s| s.is_closed()) {
            self.start_session().await;
        }
        let Some(session) = self.session.clone() else {
            (self.emit)(AppEvent::Listening(false));
            return;
        };
        let emit = self.emit.clone();
        let secs = timeout_secs;
        let timeout = (secs > 0).then(|| std::time::Duration::from_secs(secs as u64));
        // Barge-in: anything the assistant is still saying keeps playing until the
        // server's VAD hears the user and sends `interrupted`.
        self.pump = Some(MicPump::start(
            engine.subscribe(),
            session,
            self.levels.clone(),
            timeout,
            move |reason| {
                tracing::info!("listening ended: {reason:?}");
                emit(AppEvent::Listening(false));
                if reason == EndReason::Timeout {
                    emit(AppEvent::Transcript {
                        role: Role::Info,
                        text: format!("หยุดฟังอัตโนมัติ (เงียบเกิน {secs} วินาที)"),
                    });
                    emit(AppEvent::TurnComplete);
                }
            },
        ));
        tracing::info!("listening started");
        (self.emit)(AppEvent::Listening(true));
    }

    /// Connect MCP servers once and reuse them until their settings change.
    async fn ensure_mcp(&mut self) -> Option<Arc<crate::tools::mcp::McpHub>> {
        let wanted: Vec<_> = self
            .cfg
            .mcp
            .iter()
            .filter(|s| s.enabled && !s.allowed_tools.is_empty())
            .collect();
        if wanted.is_empty() {
            if let Some((_, old)) = self.mcp.take() {
                if let Ok(h) = Arc::try_unwrap(old) {
                    h.shutdown().await;
                }
            }
            return None;
        }
        // Fingerprint of everything that affects the connections.
        let key = format!("{:?}{:?}", self.cfg.mcp, self.secrets.mcp);
        if let Some((k, hub)) = &self.mcp {
            if *k == key {
                return Some(hub.clone());
            }
        }
        if let Some((_, old)) = self.mcp.take() {
            if let Ok(h) = Arc::try_unwrap(old) {
                h.shutdown().await;
            }
        }
        let (hub, status) =
            crate::tools::mcp::McpHub::connect(&self.cfg.mcp, &self.secrets.mcp).await;
        let failed: Vec<String> = status
            .iter()
            .filter(|(_, ok, _)| !ok)
            .map(|(n, _, m)| format!("{n}: {m}"))
            .collect();
        (self.emit)(AppEvent::Status {
            service: Service::Mcp,
            ok: failed.is_empty(),
            message: if failed.is_empty() {
                format!("{} tools จาก {} server", hub.tool_count(), status.len())
            } else {
                failed.join(" · ")
            },
        });
        let hub = Arc::new(hub);
        self.mcp = Some((key, hub.clone()));
        Some(hub)
    }

    async fn stop_session(&mut self) {
        if let Some(p) = self.pump.take() {
            p.stop();
        }
        if let Some(s) = self.session.take() {
            let _ = s.send(SessionInput::Close).await;
        }
    }

    /// Open a session. Returns at once: the house snapshot, prompt and WebSocket are
    /// prepared in the background while early mic audio waits in the channel, so the
    /// words right after the wake word are not lost.
    async fn start_session(&mut self) {
        let cfg = Arc::new(self.cfg.clone());
        let emit = self.emit.clone();
        let mcp = self.ensure_mcp().await;
        let ha_token = self.secrets.ha_token.clone();
        let api_key = self.secrets.gemini_api_key.clone();
        // Room for ~6 s of mic audio while the WebSocket is still connecting.
        let (tx, rx) = mpsc::channel(160);
        self.session = Some(tx);
        let player = self.player();
        let ended = self.ended_tx.clone();
        let levels = self.levels.clone();
        tokio::spawn(async move {
            // Learn the house first so the model knows every room and device.
            let mut home = None;
            let mut ha_client = None;
            let mut area_of = Default::default();
            if cfg.home_assistant.enabled {
                match HaClient::new(&cfg.home_assistant.url, &ha_token) {
                    Ok(client) => match client.snapshot().await {
                        Ok((snap, areas)) => {
                            let snap = snap.filtered(&cfg.home_assistant);
                            emit(AppEvent::Status {
                                service: Service::HomeAssistant,
                                ok: true,
                                message: format!(
                                    "{} อุปกรณ์ใน {} ห้อง",
                                    snap.entity_count(),
                                    snap.areas.len()
                                ),
                            });
                            home = Some(snap);
                            area_of = areas;
                            ha_client = Some(client);
                        }
                        Err(e) => {
                            emit(AppEvent::Status {
                                service: Service::HomeAssistant,
                                ok: false,
                                message: format!("{e:#}"),
                            });
                            // Keep the tools: HA may come back during the session.
                            ha_client = Some(client);
                            home = Some(Default::default());
                        }
                    },
                    Err(e) => emit(AppEvent::Status {
                        service: Service::HomeAssistant,
                        ok: false,
                        message: format!("{e:#}"),
                    }),
                }
            }
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M (%A)").to_string();
            let system_prompt = build_system_prompt(&cfg, home.as_ref(), &now);
            // Thai text is roughly 1 token per 2-3 chars; log a rough figure to watch quota.
            tracing::info!(
                "system prompt: {} chars (~{} tokens)",
                system_prompt.chars().count(),
                system_prompt.chars().count() / 2
            );
            let tools = Arc::new(ToolRegistry::new(cfg.clone(), ha_client, area_of, mcp));
            let params = SessionParams {
                cfg,
                levels,
                api_key,
                system_prompt,
                tools,
            };
            if let Err(e) = session::run(params, rx, player, emit.clone()).await {
                emit(AppEvent::Transcript {
                    role: Role::Error,
                    text: format!("{e:#}"),
                });
                emit(AppEvent::TurnComplete);
            }
            let _ = ended.send(());
        });
    }
}

async fn test_ha(url: &str, token: &str) -> Result<(String, Vec<HaEntityRow>), String> {
    let client = HaClient::new(url, token).map_err(|e| format!("{e:#}"))?;
    client.ping().await.map_err(|e| format!("{e:#}"))?;
    let (snap, _) = client.snapshot().await.map_err(|e| format!("{e:#}"))?;
    let mut rows = Vec::new();
    for a in &snap.areas {
        for e in &a.entities {
            rows.push(HaEntityRow {
                area: a.name.clone(),
                entity_id: e.entity_id.clone(),
                name: e.name.clone(),
            });
        }
    }
    for e in &snap.unassigned {
        rows.push(HaEntityRow {
            area: String::new(),
            entity_id: e.entity_id.clone(),
            name: e.name.clone(),
        });
    }
    Ok((
        format!(
            "เชื่อมต่อได้: {} entity, {} ห้อง",
            snap.entity_count(),
            snap.areas.len()
        ),
        rows,
    ))
}
