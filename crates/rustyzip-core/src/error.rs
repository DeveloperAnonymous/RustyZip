use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use zip::result::ZipError;

use crate::naming::readable;
use crate::progress::Progress;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{}: {source}", readable(.path))]
    File { path: PathBuf, source: io::Error },
    #[error("the archive is damaged, or a kind of 7z that is not supported")]
    SevenZip(#[from] sevenz_rust2::Error),
    #[error("cancelled")]
    Cancelled,
    #[error("wrong password, or the archive is damaged")]
    WrongPassword,
    #[error("a password is required")]
    PasswordRequired,
    #[error("unsafe path in archive: {0}")]
    UnsafePath(String),
    #[error("the archive is complete, but its name {} could not be changed to {}: {source}", readable(.draft), readable(.output))]
    Unpublished { draft: PathBuf, output: PathBuf, source: io::Error },
    #[error("file already exists: {}", readable(.0))]
    AlreadyExists(PathBuf),
    #[error("{0} of the files could not be unpacked")]
    Incomplete(usize),
    #[error("cannot tell the archive format of {}", readable(.0))]
    UnknownFormat(PathBuf),
    #[error("{0}")]
    InvalidOption(String),
    #[error("bad pattern: {0}")]
    Pattern(#[from] globset::Error),
}

impl Error {
    /// Turns an I/O error into one that says which file it is about.
    pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> Error {
        let path = path.to_path_buf();

        move |source| Error::File { path, source }
    }
}

impl Error {
    /// Whether the entries after a failed one are bound to fail too, or must not be unpacked.
    pub(crate) fn ends_the_job(&self) -> bool {
        let is_disk_full = |error: &io::Error| error.kind() == io::ErrorKind::StorageFull;

        match self {
            Error::Cancelled | Error::WrongPassword | Error::PasswordRequired | Error::AlreadyExists(_) => true,
            Error::Io(error) | Error::File { source: error, .. } => is_disk_full(error),
            _ => false,
        }
    }
}

/// Notes a failed entry and goes on, so that it does not cost the user all the others.
pub(crate) fn keep_going(result: Result<()>, path: &str, progress: &Progress) -> Result<()> {
    let Err(error) = result else {
        return Ok(());
    };

    if progress.is_cancelled() || error.ends_the_job() {
        return Err(error);
    }

    progress.fail(path, &error);

    Ok(())
}

/// The error for data that does not unpack to what went into the archive.
pub(crate) fn damaged() -> Error {
    Error::Io(io::Error::new(ErrorKind::InvalidData, "its data in the archive is damaged"))
}

/// Unless the computer is to blame, or the data is of a kind that nobody here can unpack, what was
/// read from the archive makes no sense.
pub(crate) fn io_or_damage(error: io::Error) -> Error {
    let is_other_reason = matches!(error.kind(), ErrorKind::OutOfMemory | ErrorKind::Unsupported);
    if error.raw_os_error().is_some() || is_other_reason {
        return Error::Io(error);
    }

    damaged()
}

/// The words of the library are not for users.
impl From<ZipError> for Error {
    fn from(error: ZipError) -> Self {
        match error {
            ZipError::InvalidPassword => Error::WrongPassword,
            ZipError::Io(error) => io_or_damage(error),
            _ => damaged(),
        }
    }
}

impl From<ppmd_rust::Error> for Error {
    fn from(error: ppmd_rust::Error) -> Self {
        match error {
            ppmd_rust::Error::IoError(error) => io_or_damage(error),
            ppmd_rust::Error::MemoryAllocation => Error::Io(ErrorKind::OutOfMemory.into()),
            ppmd_rust::Error::RangeDecoderInitialization | ppmd_rust::Error::InvalidParameter => damaged(),
        }
    }
}

impl From<rustyzip_lzma::Cancelled> for Error {
    fn from(_: rustyzip_lzma::Cancelled) -> Self {
        Error::Cancelled
    }
}

/// Not `ErrorKind::Interrupted`: the standard library retries that one forever.
pub(crate) fn cancelled_io_error() -> io::Error {
    io::Error::other(Error::Cancelled)
}
