use std::ops::Range;

use crate::Properties;

const LARGEST_RAW_CHUNK: usize = 1 << 16;
pub(crate) const RAW_WITH_NEW_DICTIONARY: u8 = 1;
pub(crate) const RAW: u8 = 2;
/// The bits below this one hold a reset and the highest bits of the unpacked size.
pub(crate) const PACKED: u8 = 0x80;
pub(crate) const RESET_BITS: u8 = 3 << 5;
pub(crate) const NEW_STATE_AND_PROPERTIES: u8 = 2 << 5;
pub(crate) const NEW_DICTIONARY_TOO: u8 = 3 << 5;

pub(crate) const PACKED_CHUNK_HEADER: usize = 6;

/// Writes LZMA2 chunks: a control byte, the sizes, and either packed or plain data.
pub(crate) struct Chunks<'a> {
    window: &'a [u8],
    output: Vec<u8>,
    needs_new_dictionary: bool,
    needs_properties: bool,
}

impl<'a> Chunks<'a> {
    /// For a section that starts at `start` in its window.
    pub fn new(window: &'a [u8], start: usize) -> Self {
        Self { window, output: Vec::new(), needs_new_dictionary: start == 0, needs_properties: true }
    }

    pub fn window(&self) -> &'a [u8] {
        self.window
    }

    pub fn finish(self) -> Vec<u8> {
        self.output
    }

    pub fn write_raw(&mut self, range: Range<usize>) {
        for piece in self.window[range].chunks(LARGEST_RAW_CHUNK) {
            let control = if self.needs_new_dictionary { RAW_WITH_NEW_DICTIONARY } else { RAW };
            self.output.push(control);
            self.output.extend(((piece.len() - 1) as u16).to_be_bytes());
            self.output.extend_from_slice(piece);
            self.needs_new_dictionary = false;
        }
    }

    pub fn write_packed(&mut self, unpacked_len: usize, packed: &[u8], properties: Properties) {
        let reset = match (self.needs_new_dictionary, self.needs_properties) {
            (true, _) => NEW_DICTIONARY_TOO,
            (false, true) => NEW_STATE_AND_PROPERTIES,
            (false, false) => 0,
        };
        let unpacked = (unpacked_len - 1) as u32;
        self.output.push(PACKED | reset | (unpacked >> u16::BITS) as u8);
        self.output.extend((unpacked as u16).to_be_bytes());
        self.output.extend(((packed.len() - 1) as u16).to_be_bytes());

        if reset != 0 {
            self.output.push(properties.to_byte());
        }

        self.output.extend_from_slice(packed);
        self.needs_new_dictionary = false;
        self.needs_properties = false;
    }
}
