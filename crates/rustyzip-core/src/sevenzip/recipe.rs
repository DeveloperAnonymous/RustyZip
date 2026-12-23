//! How the files of a folder come out of its packed data, as the header of a 7z describes it.

/// One step of unpacking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Coder {
    pub id: &'static [u8],
    pub properties: Vec<u8>,
    /// How many streams it reads. It always gives one.
    pub inputs: usize,
}

impl Coder {
    pub fn new(id: &'static [u8], properties: Vec<u8>) -> Self {
        Self { id, properties, inputs: 1 }
    }
}

/// A coder, and how much data it gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub coder: Coder,
    pub unpacked_size: u64,
}

impl Step {
    pub fn new(coder: Coder, unpacked_size: u64) -> Self {
        Self { coder, unpacked_size }
    }
}

/// A file with data. Its place in the folder follows from those before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PackedFile {
    /// Its index among all sources.
    pub source: usize,
    pub size: u64,
    pub crc: u32,
}

/// Files that are packed together, and how to unpack them.
#[derive(Debug)]
pub(crate) struct Folder {
    pub steps: Vec<Step>,
    /// Which step feeds which input: `(input, step)`, with the inputs of all steps numbered in
    /// a row.
    pub bonds: Vec<(usize, usize)>,
    /// The inputs that read packed data, in the order in which it is stored.
    pub packed_inputs: Vec<usize>,
    pub packed_sizes: Vec<u64>,
    pub files: Vec<PackedFile>,
}

impl Folder {
    /// A folder whose steps follow one another, from the packed data to the files.
    pub fn line(steps: Vec<Step>, packed_size: u64, files: Vec<PackedFile>) -> Self {
        let bonds = (1..steps.len()).map(|step| (step, step - 1)).collect();

        Self { steps, bonds, packed_inputs: vec![0], packed_sizes: vec![packed_size], files }
    }

    /// A folder of programs without the targets of their branches. Its steps unpack the jumps,
    /// the calls and the rest of the programs, and put them together. The packed data is that of
    /// the rest, the decisions as they are, the calls and the jumps.
    pub fn split(steps: [Step; 4], packed_sizes: [u64; 4], files: Vec<PackedFile>) -> Self {
        // Inputs 3 to 6 belong to the last step: the rest, the calls, the jumps, the decisions.
        Self {
            steps: steps.into(),
            bonds: vec![(5, 0), (4, 1), (3, 2)],
            packed_inputs: vec![2, 6, 1, 0],
            packed_sizes: packed_sizes.into(),
            files,
        }
    }
}
