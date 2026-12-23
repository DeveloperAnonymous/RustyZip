mod cli;
mod interrupt;
mod report;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;

use cli::Cli;

fn main() -> ExitCode {
    match cli::run(Cli::parse().command) {
        Ok(completion) => completion.exit_code(),
        Err(error) => {
            // The exit code tells of the failure even when nobody reads the messages.
            let _ = writeln!(io::stderr(), "error: {error}");
            ExitCode::FAILURE
        }
    }
}
