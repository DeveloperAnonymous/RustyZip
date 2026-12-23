use std::collections::HashSet;
use std::io::{Seek, Write};
use std::sync::Mutex;

use crate::error::{Error, Result};
use crate::options::CompressOptions;
use crate::progress::Progress;
use crate::source::SourceEntry;
use crate::thread_pool::build_pool;

use super::container::Container;
use super::headers::Entry;
use super::packer::{Packer, Settings};
use super::queue::Queue;
use super::workers::Workers;

pub(crate) fn compress<W: Write + Seek>(
    sources: &[SourceEntry],
    output: W,
    options: &CompressOptions,
    progress: &Progress,
) -> Result<()> {
    refuse_equal_names(sources)?;
    let settings = Settings::new(options, progress);
    let (folders, files): (Vec<&SourceEntry>, Vec<&SourceEntry>) = sources.iter().partition(|source| source.is_dir);

    let mut container = Container::new(output);

    for folder in folders {
        container.add(&Entry::folder(folder)?, &[])?;
    }

    let packers = (0..settings.threads).map(|_| Packer::new(settings).map(Mutex::new)).collect::<Result<Vec<_>>>()?;
    build_pool(settings.threads)?.in_place_scope(|scope| {
        let mut queue = Queue::new(Workers { scope, packers: &packers }, settings, &mut container);
        files.into_iter().try_for_each(|file| queue.add(file))?;

        queue.write_all()
    })?;

    container.finish()
}

fn refuse_equal_names(sources: &[SourceEntry]) -> Result<()> {
    let mut names = HashSet::with_capacity(sources.len());
    match sources.iter().find(|source| !names.insert(&source.archive_path)) {
        Some(source) => Err(Error::InvalidOption(format!(
            "two of the files would have the same name in the archive: {}",
            source.archive_path
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Cursor, Read};

    use tempfile::TempDir;
    use zip::ZipArchive;

    use super::compress;
    use crate::format::{ArchiveFormat, Method};
    use crate::options::CompressOptions;
    use crate::progress::Progress;
    use crate::source::collect_sources;

    /// The size found by the walk decides how a file is packed, the size of the open file how
    /// much of it.
    #[test]
    fn files_that_changed_since_the_walk_are_packed_as_they_are() {
        let sizes_by_the_walk = [("grown", 10), ("shorter", 100 << 20), ("emptied", 100 << 20)];
        let text = "a line of text that repeats\n".repeat(200_000).into_bytes();
        let folder = TempDir::new().unwrap();

        for (name, data) in [("grown", &text[..]), ("shorter", &text[..1000]), ("emptied", &[])] {
            fs::write(folder.path().join(name), data).unwrap();
        }

        let inputs: Vec<_> = sizes_by_the_walk.iter().map(|(name, _)| folder.path().join(name)).collect();

        let mut sources = collect_sources(&inputs, &[], &Progress::default()).unwrap();
        for (source, (_, size)) in sources.iter_mut().zip(sizes_by_the_walk) {
            source.size = size;
        }

        for method in [Method::Copy, Method::Deflate, Method::Zstd, Method::Bzip2, Method::Xz] {
            let options = CompressOptions { method: Some(method), ..CompressOptions::new(ArchiveFormat::Zip) };
            let mut output = Cursor::new(Vec::new());
            compress(&sources, &mut output, &options, &Progress::default()).unwrap();

            let mut archive = ZipArchive::new(output).unwrap();

            for source in &sources {
                let mut unpacked = Vec::new();
                archive.by_name(&source.archive_path).unwrap().read_to_end(&mut unpacked).unwrap();
                assert!(unpacked == fs::read(&source.disk_path).unwrap(), "{method}: {}", source.archive_path);
            }
        }
    }
}
