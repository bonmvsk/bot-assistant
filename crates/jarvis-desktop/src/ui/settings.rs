//! Settings page: every option is editable here; secrets go to the OS keyring.

use super::{JarvisApp, TestState, theme};
use crate::messages::AppCommand;
use egui::{RichText, Ui};
use jarvis_core::config::{LANGUAGES, MODELS, NS_LEVELS, VOICES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Voice,
    HomeAssistant,
    Audio,
    Tools,
    Mcp,
    Wake,
}

/// Domains shown in the permission table, with Thai descriptions.
const DOMAINS: &[(&str, &str)] = &[
    ("light", "ไฟ"),
    ("switch", "สวิตช์/ปลั๊ก"),
    ("fan", "พัดลม"),
    ("climate", "แอร์/ฮีตเตอร์"),
    ("cover", "ม่าน/ประตูม้วน"),
    ("media_player", "ทีวี/ลำโพง"),
    ("scene", "ฉาก"),
    ("script", "สคริปต์"),
    ("input_boolean", "สวิตช์เสมือน"),
    ("vacuum", "หุ่นยนต์ดูดฝุ่น"),
    ("humidifier", "เครื่องทำความชื้น"),
    ("water_heater", "เครื่องทำน้ำอุ่น"),
    ("lock", "กลอนประตู"),
    ("alarm_control_panel", "สัญญาณกันขโมย"),
    ("button", "ปุ่ม"),
    ("siren", "ไซเรน"),
    ("valve", "วาล์ว"),
];

pub fn show(app: &mut JarvisApp, ui: &mut Ui) {
    egui::Panel::left("settings_tabs")
        .exact_size(180.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(10)))
        .show(ui, |ui| {
            ui.add_space(6.0);
            for (tab, label) in [
                (Tab::General, "👤  ทั่วไป"),
                (Tab::Voice, "🎙  โมเดลเสียง"),
                (Tab::HomeAssistant, "🏠  Home Assistant"),
                (Tab::Audio, "🔊  เสียง / ไมค์"),
                (Tab::Wake, "👂  คำปลุก"),
                (Tab::Tools, "🧰  เครื่องมือ"),
                (Tab::Mcp, "🔌  MCP"),
            ] {
                ui.selectable_value(&mut app.settings_tab, tab, label);
            }
            ui.add_space(12.0);

        });

    egui::Panel::bottom("settings_actions")
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(10)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let dirty = app.settings_dirty();
                if ui
                    .add_enabled(dirty && app.save_state != TestState::Running, egui::Button::new("💾  บันทึก"))
                    .clicked()
                {
                    app.apply_settings();
                }
                if ui.add_enabled(dirty, egui::Button::new("↩  ยกเลิกการแก้ไข")).clicked() {
                    app.draft_cfg = app.saved_cfg.clone();
                    app.draft_secrets = app.saved_secrets.clone();
                }
                if dirty {
                    ui.label(RichText::new("มีการแก้ไขที่ยังไม่บันทึก").color(theme::AMBER));
                } else {
                    test_label(ui, &app.save_state);
                }
            });
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(16)))
        .show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                match app.settings_tab {
                    Tab::General => general(app, ui),
                    Tab::Voice => voice(app, ui),
                    Tab::HomeAssistant => home_assistant(app, ui),
                    Tab::Audio => audio(app, ui),
                    Tab::Tools => tools(app, ui),
                    Tab::Mcp => mcp(app, ui),
                    Tab::Wake => wake(app, ui),
                }
            });
        });
}

pub fn test_label(ui: &mut Ui, s: &TestState) {
    match s {
        TestState::Idle => {}
        TestState::Running => {
            ui.spinner();
        }
        TestState::Done(Ok(m)) => {
            ui.label(RichText::new(format!("✔ {m}")).color(theme::GREEN));
        }
        TestState::Done(Err(e)) => {
            ui.label(RichText::new(format!("✖ {e}")).color(theme::RED));
        }
    }
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(20.0).color(theme::CYAN));
    ui.add_space(8.0);
}

fn general(app: &mut JarvisApp, ui: &mut Ui) {
    heading(ui, "ทั่วไป");
    if let Some(e) = &app.hotkey.error {
        ui.label(RichText::new(format!("⚠ {e}")).color(theme::AMBER));
    }
    let g = &mut app.draft_cfg.general;
    egui::Grid::new("general").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
        ui.label("ชื่อผู้ช่วย");
        ui.vertical(|ui| {
            ui.text_edit_singleline(&mut g.assistant_name);
            ui.label(RichText::new("ใช้แทนตัวเองและแสดงบนหน้าจอ (คำปลุกตั้งแยกในแท็บคำปลุก)").small().weak());
        });
        ui.end_row();
        ui.label("เรียกผู้ใช้ว่า");
        ui.text_edit_singleline(&mut g.user_title);
        ui.end_row();
        ui.label("Hotkey ทั้งระบบ");
        ui.vertical(|ui| {
            ui.add(egui::TextEdit::singleline(&mut g.hotkey).hint_text("เช่น Ctrl+Alt+J (เว้นว่าง = ไม่ใช้)"));
            ui.label(RichText::new("แตะ = เริ่ม/หยุดฟัง · กดค้าง = กดค้างเพื่อพูด").small().weak());
        });
        ui.end_row();
        ui.label("ภาษาพูด");
        egui::ComboBox::from_id_salt("lang")
            .selected_text(
                LANGUAGES.iter().find(|(c, _)| *c == g.language).map(|(_, n)| *n).unwrap_or(&g.language),
            )
            .show_ui(ui, |ui| {
                for (code, label) in LANGUAGES {
                    ui.selectable_value(&mut g.language, code.to_string(), *label);
                }
            });
        ui.end_row();
    });
    ui.add_space(10.0);
    ui.label("คำสั่งบุคลิกเพิ่มเติม (ใส่ใน system prompt)");
    ui.add(
        egui::TextEdit::multiline(&mut g.persona_extra)
            .desired_rows(6)
            .desired_width(f32::INFINITY)
            .hint_text("เช่น: ตอบสั้นที่สุด, ถ้าเป็นเวลาหลัง 22:00 ให้พูดเบาๆ"),
    );
}

fn secret_field(ui: &mut Ui, value: &mut String, show: &mut bool, hint: &str) {
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(value)
                .password(!*show)
                .desired_width(380.0)
                .hint_text(hint),
        );
        if ui.button(if *show { "🙈" } else { "👁" }).on_hover_text("แสดง/ซ่อน").clicked() {
            *show = !*show;
        }
    });
}

fn voice(app: &mut JarvisApp, ui: &mut Ui) {
    heading(ui, "โมเดลเสียง");
    egui::Grid::new("voice").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
        ui.label("ผู้ให้บริการ");
        ui.label("Google Gemini Live");
        ui.end_row();

        ui.label("API key");
        ui.vertical(|ui| {
            secret_field(ui, &mut app.draft_secrets.gemini_api_key, &mut app.show_gemini_key, "AIza…");
            ui.hyperlink_to("รับ API key ที่ Google AI Studio", "https://aistudio.google.com/apikey");
            ui.label(RichText::new("เก็บใน Windows Credential Manager ไม่เขียนลงไฟล์").small().weak());
        });
        ui.end_row();

        let v = &mut app.draft_cfg.voice;
        ui.label("รุ่นโมเดล");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("model")
                .selected_text(v.model.clone())
                .show_ui(ui, |ui| {
                    for m in MODELS {
                        ui.selectable_value(&mut v.model, m.to_string(), *m);
                    }
                });
            ui.add(egui::TextEdit::singleline(&mut v.model).desired_width(200.0))
                .on_hover_text("พิมพ์ชื่อรุ่นอื่นเองได้");
        });
        ui.end_row();

        ui.label("เสียง");
        egui::ComboBox::from_id_salt("voice_name")
            .selected_text(v.voice_name.clone())
            .height(300.0)
            .show_ui(ui, |ui| {
                for n in VOICES {
                    ui.selectable_value(&mut v.voice_name, n.to_string(), *n);
                }
            });
        ui.end_row();

        ui.label("รอเงียบก่อนตอบ");
        ui.add(egui::Slider::new(&mut v.vad_silence_ms, 300..=1500).suffix(" ms"));
        ui.end_row();

        ui.label("หยุดฟังเมื่อเงียบเกิน");
        ui.add(egui::Slider::new(&mut v.listen_timeout_secs, 0..=300).suffix(" วินาที"))
            .on_hover_text("0 = ฟังไปเรื่อยๆ (เสียค่าใช้จ่ายเสียงขาเข้าตลอดเวลา)");
        ui.end_row();

        ui.label("ระดับเสียงตอบ");
        ui.add(egui::Slider::new(&mut v.output_gain, 0.0..=2.0).fixed_decimals(2));
        ui.end_row();
    });
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        if ui.button("🧪  ทดสอบการเชื่อมต่อ").clicked() {
            app.gemini_test = TestState::Running;
            app.send(AppCommand::TestGemini {
                api_key: app.draft_secrets.gemini_api_key.clone(),
                model: app.draft_cfg.voice.model.clone(),
            });
        }
        if ui.button("🔊  ทดสอบลำโพง").clicked() {
            app.send(AppCommand::TestSpeaker);
        }
        test_label(ui, &app.gemini_test);
    });
    ui.add_space(6.0);
    ui.label(RichText::new("การเปลี่ยนรุ่น/เสียงจะมีผลตั้งแต่การเชื่อมต่อครั้งถัดไป (หลังกดบันทึก)").small().weak());
}

fn home_assistant(app: &mut JarvisApp, ui: &mut Ui) {
    heading(ui, "Home Assistant");
    ui.checkbox(&mut app.draft_cfg.home_assistant.enabled, "เปิดใช้การควบคุมบ้าน");
    ui.add_space(6.0);
    egui::Grid::new("ha").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
        ui.label("URL");
        ui.add(
            egui::TextEdit::singleline(&mut app.draft_cfg.home_assistant.url)
                .desired_width(380.0)
                .hint_text("http://homeassistant.local:8123"),
        );
        ui.end_row();
        ui.label("Long-lived token");
        ui.vertical(|ui| {
            secret_field(ui, &mut app.draft_secrets.ha_token, &mut app.show_ha_token, "eyJ…");
            ui.label(
                RichText::new("สร้างได้ที่ HA → โปรไฟล์ของคุณ → แท็บ Security → Long-lived access tokens")
                    .small()
                    .weak(),
            );
        });
        ui.end_row();
    });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.button("🧪  ทดสอบ / โหลดรายการอุปกรณ์").clicked() {
            app.ha_test = TestState::Running;
            app.send(AppCommand::TestHomeAssistant {
                url: app.draft_cfg.home_assistant.url.clone(),
                token: app.draft_secrets.ha_token.clone(),
            });
        }
        test_label(ui, &app.ha_test);
    });

    ui.add_space(16.0);
    ui.label(RichText::new("สิทธิ์ตามประเภทอุปกรณ์").strong());
    let ha = &mut app.draft_cfg.home_assistant;
    egui::Grid::new("domains").num_columns(3).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
        for (domain, label) in DOMAINS {
            ui.label(*label);
            ui.label(RichText::new(*domain).monospace().weak());
            let allowed = ha.allowed_domains.iter().any(|d| d == domain);
            let confirm = ha.confirm_domains.iter().any(|d| d == domain);
            let mut mode = if confirm { 2 } else if allowed { 1 } else { 0 };
            let before = mode;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut mode, 0, "ห้าม");
                ui.selectable_value(&mut mode, 1, "อนุญาต");
                ui.selectable_value(&mut mode, 2, "ต้องยืนยัน");
            });
            if mode != before {
                ha.allowed_domains.retain(|d| d != domain);
                ha.confirm_domains.retain(|d| d != domain);
                match mode {
                    1 => ha.allowed_domains.push(domain.to_string()),
                    2 => ha.confirm_domains.push(domain.to_string()),
                    _ => {}
                }
            }
            ui.end_row();
        }
    });

    ui.add_space(16.0);
    ui.label(RichText::new("ชื่อเรียกเอง (alias)").strong());
    ui.label(RichText::new("ใช้กับอุปกรณ์ที่ชื่อใน HA ไม่สื่อ เช่น \"ไฟโต๊ะ\" → light.desk_lamp").small().weak());
    let mut remove = None;
    egui::Grid::new("aliases").num_columns(3).spacing([12.0, 4.0]).show(ui, |ui| {
        for (alias, id) in &ha.aliases {
            ui.label(alias);
            ui.label(RichText::new(id).monospace());
            if ui.small_button("🗑").clicked() {
                remove = Some(alias.clone());
            }
            ui.end_row();
        }
    });
    if let Some(a) = remove {
        ha.aliases.remove(&a);
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.new_alias.0).hint_text("ชื่อเรียก").desired_width(160.0));
        ui.add(egui::TextEdit::singleline(&mut app.new_alias.1).hint_text("entity_id").desired_width(220.0));
        let valid = !app.new_alias.0.trim().is_empty() && app.new_alias.1.contains('.');
        if ui.add_enabled(valid, egui::Button::new("➕ เพิ่ม")).clicked() {
            ha.aliases.insert(
                app.new_alias.0.trim().to_string(),
                app.new_alias.1.trim().to_string(),
            );
            app.new_alias = Default::default();
        }
    });

    ui.add_space(16.0);
    ui.label(RichText::new("ค่าไฟฟ้า").strong());
    ui.horizontal(|ui| {
        ui.label("อัตราค่าไฟ");
        ui.add(egui::DragValue::new(&mut ha.electricity_rate).speed(0.05).range(0.0..=20.0).suffix(" บาท/หน่วย"))
            .on_hover_text("ใช้ประมาณค่าไฟ: รวมค่า Ft และ VAT โดยเฉลี่ยของบิลคุณ (ค่าไฟจริง ÷ จำนวนหน่วย)");
        ui.label("รอบบิลเริ่มวันที่");
        ui.add(egui::DragValue::new(&mut ha.billing_day).range(1..=28))
            .on_hover_text("วันที่การไฟฟ้าเริ่มนับรอบบิลใหม่ (1 = ตามเดือนปฏิทิน)");
        ui.label("มิเตอร์หลัก");
        ui.add(
            egui::TextEdit::singleline(&mut ha.main_energy_entity)
                .hint_text("sensor.…_energy (เว้นว่าง = หาเอง)")
                .desired_width(260.0),
        );
    });

    ui.label(
        RichText::new("ถ้า Home Assistant มีเซนเซอร์อัตราค่าไฟ (เช่น MEA Thailand Grid Tariffs) ค่าไฟจะคิดแบบขั้นบันได + Ft + ค่าบริการ + VAT ให้เอง · อัตราคงที่ด้านบนใช้เมื่อไม่มีเซนเซอร์เหล่านั้น")
            .small()
            .weak(),
    );

    ui.add_space(16.0);
    let alerts_heading = ui.label(RichText::new("แจ้งเตือนเองโดยไม่ต้องถาม").strong());
    // Design preview: bring this section into view for a capture.
    #[cfg(debug_assertions)]
    if std::env::var("JARVIS_PREVIEW").is_ok_and(|m| m == "settings") {
        alerts_heading.scroll_to_me(Some(egui::Align::Center));
    }
    let _ = &alerts_heading;
    let al = &mut app.draft_cfg.alerts;
    ui.horizontal(|ui| {
        ui.label("ใช้ไฟเกิน");
        ui.add(egui::DragValue::new(&mut al.power_watts).speed(50).range(0..=20000).suffix(" วัตต์"))
            .on_hover_text("เตือนเมื่อทั้งบ้านใช้ไฟเกินค่านี้ต่อเนื่อง 1 นาที (0 = ไม่เตือน)");
        ui.label("ค่าไฟคาดการณ์เกิน");
        ui.add(egui::DragValue::new(&mut al.bill_baht).speed(50).range(0..=50000).suffix(" บาท/รอบบิล"))
            .on_hover_text("เตือนวันละครั้งเมื่อค่าไฟที่คาดว่าจะจ่ายสิ้นรอบบิลเกินงบนี้ (0 = ไม่เตือน)");
        ui.checkbox(&mut al.speak, "พูดแจ้งด้วยเสียง")
            .on_hover_text("ปิดไว้ = แสดงบนหน้าจอพร้อมเสียงเตือนสั้นๆ · ตัวจับเวลาจะพูดแจ้งเสมอ");
    });
    let ha = &mut app.draft_cfg.home_assistant;

    ui.add_space(16.0);
    ui.label(RichText::new("หลอดที่ใช้ไฟจากสวิตช์ (ไฟเลี้ยง)").strong());
    ui.label(
        RichText::new(
            "หลอดอัจฉริยะที่ต่อหลังสวิตช์อัจฉริยะ: สั่งเปิด/เปลี่ยนสีหลอดตอนสวิตช์ปิด → เปิดสวิตช์ก่อนแล้วรอหลอดออนไลน์ \
· สั่งปิดหลอด → ตัดไฟที่สวิตช์",
        )
        .small()
        .weak(),
    );
    ui.horizontal(|ui| {
        ui.label("ตอนสั่งปิดหลอด:");
        ui.radio_value(&mut ha.power_off_at_switch, true, "ตัดไฟที่สวิตช์ (เปิดครั้งต่อไปรอหลอดบูต ~7 วินาที)");
        ui.radio_value(&mut ha.power_off_at_switch, false, "ปิดแค่หลอด (สวิตช์ยังจ่ายไฟ เปิด/เปลี่ยนสีได้ใน ~1 วินาที)");
    });
    let mut remove_pair = None;
    egui::Grid::new("power_sources").num_columns(4).spacing([12.0, 4.0]).show(ui, |ui| {
        for (bulb, sw) in &ha.power_sources {
            ui.label(RichText::new(bulb).monospace());
            ui.label("⬅ ไฟจาก");
            ui.label(RichText::new(sw).monospace());
            if ui.small_button("🗑").clicked() {
                remove_pair = Some(bulb.clone());
            }
            ui.end_row();
        }
    });
    if let Some(b) = remove_pair {
        ha.power_sources.remove(&b);
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.new_power.0).hint_text("light.… (หลอด)").desired_width(200.0));
        ui.label("⬅");
        ui.add(egui::TextEdit::singleline(&mut app.new_power.1).hint_text("switch.… (สวิตช์)").desired_width(260.0));
        let valid = app.new_power.0.trim().starts_with("light.")
            && app.new_power.1.trim().starts_with("switch.");
        if ui.add_enabled(valid, egui::Button::new("➕ เพิ่ม")).clicked() {
            ha.power_sources.insert(
                app.new_power.0.trim().to_string(),
                app.new_power.1.trim().to_string(),
            );
            app.new_power = Default::default();
        }
    });

    ui.add_space(16.0);
    ui.label(RichText::new("อุปกรณ์ที่ Jarvis มองเห็น").strong());
    if app.ha_entities.is_empty() {
        ui.label(RichText::new("กด \"ทดสอบ / โหลดรายการอุปกรณ์\" เพื่อเลือกอุปกรณ์").small().weak());
        return;
    }
    ui.horizontal(|ui| {
        ui.label("ค้นหา");
        ui.text_edit_singleline(&mut app.ha_filter);
    });
    let filter = app.ha_filter.to_lowercase();
    let mut current_area: Option<String> = None;
    let mut rows: Vec<_> = app.ha_entities.iter().collect();
    rows.sort_by(|a, b| (a.area.is_empty(), &a.area, &a.entity_id).cmp(&(b.area.is_empty(), &b.area, &b.entity_id)));
    for row in rows {
        let domain = row.entity_id.split('.').next().unwrap_or("");
        if !DOMAINS.iter().any(|(d, _)| *d == domain) && !matches!(domain, "sensor" | "binary_sensor") {
            continue;
        }
        if !filter.is_empty()
            && !row.entity_id.to_lowercase().contains(&filter)
            && !row.name.to_lowercase().contains(&filter)
            && !row.area.to_lowercase().contains(&filter)
        {
            continue;
        }
        if current_area.as_deref() != Some(row.area.as_str()) {
            current_area = Some(row.area.clone());
            ui.add_space(4.0);
            ui.label(
                RichText::new(if row.area.is_empty() { "(ไม่ระบุห้อง)" } else { &row.area })
                    .color(theme::CYAN),
            );
        }
        let mut visible = !ha.is_hidden(&row.entity_id);
        if ui
            .checkbox(&mut visible, format!("{}  ·  {}", row.name, row.entity_id))
            .changed()
        {
            if visible {
                ha.hidden_entities.retain(|e| e != &row.entity_id);
            } else {
                ha.hidden_entities.push(row.entity_id.clone());
            }
        }
    }
}

fn tools(app: &mut JarvisApp, ui: &mut Ui) {
    heading(ui, "เครื่องมือ");
    let t = &mut app.draft_cfg.tools;
    ui.checkbox(&mut t.google_search, "ค้นเว็บด้วย Google Search (ข่าว, อากาศ, ข้อมูลล่าสุด)");
    ui.label(
        RichText::new("free tier ของ Gemini อาจไม่มีโควต้า Search: ถ้าเชื่อมต่อไม่ได้ แอปจะปิด Search ให้เองใน session นั้น")
            .small()
            .weak(),
    );
    ui.checkbox(
        &mut t.system_tools,
        "เครื่องมือคอมพิวเตอร์: วัน/เวลา, ข้อมูลเครื่อง, ปรับเสียงเครื่อง, คุมเพลง, เปิดแอปในรายการ",
    );
    ui.checkbox(&mut t.daily_info, "ราคาน้ำมัน ราคาทอง และพาดหัวข่าว (บางจาก, สมาคมค้าทองคำ, Google News ฟรี ไม่ต้องใช้ key)");
    ui.checkbox(&mut t.web_search, "ค้นเว็บผ่านโมเดลค้นหาแยก (ใช้เมื่อปิด Google Search ของโมเดลหลัก)")
        .on_hover_text("โมเดลหลักเรียกเครื่องมือ web_search ซึ่งเปิดการเชื่อมต่อสั้นๆ ไปยังโมเดลที่มีโควต้าค้นเว็บ แล้วนำคำตอบกลับมาพูด · ช้ากว่าคำถามอื่น 5-15 วินาที");
    if t.web_search {
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            ui.label("โมเดลค้นหา");
            ui.add(
                egui::TextEdit::singleline(&mut t.web_search_model)
                    .hint_text(crate::tools::search::DEFAULT_SEARCH_MODEL)
                    .desired_width(360.0),
            );
        });
    }
    ui.checkbox(&mut t.weather, "พยากรณ์อากาศ (Open-Meteo ฟรี ไม่ต้องใช้ key)");
    if t.weather {
        ui.horizontal(|ui| {
            ui.label("ตำแหน่งบ้าน");
            ui.add(
                egui::TextEdit::singleline(&mut t.weather_location)
                    .hint_text("เว้นว่าง = อัตโนมัติ")
                    .desired_width(220.0),
            );
        });
        ui.checkbox(
            &mut t.weather_device_location,
            "ถ้า Home Assistant ไม่มีพิกัด ใช้ตำแหน่งของเครื่องนี้ (Windows Location)",
        );
        ui.label(
            RichText::new(
                "ถามอากาศโดยไม่ระบุเมือง: ใช้ชื่อในช่องนี้ก่อน ถ้าว่างใช้พิกัดบ้านใน Home Assistant \
แล้วจึงใช้ตำแหน่งเครื่อง · ข้อมูลอากาศ: Open-Meteo.com (CC BY 4.0) · ตำแหน่ง: GeoNames",
            )
            .small()
            .weak(),
        );
    }

    ui.add_space(14.0);
    ui.label(RichText::new("แอปที่อนุญาตให้เปิด").strong());
    ui.label(
        RichText::new(
            "ผู้ช่วยเปิดได้เฉพาะชื่อในตารางนี้ ปลายทางเป็นชื่อไฟล์ .exe, URL หรือ ms-settings: ก็ได้ \
(ตั้งชื่อให้พูดง่าย เช่น \"chrome\", \"เพลง\")",
        )
        .small()
        .weak(),
    );
    let mut remove = None;
    egui::Grid::new("apps").num_columns(3).striped(true).spacing([12.0, 4.0]).show(ui, |ui| {
        for (name, target) in &t.apps {
            ui.label(name);
            ui.label(RichText::new(target).monospace());
            if ui.small_button("🗑").clicked() {
                remove = Some(name.clone());
            }
            ui.end_row();
        }
    });
    if let Some(n) = remove {
        t.apps.remove(&n);
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.new_app.0).hint_text("ชื่อเรียก").desired_width(160.0));
        ui.add(
            egui::TextEdit::singleline(&mut app.new_app.1)
                .hint_text("เช่น chrome.exe หรือ https://…")
                .desired_width(260.0),
        );
        let valid = !app.new_app.0.trim().is_empty() && !app.new_app.1.trim().is_empty();
        if ui.add_enabled(valid, egui::Button::new("➕ เพิ่ม")).clicked() {
            t.apps.insert(app.new_app.0.trim().to_string(), app.new_app.1.trim().to_string());
            app.new_app = Default::default();
        }
    });
    ui.add_space(8.0);

}

fn device_combo(ui: &mut Ui, id: &str, value: &mut String, names: &[String]) {
    let shown = if value.is_empty() { "ค่าเริ่มต้นของระบบ".to_string() } else { value.clone() };
    egui::ComboBox::from_id_salt(id)
        .selected_text(shown)
        .width(380.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, String::new(), "ค่าเริ่มต้นของระบบ");
            for n in names {
                ui.selectable_value(value, n.clone(), n);
            }
        });
}

fn audio(app: &mut JarvisApp, ui: &mut Ui) {
    heading(ui, "เสียง / ไมค์");
    if app.devices.is_none() {
        app.devices = Some((
            crate::audio::devices::input_names(),
            crate::audio::devices::output_names(),
        ));
    }
    let (inputs, outputs) = app.devices.clone().unwrap_or_default();
    let a = &mut app.draft_cfg.audio;
    egui::Grid::new("audio").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
        ui.label("ไมโครโฟน");
        device_combo(ui, "in_dev", &mut a.input_device, &inputs);
        ui.end_row();
        ui.label("ลำโพง");
        device_combo(ui, "out_dev", &mut a.output_device, &outputs);
        ui.end_row();
        ui.label("");
        if ui.small_button("🔄 โหลดรายชื่ออุปกรณ์ใหม่").clicked() {
            app.devices = None;
        }
        ui.end_row();

        ui.label("ตัดเสียงสะท้อน (AEC)");
        ui.checkbox(&mut a.aec, "เปิด — จำเป็นเมื่อใช้ลำโพงแทนหูฟัง");
        ui.end_row();
        ui.label("ตัดเสียงรบกวน (NS)");
        egui::ComboBox::from_id_salt("ns")
            .selected_text(
                NS_LEVELS
                    .iter()
                    .find(|(v, _)| *v == a.noise_suppression)
                    .map(|(_, l)| *l)
                    .unwrap_or(&a.noise_suppression),
            )
            .show_ui(ui, |ui| {
                for (v, l) in NS_LEVELS {
                    ui.selectable_value(&mut a.noise_suppression, v.to_string(), *l);
                }
            });
        ui.end_row();
        ui.label("ปรับระดับเสียงอัตโนมัติ (AGC)");
        ui.checkbox(&mut a.agc, "เปิด — ช่วยเมื่อพูดเบา/อยู่ไกลไมค์ แต่จะขยายเสียงรบกวนด้วย (แนะนำปิด)");
        ui.end_row();
        ui.label("Half-duplex");
        ui.checkbox(&mut a.half_duplex, "ปิดไมค์ขณะผู้ช่วยพูด (ใช้เมื่อ AEC ไม่พอ แต่จะพูดแทรกไม่ได้)");
        ui.end_row();
    });
    if !a.aec {
        ui.label(
            RichText::new("⚠ ปิด AEC อยู่: ถ้าใช้ลำโพง เสียงผู้ช่วยจะย้อนเข้าไมค์และถูกฟังเป็นคำแปลกๆ (ใช้ได้เฉพาะตอนใส่หูฟัง)")
                .color(theme::AMBER),
        );
    }
    if a.agc {
        ui.label(
            RichText::new("⚠ เปิด AGC อยู่: จะขยายเสียงสะท้อนที่เหลือด้วย แนะนำปิดเมื่อใช้ลำโพง")
                .color(theme::AMBER),
        );
    }
    ui.label(RichText::new("กด 💾 บันทึก แล้วระบบเสียงจะเริ่มใหม่ด้วยค่าใหม่").small().weak());

    ui.add_space(14.0);
    ui.label(RichText::new("ระดับไมค์ตอนนี้").strong());
    super::hud::mic_meter(ui, app.levels.mic_raw(), app.levels.mic_clean());

    ui.add_space(14.0);
    ui.label(RichText::new("ทดสอบเสียง (audio-test)").strong());
    ui.label(
        RichText::new(
            "เงียบ 1.5 วินาที แล้วลำโพงจะเล่นเสียงคล้ายเสียงพูด 5 วินาที ระหว่างทดสอบอย่าพูด \
ใช้ลำโพง (ไม่ใช่หูฟัง) และเปิดเสียงระดับที่ใช้จริง",
        )
        .small()
        .weak(),
    );
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!app.audio_test_running, egui::Button::new("🧪  เริ่มทดสอบ"))
            .clicked()
        {
            app.audio_test_running = true;
            app.audio_test = None;
            app.send(AppCommand::AudioTest);
        }
        if app.audio_test_running {
            ui.spinner();
            ui.label("กำลังทดสอบ…");
        }
        if app.settings_dirty() {
            ui.label(RichText::new("ค่าที่แก้ยังไม่บันทึก: การทดสอบจะใช้ค่าเดิม").color(theme::AMBER));
        }
    });
    match &app.audio_test {
        None => {}
        Some(Err(e)) => {
            ui.label(RichText::new(format!("✖ {e}")).color(theme::RED));
        }
        Some(Ok(r)) => {
            egui::Grid::new("audio_report").num_columns(3).striped(true).spacing([24.0, 4.0]).show(ui, |ui| {
                ui.label("");
                ui.label(RichText::new("ไมค์ดิบ").strong());
                ui.label(RichText::new("หลังกรอง").strong());
                ui.end_row();
                ui.label("เสียงรบกวนพื้นหลัง");
                ui.label(format!("{:.1} dBFS", r.noise_raw_db));
                ui.label(format!("{:.1} dBFS", r.noise_clean_db));
                ui.end_row();
                ui.label("เสียงลำโพงที่ย้อนเข้าไมค์");
                ui.label(format!("{:.1} dBFS", r.echo_raw_db));
                ui.label(format!("{:.1} dBFS", r.echo_clean_db));
                ui.end_row();
            });
            let pass = r.erle_db >= crate::audio::test_run::ERLE_TARGET_DB;
            ui.label(
                RichText::new(format!("ตัดเสียงสะท้อนได้ (ERLE): {:.1} dB", r.erle_db))
                    .size(16.0)
                    .color(if pass { theme::GREEN } else { theme::AMBER }),
            );
            ui.label(&r.note);
            ui.horizontal(|ui| {
                if ui.button("▶ ฟังเสียงดิบ").clicked() {
                    app.send(AppCommand::PlayRecording { clean: false });
                }
                if ui.button("▶ ฟังหลังกรอง").clicked() {
                    app.send(AppCommand::PlayRecording { clean: true });
                }
                if ui.button("⏹ หยุด").clicked() {
                    app.send(AppCommand::StopSpeaking);
                }
            });
            ui.label(RichText::new(format!("ไฟล์: {}", r.dir.display())).small().weak());
        }
    }
}

/// Parse Claude-Desktop style `{"mcpServers": {...}}` (or just the inner object).
fn parse_mcp_json(
    text: &str,
) -> Result<Vec<(jarvis_core::config::McpServer, jarvis_core::config::McpSecret)>, String> {
    use jarvis_core::config::{McpSecret, McpServer};
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("JSON ไม่ถูกต้อง: {e}"))?;
    let servers = v.get("mcpServers").unwrap_or(&v);
    let obj = servers.as_object().ok_or("ไม่พบ mcpServers")?;
    let strs = |x: &serde_json::Value| -> std::collections::BTreeMap<String, String> {
        x.as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for (name, def) in obj {
        let url = def["url"].as_str().or(def["serverUrl"].as_str()).unwrap_or("");
        let server = McpServer {
            name: name.clone(),
            transport: if url.is_empty() { "stdio".into() } else { "http".into() },
            command: def["command"].as_str().unwrap_or("").to_string(),
            args: def["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            url: url.to_string(),
            ..Default::default()
        };
        let secret = McpSecret {
            env: strs(&def["env"]),
            headers: strs(&def["headers"]),
        };
        out.push((server, secret));
    }
    if out.is_empty() {
        return Err("ไม่มี server ใน JSON".into());
    }
    Ok(out)
}

fn kv_editor(
    ui: &mut Ui,
    id: &str,
    map: &mut std::collections::BTreeMap<String, String>,
    new_kv: &mut (String, String),
    key_hint: &str,
) {
    let mut remove = None;
    egui::Grid::new(id).num_columns(3).spacing([8.0, 4.0]).show(ui, |ui| {
        for (k, v) in map.iter_mut() {
            ui.label(RichText::new(k).monospace());
            ui.add(egui::TextEdit::singleline(v).password(true).desired_width(260.0));
            if ui.small_button("🗑").clicked() {
                remove = Some(k.clone());
            }
            ui.end_row();
        }
    });
    if let Some(k) = remove {
        map.remove(&k);
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut new_kv.0).hint_text(key_hint).desired_width(160.0));
        ui.add(egui::TextEdit::singleline(&mut new_kv.1).hint_text("ค่า").password(true).desired_width(220.0));
        if ui
            .add_enabled(!new_kv.0.trim().is_empty(), egui::Button::new("➕"))
            .clicked()
        {
            map.insert(new_kv.0.trim().to_string(), new_kv.1.clone());
            *new_kv = Default::default();
        }
    });
}

fn mcp(app: &mut JarvisApp, ui: &mut Ui) {
    use jarvis_core::config::{McpSecret, McpServer};
    heading(ui, "MCP servers");
    ui.label(
        RichText::new(
            "เพิ่มเครื่องมือให้ผู้ช่วยจาก MCP server (โปรแกรมในเครื่องแบบ stdio หรือ URL แบบ HTTP) \
ผู้ช่วยจะใช้ได้เฉพาะ tool ที่ติ๊กเลือกไว้ · ค่า env/header เก็บใน Windows Credential Manager",
        )
        .small()
        .weak(),
    );
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button("➕ เพิ่ม server").clicked() {
            let n = app.draft_cfg.mcp.len() + 1;
            app.draft_cfg.mcp.push(McpServer {
                name: format!("server{n}"),
                ..Default::default()
            });
        }
        let has_ha = app.draft_cfg.mcp.iter().any(|s| s.url.ends_with("/api/mcp"));
        if ui
            .add_enabled(!has_ha, egui::Button::new("🏠 เพิ่ม MCP ของ Home Assistant"))
            .on_hover_text("ใช้ URL และ token จากแท็บ Home Assistant")
            .clicked()
        {
            app.draft_cfg.mcp.push(McpServer {
                name: "ha".into(),
                transport: "http".into(),
                url: format!("{}/api/mcp", app.draft_cfg.home_assistant.base_url()),
                ..Default::default()
            });
            let mut secret = McpSecret::default();
            secret
                .headers
                .insert("Authorization".into(), format!("Bearer {}", app.draft_secrets.ha_token.trim()));
            app.draft_secrets.mcp.insert("ha".into(), secret);
        }
    });

    let mut remove = None;
    let n_servers = app.draft_cfg.mcp.len();
    for i in 0..n_servers {
        let original_name = app.draft_cfg.mcp[i].name.clone();
        ui.add_space(8.0);
        egui::Frame::new()
            .stroke(egui::Stroke::new(1.0, theme::CYAN_DIM))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                let server = &mut app.draft_cfg.mcp[i];
                ui.horizontal(|ui| {
                    ui.checkbox(&mut server.enabled, "");
                    ui.add(egui::TextEdit::singleline(&mut server.name).desired_width(140.0))
                        .on_hover_text("ชื่อสั้นๆ ภาษาอังกฤษ ใช้เป็นชื่อ tool (mcp_ชื่อ_...)");
                    ui.radio_value(&mut server.transport, "stdio".to_string(), "โปรแกรม (stdio)");
                    ui.radio_value(&mut server.transport, "http".to_string(), "URL (HTTP)");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("🗑 ลบ").clicked() {
                            remove = Some(i);
                        }
                    });
                });
                // Keep secrets attached when the server is renamed.
                if server.name != original_name {
                    if let Some(sec) = app.draft_secrets.mcp.remove(&original_name) {
                        app.draft_secrets.mcp.insert(server.name.clone(), sec);
                    }
                }
                let name = server.name.clone();
                let secret = app.draft_secrets.mcp.entry(name.clone()).or_default();
                let new_kv = app.mcp_new_kv.entry(name.clone()).or_default();
                if server.transport == "http" {
                    ui.horizontal(|ui| {
                        ui.label("URL");
                        ui.add(egui::TextEdit::singleline(&mut server.url).desired_width(420.0).hint_text("https://…/mcp"));
                    });
                    ui.label(RichText::new("HTTP headers (เช่น Authorization = Bearer …)").small());
                    kv_editor(ui, &format!("hdr{i}"), &mut secret.headers, new_kv, "ชื่อ header");
                } else {
                    ui.horizontal(|ui| {
                        ui.label("คำสั่ง");
                        ui.add(egui::TextEdit::singleline(&mut server.command).desired_width(200.0).hint_text("npx / uvx / C:\\…\\server.exe"));
                    });
                    let mut args = server.args.join("\n");
                    ui.label(RichText::new("arguments (บรรทัดละ 1 ค่า)").small());
                    if ui
                        .add(egui::TextEdit::multiline(&mut args).desired_rows(2).desired_width(420.0))
                        .changed()
                    {
                        server.args = args.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
                    }
                    ui.label(RichText::new("environment variables (API key ฯลฯ)").small());
                    kv_editor(ui, &format!("env{i}"), &mut secret.env, new_kv, "ชื่อตัวแปร");
                }

                ui.horizontal(|ui| {
                    let probing = app.mcp_probing.contains(&name);
                    if ui
                        .add_enabled(!probing, egui::Button::new("🔌 เชื่อมต่อและดู tools"))
                        .clicked()
                    {
                        app.mcp_probing.insert(name.clone());
                        let _ = app.cmd.send(crate::messages::AppCommand::McpProbe {
                            server: server.clone(),
                            secret: secret.clone(),
                        });
                    }
                    if probing {
                        ui.spinner();
                    }
                    ui.label(format!("เลือกไว้ {} tool", server.allowed_tools.len()));
                });
                match app.mcp_probe.get(&name) {
                    None => {}
                    Some(Err(e)) => {
                        ui.label(RichText::new(format!("✖ {e}")).color(theme::RED));
                    }
                    Some(Ok(tools)) => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("✔ พบ {} tools", tools.len())).color(theme::GREEN));
                            if ui.small_button("เลือกทั้งหมด").clicked() {
                                server.allowed_tools = tools.iter().map(|(n, _)| n.clone()).collect();
                            }
                            if ui.small_button("ไม่เลือก").clicked() {
                                server.allowed_tools.clear();
                            }
                        });
                        for (tool, desc) in tools {
                            let mut on = server.allowed_tools.contains(tool);
                            let short: String = desc.chars().take(90).collect();
                            if ui
                                .checkbox(&mut on, RichText::new(format!("{tool}  ·  {short}")).small())
                                .changed()
                            {
                                if on {
                                    server.allowed_tools.push(tool.clone());
                                } else {
                                    server.allowed_tools.retain(|t| t != tool);
                                }
                            }
                        }
                    }
                }
                if !server.allowed_tools.is_empty() && !app.mcp_probe.contains_key(&name) {
                    ui.label(RichText::new(server.allowed_tools.join(", ")).small().weak());
                }
            });
    }
    if let Some(i) = remove {
        let gone = app.draft_cfg.mcp.remove(i);
        app.draft_secrets.mcp.remove(&gone.name);
    }

    ui.add_space(14.0);
    ui.collapsing("📥 นำเข้าจาก JSON (รูปแบบ mcpServers ของ Claude Desktop)", |ui| {
        ui.add(
            egui::TextEdit::multiline(&mut app.mcp_import)
                .desired_rows(6)
                .desired_width(f32::INFINITY)
                .code_editor()
                .hint_text("{\"mcpServers\": {\"fs\": {\"command\": \"npx\", \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"C:\\\\Users\\\\me\\\\Documents\"]}}}"),
        );
        if ui.button("นำเข้า").clicked() {
            app.mcp_import_msg = Some(match parse_mcp_json(&app.mcp_import) {
                Ok(list) => {
                    let n = list.len();
                    for (server, secret) in list {
                        app.draft_cfg.mcp.retain(|s| s.name != server.name);
                        if !secret.is_empty() {
                            app.draft_secrets.mcp.insert(server.name.clone(), secret);
                        }
                        app.draft_cfg.mcp.push(server);
                    }
                    app.mcp_import.clear();
                    Ok(format!("นำเข้า {n} server แล้ว: กด 'เชื่อมต่อและดู tools' เพื่อเลือก tool แล้วบันทึก"))
                }
                Err(e) => Err(e),
            });
        }
        if let Some(m) = &app.mcp_import_msg {
            match m {
                Ok(t) => ui.label(RichText::new(t).color(theme::GREEN)),
                Err(e) => ui.label(RichText::new(e).color(theme::RED)),
            };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_desktop_mcp_json() {
        let list = parse_mcp_json(
            r#"{"mcpServers": {
                "fs": {"command": "npx", "args": ["-y", "pkg", "C:\\data"], "env": {"KEY": "v"}},
                "remote": {"url": "https://x/mcp", "headers": {"Authorization": "Bearer t"}}
            }}"#,
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        let fs = list.iter().find(|(s, _)| s.name == "fs").unwrap();
        assert_eq!(fs.0.transport, "stdio");
        assert_eq!(fs.0.args, vec!["-y", "pkg", "C:\\data"]);
        assert_eq!(fs.1.env["KEY"], "v");
        let r = list.iter().find(|(s, _)| s.name == "remote").unwrap();
        assert_eq!(r.0.transport, "http");
        assert_eq!(r.1.headers["Authorization"], "Bearer t");
        assert!(parse_mcp_json("nope").is_err());
    }
}

fn wake(app: &mut JarvisApp, ui: &mut Ui) {
    heading(ui, "คำปลุก (Wake word)");
    ui.label(
        RichText::new(
            "ฟังคำปลุกในเครื่องตลอดเวลา (ไม่ส่งเสียงออกนอกเครื่องจนกว่าจะได้ยินคำปลุก) \
ได้ยินแล้วจะมีเสียงติ๊ง แล้วพูดคำสั่งต่อได้เลย · เรียกชื่อตอนผู้ช่วยกำลังพูด = ให้หยุดพูด",
        )
        .small()
        .weak(),
    );
    ui.add_space(6.0);
    let w = &mut app.draft_cfg.wake;
    egui::Grid::new("wake").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
        ui.label("เปิดใช้");
        ui.checkbox(&mut w.enabled, "");
        ui.end_row();
        ui.label("คำปลุก");
        egui::ComboBox::from_id_salt("wake_kw")
            .selected_text(crate::wake::keyword_label(&w.keyword))
            .show_ui(ui, |ui| {
                for (k, l) in crate::wake::KEYWORDS {
                    ui.selectable_value(&mut w.keyword, k.to_string(), *l);
                }
                let custom = crate::wake::custom_keywords();
                if !custom.is_empty() {
                    ui.separator();
                    for (k, l) in custom {
                        ui.selectable_value(&mut w.keyword, k, format!("🎓 {l}"));
                    }
                }
            });
        ui.end_row();
        ui.label("");
        ui.horizontal(|ui| {
            if ui
                .small_button("📂 โฟลเดอร์โมเดลที่เทรนเอง")
                .on_hover_text("วางไฟล์ .onnx จาก notebook ของ openWakeWord ที่นี่ ชื่อไฟล์ = คำปลุก เช่น hey_my_home.onnx")
                .clicked()
            {
                let dir = crate::wake::wakeword_dir();
                let _ = std::fs::create_dir_all(&dir);
                #[cfg(windows)]
                let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                #[cfg(target_os = "macos")]
                let _ = std::process::Command::new("open").arg(&dir).spawn();
            }
            ui.label(RichText::new("วาง .onnx แล้วเปิดรายการคำปลุกใหม่").small().weak());
        });
        ui.end_row();
        ui.label("ความไว");
        ui.add(egui::Slider::new(&mut w.threshold, 0.2..=0.9).fixed_decimals(2))
            .on_hover_text("ต่ำ = ปลุกง่ายแต่อาจปลุกเองโดยไม่ได้เรียก · สูง = ต้องพูดชัด");
        ui.end_row();
        ui.label("เสียงติ๊งเมื่อได้ยิน");
        ui.checkbox(&mut w.chime, "");
        ui.end_row();
        ui.label("ฟังต่อหลังเงียบ");
        ui.add(egui::Slider::new(&mut app.draft_cfg.voice.idle_close_secs, 4..=30).suffix(" วินาที"))
            .on_hover_text("หลังเรียกคำปลุก ถ้าเงียบนานเท่านี้จะกลับไปรอคำปลุกใหม่");
        ui.end_row();
    });

    ui.add_space(12.0);
    ui.label(RichText::new("ทดสอบ: ลองพูดคำปลุก แถบควรพุ่งเกินเส้นเกณฑ์").strong());
    let score = app.levels.wake_score();
    let threshold = app.saved_cfg.wake.threshold;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(360.0, 18.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 4.0, theme::BG);
    let mut fill = rect;
    fill.set_width(rect.width() * score.clamp(0.0, 1.0));
    p.rect_filled(fill, 4.0, if score >= threshold { theme::GREEN } else { theme::CYAN_DIM });
    let x = rect.left() + rect.width() * threshold;
    p.line_segment(
        [egui::pos2(x, rect.top() - 2.0), egui::pos2(x, rect.bottom() + 2.0)],
        egui::Stroke::new(2.0, theme::AMBER),
    );
    ui.label(RichText::new(format!("คะแนนล่าสุด {score:.2} · เกณฑ์ {threshold:.2}")).small().weak());
    if !app.saved_cfg.wake.enabled {
        ui.label(RichText::new("ยังปิดอยู่: ติ๊กเปิดใช้แล้วกดบันทึก").color(theme::AMBER));
    }
    if app.settings_dirty() {
        ui.label(RichText::new("กด 💾 บันทึก เพื่อใช้ค่าใหม่").color(theme::AMBER));
    }
}
