//! The eframe application: HUD, settings and first-run wizard.

mod hotkey;
mod hud;
mod settings;
pub mod theme;
mod wizard;

use crate::audio::levels::Levels;
use crate::audio::test_run::AudioTestReport;
use std::sync::Arc;
use crate::messages::{AppCommand, AppEvent, HaEntityRow, Role, Service, ToolCard};
use jarvis_core::AssistantState;
use jarvis_core::config::{Config, Secrets};
use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone)]
pub enum ChatItem {
    Message { role: Role, text: String, open: bool },
    Tool(ToolCard),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Hud,
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestState {
    Idle,
    Running,
    Done(Result<String, String>),
}

pub struct JarvisApp {
    cmd: UnboundedSender<AppCommand>,
    events: Receiver<AppEvent>,
    levels: Arc<Levels>,

    /// Last saved settings and the copy being edited.
    saved_cfg: Config,
    saved_secrets: Secrets,
    draft_cfg: Config,
    draft_secrets: Secrets,
    save_state: TestState,

    page: Page,
    settings_tab: settings::Tab,
    wizard_step: Option<usize>,

    state: AssistantState,
    status: HashMap<Service, (bool, String)>,
    chat: Vec<ChatItem>,
    input: String,

    show_gemini_key: bool,
    show_ha_token: bool,
    gemini_test: TestState,
    ha_test: TestState,
    ha_entities: Vec<HaEntityRow>,
    ha_filter: String,
    new_alias: (String, String),
    new_app: (String, String),
    new_power: (String, String),
    /// MCP tab: last probe result per server, servers being probed, import box.
    mcp_probe: HashMap<String, Result<Vec<(String, String)>, String>>,
    mcp_probing: std::collections::HashSet<String>,
    mcp_import: String,
    mcp_import_msg: Option<Result<String, String>>,
    mcp_new_kv: HashMap<String, (String, String)>,
    audio_test: Option<Result<AudioTestReport, String>>,
    /// Mic is streaming to the assistant (mirrors the backend).
    pub(crate) listening: bool,
    /// When the wake word was last heard (for a short HUD flash).
    pub(crate) woke_at: Option<std::time::Instant>,
    ptt_down: bool,
    hotkey: hotkey::HotkeyState,
    audio_test_running: bool,
    /// Cached device names for the audio tab (inputs, outputs).
    devices: Option<(Vec<String>, Vec<String>)>,
}

impl JarvisApp {
    pub fn new(
        config: Config,
        secrets: Secrets,
        levels: Arc<Levels>,
        cmd: UnboundedSender<AppCommand>,
        events: Receiver<AppEvent>,
    ) -> Self {
        let status = HashMap::new();
        let wizard_step = (!config.setup_done).then_some(0);
        let mut hotkey = hotkey::HotkeyState::default();
        hotkey.init(cmd.clone(), &config.general.hotkey);
        Self {
            cmd,
            events,
            levels,
            draft_cfg: config.clone(),
            draft_secrets: secrets.clone(),
            saved_cfg: config,
            saved_secrets: secrets,
            save_state: TestState::Idle,
            page: Page::Hud,
            settings_tab: settings::Tab::General,
            wizard_step,
            state: AssistantState::Offline,
            status,
            chat: vec![ChatItem::Message {
                role: Role::Info,
                text: "พิมพ์คำสั่งด้านล่าง เช่น \"เปิดไฟห้องนอน\" หรือ \"มีไฟดวงไหนเปิดอยู่บ้าง\"".into(),
                open: false,
            }],
            input: String::new(),
            show_gemini_key: false,
            show_ha_token: false,
            gemini_test: TestState::Idle,
            ha_test: TestState::Idle,
            ha_entities: Vec::new(),
            ha_filter: String::new(),
            new_alias: Default::default(),
            new_app: Default::default(),
            new_power: Default::default(),
            mcp_probe: HashMap::new(),
            mcp_probing: Default::default(),
            mcp_import: String::new(),
            mcp_import_msg: None,
            mcp_new_kv: HashMap::new(),
            audio_test: None,
            listening: false,
            woke_at: None,
            ptt_down: false,
            hotkey,
            audio_test_running: false,
            devices: None,
        }
    }

    fn send(&self, c: AppCommand) {
        let _ = self.cmd.send(c);
    }

    fn settings_dirty(&self) -> bool {
        self.draft_cfg != self.saved_cfg || self.draft_secrets != self.saved_secrets
    }

    fn apply_settings(&mut self) {
        if let Err(e) = hotkey::validate(&self.draft_cfg.general.hotkey) {
            self.save_state = TestState::Done(Err(e));
            return;
        }
        self.save_state = TestState::Running;
        self.send(AppCommand::ApplySettings {
            config: self.draft_cfg.clone(),
            secrets: self.draft_secrets.clone(),
        });
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                AppEvent::State(s) => self.state = s,
                AppEvent::Transcript { role, text } => self.push_text(role, &text),
                AppEvent::Woke => self.woke_at = Some(std::time::Instant::now()),
                AppEvent::Listening(on) => {
                    self.listening = on;
                    self.hotkey.set_listening(on);
                    if !on {
                        self.ptt_down = false;
                    }
                }
                AppEvent::TurnComplete => {
                    for item in self.chat.iter_mut() {
                        if let ChatItem::Message { open, .. } = item {
                            *open = false;
                        }
                    }
                }
                AppEvent::Tool(card) => {
                    if let Some(ChatItem::Tool(existing)) = self.chat.iter_mut().rev().find(
                        |c| matches!(c, ChatItem::Tool(t) if t.call_id == card.call_id && !card.call_id.is_empty()),
                    ) {
                        *existing = card;
                    } else {
                        // Close the open assistant bubble so later speech starts a new one.
                        for item in self.chat.iter_mut() {
                            if let ChatItem::Message { open, .. } = item {
                                *open = false;
                            }
                        }
                        self.chat.push(ChatItem::Tool(card));
                    }
                }
                AppEvent::Status { service, ok, message } => {
                    self.status.insert(service, (ok, message));
                }
                AppEvent::SettingsSaved(res) => {
                    if res.is_ok() {
                        if self.saved_cfg.general.hotkey != self.draft_cfg.general.hotkey {
                            self.hotkey.register(&self.draft_cfg.general.hotkey);
                        }
                        self.saved_cfg = self.draft_cfg.clone();
                        self.saved_secrets = self.draft_secrets.clone();
                    }
                    self.save_state = TestState::Done(res.map(|_| "บันทึกแล้ว".to_string()));
                }
                AppEvent::GeminiTest(res) => self.gemini_test = TestState::Done(res),
                AppEvent::McpProbe { name, result } => {
                    self.mcp_probing.remove(&name);
                    self.mcp_probe.insert(name, result);
                }
                AppEvent::AudioTest(res) => {
                    self.audio_test_running = false;
                    self.audio_test = Some(res);
                }
                AppEvent::HaTest(res) => {
                    self.ha_test = TestState::Done(match res {
                        Ok((msg, rows)) => {
                            self.ha_entities = rows;
                            Ok(msg)
                        }
                        Err(e) => Err(e),
                    });
                }
            }
        }
    }

    fn push_text(&mut self, role: Role, text: &str) {
        if let Some(ChatItem::Message { role: r, text: t, open: true }) = self.chat.last_mut() {
            if *r == role {
                t.push_str(text);
                return;
            }
        }
        // A new speaker closes any other open bubble.
        for item in self.chat.iter_mut() {
            if let ChatItem::Message { open, .. } = item {
                *open = false;
            }
        }
        self.chat.push(ChatItem::Message {
            role,
            text: text.trim_start().to_string(),
            open: matches!(role, Role::User | Role::Assistant),
        });
        if self.chat.len() > 400 {
            self.chat.drain(..100);
        }
    }

    fn submit_input(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.input.clear();
        for item in self.chat.iter_mut() {
            if let ChatItem::Message { open, .. } = item {
                *open = false;
            }
        }
        self.chat.push(ChatItem::Message {
            role: Role::User,
            text: text.clone(),
            open: false,
        });
        self.send(AppCommand::SendText(text));
    }
}

impl eframe::App for JarvisApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();

        egui::Panel::top("top_bar")
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(12, 8)))
            .show(ui, |ui| self.top_bar(ui));

        match self.page {
            Page::Hud => hud::show(self, ui),
            Page::Settings => settings::show(self, ui),
        }

        if self.wizard_step.is_some() {
            wizard::show(self, ui);
        }

        // Keep the orb animating while something is happening.
        if !matches!(self.state, AssistantState::Offline | AssistantState::Idle)
            || self.levels.playing()
            || self.listening
            // Live mic meters on the HUD and the audio tab.
            || matches!(self.page, Page::Hud)
            || (self.page == Page::Settings
                && matches!(self.settings_tab, settings::Tab::Audio | settings::Tab::Wake))
            || self.wizard_step.is_some()
        {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}

impl JarvisApp {
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(self.saved_cfg.general.assistant_name.to_uppercase())
                    .size(20.0)
                    .strong()
                    .color(theme::CYAN),
            );
            ui.add_space(16.0);
            ui.selectable_value(&mut self.page, Page::Hud, "หน้าหลัก");
            ui.selectable_value(&mut self.page, Page::Settings, "⚙  ตั้งค่า");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (svc, label) in [
                    (Service::Mcp, "MCP"),
                    (Service::Microphone, "ไมค์"),
                    (Service::Speaker, "ลำโพง"),
                    (Service::HomeAssistant, "Home Assistant"),
                    (Service::Gemini, "Gemini"),
                ] {
                    // Hollow dot = not connected yet, so grey is never mistaken for "off".
                    let (dot, color, tip) = match self.status.get(&svc) {
                        Some((true, m)) => ("●", theme::GREEN, m.clone()),
                        Some((false, m)) => ("●", theme::RED, m.clone()),
                        None => ("○", egui::Color32::GRAY, "ยังไม่ได้เชื่อมต่อ".to_string()),
                    };
                    let mut text = egui::RichText::new(label);
                    if color == theme::RED {
                        text = text.color(color);
                    }
                    ui.label(text).on_hover_text(&tip);
                    ui.label(egui::RichText::new(dot).color(color)).on_hover_text(tip);
                    ui.add_space(8.0);
                }
            });
        });
    }
}
