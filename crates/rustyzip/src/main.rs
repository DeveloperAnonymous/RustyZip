#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod batch;
mod browser;
mod cli;
mod compress_form;
mod compress_panel;
mod dialog;
mod dock;
mod drop_dialog;
mod extract_dialog;
mod graphics;
mod header;
mod icons;
mod job;
mod location;
mod overwrite_dialog;
mod password_dialog;
mod places;
mod problems;
mod prompt;
mod quick;
mod reveal;
mod running;
mod source_scan;
mod table;
#[cfg(test)]
mod testing;
mod text;
mod theme;
mod topbar;
mod verdict;
mod widgets;

use std::io;
use std::process::ExitCode;

use eframe::egui::{Context, Ui, ViewportBuilder, ViewportCommand, vec2};

use app::App;
use cli::Launch;
use compress_form::CompressForm;
use quick::{QuickEvent, QuickWindow};

const APP_NAME: &str = "RustyZip";
const APP_ICON: &[u8] = include_bytes!("../assets/icon-256.png");
const MAIN_SIZE: [f32; 2] = [1280.0, 800.0];
const MIN_MAIN_SIZE: [f32; 2] = [760.0, 480.0];

enum Screen {
    Main(Box<App>),
    Quick(Box<QuickWindow>),
}

struct Shell {
    screen: Screen,
}

impl Shell {
    fn launch(ctx: &Context, launch: Launch) -> io::Result<Self> {
        let screen = match launch {
            Launch::Browse(path) => Screen::Main(Box::new(App::open(ctx, path)?)),
            Launch::Extract(archive) => Screen::Main(Box::new(App::open_to_extract(archive)?)),
            Launch::Compress(inputs) => Screen::Quick(Box::new(QuickWindow::compress(inputs)?)),
            Launch::AddTo(format, inputs) => Screen::Quick(Box::new(QuickWindow::add_to(ctx, format, inputs)?)),
            Launch::Batch(kind, archives) => Screen::Quick(Box::new(QuickWindow::run_batch(ctx, kind, archives)?)),
        };

        Ok(Self { screen })
    }

    fn open_main_window(&mut self, form: CompressForm, ctx: &Context) {
        match App::with_form(form) {
            Ok(app) => {
                grow_window(ctx);
                self.screen = Screen::Main(Box::new(app));
            }
            Err(error) => {
                show_fatal_error(&error.to_string());
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }
}

fn grow_window(ctx: &Context) {
    ctx.send_viewport_cmd(ViewportCommand::Resizable(true));
    ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(MIN_MAIN_SIZE.into()));
    ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(MAIN_SIZE[0], MAIN_SIZE[1])));
}

impl eframe::App for Shell {
    /// Runs for a minimised window, too, which draws nothing.
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        match &mut self.screen {
            Screen::Main(app) => app.advance_job(),
            Screen::Quick(quick) => quick.advance_job(ctx),
        }

        let is_closing = ctx.input(|input| input.viewport().close_requested());
        if is_closing {
            // A running job may need a moment to stop, and the window would stand still meanwhile.
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let event = match &mut self.screen {
            Screen::Main(app) => {
                app.show(ui);
                None
            }
            Screen::Quick(quick) => quick.show(ui),
        };

        match event {
            Some(QuickEvent::Close) => ui.ctx().send_viewport_cmd(ViewportCommand::Close),
            Some(QuickEvent::OpenMainWindow(form)) => self.open_main_window(*form, ui.ctx()),
            None => {}
        }
    }
}

fn main() -> ExitCode {
    let started = Launch::parse(std::env::args_os().skip(1).collect()).and_then(run);

    match started {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            show_fatal_error(&message);
            ExitCode::FAILURE
        }
    }
}

fn run(launch: Launch) -> Result<(), String> {
    let icon = eframe::icon_data::from_png_bytes(APP_ICON).map_err(|error| error.to_string())?;
    let viewport = viewport_for(&launch).with_icon(icon);
    let ctx = Context::default();
    // Started ahead of the window, so that a job does not wait until the graphics are ready.
    let shell = Shell::launch(&ctx, launch).map_err(|error| error.to_string())?;

    open_window(viewport, ctx, shell).map_err(|error| error.to_string())
}

fn open_window(viewport: ViewportBuilder, ctx: Context, shell: Shell) -> eframe::Result {
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    options.wgpu_options.wgpu_setup = graphics::setup_for_system();
    let create = Box::new(|creation: &eframe::CreationContext<'_>| {
        theme::apply(&creation.egui_ctx);

        Ok(Box::new(shell) as Box<dyn eframe::App>)
    });

    eframe::run_native_ext(APP_NAME, options, Some(ctx), create)
}

fn viewport_for(launch: &Launch) -> ViewportBuilder {
    let viewport = ViewportBuilder::default().with_title(APP_NAME).with_drag_and_drop(true);

    if launch.is_quick() {
        return viewport.with_inner_size(quick::opening_size(launch)).with_resizable(false);
    }

    viewport.with_inner_size(MAIN_SIZE).with_min_inner_size(MIN_MAIN_SIZE)
}

fn show_fatal_error(message: &str) {
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(APP_NAME).set_description(message).show();
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use eframe::App as _;
    use rustyzip_core::ArchiveFormat;
    use tempfile::TempDir;

    use super::*;
    use crate::batch::BatchKind;
    use crate::testing::{lay_out, write_note, write_zip};

    fn every_launch(folder: &Path) -> Vec<Launch> {
        let archive = write_zip(folder, "notes.zip");
        let note = write_note(folder);

        vec![
            Launch::Browse(None),
            Launch::Browse(Some(archive.clone())),
            Launch::Extract(archive.clone()),
            Launch::Compress(vec![note.clone()]),
            Launch::AddTo(ArchiveFormat::SevenZip, vec![note]),
            Launch::Batch(BatchKind::Test, vec![archive]),
        ]
    }

    #[test]
    fn work_starts_before_there_is_a_window() {
        let folder = TempDir::new().unwrap();

        for launch in every_launch(folder.path()) {
            let ctx = Context::default();
            let mut frame = eframe::Frame::_new_kittest();
            let mut shell = Shell::launch(&ctx, launch).unwrap();
            shell.logic(&ctx, &mut frame);

            theme::apply(&ctx);
            lay_out(&ctx, MAIN_SIZE.into(), |ui| {
                shell.logic(ui.ctx(), &mut frame);
                shell.ui(ui, &mut frame);
            });
        }
    }
}
