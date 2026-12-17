//! Painted HUD pieces: bracketed panels, segment meters, the power curve.

use super::theme;
use egui::{Align2, Color32, FontId, Rect, RichText, Stroke, Ui, pos2, vec2};

/// "2215.4" -> "2,215".
pub fn thousands(v: f64) -> String {
    let n = v.round() as i64;
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// Watts as ("1.15", "kW") or ("850", "W").
pub fn watts(w: f64) -> (String, &'static str) {
    if w >= 1000.0 { (format!("{:.2}", w / 1000.0), "kW") } else { (format!("{:.0}", w.max(0.0)), "W") }
}

/// L-shaped accents on the four corners of `rect`.
pub fn brackets(p: &egui::Painter, rect: Rect, color: Color32, len: f32) {
    let s = Stroke::new(1.5, color);
    let r = rect.shrink(0.5);
    for (c, dx, dy) in [
        (r.left_top(), 1.0, 1.0),
        (r.right_top(), -1.0, 1.0),
        (r.left_bottom(), 1.0, -1.0),
        (r.right_bottom(), -1.0, -1.0),
    ] {
        p.line_segment([c, pos2(c.x + len * dx, c.y)], s);
        p.line_segment([c, pos2(c.x, c.y + len * dy)], s);
    }
}

/// A titled panel with corner brackets. `tag` is a short right-aligned note.
pub fn section(ui: &mut Ui, title: &str, tag: Option<(&str, Color32)>, add: impl FnOnce(&mut Ui)) {
    let resp = egui::Frame::new()
        .fill(theme::CARD)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 14.0), egui::Sense::hover());
                let c = r.center();
                ui.painter().add(egui::Shape::convex_polygon(
                    vec![pos2(c.x, c.y - 4.0), pos2(c.x + 4.0, c.y), pos2(c.x, c.y + 4.0), pos2(c.x - 4.0, c.y)],
                    theme::CYAN,
                    Stroke::NONE,
                ));
                ui.label(RichText::new(title).size(12.5).strong().color(theme::CYAN));
                if let Some((t, color)) = tag {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(t).small().color(color));
                    });
                }
            });
            ui.add_space(2.0);
            add(ui);
        })
        .response;
    let p = ui.painter();
    p.line_segment(
        [resp.rect.left_top() + vec2(14.0, 0.5), resp.rect.right_top() + vec2(-14.0, 0.5)],
        Stroke::new(1.0, theme::LINE),
    );
    brackets(p, resp.rect, theme::CYAN.gamma_multiply(0.7), 9.0);
}

/// A row of small segments, `frac` of them lit.
pub fn segments(ui: &mut Ui, frac: f32, color: Color32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let n = ((rect.width() / 9.0) as usize).clamp(8, 48);
    let w = rect.width() / n as f32;
    let lit = (frac.clamp(0.0, 1.0) * n as f32).round() as usize;
    for i in 0..n {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * w, rect.top()), vec2(w - 2.0, height));
        ui.painter().rect_filled(r, 1.0, if i < lit { color } else { theme::LINE.gamma_multiply(0.8) });
    }
}

/// A thin proportional bar.
pub fn bar(ui: &mut Ui, frac: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 1.5, theme::LINE.gamma_multiply(0.7));
    let mut f = rect;
    f.set_width(rect.width() * frac.clamp(0.0, 1.0));
    ui.painter().rect_filled(f, 1.5, color);
}

/// Label over a big value with a unit, as one tile of a row.
pub fn tile(ui: &mut Ui, width: f32, label: &str, value: &str, unit: &str, color: Color32) {
    ui.allocate_ui(vec2(width, 40.0), |ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(label).small().color(theme::DIM));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.label(RichText::new(value).size(17.0).monospace().strong().color(color));
                ui.label(RichText::new(unit).small().color(theme::DIM));
            });
        });
    });
}

/// Today's power curve over 0-24 h. `pts` = (hour of day, kW).
pub fn day_curve(ui: &mut Ui, pts: &[[f64; 2]], height: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let plot = Rect::from_min_max(rect.left_top() + vec2(22.0, 4.0), rect.right_bottom() - vec2(4.0, 13.0));
    let peak = pts.iter().map(|q| q[1]).fold(0.0f64, f64::max);
    let top = [0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 15.0, 20.0]
        .into_iter()
        .find(|n| *n >= peak * 1.1)
        .unwrap_or((peak * 1.1).ceil());
    let x = |h: f64| plot.left() + (h / 24.0) as f32 * plot.width();
    let y = |v: f64| plot.bottom() - (v / top) as f32 * plot.height();
    let font = FontId::monospace(9.0);
    for k in [0.0, 0.5, 1.0] {
        let yy = y(top * k);
        p.line_segment([pos2(plot.left(), yy), pos2(plot.right(), yy)], Stroke::new(1.0, theme::LINE.gamma_multiply(0.6)));
        let label = if (top * k).fract() == 0.0 { format!("{:.0}", top * k) } else { format!("{:.1}", top * k) };
        p.text(pos2(plot.left() - 4.0, yy), Align2::RIGHT_CENTER, label, font.clone(), theme::DIM);
    }
    for h in [0, 6, 12, 18, 24] {
        let xx = x(h as f64);
        p.line_segment([pos2(xx, plot.top()), pos2(xx, plot.bottom())], Stroke::new(1.0, theme::LINE.gamma_multiply(0.35)));
        p.text(pos2(xx, rect.bottom()), Align2::CENTER_BOTTOM, format!("{h:02}"), font.clone(), theme::DIM);
    }
    if pts.len() < 2 {
        p.text(plot.center(), Align2::CENTER_CENTER, "กำลังรวบรวมข้อมูลวันนี้", FontId::proportional(11.0), theme::DIM);
        return;
    }
    let line: Vec<_> = pts.iter().map(|q| pos2(x(q[0]), y(q[1]))).collect();
    // Area under the curve, one convex quad per step.
    let fill = color.gamma_multiply(0.16);
    for w in line.windows(2) {
        p.add(egui::Shape::convex_polygon(
            vec![w[0], w[1], pos2(w[1].x, plot.bottom()), pos2(w[0].x, plot.bottom())],
            fill,
            Stroke::NONE,
        ));
    }
    p.add(egui::Shape::line(line.clone(), Stroke::new(1.6, color)));
    if let Some(last) = line.last() {
        p.circle_filled(*last, 5.0, color.gamma_multiply(0.25));
        p.circle_filled(*last, 2.5, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_numbers() {
        assert_eq!(thousands(2215.4), "2,215");
        assert_eq!(thousands(999.0), "999");
        assert_eq!(thousands(1234567.0), "1,234,567");
        assert_eq!(thousands(-1500.0), "-1,500");
        assert_eq!(watts(1154.0), ("1.15".to_string(), "kW"));
        assert_eq!(watts(332.4), ("332".to_string(), "W"));
    }
}
