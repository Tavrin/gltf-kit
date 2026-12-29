//! The error type shared by every operation.

use std::fmt;

/// Why an operation failed. A failed operation never leaves a half-loaded asset.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file system refused a read or write; the string names the path.
    Io(String, std::io::Error),
    /// The JSON is not valid glTF JSON.
    Json(serde_json::Error),
    /// The GLB container is malformed.
    Glb(&'static str),
    /// A URI could not be read: missing, not a relative path, or outside the
    /// directory the resolver may read.
    Uri(String, String),
    /// A reference points at an object that does not exist.
    Missing(String),
    /// The file contradicts itself, for example an accessor larger than its buffer view.
    Invalid(String),
    /// A resource limit was reached. See [`crate::Limits`].
    Limit(String),
    /// The operation does not support this content.
    Unsupported(String),
    /// The operation renumbers objects, and these extensions are unknown to
    /// this crate and contain integers that could be object indices.
    /// Renumbering would silently corrupt them, so nothing was changed.
    UnknownExtensions(Vec<String>),
}

/// Shorthand for results of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(path, error) => write!(f, "{path}: {error}"),
            Self::Json(error) => write!(f, "invalid glTF JSON: {error}"),
            Self::Glb(message) => write!(f, "invalid GLB: {message}"),
            Self::Uri(uri, reason) => write!(f, "cannot read '{uri}': {reason}"),
            Self::Missing(what) => write!(f, "{what} does not exist"),
            Self::Invalid(message) | Self::Limit(message) | Self::Unsupported(message) => {
                f.write_str(message)
            }
            Self::UnknownExtensions(names) => write!(
                f,
                "cannot renumber objects: {} may hold object indices this crate does not know",
                names.join(", ")
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(_, error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
