use std::collections::HashMap;
use std::fmt::Display;
use std::io;
use std::path::{Path, PathBuf};

use eframe::egui::{CentralPanel, Context, Frame, Key, Margin, Modifiers, Panel, Ui, ViewportCommand};
use rustyzip_core::{ArchiveFormat, Error, Result};

use crate::APP_NAME;
use crate::browser::{ArchiveTarget, Browser};
use crate::compress_form::CompressForm;
use crate::compress_panel::{CompressPanel, PanelEvent};
use crate::dialog::{Choice, show_error_dialog};
use crate::dock::{Dock, DockEvent, DoneLine};
use crate::drop_dialog::{DropAction, DropDialog};
use crate::extract_dialog::ExtractDialog;
use crate::header::show_header;
use crate::job::{JobRequest, Listing};
use crate::location::{ArchiveView, Location};
use crate::overwrite_dialog::show_overwrite_dialog;
use crate::password_dialog::PasswordDialog;
use crate::places::{Place, list_places};
use crate::reveal::reveal_in_file_manager;
use crate::running::{Finished, Outcome, Polled, RunningJob};
use crate::table::show_table;
use crate::theme::{BACKGROUND, PANEL};
use crate::topbar::{AddressEdit, Command, TopBar};

const TOP_BAR_MARGIN: Margin = Margin::symmetric(20, 9);
const PANEL_WIDTH: f32 = 360.0;
const PANEL_MARGIN: Margin = Margin::same(24);
const DOCK_MARGIN: Margin = Margin::symmetric(20, 12);
const FILES_MARGIN: Margin = Margin { left: 32, right: 32, top: 28, bottom: 0 };
const HEADER_GAP: f32 = 24.0;

enum Dialog {
    Extract(ExtractDialog),
    Password(PasswordDialog),
    Dropped(DropDialog),
    Error(String),
}

impl Dialog {
    fn error(error: impl Display) -> Self {
        Dialog::Error(error.to_string())
    }
}

fn is_archive(path: &Path) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }

    match ArchiveFormat::detect(path) {
        Ok(_) => Ok(true),
        Err(Error::UnknownFormat(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub struct App {
    browser: Browser,
    panel: Option<CompressPanel>,
    seen_selection_changes: u64,
    dock: Option<Dock>,
    dialog: Option<Dialog>,
    address: Option<AddressEdit>,
    places: Vec<Place>,
    passwords: HashMap<PathBuf, String>,
    title: String,
}

impl App {
    pub fn open(ctx: &Context, path_argument: Option<PathBuf>) -> io::Result<Self> {
        let mut app = match dirs::home_dir() {
            Some(home) => Self::in_folder(home)?,
            None => Self::without_home()?,
        };

        if let Some(path) = path_argument {
            app.open_path(&path, ctx);
        }

        Ok(app)
    }

    pub fn open_to_extract(archive: PathBuf) -> io::Result<Self> {
        let archive = std::path::absolute(archive)?;
        let mut app = Self::in_folder_of(&archive)?;
        app.dialog = Some(app.extract_dialog(ArchiveTarget { archive, selection: Vec::new() }));

        Ok(app)
    }

    pub fn with_form(form: CompressForm) -> io::Result<Self> {
        let first = form.inputs().first().ok_or_else(|| io::Error::other("there is nothing to compress"))?;
        let mut app = Self::in_folder_of(first)?;
        app.panel = Some(CompressPanel::pinned(form));

        Ok(app)
    }

    fn in_folder_of(item: &Path) -> io::Result<Self> {
        let folder = item.parent().ok_or_else(|| io::Error::other(format!("{} is in no folder", item.display())))?;

        Self::in_folder(folder.to_path_buf())
    }

    fn without_home() -> io::Result<Self> {
        let mut app = Self::in_folder(std::env::current_dir()?)?;
        app.dialog = Some(Dialog::error("This user has no home folder, so RustyZip started in the current folder."));

        Ok(app)
    }

    fn in_folder(folder: PathBuf) -> io::Result<Self> {
        let browser = Browser::open(Location::Folder(folder))?;

        Ok(Self {
            seen_selection_changes: browser.selection_changes(),
            browser,
            panel: None,
            dock: None,
            dialog: None,
            address: None,
            places: list_places()?,
            passwords: HashMap::new(),
            title: String::new(),
        })
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.take_dropped_files(&ctx);
        self.show_top_bar(ui, &ctx);
        self.show_dock(ui);
        self.show_panel(ui, &ctx);
        self.show_files(ui, &ctx);
        self.follow_selection();
        self.show_dialog(&ctx);
        self.update_title(&ctx);
    }

    fn open_path(&mut self, path: &Path, ctx: &Context) {
        match std::path::absolute(path) {
            Ok(path) if path.is_dir() => self.navigate(Location::Folder(path)),
            Ok(path) => self.list_archive(path, ctx),
            Err(error) => self.dialog = Some(Dialog::error(error)),
        }
    }

    fn navigate(&mut self, location: Location) {
        if let Err(error) = self.browser.navigate(location) {
            self.dialog = Some(Dialog::error(error));
        }
    }

    fn list_archive(&mut self, archive: PathBuf, ctx: &Context) {
        self.start_job(JobRequest::List { archive, password: None }, ctx);
    }

    fn is_busy(&self) -> bool {
        self.dock.as_ref().is_some_and(Dock::is_running)
    }

    fn start_job(&mut self, request: JobRequest, ctx: &Context) {
        if self.is_busy() {
            self.dialog = Some(Dialog::error(format!("{} has to wait until the running job ends.", request.title())));

            return;
        }

        let request = self.fill_remembered_password(request);
        self.dock = Some(Dock::Running(RunningJob::start(request, ctx)));
    }

    fn fill_remembered_password(&self, request: JobRequest) -> JobRequest {
        let reads_archive = !matches!(request, JobRequest::Compress { .. });
        let remembered =
            self.passwords.get(request.archive()).filter(|_| reads_archive && request.password().is_none());

        match remembered.cloned() {
            Some(password) => request.with_password(password),
            None => request,
        }
    }

    /// Follows the running job, without drawing anything.
    pub fn advance_job(&mut self) {
        let Some(Dock::Running(job)) = self.dock.take_if(|dock| dock.is_running()) else {
            return;
        };

        match job.poll() {
            Polled::Running(job) => self.dock = Some(Dock::Running(job)),
            Polled::NeedsPassword(retry) => self.dialog = Some(Dialog::Password(PasswordDialog::new(retry))),
            Polled::Finished(finished) => self.finish_job(finished),
        }
    }

    fn finish_job(&mut self, finished: Finished) {
        let Finished { outcome, listing } = finished;
        self.remember_password(&outcome);
        let opens_quietly = listing.is_some() && outcome.warnings.is_empty();
        let refreshed = match listing {
            Some(listing) => self.open_listing(listing),
            None if outcome.request.changes_folders() => self.browser.reload(),
            None => Ok(()),
        };

        if let Err(error) = refreshed {
            self.dialog = Some(Dialog::error(error));
        }

        self.dock = (!opens_quietly).then(|| Dock::Done(DoneLine::new(outcome)));
    }

    fn remember_password(&mut self, outcome: &Outcome) {
        let password = outcome.request.password().filter(|_| outcome.succeeded());

        if let Some(password) = password {
            self.passwords.insert(outcome.request.archive().to_path_buf(), password.to_string());
        }
    }

    fn open_listing(&mut self, listing: Listing) -> io::Result<()> {
        let archive = ArchiveView::open(listing)?;

        self.browser.navigate(Location::Archive(archive))
    }

    fn take_dropped_files(&mut self, ctx: &Context) {
        if self.shows_dialog() {
            return;
        }

        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        let paths: Vec<PathBuf> = dropped.iter().map(|file| file.path().to_path_buf()).collect();

        match &paths[..] {
            [] => {}
            [single] => self.take_dropped_file(single.clone()),
            _ => self.compress(paths),
        }
    }

    fn take_dropped_file(&mut self, file: PathBuf) {
        match is_archive(&file) {
            Ok(true) => self.dialog = Some(Dialog::Dropped(DropDialog { archive: file })),
            Ok(false) => self.compress(vec![file]),
            Err(error) => self.dialog = Some(Dialog::error(error)),
        }
    }

    fn compress(&mut self, inputs: Vec<PathBuf>) {
        self.panel = Some(CompressPanel::pinned(CompressForm::new(inputs)));
    }

    fn show_top_bar(&mut self, ui: &mut Ui, ctx: &Context) {
        let frame = Frame::new().fill(PANEL).inner_margin(TOP_BAR_MARGIN);
        let busy = self.is_busy();
        let asks_for_address = ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::L));

        if asks_for_address && !self.shows_dialog() {
            self.address = Some(AddressEdit::at(self.browser.location()));
        }

        let mut bar = TopBar { browser: &self.browser, address: &mut self.address, places: &self.places, busy };
        let command = Panel::top("top bar").resizable(false).frame(frame).show(ui, |ui| bar.show(ui)).inner;

        if let Some(command) = command {
            self.run_command(command, ctx);
        }
    }

    fn run_command(&mut self, command: Command, ctx: &Context) {
        match command {
            Command::Navigate(location) => self.navigate(location),
            Command::OpenPath(path) => self.open_path(&path, ctx),
            Command::RefreshPlaces => self.refresh_places(),
            Command::Test => self.test_archive(ctx),
            Command::Extract => self.dialog = self.browser.archive_target().map(|target| self.extract_dialog(target)),
            Command::Add => self.pick_inputs(),
            Command::Open => self.pick_archive(ctx),
        }
    }

    fn refresh_places(&mut self) {
        match list_places() {
            Ok(places) => self.places = places,
            Err(error) => self.dialog = Some(Dialog::error(error)),
        }
    }

    fn extract_dialog(&self, target: ArchiveTarget) -> Dialog {
        let password = self.passwords.get(&target.archive).cloned();

        Dialog::Extract(ExtractDialog::new(target, password))
    }

    fn test_archive(&mut self, ctx: &Context) {
        if let Some(target) = self.browser.archive_target() {
            self.start_job(JobRequest::Test { archive: target.archive, password: None }, ctx);
        }
    }

    fn pick_inputs(&mut self) {
        if let Some(inputs) = rfd::FileDialog::new().pick_files() {
            self.compress(inputs);
        }
    }

    fn pick_archive(&mut self, ctx: &Context) {
        if let Some(archive) = rfd::FileDialog::new().pick_file() {
            self.list_archive(archive, ctx);
        }
    }

    fn show_panel(&mut self, ui: &mut Ui, ctx: &Context) {
        let busy = self.is_busy();
        let Some(panel) = &mut self.panel else {
            return;
        };

        panel.busy = busy;
        let frame = Frame::new().fill(PANEL).inner_margin(PANEL_MARGIN);
        let side = Panel::right("compress panel").exact_size(PANEL_WIDTH).resizable(false).frame(frame);

        match side.show(ui, |ui| panel.show(ui)).inner {
            Some(PanelEvent::Compress(request)) => self.start_job(request, ctx),
            Some(PanelEvent::Close) => self.panel = None,
            None => {}
        }
    }

    fn show_dock(&mut self, ui: &mut Ui) {
        let Some(dock) = &mut self.dock else {
            return;
        };

        let frame = Frame::new().fill(PANEL).inner_margin(DOCK_MARGIN);
        let bottom = Panel::bottom("dock").resizable(false).frame(frame);

        match bottom.show(ui, |ui| dock.show(ui)).inner {
            Some(DockEvent::Dismiss) => self.dock = None,
            Some(DockEvent::Reveal(path)) => self.reveal(&path),
            None => {}
        }
    }

    fn reveal(&mut self, path: &Path) {
        if let Err(error) = reveal_in_file_manager(path) {
            self.dialog = Some(Dialog::error(error));
        }
    }

    fn show_files(&mut self, ui: &mut Ui, ctx: &Context) {
        let frame = Frame::new().fill(BACKGROUND).inner_margin(FILES_MARGIN);
        let opened = CentralPanel::default_margins().frame(frame).show(ui, |ui| self.show_listing(ui)).inner;
        let Some(index) = opened else {
            return;
        };

        if self.browser.rows()[index].is_dir {
            return self.open_folder(index);
        }

        if let Some(file) = self.browser.disk_path(index) {
            self.open_file(file, ctx);
        }
    }

    fn show_listing(&mut self, ui: &mut Ui) -> Option<usize> {
        show_header(ui, &self.browser);
        ui.add_space(HEADER_GAP);

        show_table(ui, &mut self.browser)
    }

    fn open_folder(&mut self, index: usize) {
        if let Err(error) = self.browser.open_row(index) {
            self.dialog = Some(Dialog::error(error));
        }
    }

    fn open_file(&mut self, file: PathBuf, ctx: &Context) {
        match is_archive(&file) {
            Ok(true) => self.list_archive(file, ctx),
            Ok(false) => {}
            Err(error) => self.dialog = Some(Dialog::error(error)),
        }
    }

    fn follow_selection(&mut self) {
        let changes = self.browser.selection_changes();
        if changes == self.seen_selection_changes {
            return;
        }

        self.seen_selection_changes = changes;
        let selected = self.browser.selected_disk_paths();
        let follows = self.panel.as_ref().is_none_or(|panel| panel.follows_selection);

        if selected.is_empty() && follows {
            self.panel = None;
        }

        if !selected.is_empty() {
            self.show_selection_in_panel(selected);
        }
    }

    fn show_selection_in_panel(&mut self, selected: Vec<PathBuf>) {
        let Some(panel) = &mut self.panel else {
            self.panel = Some(CompressPanel::following_selection(CompressForm::new(selected)));

            return;
        };

        panel.form.replace_inputs(selected);
        panel.follows_selection = true;
    }

    fn shows_dialog(&self) -> bool {
        self.dialog.is_some() || self.asking_job().is_some()
    }

    /// The running job and the file it asks about, as long as it waits for an answer.
    fn asking_job(&self) -> Option<(&RunningJob, PathBuf)> {
        match &self.dock {
            Some(Dock::Running(job)) => Some((job, job.existing_file()?)),
            _ => None,
        }
    }

    fn show_dialog(&mut self, ctx: &Context) {
        if let Some(dialog) = self.dialog.take() {
            let next = self.advance_dialog(dialog, ctx);
            self.dialog = self.dialog.take().or(next);
        } else if let Some((job, existing)) = self.asking_job() {
            show_overwrite_dialog(ctx, job, &existing);
        }
    }

    fn advance_dialog(&mut self, dialog: Dialog, ctx: &Context) -> Option<Dialog> {
        match dialog {
            Dialog::Extract(mut extract) => self.submit(extract.show(ctx), Dialog::Extract(extract), ctx),
            Dialog::Password(mut password) => self.submit(password.show(ctx), Dialog::Password(password), ctx),
            Dialog::Dropped(dropped) => self.follow_drop(dropped.show(ctx), dropped, ctx),
            Dialog::Error(message) => match show_error_dialog(ctx, &message) {
                Choice::Pending => Some(Dialog::Error(message)),
                _ => None,
            },
        }
    }

    fn submit(&mut self, choice: Choice<JobRequest>, pending: Dialog, ctx: &Context) -> Option<Dialog> {
        match choice {
            Choice::Pending => Some(pending),
            Choice::Cancelled => None,
            Choice::Confirmed(request) => {
                self.start_job(request, ctx);
                None
            }
        }
    }

    fn follow_drop(&mut self, choice: Choice<DropAction>, dropped: DropDialog, ctx: &Context) -> Option<Dialog> {
        let Choice::Confirmed(action) = choice else {
            return matches!(choice, Choice::Pending).then_some(Dialog::Dropped(dropped));
        };

        let archive = dropped.archive;
        match action {
            DropAction::Open => self.list_archive(archive, ctx),
            DropAction::Compress => self.compress(vec![archive]),
            DropAction::Extract => {
                let target = ArchiveTarget { archive, selection: Vec::new() };

                return Some(self.extract_dialog(target));
            }
        }

        None
    }

    fn update_title(&mut self, ctx: &Context) {
        let title = format!("{} - {APP_NAME}", self.browser.location().describe());
        if title == self.title {
            return;
        }

        ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
        self.title = title;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rustyzip_core::ExtractOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::testing::{press_button, wait_until, write_zip};
    use crate::theme;

    /// The places of buttons in their dialogs.
    const REPLACE: usize = 1;
    const CLOSE: usize = 1;
    const EXTRACT: usize = 6;

    fn wait_for_end_of_job(app: &mut App) {
        wait_until(|| {
            app.advance_job();
            matches!(app.dock, Some(Dock::Done(_)))
        });
    }

    #[test]
    fn the_extract_dialog_does_not_wait_for_the_archive() {
        let folder = TempDir::new().unwrap();
        let app = App::open_to_extract(folder.path().join("no archive.tar.xz")).unwrap();

        assert!(matches!(app.dialog, Some(Dialog::Extract(_))));
        assert!(app.dock.is_none());
    }

    #[test]
    fn the_extract_dialog_starts_the_job() {
        let folder = TempDir::new().unwrap();
        let archive = write_zip(folder.path(), "notes.zip");
        let ctx = Context::default();
        theme::apply(&ctx);
        let mut app = App::open_to_extract(archive).unwrap();
        press_button(EXTRACT, &ctx, |ui| app.show(ui));
        wait_for_end_of_job(&mut app);

        assert!(folder.path().join("notes").join("note.txt").exists());
    }

    /// Unpacks a zip over a changed version of the note in it, up to the question about that note.
    fn start_asking_app(folder: &TempDir, ctx: &Context) -> App {
        theme::apply(ctx);
        let archive = write_zip(folder.path(), "notes.zip");
        fs::write(folder.path().join("note.txt"), "a changed note").unwrap();
        let mut app = App::in_folder(folder.path().to_path_buf()).unwrap();
        app.start_job(JobRequest::Extract { archive, options: ExtractOptions::new(folder.path()) }, ctx);
        wait_until(|| app.asking_job().is_some());

        app
    }

    #[test]
    fn the_question_of_a_job_is_a_dialog() {
        let folder = TempDir::new().unwrap();
        let ctx = Context::default();
        let mut app = start_asking_app(&folder, &ctx);
        assert!(app.shows_dialog());
        press_button(REPLACE, &ctx, |ui| app.show(ui));
        wait_for_end_of_job(&mut app);

        assert!(!app.shows_dialog());
        assert_eq!(fs::read_to_string(folder.path().join("note.txt")).unwrap(), "a note");
    }

    #[test]
    fn a_question_comes_after_the_dialog_that_is_open() {
        let folder = TempDir::new().unwrap();
        let ctx = Context::default();
        let mut app = start_asking_app(&folder, &ctx);
        app.dialog = Some(Dialog::error("something else"));
        press_button(CLOSE, &ctx, |ui| app.show(ui));

        assert!(app.dialog.is_none());
        assert!(app.asking_job().is_some());
    }
}
