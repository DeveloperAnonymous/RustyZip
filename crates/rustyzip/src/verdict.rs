use eframe::egui::Ui;

use crate::icons::{Icon, IconStyle};
use crate::theme::{VERDIGRIS, WARNING};

const CHECK_STROKE: f32 = 2.4;
const WARNING_STROKE: f32 = 1.8;

/// How a job or a batch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Complete,
    /// It reached its end, but left something out.
    HasWarnings,
    Failed,
}

impl Verdict {
    /// A failure has no icon, since its text says it in red.
    pub fn show_icon(self, ui: &mut Ui, size: f32) {
        let (icon, color, stroke_width) = match self {
            Verdict::Complete => (Icon::Check, VERDIGRIS, CHECK_STROKE),
            Verdict::HasWarnings => (Icon::Warning, WARNING, WARNING_STROKE),
            Verdict::Failed => return,
        };

        IconStyle { size, color, stroke_width }.show(ui, icon);
    }
}
