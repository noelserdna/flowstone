use std::path::{Path, PathBuf};

/// Why a store could not be opened.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The operating system refused something.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Another process, or another `Store` in this one, has this directory open.
    Locked { path: PathBuf },
    /// A file is damaged or missing. Nothing has been modified.
    Corrupt { path: PathBuf, detail: String },
    /// The store was written in a version of the format that this crate does not know.
    UnsupportedVersion { path: PathBuf, version: u8 },
    /// An option has a value that cannot work.
    InvalidOptions(&'static str),
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn corrupt(path: &Path, detail: impl Into<String>) -> Self {
        Error::Corrupt {
            path: path.into(),
            detail: detail.into(),
        }
    }
}

/// Adds to an I/O error the file it happened on.
pub(crate) fn on(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.into(),
        source,
    }
}

/// For what happens once the store is open. See "Damage and disk failures" in the crate documentation.
pub(crate) fn or_panic<T>(r: Result<T>) -> T {
    r.unwrap_or_else(|e| panic!("flowstone: {e}"))
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Locked { path } => write!(f, "{}: already open", path.display()),
            Error::Corrupt { path, detail } => write!(f, "{}: {detail}", path.display()),
            Error::UnsupportedVersion { path, version } => {
                write!(
                    f,
                    "{}: format version {version} is not supported, only version {}",
                    path.display(),
                    crate::index::VERSION
                )
            }
            Error::InvalidOptions(what) => write!(f, "invalid options: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
