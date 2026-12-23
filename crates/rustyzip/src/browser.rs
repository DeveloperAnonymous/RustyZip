use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use crate::location::{Location, Row};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    Size,
    Packed,
    Modified,
}

#[derive(Clone, Copy)]
pub struct Sort {
    pub column: Column,
    pub ascending: bool,
}

impl Sort {
    fn compare(self, left: &Row, right: &Row) -> Ordering {
        let by_column = match self.column {
            Column::Name => left.folded_name.cmp(&right.folded_name),
            Column::Size => left.size.cmp(&right.size),
            Column::Packed => left.packed.cmp(&right.packed),
            Column::Modified => left.modified.cmp(&right.modified),
        };
        let directed = if self.ascending { by_column } else { by_column.reverse() };

        right.is_dir.cmp(&left.is_dir).then(directed)
    }
}

pub struct ArchiveTarget {
    pub archive: PathBuf,
    /// Paths in the archive. Without any, all of it is meant.
    pub selection: Vec<String>,
}

pub struct Browser {
    location: Location,
    rows: Vec<Row>,
    selection: BTreeSet<usize>,
    selection_changes: u64,
    anchor: usize,
    sort: Sort,
}

impl Browser {
    pub fn open(location: Location) -> io::Result<Self> {
        let mut browser = Self {
            location: location.clone(),
            rows: Vec::new(),
            selection: BTreeSet::new(),
            selection_changes: 0,
            anchor: 0,
            sort: Sort { column: Column::Name, ascending: true },
        };
        browser.navigate(location)?;

        Ok(browser)
    }

    pub fn navigate(&mut self, location: Location) -> io::Result<()> {
        let mut rows = location.rows()?;
        rows.sort_by(|left, right| self.sort.compare(left, right));
        self.rows = rows;
        self.location = location;
        self.replace_selection(BTreeSet::new());

        Ok(())
    }

    pub fn open_row(&mut self, index: usize) -> io::Result<()> {
        self.navigate(self.location.child(&self.rows[index].name))
    }

    pub fn reload(&mut self) -> io::Result<()> {
        self.navigate(self.location.clone())
    }

    pub fn sort_by(&mut self, column: Column) {
        let ascending = self.sort.column != column || !self.sort.ascending;
        self.sort = Sort { column, ascending };
        self.rows.sort_by(|left, right| self.sort.compare(left, right));
        self.replace_selection(BTreeSet::new());
    }

    fn replace_selection(&mut self, selection: BTreeSet<usize>) {
        self.anchor = selection.last().copied().unwrap_or(0);
        self.selection = selection;
        self.selection_changes += 1;
    }

    pub fn select_only(&mut self, index: usize) {
        self.replace_selection(BTreeSet::from([index]));
    }

    pub fn toggle_selection(&mut self, index: usize) {
        if !self.selection.remove(&index) {
            self.selection.insert(index);
        }

        self.anchor = index;
        self.selection_changes += 1;
    }

    pub fn select_range_to(&mut self, index: usize) {
        let anchor = self.anchor;
        self.replace_selection((anchor.min(index)..=anchor.max(index)).collect());
        self.anchor = anchor;
    }

    pub fn is_selected(&self, index: usize) -> bool {
        self.selection.contains(&index)
    }

    pub fn selected_count(&self) -> usize {
        self.selection.len()
    }

    pub fn selection_changes(&self) -> u64 {
        self.selection_changes
    }

    pub fn disk_path(&self, index: usize) -> Option<PathBuf> {
        match &self.location {
            Location::Folder(folder) => Some(folder.join(&self.rows[index].name)),
            Location::Archive(_) => None,
        }
    }

    pub fn selected_disk_paths(&self) -> Vec<PathBuf> {
        self.selection.iter().filter_map(|index| self.disk_path(*index)).collect()
    }

    pub fn archive_target(&self) -> Option<ArchiveTarget> {
        let Location::Archive(view) = &self.location else {
            return None;
        };

        let selected = self.selection.iter().map(|index| view.entry_path(&self.rows[*index].name)).collect();

        Some(ArchiveTarget { archive: view.path.clone(), selection: selected })
    }

    pub fn location(&self) -> &Location {
        &self.location
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }
}
