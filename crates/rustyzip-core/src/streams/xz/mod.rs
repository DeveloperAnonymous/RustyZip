//! Files in the .xz format. Their blocks can be unpacked side by side.

mod block;
mod block_header;
mod blocks;
mod checksum;
mod container;
mod reader;
mod source;
mod writer;

use std::io;

pub(super) use reader::XzFile;
pub(super) use writer::encode;

use super::damaged;

fn not_supported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "the way it is packed is not supported")
}
