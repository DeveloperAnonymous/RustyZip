use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW,
};
use windows_core::PCWSTR;

use crate::verb::Verb;

const APP_FILE_NAME: &str = "rustyzip.exe";
const MAX_LONG_PATH: usize = 32_768;

/// `rustyzip.exe`, which is installed next to this DLL.
pub fn app_path() -> io::Result<PathBuf> {
    let mut module = HMODULE::default();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let address_inside_dll = PCWSTR(app_path as *const u16);
    // SAFETY: the address is a function of this DLL, and `module` outlives the call.
    unsafe { GetModuleHandleExW(flags, address_inside_dll, &mut module)? };

    let mut buffer = vec![0; MAX_LONG_PATH];

    // SAFETY: `module` is loaded, since this code runs from it.
    let length = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])).with_file_name(APP_FILE_NAME))
}

pub fn start_app(verb: Verb, selection: &[PathBuf]) -> io::Result<()> {
    let list = write_selection(selection)?;

    let started = Command::new(app_path()?).args(verb.arguments()).arg("--list").arg(&list).spawn();
    if started.is_err() {
        fs::remove_file(&list)?;
    }

    started.map(drop)
}

/// A large selection does not fit on a command line, so the paths travel in a file that the
/// app deletes once it has read it.
fn write_selection(selection: &[PathBuf]) -> io::Result<PathBuf> {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
    let list = std::env::temp_dir().join(format!("rustyzip-{}-{unique}.txt", std::process::id()));
    let mut text = String::new();

    for path in selection {
        text.push_str(utf8_path(path)?);
        text.push('\n');
    }

    File::create_new(&list)?.write_all(text.as_bytes())?;

    Ok(list)
}

fn utf8_path(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| io::Error::other(format!("{} is not a valid Unicode name", path.display())))
}
