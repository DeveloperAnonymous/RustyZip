use eframe::egui::{Context, RichText, Ui};

use crate::dialog::{Choice, Pressed, show_buttons, show_modal};
use crate::job::JobRequest;
use crate::running::Retry;
use crate::theme::MUTED;
use crate::widgets::password_field;

pub struct PasswordDialog {
    request: JobRequest,
    reason: String,
    password: String,
}

impl PasswordDialog {
    pub fn new(retry: Retry) -> Self {
        Self { request: retry.request, reason: retry.reason.to_string(), password: String::new() }
    }

    pub fn show(&mut self, ctx: &Context) -> Choice<JobRequest> {
        match show_modal(ctx, "Password needed", |ui| self.show_contents(ui)) {
            Pressed::Nothing => Choice::Pending,
            Pressed::Cancel => Choice::Cancelled,
            Pressed::Confirm => Choice::Confirmed(self.request.clone().with_password(self.password.clone())),
        }
    }

    fn show_contents(&mut self, ui: &mut Ui) -> Pressed {
        ui.label(RichText::new(format!("{}: {}.", self.request.title(), self.reason)).color(MUTED));
        ui.add(password_field(&mut self.password));

        show_buttons(ui, "Try again")
    }
}
