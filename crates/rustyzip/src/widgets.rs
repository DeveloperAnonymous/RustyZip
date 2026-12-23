use eframe::egui::{
    Button, Color32, CornerRadius, Margin, Painter, Rect, RichText, Sense, Sides, Stroke, TextEdit, Ui, Vec2, pos2,
    vec2,
};

use crate::theme::{
    BACKGROUND, BORDER, CONTROL_ROUNDING, PANEL, RUST, SMALL_SIZE, TEXT, TRACK, VERDIGRIS_LIGHT, bold, regular,
    semibold,
};

const ACTION_SIZE: f32 = 15.0;
const ACTION_ROUNDING: u8 = 10;
const FIELD_MARGIN: Margin = Margin::symmetric(12, 9);
const SLIDER_HEIGHT: f32 = 28.0;
const SLIDER_TRACK_HEIGHT: f32 = 4.0;
const KNOB_RADIUS: f32 = 11.0;
const KNOB_STROKE: f32 = 2.0;
const SPARKLINE_STROKE: f32 = 2.0;
const SPARKLINE_INSET: f32 = 2.0;

pub fn accent_button(label: &str) -> Button<'static> {
    let text = RichText::new(label.to_owned()).font(bold(ACTION_SIZE)).color(BACKGROUND);

    Button::new(text).fill(RUST).stroke(Stroke::NONE).corner_radius(CornerRadius::same(ACTION_ROUNDING))
}

pub fn light_button(label: &str) -> Button<'static> {
    let text = RichText::new(label.to_owned()).color(BACKGROUND);

    Button::new(text).fill(TEXT).stroke(Stroke::NONE)
}

pub fn outlined_button(label: &str) -> Button<'static> {
    Button::new(RichText::new(label.to_owned()).font(regular(SMALL_SIZE + 1.0)))
        .fill(PANEL)
        .stroke(Stroke::new(1.0, BORDER))
}

pub fn text_field(text: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(text).margin(FIELD_MARGIN).desired_width(f32::INFINITY)
}

pub fn password_field(text: &mut String) -> TextEdit<'_> {
    text_field(text).password(true)
}

pub fn field_label(ui: &mut Ui, label: &str) {
    ui.label(RichText::new(label).font(semibold(SMALL_SIZE)));
}

/// A line with a text at either end, no higher than they are.
pub fn show_ends(ui: &mut Ui, left: RichText, right: RichText) {
    Sides::new().height(0.0).show(ui, |ui| ui.label(left), |ui| ui.label(right));
}

pub struct Bar {
    pub fraction: f32,
    pub color: Color32,
}

impl Bar {
    pub fn show(&self, ui: &mut Ui, size: Vec2) {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        self.paint(ui.painter(), rect);
    }

    pub fn paint(&self, painter: &Painter, rect: Rect) {
        let rounding = CornerRadius::same((rect.height() / 2.0) as u8);
        let filled = Rect::from_min_size(rect.min, vec2(rect.width() * self.fraction.clamp(0.0, 1.0), rect.height()));
        painter.rect_filled(rect, rounding, TRACK);
        painter.rect_filled(filled, rounding, self.color);
    }
}

pub fn show_stop_slider(ui: &mut Ui, current: usize, last_stop: usize) -> usize {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), SLIDER_HEIGHT), Sense::click_and_drag());
    let travel = rect.shrink2(vec2(KNOB_RADIUS, 0.0));
    let picked = match response.interact_pointer_pos() {
        Some(pointer) => nearest_stop((pointer.x - travel.left()) / travel.width(), last_stop),
        None => current,
    };
    let knob = pos2(travel.left() + travel.width() * picked as f32 / last_stop as f32, rect.center().y);
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), SLIDER_TRACK_HEIGHT));
    Bar { fraction: (knob.x - track.left()) / track.width(), color: RUST }.paint(ui.painter(), track);
    ui.painter().circle_filled(knob, KNOB_RADIUS, PANEL);
    ui.painter().circle_stroke(knob, KNOB_RADIUS - KNOB_STROKE / 2.0, Stroke::new(KNOB_STROKE, RUST));

    picked
}

fn nearest_stop(position: f32, last_stop: usize) -> usize {
    (position.clamp(0.0, 1.0) * last_stop as f32).round() as usize
}

pub fn show_sparkline(ui: &mut Ui, values: &[f64], size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());

    let peak = values.iter().copied().fold(0.0, f64::max);
    if values.len() < 2 || peak <= 0.0 {
        return;
    }

    let area = rect.shrink(SPARKLINE_INSET);
    let step = area.width() / (values.len() - 1) as f32;
    let points = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            pos2(area.left() + step * index as f32, area.bottom() - area.height() * (value / peak) as f32)
        })
        .collect();
    ui.painter().line(points, Stroke::new(SPARKLINE_STROKE, VERDIGRIS_LIGHT));
}

pub fn control_rounding() -> CornerRadius {
    CornerRadius::same(CONTROL_ROUNDING)
}
