//! Creates 7z archives.

use std::io::{Seek, Write};

use super::archive::Archive;
use super::job::Job;
use super::plan::plan;
use super::store::store;
use super::{lzma2, parallel};
use crate::error::Result;
use crate::format::Method;
use crate::options::CompressOptions;
use crate::progress::Progress;
use crate::source::SourceEntry;
use crate::thread_pool::build_pool;

pub(crate) fn compress<W: Write + Seek>(
    sources: &[SourceEntry],
    output: W,
    options: &CompressOptions,
    progress: &Progress,
) -> Result<()> {
    let pool = build_pool(options.threads)?;
    let mut archive = Archive::new(output, (options, progress))?;
    let mut without_data: Vec<usize> = (0..sources.len()).filter(|number| sources[*number].is_dir).collect();
    let groups = plan(sources, options, &pool);
    progress.expect_first_try(groups.iter().map(|group| group.text_size(sources)).sum());

    for group in &groups {
        let empty_files = pack(&mut archive, Job { sources, group, options, pool: &pool, progress })?;
        without_data.extend(empty_files);
    }

    archive.finish(sources, &without_data)
}

/// Gives the files that turned out to have no data.
fn pack<W: Write + Seek>(archive: &mut Archive<W>, job: Job) -> Result<Vec<usize>> {
    match job.options.codec() {
        None => store(archive, job),
        Some(Method::Lzma2) => lzma2::pack(archive, job),
        Some(method) => parallel::pack(archive, method, job),
    }
}
