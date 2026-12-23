use std::path::{Path, PathBuf};

use crate::format::ArchiveFormat;
use crate::volume::strip_volume_suffix;

const FIRST_VOLUME_SUFFIX: &str = ".001";
const LONG_FORM: &str = r"\\?\";
const LONG_FORM_OF_SHARE: &str = r"\\?\UNC\";

/// Where an archive of `inputs` goes by default: next to them, named after the only item or
/// after the folder that holds them all. `None` when there is nothing to name it after.
pub fn suggest_archive_path(inputs: &[PathBuf], format: ArchiveFormat) -> Option<PathBuf> {
    let first = inputs.first()?;
    let folder = first.parent()?;
    let named_after = match inputs {
        [single] => single.file_name(),
        _ => folder.file_name().or(first.file_name()),
    };
    let mut archive_name = named_after?.to_os_string();
    archive_name.push(format!(".{}", format.extension()));

    Some(folder.join(archive_name))
}

/// The folder "extract to its own folder" uses: `dir/data.tar.gz.001` gives `dir/data`.
/// `None` when the archive has no extension, since the folder would take the archive's own name.
pub fn folder_named_after(archive: &Path) -> Option<PathBuf> {
    let name = archive.file_name()?.to_string_lossy();
    let whole_name = strip_volume_suffix(&name).unwrap_or(&name);

    let folder_name = match ArchiveFormat::suffix_len(whole_name) {
        Some(suffix_len) => &whole_name[..whole_name.len() - suffix_len],
        None => whole_name.rsplit_once('.')?.0,
    };
    if folder_name.is_empty() {
        return None;
    }

    Some(archive.with_file_name(folder_name))
}

/// Whether the name alone says this is an archive, or the first volume of one.
pub fn is_archive_name(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };

    let name = name.to_string_lossy();
    match strip_volume_suffix(&name) {
        Some(whole_name) => name.ends_with(FIRST_VOLUME_SUFFIX) && ArchiveFormat::from_name(whole_name).is_some(),
        None => ArchiveFormat::from_name(&name).is_some(),
    }
}

/// A path for people to read. Windows starts the long form of a path with `\\?\`.
pub(crate) fn readable(path: &Path) -> String {
    let path = path.display().to_string();

    match path.strip_prefix(LONG_FORM_OF_SHARE) {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(LONG_FORM).unwrap_or(&path).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_is_named_after_its_only_item() {
        let inputs = [PathBuf::from("work/report.pdf")];
        assert_eq!(suggest_archive_path(&inputs, ArchiveFormat::SevenZip), Some(PathBuf::from("work/report.pdf.7z")));
    }

    #[test]
    fn archive_of_many_items_is_named_after_their_folder() {
        let inputs = [PathBuf::from("work/a.txt"), PathBuf::from("work/b.txt")];
        assert_eq!(suggest_archive_path(&inputs, ArchiveFormat::Zip), Some(PathBuf::from("work/work.zip")));
    }

    #[test]
    fn extraction_folder_drops_every_archive_suffix() {
        assert_eq!(folder_named_after(Path::new("d/data.tar.gz")), Some(PathBuf::from("d/data")));
        assert_eq!(folder_named_after(Path::new("d/data.7z.001")), Some(PathBuf::from("d/data")));
        assert_eq!(folder_named_after(Path::new("d/data.tgz")), Some(PathBuf::from("d/data")));
    }

    #[test]
    fn folder_never_takes_the_name_of_its_archive() {
        assert_eq!(folder_named_after(Path::new("d/data")), None);
        assert_eq!(folder_named_after(Path::new("d/Report.ZIP")), Some(PathBuf::from("d/Report")));
    }

    #[test]
    fn people_read_the_usual_form_of_a_path() {
        for (path, shown) in [
            (r"\\?\F:\notes\a.txt", r"F:\notes\a.txt"),
            (r"\\?\UNC\server\share\a.txt", r"\\server\share\a.txt"),
            (r"\\server\share\a.txt", r"\\server\share\a.txt"),
            ("notes/a.txt", "notes/a.txt"),
        ] {
            assert_eq!(readable(Path::new(path)), shown);
        }
    }

    #[test]
    fn archives_are_known_by_name() {
        assert!(is_archive_name(Path::new("a.TAR.GZ")));
        assert!(is_archive_name(Path::new("a.7z.001")));
        assert!(!is_archive_name(Path::new("a.7z.002")));
        assert!(!is_archive_name(Path::new("a.txt")));
    }
}
