use std::path::PathBuf;

use eframe::egui::{Context, Grid, RichText, TextEdit, Ui};
use rustyzip_core::{ExtractOptions, OverwriteMode, folder_named_after};

use crate::browser::ArchiveTarget;
use crate::dialog::{COMBO_WIDTH, Choice, Combo, GRID_SPACING, PATH_WIDTH, show_buttons, show_error, show_modal};
use crate::job::JobRequest;
use crate::text::{file_name, pluralize};
use crate::theme::MUTED;
use crate::widgets::password_field;

const OVERWRITE_MODES: [(OverwriteMode, &str); 4] = [
    (OverwriteMode::Fail, "Ask when a file exists"),
    (OverwriteMode::Overwrite, "Replace existing files"),
    (OverwriteMode::Skip, "Skip existing files"),
    (OverwriteMode::RenameNew, "Keep both"),
];
const PATH_MODES: [(bool, &str); 2] = [(true, "Full paths"), (false, "No paths")];

pub struct ExtractDialog {
    target: ArchiveTarget,
    destination: String,
    keep_paths: bool,
    overwrite: OverwriteMode,
    password: String,
    error: Option<String>,
}

impl ExtractDialog {
    pub fn new(target: ArchiveTarget, password: Option<String>) -> Self {
        let suggested = folder_named_after(&target.archive).map(|folder| folder.display().to_string());
        let defaults = ExtractOptions::new(PathBuf::new());

        Self {
            destination: suggested.unwrap_or_default(),
            keep_paths: defaults.keep_paths,
            overwrite: defaults.overwrite,
            password: password.unwrap_or_default(),
            target,
            error: None,
        }
    }

    pub fn show(&mut self, ctx: &Context) -> Choice<JobRequest> {
        let pressed = show_modal(ctx, "Extract", |ui| self.show_contents(ui));

        match pressed.validate(|| self.build_request()) {
            Ok(choice) => choice,
            Err(message) => {
                self.error = Some(message);
                Choice::Pending
            }
        }
    }

    fn show_contents(&mut self, ui: &mut Ui) -> crate::dialog::Pressed {
        ui.label(RichText::new(self.describe_scope()).color(MUTED));
        Grid::new("extract options").num_columns(2).spacing(GRID_SPACING).show(ui, |ui| self.show_fields(ui));
        show_error(ui, self.error.as_ref());

        show_buttons(ui, "Extract")
    }

    fn describe_scope(&self) -> String {
        let archive = file_name(&self.target.archive);

        match self.target.selection.len() {
            0 => format!("Everything in {archive}"),
            count => format!("{} from {archive}", pluralize(count, "selected item")),
        }
    }

    fn show_fields(&mut self, ui: &mut Ui) {
        self.show_destination_field(ui);
        self.show_path_mode_field(ui);
        self.show_overwrite_field(ui);
        self.show_password_field(ui);
    }

    fn show_destination_field(&mut self, ui: &mut Ui) {
        ui.label("Extract to");
        ui.horizontal(|ui| self.show_destination(ui));
        ui.end_row();
    }

    fn show_path_mode_field(&mut self, ui: &mut Ui) {
        ui.label("Path mode");
        let choices = PATH_MODES.map(|(keep, label)| (keep, label.to_string())).to_vec();
        self.keep_paths = Combo { id: "path mode", width: COMBO_WIDTH, choices }.show(ui, self.keep_paths);
        ui.end_row();
    }

    fn show_overwrite_field(&mut self, ui: &mut Ui) {
        ui.label("Existing files");
        let choices = OVERWRITE_MODES.map(|(mode, label)| (mode, label.to_string())).to_vec();
        self.overwrite = Combo { id: "overwrite mode", width: COMBO_WIDTH, choices }.show(ui, self.overwrite);
        ui.end_row();
    }

    fn show_password_field(&mut self, ui: &mut Ui) {
        ui.label("Password");
        ui.add(password_field(&mut self.password).desired_width(COMBO_WIDTH));
        ui.end_row();
    }

    fn show_destination(&mut self, ui: &mut Ui) {
        ui.add(TextEdit::singleline(&mut self.destination).desired_width(PATH_WIDTH));

        if !ui.button("Browse…").clicked() {
            return;
        }

        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.destination = folder.display().to_string();
        }
    }

    fn build_request(&self) -> Result<JobRequest, String> {
        let destination = self.destination.trim();
        if destination.is_empty() {
            return Err("Enter the folder to extract to.".to_string());
        }

        let mut options = ExtractOptions::new(destination);
        options.password = (!self.password.is_empty()).then(|| self.password.clone());
        options.overwrite = self.overwrite;
        options.keep_paths = self.keep_paths;
        options.selection = self.target.selection.clone();

        Ok(JobRequest::Extract { archive: self.target.archive.clone(), options })
    }
}
