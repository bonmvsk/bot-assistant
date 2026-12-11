//! First-run wizard: Gemini key → Home Assistant → speaker check.

use super::{JarvisApp, TestState, settings::test_label, theme};
use crate::messages::AppCommand;
use egui::RichText;

const STEPS: usize = 3;

pub fn show(app: &mut JarvisApp, ui: &mut egui::Ui) {
    let Some(step) = app.wizard_step else { return };
    let mut next_step = Some(step);

    egui::Modal::new(egui::Id::unique("wizard")).show(ui.ctx(), |ui| {
        ui.set_width(520.0);
        ui.label(
            RichText::new(format!("ตั้งค่าครั้งแรก  ({}/{STEPS})", step + 1))
                .size(20.0)
                .color(theme::CYAN),
        );
        ui.add_space(10.0);
        match step {
            0 => {
                ui.label("1. ใส่ Gemini API key สำหรับโมเดลเสียง");
                ui.hyperlink_to("รับ API key ฟรีที่ Google AI Studio", "https://aistudio.google.com/apikey");
                ui.add(
                    egui::TextEdit::singleline(&mut app.draft_secrets.gemini_api_key)
                        .password(true)
                        .desired_width(480.0)
                        .hint_text("AIza…"),
                );
                ui.horizontal(|ui| {
                    if ui.button("🧪 ทดสอบ").clicked() {
                        app.gemini_test = TestState::Running;
                        app.send(AppCommand::TestGemini {
                            api_key: app.draft_secrets.gemini_api_key.clone(),
                            model: app.draft_cfg.voice.model.clone(),
                        });
                    }
                    test_label(ui, &app.gemini_test);
                });
            }
            1 => {
                ui.label("2. เชื่อมต่อ Home Assistant (ข้ามได้ ตั้งทีหลังในหน้าตั้งค่า)");
                ui.label("URL");
                ui.add(
                    egui::TextEdit::singleline(&mut app.draft_cfg.home_assistant.url)
                        .desired_width(480.0),
                );
                ui.label("Long-lived access token");
                ui.add(
                    egui::TextEdit::singleline(&mut app.draft_secrets.ha_token)
                        .password(true)
                        .desired_width(480.0),
                );
                ui.horizontal(|ui| {
                    if ui.button("🧪 ทดสอบ").clicked() {
                        app.ha_test = TestState::Running;
                        app.send(AppCommand::TestHomeAssistant {
                            url: app.draft_cfg.home_assistant.url.clone(),
                            token: app.draft_secrets.ha_token.clone(),
                        });
                    }
                    test_label(ui, &app.ha_test);
                });
            }
            _ => {
                ui.label("3. ทดสอบลำโพง: กดแล้วควรได้ยินเสียง \"ติ๊ง-ต่อง\"");
                if ui.button("🔊 เล่นเสียงทดสอบ").clicked() {
                    app.send(AppCommand::TestSpeaker);
                }
                ui.add_space(8.0);
                ui.label("ลองพูดใกล้ไมค์ แถบด้านล่างควรขยับ:");
                super::hud::mic_meter(ui, app.levels.mic_raw(), app.levels.mic_clean());
                ui.label(
                    RichText::new("ทดสอบการตัดเสียงสะท้อนแบบละเอียดได้ที่ ตั้งค่า → เสียง / ไมค์")
                        .small()
                        .weak(),
                );
            }
        }
        ui.add_space(14.0);
        ui.separator();
        ui.horizontal(|ui| {
            if step > 0 && ui.button("◀ ย้อนกลับ").clicked() {
                next_step = Some(step - 1);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if step + 1 < STEPS {
                    if ui.button("ถัดไป ▶").clicked() {
                        next_step = Some(step + 1);
                    }
                } else if ui.button("✔ เสร็จสิ้น").clicked() {
                    app.draft_cfg.setup_done = true;
                    app.apply_settings();
                    next_step = None;
                }
                if ui.button("ข้ามไปก่อน").clicked() {
                    app.draft_cfg.setup_done = true;
                    app.apply_settings();
                    next_step = None;
                }
            });
        });
    });
    app.wizard_step = next_step;
}
