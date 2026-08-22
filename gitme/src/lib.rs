//! gitme: a decentralized, content-addressable version control system.
//!
//! This crate is split into a library (`lib.rs`, everything below) and a
//! thin binary entry point (`main.rs`). Exposing the engine as a library
//! — rather than folding everything into `main.rs` — is what allows
//! `tests/` integration tests to exercise the full command layer through
//! real function calls instead of shelling out to a built binary, and
//! keeps `main.rs` limited to argument parsing and error-to-exit-code
//! translation.

pub mod cli;
pub mod commands;
pub mod error;
pub mod index;
pub mod object;
pub mod remote;
pub mod repo;
pub mod script;
pub mod store;
pub mod workdir;
