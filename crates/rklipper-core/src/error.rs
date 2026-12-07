//! Error types shared across `rklipper-core`.

use thiserror::Error as ThisError;

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// All errors that core operations can produce.
#[derive(Debug, ThisError)]
pub enum Error {
    /// An SQLite operation failed.
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    /// A configured action rule contains an invalid regular expression.
    #[error("invalid regex in action rule '{rule}': {source}")]
    InvalidRule {
        /// The pattern that failed to compile.
        rule: String,
        /// The underlying regex error.
        source: regex::Error,
    },

    /// The configuration file could not be parsed.
    #[error("configuration error: {0}")]
    Config(String),

    /// A history entry with the given id does not exist.
    #[error("entry {0} not found")]
    NotFound(i64),
}
