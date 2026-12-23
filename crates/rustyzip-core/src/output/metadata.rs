//! Times, permissions and attributes of unpacked files and folders.

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io;
use std::path::Path;

use super::EntryMeta;

/// Creates the file of an entry, which must not be there yet. Windows gets the attributes
/// here, because a read-only file can still be written by whoever created it.
#[cfg_attr(not(windows), allow(unused_variables))]
pub(super) fn create_file(target: &Path, entry: &EntryMeta) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::attributes(&mut options, windows::restored_attributes(entry));

    options.open(target)
}

fn times_of(entry: &EntryMeta) -> Option<FileTimes> {
    entry.modified.map(|modified| FileTimes::new().set_modified(modified))
}

pub(super) fn apply_to_file(file: &File, entry: &EntryMeta) -> io::Result<()> {
    if let Some(times) = times_of(entry) {
        file.set_times(times)?;
    }

    #[cfg(unix)]
    if let Some(permissions) = unix::permissions_of(entry) {
        file.set_permissions(permissions)?;
    }

    Ok(())
}

pub(super) fn apply_to_folder(folder: &Path, entry: &EntryMeta) -> io::Result<()> {
    if let Some(times) = times_of(entry) {
        fs::set_times(folder, times)?;
    }

    #[cfg(windows)]
    windows::set_folder_attributes(folder, windows::restored_attributes(entry))?;

    #[cfg(unix)]
    if let Some(permissions) = unix::permissions_of(entry) {
        fs::set_permissions(folder, permissions)?;
    }

    Ok(())
}

#[cfg(unix)]
mod unix {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use super::EntryMeta;

    const PERMISSION_BITS: u32 = 0o7777;

    pub fn permissions_of(entry: &EntryMeta) -> Option<Permissions> {
        entry.mode.map(|mode| Permissions::from_mode(mode & PERMISSION_BITS))
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::path::Path;

    use super::EntryMeta;

    const READ_ONLY: u32 = 0x1;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const ARCHIVE: u32 = 0x20;

    const WRITE_ATTRIBUTES_ACCESS: u32 = 0x100;
    /// Without this flag Windows does not open folders.
    const BACKUP_SEMANTICS_FLAG: u32 = 0x0200_0000;
    const BASIC_INFO_CLASS: i32 = 0;

    /// The `FILE_BASIC_INFO` of Windows, where a zero leaves the value as it is.
    #[repr(C)]
    struct BasicInfo {
        times: [i64; 4],
        attributes: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(file: RawHandle, class: i32, info: *const c_void, size: u32) -> i32;
    }

    pub fn restored_attributes(entry: &EntryMeta) -> u32 {
        entry.attributes.map_or(0, |attributes| attributes & (READ_ONLY | HIDDEN | SYSTEM | ARCHIVE))
    }

    pub fn set_folder_attributes(folder: &Path, attributes: u32) -> io::Result<()> {
        if attributes == 0 {
            return Ok(());
        }

        let folder =
            OpenOptions::new().access_mode(WRITE_ATTRIBUTES_ACCESS).custom_flags(BACKUP_SEMANTICS_FLAG).open(folder)?;
        let info = BasicInfo { times: [0; 4], attributes };

        // SAFETY: the handle is open, and the pointer and the size describe `info`.
        let is_set = unsafe {
            SetFileInformationByHandle(
                folder.as_raw_handle(),
                BASIC_INFO_CLASS,
                (&raw const info).cast(),
                size_of::<BasicInfo>() as u32,
            )
        };
        if is_set == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(())
    }
}
