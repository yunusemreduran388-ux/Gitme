//! Remote synchronization interface.
//!
//! `RemoteTransport` is the trait boundary between gitme's storage engine
//! and however objects actually get moved to/from a peer. Defining it as a
//! trait — rather than baking SSH calls directly into `store.rs` — means
//! the object model and the transport are fully decoupled: a future local
//! filesystem transport, an HTTP transport, or a test-only in-memory
//! transport can all implement this same trait without touching
//! `ObjectStore`, `Repository`, or any CLI command handler.

pub mod ssh_stub;

pub use ssh_stub::SshTransport;

use crate::error::GitmeResult;
use crate::object::{GitmeObject, ObjectHash};

/// Abstracts "move objects to/from a remote peer" independent of the
/// underlying wire protocol.
///
/// Design notes:
/// - `push_objects`/`pull_objects` operate on explicit hash lists rather
///   than "sync everything," because the caller (a future `push`/`pull`
///   command) is expected to first compute a delta — the set of hashes the
///   remote is missing — via `list_remote_hashes`, and only transfer that
///   delta. This keeps the trait agnostic about *how* deltas are computed
///   (naive full-walk vs. a future pack/negotiation protocol) while still
///   giving implementations exactly what they need to do the transfer.
/// - Every method returns `GitmeResult`, so a transport failure (dropped
///   connection, auth failure, remote disk full) surfaces through the same
///   error type as every other fallible operation in the crate, rather than
///   requiring callers to handle a second error type at the boundary.
pub trait RemoteTransport {
    /// Establishes whatever connection/session state the transport needs
    /// (e.g. the SSH handshake and authentication) before any transfer
    /// method is called.
    fn connect(&mut self) -> GitmeResult<()>;

    /// Uploads the given objects to the remote's object store. Implementers
    /// should treat this as idempotent — pushing an object the remote
    /// already has (by hash) should be a cheap no-op, matching the
    /// content-addressable idempotency `ObjectStore::write_object` already
    /// provides locally.
    fn push_objects(&mut self, objects: &[(ObjectHash, GitmeObject)]) -> GitmeResult<()>;

    /// Downloads the requested objects from the remote by hash. Returns
    /// them alongside their hash so the caller can write them into the
    /// local `ObjectStore` without re-deriving the hash from content
    /// (though a correct implementation should still match).
    fn pull_objects(&mut self, hashes: &[ObjectHash]) -> GitmeResult<Vec<(ObjectHash, GitmeObject)>>;

    /// Lists every object hash currently present on the remote — the input
    /// a caller diffs against its own local hash set to compute what needs
    /// pushing or pulling.
    fn list_remote_hashes(&mut self) -> GitmeResult<Vec<ObjectHash>>;

    /// Tears down the connection. Implementations that don't hold a
    /// persistent connection (e.g. one-shot CLI invocations) may treat this
    /// as a no-op.
    fn disconnect(&mut self) -> GitmeResult<()>;
}
