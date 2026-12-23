//! Filters that changed data before it was packed, and have to be undone after it is unpacked.

use std::io::{self, Read};

use lzma_rust2::filter::bcj::BcjReader;
use lzma_rust2::filter::delta::DeltaReader;

const START_OF_PROGRAM: usize = 0;

/// The filters for programs are named after the processors that these are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    X86,
    Arm,
    ArmThumb,
    Arm64,
    Ia64,
    PowerPc,
    RiscV,
    Sparc,
    Delta { distance: usize },
}

/// Data as it was before a filter changed it.
pub(crate) enum Restored<R> {
    Unfiltered(R),
    Branches(BcjReader<R>),
    Delta(DeltaReader<R>),
}

impl<R: Read> Restored<R> {
    pub fn new(data: R, filter: Option<Filter>) -> Self {
        let Some(filter) = filter else {
            return Restored::Unfiltered(data);
        };

        let restore_branches = match filter {
            Filter::X86 => BcjReader::new_x86,
            Filter::Arm => BcjReader::new_arm,
            Filter::ArmThumb => BcjReader::new_arm_thumb,
            Filter::Arm64 => BcjReader::new_arm64,
            Filter::Ia64 => BcjReader::new_ia64,
            Filter::PowerPc => BcjReader::new_ppc,
            Filter::RiscV => BcjReader::new_riscv,
            Filter::Sparc => BcjReader::new_sparc,
            Filter::Delta { distance } => return Restored::Delta(DeltaReader::new(data, distance)),
        };

        Restored::Branches(restore_branches(data, START_OF_PROGRAM))
    }

    /// The data that still has the filter on it.
    pub fn filtered(&mut self) -> &mut R {
        match self {
            Restored::Unfiltered(data) => data,
            Restored::Branches(reader) => reader.inner_mut(),
            Restored::Delta(reader) => reader.inner_mut(),
        }
    }
}

impl<R: Read> Read for Restored<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        match self {
            Restored::Unfiltered(data) => data.read(space),
            Restored::Branches(reader) => reader.read(space),
            Restored::Delta(reader) => reader.read(space),
        }
    }
}
