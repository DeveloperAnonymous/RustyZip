use std::sync::Arc;

use eframe::egui::style::WidgetVisuals;
use eframe::egui::{
    Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Style, TextStyle,
    ThemePreference, Visuals, vec2,
};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x1E, 0x22, 0x27);
pub const PANEL: Color32 = Color32::from_rgb(0x23, 0x28, 0x2E);
pub const RAISED: Color32 = Color32::from_rgb(0x2A, 0x30, 0x37);
pub const RAISED_HOVER: Color32 = Color32::from_rgb(0x32, 0x39, 0x41);
pub const LINE: Color32 = Color32::from_rgb(0x34, 0x3A, 0x41);
pub const BORDER: Color32 = Color32::from_rgb(0x3D, 0x44, 0x4C);
pub const TRACK: Color32 = Color32::from_rgb(0x2E, 0x34, 0x3B);
pub const TEXT: Color32 = Color32::from_rgb(0xE7, 0xE9, 0xEC);
pub const MUTED: Color32 = Color32::from_rgb(0x9A, 0xA3, 0xAD);
pub const FAINT: Color32 = Color32::from_rgb(0x7D, 0x87, 0x92);
pub const SELECTED_ROW: Color32 = Color32::from_rgb(0x2E, 0x3A, 0x3A);
pub const ROW_HOVER: Color32 = Color32::from_rgb(0x26, 0x2C, 0x32);
pub const RUST: Color32 = Color32::from_rgb(0xE0, 0x6A, 0x35);
pub const VERDIGRIS: Color32 = Color32::from_rgb(0x4F, 0xB0, 0x9C);
pub const VERDIGRIS_LIGHT: Color32 = Color32::from_rgb(0x7F, 0xCD, 0xBB);
pub const CHIP_FILL: Color32 = Color32::from_rgb(0x2B, 0x24, 0x20);
pub const CHIP_TEXT: Color32 = Color32::from_rgb(0xF2, 0xC3, 0xA8);
pub const ERROR: Color32 = Color32::from_rgb(0xF0, 0x8A, 0x7A);
pub const WARNING: Color32 = Color32::from_rgb(0xE8, 0xC1, 0x6A);

pub const DISPLAY_SIZE: f32 = 44.0;
pub const H1_SIZE: f32 = 30.0;
pub const H2_SIZE: f32 = 18.0;
pub const BODY_SIZE: f32 = 14.0;
pub const SMALL_SIZE: f32 = 13.0;
pub const CAPTION_SIZE: f32 = 12.5;

pub const HAIRLINE: f32 = 1.0;
pub const CONTROL_HEIGHT: f32 = 34.0;
pub const CONTROL_ROUNDING: u8 = 8;
pub const DIALOG_ROUNDING: u8 = 12;

const REGULAR: &str = "InstrumentSans-Regular";
const SEMIBOLD: &str = "InstrumentSans-SemiBold";
const BOLD: &str = "InstrumentSans-Bold";
const SEMIBOLD_FAMILY: &str = "semibold";
const BOLD_FAMILY: &str = "bold";
const ITEM_SPACING: [f32; 2] = [8.0, 8.0];
const BUTTON_PADDING: [f32; 2] = [14.0, 7.0];
const TEXT_SELECTION_ALPHA: u8 = 90;

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD_FAMILY.into()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD_FAMILY.into()))
}

pub fn apply(ctx: &Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(ThemePreference::Dark);
    ctx.all_styles_mut(restyle);
}

/// The digits of these fonts all have the same width, so that numbers do not move while they
/// change. `scripts/tabular_digits.py` makes that of the original fonts.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallbacks = fonts.families[&FontFamily::Proportional].clone();
    let weights = [
        (REGULAR, regular(BODY_SIZE).family, &include_bytes!("../assets/fonts/InstrumentSans-Regular.ttf")[..]),
        (SEMIBOLD, semibold(BODY_SIZE).family, &include_bytes!("../assets/fonts/InstrumentSans-SemiBold.ttf")[..]),
        (BOLD, bold(BODY_SIZE).family, &include_bytes!("../assets/fonts/InstrumentSans-Bold.ttf")[..]),
    ];

    for (name, family, bytes) in weights {
        fonts.font_data.insert(name.to_string(), Arc::new(FontData::from_static(bytes)));
        let stack = std::iter::once(name.to_string()).chain(fallbacks.clone()).collect();
        fonts.families.insert(family, stack);
    }

    fonts
}

fn restyle(style: &mut Style) {
    style.visuals = visuals();
    style.spacing.item_spacing = vec2(ITEM_SPACING[0], ITEM_SPACING[1]);
    style.spacing.button_padding = vec2(BUTTON_PADDING[0], BUTTON_PADDING[1]);
    style.spacing.interact_size.y = CONTROL_HEIGHT;
    style.text_styles = [
        (TextStyle::Heading, bold(H2_SIZE)),
        (TextStyle::Body, regular(BODY_SIZE)),
        (TextStyle::Button, semibold(BODY_SIZE)),
        (TextStyle::Small, regular(CAPTION_SIZE)),
        (TextStyle::Monospace, FontId::monospace(SMALL_SIZE)),
    ]
    .into();
}

fn visuals() -> Visuals {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = PANEL;
    visuals.window_stroke = Stroke::new(HAIRLINE, LINE);
    visuals.window_corner_radius = CornerRadius::same(DIALOG_ROUNDING);
    visuals.menu_corner_radius = CornerRadius::same(CONTROL_ROUNDING);
    visuals.extreme_bg_color = RAISED;
    visuals.text_edit_bg_color = Some(RAISED);
    visuals.hyperlink_color = VERDIGRIS_LIGHT;
    visuals.error_fg_color = ERROR;
    visuals.warn_fg_color = WARNING;
    visuals.selection.bg_fill =
        Color32::from_rgba_unmultiplied(VERDIGRIS.r(), VERDIGRIS.g(), VERDIGRIS.b(), TEXT_SELECTION_ALPHA);
    visuals.selection.stroke = Stroke::new(HAIRLINE, VERDIGRIS_LIGHT);
    visuals.widgets.noninteractive = widget(PANEL, LINE);
    visuals.widgets.inactive = widget(RAISED, BORDER);
    visuals.widgets.hovered = widget(RAISED_HOVER, BORDER);
    visuals.widgets.active = widget(RAISED_HOVER, MUTED);
    visuals.widgets.open = widget(RAISED_HOVER, BORDER);

    visuals
}

fn widget(fill: Color32, border: Color32) -> WidgetVisuals {
    WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(HAIRLINE, border),
        corner_radius: CornerRadius::same(CONTROL_ROUNDING),
        fg_stroke: Stroke::new(HAIRLINE, TEXT),
        expansion: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::text_width;

    #[test]
    fn digits_are_of_the_same_width() {
        for font in [regular(H2_SIZE), semibold(H2_SIZE), bold(H2_SIZE)] {
            let width = |digit: char| text_width(&String::from(digit).repeat(10), font.clone());

            assert!(('1'..='9').all(|digit| width(digit) == width('0')), "{font:?}");
        }
    }
}
