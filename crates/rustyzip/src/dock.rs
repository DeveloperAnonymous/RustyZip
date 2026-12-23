use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{Align, Button, Label, Layout, RichText, Sides, Ui, Vec2, vec2};
use rustyzip_core::Error;

use crate::problems::{problem_list, show_warnings};
use crate::running::{Outcome, RunningJob};
use crate::text::format_clock;
use crate::theme::{BODY_SIZE, CAPTION_SIZE, ERROR, H2_SIZE, MUTED, RUST, TEXT, bold, semibold};
use crate::widgets::{Bar, outlined_button, show_ends, show_sparkline};

pub const PROGRESS_REFRESH: Duration = Duration::from_millis(100);
const SPARKLINE_SIZE: [f32; 2] = [140.0, 32.0];
pub const PROGRESS_HEIGHT: f32 = 8.0;
pub const TIGHT_LINE_GAP: f32 = 2.0;
/// Puts the bar and the times level with the title and the amounts next to them.
const BAR_DROP: f32 = 5.0;
const TIMES_GAP: f32 = 6.0;
const STATUS_SHARE: f32 = 0.4;
/// Leaves room for the times of a job that takes hours.
const MIN_PROGRESS_WIDTH: f32 = 180.0;
const SPEED_SIZE: Vec2 = vec2(124.0, 24.0);
const DOCK_HEIGHT: f32 = 40.0;
const DOCK_GAP: f32 = 18.0;
/// Keeps the bar in its place while the amounts under a short title change.
const WIDEST_AMOUNTS: f32 = 148.0;
const VERDICT_SIZE: f32 = 18.0;
const DETAILS_HEIGHT: f32 = 140.0;

pub enum DockEvent {
    Dismiss,
    Reveal(PathBuf),
}

pub enum Dock {
    Running(RunningJob),
    Done(DoneLine),
}

impl Dock {
    pub fn show(&mut self, ui: &mut Ui) -> Option<DockEvent> {
        match self {
            Dock::Running(job) => {
                show_running(ui, job);
                None
            }
            Dock::Done(line) => line.show(ui),
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Dock::Running(_))
    }
}

fn show_running(ui: &mut Ui, job: &RunningJob) {
    ui.spacing_mut().item_spacing.x = DOCK_GAP;
    let row = Layout::left_to_right(Align::Center);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), DOCK_HEIGHT), row, |ui| show_running_row(ui, job));
    ui.ctx().request_repaint_after(PROGRESS_REFRESH);
}

fn show_running_row(ui: &mut Ui, job: &RunningJob) {
    let status_width = ui.available_width() * STATUS_SHARE;
    ui.vertical(|ui| {
        ui.set_max_width(status_width);
        ui.set_min_width(WIDEST_AMOUNTS);
        show_status(ui, job);
    });
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| show_meters(ui, job));
}

pub fn show_status(ui: &mut Ui, job: &RunningJob) {
    show_lines(ui, job.title(), job.status());
}

fn show_lines(ui: &mut Ui, title: String, facts: String) {
    ui.spacing_mut().item_spacing.y = TIGHT_LINE_GAP;
    ui.add(Label::new(RichText::new(title).font(semibold(BODY_SIZE)).color(TEXT)).truncate());
    ui.label(caption(facts));
}

/// The bar, and under its ends the time that has passed and the time that is left.
pub fn show_progress(ui: &mut Ui, job: &RunningJob) {
    let left = job.remaining().map(|remaining| format!("{} left", format_clock(remaining)));
    ui.spacing_mut().item_spacing.y = TIMES_GAP;
    Bar { fraction: job.fraction(), color: RUST }.show(ui, vec2(ui.available_width(), PROGRESS_HEIGHT));
    show_ends(ui, caption(format!("{} elapsed", format_clock(job.elapsed()))), caption(left.unwrap_or_default()));
}

fn caption(text: String) -> RichText {
    RichText::new(text).color(MUTED).size(CAPTION_SIZE)
}

fn show_meters(ui: &mut Ui, job: &RunningJob) {
    if ui.add(outlined_button("Cancel")).clicked() {
        job.cancel();
    }

    show_speed(ui, job.speed());

    if ui.available_width() >= SPARKLINE_SIZE[0] + DOCK_GAP + MIN_PROGRESS_WIDTH {
        show_sparkline(ui, &job.rates(), SPARKLINE_SIZE.into());
    }

    ui.vertical(|ui| {
        ui.add_space(BAR_DROP);
        show_progress(ui, job);
    });
}

/// Aligned right, so that the unit stays in its place while the number changes.
pub fn show_speed(ui: &mut Ui, speed: Option<String>) {
    let speed = RichText::new(speed.unwrap_or_default()).font(bold(H2_SIZE)).color(TEXT);
    ui.allocate_ui_with_layout(SPEED_SIZE, Layout::right_to_left(Align::Center), |ui| {
        ui.set_min_size(SPEED_SIZE);
        ui.label(speed);
    });
}

enum DoneAction {
    Dismiss,
    Reveal(PathBuf),
    ToggleDetails,
}

pub struct DoneLine {
    pub outcome: Outcome,
    shows_details: bool,
}

impl DoneLine {
    pub fn new(outcome: Outcome) -> Self {
        Self { shows_details: !outcome.warnings.is_empty(), outcome }
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<DockEvent> {
        let sides = Sides::new().shrink_left().truncate().height(DOCK_HEIGHT);
        let (_, action) = sides.show(ui, |ui| self.show_headline(ui), |ui| self.show_actions(ui));

        if self.shows_details {
            problem_list(DETAILS_HEIGHT).show(ui, |ui| show_details(ui, &self.outcome));
        }

        match action? {
            DoneAction::Dismiss => Some(DockEvent::Dismiss),
            DoneAction::Reveal(target) => Some(DockEvent::Reveal(target)),
            DoneAction::ToggleDetails => {
                self.shows_details = !self.shows_details;
                None
            }
        }
    }

    fn show_headline(&self, ui: &mut Ui) {
        self.outcome.verdict().show_icon(ui, VERDICT_SIZE);

        if self.outcome.succeeded() {
            ui.vertical(|ui| show_lines(ui, self.outcome.headline(), self.outcome.facts()));
        } else {
            ui.label(RichText::new(self.outcome.headline()).font(semibold(BODY_SIZE)).color(ERROR));
        }
    }

    fn show_actions(&self, ui: &mut Ui) -> Option<DoneAction> {
        let dismissed = ui.add(outlined_button("Dismiss")).clicked().then_some(DoneAction::Dismiss);
        let revealed = self.outcome.reveal_target().filter(|_| ui.add(Button::new("Show in folder")).clicked());
        let toggled = has_details(&self.outcome) && ui.add(outlined_button("Details")).clicked();

        dismissed.or(revealed.map(DoneAction::Reveal)).or(toggled.then_some(DoneAction::ToggleDetails))
    }
}

fn has_details(outcome: &Outcome) -> bool {
    detailed_error(outcome).is_some() || !outcome.warnings.is_empty()
}

/// An error that may be too long for the headline.
fn detailed_error(outcome: &Outcome) -> Option<&Error> {
    outcome.error.as_ref().filter(|error| !matches!(error, Error::Cancelled | Error::Incomplete(_)))
}

fn show_details(ui: &mut Ui, outcome: &Outcome) {
    if let Some(error) = detailed_error(outcome) {
        ui.label(RichText::new(error.to_string()).color(ERROR));
    }

    show_warnings(ui, &outcome.warnings);
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Frame, Panel, Rect, Shape};

    use super::*;
    use crate::job::JobRequest;
    use crate::testing::{ended_extraction, endless_warnings, measure, shapes, text_width};
    use crate::theme::regular;

    const WINDOW_SIZE: Vec2 = vec2(720.0, 480.0);

    fn dock_size(outcome: Outcome) -> Vec2 {
        let mut line = DoneLine::new(outcome);
        let mut size = Vec2::ZERO;

        measure(WINDOW_SIZE, |ui| {
            let dock = Panel::bottom("dock").resizable(false).frame(Frame::NONE).show(ui, |ui| line.show(ui));
            size = dock.response.rect.size();
        });

        size
    }

    fn text_shown(speed: &str) -> Rect {
        let texts = shapes(WINDOW_SIZE, |ui| show_speed(ui, Some(speed.to_string())));

        texts.first().expect("the speed is a text").visual_bounding_rect()
    }

    #[test]
    fn the_unit_stays_in_its_place_while_the_speed_changes() {
        let (slow, fast) = (text_shown("99.9 MiB/s"), text_shown("100.0 MiB/s"));

        assert!(slow.left() > fast.left());
        assert_eq!(slow.right(), fast.right());
    }

    #[test]
    fn the_amounts_never_move_the_bar() {
        assert!(text_width("1023.9 MiB of 1023.9 MiB", regular(CAPTION_SIZE)) <= WIDEST_AMOUNTS);
    }

    #[test]
    fn a_long_name_leaves_the_time_of_a_finished_job_in_view() {
        let name = "a long name ".repeat(20);
        let request = JobRequest::Test { archive: PathBuf::from(name), password: None };
        let mut line = DoneLine::new(Outcome { request, ..ended_extraction(None, Vec::new()) });
        let texts = shapes(WINDOW_SIZE, |ui| {
            line.show(ui);
        });
        let is_time = |shape: &Shape| matches!(shape, Shape::Text(text) if text.galley.text() == "0.5 s");
        let time = texts.iter().find(|shape| is_time(shape)).expect("the time is shown");

        assert!(time.visual_bounding_rect().right() < WINDOW_SIZE.x / 2.0);
    }

    #[test]
    fn a_clean_job_shows_no_list() {
        let size = dock_size(ended_extraction(None, Vec::new()));

        assert!(size.y < DOCK_HEIGHT * 1.5, "{} px high", size.y);
    }

    #[test]
    fn warnings_are_listed_at_once_in_a_list_of_limited_height() {
        let size = dock_size(ended_extraction(None, endless_warnings()));

        assert!(size.x <= WINDOW_SIZE.x, "{} px wide", size.x);
        assert!(size.y > DOCK_HEIGHT + DETAILS_HEIGHT, "{} px high", size.y);
        assert!(size.y < WINDOW_SIZE.y / 2.0, "{} px high", size.y);
    }
}
