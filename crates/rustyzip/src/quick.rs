use std::io;
use std::path::{Path, PathBuf};

use eframe::egui::{
    Align, Align2, CentralPanel, Context, CornerRadius, FontId, Frame, Label, Layout, Margin, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, Vec2, ViewportCommand, pos2, vec2,
};
use rustyzip_core::{
    ArchiveFormat, CompressOptions, LEVEL_FASTEST, LEVEL_NORMAL, LEVEL_ULTRA, format_size, suggest_archive_path,
};

use crate::batch::{Batch, BatchKind};
use crate::cli::Launch;
use crate::compress_form::{CompressForm, NO_COMPRESSION, refuse_existing_output};
use crate::compress_panel::{show_password_mismatch, show_source_summary};
use crate::dialog::{Choice, Combo};
use crate::dock::{self, PROGRESS_HEIGHT, PROGRESS_REFRESH, TIGHT_LINE_GAP, show_speed, show_status};
use crate::icons::{Icon, IconStyle};
use crate::job::JobRequest;
use crate::overwrite_dialog::show_overwrite_dialog;
use crate::password_dialog::PasswordDialog;
use crate::problems::{problem_list, show_warnings};
use crate::reveal::reveal_in_file_manager;
use crate::running::{Outcome, Polled, RunningJob};
use crate::text::{file_name, format_elapsed, format_percent, pluralize};
use crate::theme::{
    BACKGROUND, BODY_SIZE, BORDER, ERROR, HAIRLINE, MUTED, PANEL, RUST, SMALL_SIZE, TEXT, VERDIGRIS, WARNING, bold,
    regular, semibold,
};
use crate::widgets::{
    Bar, accent_button, field_label, light_button, outlined_button, password_field, show_ends, show_sparkline,
    text_field,
};

const FORM_SIZE: Vec2 = vec2(420.0, 324.0);
const DIALOG_SIZE: Vec2 = vec2(420.0, 340.0);
const COMPACT_SIZE: Vec2 = vec2(380.0, 170.0);
const WINDOW_MARGIN: Margin = Margin::same(20);
const UNBOUNDED_HEIGHT: f32 = 4096.0;
const THROUGHPUT_SPARKLINE: Vec2 = vec2(110.0, 32.0);
const SECTION_GAP: f32 = 8.0;
const TITLE_SIZE: f32 = 17.0;
const TITLE_ICON_SIZE: f32 = 36.0;
const TITLE_ICON_STROKE: f32 = 1.6;
const VERDICT_SIZE: f32 = 22.0;
const GOALS: [(u8, &str); 3] = [(LEVEL_FASTEST, "Fastest"), (LEVEL_NORMAL, "Balanced"), (LEVEL_ULTRA, "Smallest")];
const GOALS_HEIGHT: f32 = 68.0;
const GOALS_ROUNDING: u8 = 10;
const GOAL_ROUNDINGS: [CornerRadius; 3] = [
    CornerRadius { nw: GOALS_ROUNDING, sw: GOALS_ROUNDING, ne: 0, se: 0 },
    CornerRadius::ZERO,
    CornerRadius { nw: 0, sw: 0, ne: GOALS_ROUNDING, se: GOALS_ROUNDING },
];
const PRIMARY_ACTION_SIZE: [f32; 2] = [112.0, 40.0];
const SECONDARY_ACTION_SIZE: [f32; 2] = [132.0, 40.0];
const GOAL_LINE_OFFSETS: [f32; 3] = [-18.0, 0.0, 15.0];
const GOAL_TWO_LINES_SHIFT: f32 = 8.0;
const GOAL_FACT_SIZE: f32 = 12.0;
const FORMAT_WIDTH: f32 = 110.0;
const ELAPSED_SIZE: f32 = 28.0;
const COMPLETE: f32 = 1.0;
const PROBLEM_LIST_HEIGHT: f32 = 150.0;

pub enum QuickEvent {
    Close,
    OpenMainWindow(Box<CompressForm>),
}

enum FormAction {
    Compress,
    MoreOptions,
}

struct QuickForm {
    form: CompressForm,
    folder: PathBuf,
    name: String,
    protects: bool,
    error: Option<String>,
}

struct DoneView {
    outcome: Outcome,
    error: Option<String>,
}

enum Stage {
    Form(Box<QuickForm>),
    Running(RunningJob),
    Password(PasswordDialog),
    Done(Box<DoneView>),
    Summary,
    Refused(String),
}

struct Step {
    stage: Option<Stage>,
    event: Option<QuickEvent>,
}

impl Step {
    fn stay(stage: Stage) -> Self {
        Self { stage: Some(stage), event: None }
    }

    fn leave(event: QuickEvent) -> Self {
        Self { stage: None, event: Some(event) }
    }

    fn run(request: JobRequest, ctx: &Context) -> Self {
        Self::stay(Stage::run(request, ctx))
    }
}

pub struct QuickWindow {
    stage: Option<Stage>,
    batch: Batch,
    size: Vec2,
}

pub fn opening_size(launch: &Launch) -> Vec2 {
    match launch {
        Launch::Compress(_) => FORM_SIZE,
        _ => COMPACT_SIZE,
    }
}

impl QuickWindow {
    pub fn compress(inputs: Vec<PathBuf>) -> io::Result<Self> {
        let form = QuickForm::new(CompressForm::new(make_absolute(&inputs)?))?;

        Ok(Self { stage: Some(Stage::Form(Box::new(form))), batch: Batch::of_one(), size: FORM_SIZE })
    }

    pub fn add_to(ctx: &Context, format: ArchiveFormat, inputs: Vec<PathBuf>) -> io::Result<Self> {
        let stage = match plan_archive(make_absolute(&inputs)?, format) {
            Ok(request) => Stage::run(request, ctx),
            Err(message) => Stage::Refused(message),
        };

        Ok(Self { stage: Some(stage), batch: Batch::of_one(), size: COMPACT_SIZE })
    }

    pub fn run_batch(ctx: &Context, kind: BatchKind, archives: Vec<PathBuf>) -> io::Result<Self> {
        let mut batch = Batch::plan(kind, archives)?;
        let stage = Stage::run_next(&mut batch, ctx);

        Ok(Self { stage: Some(stage), batch, size: COMPACT_SIZE })
    }

    /// Follows the running job and starts the next one of a batch, without drawing anything.
    pub fn advance_job(&mut self, ctx: &Context) {
        if let Some(Stage::Running(job)) = self.stage.take_if(|stage| matches!(stage, Stage::Running(_))) {
            self.stage = Some(follow_job(job, &mut self.batch, ctx));
        }
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<QuickEvent> {
        let Some(stage) = self.stage.take() else {
            return Some(QuickEvent::Close);
        };

        let frame = Frame::new().fill(PANEL).inner_margin(WINDOW_MARGIN);
        let sizing = stage.sizing();
        let batch = &mut self.batch;
        let content = CentralPanel::default_margins().frame(frame).show(ui, |ui| {
            // Content laid out in a window still too short for it would report the short height.
            ui.set_max_height(UNBOUNDED_HEIGHT);
            ui.vertical(|ui| stage.advance(ui, batch))
        });
        let step = content.inner.inner;
        self.resize(ui.ctx(), sizing.window_size(content.inner.response.rect.height()));
        self.stage = step.stage;

        step.event
    }

    fn resize(&mut self, ctx: &Context, size: Vec2) {
        if size == self.size {
            return;
        }

        self.size = size;
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
    }
}

enum Sizing {
    FitContent { width: f32 },
    Fixed(Vec2),
}

impl Sizing {
    fn window_size(&self, content_height: f32) -> Vec2 {
        match self {
            Sizing::FitContent { width } => vec2(*width, (content_height + WINDOW_MARGIN.sum().y).ceil()),
            Sizing::Fixed(size) => *size,
        }
    }
}

fn make_absolute(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    paths.iter().map(std::path::absolute).collect()
}

fn plan_archive(inputs: Vec<PathBuf>, format: ArchiveFormat) -> Result<JobRequest, String> {
    let output = suggest_archive_path(&inputs, format);
    let output = output.ok_or_else(|| "These items have no folder to put the archive in.".to_string())?;
    let options = CompressOptions::new(format);
    refuse_existing_output(&output, options.volume_size)?;

    Ok(JobRequest::Compress { inputs, output, options })
}

impl Stage {
    fn run(request: JobRequest, ctx: &Context) -> Self {
        Stage::Running(RunningJob::start(request, ctx))
    }

    fn run_next(batch: &mut Batch, ctx: &Context) -> Self {
        match batch.take_next() {
            Some(request) => Self::run(request, ctx),
            None => Stage::Summary,
        }
    }

    fn sizing(&self) -> Sizing {
        match self {
            Stage::Form(_) => Sizing::FitContent { width: FORM_SIZE.x },
            Stage::Password(_) => Sizing::Fixed(DIALOG_SIZE),
            Stage::Running(job) if job.existing_file().is_some() => Sizing::Fixed(DIALOG_SIZE),
            Stage::Running(_) | Stage::Done(_) | Stage::Summary | Stage::Refused(_) => {
                Sizing::FitContent { width: COMPACT_SIZE.x }
            }
        }
    }

    fn advance(self, ui: &mut Ui, batch: &mut Batch) -> Step {
        ui.spacing_mut().item_spacing.y = SECTION_GAP;
        let ctx = ui.ctx().clone();

        match self {
            Stage::Form(form) => form.advance(ui, &ctx),
            Stage::Running(job) => {
                show_running(ui, &job, batch);

                Step::stay(Stage::Running(job))
            }
            Stage::Password(mut dialog) => follow_retry(dialog.show(&ctx), Stage::Password(dialog), (batch, &ctx)),
            Stage::Done(done) => done.advance(ui),
            Stage::Summary => show_summary(ui, batch),
            Stage::Refused(message) => show_refusal(ui, message),
        }
    }
}

fn follow_retry(choice: Choice<JobRequest>, pending: Stage, (batch, ctx): (&mut Batch, &Context)) -> Step {
    match choice {
        Choice::Pending => Step::stay(pending),
        Choice::Confirmed(request) => Step::run(request, ctx),
        Choice::Cancelled if batch.holds_several() => {
            batch.stop_at_prompt();

            Step::stay(Stage::run_next(batch, ctx))
        }
        Choice::Cancelled => Step::leave(QuickEvent::Close),
    }
}

fn follow_job(job: RunningJob, batch: &mut Batch, ctx: &Context) -> Stage {
    match job.poll() {
        Polled::Running(job) => Stage::Running(job),
        Polled::NeedsPassword(retry) => Stage::Password(PasswordDialog::new(retry)),
        Polled::Finished(finished) => finish_archive(finished.outcome, batch, ctx),
    }
}

fn finish_archive(outcome: Outcome, batch: &mut Batch, ctx: &Context) -> Stage {
    if !batch.holds_several() {
        return Stage::Done(Box::new(DoneView { outcome, error: None }));
    }

    batch.record(&outcome);

    Stage::run_next(batch, ctx)
}

fn show_summary(ui: &mut Ui, batch: &Batch) -> Step {
    ui.horizontal(|ui| show_summary_title(ui, batch));
    ui.label(muted(batch.describe_course()));
    problem_list(PROBLEM_LIST_HEIGHT).show(ui, |ui| list_problems(ui, batch));

    show_done_button(ui, Stage::Summary)
}

fn show_summary_title(ui: &mut Ui, batch: &Batch) {
    batch.verdict().show_icon(ui, VERDICT_SIZE);
    ui.label(title(batch.describe_result()));
}

fn list_problems(ui: &mut Ui, batch: &Batch) {
    for failure in &batch.failures {
        ui.label(RichText::new(failure).font(error_font()).color(ERROR));
    }

    show_warnings(ui, &batch.warnings);
}

fn show_refusal(ui: &mut Ui, message: String) -> Step {
    ui.label(title("Nothing was compressed".to_string()));
    ui.label(RichText::new(&message).font(error_font()).color(ERROR));

    show_done_button(ui, Stage::Refused(message))
}

/// Buttons aligned right, in a row only as tall as they are.
fn action_row<R>(ui: &mut Ui, show_buttons: impl FnOnce(&mut Ui) -> R) -> R {
    let size = vec2(ui.available_width(), PRIMARY_ACTION_SIZE[1]);

    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), show_buttons).inner
}

fn show_done_button(ui: &mut Ui, pending: Stage) -> Step {
    let done = action_row(ui, |ui| ui.add_sized(PRIMARY_ACTION_SIZE, light_button("Done")).clicked());

    match done {
        true => Step::leave(QuickEvent::Close),
        false => Step::stay(pending),
    }
}

/// Shows how far the job is, or what it asks.
fn show_running(ui: &mut Ui, job: &RunningJob, batch: &Batch) {
    match job.existing_file() {
        Some(existing) => show_overwrite_dialog(ui.ctx(), job, &existing),
        None => show_progress(ui, job, batch),
    }

    ui.ctx().request_repaint_after(PROGRESS_REFRESH);
}

fn show_progress(ui: &mut Ui, job: &RunningJob, batch: &Batch) {
    if batch.holds_several() {
        ui.label(muted(batch.describe_position()));
    }

    ui.vertical(|ui| show_status(ui, job));
    ui.vertical(|ui| dock::show_progress(ui, job));

    if let Some(written) = job.archive_size() {
        let ratio = job.packed_fraction().map(describe_ratio).unwrap_or_default();
        show_ends(ui, muted(format!("Archive so far: {}", format_size(written))), muted(ratio));
    }

    ui.add_space(SECTION_GAP);
    ui.horizontal(|ui| show_throughput(ui, job));
}

fn show_throughput(ui: &mut Ui, job: &RunningJob) {
    show_sparkline(ui, &job.rates(), THROUGHPUT_SPARKLINE);
    show_speed(ui, job.speed());
    let cancelled = ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(outlined_button("Cancel")));

    if cancelled.inner.clicked() {
        job.cancel();
    }
}

fn describe_ratio(fraction: f64) -> String {
    format!("{} of original size", format_percent(fraction))
}

fn title(text: String) -> RichText {
    RichText::new(text).font(bold(TITLE_SIZE)).color(TEXT)
}

fn muted(text: String) -> RichText {
    RichText::new(text).color(MUTED).size(SMALL_SIZE)
}

impl QuickForm {
    fn new(form: CompressForm) -> io::Result<Self> {
        let suggested = PathBuf::from(&form.archive_path);
        let folder = suggested.parent().map(Path::to_path_buf);
        let folder =
            folder.ok_or_else(|| io::Error::other("the items to compress have no folder to put the archive in"))?;
        let extension = format!(".{}", form.format.extension());
        let archive_name = file_name(&suggested);
        let name = archive_name.strip_suffix(&extension).unwrap_or(&archive_name).to_string();

        Ok(Self { form, folder, name, protects: false, error: None })
    }

    fn advance(mut self: Box<Self>, ui: &mut Ui, ctx: &Context) -> Step {
        match self.show(ui) {
            None => Step::stay(Stage::Form(self)),
            Some(FormAction::MoreOptions) => Step::leave(QuickEvent::OpenMainWindow(Box::new(self.into_form()))),
            Some(FormAction::Compress) => self.start(ctx),
        }
    }

    fn start(mut self: Box<Self>, ctx: &Context) -> Step {
        let request = self.name_archive().and_then(|()| self.form.build_request());

        match request {
            Ok(request) => Step::run(request, ctx),
            Err(message) => {
                self.error = Some(message);
                Step::stay(Stage::Form(self))
            }
        }
    }

    fn into_form(mut self) -> CompressForm {
        self.apply_fields();

        self.form
    }

    fn name_archive(&mut self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Enter a name for the archive.".to_string());
        }

        self.apply_fields();

        Ok(())
    }

    fn apply_fields(&mut self) {
        let archive_name = format!("{}.{}", self.name.trim(), self.form.format.extension());
        self.form.archive_path = self.folder.join(archive_name).display().to_string();

        if !self.protects {
            self.form.password.clear();
            self.form.password_confirmation.clear();
        }
    }

    fn show(&mut self, ui: &mut Ui) -> Option<FormAction> {
        self.form.sources.poll(ui.ctx());
        ui.horizontal(|ui| self.show_title(ui));
        self.show_goals(ui);

        if let Some(note) = self.form.unpacking_note() {
            ui.label(muted(note));
        }

        ui.horizontal(|ui| self.show_name_and_format(ui));
        self.show_protection(ui);

        if let Some(message) = &self.error {
            ui.label(RichText::new(message).font(error_font()).color(ERROR));
        }

        action_row(ui, |ui| self.show_actions(ui))
    }

    fn show_title(&self, ui: &mut Ui) {
        IconStyle { size: TITLE_ICON_SIZE, color: VERDIGRIS, stroke_width: TITLE_ICON_STROKE }.show(ui, Icon::Folder);
        ui.vertical(|ui| self.show_title_lines(ui));
    }

    fn show_title_lines(&self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = TIGHT_LINE_GAP;
        ui.add(Label::new(title(self.form.title())).truncate());
        show_source_summary(ui, &self.form);
    }

    fn show_goals(&mut self, ui: &mut Ui) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), GOALS_HEIGHT), Sense::hover());
        let width = rect.width() / GOALS.len() as f32;

        for (index, (level, label)) in GOALS.into_iter().enumerate() {
            let (codec, strength) = self.describe_goal(level);
            let goal = Goal {
                cell: Rect::from_min_size(
                    pos2(rect.left() + width * index as f32, rect.top()),
                    vec2(width, rect.height()),
                ),
                rounding: GOAL_ROUNDINGS[index],
                label,
                codec,
                strength,
                is_chosen: self.form.level == level,
            };

            if goal.show(ui).clicked() {
                self.form.level = level;
            }
        }

        let outline = Stroke::new(HAIRLINE, BORDER);
        ui.painter().rect_stroke(rect, CornerRadius::same(GOALS_ROUNDING), outline, StrokeKind::Inside);
    }

    fn describe_goal(&self, level: u8) -> (String, Option<String>) {
        match self.form.codec_facts(level) {
            Some(codec) => (codec.name, codec.strength),
            None => (NO_COMPRESSION.to_string(), None),
        }
    }

    fn show_name_and_format(&mut self, ui: &mut Ui) {
        let name_width = ui.available_width() - FORMAT_WIDTH - ui.spacing().item_spacing.x;
        ui.vertical(|ui| self.show_name(ui, name_width));
        ui.vertical(|ui| self.show_format(ui));
    }

    fn show_name(&mut self, ui: &mut Ui, width: f32) {
        ui.set_width(width);
        field_label(ui, "Name");
        ui.add(text_field(&mut self.name));
    }

    fn show_format(&mut self, ui: &mut Ui) {
        field_label(ui, "Format");
        let choices = self.form.offered_formats().into_iter().map(|format| (format, extension_label(format))).collect();
        let width = FORMAT_WIDTH - ui.spacing().button_padding.x * 2.0;
        let picked = Combo { id: "quick format", width, choices }.show(ui, self.form.format);

        if picked != self.form.format {
            self.form.change_format(picked);
            self.protects = self.protects && picked.supports_password();
        }
    }

    fn show_protection(&mut self, ui: &mut Ui) {
        if !self.form.format.supports_password() {
            return;
        }

        ui.checkbox(&mut self.protects, RichText::new("Protect with a password").font(regular(SMALL_SIZE)));

        if self.protects {
            ui.add(password_field(&mut self.form.password).hint_text("Password"));
            ui.add(password_field(&mut self.form.password_confirmation).hint_text("Confirm password"));
            show_password_mismatch(ui, &self.form);
        }
    }

    fn show_actions(&self, ui: &mut Ui) -> Option<FormAction> {
        let is_protected = !self.form.password.is_empty() && self.form.passwords_match();
        let is_ready = !self.protects || is_protected;
        let compress = ui.add_enabled_ui(is_ready, |ui| ui.add_sized(PRIMARY_ACTION_SIZE, accent_button("Compress")));
        let more = ui.add_sized(SECONDARY_ACTION_SIZE, outlined_button("More options")).clicked();

        compress.inner.clicked().then_some(FormAction::Compress).or(more.then_some(FormAction::MoreOptions))
    }
}

fn error_font() -> FontId {
    regular(SMALL_SIZE)
}

fn extension_label(format: ArchiveFormat) -> String {
    format!(".{}", format.extension())
}

struct Goal {
    cell: Rect,
    rounding: CornerRadius,
    label: &'static str,
    codec: String,
    strength: Option<String>,
    is_chosen: bool,
}

impl Goal {
    fn show(&self, ui: &Ui) -> Response {
        let response = ui.interact(self.cell, ui.scope_id().with(self.label), Sense::click());
        let (label_color, fact_color) = if self.is_chosen { (BACKGROUND, BACKGROUND) } else { (TEXT, MUTED) };

        if self.is_chosen {
            ui.painter().rect_filled(self.cell, self.rounding, TEXT);
        }

        let shift = if self.strength.is_some() { 0.0 } else { GOAL_TWO_LINES_SHIFT };
        let center = self.cell.center() + vec2(0.0, shift);
        let label = (self.label, semibold(BODY_SIZE), label_color);
        let facts = std::iter::once(&self.codec).chain(&self.strength);
        let facts = facts.map(|fact| (fact.as_str(), regular(GOAL_FACT_SIZE), fact_color));

        for ((text, font, color), offset) in std::iter::once(label).chain(facts).zip(GOAL_LINE_OFFSETS) {
            ui.painter().text(pos2(center.x, center.y + offset), Align2::CENTER_CENTER, text, font, color);
        }

        response
    }
}

impl DoneView {
    fn advance(mut self: Box<Self>, ui: &mut Ui) -> Step {
        self.show_result(ui);

        if let Some(message) = &self.error {
            ui.label(RichText::new(message).color(ERROR).size(SMALL_SIZE));
        }

        ui.add_space(SECTION_GAP);

        let (done, reveal) = action_row(ui, |ui| self.show_actions(ui));
        if let Some(target) = reveal {
            self.error = reveal_in_file_manager(&target).err().map(|error| error.to_string());
        }

        match done {
            true => Step::leave(QuickEvent::Close),
            false => Step::stay(Stage::Done(self)),
        }
    }

    fn show_actions(&self, ui: &mut Ui) -> (bool, Option<PathBuf>) {
        let done = ui.add_sized(PRIMARY_ACTION_SIZE, light_button("Done")).clicked();
        let button = outlined_button("Show in folder");
        let reveal = self.outcome.reveal_target().filter(|_| ui.add_sized(SECONDARY_ACTION_SIZE, button).clicked());

        (done, reveal)
    }

    fn show_result(&self, ui: &mut Ui) {
        match self.outcome.succeeded() {
            true => self.show_success(ui),
            false => self.show_failure(ui),
        }

        if !self.outcome.warnings.is_empty() {
            self.show_warnings(ui);
        }
    }

    fn show_failure(&self, ui: &mut Ui) {
        ui.label(RichText::new(self.outcome.headline()).font(semibold(BODY_SIZE)).color(ERROR));
    }

    fn show_success(&self, ui: &mut Ui) {
        ui.horizontal(|ui| self.show_ready(ui));
        ui.horizontal(|ui| self.show_pace(ui));
        Bar { fraction: COMPLETE, color: RUST }.show(ui, vec2(ui.available_width(), PROGRESS_HEIGHT));
        self.show_sizes(ui);
    }

    fn show_ready(&self, ui: &mut Ui) {
        self.outcome.verdict().show_icon(ui, VERDICT_SIZE);
        ui.add(Label::new(title(self.outcome.request.finished_title())).truncate());
    }

    fn show_warnings(&self, ui: &mut Ui) {
        let count = pluralize(self.outcome.warnings.len(), "warning");
        ui.label(RichText::new(count).font(semibold(SMALL_SIZE)).color(WARNING));
        problem_list(PROBLEM_LIST_HEIGHT).show(ui, |ui| show_warnings(ui, &self.outcome.warnings));
    }

    fn show_pace(&self, ui: &mut Ui) {
        ui.label(RichText::new(format_elapsed(self.outcome.elapsed)).font(bold(ELAPSED_SIZE)).color(TEXT));
        let threads = pluralize(self.outcome.request.threads(), "thread");
        let pace = match self.outcome.compression_speed() {
            Some(speed) => format!("at {speed} on {threads}"),
            None => format!("on {threads}"),
        };
        ui.label(muted(pace));
    }

    fn show_sizes(&self, ui: &mut Ui) {
        let (Some(written), Some(fraction)) = (self.outcome.written, self.outcome.packed_fraction()) else {
            return;
        };

        let sizes = format!("{} to {}", format_size(self.outcome.processed), format_size(written));
        show_ends(ui, muted(sizes), muted(describe_ratio(f64::from(fraction))));
    }
}

#[cfg(test)]
mod tests {
    use rustyzip_core::Error;
    use tempfile::TempDir;

    use super::*;
    use crate::testing::{
        ended_extraction, endless_warnings, filled_width, measure, press_button, wait_until, write_tar_with_a_device,
        write_zip,
    };
    use crate::theme;
    use crate::verdict::Verdict;

    const TALLEST_WINDOW: f32 = 420.0;
    const KEEP_BOTH: usize = 3;
    const CANCEL: usize = 4;

    fn follow_until(window: &mut QuickWindow, ctx: &Context, is_reached: impl Fn(&Stage) -> bool) {
        wait_until(|| {
            window.advance_job(ctx);
            is_reached(window.stage.as_ref().unwrap())
        });
    }

    fn asks(stage: &Stage) -> bool {
        matches!(stage, Stage::Running(job) if job.existing_file().is_some())
    }

    fn has_ended(stage: &Stage) -> bool {
        !matches!(stage, Stage::Running(_))
    }

    /// Unpacks two archives of the same note next to that note, so that each of them has to ask.
    fn start_asking_batch(folder: &TempDir, ctx: &Context) -> QuickWindow {
        theme::apply(ctx);
        let archives = ["first.zip", "second.zip"].map(|name| write_zip(folder.path(), name));
        let mut window = QuickWindow::run_batch(ctx, BatchKind::ExtractHere, archives.to_vec()).unwrap();
        follow_until(&mut window, ctx, asks);

        window
    }

    fn answer(window: &mut QuickWindow, ctx: &Context, button: usize) {
        press_button(button, ctx, |ui| {
            window.show(ui);
        });
    }

    fn window_height(outcome: Outcome) -> f32 {
        let done = DoneView { outcome, error: None };
        let mut window =
            QuickWindow { stage: Some(Stage::Done(Box::new(done))), batch: Batch::of_one(), size: COMPACT_SIZE };

        measure(COMPACT_SIZE, |ui| {
            window.show(ui);
        });

        window.size.y
    }

    #[test]
    fn a_batch_goes_on_while_nothing_is_drawn() {
        let folder = TempDir::new().unwrap();
        let archives = vec![
            write_zip(folder.path(), "first.zip"),
            write_tar_with_a_device(folder.path()),
            write_zip(folder.path(), "last.zip"),
        ];
        let ctx = Context::default();
        let mut window = QuickWindow::run_batch(&ctx, BatchKind::Test, archives).unwrap();

        follow_until(&mut window, &ctx, has_ended);

        assert!(matches!(window.stage, Some(Stage::Summary)));
        assert_eq!(window.batch.describe_result(), "3 archives tested without errors");
        assert_eq!(window.batch.verdict(), Verdict::HasWarnings);
        assert!(window.batch.warnings[0].starts_with("device.tar: "));
    }

    #[test]
    fn every_archive_of_a_batch_asks_for_itself() {
        let folder = TempDir::new().unwrap();
        let ctx = Context::default();
        let mut window = start_asking_batch(&folder, &ctx);
        answer(&mut window, &ctx, KEEP_BOTH);
        follow_until(&mut window, &ctx, asks);
        answer(&mut window, &ctx, KEEP_BOTH);
        follow_until(&mut window, &ctx, has_ended);

        assert_eq!(window.batch.describe_result(), "2 archives extracted");
        assert!(folder.path().join("note (1).txt").exists() && folder.path().join("note (2).txt").exists());
    }

    #[test]
    fn a_cancelled_question_ends_the_batch() {
        let folder = TempDir::new().unwrap();
        let ctx = Context::default();
        let mut window = start_asking_batch(&folder, &ctx);
        answer(&mut window, &ctx, CANCEL);
        follow_until(&mut window, &ctx, has_ended);

        assert_eq!(window.batch.failures, ["first.zip: cancelled", "1 archive not started"]);
        assert!(!folder.path().join("note (1).txt").exists());
    }

    #[test]
    fn the_bar_of_a_finished_job_is_full() {
        let outcome = Outcome { processed: 100, written: Some(86), ..ended_extraction(None, Vec::new()) };
        let done = DoneView { outcome, error: None };

        assert_eq!(filled_width(RUST, COMPACT_SIZE, |ui| done.show_result(ui)), COMPACT_SIZE.x);
    }

    #[test]
    fn endless_warnings_keep_the_window_low() {
        let warnings = endless_warnings();
        let incomplete = Some(Error::Incomplete(warnings.len()));

        assert!(window_height(ended_extraction(None, warnings.clone())) < TALLEST_WINDOW);
        assert!(window_height(ended_extraction(incomplete, warnings)) < TALLEST_WINDOW);
    }

    #[test]
    fn endless_warnings_stay_inside_the_window() {
        let done = DoneView { outcome: ended_extraction(None, endless_warnings()), error: None };

        let size = measure(COMPACT_SIZE, |ui| done.show_result(ui));

        assert!(size.x <= COMPACT_SIZE.x, "{} px wide", size.x);
    }
}
