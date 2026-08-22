//! Centralized error handling for gitme.
//!
//! Every fallible operation in this crate returns `GitmeResult<T>`. Using a
//! single closed `enum` (rather than `Box<dyn Error>` everywhere) keeps
//! matching exhaustive at call sites that care about the failure kind (the
//! CLI layer, for instance, maps specific variants to specific exit codes)
//! while `thiserror` derives `Display`/`Error` and preserves `#[source]`
//! chains at zero runtime cost over a hand-written impl.

use std::path::PathBuf;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum GitmeError {
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Not a gitme repository (or any parent directory): {0}")]
    RepositoryNotFound(PathBuf),

    #[error("Repository already initialized at '{0}'")]
    AlreadyInitialized(PathBuf),

    #[error("Object not found for hash: {0}")]
    ObjectNotFound(String),

    #[error("Malformed object: {0}")]
    MalformedObject(String),

    #[error("Invalid SHA-1 hash: expected 40 hex characters, got '{0}'")]
    InvalidHash(String),

    #[error("Index corruption at line {line}: {reason}")]
    IndexCorruption { line: usize, reason: String },

    #[error("gitmescript parse error at line {line}: {reason}")]
    ScriptParseError { line: usize, reason: String },

    #[error("gitmescript execution error: {0}")]
    ScriptExecutionError(String),

    #[error("Nothing staged for commit")]
    EmptyCommit,

    #[error("No commits yet on this branch")]
    NoCommitsYet,

    #[error("Path does not exist: '{0}'")]
    PathNotFound(PathBuf),

    #[error("Refusing to add directory directly, and no files found under '{0}'")]
    EmptyAddTarget(PathBuf),

    #[error("Cannot add '{0}': it is inside gitme's own control directory ('.gitme'), which is never tracked as content")]
    CannotTrackControlDirectory(PathBuf),

    #[error("Remote operation failed: {0}")]
    RemoteError(String),

    #[error("Compression error: {0}")]
    Compression(String),

    #[error("Path '{0}' is not valid UTF-8, which gitme requires for portability")]
    NonUtf8Path(PathBuf),
}

/// Convenience alias used throughout the codebase.
pub type GitmeResult<T> = Result<T, GitmeError>;

/// Curries a `path` into an `io::Error -> GitmeError` mapper so call sites
/// can write `std::fs::read(&p).map_err(io_err(&p))?` instead of a full
/// closure every time. `io::Error` alone discards *which* file failed,
/// which is exactly the information an operator needs to debug a
/// permissions or missing-parent-directory problem.
pub fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> GitmeError {
    let path = path.into();
    move |source| GitmeError::Io { path, source }
}
