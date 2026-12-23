use std::time::{Duration, Instant};

use eframe::egui::emath::GuiRounding;
use eframe::egui::{
    Align, Button, Checkbox, Context, CornerRadius, DragValue, Frame, Label, Layout, Margin, Panel, RichText,
    ScrollArea, Sense, TextEdit, Ui, vec2,
};
use rustyzip_core::{ArchiveFormat, available_threads, format_round_size};

use crate::compress_form::{CompressForm, LEVELS, PASSWORD_MISMATCH};
use crate::dialog::{COMBO_WIDTH, Combo};
use crate::dock::TIGHT_LINE_GAP;
use crate::job::JobRequest;
use crate::theme::{
    CHIP_FILL, CHIP_TEXT, CONTROL_HEIGHT, ERROR, H2_SIZE, MUTED, SMALL_SIZE, VERDIGRIS, bold, regular, semibold,
};
use crate::widgets::{
    accent_button, field_label, light_button, outlined_button, password_field, show_stop_slider, text_field,
};

const PRIMARY_FORMATS: [ArchiveFormat; 3] = [ArchiveFormat::SevenZip, ArchiveFormat::Zip, ArchiveFormat::TarZstd];
const MORE_FORMATS: &str = "…";
const GROUP_GAP: f32 = 10.0;
const ACTION_HEIGHT: f32 = 46.0;
const CHIP_ROUNDING: u8 = 10;
const CHIP_MARGIN: Margin = Margin::symmetric(14, 12);
const PART_SIZE_WIDTH: f32 = 70.0;
const AUTOMATIC: &str = "Automatic";
const EXCLUDE_ROWS: usize = 2;
const ADVANCED_LINK: &str = "More options";
const EXCLUDE_RESCAN_DELAY: Duration = Duration::from_millis(1500);

pub fn show_source_summary(ui: &mut Ui, form: &CompressForm) {
    let summary = match form.sources.describe() {
        Ok(summary) => RichText::new(summary).color(MUTED),
        Err(message) => RichText::new(message).color(ERROR),
    };
    ui.label(summary.size(SMALL_SIZE));
}

pub fn show_password_mismatch(ui: &mut Ui, form: &CompressForm) {
    if !form.passwords_match() {
        ui.label(RichText::new(PASSWORD_MISMATCH).color(ERROR).size(SMALL_SIZE));
    }
}

pub enum PanelEvent {
    Compress(JobRequest),
    Close,
}

pub struct CompressPanel {
    pub form: CompressForm,
    pub follows_selection: bool,
    pub busy: bool,
    shows_advanced: bool,
    exclude_edited: Option<Instant>,
    error: Option<String>,
}

impl CompressPanel {
    pub fn following_selection(form: CompressForm) -> Self {
        Self { follows_selection: true, ..Self::pinned(form) }
    }

    pub fn pinned(form: CompressForm) -> Self {
        Self { form, follows_selection: false, busy: false, shows_advanced: false, exclude_edited: None, error: None }
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<PanelEvent> {
        self.rescan_after_exclude_edits(ui.ctx());
        self.form.sources.poll(ui.ctx());
        let action = Panel::bottom("compress action")
            .frame(Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| self.show_action(ui))
            .inner;
        let closed = ScrollArea::vertical().show(ui, |ui| self.show_fields(ui)).inner;

        action.or(closed)
    }

    fn show_action(&mut self, ui: &mut Ui) -> Option<PanelEvent> {
        if let Some(message) = &self.error {
            ui.label(RichText::new(message).color(ERROR).size(SMALL_SIZE));
        }

        let size = vec2(ui.available_width(), ACTION_HEIGHT);
        let ready = !self.busy && self.form.passwords_match();

        let button = ui.add_enabled_ui(ready, |ui| ui.add_sized(size, accent_button("Compress"))).inner;
        if !button.clicked() {
            return None;
        }

        let request = self.form.build_request();
        self.error = request.as_ref().err().cloned();

        request.ok().map(PanelEvent::Compress)
    }

    fn show_fields(&mut self, ui: &mut Ui) -> Option<PanelEvent> {
        let closed = self.show_title(ui);
        self.show_save_as(ui);
        self.show_formats(ui);
        self.show_level(ui);
        self.show_protection(ui);
        self.show_split(ui);
        self.show_advanced(ui);

        closed
    }

    fn show_title(&self, ui: &mut Ui) -> Option<PanelEvent> {
        let closed = ui.horizontal(|ui| self.show_heading(ui)).inner;
        let names = RichText::new(self.form.input_names()).color(MUTED).size(SMALL_SIZE);
        ui.add(Label::new(names).truncate());
        show_source_summary(ui, &self.form);
        ui.add_space(GROUP_GAP);

        closed.then_some(PanelEvent::Close)
    }

    fn show_heading(&self, ui: &mut Ui) -> bool {
        let title = RichText::new(self.form.title()).font(bold(H2_SIZE));
        let row = Layout::right_to_left(Align::Center);
        let closed = ui.with_layout(row, |ui| {
            let closed = ui.add(Button::new("Close").small()).clicked();
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(Label::new(title).truncate()));

            closed
        });

        closed.inner
    }

    fn show_save_as(&mut self, ui: &mut Ui) {
        field_label(ui, "Save as");
        ui.add(text_field(&mut self.form.archive_path));
        ui.add_space(GROUP_GAP);
    }

    fn show_formats(&mut self, ui: &mut Ui) {
        let row = vec2(ui.available_width(), CONTROL_HEIGHT);
        let from_the_right = Layout::right_to_left(Align::Center);
        let picked = ui.allocate_ui_with_layout(row, from_the_right, |ui| self.pick_format(ui)).inner;
        ui.add_space(GROUP_GAP);

        if let Some(format) = picked.filter(|format| *format != self.form.format) {
            self.form.change_format(format);
        }
    }

    /// Fills a row from the right: first the menu, as wide as the format that it shows, and then the
    /// other buttons in what is left.
    fn pick_format(&self, ui: &mut Ui) -> Option<ArchiveFormat> {
        let other = self.pick_other_format(ui);
        let gaps = ui.spacing().item_spacing.x * (PRIMARY_FORMATS.len() - 1) as f32;
        let width = ((ui.available_width() - gaps) / PRIMARY_FORMATS.len() as f32).floor_ui();
        let primary = PRIMARY_FORMATS
            .into_iter()
            .rev()
            .filter(|format| ui.add_sized([width, CONTROL_HEIGHT], self.format_button(*format)).clicked())
            .last();

        primary.or(other)
    }

    fn format_button(&self, format: ArchiveFormat) -> Button<'static> {
        let label = format.to_string();

        if format == self.form.format { light_button(&label) } else { outlined_button(&label) }
    }

    fn pick_other_format(&self, ui: &mut Ui) -> Option<ArchiveFormat> {
        let is_primary = PRIMARY_FORMATS.contains(&self.form.format);
        let label = if is_primary { MORE_FORMATS.to_string() } else { self.form.format.to_string() };
        let others: Vec<ArchiveFormat> =
            self.form.offered_formats().into_iter().filter(|format| !PRIMARY_FORMATS.contains(format)).collect();

        ui.menu_button(label, |ui| pick_from_menu(ui, &others)).inner.flatten()
    }

    fn show_level(&mut self, ui: &mut Ui) {
        ui.horizontal(show_slider_ends);
        let current =
            LEVELS.iter().position(|(level, _)| *level == self.form.level).expect("the level is one of LEVELS");
        self.form.level = LEVELS[show_stop_slider(ui, current, LEVELS.len() - 1)].0;
        let chip =
            Frame::new().fill(CHIP_FILL).corner_radius(CornerRadius::same(CHIP_ROUNDING)).inner_margin(CHIP_MARGIN);
        chip.show(ui, |ui| self.show_level_facts(ui));
        ui.add_space(GROUP_GAP);
    }

    fn show_level_facts(&self, ui: &mut Ui) {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = TIGHT_LINE_GAP;

        for fact in std::iter::once(self.form.describe_level()).chain(self.form.unpacking_note()) {
            ui.label(RichText::new(fact).color(CHIP_TEXT).size(SMALL_SIZE));
        }
    }

    fn show_protection(&mut self, ui: &mut Ui) {
        if !self.form.format.supports_password() {
            return;
        }

        field_label(ui, "Password");
        ui.add(password_field(&mut self.form.password));
        field_label(ui, "Confirm password");
        ui.add(password_field(&mut self.form.password_confirmation));
        show_password_mismatch(ui, &self.form);
        ui.add_space(GROUP_GAP);

        if self.form.format.supports_name_encryption() {
            ui.checkbox(&mut self.form.encrypt_names, small("Hide file names too"));
        }
    }

    fn show_split(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| self.show_split_fields(ui));
        ui.add_space(GROUP_GAP);
    }

    fn show_split_fields(&mut self, ui: &mut Ui) {
        ui.checkbox(&mut self.form.splits, small("Split into parts of"));
        let size = TextEdit::singleline(&mut self.form.part_size).hint_text("4G").desired_width(PART_SIZE_WIDTH);
        ui.add_enabled(self.form.splits, size);
    }

    fn show_advanced(&mut self, ui: &mut Ui) {
        let link = RichText::new(ADVANCED_LINK).font(semibold(SMALL_SIZE)).color(VERDIGRIS);
        if ui.add(Label::new(link).selectable(false).sense(Sense::click())).clicked() {
            self.shows_advanced = !self.shows_advanced;
        }

        if self.shows_advanced {
            self.show_advanced_fields(ui);
        }
    }

    fn show_advanced_fields(&mut self, ui: &mut Ui) {
        self.show_method(ui);
        self.show_dictionary(ui);
        field_label(ui, "CPU threads");
        ui.add(DragValue::new(&mut self.form.threads).range(1..=available_threads()));

        if self.form.format.supports_solid() {
            ui.add(Checkbox::new(&mut self.form.solid, small("Compress files together (solid)")));
        }

        field_label(ui, "Exclude");
        let exclude = TextEdit::multiline(&mut self.form.exclude)
            .hint_text("One pattern per line, such as *.tmp")
            .desired_rows(EXCLUDE_ROWS)
            .desired_width(f32::INFINITY);

        if ui.add(exclude).changed() {
            self.exclude_edited = Some(Instant::now());
        }
    }

    fn rescan_after_exclude_edits(&mut self, ctx: &Context) {
        let Some(edited) = self.exclude_edited else {
            return;
        };

        match EXCLUDE_RESCAN_DELAY.checked_sub(edited.elapsed()) {
            Some(remaining) => ctx.request_repaint_after(remaining),
            None => {
                self.exclude_edited = None;
                self.form.rescan_sources();
            }
        }
    }

    fn show_method(&mut self, ui: &mut Ui) {
        let Some(current) = self.form.method else {
            return;
        };

        field_label(ui, "Method");
        let choices = self.form.format.methods().iter().map(|method| (*method, method.to_string())).collect();
        let picked = Combo { id: "method", width: COMBO_WIDTH, choices }.show(ui, current);

        if picked != current {
            self.form.change_method(picked);
        }

        if let Some(note) = self.form.compatibility_note() {
            ui.label(RichText::new(note).color(MUTED).size(SMALL_SIZE));
        }
    }

    fn show_dictionary(&mut self, ui: &mut Ui) {
        if !self.form.format.supports_dictionary(self.form.method) {
            return;
        }

        field_label(ui, "Dictionary size");
        let automatic = (None, AUTOMATIC.to_string());
        let sizes = self.form.offered_dictionaries().into_iter();
        let sizes = sizes.map(|size| (Some(size), format_round_size(u64::from(size))));
        let choices = std::iter::once(automatic).chain(sizes).collect();
        self.form.dictionary_size =
            Combo { id: "dictionary", width: COMBO_WIDTH, choices }.show(ui, self.form.dictionary_size);
    }
}

fn small(label: &str) -> RichText {
    RichText::new(label).font(regular(SMALL_SIZE))
}

fn show_slider_ends(ui: &mut Ui) {
    field_label(ui, "Faster");
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| field_label(ui, "Smaller"));
}

fn pick_from_menu(ui: &mut Ui, formats: &[ArchiveFormat]) -> Option<ArchiveFormat> {
    let picked = formats.iter().copied().filter(|format| ui.button(format.to_string()).clicked()).last();
    if picked.is_some() {
        ui.close();
    }

    picked
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rustyzip_core::Method;
    use tempfile::TempDir;

    use super::*;
    use crate::source_scan::SourceScan;
    use crate::testing::{measure, write_note};

    const PANEL_CONTENT_WIDTH: f32 = 312.0;

    fn width_of(panel: &mut CompressPanel) -> f32 {
        let size = measure(vec2(PANEL_CONTENT_WIDTH, 800.0), |ui| {
            panel.show_fields(ui);
        });

        size.x
    }

    #[test]
    fn long_names_stay_inside_the_panel() {
        let input = PathBuf::from("C:/folder/a-folder-with-one.of.those-names.that_never.seem.to.come.to.an.end");
        let mut panel = CompressPanel::pinned(CompressForm::new(vec![input]));

        assert!(width_of(&mut panel) <= PANEL_CONTENT_WIDTH);
    }

    #[test]
    fn the_buttons_of_every_format_stay_inside_the_panel() {
        let folder = TempDir::new().unwrap();
        let mut panel = CompressPanel::pinned(CompressForm::new(vec![write_note(folder.path())]));

        for format in panel.form.offered_formats() {
            panel.form.change_format(format);
            let width = width_of(&mut panel);
            assert!(width <= PANEL_CONTENT_WIDTH, "{format}: {width}");
        }
    }

    #[test]
    fn notes_stay_inside_the_panel() {
        let mut panel = CompressPanel::pinned(CompressForm::new(vec![PathBuf::from("notes")]));
        panel.form.sources = SourceScan::of_files(1, 4 << 30);
        panel.shows_advanced = true;

        panel.form.dictionary_size = panel.form.offered_dictionaries().last().copied();
        assert!(width_of(&mut panel) <= PANEL_CONTENT_WIDTH);

        panel.form.change_method(Method::Zstd);
        assert!(width_of(&mut panel) <= PANEL_CONTENT_WIDTH);
    }
}
