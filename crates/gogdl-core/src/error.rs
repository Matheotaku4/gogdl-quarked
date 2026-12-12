//! Errors returned by gogdl-core.

use std::path::PathBuf;

/// Result alias used by every public operation.
pub type Result<T> = std::result::Result<T, Error>;

/// A failure with enough context for a launcher to show a useful message.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No usable session, or GOG refused the stored session.
    #[error("GOG authentication required: {0}")]
    Auth(String),

    /// The account does not own the requested product.
    #[error("GOG account does not own product {0}")]
    NotOwned(String),

    /// The product or a required object does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// GOG returned data that cannot be used.
    #[error("invalid GOG response: {0}")]
    Invalid(String),

    /// GOG refused an operation for a reason that is not an expired session.
    #[error("{0}")]
    Refused(String),

    /// The requested platform, build or feature is not supported.
    #[error("unsupported: {0}")]
    Unsupported(String),

    /// A path in a depot or a save could escape its root.
    #[error("unsafe path: {0}")]
    UnsafePath(String),

    /// Not enough free space for the install.
    #[error("not enough disk space: {needed} bytes needed, {available} bytes available at {path}")]
    DiskSpace {
        needed: u64,
        available: u64,
        path: PathBuf,
    },

    /// The caller asked to stop.
    #[error("operation cancelled")]
    Cancelled,

    /// Transport failure after the configured retries.
    #[error("network error: {0}")]
    Network(String),

    /// Filesystem failure.
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON failure on data that was expected to be valid.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// HTTP client failure.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
}

impl Error {
    /// True when a caller can fix the problem by signing in again.
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::Auth(_))
    }

    /// True when the caller cancelled the operation.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}
