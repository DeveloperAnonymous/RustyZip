use std::path::Path;

use eframe::egui::{Context, RichText, Ui};
use rustyzip_core::OverwriteMode;

use crate::dialog::{Choice, show_modal, show_options};
use crate::running::RunningJob;
use crate::theme::{MUTED, SMALL_SIZE};

const MODES: [(OverwriteMode, &str); 3] =
    [(OverwriteMode::Overwrite, "Replace"), (OverwriteMode::Skip, "Skip"), (OverwriteMode::RenameNew, "Keep both")];

/// Asks what `job` should do about the file `existing`, and passes the answer on.
pub fn show_overwrite_dialog(ctx: &Context, job: &RunningJob, existing: &Path) {
    match show_modal(ctx, "A file already exists", |ui| show_question(ui, job, existing)) {
        Choice::Confirmed(mode) => job.answer(mode),
        Choice::Cancelled => job.cancel(),
        Choice::Pending => {}
    }
}

fn show_question(ui: &mut Ui, job: &RunningJob, existing: &Path) -> Choice<OverwriteMode> {
    ui.label(RichText::new(format!("{} would write over:", job.title())).color(MUTED));
    ui.label(RichText::new(existing.display().to_string()).size(SMALL_SIZE));
    ui.label(RichText::new("Your choice counts for all files that already exist.").color(MUTED));

    show_options(ui, &MODES)
}
