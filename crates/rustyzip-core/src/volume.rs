use std::path::{Path, PathBuf};

const VOLUME_DIGITS: usize = 3;
pub(crate) const FIRST_VOLUME: usize = 1;

/// `"name.7z.001"` gives `Some("name.7z")`.
pub fn strip_volume_suffix(name: &str) -> Option<&str> {
    let (base, suffix) = name.rsplit_once('.')?;
    let is_volume = suffix.len() == VOLUME_DIGITS && suffix.bytes().all(|byte| byte.is_ascii_digit());

    is_volume.then_some(base)
}

pub(crate) fn volume_path(base: &Path, number: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{number:0VOLUME_DIGITS$}"));

    PathBuf::from(name)
}

/// The file an archive is written to first: `output` itself, or its `.001` volume when split.
pub fn first_output_path(output: &Path, volume_size: Option<u64>) -> PathBuf {
    match volume_size {
        Some(_) => volume_path(output, FIRST_VOLUME),
        None => output.to_path_buf(),
    }
}

/// The files that make up the archive at `path`: one, or every volume of a split set when
/// `path` is any of its volumes.
pub fn volume_paths(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().map(|name| name.to_string_lossy().to_string());
    let Some(base_name) = name.as_deref().and_then(strip_volume_suffix) else {
        return vec![path.to_path_buf()];
    };

    let base = path.with_file_name(base_name);

    (FIRST_VOLUME..).map(|number| volume_path(&base, number)).take_while(|volume| volume.exists()).collect()
}
