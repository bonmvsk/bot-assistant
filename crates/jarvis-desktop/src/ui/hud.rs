//! Main screen: the orb, the conversation, and the live house panel.

use super::{ChatItem, JarvisApp, fx, theme};
use crate::messages::{AppCommand, HomeSnapshot, Role, Service, ToolCard};
use egui::{Align, Color32, Layout, RichText, Stroke, pos2, vec2};
use jarvis_core::AssistantState;

/// Window width from which the house panel sits beside the conversation.
const WIDE: f32 = 1060.0;
const INK: Color32 = Color32::from_rgb(0xd8, 0xe6, 0xf0);

pub fn show(app: &mut JarvisApp, ui: &mut egui::Ui) {
    let wide = ui.available_width() >= WIDE;
    // Orb panel first so it takes the full height; the command bar then sits under
    // the chat column only.
    egui::Panel::left("orb_panel")
        .exact_size(290.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(12)))
        .show(ui, |ui| {
            backdrop(ui);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                orb(app, ui);
                timers(app, ui);
                if !wide {
                    if let Some(h) = &app.home {
                        ui.add_space(10.0);
                        compact_home(ui, h);
                    }
                }
            });
        });

    if wide && app.home.is_some() {
        egui::Panel::right("home_panel")
            .exact_size(336.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(12)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if let Some(h) = app.home.clone() {
                        home_panel(app, ui, &h);
                    }
                });
            });
    }

    egui::Panel::bottom("command_bar")
        // PANEL, not BG: the text field is filled with BG and would vanish on it.
        .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(10)))
        .show(ui, |ui| command_bar(app, ui));

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(12)))
        .show(ui, |ui| {
            alerts(app, ui);
            transcript(app, ui)
        });
}

/// Faint engineering grid behind the orb.
fn backdrop(ui: &mut egui::Ui) {
    let rect = ui.max_rect().expand(12.0);
    let p = ui.painter_at(rect);
    let s = Stroke::new(1.0, theme::LINE.gamma_multiply(0.22));
    let mut x = rect.left();
    while x < rect.right() {
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], s);
        x += 29.0;
    }
    let mut y = rect.top();
    while y < rect.bottom() {
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], s);
        y += 29.0;
    }
    p.line_segment([rect.right_top(), rect.right_bottom()], Stroke::new(1.0, theme::LINE));
}

/// What the HUD shows. Connection state is deliberately not part of it: sessions are
/// opened and closed in the background, so to the user the assistant is always ready.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Ready,
    Heard,
    Listening,
    Thinking,
    Working,
    Speaking,
    Trouble,
}

impl Look {
    fn of(app: &JarvisApp) -> Self {
        if app.woke_at.is_some_and(|t| t.elapsed().as_millis() < 1200) {
            return Look::Heard;
        }
        match app.state {
            AssistantState::Speaking => Look::Speaking,
            AssistantState::Working => Look::Working,
            AssistantState::Thinking => Look::Thinking,
            AssistantState::Error => Look::Trouble,
            _ if app.listening => Look::Listening,
            _ => Look::Ready,
        }
    }

    fn color(self) -> Color32 {
        match self {
            Look::Ready | Look::Speaking => theme::CYAN,
            Look::Heard | Look::Listening => theme::GREEN,
            Look::Thinking => theme::AMBER,
            Look::Working => theme::VIOLET,
            Look::Trouble => theme::AMBER,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Look::Ready => "พร้อมรับคำสั่ง",
            Look::Heard => "ได้ยินแล้วค่ะ",
            Look::Listening => "กำลังฟัง…",
            Look::Thinking => "กำลังคิด…",
            Look::Working => "กำลังดำเนินการ…",
            Look::Speaking => "กำลังตอบ…",
            Look::Trouble => "ขออภัย มีบางอย่างขัดข้อง",
        }
    }
}

fn orb(app: &mut JarvisApp, ui: &mut egui::Ui) {
    let look = Look::of(app);
    let color = look.color();
    let t = ui.input(|i| i.time) as f32;
    let out = app.levels.out();
    let mic_db = crate::audio::levels::dbfs(app.levels.mic_clean());

    // 0..1 "energy" driving size and glow. Never zero: the orb always breathes.
    let breath = 0.5 + 0.5 * (t * 1.2).sin();
    let energy = match look {
        Look::Listening | Look::Heard => ((mic_db + 60.0) / 40.0).clamp(0.15, 1.0),
        Look::Speaking => (out * 4.0).clamp(0.2, 1.0),
        Look::Thinking | Look::Working => 0.45 + 0.25 * (t * 3.0).sin(),
        Look::Ready | Look::Trouble => 0.12 + 0.12 * breath,
    };
    let spin = match look {
        Look::Thinking | Look::Working => 1.6,
        Look::Listening | Look::Heard | Look::Speaking => 0.7,
        _ => 0.25,
    };

    ui.add_space(6.0);
    let size = ui.available_width().min(256.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), size), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let c = rect.center();
    let r = size * 0.33;
    let tau = std::f32::consts::TAU;

    // Soft halo.
    for i in 0..10 {
        let rr = r * (1.05 + i as f32 * 0.06) + energy * 10.0;
        let a = ((1.0 - i as f32 / 10.0) * (18.0 + 40.0 * energy)) as u8;
        p.circle_filled(c, rr, color.gamma_multiply_u8(a / 3));
    }
    // Radial level bars: a ring that moves with the voice.
    let bars = 72;
    for k in 0..bars {
        let a = k as f32 / bars as f32 * tau;
        let wave = 0.5 + 0.5 * ((k as f32 * 0.71 + t * 3.1).sin() * (k as f32 * 0.23 - t * 1.7).sin());
        let h = r * (0.03 + 0.2 * energy * (0.25 + 0.75 * wave));
        let (r0, r1) = (r * 1.3, r * 1.3 + h);
        p.line_segment(
            [pos2(c.x + a.cos() * r0, c.y + a.sin() * r0), pos2(c.x + a.cos() * r1, c.y + a.sin() * r1)],
            Stroke::new(2.0, color.gamma_multiply(0.25 + 0.5 * energy)),
        );
    }
    // Outer thin ring + tick marks, slowly rotating.
    p.circle_stroke(c, r * 1.12, Stroke::new(1.0, color.gamma_multiply(0.35)));
    let ticks = 48;
    for k in 0..ticks {
        let a = k as f32 / ticks as f32 * tau - t * 0.08;
        let long = k % 4 == 0;
        let (r0, r1) = (r * 1.14, r * if long { 1.22 } else { 1.18 });
        p.line_segment(
            [pos2(c.x + a.cos() * r0, c.y + a.sin() * r0), pos2(c.x + a.cos() * r1, c.y + a.sin() * r1)],
            Stroke::new(1.0, color.gamma_multiply(if long { 0.45 } else { 0.2 })),
        );
    }
    // Three arcs spinning at different speeds.
    for (i, (len, rad, w)) in [(1.9f32, 0.98f32, 3.0f32), (1.1, 0.88, 5.0), (0.7, 0.78, 2.0)].iter().enumerate() {
        let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
        let start = t * spin * (1.0 + i as f32 * 0.4) * dir + i as f32 * 2.1;
        for half in [0.0, std::f32::consts::PI] {
            let pts: Vec<_> = (0..=24)
                .map(|j| {
                    let a = start + half + len * j as f32 / 24.0;
                    pos2(c.x + a.cos() * r * rad, c.y + a.sin() * r * rad)
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(*w, color.gamma_multiply(0.55 + 0.35 * energy))));
        }
    }
    // Core.
    p.circle_filled(c, r * 0.62, theme::BG);
    p.circle_stroke(c, r * 0.62, Stroke::new(2.0, color.gamma_multiply(0.8)));
    p.circle_filled(c, r * (0.34 + 0.16 * energy), color.gamma_multiply(0.25 + 0.45 * energy));
    p.circle_filled(c, r * (0.16 + 0.04 * energy), Color32::WHITE.gamma_multiply(0.75 + 0.25 * energy));

    ui.add_space(2.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(look.label()).size(19.0).color(color));
        let name = app.saved_cfg.general.assistant_name.trim().to_string();
        let w = &app.saved_cfg.wake;
        let mic_err = app
            .status
            .get(&Service::Microphone)
            .filter(|(ok, _)| !ok)
            .map(|(_, m)| m.clone());
        let hint = if look != Look::Ready {
            String::new()
        } else if w.enabled && mic_err.is_none() {
            format!("พูด \"{}\" หรือแตะปุ่มไมค์", crate::wake::keyword_label(&w.keyword))
        } else {
            format!("แตะปุ่มไมค์เพื่อคุยกับ {name}")
        };
        // Keep the row even when empty so the layout does not jump.
        ui.label(RichText::new(if hint.is_empty() { " ".into() } else { hint }).color(theme::DIM));

        ui.add_space(12.0);
        mic_button(app, ui, mic_err.is_none());
        ui.add_space(6.0);
        let caption = if app.ptt_down && app.mic_press.is_some_and(|(t0, _)| t0.elapsed().as_millis() > 400) {
            "ปล่อยเพื่อส่ง".to_string()
        } else if app.listening {
            "แตะเพื่อหยุดฟัง".to_string()
        } else {
            "แตะเพื่อพูด · กดค้างเพื่อพูดแล้วปล่อย".to_string()
        };
        ui.label(RichText::new(caption).small().color(theme::DIM));

        if let Some(e) = &mic_err {
            ui.add_space(6.0);
            if ui
                .link(RichText::new(format!("⚠ ไมค์ใช้งานไม่ได้: {e}")).small().color(theme::AMBER))
                .clicked()
            {
                app.page = super::Page::Settings;
                app.settings_tab = super::settings::Tab::Audio;
            }
        }
        let hk = app.saved_cfg.general.hotkey.trim();
        if !hk.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(format!("คีย์ลัด {}", super::hotkey::display(hk))).small().color(theme::DIM));
        }
    });
}

/// Running timers with a live countdown.
fn timers(app: &mut JarvisApp, ui: &mut egui::Ui) {
    if app.timers.is_empty() {
        return;
    }
    ui.add_space(10.0);
    let now = chrono::Local::now();
    fx::section(ui, "ตัวจับเวลา", None, |ui| {
        for (label, at) in &app.timers {
            let left = (*at - now).num_seconds().max(0);
            let clock = if left >= 3600 {
                format!("{}:{:02}:{:02}", left / 3600, left % 3600 / 60, left % 60)
            } else {
                format!("{:02}:{:02}", left / 60, left % 60)
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).color(INK));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(clock).monospace().strong().color(theme::AMBER));
                });
            });
        }
    });
}

fn power_color(h: &HomeSnapshot, w: f64) -> Color32 {
    if w >= h.warn_watts {
        theme::RED
    } else if w >= h.warn_watts * 0.55 {
        theme::AMBER
    } else {
        theme::GREEN
    }
}

/// One-card summary for narrow windows.
fn compact_home(ui: &mut egui::Ui, h: &HomeSnapshot) {
    fx::section(ui, "บ้านตอนนี้", None, |ui| {
        ui.horizontal(|ui| {
            let w3 = (ui.available_width() - 16.0) / 3.0;
            if let Some(w) = h.power_w {
                let (v, u) = fx::watts(w);
                fx::tile(ui, w3, "กำลังไฟ", &v, u, power_color(h, w));
            }
            if let Some(b) = h.bill_baht {
                fx::tile(ui, w3, "ค่าไฟรอบบิล", &fx::thousands(b), "฿", theme::CYAN);
            }
            fx::tile(ui, w3, "ไฟเปิด", &format!("{}/{}", h.lights_on.len(), h.lights_total), "", theme::AMBER);
        });
    });
}

/// The live house panel: energy, what is drawing power, lights and air conditioners.
fn home_panel(app: &mut JarvisApp, ui: &mut egui::Ui, h: &HomeSnapshot) {
    let age = app.home_at.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let live = if age < 45 { ("LIVE", theme::GREEN) } else { ("รอข้อมูล", theme::AMBER) };

    fx::section(ui, "พลังงาน", Some(live), |ui| {
        if let Some(w) = h.power_w {
            let color = power_color(h, w);
            let (v, u) = fx::watts(w);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new(v).size(38.0).monospace().strong().color(color));
                ui.vertical(|ui| {
                    ui.add_space(14.0);
                    ui.label(RichText::new(u).size(14.0).color(theme::DIM));
                });
                if h.power_approx {
                    ui.vertical(|ui| {
                        ui.add_space(14.0);
                        ui.label(RichText::new("≈ โดยประมาณ").small().color(theme::AMBER)).on_hover_text(
                            "บางมิเตอร์ (เช่น แอร์ที่รายงานผ่านคลาวด์) ส่งค่ามาทุกหลายนาที\nตัวเลขรวมจึงอาจช้ากว่าความจริงช่วงที่อุปกรณ์เพิ่งเปิดหรือปิด",
                        );
                    });
                }
            });
            fx::segments(ui, (w / (h.warn_watts * 1.2)) as f32, color, 7.0);
            ui.add_space(6.0);
        }
        fx::day_curve(ui, &h.chart, 92.0, theme::CYAN);
        if let Some((at, w)) = &h.peak {
            let (v, u) = fx::watts(*w);
            ui.label(RichText::new(format!("สูงสุดวันนี้ {v} {u} เมื่อ {at} น.")).small().color(theme::DIM));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let w3 = (ui.available_width() - 12.0) / 3.0;
            if let Some(k) = h.today_kwh {
                fx::tile(ui, w3, "วันนี้", &format!("{k:.1}"), "หน่วย", INK);
            }
            if let Some(k) = h.cycle_kwh {
                fx::tile(ui, w3, "รอบบิลนี้", &format!("{k:.0}"), "หน่วย", INK);
            }
            if let Some(b) = h.bill_baht {
                fx::tile(ui, w3, "ค่าไฟ", &fx::thousands(b), "฿", theme::CYAN);
            }
        });
        if let (Some(_), Some(pj)) = (h.bill_baht, h.projected_baht) {
            let how = if h.tiered { "อัตราขั้นบันได + Ft + VAT" } else { "อัตราคงที่" };
            ui.label(
                RichText::new(format!("คาดสิ้นรอบ ≈ {} ฿ · {how} · ตัดรอบวันที่ {}", fx::thousands(pj), h.cycle_day))
                    .small()
                    .color(theme::DIM),
            );
        }
    });

    if !h.devices.is_empty() {
        ui.add_space(10.0);
        fx::section(ui, "กำลังใช้ไฟ", None, |ui| {
            let top = h.devices.iter().map(|d| d.watts).fold(1.0f64, f64::max);
            for d in &h.devices {
                let active = d.watts >= 20.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&d.name).color(if active { INK } else { theme::DIM }));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (v, u) = fx::watts(d.watts);
                        let shown = match (d.stale, d.watts < 1.0) {
                            (true, true) => "ยังไม่ทราบ".to_string(),
                            (true, false) => format!("≈ {v} {u}"),
                            (false, _) => format!("{v} {u}"),
                        };
                        ui.label(
                            RichText::new(shown)
                                .monospace()
                                .color(if active { theme::CYAN } else { theme::DIM }),
                        );
                    });
                });
                fx::bar(ui, (d.watts / top) as f32, if active { theme::CYAN } else { theme::LINE });
                ui.add_space(2.0);
            }
        });
    }

    ui.add_space(10.0);
    fx::section(ui, "บ้าน", None, |ui| {
        if h.lights_total > 0 {
            ui.horizontal(|ui| {
                ui.label(RichText::new("ไฟที่เปิดอยู่").color(theme::DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{} / {}", h.lights_on.len(), h.lights_total))
                            .monospace()
                            .strong()
                            .color(if h.lights_on.is_empty() { theme::DIM } else { theme::AMBER }),
                    );
                });
            });
            fx::segments(ui, h.lights_on.len() as f32 / h.lights_total as f32, theme::AMBER, 5.0);
            if !h.lights_on.is_empty() {
                ui.label(RichText::new(h.lights_on.join(" · ")).small().color(INK));
            }
        }
        if !h.climates.is_empty() {
            ui.add_space(6.0);
            for c in &h.climates {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(10.0, 14.0), egui::Sense::hover());
                    let dot = if c.running { theme::CYAN } else { theme::LINE };
                    if c.running {
                        ui.painter().circle_filled(r.center(), 6.0, dot.gamma_multiply(0.25));
                    }
                    ui.painter().circle_filled(r.center(), 3.5, dot);
                    ui.label(RichText::new(&c.name).color(if c.running { INK } else { theme::DIM }));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let room = c.room_temp.map(|t| format!("{t:.0}°")).unwrap_or_else(|| "–".into());
                        let s = match (c.running, c.target) {
                            (true, Some(t)) => format!("ตั้ง {t:.0}° · ห้อง {room}"),
                            (true, None) => format!("ทำงาน · ห้อง {room}"),
                            (false, _) => format!("ปิด · ห้อง {room}"),
                        };
                        ui.label(
                            RichText::new(s).small().monospace().color(if c.running { theme::CYAN } else { theme::DIM }),
                        );
                    });
                });
            }
        }
    });
}

/// Things the assistant raised by itself (timer due, house alert).
fn alerts(app: &mut JarvisApp, ui: &mut egui::Ui) {
    app.alerts.retain(|a| a.1.0.elapsed().as_secs() < 900);
    let mut dismiss = None;
    for (i, (text, at)) in app.alerts.iter().enumerate() {
        let resp = egui::Frame::new()
            .fill(Color32::from_rgb(0x2a, 0x20, 0x0c))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("แจ้งเตือน").small().strong().color(theme::AMBER));
                    ui.label(RichText::new(at.1.as_str()).small().monospace().color(theme::DIM));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("รับทราบ").clicked() {
                            dismiss = Some(i);
                        }
                    });
                });
                ui.label(RichText::new(text).size(15.0).color(Color32::from_rgb(0xff, 0xe2, 0xa8)));
            })
            .response;
        fx::brackets(ui.painter(), resp.rect, theme::AMBER, 9.0);
        ui.add_space(8.0);
    }
    if let Some(i) = dismiss {
        app.alerts.remove(i);
    }
}

/// Round microphone button: tap = start/stop listening, hold = push-to-talk
/// (same behaviour as the global hotkey).
fn mic_button(app: &mut JarvisApp, ui: &mut egui::Ui, mic_ok: bool) {
    let d = 76.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(d, d), egui::Sense::click_and_drag());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let c = rect.center();
    let p = ui.painter();
    let active = app.listening;
    let mic_lvl = ((crate::audio::levels::dbfs(app.levels.mic_clean()) + 60.0) / 40.0).clamp(0.0, 1.0);
    let base = if !mic_ok {
        Color32::from_rgb(0x3a, 0x44, 0x4e)
    } else if active {
        theme::GREEN
    } else {
        theme::CYAN
    };
    // Voice ring while listening.
    if active {
        p.circle_stroke(c, d * 0.5 + 4.0 + mic_lvl * 10.0, Stroke::new(2.0, base.gamma_multiply(0.5)));
    }
    let hovered = resp.hovered() || resp.is_pointer_button_down_on();
    let fill = if active {
        base.gamma_multiply(0.85)
    } else if hovered {
        Color32::from_rgb(0x16, 0x4a, 0x5c)
    } else {
        Color32::from_rgb(0x10, 0x30, 0x3e)
    };
    p.circle_filled(c, d * 0.5, fill);
    p.circle_stroke(c, d * 0.5, Stroke::new(1.5, base.gamma_multiply(if active { 1.0 } else { 0.7 })));
    // Microphone glyph, drawn so it does not depend on an emoji font.
    let ink = if active { theme::BG } else { base };
    let body = egui::Rect::from_center_size(c - vec2(0.0, 6.0), vec2(14.0, 24.0));
    p.rect_filled(body, 7.0, ink);
    let cup: Vec<_> = (0..=16)
        .map(|j| {
            let a = std::f32::consts::PI * j as f32 / 16.0;
            pos2(c.x - 13.0 * a.cos(), c.y - 2.0 + 11.0 * a.sin())
        })
        .collect();
    p.add(egui::Shape::line(cup, Stroke::new(2.2, ink)));
    p.line_segment([pos2(c.x, c.y + 9.0), pos2(c.x, c.y + 16.0)], Stroke::new(2.2, ink));
    p.line_segment([pos2(c.x - 7.0, c.y + 16.0), pos2(c.x + 7.0, c.y + 16.0)], Stroke::new(2.2, ink));

    if !mic_ok && !app.listening {
        return;
    }
    let down = resp.is_pointer_button_down_on();
    match (down, app.mic_press) {
        // Press starts listening right away (so holding works as push-to-talk).
        (true, None) => {
            let was_listening = app.listening;
            app.mic_press = Some((std::time::Instant::now(), was_listening));
            app.ptt_down = true;
            if !was_listening {
                app.listening = true;
                app.send(AppCommand::SetListening(true));
            }
        }
        // Release: a tap toggles, a hold (> 0.4 s) was push-to-talk and stops.
        (false, Some((t0, was_listening))) => {
            app.mic_press = None;
            app.ptt_down = false;
            let held = t0.elapsed().as_millis() > 400;
            if was_listening || held {
                app.listening = false;
                app.send(AppCommand::SetListening(false));
            }
        }
        _ => {}
    }
}

/// Plain-language name of a tool, so the conversation reads like a log of actions
/// instead of function names.
fn tool_title(name: &str) -> String {
    let t = match name {
        "ha_get_states" => "ตรวจสถานะอุปกรณ์",
        "ha_call_service" => "สั่งงานอุปกรณ์",
        "ha_history" => "อ่านประวัติย้อนหลัง",
        "ha_statistics" => "วิเคราะห์การใช้ไฟ",
        "ha_power_now" => "วัดกำลังไฟตอนนี้",
        "ha_undo_last_change" => "ย้อนคำสั่งล่าสุด",
        "ha_assist" => "ส่งต่อให้ Home Assistant",
        "set_timer" => "ตั้งตัวจับเวลา",
        "list_timers" => "ดูตัวจับเวลา",
        "cancel_timer" => "ยกเลิกตัวจับเวลา",
        "get_weather" => "ดูพยากรณ์อากาศ",
        "get_oil_prices" => "ดูราคาน้ำมัน",
        "get_gold_price" => "ดูราคาทอง",
        "get_news" => "ดึงข่าวล่าสุด",
        "web_search" => "ค้นหาบนเว็บ",
        "get_location" => "หาตำแหน่งปัจจุบัน",
        "get_time" => "ดูเวลา",
        "get_system_info" => "ตรวจสถานะคอมพิวเตอร์",
        "get_volume" | "set_volume" => "ปรับเสียงคอมพิวเตอร์",
        "media_control" => "ควบคุมสื่อ",
        "open_app" => "เปิดแอป",
        "google_search" => "ค้นหาบนเว็บ",
        other => {
            return match other.strip_prefix("mcp__") {
                Some(rest) => format!("เครื่องมือเสริม · {}", rest.replace("__", " · ")),
                None => other.to_string(),
            };
        }
    };
    t.to_string()
}

fn tool_chip(ui: &mut egui::Ui, card: &ToolCard) {
    let (color, state) = match card.ok {
        None => (theme::AMBER, "กำลังทำ"),
        Some(true) => (theme::GREEN, "สำเร็จ"),
        Some(false) => (theme::RED, "ไม่สำเร็จ"),
    };
    let t = ui.input(|i| i.time) as f32;
    let resp = egui::Frame::new()
        .fill(theme::CARD)
        .corner_radius(3.0)
        .inner_margin(egui::Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 14.0), egui::Sense::hover());
                let pulse = if card.ok.is_none() { 0.5 + 0.5 * (t * 6.0).sin() } else { 1.0 };
                ui.painter().circle_filled(r.center(), 3.5, color.gamma_multiply(0.4 + 0.6 * pulse));
                ui.label(RichText::new(tool_title(&card.name)).color(color));
                let mut summary = card.summary.replace('\n', " ");
                if summary.chars().count() > 70 {
                    summary = summary.chars().take(70).collect::<String>() + "…";
                }
                // Raw arguments (JSON) stay in the hover; only readable summaries show.
                if !summary.is_empty() && !summary.starts_with('{') {
                    ui.label(RichText::new(summary).small().monospace().color(theme::DIM));
                }
                ui.label(RichText::new(state).small().color(color.gamma_multiply(0.8)));
            });
        })
        .response;
    // The raw call and result stay one hover away for troubleshooting.
    if !card.result.is_empty() {
        resp.on_hover_ui(|ui| {
            ui.set_max_width(520.0);
            ui.label(RichText::new(format!("{} {}", card.name, card.summary)).small().monospace());
            ui.label(RichText::new(&card.result).small().monospace().weak());
        });
    }
    ui.add_space(3.0);
}

/// Questions that only read data, offered as one-tap starters.
const STARTERS: &[&str] = &[
    "ตอนนี้บ้านใช้ไฟเท่าไหร่ อะไรกินไฟอยู่",
    "รอบบิลนี้ค่าไฟประมาณเท่าไหร่",
    "วันนี้ราคาน้ำมันกับราคาทองเท่าไหร่",
    "มีข่าวอะไรน่าสนใจบ้าง",
    "พรุ่งนี้ฝนจะตกไหม",
    "มีไฟดวงไหนเปิดอยู่บ้าง",
    "วันนี้ห้องนั่งเล่นร้อนสุดกี่องศา กี่โมง",
];

fn transcript(app: &mut JarvisApp, ui: &mut egui::Ui) {
    let name = app.saved_cfg.general.assistant_name.clone();
    if app.chat.is_empty() {
        // Empty state: a calm greeting with things to try instead of a "system" bubble.
        ui.add_space((ui.available_height() * 0.26).max(8.0));
        let mut pick = None;
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(format!("สวัสดีค่ะ มีอะไรให้ {name} ช่วยไหมคะ")).size(22.0).color(theme::CYAN));
            ui.add_space(4.0);
            ui.label(
                RichText::new("สั่งได้หลายอย่างในประโยคเดียว เช่น \"ปิดไฟชั้น 1 ยกเว้นห้องนั่งเล่น แล้วตั้งแอร์ 26\"")
                    .color(theme::DIM),
            );
            ui.add_space(14.0);
            for s in STARTERS {
                let b = egui::Button::new(RichText::new(*s).color(INK))
                    .fill(theme::CARD)
                    .stroke(Stroke::new(1.0, theme::LINE));
                if ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    pick = Some(s.to_string());
                }
            }
        });
        if let Some(s) = pick {
            app.input = s;
            app.submit_input();
        }
        return;
    }
    egui::ScrollArea::vertical()
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for item in &app.chat {
                match item {
                    ChatItem::Message { role, text, .. } => bubble(ui, *role, text, &name),
                    ChatItem::Tool(card) => {
                        tool_chip(ui, card);
                        if let (Some(true), Some(data)) = (card.ok, &card.data) {
                            super::cards::show(ui, &card.name, data);
                        }
                    }
                }
            }
        });
}

fn bubble(ui: &mut egui::Ui, role: Role, text: &str, name: &str) {
    let ink = Color32::from_rgb(0xe3, 0xee, 0xf6);
    match role {
        Role::User => {
            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                ui.set_max_width(ui.available_width() * 0.8);
                egui::Frame::new()
                    .fill(Color32::from_rgb(0x14, 0x2a, 0x3c))
                    .corner_radius(egui::CornerRadius { nw: 10, ne: 10, sw: 10, se: 2 })
                    .inner_margin(egui::Margin::symmetric(12, 7))
                    .show(ui, |ui| {
                        ui.label(RichText::new(text).size(15.0).color(ink));
                    });
            });
        }
        Role::Assistant | Role::Error => {
            let color = if role == Role::Error { theme::RED } else { theme::CYAN };
            let who = if role == Role::Error { "ข้อผิดพลาด" } else { name };
            let resp = egui::Frame::new()
                .inner_margin(egui::Margin { left: 12, right: 4, top: 2, bottom: 2 })
                .show(ui, |ui| {
                    ui.set_max_width(ui.available_width() * 0.86);
                    ui.label(RichText::new(who.to_uppercase()).small().strong().color(color));
                    ui.label(RichText::new(text).size(15.5).color(ink));
                })
                .response;
            // Accent rule instead of a box: the assistant's words are the page itself.
            ui.painter().line_segment(
                [resp.rect.left_top() + vec2(1.0, 2.0), resp.rect.left_bottom() + vec2(1.0, -2.0)],
                Stroke::new(2.0, color),
            );
        }
        Role::Info => {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(text).small().color(theme::DIM));
            });
        }
    }
    ui.add_space(8.0);
}

fn command_bar(app: &mut JarvisApp, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        let w = ui.available_width() - 118.0;
        // Enter sends; Shift+Enter is the newline key.
        let newline = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
        let resp = ui.add(
            egui::TextEdit::multiline(&mut app.input)
                .desired_rows(2)
                .desired_width(w.max(200.0))
                .return_key(newline)
                .hint_text("พิมพ์คำสั่งหรือคำถาม · Enter = ส่ง · Shift+Enter = ขึ้นบรรทัดใหม่")
                .font(egui::TextStyle::Body),
        );
        let enter = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
        let speaking = app.levels.playing() || matches!(app.state, AssistantState::Speaking);
        let mut submit = enter;
        if speaking {
            let stop = egui::Button::new(RichText::new("หยุดพูด").color(theme::AMBER)).stroke(Stroke::new(1.0, theme::AMBER));
            if ui.add_sized([110.0, 44.0], stop).clicked() {
                app.send(AppCommand::StopSpeaking);
            }
        } else {
            let go = egui::Button::new(RichText::new("ส่ง").strong().color(theme::BG)).fill(theme::CYAN);
            submit |= ui.add_sized([110.0, 44.0], go).clicked();
        }
        if submit {
            app.submit_input();
            resp.request_focus();
        }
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
