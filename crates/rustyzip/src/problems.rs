use eframe::egui::{Margin, RichText, ScrollArea, Ui};

use crate::text::describe_rest;
use crate::theme::{MUTED, SMALL_SIZE, WARNING};

const SCROLL_BAR_ROOM: Margin = Margin { left: 0, right: 12, top: 0, bottom: 0 };
/// The window stands still for seconds when it has to lay out a hundred thousand.
const LISTED_WARNINGS: usize = 500;

/// Holds a list of any length: grows with it up to `height`, and scrolls from there on.
pub fn problem_list(height: f32) -> ScrollArea {
    ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .content_margin(SCROLL_BAR_ROOM)
}

pub fn show_warnings(ui: &mut Ui, warnings: &[String]) {
    for warning in warnings.iter().take(LISTED_WARNINGS) {
        ui.label(RichText::new(warning).color(WARNING).size(SMALL_SIZE));
    }

    if let Some(rest) = describe_rest(warnings.len(), LISTED_WARNINGS) {
        ui.label(RichText::new(rest).color(MUTED).size(SMALL_SIZE));
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Vec2, vec2};

    use super::*;
    use crate::testing::measure;

    const SCREEN: Vec2 = vec2(400.0, 300.0);

    fn height_of(count: usize) -> f32 {
        let warnings = vec!["device: skipped".to_string(); count];

        measure(SCREEN, |ui| show_warnings(ui, &warnings)).y
    }

    #[test]
    fn an_endless_list_is_no_longer_than_a_long_one() {
        assert_eq!(height_of(LISTED_WARNINGS * 100), height_of(LISTED_WARNINGS + 1));
    }
}
