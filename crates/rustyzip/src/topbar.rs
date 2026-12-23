use std::path::PathBuf;

use eframe::egui::text::CCursorRange;
use eframe::egui::{Align, Button, Key, Label, Layout, RichText, Sense, TextEdit, Ui, vec2};

use crate::browser::Browser;
use crate::icons::show_logo;
use crate::location::{Crumb, Location};
use crate::places::Place;
use crate::theme::{BODY_SIZE, CONTROL_HEIGHT, ERROR, MUTED, SMALL_SIZE, TEXT, bold, regular, semibold};
use crate::widgets::light_button;

const LOGO_SIZE: f32 = 22.0;
const NAME_SIZE: f32 = 15.0;
const NAME_GAP: f32 = 8.0;
const VISIBLE_CRUMBS: usize = 4;
const CRUMB_SEPARATOR: &str = "/";
const HIDDEN_CRUMBS: &str = "…";
const PLACES_LABEL: &str = "Go to";

pub enum Command {
    Navigate(Location),
    OpenPath(PathBuf),
    RefreshPlaces,
    Test,
    Extract,
    Add,
    Open,
}

pub struct AddressEdit {
    text: String,
    error: Option<String>,
    wants_focus: bool,
}

impl AddressEdit {
    pub fn at(location: &Location) -> Self {
        Self { text: location.address(), error: None, wants_focus: true }
    }

    fn show(&mut self, ui: &mut Ui) -> AddressOutcome {
        let mut output = TextEdit::singleline(&mut self.text).desired_width(f32::INFINITY).show(ui);

        if self.wants_focus {
            output.response.request_focus();
            output.state.cursor.set_char_range(Some(CCursorRange::select_all(&output.galley)));
            output.state.store(ui.ctx(), output.response.id);
            self.wants_focus = false;
        }

        let entered = ui.ctx().input(|input| input.key_pressed(Key::Enter));

        match (output.response.lost_focus(), entered) {
            (true, true) => self.submit(),
            (true, false) => AddressOutcome::Cancelled,
            (false, _) => AddressOutcome::Editing,
        }
    }

    fn submit(&mut self) -> AddressOutcome {
        match resolve_path(&self.text) {
            Ok(path) => AddressOutcome::Opened(path),
            Err(message) => {
                self.error = Some(message);
                self.wants_focus = true;
                AddressOutcome::Editing
            }
        }
    }
}

enum AddressOutcome {
    Editing,
    Cancelled,
    Opened(PathBuf),
}

fn resolve_path(text: &str) -> Result<PathBuf, String> {
    let path = std::path::absolute(text.trim()).map_err(|error| error.to_string())?;
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }

    Ok(path)
}

pub struct TopBar<'a> {
    pub browser: &'a Browser,
    pub address: &'a mut Option<AddressEdit>,
    pub places: &'a [Place],
    pub busy: bool,
}

impl TopBar<'_> {
    pub fn show(&mut self, ui: &mut Ui) -> Option<Command> {
        let row = Layout::left_to_right(Align::Center);
        let size = vec2(ui.available_width(), CONTROL_HEIGHT);
        let command = ui.allocate_ui_with_layout(size, row, |ui| self.show_row(ui)).inner;

        if let Some(error) = self.address.as_ref().and_then(|edit| edit.error.as_ref()) {
            ui.label(RichText::new(error).color(ERROR).size(SMALL_SIZE));
        }

        command
    }

    fn start_editing(&mut self) {
        *self.address = Some(AddressEdit::at(self.browser.location()));
    }

    fn show_row(&mut self, ui: &mut Ui) -> Option<Command> {
        show_logo(ui, LOGO_SIZE);
        ui.label(RichText::new(crate::APP_NAME).font(bold(NAME_SIZE)).color(TEXT));
        ui.add_space(NAME_GAP);
        let places = self.places;
        let menu = ui.menu_button(PLACES_LABEL, |ui| pick_place(ui, places));
        let refresh = menu.response.clicked().then_some(Command::RefreshPlaces);
        let place = menu.inner.flatten().map(Command::OpenPath);
        let rest = ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.show_actions_and_location(ui)).inner;

        place.or(rest).or(refresh)
    }

    fn show_actions_and_location(&mut self, ui: &mut Ui) -> Option<Command> {
        let action = self.show_actions(ui);
        let navigation = ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.show_location(ui)).inner;

        action.or(navigation)
    }

    fn show_location(&mut self, ui: &mut Ui) -> Option<Command> {
        let Some(edit) = self.address.as_mut() else {
            return self.show_crumbs(ui);
        };

        match edit.show(ui) {
            AddressOutcome::Editing => None,
            AddressOutcome::Cancelled => {
                *self.address = None;
                None
            }
            AddressOutcome::Opened(path) => {
                *self.address = None;
                Some(Command::OpenPath(path))
            }
        }
    }

    fn show_crumbs(&mut self, ui: &mut Ui) -> Option<Command> {
        let crumbs = self.browser.location().crumbs();
        let hidden = crumbs.len().saturating_sub(VISIBLE_CRUMBS);

        if hidden > 0 {
            ui.label(RichText::new(HIDDEN_CRUMBS).color(MUTED));
        }

        let (current, ancestors) = crumbs.split_last().expect("every location has at least one crumb");
        let clicked: Vec<&Crumb> = ancestors.iter().skip(hidden).filter(|crumb| show_ancestor(ui, crumb)).collect();
        ui.label(crumb_text(current).color(TEXT));

        if ui.allocate_response(ui.available_size(), Sense::click()).clicked() {
            self.start_editing();
        }

        clicked.first().map(|crumb| Command::Navigate(crumb.location.clone()))
    }

    fn show_actions(&self, ui: &mut Ui) -> Option<Command> {
        if self.browser.location().is_archive() {
            return self.show_archive_actions(ui, self.browser.selected_count());
        }

        show_folder_actions(ui)
    }

    fn show_archive_actions(&self, ui: &mut Ui, selected: usize) -> Option<Command> {
        let extract_label = match selected {
            0 => "Extract all".to_string(),
            count => format!("Extract {count} selected"),
        };
        let extract = ui.add_enabled(!self.busy, light_button(&extract_label)).clicked();
        let test = ui.add_enabled(!self.busy, Button::new("Test")).clicked();

        extract.then_some(Command::Extract).or(test.then_some(Command::Test))
    }
}

fn pick_place(ui: &mut Ui, places: &[Place]) -> Option<PathBuf> {
    let picked = places.iter().filter(|place| ui.button(&place.label).clicked()).last();

    if picked.is_some() {
        ui.close();
    }

    picked.map(|place| place.path.clone())
}

fn show_folder_actions(ui: &mut Ui) -> Option<Command> {
    let add = ui.add(light_button("Add files")).clicked();
    let open = ui.button("Open archive").clicked();

    add.then_some(Command::Add).or(open.then_some(Command::Open))
}

fn crumb_text(crumb: &Crumb) -> RichText {
    let font = if crumb.names_archive { semibold(BODY_SIZE) } else { regular(BODY_SIZE) };

    RichText::new(&crumb.label).font(font)
}

fn show_ancestor(ui: &mut Ui, crumb: &Crumb) -> bool {
    let color = if crumb.names_archive { TEXT } else { MUTED };
    let label = Label::new(crumb_text(crumb).color(color)).selectable(false).sense(Sense::click());
    let clicked = ui.add(label).clicked();
    ui.label(RichText::new(CRUMB_SEPARATOR).color(MUTED));

    clicked
}
