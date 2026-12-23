use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use eframe::egui::Context;
use rustyzip_core::{Progress, SourceSummary, format_size, summarize_sources};

use crate::text::pluralize;

const POLL_INTERVAL: Duration = Duration::from_millis(100);

type Measured = Result<SourceSummary, String>;

pub struct SourceScan {
    progress: Arc<Progress>,
    running: Option<Receiver<Measured>>,
    measured: Option<Measured>,
}

impl SourceScan {
    pub fn start(inputs: Vec<PathBuf>, exclude: Vec<String>) -> Self {
        let progress = Arc::new(Progress::default());
        let worker_progress = Arc::clone(&progress);
        let (sender, running) = mpsc::channel();
        thread::spawn(move || {
            let measured = summarize_sources(&inputs, &exclude, &worker_progress);
            // A replaced scan is cancelled and dropped; then nobody is left to hear the result.
            let _ = sender.send(measured.map_err(|error| error.to_string()));
        });

        Self { progress, running: Some(running), measured: None }
    }

    pub fn poll(&mut self, ctx: &Context) {
        let Some(running) = &self.running else {
            return;
        };

        match running.try_recv() {
            Ok(measured) => self.finish(measured),
            Err(TryRecvError::Empty) => ctx.request_repaint_after(POLL_INTERVAL),
            Err(TryRecvError::Disconnected) => {
                self.finish(Err("measuring the items stopped without a result".to_string()))
            }
        }
    }

    fn finish(&mut self, measured: Measured) {
        self.measured = Some(measured);
        self.running = None;
    }

    /// `None` as long as the items are not measured.
    pub fn summary(&self) -> Option<&SourceSummary> {
        self.measured.as_ref()?.as_ref().ok()
    }

    pub fn describe(&self) -> Result<String, &str> {
        match &self.measured {
            None => Ok("Measuring…".to_string()),
            Some(Ok(summary)) => Ok(describe_summary(summary)),
            Some(Err(message)) => Err(message),
        }
    }
}

#[cfg(test)]
impl SourceScan {
    /// Items that are measured already: files of the same size.
    pub fn of_files(files: usize, size: u64) -> Self {
        let summary = SourceSummary { files, folders: 0, bytes: files as u64 * size, largest_file: size };

        Self { progress: Arc::default(), running: None, measured: Some(Ok(summary)) }
    }
}

impl Drop for SourceScan {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

fn describe_summary(summary: &SourceSummary) -> String {
    let files = pluralize(summary.files, "file");
    let size = format_size(summary.bytes);

    match summary.folders {
        0 => format!("{files}, {size}"),
        folders => format!("{files}, {}, {size}", pluralize(folders, "folder")),
    }
}
