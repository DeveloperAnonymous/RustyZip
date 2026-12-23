use std::io;
use std::path::Path;
use std::process::Command;

pub fn reveal_in_file_manager(path: &Path) -> io::Result<()> {
    file_manager_command(path).spawn().map(drop)
}

#[cfg(target_os = "windows")]
fn file_manager_command(path: &Path) -> Command {
    use std::os::windows::process::CommandExt;

    let mut command = Command::new("explorer");
    command.raw_arg(format!("/select,\"{}\"", path.display()));

    command
}

#[cfg(target_os = "macos")]
fn file_manager_command(path: &Path) -> Command {
    let mut command = Command::new("open");
    command.arg("-R").arg(path);

    command
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn file_manager_command(path: &Path) -> Command {
    let folder = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    let mut command = Command::new("xdg-open");
    command.arg(folder);

    command
}
