use eframe::egui::{Align2, Rect, Sense, Ui, vec2};
use rustyzip_core::format_size;

use crate::browser::Browser;
use crate::location::{ArchiveSummary, Location};
use crate::text::{format_percent, pluralize};
use crate::theme::{BODY_SIZE, DISPLAY_SIZE, H1_SIZE, MUTED, RUST, SMALL_SIZE, TEXT, bold, regular};

const HEADER_HEIGHT: f32 = 66.0;
const RATIO_WIDTH: f32 = 170.0;
const RATIO_CAPTION: &str = "of the original size";

pub fn show_header(ui: &mut Ui, browser: &Browser) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_HEIGHT), Sense::hover());
    let location = browser.location();
    let (subtitle, ratio) = match location {
        Location::Folder(_) => (pluralize(browser.rows().len(), "item"), None),
        Location::Archive(view) => (describe_archive(&view.summary), view.summary.packed_fraction()),
    };
    let titles = match ratio {
        Some(_) => rect.with_max_x(rect.right() - RATIO_WIDTH),
        None => rect,
    };
    paint_titles(ui, titles, (&location.name(), &subtitle));

    if let Some(fraction) = ratio {
        paint_ratio(ui, rect, fraction);
    }
}

fn paint_titles(ui: &Ui, rect: Rect, (title, subtitle): (&str, &str)) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.text(rect.left_top(), Align2::LEFT_TOP, title, bold(H1_SIZE), TEXT);
    painter.text(rect.left_bottom(), Align2::LEFT_BOTTOM, subtitle, regular(BODY_SIZE), MUTED);
}

fn paint_ratio(ui: &Ui, rect: Rect, fraction: f64) {
    let painter = ui.painter();
    painter.text(rect.right_top(), Align2::RIGHT_TOP, format_percent(fraction), bold(DISPLAY_SIZE), RUST);
    painter.text(rect.right_bottom(), Align2::RIGHT_BOTTOM, RATIO_CAPTION, regular(SMALL_SIZE), MUTED);
}

fn describe_archive(summary: &ArchiveSummary) -> String {
    let files = pluralize(summary.files, "file");
    let packed = format_size(summary.packed);
    let sizes = match summary.original {
        Some(original) => format!("packed from {} into {packed}", format_size(original)),
        None => format!("packed into {packed}"),
    };
    let methods: Vec<&str> = summary.methods.iter().map(String::as_str).collect();
    let with_methods = match methods.is_empty() {
        true => String::new(),
        false => format!(" with {}", methods.join(", ")),
    };
    let encrypted = if summary.encrypted { ", encrypted" } else { "" };

    format!("{files} {sizes}{with_methods}{encrypted}.")
}
