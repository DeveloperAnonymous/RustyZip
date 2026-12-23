//! Counts how much of a packed file was read.

use std::cell::Cell;
use std::io::{self, BufRead, Read};
use std::rc::Rc;

/// How much of a packed file was read since someone last took the count.
#[derive(Debug, Clone, Default)]
pub(super) struct Loaded(Rc<Cell<u64>>);

impl Loaded {
    fn add(&self, bytes: usize) {
        self.0.set(self.0.get() + bytes as u64);
    }

    pub fn take(&self) -> u64 {
        self.0.take()
    }
}

/// A packed file that counts what is read of it.
pub(super) struct CountedFile<R> {
    file: R,
    loaded: Loaded,
}

impl<R> CountedFile<R> {
    pub fn new(file: R, loaded: Loaded) -> Self {
        Self { file, loaded }
    }
}

impl<R: Read> Read for CountedFile<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let size = self.file.read(space)?;
        self.loaded.add(size);

        Ok(size)
    }
}

impl<R: BufRead> BufRead for CountedFile<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.file.fill_buf()
    }

    fn consume(&mut self, size: usize) {
        self.file.consume(size);
        self.loaded.add(size);
    }
}
