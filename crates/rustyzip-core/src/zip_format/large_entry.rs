//! Files that are too large to be packed as a whole. Their entries are written bit by bit.

use std::io::{Seek, Write};
use std::ops::Range;
use std::sync::Arc;

use crc32fast::Hasher;

use crate::error::Result;
use crate::source::{OpenSource, SourceEntry};

use super::container::{Container, Place};
use super::encryption::Encryption;
use super::headers::{Contents, Entry};
use super::packer::Settings;

pub(super) struct LargeFile<'j> {
    pub source: &'j SourceEntry,
    pub open: OpenSource,
}

pub(super) struct Piece<'j> {
    pub file: Arc<LargeFile<'j>>,
    pub range: Range<u64>,
}

impl Piece<'_> {
    pub fn is_last(&self) -> bool {
        self.range.end == self.file.open.size
    }
}

/// The entry of a large file, as far as it is written.
pub(super) struct LargeEntry<'j> {
    source: &'j SourceEntry,
    contents: Contents,
    /// Of the data so far.
    pub checksum: Hasher,
    encryption: Option<Encryption>,
    place: Place,
}

impl<'j> LargeEntry<'j> {
    pub fn start<W: Write + Seek>(
        container: &mut Container<W>,
        file: &LargeFile<'j>,
        settings: Settings,
    ) -> Result<Self> {
        let encryption = settings.password.map(Encryption::new).transpose()?;
        let contents = Contents {
            encoding: settings.encoding,
            is_encrypted: encryption.is_some(),
            checksum: 0,
            size: file.open.size,
            packed_size: 0,
        };
        let place = container.begin(&Entry::file(file.source, contents)?)?;

        if let Some(encryption) = &encryption {
            container.write(&encryption.start())?;
        }

        Ok(Self { source: file.source, contents, checksum: Hasher::new(), encryption, place })
    }

    pub fn write<W: Write + Seek>(&mut self, container: &mut Container<W>, packed: Vec<u8>) -> Result<()> {
        let mut packed = packed;

        if let Some(encryption) = &mut self.encryption {
            encryption.encrypt(&mut packed);
        }

        container.write(&packed)
    }

    pub fn end<W: Write + Seek>(self, container: &mut Container<W>) -> Result<()> {
        if let Some(encryption) = self.encryption {
            container.write(&encryption.end())?;
        }

        let packed_size = container.packed_size(&self.place)?;
        let contents = Contents { checksum: self.checksum.finalize(), packed_size, ..self.contents };

        container.end(&Entry::file(self.source, contents)?, self.place)
    }
}
