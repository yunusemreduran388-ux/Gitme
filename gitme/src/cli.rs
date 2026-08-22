//! Command-line interface surface, defined with `clap`'s derive API.
//!
//! Keeping this in its own module (versus inline in `main.rs`) separates
//! "what the CLI grammar looks like" from "what each command does," so the
//! argument shapes can be read and reasoned about — or extended with a new
//! subcommand — without wading through command implementations.

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "gitme",
    version,
    about = "A decentralized, content-addressable version control system",
    long_about = None
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Initialize a new, empty gitme repository in the current directory.
    Init,

    /// Stage a file or directory's current content for the next commit.
    Add {
        /// Path to a file or directory to stage.
        path: PathBuf,
    },

    /// Record a new commit from the currently staged content.
    Commit {
        /// Commit message.
        #[arg(short = 'm', long = "message")]
        message: String,
    },

    /// Show staged, unstaged, and untracked changes relative to HEAD.
    Status,

    /// Show the commit history reachable from HEAD.
    Log,

    /// Parse and execute a `.gitmescript` file sequentially.
    RunScript {
        /// Path to the gitmescript file to execute.
        path: PathBuf,
    },
}
