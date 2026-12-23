//! A gzip file holds a Deflate stream. Ours consists of pieces that can be unpacked on their own,
//! and a table in the header tells where they are. Other programs skip the table.

mod container;
mod reader;
mod writer;

pub(super) use reader::Members;
pub(super) use writer::encode;
