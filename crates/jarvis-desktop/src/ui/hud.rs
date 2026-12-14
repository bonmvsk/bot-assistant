//! Main screen: arc-reactor orb, transcript, and command input.

use super::{ChatItem, JarvisApp, theme};
use crate::messages::{AppCommand, Role, Service};
use egui::{Align, Color32, Layout, RichText, Stroke, pos2, vec2};
use jarvis_core::AssistantState;

/// Fill of the one button that is the next step right now.
const PRIMARY: Color32 = Color32::from_rgb(0x12, 0x3a, 0x48);

pub fn show(app: &mut JarvisApp, ui: &mut egui::Ui) {
    // Orb panel first so it takes the full height; the command bar then sits under
    // the chat column only.
    egui::Panel::left("orb_panel")
        .exact_size(300.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(12)))
        .show(ui, |ui| {
            orb(app, ui);
        });

    egui::Panel::bottom("command_bar")
        // PANEL, not BG: the text field is filled with BG and would vanish on it.
        .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(10)))
        .show(ui, |ui| command_bar(app, ui));

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(12)))
        .show(ui, |ui| transcript(app, ui));
}

fn state_color(state: AssistantState) -> Color32 {
    match state {
        AssistantState::Offline => Color32::from_rgb(0x50, 0x60, 0x70),
        AssistantState::Connecting | AssistantState::Thinking => theme::AMBER,
        AssistantState::Working => Color32::from_rgb(0xb0, 0x8c, 0xff),
        AssistantState::Error => theme::RED,
        _ => theme::CYAN,
    }
}

fn orb(app: &mut JarvisApp, ui: &mut egui::Ui) {
    let size = ui.available_width().min(260.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), size + 20.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let c = rect.center();
    let t = ui.input(|i| i.time) as f32;
    let level = app.levels.out();
    // While the mic is open and nothing else is happening, show the user's voice.
    let hearing = app.listening && matches!(app.state, AssistantState::Idle | AssistantState::Listening);
    let color = if hearing { theme::GREEN } else { state_color(app.state) };
    let active = !matches!(app.state, AssistantState::Offline) || app.listening;
    let mic_db = crate::audio::levels::dbfs(app.levels.mic_clean());

    let pulse = match app.state {
        _ if hearing => ((mic_db + 60.0) / 40.0).clamp(0.08, 1.0),
        AssistantState::Speaking => (level * 4.0).min(1.0),
        AssistantState::Thinking | AssistantState::Working | AssistantState::Connecting => {
            0.5 + 0.5 * (t * 4.0).sin()
        }
        AssistantState::Idle => 0.15 + 0.1 * (t * 1.5).sin(),
        _ => 0.0,
    };
    let r = size * 0.42;

    // Outer glow rings.
    for i in 0..6 {
        let rr = r + 6.0 + i as f32 * 6.0 + pulse * 10.0;
        let alpha = ((60.0 - i as f32 * 10.0) * (0.4 + pulse)).clamp(0.0, 255.0) as u8;
        painter.circle_stroke(c, rr, Stroke::new(2.0, color.gamma_multiply_u8(alpha)));
    }
    // Rotating segments.
    if active {
        let segs = 12;
        for k in 0..segs {
            let speed = if matches!(app.state, AssistantState::Thinking | AssistantState::Working) { 2.0 } else { 0.4 };
            let a0 = k as f32 / segs as f32 * std::f32::consts::TAU + t * speed;
            let a1 = a0 + 0.32;
            let pts: Vec<_> = (0..=8)
                .map(|j| {
                    let a = a0 + (a1 - a0) * j as f32 / 8.0;
                    pos2(c.x + a.cos() * r * 0.82, c.y + a.sin() * r * 0.82)
                })
                .collect();
            painter.add(egui::Shape::line(pts, Stroke::new(5.0, color.gamma_multiply(0.7))));
        }
    }
    // Core.
    painter.circle_filled(c, r * 0.55, theme::BG);
    painter.circle_stroke(c, r * 0.55, Stroke::new(3.0, color));
    painter.circle_filled(c, r * (0.30 + 0.12 * pulse), color.gamma_multiply(0.35 + 0.5 * pulse));
    painter.circle_filled(c, r * 0.16, Color32::WHITE.gamma_multiply(if active { 0.9 } else { 0.3 }));

    ui.vertical_centered(|ui| {
        let just_woke = app.woke_at.is_some_and(|t| t.elapsed().as_millis() < 1500);
        let label = if just_woke {
            "ได้ยินคำปลุกแล้ว"
        } else if hearing {
            "กำลังฟัง…"
        } else {
            app.state.label_th()
        };
        ui.label(RichText::new(label).size(18.0).color(color));
        ui.add_space(8.0);
        let connected = !matches!(app.state, AssistantState::Offline | AssistantState::Error);
        let mic_err = app
            .status
            .get(&Service::Microphone)
            .filter(|(ok, _)| !ok)
            .map(|(_, m)| m.clone());
        // Offline: connecting is the next step, so that button leads.
        if !connected {
            let connect = egui::Button::new(RichText::new("เชื่อมต่อ").size(16.0)).fill(PRIMARY);
            if ui.add_sized([200.0, 38.0], connect).clicked() {
                app.send(AppCommand::Connect);
            }
            ui.add_space(8.0);
        }
        listen_controls(app, ui, connected, mic_err.is_none());
        if let Some(e) = &mic_err {
            ui.label(RichText::new(e).small().color(theme::RED));
        }
        if connected {
            ui.add_space(8.0);
            if ui.button("⏹  ตัดการเชื่อมต่อ").clicked() {
                app.send(AppCommand::Disconnect);
            }
        }
        ui.add_space(12.0);
        ui.label(
            RichText::new(format!(
                "โมเดล: {}\nเสียง: {}",
                app.saved_cfg.voice.model, app.saved_cfg.voice.voice_name
            ))
            .small()
            .weak(),
        );
        ui.add_space(10.0);
        // One meter here: what the assistant actually hears (after echo/noise processing).
        ui.horizontal(|ui| {
            level_bar(ui, "ไมค์", app.levels.mic_clean(), theme::CYAN);
            if ui.small_button("⚙").on_hover_text("ตั้งค่าไมค์").clicked() {
                app.page = super::Page::Settings;
                app.settings_tab = super::settings::Tab::Audio;
            }
        });
        ui.add_space(6.0);
        let w = &app.saved_cfg.wake;
        if w.enabled && !app.listening && mic_err.is_none() {
            let word = crate::wake::KEYWORDS
                .iter()
                .find(|(k, _)| *k == w.keyword)
                .map(|(_, l)| *l)
                .unwrap_or("Hey Jarvis");
            ui.label(RichText::new(format!("พูด \"{word}\" เพื่อเริ่มสั่งงาน")).color(theme::CYAN));
        }
        let hk = app.saved_cfg.general.hotkey.trim();
        if !hk.is_empty() {
            ui.label(
                RichText::new(format!(
                    "{}: แตะ = เริ่ม/หยุดฟัง, กดค้าง = กดค้างเพื่อพูด",
                    super::hotkey::display(hk)
                ))
                    .small()
                    .weak(),
            );
        }
    });
}

fn transcript(app: &mut JarvisApp, ui: &mut egui::Ui) {
    let name = app.saved_cfg.general.assistant_name.clone();
    egui::ScrollArea::vertical()
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for item in &app.chat {
                match item {
                    ChatItem::Message { role, text, .. } => bubble(ui, *role, text, &name),
                    ChatItem::Tool(card) => {
                        let (icon, color) = match card.ok {
                            None => ("⏳", theme::AMBER),
                            Some(true) => ("✔", theme::GREEN),
                            Some(false) => ("✖", theme::RED),
                        };
                        egui::Frame::new()
                            .stroke(Stroke::new(1.0, color.gamma_multiply(0.6)))
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(icon).color(color));
                                    ui.label(RichText::new(&card.name).monospace().color(color));
                                    ui.label(RichText::new(&card.summary).monospace());
                                });
                                if !card.result.is_empty() {
                                    ui.label(RichText::new(&card.result).small().monospace().weak());
                                }
                            });
                        ui.add_space(4.0);
                    }
                }
            }
        });
}

fn bubble(ui: &mut egui::Ui, role: Role, text: &str, name: &str) {
    let (who, color, align) = match role {
        Role::User => ("คุณ", Color32::from_rgb(0xd8, 0xe6, 0xf0), Align::Max),
        Role::Assistant => (name, theme::CYAN, Align::Min),
        Role::Info => ("ระบบ", Color32::GRAY, Align::Min),
        Role::Error => ("ข้อผิดพลาด", theme::RED, Align::Min),
    };
    ui.with_layout(Layout::top_down(align), |ui| {
        ui.set_max_width(ui.available_width() * 0.85);
        egui::Frame::new()
            .fill(match role {
                Role::User => Color32::from_rgb(0x16, 0x26, 0x36),
                _ => theme::BG,
            })
            .stroke(Stroke::new(1.0, color.gamma_multiply(0.35)))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.label(RichText::new(who).small().color(color));
                ui.label(RichText::new(text).size(15.0));
            });
    });
    ui.add_space(4.0);
}

fn command_bar(app: &mut JarvisApp, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        let w = ui.available_width() - 118.0;
        // Enter sends; Shift+Enter is the newline key.
        let newline = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
        let resp = ui.add(
            egui::TextEdit::multiline(&mut app.input)
                .desired_rows(3)
                .desired_width(w.max(200.0))
                .return_key(newline)
                .hint_text("พิมพ์คำสั่ง เช่น ปิดไฟทั้งบ้านยกเว้นห้องนอน แล้วตั้งแอร์ 26\nEnter = ส่ง · Shift+Enter = ขึ้นบรรทัดใหม่")
                .font(egui::TextStyle::Body),
        );
        let enter = resp.has_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
        ui.vertical(|ui| {
            if enter || ui.add_sized([110.0, 32.0], egui::Button::new("ส่ง ➤")).clicked() {
                app.submit_input();
                resp.request_focus();
            }
            let speaking = app.levels.playing() || matches!(app.state, AssistantState::Speaking);
            if ui
                .add_enabled_ui(speaking, |ui| ui.add_sized([110.0, 32.0], egui::Button::new("หยุดพูด")))
                .inner
                .clicked()
            {
                app.send(AppCommand::StopSpeaking);
            }
        });
    });
}

/// Two bars: microphone level before and after echo/noise processing.
pub fn mic_meter(ui: &mut egui::Ui, raw: f32, clean: f32) {
    ui.horizontal(|ui| level_bar(ui, "ไมค์ดิบ ", raw, Color32::from_rgb(0x80, 0x90, 0xa0)));
    ui.horizontal(|ui| level_bar(ui, "หลังกรอง", clean, theme::CYAN));
}

/// Label, level bar and dB readout, laid out inline in the caller's row.
fn level_bar(ui: &mut egui::Ui, label: &str, v: f32, color: Color32) {
    let db = crate::audio::levels::dbfs(v);
    let frac = ((db + 70.0) / 70.0).clamp(0.0, 1.0);
    ui.label(RichText::new(label).small().weak());
    // Painted by hand: ProgressBar's track is the same colour as the HUD background.
    let (rect, _) = ui.allocate_exact_size(vec2(130.0, 8.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 4.0, Color32::from_rgb(0x1c, 0x2a, 0x38));
    let mut filled = rect;
    filled.set_width(rect.width() * frac);
    ui.painter().rect_filled(filled, 4.0, color);
    // -100 is the dbfs() floor: no signal at all (mic closed or missing).
    let text = if db <= -99.5 { "—".to_string() } else { format!("{db:.0} dB") };
    ui.label(RichText::new(text).small().weak());
}

/// "Listen" toggle and a hold-to-talk button.
/// `primary`: the toggle is the main action (connected). `mic_ok`: false greys both
/// buttons out, except that an already-open mic can still be stopped.
fn listen_controls(app: &mut JarvisApp, ui: &mut egui::Ui, primary: bool, mic_ok: bool) {
    let mut toggle = if app.listening {
        egui::Button::new(RichText::new("⏹  หยุดฟัง").size(16.0)).fill(Color32::from_rgb(0x5a, 0x1d, 0x22))
    } else {
        egui::Button::new(RichText::new("เริ่มฟัง").size(16.0))
    };
    if primary && !app.listening {
        toggle = toggle.fill(PRIMARY);
    }
    let height = if primary || app.listening { 38.0 } else { 30.0 };
    let ptt_label = if app.ptt_down { "กำลังพูด… (ปล่อยเพื่อส่ง)" } else { "กดค้างเพื่อพูด" };
    let (toggle, ptt) = ui
        .add_enabled_ui(mic_ok || app.listening, |ui| {
            (
                ui.add_sized([200.0, height], toggle),
                ui.add_sized([200.0, 30.0], egui::Button::new(ptt_label).sense(egui::Sense::drag())),
            )
        })
        .inner;
    if toggle.clicked() {
        let on = !app.listening;
        app.listening = on;
        app.send(AppCommand::SetListening(on));
    }
    let down = ptt.is_pointer_button_down_on();
    if down && !app.ptt_down {
        app.ptt_down = true;
        if !app.listening {
            app.listening = true;
            app.send(AppCommand::SetListening(true));
        }
    } else if !down && app.ptt_down {
        app.ptt_down = false;
        app.listening = false;
        app.send(AppCommand::SetListening(false));
    }
}
