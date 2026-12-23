use std::ops::Deref;
use std::sync::mpsc::{Receiver, Sender, channel};

/// A large buffer holding a run of the stream. It goes back to its pool once nobody uses it.
pub(crate) struct Arena {
    bytes: Vec<u8>,
    home: Sender<Vec<u8>>,
}

impl Deref for Arena {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        let _ = self.home.send(std::mem::take(&mut self.bytes));
    }
}

/// Hands out a fixed number of equally large buffers, over and over.
pub(crate) struct ArenaPool {
    free: Receiver<Vec<u8>>,
    home: Sender<Vec<u8>>,
}

impl ArenaPool {
    pub fn new(count: usize, size: usize) -> Self {
        let (home, free) = channel();

        for _ in 0..count {
            home.send(vec![0; size]).expect("the receiver is right here");
        }

        Self { free, home }
    }

    /// Waits until a buffer is free. It still holds whatever it was last used for.
    pub fn take(&self) -> Vec<u8> {
        self.free.recv().expect("the pool holds a sender itself")
    }

    pub fn seal(&self, bytes: Vec<u8>) -> Arena {
        Arena { bytes, home: self.home.clone() }
    }
}
