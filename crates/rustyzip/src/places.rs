use std::io;
use std::path::PathBuf;

pub struct Place {
    pub label: String,
    pub path: PathBuf,
}

pub fn list_places() -> io::Result<Vec<Place>> {
    let known_folders =
        [("Home", dirs::home_dir()), ("Desktop", dirs::desktop_dir()), ("Downloads", dirs::download_dir())];
    let folders =
        known_folders.into_iter().filter_map(|(label, path)| Some(Place { label: label.to_string(), path: path? }));

    Ok(folders.chain(list_drives()?).collect())
}

/// Asks no drive for anything: one that sleeps or is gone would hold up the window.
#[cfg(windows)]
fn list_drives() -> io::Result<Vec<Place>> {
    // SAFETY: the function takes no arguments.
    let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    if drives == 0 {
        return Err(io::Error::last_os_error());
    }

    let roots = drive_letters(drives).map(|letter| format!("{letter}:\\"));

    Ok(roots.map(|root| Place { path: PathBuf::from(&root), label: root }).collect())
}

/// Windows reports its drives as bits, the lowest one for `A:`.
#[cfg(windows)]
fn drive_letters(drives: u32) -> impl Iterator<Item = char> {
    ('A'..='Z').enumerate().filter(move |(bit, _)| drives & (1 << bit) != 0).map(|(_, letter)| letter)
}

#[cfg(not(windows))]
fn list_drives() -> io::Result<Vec<Place>> {
    Ok(vec![Place { label: "/".to_string(), path: PathBuf::from("/") }])
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn each_bit_is_a_drive_letter() {
        assert_eq!(drive_letters(0b10_1101).collect::<String>(), "ACDF");
    }

    #[test]
    fn the_system_drive_is_listed() {
        let system_drive = format!("{}\\", std::env::var("SystemDrive").unwrap());

        assert!(list_places().unwrap().iter().any(|place| place.label == system_drive));
    }
}
