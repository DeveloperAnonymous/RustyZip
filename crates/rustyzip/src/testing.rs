//! What the tests of several modules share.

use std::fs;
use std::io;
use std::iter;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    Color32, Context, Event, FontId, FullOutput, Key, Modifiers, Pos2, RawInput, Rect, Shape, Ui, Vec2, vec2,
};
use rustyzip_core::{ArchiveFormat, CompressOptions, Error, ExtractOptions, Progress};

use crate::job::JobRequest;
use crate::running::Outcome;
use crate::theme;

pub const POLL_INTERVAL: Duration = Duration::from_millis(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
const LAYOUT_PASSES: usize = 3;
const DIALOG_SCREEN: Vec2 = vec2(800.0, 600.0);
const MANY_WARNINGS: usize = 500;
const DEEP_NESTING: usize = 20;

/// Looks again and again until there is something. That fails when it takes too long, since a test
/// that waits for ever tells nothing.
pub fn wait_for<T>(mut look: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();

    loop {
        if let Some(found) = look() {
            return found;
        }

        assert!(started.elapsed() < LONGEST_WAIT, "nothing happened");
        thread::sleep(POLL_INTERVAL);
    }
}

pub fn wait_until(mut condition: impl FnMut() -> bool) {
    wait_for(|| condition().then_some(()));
}

/// Lays out one frame of an interface without a window.
pub fn lay_out(ctx: &Context, screen: Vec2, show: impl FnMut(&mut Ui)) -> FullOutput {
    lay_out_after(Vec::new(), ctx, (screen, show))
}

fn lay_out_after(events: Vec<Event>, ctx: &Context, (screen, show): (Vec2, impl FnMut(&mut Ui))) -> FullOutput {
    let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, screen));
    let mut output = ctx.run_ui(RawInput { screen_rect, events, ..Default::default() }, show);
    output.textures_delta.clear();

    output
}

/// Shows a dialog and presses a button in it. Its place is how often it takes the tab key to get there.
pub fn press_button(place: usize, ctx: &Context, mut show: impl FnMut(&mut Ui)) {
    let leave_focus = iter::once(Key::Escape);
    let go_to_button = iter::repeat_n(Key::Tab, place);

    for key in leave_focus.chain(go_to_button).chain([Key::Enter]) {
        let pressed = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        lay_out_after(vec![pressed], ctx, (DIALOG_SCREEN, &mut show));
    }
}

/// The room that an interface takes.
pub fn measure(screen: Vec2, mut show: impl FnMut(&mut Ui)) -> Vec2 {
    let ctx = Context::default();
    theme::apply(&ctx);
    let mut size = Vec2::ZERO;

    for _ in 0..LAYOUT_PASSES {
        lay_out(&ctx, screen, |ui| size = ui.vertical(&mut show).response.rect.size());
    }

    size
}

/// What an interface paints.
pub fn shapes(screen: Vec2, show: impl FnMut(&mut Ui)) -> Vec<Shape> {
    let ctx = Context::default();
    theme::apply(&ctx);

    lay_out(&ctx, screen, show).shapes.into_iter().map(|clipped| clipped.shape).collect()
}

pub fn text_width(text: &str, font: FontId) -> f32 {
    let ctx = Context::default();
    theme::apply(&ctx);
    let mut width = 0.0;
    lay_out(&ctx, DIALOG_SCREEN, |ui| {
        width = ui.painter().layout_no_wrap(text.to_string(), font.clone(), theme::TEXT).size().x;
    });

    width
}

/// How wide the widest rectangle is that an interface fills with `color`.
pub fn filled_width(color: Color32, screen: Vec2, show: impl FnMut(&mut Ui)) -> f32 {
    let widths = shapes(screen, show).into_iter().filter_map(|shape| match shape {
        Shape::Rect(filled) if filled.fill == color => Some(filled.rect.width()),
        _ => None,
    });

    widths.fold(0.0, f32::max)
}

/// An extraction of `sample.7z` that took half a second.
pub fn ended_extraction(error: Option<Error>, warnings: Vec<String>) -> Outcome {
    let request = JobRequest::Extract { archive: PathBuf::from("sample.7z"), options: ExtractOptions::new("sample") };

    Outcome { request, elapsed: Duration::from_millis(500), error, warnings, processed: 0, written: None }
}

/// More warnings than any window has room for, with paths that offer no space to break the line at.
pub fn endless_warnings() -> Vec<String> {
    let path = "a-folder-with-a-long-name/".repeat(DEEP_NESTING);

    (0..MANY_WARNINGS).map(|index| format!("{path}{index}: access denied")).collect()
}

pub fn write_note(folder: &Path) -> PathBuf {
    let note = folder.join("note.txt");
    fs::write(&note, "a note").unwrap();

    note
}

pub fn write_zip(folder: &Path, name: &str) -> PathBuf {
    let archive = folder.join(name);
    let options = CompressOptions::new(ArchiveFormat::Zip);
    rustyzip_core::compress(&[write_note(folder)], &archive, &options, &Progress::default()).unwrap();

    archive
}

/// Holds a file, and a device, which nothing can unpack.
pub fn write_tar_with_a_device(folder: &Path) -> PathBuf {
    let mut builder = tar::Builder::new(Vec::new());

    for (name, entry_type) in [("device", tar::EntryType::Char), ("note.txt", tar::EntryType::Regular)] {
        let mut header = tar::Header::new_ustar();
        header.set_path(name).unwrap();
        header.set_entry_type(entry_type);
        header.set_mode(0o644);
        header.set_size(0);
        header.set_cksum();
        builder.append(&header, io::empty()).unwrap();
    }

    let archive = folder.join("device.tar");
    fs::write(&archive, builder.into_inner().unwrap()).unwrap();

    archive
}
