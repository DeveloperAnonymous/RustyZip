use std::path::PathBuf;

use eframe::egui::{Context, RichText, Ui};

use crate::dialog::{Choice, show_modal, show_options};
use crate::text::file_name;
use crate::theme::MUTED;

#[derive(Clone, Copy)]
pub enum DropAction {
    Open,
    Extract,
    Compress,
}

const ACTIONS: [(DropAction, &str); 3] =
    [(DropAction::Open, "Open"), (DropAction::Extract, "Extract…"), (DropAction::Compress, "Compress it")];

pub struct DropDialog {
    pub archive: PathBuf,
}

impl DropDialog {
    pub fn show(&self, ctx: &Context) -> Choice<DropAction> {
        show_modal(ctx, &file_name(&self.archive), |ui| self.show_contents(ui))
    }

    fn show_contents(&self, ui: &mut Ui) -> Choice<DropAction> {
        ui.label(RichText::new("This is an archive. What should happen with it?").color(MUTED));

        show_options(ui, &ACTIONS)
    }
}
