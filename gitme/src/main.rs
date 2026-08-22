//! Binary entry point. Parses CLI arguments via `clap`, dispatches to the
//! matching handler in `commands`, and translates any `GitmeError` into a
//! process exit code.
//!
//! Exit code convention: `0` on success, `1` on any `GitmeError`. All
//! commands share this uniform mapping rather than assigning distinct
//! codes per error variant, since nothing downstream in this design
//! consumes exit codes beyond success/failure; the error message printed
//! to stderr carries the specifics.

use clap::Parser;
use gitme::cli::{Cli, Command};
use gitme::commands;
use gitme::error::GitmeResult;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = Cli::parse();

    let cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("gitme: failed to determine current directory: {}", e);
            return ExitCode::FAILURE;
        }
    };

    let result = run(&cli.command, &cwd);

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gitme: {}", e);
            ExitCode::FAILURE
        }
    }
}

fn run(command: &Command, cwd: &std::path::Path) -> GitmeResult<()> {
    match command {
        Command::Init => commands::cmd_init(cwd),
        Command::Add { path } => commands::cmd_add(cwd, path),
        Command::Commit { message } => commands::cmd_commit(cwd, message),
        Command::Status => commands::cmd_status(cwd),
        Command::Log => commands::cmd_log(cwd),
        Command::RunScript { path } => commands::cmd_run_script(cwd, path),
    }
}
