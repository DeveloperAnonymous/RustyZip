use std::cell::RefCell;
use std::io::{self, BufRead, Read};
use std::rc::Rc;

use super::container::ALIGNMENT;
use super::damaged;

/// A packed file. The decoder of a block reads from it, and then others read on where that ended.
pub(super) struct Source<R>(Rc<RefCell<Counted<R>>>);

struct Counted<R> {
    file: R,
    position: u64,
}

impl<R> Source<R> {
    pub fn new(file: R) -> Self {
        Self(Rc::new(RefCell::new(Counted { file, position: 0 })))
    }

    /// How much was read so far. Padding does not count.
    pub fn position(&self) -> u64 {
        self.0.borrow().position
    }
}

impl<R> Clone for Source<R> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let mut source = self.0.borrow_mut();
        let size = source.file.read(space)?;
        source.position += size as u64;

        Ok(size)
    }
}

impl<R: Read> Source<R> {
    pub fn read_bytes(&mut self, size: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; size];
        self.read_exact(&mut bytes)?;

        Ok(bytes)
    }

    /// Fails unless the file goes on with `bytes`.
    pub fn expect(&mut self, bytes: &[u8]) -> io::Result<()> {
        let is_as_expected = self.read_bytes(bytes.len())? == bytes;

        if is_as_expected { Ok(()) } else { Err(damaged()) }
    }
}

impl<R: BufRead> Source<R> {
    /// The next byte, which is left in the file.
    pub fn peek(&mut self) -> io::Result<u8> {
        let mut source = self.0.borrow_mut();
        let next = source.file.fill_buf()?.first().copied();

        next.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    /// Passes over zeros up to something else or the end of the file, and tells which it is.
    pub fn skip_padding(&mut self) -> io::Result<AfterPadding> {
        let mut source = self.0.borrow_mut();
        let mut size = 0;

        loop {
            let bytes = source.file.fill_buf()?;
            let zeros = bytes.iter().take_while(|&&byte| byte == 0).count();
            let is_over = zeros == 0 || zeros < bytes.len();
            let after = if bytes.is_empty() { AfterPadding::End } else { AfterPadding::MoreData };
            source.file.consume(zeros);
            size += zeros;

            if is_over {
                return if size.is_multiple_of(ALIGNMENT) { Ok(after) } else { Err(damaged()) };
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AfterPadding {
    MoreData,
    End,
}
