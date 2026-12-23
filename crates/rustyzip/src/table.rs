use std::ops::Range;

use eframe::egui::{
    Align2, Color32, FontId, Modifiers, Pos2, Rect, Response, ScrollArea, Sense, Shape, Stroke, Ui, pos2, vec2,
};
use rustyzip_core::format_size;

use crate::browser::{Browser, Column};
use crate::icons::{Icon, IconStyle};
use crate::location::Row;
use crate::text::format_modified;
use crate::theme::{
    BODY_SIZE, CAPTION_SIZE, FAINT, LINE, MUTED, ROW_HOVER, SELECTED_ROW, TEXT, VERDIGRIS, regular, semibold,
};
use crate::widgets::{Bar, control_rounding};

const ROW_HEIGHT: f32 = 40.0;
const HEADER_HEIGHT: f32 = 28.0;
const ROW_PADDING: f32 = 12.0;
const SIZE_WIDTH: f32 = 110.0;
const PACKED_WIDTH: f32 = 164.0;
const MODIFIED_WIDTH: f32 = 110.0;
const PACKED_INDENT: f32 = 24.0;
const RATIO_BAR: [f32; 2] = [56.0, 6.0];
const RATIO_GAP: f32 = 8.0;
const ICON_SIZE: f32 = 18.0;
const ICON_GAP: f32 = 10.0;
const ICON_STROKE: f32 = 1.6;
const ARROW_GAP: f32 = 9.0;
const ARROW_HALF_WIDTH: f32 = 3.5;
const ARROW_HALF_HEIGHT: f32 = 2.5;
const ARROW_UP: f32 = -1.0;
const ARROW_DOWN: f32 = 1.0;

struct CellText<'a> {
    cell: Rect,
    text: &'a str,
    font: FontId,
    color: Color32,
    align: Align2,
}

impl CellText<'_> {
    fn paint(self, ui: &Ui) -> Rect {
        let painter = ui.painter().with_clip_rect(self.cell.intersect(ui.clip_rect()));

        painter.text(self.align.pos_in_rect(&self.cell), self.align, self.text, self.font, self.color)
    }
}

pub fn show_table(ui: &mut Ui, browser: &mut Browser) -> Option<usize> {
    ui.spacing_mut().item_spacing.y = 0.0;
    show_header(ui, browser);
    let row_count = browser.rows().len();
    let rows = ScrollArea::vertical()
        .auto_shrink(false)
        .show_rows(ui, ROW_HEIGHT, row_count, |ui, visible| show_rows(ui, browser, visible));

    rows.inner
}

fn visible_columns(browser: &Browser) -> Vec<Column> {
    let packed = browser.location().is_archive().then_some(Column::Packed);

    [Some(Column::Name), Some(Column::Size), packed, Some(Column::Modified)].into_iter().flatten().collect()
}

fn fixed_width(column: Column) -> f32 {
    match column {
        Column::Name => 0.0,
        Column::Size => SIZE_WIDTH,
        Column::Packed => PACKED_WIDTH,
        Column::Modified => MODIFIED_WIDTH,
    }
}

fn label(column: Column) -> &'static str {
    match column {
        Column::Name => "Name",
        Column::Size => "Size",
        Column::Packed => "Packed",
        Column::Modified => "Modified",
    }
}

fn alignment(column: Column) -> Align2 {
    match column {
        Column::Size | Column::Modified => Align2::RIGHT_CENTER,
        Column::Name | Column::Packed => Align2::LEFT_CENTER,
    }
}

fn split_cells(row: Rect, columns: &[Column]) -> Vec<(Column, Rect)> {
    let row = row.shrink2(vec2(ROW_PADDING, 0.0));
    let fixed_total: f32 = columns.iter().map(|column| fixed_width(*column)).sum();
    let name_width = row.width() - fixed_total;
    let mut left = row.left();
    let mut cells = Vec::with_capacity(columns.len());

    for column in columns {
        let width = match column {
            Column::Name => name_width,
            other => fixed_width(*other),
        };
        cells.push((*column, Rect::from_min_size(pos2(left, row.top()), vec2(width, row.height()))));
        left += width;
    }

    cells
}

fn text_cell(column: Column, cell: Rect) -> Rect {
    match column {
        Column::Packed => cell.with_min_x(cell.left() + PACKED_INDENT),
        _ => cell,
    }
}

fn show_header(ui: &mut Ui, browser: &mut Browser) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_HEIGHT), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, LINE));

    for (column, cell) in split_cells(rect, &visible_columns(browser)) {
        let response = ui.interact(cell, ui.scope_id().with(label(column)), Sense::click());
        paint_header_cell(ui, browser, (column, cell));

        if response.clicked() {
            browser.sort_by(column);
        }
    }
}

fn paint_header_cell(ui: &Ui, browser: &Browser, (column, cell): (Column, Rect)) {
    let align = alignment(column);
    let text = CellText {
        cell: text_cell(column, cell),
        text: label(column),
        font: semibold(CAPTION_SIZE),
        color: MUTED,
        align,
    }
    .paint(ui);

    let sort = browser.sort();
    if sort.column != column {
        return;
    }

    let center_x = match align {
        Align2::RIGHT_CENTER => text.left() - ARROW_GAP,
        _ => text.right() + ARROW_GAP,
    };
    let direction = if sort.ascending { ARROW_UP } else { ARROW_DOWN };
    paint_arrow(ui, pos2(center_x, text.center().y), direction);
}

fn paint_arrow(ui: &Ui, center: Pos2, direction: f32) {
    let base_y = center.y - direction * ARROW_HALF_HEIGHT;
    let points = vec![
        pos2(center.x - ARROW_HALF_WIDTH, base_y),
        pos2(center.x + ARROW_HALF_WIDTH, base_y),
        pos2(center.x, center.y + direction * ARROW_HALF_HEIGHT),
    ];
    ui.painter().add(Shape::convex_polygon(points, MUTED, Stroke::NONE));
}

fn show_rows(ui: &mut Ui, browser: &mut Browser, visible: Range<usize>) -> Option<usize> {
    let columns = visible_columns(browser);
    let mut opened = None;

    for index in visible {
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
        paint_background(ui, &response, browser.is_selected(index).then_some(SELECTED_ROW));
        paint_row(ui, &browser.rows()[index], split_cells(rect, &columns));

        if response.double_clicked() {
            opened = Some(index);
        }

        if response.clicked() {
            select_clicked(browser, index, ui.ctx().input(|input| input.modifiers));
        }
    }

    opened
}

fn paint_background(ui: &Ui, response: &Response, selected: Option<Color32>) {
    let hovered = response.hovered().then_some(ROW_HOVER);

    if let Some(fill) = selected.or(hovered) {
        ui.painter().rect_filled(response.rect, control_rounding(), fill);
    }
}

fn select_clicked(browser: &mut Browser, index: usize, modifiers: Modifiers) {
    if modifiers.shift {
        return browser.select_range_to(index);
    }

    if modifiers.command {
        return browser.toggle_selection(index);
    }

    browser.select_only(index);
}

fn paint_row(ui: &Ui, row: &Row, cells: Vec<(Column, Rect)>) {
    for (column, cell) in cells {
        match column {
            Column::Name => paint_name(ui, row, cell),
            Column::Size => paint_value(ui, (column, cell), (row.size.map(format_size), TEXT)),
            Column::Packed => paint_packed(ui, row, text_cell(column, cell)),
            Column::Modified => paint_value(ui, (column, cell), (row.modified.map(format_modified), MUTED)),
        }
    }
}

fn paint_value(ui: &Ui, (column, cell): (Column, Rect), (value, color): (Option<String>, Color32)) {
    if let Some(text) = value {
        CellText { cell, text: &text, font: regular(BODY_SIZE), color, align: alignment(column) }.paint(ui);
    }
}

fn paint_name(ui: &Ui, row: &Row, cell: Rect) {
    let icon_rect =
        Rect::from_center_size(pos2(cell.left() + ICON_SIZE / 2.0, cell.center().y), vec2(ICON_SIZE, ICON_SIZE));
    let (icon, color, font) = match row.is_dir {
        true => (Icon::Folder, VERDIGRIS, semibold(BODY_SIZE)),
        false => (Icon::File, FAINT, regular(BODY_SIZE)),
    };
    IconStyle { size: ICON_SIZE, color, stroke_width: ICON_STROKE }.paint(ui.painter(), icon_rect, icon);
    let cell = cell.with_min_x(icon_rect.right() + ICON_GAP);
    CellText { cell, text: &row.name, font, color: TEXT, align: Align2::LEFT_CENTER }.paint(ui);
}

fn paint_packed(ui: &Ui, row: &Row, cell: Rect) {
    let Some(packed) = row.packed else {
        return;
    };

    let bar = Rect::from_min_size(pos2(cell.left(), cell.center().y - RATIO_BAR[1] / 2.0), RATIO_BAR.into());

    if let Some(size) = row.size.filter(|size| *size > 0) {
        Bar { fraction: packed as f32 / size as f32, color: VERDIGRIS }.paint(ui.painter(), bar);
    }

    let cell = cell.with_min_x(bar.right() + RATIO_GAP);
    CellText { cell, text: &format_size(packed), font: regular(BODY_SIZE), color: MUTED, align: Align2::LEFT_CENTER }
        .paint(ui);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::text_width;

    #[test]
    fn the_widest_values_fit_into_their_columns() {
        let width = |text| text_width(text, regular(BODY_SIZE));

        assert!(width("1023.9 MiB") <= SIZE_WIDTH);
        assert!(width("1023.9 MiB") <= PACKED_WIDTH - PACKED_INDENT - RATIO_BAR[0] - RATIO_GAP);
        assert!(width("30 Nov 2026") <= MODIFIED_WIDTH);
    }
}
