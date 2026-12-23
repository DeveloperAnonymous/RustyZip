use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use tempfile::TempDir;

/// One bzip2 thread needs seconds for this, long after the interrupt has come.
const INPUT_SIZE: usize = 64 << 20;
const POLL_INTERVAL: Duration = Duration::from_millis(5);

fn noise(size: usize) -> Vec<u8> {
    let mut state: u32 = 0x9E37_79B9;

    std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state.to_le_bytes()
    })
    .take(size / size_of::<u32>())
    .flatten()
    .collect()
}

/// Its own process group keeps the interrupt away from this test and from the user's terminal.
#[cfg(windows)]
fn start_alone(command: &mut Command) -> Child {
    use std::os::windows::process::CommandExt;

    use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

    command.creation_flags(CREATE_NEW_PROCESS_GROUP).spawn().unwrap()
}

#[cfg(unix)]
fn start_alone(command: &mut Command) -> Child {
    command.spawn().unwrap()
}

/// Windows sends Ctrl+C only to whole consoles, but Ctrl+Break also to a single process group.
#[cfg(windows)]
fn interrupt(job: &Child) {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};

    // SAFETY: the call takes no pointers, and the group is the one of `job`, which still runs.
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, job.id()) };
    assert_ne!(sent, 0, "{}", std::io::Error::last_os_error());
}

#[cfg(unix)]
fn interrupt(job: &Child) {
    let sent = Command::new("kill").args(["-INT", &job.id().to_string()]).status().unwrap();
    assert!(sent.success());
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().next().is_none()
}

#[test]
fn an_interrupted_job_leaves_nothing_behind() {
    let folder = TempDir::new().unwrap();
    let input = folder.path().join("noise.bin");
    let output = folder.path().join("output");
    fs::write(&input, noise(INPUT_SIZE)).unwrap();
    fs::create_dir(&output).unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_rz"));
    command.arg("a").arg(output.join("noise.tar.bz2")).arg(&input).args(["--threads", "1"]).stderr(Stdio::piped());
    let mut job = start_alone(&mut command);

    while is_empty(&output) {
        assert!(job.try_wait().unwrap().is_none(), "the job ended before it wrote anything");
        thread::sleep(POLL_INTERVAL);
    }

    interrupt(&job);

    let ended = job.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ended.stderr), "error: cancelled\n");
    assert_eq!(ended.status.code(), Some(1));
    assert!(is_empty(&output));
}
