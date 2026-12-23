use eframe::egui::{Color32, CornerRadius, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2, pos2};

use crate::theme::RUST;

const VIEW_BOX: f32 = 24.0;
const FOLDER_OUTLINE: [[f32; 2]; 10] = [
    [3.0, 6.5],
    [4.5, 5.0],
    [9.0, 5.0],
    [11.0, 7.0],
    [19.5, 7.0],
    [21.0, 8.5],
    [21.0, 17.5],
    [19.5, 19.0],
    [4.5, 19.0],
    [3.0, 17.5],
];
const FILE_OUTLINE: [[f32; 2]; 5] = [[7.0, 3.0], [14.0, 3.0], [19.0, 8.0], [19.0, 21.0], [7.0, 21.0]];
const FILE_FOLD: [[f32; 2]; 3] = [[14.0, 3.0], [14.0, 8.0], [19.0, 8.0]];
const CHECK_MARK: [[f32; 2]; 3] = [[5.0, 12.0], [9.0, 16.0], [19.0, 6.0]];
const WARNING_OUTLINE: [[f32; 2]; 3] = [[12.0, 3.5], [22.0, 20.5], [2.0, 20.5]];
const WARNING_BAR: [[f32; 2]; 2] = [[12.0, 9.5], [12.0, 14.5]];
const WARNING_DOT: [[f32; 2]; 2] = [[12.0, 16.5], [12.0, 18.3]];
const LOGO_LETTER: Color32 = Color32::from_rgb(0xFF, 0xF6, 0xEE);
const LOGO_ROUNDING: f32 = 0.2;
const LOGO_BARS: [[[f32; 2]; 2]; 2] = [[[4.9, 4.8], [19.1, 8.7]], [[4.9, 15.3], [19.1, 19.2]]];
const LOGO_DIAGONAL: [[f32; 2]; 4] = [[13.1, 8.6], [19.1, 8.6], [10.9, 15.4], [4.9, 15.4]];

#[derive(Clone, Copy)]
pub enum Icon {
    Folder,
    File,
    Check,
    Warning,
}

pub struct IconStyle {
    pub size: f32,
    pub color: Color32,
    pub stroke_width: f32,
}

impl IconStyle {
    pub fn show(&self, ui: &mut Ui, icon: Icon) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(self.size), Sense::hover());
        self.paint(ui.painter(), rect, icon);
    }

    pub fn paint(&self, painter: &Painter, rect: Rect, icon: Icon) {
        let canvas = Canvas { painter, rect, stroke: Stroke::new(self.stroke_width, self.color) };

        match icon {
            Icon::Folder => canvas.outline(&FOLDER_OUTLINE),
            Icon::File => canvas.file(),
            Icon::Check => canvas.line(&CHECK_MARK),
            Icon::Warning => canvas.warning(),
        }
    }
}

struct Canvas<'a> {
    painter: &'a Painter,
    rect: Rect,
    stroke: Stroke,
}

impl Canvas<'_> {
    fn scale(&self) -> f32 {
        self.rect.width() / VIEW_BOX
    }

    fn place(&self, point: [f32; 2]) -> Pos2 {
        pos2(self.rect.left() + point[0] * self.scale(), self.rect.top() + point[1] * self.scale())
    }

    fn points(&self, path: &[[f32; 2]]) -> Vec<Pos2> {
        path.iter().map(|point| self.place(*point)).collect()
    }

    fn outline(&self, path: &[[f32; 2]]) {
        self.painter.add(Shape::closed_line(self.points(path), self.stroke));
    }

    fn line(&self, path: &[[f32; 2]]) {
        self.painter.add(Shape::line(self.points(path), self.stroke));
    }

    fn file(&self) {
        self.outline(&FILE_OUTLINE);
        self.line(&FILE_FOLD);
    }

    fn warning(&self) {
        self.outline(&WARNING_OUTLINE);
        self.line(&WARNING_BAR);
        self.line(&WARNING_DOT);
    }
}

/// The small version of the app icon: a Z without its zipper, which would blur at this size.
pub fn show_logo(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let canvas = Canvas { painter: ui.painter(), rect, stroke: Stroke::NONE };
    let rounding = CornerRadius::same((size * LOGO_ROUNDING) as u8);
    canvas.painter.rect_filled(rect, rounding, RUST);

    for [top_left, bottom_right] in LOGO_BARS {
        let bar = Rect::from_min_max(canvas.place(top_left), canvas.place(bottom_right));
        canvas.painter.rect_filled(bar, CornerRadius::ZERO, LOGO_LETTER);
    }

    canvas.painter.add(Shape::convex_polygon(canvas.points(&LOGO_DIAGONAL), LOGO_LETTER, Stroke::NONE));
}
