//! Background orchestrator: owns the settings, the speaker and the live session,
//! and answers commands from the GUI.

pub mod home_monitor;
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
    /// Background Home Assistant watcher (HUD telemetry + alerts) and what it learned.
    monitor: Option<tokio::task::JoinHandle<()>>,
    shared: Arc<home_monitor::Shared>,
    /// Timers/reminders; outlive sessions.
    timers: crate::tools::timers::TimerHub,
    notice_tx: mpsc::UnboundedSender<crate::tools::timers::Notice>,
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
        let (notice_tx, mut notice_rx) = mpsc::unbounded_channel();
        let timers = crate::tools::timers::TimerHub::new(notice_tx.clone(), emit.clone());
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
            monitor: None,
            shared: Arc::default(),
            timers,
            notice_tx,
        };
        me.start_audio().await;
        me.start_wake();
        me.start_monitor();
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
                Some(notice) = notice_rx.recv() => me.on_notice(notice).await,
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
                    self.start_monitor();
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

    /// (Re)start the background Home Assistant watcher with the current settings.
    fn start_monitor(&mut self) {
        if let Some(m) = self.monitor.take() {
            m.abort();
        }
        *self.shared.energy.lock().unwrap() = None;
        if self.cfg.home_assistant.enabled && !self.secrets.ha_token.trim().is_empty() {
            self.monitor = Some(home_monitor::spawn(
                Arc::new(self.cfg.clone()),
                self.secrets.ha_token.clone(),
                self.emit.clone(),
                self.shared.clone(),
                self.notice_tx.clone(),
            ));
        }
    }

    /// The app has something to tell the user unprompted: a timer is due or the house
    /// needs attention. Shown on screen; spoken through a session when allowed.
    async fn on_notice(&mut self, notice: crate::tools::timers::Notice) {
        use crate::tools::timers::Notice;
        let (text, speak) = match &notice {
            Notice::Timer(label) => (format!("ครบเวลาแล้ว: {label}"), true),
            Notice::Alert(text) => (text.clone(), self.cfg.alerts.speak),
        };
        tracing::info!("notice (speak={speak}): {text}");
        (self.emit)(AppEvent::Alert(text.clone()));
        if let Some(p) = self.player() {
            p.play_wake_chime();
        }
        if !speak || self.secrets.gemini_api_key.trim().is_empty() {
            return;
        }
        if self.session.as_ref().is_none_or(|s| s.is_closed()) {
            self.start_session().await;
        }
        if let Some(s) = &self.session {
            let say = match &notice {
                Notice::Timer(label) => format!("ตัวจับเวลา \"{label}\" ครบเวลาแล้ว บอกผู้ใช้สั้นๆ"),
                Notice::Alert(t) => format!("{t} บอกผู้ใช้สั้นๆ"),
            };
            let _ = s.send(SessionInput::Notice(say)).await;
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
        let known_energy = self.shared.energy.lock().unwrap().clone();
        let timers = self.timers.clone();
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
            // Whole-house meters + tariff, taken from the user's dashboard when possible.
            let energy = match (&ha_client, known_energy) {
                // Already found by the background monitor: no extra round trips.
                (Some(_), Some(known)) => Some(known),
                (Some(c), None) => {
                    let e = crate::tools::energy::EnergySetup::discover(c, &cfg.home_assistant.main_energy_entity).await;
                    match &e {
                        Some(s) => tracing::info!(
                            "energy setup from {}: {} power meters, {} energy meters, {} tiers",
                            s.source, s.power.len(), s.month.len(), s.tiers.len()
                        ),
                        None => tracing::info!("energy setup: none found"),
                    }
                    e
                }
                (None, _) => None,
            };
            let tools = Arc::new(
                ToolRegistry::new(cfg.clone(), ha_client, area_of, mcp)
                    .with_energy(energy)
                    .with_timers(timers)
                    .with_search(&api_key),
            );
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

#[cfg(test)]
mod live_tests {
    use super::*;
    use std::sync::Mutex;

    /// Real end-to-end check with the saved settings (Gemini + Home Assistant), typed
    /// instead of spoken: `cargo test -p jarvis-desktop live_voice_features -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_voice_features() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let cfg = config_store::load_config();
        let secrets = config_store::load_secrets(&cfg);
        if secrets.gemini_api_key.trim().is_empty() || secrets.ha_token.trim().is_empty() {
            println!("no saved keys; skipped");
            return;
        }
        let _ = tracing_subscriber::fmt().with_env_filter("warn").try_init();
        let mut cfg = cfg;
        if let Ok(m) = std::env::var("JARVIS_LIVE_MODEL") {
            cfg.voice.model = m;
        }
        // JARVIS_LIVE_SEARCH=1 turns Google Search on for this test only.
        if std::env::var("JARVIS_LIVE_SEARCH").is_ok() {
            cfg.tools.google_search = true;
        }
        let cfg = Arc::new(cfg);
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let emit: Emit = {
            let (log, turns) = (log.clone(), turns.clone());
            Arc::new(move |e: AppEvent| match e {
                AppEvent::Transcript { role, text } => log.lock().unwrap().push(format!("{role:?}: {text}")),
                AppEvent::Tool(c) if c.ok.is_none() => log.lock().unwrap().push(format!("START {}", c.name)),
                AppEvent::Tool(c) if c.ok.is_some() && c.data.is_some() => {
                    let d = c.data.as_ref().unwrap();
                    let extra = if c.name == "web_search" {
                        format!(" grounded={} sources={} answer={}", d["grounded"], d["sources"].as_array().map_or(0, Vec::len), d["answer"].as_str().unwrap_or(d["error"].as_str().unwrap_or("")))
                    } else {
                        String::new()
                    };
                    log.lock().unwrap().push(format!("TOOL {} ok={:?} [card]{extra}", c.name, c.ok));
                }
                AppEvent::Tool(c) if c.ok.is_some() => {
                    let r: String = c.result.chars().take(260).collect();
                    log.lock().unwrap().push(format!("TOOL {} {} ok={:?} -> {r}", c.name, c.summary, c.ok));
                }
                AppEvent::Timers(t) => log.lock().unwrap().push(format!("TIMERS {}", t.len())),
                AppEvent::TurnComplete => {
                    turns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                _ => {}
            })
        };
        let ha = HaClient::new(&cfg.home_assistant.url, &secrets.ha_token).unwrap();
        let (snap, areas) = ha.snapshot().await.unwrap();
        let home = snap.filtered(&cfg.home_assistant);
        let energy = crate::tools::energy::EnergySetup::discover(&ha, "").await;
        let (ntx, mut nrx) = mpsc::unbounded_channel();
        let timers = crate::tools::timers::TimerHub::new(ntx, emit.clone());
        let tools = Arc::new(
            ToolRegistry::new(cfg.clone(), Some(ha), areas, None)
                .with_energy(energy)
                .with_timers(timers)
                .with_search(&secrets.gemini_api_key),
        );
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M (%A)").to_string();
        let params = SessionParams {
            cfg: cfg.clone(),
            levels: Arc::new(Levels::default()),
            api_key: secrets.gemini_api_key.clone(),
            system_prompt: build_system_prompt(&cfg, Some(&home), &now),
            tools,
        };
        let (tx, rx) = mpsc::channel(16);
        let task = tokio::spawn(session::run(params, rx, None, emit.clone()));
        // An answer is complete when the assistant has spoken since the question and
        // nothing new has arrived for 3 s.
        let wait_turn = |_n: usize| {
            let log = log.clone();
            async move {
                let start = log.lock().unwrap().len();
                let mut last = (start, std::time::Instant::now());
                for _ in 0..600 {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    let (len, spoke) = {
                        let l = log.lock().unwrap();
                        let started = l[start..].iter().filter(|x| x.starts_with("START")).count();
                        let done = l[start..].iter().filter(|x| x.starts_with("TOOL")).count();
                        // Done = spoke after the last tool result, nothing still running.
                        let last_tool = l[start..].iter().rposition(|x| x.starts_with("TOOL"));
                        let spoke_after = match last_tool {
                            Some(i) => l[start + i..].iter().any(|x| x.starts_with("Assistant")),
                            None => l[start..].iter().any(|x| x.starts_with("Assistant")),
                        };
                        (l.len(), spoke_after && done >= started)
                    };
                    if len != last.0 {
                        last = (len, std::time::Instant::now());
                    } else if spoke && last.1.elapsed().as_secs() >= 3 {
                        return;
                    }
                }
            }
        };
        let mut done = 0;
        let questions: Vec<String> = match std::env::var("JARVIS_LIVE_QUESTIONS") {
            Ok(q) => q.split('|').map(str::to_string).collect(),
            Err(_) => vec![
                "รอบบิลนี้ค่าไฟประมาณเท่าไหร่ แล้วสิ้นรอบจะประมาณเท่าไหร่".into(),
                "ตอนนี้บ้านใช้ไฟเท่าไหร่ อะไรกินไฟอยู่".into(),
                "อีก 5 วินาทีเตือนฉันว่าทดสอบระบบ".into(),
            ],
        };
        for q in questions.iter().map(String::as_str) {
            log.lock().unwrap().push(format!("---- ASK: {q}"));
            tx.send(SessionInput::Text(q.into())).await.unwrap();
            done += 1;
            wait_turn(done).await;
        }
        // The timer fires by itself and the app has the assistant announce it.
        let expects_timer = questions.iter().any(|q| q.contains("เตือน"));
        if !expects_timer {
            // no timer asked for
        } else if let Ok(Some(crate::tools::timers::Notice::Timer(label))) =
            tokio::time::timeout(std::time::Duration::from_secs(15), nrx.recv()).await
        {
            log.lock().unwrap().push(format!("---- TIMER FIRED: {label}"));
            tx.send(SessionInput::Notice(format!("ตัวจับเวลา \"{label}\" ครบเวลาแล้ว บอกผู้ใช้สั้นๆ"))).await.unwrap();
            wait_turn(done + 1).await;
        } else {
            log.lock().unwrap().push("---- TIMER DID NOT FIRE".into());
        }
        let _ = tx.send(SessionInput::Close).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), task).await;
        // Join the streamed chunks of each answer into one line.
        let mut out: Vec<String> = Vec::new();
        for l in log.lock().unwrap().iter() {
            match (out.last_mut(), l.strip_prefix("Assistant: ")) {
                (Some(prev), Some(more)) if prev.starts_with("Assistant: ") => prev.push_str(more),
                _ => out.push(l.clone()),
            }
        }
        for l in out {
            println!("{l}");
        }
    }
}

#[cfg(test)]
mod live_search_probe {
    /// Does this API key get Google Search grounding through the plain (non-live)
    /// generateContent API? `cargo test -p jarvis-desktop live_search_probe -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_search_probe() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let cfg = crate::config_store::load_config();
        let key = crate::config_store::load_secrets(&cfg).gemini_api_key;
        let http = reqwest::Client::new();
        let list: serde_json::Value = http
            .get("https://generativelanguage.googleapis.com/v1beta/models?pageSize=200")
            .header("x-goog-api-key", &key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let names: Vec<String> = list["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["supportedGenerationMethods"].as_array().is_some_and(|a| a.iter().any(|x| x == "generateContent")))
            .filter_map(|m| m["name"].as_str().map(|n| n.trim_start_matches("models/").to_string()))
            .filter(|n| n.contains("flash") && !n.contains("image") && !n.contains("tts") && !n.contains("audio"))
            .collect();
        println!("flash models: {names:?}");
        let with_search = std::env::var("PROBE_NO_SEARCH").is_err();
        for model in names.iter().map(String::as_str) {
            let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
            let body = serde_json::json!({
                "contents": [{"parts": [{"text": "ผลฟุตบอลพรีเมียร์ลีกล่าสุด 3 คู่ ตอบสั้นๆ"}]}],
                "tools": if with_search { serde_json::json!([{"google_search": {}}]) } else { serde_json::json!([]) }
            });
            let t = std::time::Instant::now();
            let r = http.post(&url).header("x-goog-api-key", &key).json(&body).send().await.unwrap();
            let status = r.status();
            let v: serde_json::Value = r.json().await.unwrap_or_default();
            let text = v["candidates"][0]["content"]["parts"][0]["text"].as_str().unwrap_or("");
            let sources = v["candidates"][0]["groundingMetadata"]["groundingChunks"].as_array().map_or(0, Vec::len);
            let err = v["error"]["message"].as_str().unwrap_or("");
            println!(
                "{model}: HTTP {status} in {} ms, {sources} sources | {} | {}",
                t.elapsed().as_millis(),
                text.chars().take(160).collect::<String>().replace('\n', " "),
                err.chars().take(120).collect::<String>()
            );
        }
    }
}
