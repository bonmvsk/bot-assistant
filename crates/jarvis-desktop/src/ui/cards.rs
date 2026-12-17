//! Visual answers: when a tool returns data worth looking at (weather, fuel, gold,
//! news), the conversation shows it as a card instead of leaving it to speech.

use super::{fx, theme};
use egui::{Align, Color32, Layout, RichText, Stroke, Ui, vec2};
use serde_json::Value;

const INK: Color32 = Color32::from_rgb(0xd8, 0xe6, 0xf0);
const UP: Color32 = Color32::from_rgb(0xff, 0x7a, 0x6b);
const DOWN: Color32 = theme::GREEN;

/// Tools whose results get a card.
pub fn has_card(tool: &str) -> bool {
    matches!(tool, "get_weather" | "get_oil_prices" | "get_gold_price" | "get_news" | "web_search")
}

pub fn show(ui: &mut Ui, tool: &str, v: &Value) {
    if v["ok"] == false {
        return;
    }
    let max_w = ui.available_width().min(560.0);
    ui.allocate_ui_with_layout(vec2(max_w, 0.0), Layout::top_down(Align::Min), |ui| {
        match tool {
            "get_weather" => weather(ui, v),
            "get_oil_prices" => oil(ui, v),
            "get_gold_price" => gold(ui, v),
            "get_news" => news(ui, v),
            "web_search" => search(ui, v),
            _ => {}
        }
    });
    ui.add_space(8.0);
}

fn f(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// "▲ 0.30" / "▼ 0.70" / "–". `up_is_bad`: a price you pay (fuel) rising is red;
/// a price of something you hold (gold) rising is green.
fn delta(ui: &mut Ui, d: f64, decimals: usize, up_is_bad: bool) {
    let (rise, fall) = if up_is_bad { (UP, DOWN) } else { (DOWN, UP) };
    let (txt, color) = if d > 0.0005 {
        (format!("▲ {:.*}", decimals, d), rise)
    } else if d < -0.0005 {
        (format!("▼ {:.*}", decimals, -d), fall)
    } else {
        ("–".to_string(), theme::DIM)
    };
    ui.label(RichText::new(txt).small().monospace().color(color));
}

fn footer(ui: &mut Ui, text: &str) {
    if !text.trim().is_empty() {
        ui.add_space(2.0);
        ui.label(RichText::new(text).small().color(theme::DIM));
    }
}

fn weather(ui: &mut Ui, v: &Value) {
    let c = &v["current"];
    let place = v["location"].as_str().unwrap_or("");
    fx::section(ui, &format!("อากาศ · {place}"), Some(("Open-Meteo", theme::DIM)), |ui| {
        ui.horizontal(|ui| {
            if let Some(t) = f(&c["temperature_c"]) {
                ui.label(RichText::new(format!("{t:.0}°")).size(40.0).monospace().strong().color(theme::CYAN));
            }
            ui.vertical(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(c["condition"].as_str().unwrap_or("")).size(16.0).color(INK));
                let mut bits = Vec::new();
                if let Some(x) = f(&c["feels_like_c"]) {
                    bits.push(format!("รู้สึก {x:.0}°"));
                }
                if let Some(x) = f(&c["humidity_pct"]) {
                    bits.push(format!("ชื้น {x:.0}%"));
                }
                if let Some(x) = f(&c["wind_kmh"]) {
                    bits.push(format!("ลม {x:.0} กม./ชม."));
                }
                ui.label(RichText::new(bits.join(" · ")).small().color(theme::DIM));
            });
        });
        // Hourly temperature curve with rain chance bars.
        if let Some(h) = v["hourly"].as_array().filter(|h| h.len() > 2) {
            ui.add_space(4.0);
            hourly_chart(ui, h);
        }
        if let Some(days) = v["daily"].as_array().filter(|d| !d.is_empty()) {
            ui.add_space(6.0);
            for d in days.iter().take(7) {
                ui.horizontal(|ui| {
                    let label = d["day"].as_str().filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| {
                        d["date"].as_str().and_then(|s| s.get(5..)).unwrap_or("").replace('-', "/")
                    });
                    ui.add_sized([62.0, 16.0], egui::Label::new(RichText::new(label).color(INK)));
                    ui.add_sized(
                        [120.0, 16.0],
                        egui::Label::new(RichText::new(d["condition"].as_str().unwrap_or("")).small().color(theme::DIM)).truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let (Some(lo), Some(hi)) = (f(&d["min_c"]), f(&d["max_c"])) {
                            ui.label(RichText::new(format!("{lo:.0}° / {hi:.0}°")).monospace().color(INK));
                        }
                        if let Some(r) = f(&d["rain_chance_pct"]) {
                            let col = if r >= 60.0 { theme::CYAN } else { theme::DIM };
                            ui.label(RichText::new(format!("ฝน {r:.0}%")).small().monospace().color(col));
                        }
                    });
                });
            }
        }
    });
}

fn hourly_chart(ui: &mut Ui, h: &[Value]) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let temps: Vec<f64> = h.iter().map(|r| f(&r["temp_c"]).unwrap_or(f64::NAN)).collect();
    let (lo, hi) = temps.iter().filter(|t| t.is_finite()).fold((f64::MAX, f64::MIN), |a, t| (a.0.min(*t), a.1.max(*t)));
    if lo > hi {
        return;
    }
    let plot = egui::Rect::from_min_max(rect.left_top() + vec2(4.0, 12.0), rect.right_bottom() - vec2(4.0, 14.0));
    let n = h.len();
    let x = |i: usize| plot.left() + plot.width() * i as f32 / (n - 1) as f32;
    let span = (hi - lo).max(2.0);
    let y = |t: f64| plot.bottom() - ((t - lo) / span) as f32 * plot.height();
    let font = egui::FontId::monospace(9.0);
    for (i, r) in h.iter().enumerate() {
        if let Some(rain) = f(&r["rain_chance_pct"]) {
            let bh = plot.height() * (rain / 100.0) as f32;
            let w = (plot.width() / n as f32 - 2.0).max(1.0);
            let bar = egui::Rect::from_min_max(egui::pos2(x(i) - w / 2.0, plot.bottom() - bh), egui::pos2(x(i) + w / 2.0, plot.bottom()));
            p.rect_filled(bar, 1.0, theme::CYAN.gamma_multiply(0.18));
        }
        if i % 3 == 0 {
            if let Some(t) = r["time"].as_str() {
                p.text(egui::pos2(x(i), rect.bottom()), egui::Align2::CENTER_BOTTOM, t.get(..2).unwrap_or(t), font.clone(), theme::DIM);
            }
        }
    }
    let line: Vec<_> = temps.iter().enumerate().filter(|(_, t)| t.is_finite()).map(|(i, t)| egui::pos2(x(i), y(*t))).collect();
    p.add(egui::Shape::line(line.clone(), Stroke::new(1.8, theme::AMBER)));
    // Label the warmest and coolest hours.
    for target in [hi, lo] {
        if let Some(i) = temps.iter().position(|t| *t == target) {
            p.text(egui::pos2(x(i), y(target) - 3.0), egui::Align2::CENTER_BOTTOM, format!("{target:.0}°"), font.clone(), INK);
        }
    }
}

fn oil(ui: &mut Ui, v: &Value) {
    let station = v["station"].as_str().unwrap_or("");
    fx::section(ui, "ราคาน้ำมัน (บาท/ลิตร)", Some((station, theme::DIM)), |ui| {
        let rows = v["prices_baht_per_litre"].as_array().cloned().unwrap_or_default();
        let any_tomorrow = rows.iter().any(|r| f(&r["change_tomorrow"]).is_some_and(|d| d.abs() > 0.0005));
        ui.horizontal(|ui| {
            ui.label(RichText::new("ชนิด").small().color(theme::DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if any_tomorrow {
                    ui.add_sized([64.0, 14.0], egui::Label::new(RichText::new("พรุ่งนี้").small().color(theme::DIM)));
                }
                ui.add_sized([64.0, 14.0], egui::Label::new(RichText::new("ครั้งก่อน").small().color(theme::DIM)));
                ui.add_sized([64.0, 14.0], egui::Label::new(RichText::new("วันนี้").small().color(theme::DIM)));
            });
        });
        for (i, r) in rows.iter().enumerate() {
            let bg = if i % 2 == 0 { theme::LINE.gamma_multiply(0.25) } else { Color32::TRANSPARENT };
            egui::Frame::new().fill(bg).inner_margin(egui::Margin::symmetric(4, 2)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(r["name"].as_str().unwrap_or("")).color(INK));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if any_tomorrow {
                            ui.allocate_ui(vec2(64.0, 16.0), |ui| match f(&r["change_tomorrow"]) {
                                Some(d) if d.abs() > 0.0005 => {
                                    ui.label(RichText::new(format!("{:.2}", f(&r["tomorrow"]).unwrap_or(0.0))).monospace().color(if d > 0.0 { UP } else { DOWN }));
                                }
                                _ => {
                                    ui.label(RichText::new("–").small().color(theme::DIM));
                                }
                            });
                        }
                        ui.allocate_ui(vec2(64.0, 16.0), |ui| delta(ui, f(&r["change_since_last"]).unwrap_or(0.0), 2, true));
                        ui.allocate_ui(vec2(64.0, 16.0), |ui| {
                            ui.label(RichText::new(format!("{:.2}", f(&r["today"]).unwrap_or(0.0))).monospace().strong().color(theme::CYAN));
                        });
                    });
                });
            });
        }
        footer(ui, v["effective"].as_str().unwrap_or(""));
    });
}

fn gold(ui: &mut Ui, v: &Value) {
    fx::section(ui, "ราคาทองคำ 96.5%", Some(("สมาคมค้าทองคำ", theme::DIM)), |ui| {
        let gold = Color32::from_rgb(0xf2, 0xc9, 0x4c);
        let block = |ui: &mut Ui, title: &str, a_label: &str, a: Option<f64>, b_label: &str, b: Option<f64>| {
            ui.label(RichText::new(title).strong().color(gold));
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 8.0) / 2.0;
                fx::tile(ui, w, a_label, &a.map(fx::thousands).unwrap_or_else(|| "–".into()), "฿", INK);
                fx::tile(ui, w, b_label, &b.map(fx::thousands).unwrap_or_else(|| "–".into()), "฿", gold);
            });
        };
        block(ui, "ทองคำแท่ง", "รับซื้อ", f(&v["bar"]["buy"]), "ขายออก", f(&v["bar"]["sell"]));
        ui.add_space(4.0);
        block(ui, "ทองรูปพรรณ", "รับซื้อ (ฐานภาษี)", f(&v["ornament"]["tax_base_buy"]), "ขายออก", f(&v["ornament"]["sell"]));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("เทียบเมื่อวาน").small().color(theme::DIM));
            delta(ui, f(&v["change_since_yesterday"]).unwrap_or(0.0), 0, false);
            ui.label(RichText::new("· ประกาศก่อนหน้า").small().color(theme::DIM));
            delta(ui, f(&v["change_since_last_announcement"]).unwrap_or(0.0), 0, false);
        });
        footer(ui, v["announced"].as_str().unwrap_or(""));
    });
}

fn search(ui: &mut Ui, v: &Value) {
    let q = v["query"].as_str().unwrap_or("").trim();
    let tag = if v["grounded"] == true { ("Google Search", theme::DIM) } else { ("ยังไม่ยืนยันแหล่งที่มา", theme::AMBER) };
    fx::section(ui, &format!("ค้นเว็บ · {q}"), Some(tag), |ui| {
        ui.label(RichText::new(v["answer"].as_str().unwrap_or("")).size(15.0).color(INK));
        let sources = v["sources"].as_array().cloned().unwrap_or_default();
        if !sources.is_empty() {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("แหล่งที่มา").small().color(theme::DIM));
                for s in &sources {
                    let title = s["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("ลิงก์");
                    let url = s["url"].as_str().unwrap_or("");
                    let chip = egui::Button::new(RichText::new(title).small().color(theme::CYAN))
                        .fill(theme::LINE.gamma_multiply(0.35))
                        .stroke(Stroke::NONE);
                    if ui.add(chip).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("เปิดในเบราว์เซอร์").clicked()
                        && !url.is_empty()
                    {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                    }
                }
            });
        }
    });
}

fn news(ui: &mut Ui, v: &Value) {
    let q = v["query"].as_str().unwrap_or("").trim();
    let title = if q.is_empty() { "ข่าวล่าสุด".to_string() } else { format!("ข่าว · {q}") };
    fx::section(ui, &title, Some(("Google News", theme::DIM)), |ui| {
        let items = v["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            ui.label(RichText::new("ไม่พบข่าว").color(theme::DIM));
        }
        for (i, it) in items.iter().enumerate() {
            if i > 0 {
                ui.add_space(2.0);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 0.0, theme::LINE.gamma_multiply(0.6));
                ui.add_space(2.0);
            }
            let headline = it["title"].as_str().unwrap_or("");
            let link = it["link"].as_str().unwrap_or("");
            let resp = ui.add(
                egui::Label::new(RichText::new(headline).color(INK)).sense(egui::Sense::click()).wrap(),
            );
            if !link.is_empty() {
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("เปิดข่าวในเบราว์เซอร์");
                if resp.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                }
            }
            ui.label(
                RichText::new(format!("{} · {}", it["source"].as_str().unwrap_or(""), it["published"].as_str().unwrap_or("")))
                    .small()
                    .color(theme::DIM),
            );
        }
    });
}
