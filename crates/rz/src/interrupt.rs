use std::io;
use std::process;
use std::sync::Arc;

use rustyzip_core::{Error, Progress, Result};

const FAILURE: i32 = 1;

/// The progress of a job that Ctrl+C cancels, so that it can remove its unfinished files.
/// A second Ctrl+C ends the program at once. Works only once per process.
pub fn interruptible_progress() -> Result<Arc<Progress>> {
    let progress = Arc::new(Progress::default());
    let watched = Arc::clone(&progress);

    ctrlc::set_handler(move || interrupt(&watched)).map_err(|error| Error::Io(io::Error::other(error)))?;

    Ok(progress)
}

fn interrupt(progress: &Progress) {
    if progress.is_cancelled() {
        process::exit(FAILURE);
    }

    progress.cancel();
}
