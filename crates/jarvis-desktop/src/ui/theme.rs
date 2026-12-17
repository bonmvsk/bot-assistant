//! Iron-Man-ish dark theme and a Thai-capable font.

use egui::{Color32, FontData, FontFamily, FontInsert, InsertFontFamily, epaint::text::FontPriority};

pub const CYAN: Color32 = Color32::from_rgb(0x38, 0xd9, 0xff);
pub const CYAN_DIM: Color32 = Color32::from_rgb(0x12, 0x4e, 0x63);
pub const AMBER: Color32 = Color32::from_rgb(0xff, 0xb3, 0x3b);
pub const RED: Color32 = Color32::from_rgb(0xff, 0x55, 0x55);
pub const GREEN: Color32 = Color32::from_rgb(0x4c, 0xe0, 0x8a);
pub const BG: Color32 = Color32::from_rgb(0x07, 0x0d, 0x14);
pub const PANEL: Color32 = Color32::from_rgb(0x0d, 0x17, 0x22);
/// Telemetry cards on the HUD.
pub const CARD: Color32 = Color32::from_rgb(0x09, 0x12, 0x1b);
/// Hairlines, unlit segments.
pub const LINE: Color32 = Color32::from_rgb(0x1d, 0x33, 0x46);
/// Captions and units.
pub const DIM: Color32 = Color32::from_rgb(0x7f, 0x96, 0xab);
pub const VIOLET: Color32 = Color32::from_rgb(0xb0, 0x8c, 0xff);

/// Windows fonts that contain Thai glyphs, in order of preference.
const THAI_FONTS: &[&str] = &[
    r"C:\Windows\Fonts\LeelawUI.ttf",
    r"C:\Windows\Fonts\leelawad.ttf",
    r"C:\Windows\Fonts\tahoma.ttf",
];

pub fn install(ctx: &egui::Context) {
    for path in THAI_FONTS {
        if let Ok(bytes) = std::fs::read(path) {
            ctx.add_font(FontInsert {
                name: "thai".into(),
                data: FontData::from_owned(bytes),
                families: vec![
                    InsertFontFamily {
                        family: FontFamily::Proportional,
                        priority: FontPriority::Lowest,
                    },
                    InsertFontFamily {
                        family: FontFamily::Monospace,
                        priority: FontPriority::Lowest,
                    },
                ],
            });
            break;
        }
    }

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = BG;
    visuals.selection.bg_fill = CYAN_DIM;
    visuals.selection.stroke.color = CYAN;
    visuals.hyperlink_color = CYAN;
    visuals.widgets.hovered.bg_stroke.color = CYAN;
    // Hints and captions: the default weak grey is unreadable on this background.
    visuals.weak_text_color = Some(Color32::from_rgb(0x8f, 0xa3, 0xb5));
    // Outline idle inputs and buttons so a text field on BG still reads as a field.
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(0x24, 0x36, 0x48));
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.visuals = visuals;
        s.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(11.0));
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}
