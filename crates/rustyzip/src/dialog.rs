use eframe::egui::{ComboBox, Context, CornerRadius, Frame, Id, Margin, Modal, RichText, Stroke, Ui};

use crate::theme::{DIALOG_ROUNDING, ERROR, H2_SIZE, LINE, PANEL, bold};
use crate::widgets::light_button;

const DIALOG_WIDTH: f32 = 460.0;
const DIALOG_MARGIN: i8 = 24;
const WINDOW_EDGE_GAP: f32 = 80.0;
pub const COMBO_WIDTH: f32 = 220.0;
const SECTION_GAP: f32 = 8.0;
pub const PATH_WIDTH: f32 = 300.0;
pub const GRID_SPACING: [f32; 2] = [14.0, 10.0];

pub enum Choice<T> {
    Pending,
    Cancelled,
    Confirmed(T),
}

pub enum Pressed {
    Nothing,
    Cancel,
    Confirm,
}

impl Pressed {
    pub fn validate<T>(self, build: impl FnOnce() -> Result<T, String>) -> Result<Choice<T>, String> {
        match self {
            Pressed::Nothing => Ok(Choice::Pending),
            Pressed::Cancel => Ok(Choice::Cancelled),
            Pressed::Confirm => build().map(Choice::Confirmed),
        }
    }
}

pub fn show_modal<R>(ctx: &Context, title: &str, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(DIALOG_ROUNDING))
        .inner_margin(Margin::same(DIALOG_MARGIN));
    let width = DIALOG_WIDTH.min(ctx.content_rect().width() - WINDOW_EDGE_GAP);
    let modal = Modal::new(Id::unique(title)).frame(frame).show(ctx, |ui| {
        ui.set_width(width);
        ui.label(RichText::new(title).font(bold(H2_SIZE)));
        ui.add_space(SECTION_GAP);

        add_contents(ui)
    });

    modal.inner
}

pub fn show_buttons(ui: &mut Ui, confirm_label: &str) -> Pressed {
    ui.add_space(SECTION_GAP);
    ui.horizontal(|ui| press_buttons(ui, confirm_label)).inner
}

fn press_buttons(ui: &mut Ui, confirm_label: &str) -> Pressed {
    let confirmed = ui.add(light_button(confirm_label)).clicked();
    let cancelled = ui.button("Cancel").clicked();

    if confirmed {
        return Pressed::Confirm;
    }

    if cancelled {
        return Pressed::Cancel;
    }

    Pressed::Nothing
}

pub fn show_options<T: Copy>(ui: &mut Ui, options: &[(T, &str)]) -> Choice<T> {
    ui.add_space(SECTION_GAP);
    ui.horizontal_wrapped(|ui| press_option(ui, options)).inner
}

fn press_option<T: Copy>(ui: &mut Ui, options: &[(T, &str)]) -> Choice<T> {
    let picked = options.iter().filter(|(_, label)| ui.button(*label).clicked()).map(|(option, _)| *option).last();
    let cancelled = ui.button("Cancel").clicked();

    match picked {
        Some(option) => Choice::Confirmed(option),
        None if cancelled => Choice::Cancelled,
        None => Choice::Pending,
    }
}

pub fn show_close_button(ui: &mut Ui) -> Choice<()> {
    ui.add_space(SECTION_GAP);

    if ui.add(light_button("Close")).clicked() {
        return Choice::Confirmed(());
    }

    Choice::Pending
}

pub fn show_error(ui: &mut Ui, error: Option<&String>) {
    if let Some(message) = error {
        ui.label(RichText::new(message).color(ERROR));
    }
}

pub fn show_error_dialog(ctx: &Context, message: &str) -> Choice<()> {
    show_modal(ctx, "Something went wrong", |ui| {
        ui.label(RichText::new(message).color(ERROR));

        show_close_button(ui)
    })
}

pub struct Combo<'a, T> {
    pub id: &'a str,
    pub width: f32,
    pub choices: Vec<(T, String)>,
}

impl<T: Copy + PartialEq> Combo<'_, T> {
    pub fn show(&self, ui: &mut Ui, current: T) -> T {
        let mut picked = current;
        ComboBox::from_id_salt(self.id)
            .width(self.width)
            .selected_text(self.label_of(current))
            .show_ui(ui, |ui| self.show_choices(ui, &mut picked));

        picked
    }

    fn show_choices(&self, ui: &mut Ui, picked: &mut T) {
        for (value, label) in &self.choices {
            ui.selectable_value(picked, *value, label.as_str());
        }
    }

    fn label_of(&self, current: T) -> &str {
        self.choices
            .iter()
            .find(|(value, _)| *value == current)
            .map(|(_, label)| label.as_str())
            .expect("the current value is one of the choices")
    }
}
