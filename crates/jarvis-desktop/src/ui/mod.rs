//! The eframe application: HUD, settings and first-run wizard.

pub mod cards;
mod fx;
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
    /// Mic button pressed at, and whether we were already listening then.
    mic_press: Option<(std::time::Instant, bool)>,
    hotkey: hotkey::HotkeyState,
    /// Live house telemetry from the background monitor, and when it arrived.
    pub(crate) home: Option<crate::messages::HomeSnapshot>,
    pub(crate) home_at: Option<std::time::Instant>,
    pub(crate) timers: Vec<crate::messages::TimerRow>,
    /// Unprompted notices: (text, (received, "HH:MM")).
    pub(crate) alerts: Vec<(String, (std::time::Instant, String))>,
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
            chat: Vec::new(),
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
            mic_press: None,
            hotkey,
            home: None,
            home_at: None,
            timers: Vec::new(),
            alerts: Vec::new(),
            audio_test_running: false,
            devices: None,
        }
    }

    /// Design preview (debug builds): `JARVIS_PREVIEW=chat` fills the HUD with a sample
    /// conversation, a timer and an alert; `JARVIS_PREVIEW=settings` opens the Home
    /// Assistant settings. Lets every screen be captured without speaking.
    #[cfg(debug_assertions)]
    pub fn apply_preview(&mut self) {
        let Ok(mode) = std::env::var("JARVIS_PREVIEW") else { return };
        if mode == "cards" {
            // Sample answers saved by the live_info test (JARVIS_PREVIEW_DIR).
            let dir = std::env::var("JARVIS_PREVIEW_DIR").unwrap_or_default();
            let load = |n: &str| std::fs::read_to_string(format!("{dir}/{n}.json")).ok().and_then(|s| serde_json::from_str(&s).ok());
            let only = std::env::var("JARVIS_PREVIEW_CARDS").unwrap_or_default();
            let mut chat = Vec::new();
            for (q, tool, file) in [
                ("พรุ่งนี้ฝนจะตกไหม", "get_weather", "weather"),
                ("วันนี้ราคาน้ำมันกับราคาทองเท่าไหร่", "get_oil_prices", "oil"),
                ("", "get_gold_price", "gold"),
                ("มีข่าวอะไรน่าสนใจบ้าง", "get_news", "news"),
                ("ผลบอลพรีเมียร์ลีกนัดล่าสุดเป็นยังไง", "web_search", "search"),
            ] {
                if !only.is_empty() && !only.split(',').any(|o| o == file) {
                    continue;
                }
                if !q.is_empty() {
                    chat.push(ChatItem::Message { role: Role::User, text: q.into(), open: false });
                }
                chat.push(ChatItem::Tool(ToolCard {
                    call_id: tool.into(),
                    name: tool.into(),
                    summary: String::new(),
                    ok: Some(true),
                    result: String::new(),
                    data: load(file),
                }));
            }
            self.chat = chat;
            return;
        }
        if mode == "settings" {
            self.page = Page::Settings;
            self.settings_tab = settings::Tab::HomeAssistant;
            return;
        }
        let msg = |role, text: &str| ChatItem::Message { role, text: text.into(), open: false };
        let tool = |name: &str, summary: &str, ok| {
            ChatItem::Tool(ToolCard { call_id: name.into(), name: name.into(), summary: summary.into(), ok, result: "{\"ok\":true}".into(), data: None })
        };
        self.chat = vec![
            msg(Role::User, "รอบบิลนี้ค่าไฟประมาณเท่าไหร่ แล้วสิ้นรอบจะประมาณเท่าไหร่"),
            tool("ha_statistics", "{\"period\":\"month\",\"range\":\"billing_cycle\"}", Some(true)),
            msg(Role::Assistant, "ยอดค่าไฟฟ้ารอบบิลนี้อยู่ที่ประมาณ 2,217 บาทค่ะ และคาดว่าเมื่อสิ้นรอบบิลจะอยู่ที่ประมาณ 3,046 บาทค่ะ"),
            msg(Role::User, "ปิดไฟหน้าบ้านทั้งหมด แล้วอีก 10 นาทีเตือนปิดเตา"),
            tool("ha_call_service", "switch.turn_off → ไฟหน้าบ้าน 4 ดวง", Some(true)),
            tool("set_timer", "{\"label\":\"ปิดเตา\",\"minutes\":10}", Some(true)),
            msg(Role::Assistant, "ปิดไฟหน้าบ้านครบทั้ง 4 ดวงแล้วค่ะ และจะเตือนเรื่องปิดเตาในอีก 10 นาทีค่ะ"),
            msg(Role::User, "ตอนนี้บ้านใช้ไฟเท่าไหร่"),
            tool("ha_power_now", "{}", None),
        ];
        self.timers = vec![("ปิดเตา".into(), chrono::Local::now() + chrono::Duration::seconds(583))];
        self.alerts.push((
            "ตอนนี้บ้านใช้ไฟ 4.8 กิโลวัตต์ สูงกว่าที่ตั้งไว้ 4.5 กิโลวัตต์ (แอร์ห้องนั่งเล่น 1750 วัตต์)".into(),
            (std::time::Instant::now(), chrono::Local::now().format("%H:%M").to_string()),
        ));
        self.state = AssistantState::Working;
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
                AppEvent::Home(h) => {
                    self.home = Some(*h);
                    self.home_at = Some(std::time::Instant::now());
                }
                AppEvent::Timers(t) => self.timers = t,
                AppEvent::Alert(text) => {
                    let at = (std::time::Instant::now(), chrono::Local::now().format("%H:%M").to_string());
                    self.alerts.push((text, at));
                    if self.alerts.len() > 4 {
                        self.alerts.remove(0);
                    }
                    self.page = Page::Hud;
                }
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
            // Brand mark: a small reactor ring next to the name.
            let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 20.0), egui::Sense::hover());
            ui.painter().circle_stroke(r.center(), 7.5, egui::Stroke::new(1.5, theme::CYAN));
            ui.painter().circle_filled(r.center(), 3.0, theme::CYAN);
            ui.label(
                egui::RichText::new(self.saved_cfg.general.assistant_name.to_uppercase())
                    .size(19.0)
                    .strong()
                    .color(theme::CYAN),
            );
            ui.add_space(16.0);
            ui.selectable_value(&mut self.page, Page::Hud, "หน้าหลัก");
            ui.selectable_value(&mut self.page, Page::Settings, "ตั้งค่า");
            // Healthy services are not shown at all; only problems surface, as one chip
            // that leads to settings.
            let problems: Vec<String> = [
                (Service::Gemini, "โมเดลเสียง"),
                (Service::HomeAssistant, "Home Assistant"),
                (Service::Microphone, "ไมค์"),
                (Service::Speaker, "ลำโพง"),
                (Service::Mcp, "MCP"),
            ]
            .iter()
            .filter_map(|(svc, label)| match self.status.get(svc) {
                Some((false, m)) => Some(format!("{label}: {m}")),
                _ => None,
            })
            .collect();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let now = chrono::Local::now();
                ui.label(egui::RichText::new(now.format("%H:%M").to_string()).size(17.0).monospace().color(theme::CYAN));
                ui.label(egui::RichText::new(thai_date(now.date_naive())).small().color(theme::DIM));
                ui.add_space(8.0);
                if !problems.is_empty() {
                    let chip = egui::Button::new(
                        egui::RichText::new(format!("⚠ ต้องตรวจสอบ {} รายการ", problems.len()))
                            .color(theme::AMBER),
                    )
                    .fill(egui::Color32::from_rgb(0x2a, 0x22, 0x10));
                    if ui.add(chip).on_hover_text(problems.join("\n")).clicked() {
                        self.page = Page::Settings;
                    }
                }
            });
        });
    }
}

/// "พฤ. 17 ธ.ค. 2569"
fn thai_date(d: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    const DAYS: [&str; 7] = ["จ.", "อ.", "พ.", "พฤ.", "ศ.", "ส.", "อา."];
    const MONTHS: [&str; 12] =
        ["ม.ค.", "ก.พ.", "มี.ค.", "เม.ย.", "พ.ค.", "มิ.ย.", "ก.ค.", "ส.ค.", "ก.ย.", "ต.ค.", "พ.ย.", "ธ.ค."];
    format!(
        "{} {} {} {}",
        DAYS[d.weekday().num_days_from_monday() as usize],
        d.day(),
        MONTHS[d.month0() as usize],
        d.year() + 543
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn thai_date_uses_buddhist_year() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 12, 17).unwrap();
        assert_eq!(super::thai_date(d), "พฤ. 17 ธ.ค. 2569");
    }
}
