//! Zip archives. Every entry is packed on its own, so all threads can work on different ones.

mod container;
mod encryption;
mod entry_data;
mod headers;
mod key_derivation;
mod large_entry;
mod packer;
mod queue;
mod reader;
mod stream_codec;
mod times;
mod workers;
mod writer;

pub(crate) use reader::{extract, list};
pub(crate) use writer::compress;
