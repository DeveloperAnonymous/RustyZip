use std::io::{Seek, SeekFrom, Write};

use crate::error::Result;

use super::headers::{Directory, Entry};

/// Writes a zip archive: the entries one after another, and then the directory that lists them.
pub(super) struct Container<W> {
    output: W,
    directory: Vec<u8>,
    entries: u64,
}

/// Where the header and the data of an entry are that is still being written.
pub(super) struct Place {
    start: u64,
    data_start: u64,
}

impl<W: Write + Seek> Container<W> {
    pub fn new(output: W) -> Self {
        Self { output, directory: Vec::new(), entries: 0 }
    }

    /// Adds an entry whose data is complete.
    pub fn add(&mut self, entry: &Entry, data: &[u8]) -> Result<()> {
        let place = self.begin(entry)?;
        self.write(data)?;
        self.list(entry, &place);

        Ok(())
    }

    /// Starts an entry with a header that is written again at the end, when all about it is known.
    pub fn begin(&mut self, entry: &Entry) -> Result<Place> {
        let start = self.output.stream_position()?;
        self.output.write_all(&entry.local_header())?;

        Ok(Place { start, data_start: self.output.stream_position()? })
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        Ok(self.output.write_all(data)?)
    }

    pub fn packed_size(&mut self, place: &Place) -> Result<u64> {
        Ok(self.output.stream_position()? - place.data_start)
    }

    pub fn end(&mut self, entry: &Entry, place: Place) -> Result<()> {
        let end = self.output.stream_position()?;
        self.output.seek(SeekFrom::Start(place.start))?;
        self.output.write_all(&entry.local_header())?;
        assert_eq!(self.output.stream_position()?, place.data_start, "the header must not reach into the data");
        self.output.seek(SeekFrom::Start(end))?;
        self.list(entry, &place);

        Ok(())
    }

    fn list(&mut self, entry: &Entry, place: &Place) {
        self.directory.extend(entry.directory_header(place.start));
        self.entries += 1;
    }

    pub fn finish(mut self) -> Result<()> {
        let start = self.output.stream_position()?;
        let directory = Directory { entries: self.entries, start, size: self.directory.len() as u64 };
        self.output.write_all(&self.directory)?;
        self.output.write_all(&directory.end())?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

    use zip::ZipArchive;

    use super::Container;
    use crate::progress::Progress;
    use crate::source::{SourceEntry, collect_sources};
    use crate::zip_format::headers::{Contents, Encoding, Entry};

    const GIB: u64 = 1 << 30;

    fn source() -> SourceEntry {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join("file");
        std::fs::write(&file, b"").unwrap();

        collect_sources(&[file], &[], &Progress::default()).unwrap().remove(0)
    }

    fn contents(size: u64) -> Contents {
        Contents { encoding: Encoding::Stored, is_encrypted: false, checksum: 0, size, packed_size: size }
    }

    /// A file that starts with a large hole.
    struct WithHole {
        hole: u64,
        rest: Cursor<Vec<u8>>,
        position: u64,
    }

    impl WithHole {
        fn new(hole: u64) -> Self {
            Self { hole, rest: Cursor::new(Vec::new()), position: hole }
        }
    }

    impl Write for WithHole {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.rest.set_position(self.position - self.hole);
            let written = self.rest.write(data)?;
            self.position += written as u64;

            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Read for WithHole {
        fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
            self.rest.set_position(self.position.saturating_sub(self.hole));
            let hole = io::repeat(0).take(self.hole.saturating_sub(self.position));
            let read = hole.chain(&mut self.rest).read(space)?;
            self.position += read as u64;

            Ok(read)
        }
    }

    impl Seek for WithHole {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.position = match position {
                SeekFrom::Start(start) => start,
                SeekFrom::Current(delta) => self.position.strict_add_signed(delta),
                SeekFrom::End(delta) => (self.hole + self.rest.get_ref().len() as u64).strict_add_signed(delta),
            };

            Ok(self.position)
        }
    }

    #[test]
    fn numbers_above_four_gigabytes_are_kept() {
        let source = source();

        for (hole, size) in [(0, 5 * GIB), (5 * GIB, 0), (5 * GIB, 6 * GIB), (4 * GIB - 1, 4 * GIB - 1)] {
            let mut output = WithHole::new(hole);
            let mut container = Container::new(&mut output);
            container.add(&Entry::file(&source, contents(size)).unwrap(), b"").unwrap();
            container.finish().unwrap();

            let archive = ZipArchive::new(output).unwrap();
            let entry = archive.by_index_data(0).unwrap();
            assert_eq!((entry.header_start(), entry.size(), entry.compressed_size()), (hole, size, size));
        }
    }

    #[test]
    fn more_entries_than_a_short_number_can_count_are_kept() {
        const ENTRIES: usize = 70_000;

        let mut source = source();
        let mut output = Cursor::new(Vec::new());
        let mut container = Container::new(&mut output);

        for number in 0..ENTRIES {
            source.archive_path = number.to_string();
            container.add(&Entry::file(&source, contents(0)).unwrap(), b"").unwrap();
        }

        container.finish().unwrap();

        assert_eq!(ZipArchive::new(output).unwrap().len(), ENTRIES);
    }

    #[test]
    fn a_header_leaves_room_for_a_file_that_grows_when_packed() {
        let source = source();
        let size = 4 * GIB - (10 << 20);
        let unfinished = Contents { packed_size: 0, ..contents(size) };
        let finished = Contents { packed_size: size + (20 << 20), ..contents(size) };
        let header_length = |contents| Entry::file(&source, contents).unwrap().local_header().len();

        assert_eq!(header_length(unfinished), header_length(finished));
    }
}
