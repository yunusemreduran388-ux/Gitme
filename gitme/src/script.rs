//! Parser and interpreter for `gitmescript`, a minimal configuration
//! language executed from `.gitmescript` files via `gitme run-script`.
//!
//! Grammar (one instruction per line):
//!
//! ```text
//! program      := instruction*
//! instruction  := auto_init | set_remote | ignore | comment | blank
//! auto_init    := "auto_init"
//! set_remote   := "set_remote" WS ssh-url
//! ignore       := "ignore" WS path
//! comment      := "#" any-text-to-end-of-line
//! blank        := "" (whitespace only)
//! ```
//!
//! Parsing and execution are deliberately separate functions: `parse_script`
//! never touches the filesystem, so a script can be fully validated (every
//! line either well-formed or not) before any side effect happens. This
//! also means a script fails atomically at the parse stage rather than
//! partially executing and then dying on line 8 of 10.

use crate::error::{io_err, GitmeError, GitmeResult};
use crate::repo::Repository;
use std::path::Path;

/// A single parsed `gitmescript` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    AutoInit,
    SetRemote { ssh_url: String },
    Ignore { path: String },
}

/// Parses raw `.gitmescript` source into an ordered instruction list. Blank
/// lines and `#`-prefixed comments are skipped; anything else must match a
/// known instruction shape or parsing fails immediately with the offending
/// line number.
pub fn parse_script(source: &str) -> GitmeResult<Vec<Instruction>> {
    let mut instructions = Vec::new();

    for (line_no, raw_line) in source.lines().enumerate() {
        let line = raw_line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut parts = line.splitn(2, char::is_whitespace);
        let keyword = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();

        let instruction = match keyword {
            "auto_init" => {
                if !rest.is_empty() {
                    return Err(GitmeError::ScriptParseError {
                        line: line_no + 1,
                        reason: "'auto_init' takes no arguments".to_string(),
                    });
                }
                Instruction::AutoInit
            }
            "set_remote" => {
                if rest.is_empty() {
                    return Err(GitmeError::ScriptParseError {
                        line: line_no + 1,
                        reason: "'set_remote' requires an SSH URL argument".to_string(),
                    });
                }
                if !rest.starts_with("ssh://") {
                    return Err(GitmeError::ScriptParseError {
                        line: line_no + 1,
                        reason: format!("expected an 'ssh://' URL, got: '{}'", rest),
                    });
                }
                Instruction::SetRemote {
                    ssh_url: rest.to_string(),
                }
            }
            "ignore" => {
                if rest.is_empty() {
                    return Err(GitmeError::ScriptParseError {
                        line: line_no + 1,
                        reason: "'ignore' requires a path argument".to_string(),
                    });
                }
                Instruction::Ignore {
                    path: rest.to_string(),
                }
            }
            "" => continue, // whitespace-only line that wasn't caught by trim/is_empty above
            other => {
                return Err(GitmeError::ScriptParseError {
                    line: line_no + 1,
                    reason: format!("unrecognized instruction '{}'", other),
                })
            }
        };

        instructions.push(instruction);
    }

    Ok(instructions)
}

/// Executes a parsed instruction list sequentially against `worktree_root`.
/// Because `auto_init` may create the repository mid-script, a `Repository`
/// handle is (re)discovered per-instruction rather than held for the whole
/// run — the alternative would require every other instruction to special-
/// case "what if the repo didn't exist when we started."
pub fn execute_script(instructions: &[Instruction], worktree_root: &Path) -> GitmeResult<()> {
    for instruction in instructions {
        match instruction {
            Instruction::AutoInit => {
                if Repository::exists_at(worktree_root) {
                    println!("[gitmescript] Repository already exists, skipping auto_init.");
                } else {
                    Repository::init(worktree_root)?;
                    println!("[gitmescript] Initialized new gitme repository.");
                }
            }
            Instruction::SetRemote { ssh_url } => {
                let repo = Repository::discover(worktree_root).map_err(|_| {
                    GitmeError::ScriptExecutionError(
                        "'set_remote' requires an initialized repository (run 'auto_init' first)"
                            .to_string(),
                    )
                })?;
                write_remote_config(&repo.config_path(), ssh_url)?;
                println!("[gitmescript] Remote set to: {}", ssh_url);
            }
            Instruction::Ignore { path } => {
                let repo = Repository::discover(worktree_root).map_err(|_| {
                    GitmeError::ScriptExecutionError(
                        "'ignore' requires an initialized repository (run 'auto_init' first)"
                            .to_string(),
                    )
                })?;
                append_ignore_entry(&repo.ignore_path(), path)?;
                println!("[gitmescript] Added ignore rule: {}", path);
            }
        }
    }
    Ok(())
}

/// Appends a `remote.origin.url = <ssh_url>` line to `.gitme/config`.
/// Appending rather than rewriting means the config file can accumulate
/// other settings independently (the format is deliberately simple
/// `key = value` lines) without this function needing to understand or
/// preserve them.
fn write_remote_config(config_path: &Path, ssh_url: &str) -> GitmeResult<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config_path)
        .map_err(io_err(config_path))?;
    writeln!(file, "remote.origin.url = {}", ssh_url).map_err(io_err(config_path))?;
    Ok(())
}

/// Appends `path` as a new line in `.gitmeignore`, creating the file if it
/// doesn't exist yet. Skips the append if the exact pattern is already
/// present, so running the same script twice doesn't accumulate duplicate
/// lines.
fn append_ignore_entry(ignore_path: &Path, path: &str) -> GitmeResult<()> {
    use std::io::Write;

    if ignore_path.exists() {
        let existing = std::fs::read_to_string(ignore_path).map_err(io_err(ignore_path))?;
        if existing.lines().any(|l| l.trim() == path) {
            return Ok(()); // already present, nothing to do
        }
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ignore_path)
        .map_err(io_err(ignore_path))?;
    writeln!(file, "{}", path).map_err(io_err(ignore_path))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_all_three_instruction_kinds() {
        let source = "auto_init\nset_remote ssh://homeserver/gitme_repos/proj\nignore target/\n";
        let instructions = parse_script(source).unwrap();
        assert_eq!(
            instructions,
            vec![
                Instruction::AutoInit,
                Instruction::SetRemote {
                    ssh_url: "ssh://homeserver/gitme_repos/proj".to_string()
                },
                Instruction::Ignore {
                    path: "target/".to_string()
                },
            ]
        );
    }

    #[test]
    fn skips_comments_and_blank_lines() {
        let source = "# this is a comment\n\nauto_init\n   \n# another comment\nignore *.log\n";
        let instructions = parse_script(source).unwrap();
        assert_eq!(
            instructions,
            vec![
                Instruction::AutoInit,
                Instruction::Ignore {
                    path: "*.log".to_string()
                },
            ]
        );
    }

    #[test]
    fn rejects_unknown_instruction() {
        let result = parse_script("frobnicate everything\n");
        assert!(matches!(result, Err(GitmeError::ScriptParseError { line: 1, .. })));
    }

    #[test]
    fn rejects_auto_init_with_arguments() {
        let result = parse_script("auto_init something\n");
        assert!(matches!(result, Err(GitmeError::ScriptParseError { line: 1, .. })));
    }

    #[test]
    fn rejects_set_remote_without_ssh_scheme() {
        let result = parse_script("set_remote https://example.com/repo\n");
        assert!(matches!(result, Err(GitmeError::ScriptParseError { line: 1, .. })));
    }

    #[test]
    fn rejects_set_remote_without_argument() {
        let result = parse_script("set_remote\n");
        assert!(matches!(result, Err(GitmeError::ScriptParseError { line: 1, .. })));
    }

    #[test]
    fn rejects_ignore_without_argument() {
        let result = parse_script("ignore\n");
        assert!(matches!(result, Err(GitmeError::ScriptParseError { line: 1, .. })));
    }

    #[test]
    fn error_line_number_matches_source() {
        let source = "auto_init\nignore target/\nbogus_instruction\n";
        let result = parse_script(source);
        match result {
            Err(GitmeError::ScriptParseError { line, .. }) => assert_eq!(line, 3),
            other => panic!("expected ScriptParseError at line 3, got {:?}", other),
        }
    }

    #[test]
    fn execute_auto_init_creates_repository() {
        let dir = tempdir().unwrap();
        let instructions = vec![Instruction::AutoInit];
        execute_script(&instructions, dir.path()).unwrap();
        assert!(Repository::exists_at(dir.path()));
    }

    #[test]
    fn execute_auto_init_is_idempotent() {
        let dir = tempdir().unwrap();
        execute_script(&[Instruction::AutoInit], dir.path()).unwrap();
        // Second run must not error even though the repo already exists.
        execute_script(&[Instruction::AutoInit], dir.path()).unwrap();
        assert!(Repository::exists_at(dir.path()));
    }

    #[test]
    fn execute_set_remote_writes_config() {
        let dir = tempdir().unwrap();
        let instructions = vec![
            Instruction::AutoInit,
            Instruction::SetRemote {
                ssh_url: "ssh://homeserver/gitme_repos/proj".to_string(),
            },
        ];
        execute_script(&instructions, dir.path()).unwrap();

        let config = std::fs::read_to_string(dir.path().join(".gitme/config")).unwrap();
        assert!(config.contains("remote.origin.url = ssh://homeserver/gitme_repos/proj"));
    }

    #[test]
    fn execute_set_remote_without_repo_fails_clearly() {
        let dir = tempdir().unwrap();
        let instructions = vec![Instruction::SetRemote {
            ssh_url: "ssh://homeserver/repo".to_string(),
        }];
        let result = execute_script(&instructions, dir.path());
        assert!(matches!(result, Err(GitmeError::ScriptExecutionError(_))));
    }

    #[test]
    fn execute_ignore_appends_to_ignore_file() {
        let dir = tempdir().unwrap();
        let instructions = vec![
            Instruction::AutoInit,
            Instruction::Ignore {
                path: "target/".to_string(),
            },
            Instruction::Ignore {
                path: "*.log".to_string(),
            },
        ];
        execute_script(&instructions, dir.path()).unwrap();

        let ignore_content = std::fs::read_to_string(dir.path().join(".gitmeignore")).unwrap();
        assert!(ignore_content.contains("target/"));
        assert!(ignore_content.contains("*.log"));
    }

    #[test]
    fn execute_ignore_does_not_duplicate_existing_pattern() {
        let dir = tempdir().unwrap();
        let instructions = vec![
            Instruction::AutoInit,
            Instruction::Ignore {
                path: "target/".to_string(),
            },
            Instruction::Ignore {
                path: "target/".to_string(),
            },
        ];
        execute_script(&instructions, dir.path()).unwrap();

        let ignore_content = std::fs::read_to_string(dir.path().join(".gitmeignore")).unwrap();
        assert_eq!(ignore_content.matches("target/").count(), 1);
    }

    #[test]
    fn full_script_end_to_end() {
        let dir = tempdir().unwrap();
        let source = "\
            # Bootstrap script\n\
            auto_init\n\
            set_remote ssh://homeserver/gitme_repos/my-project\n\
            ignore target/\n\
            ignore *.log\n\
        ";
        let instructions = parse_script(source).unwrap();
        execute_script(&instructions, dir.path()).unwrap();

        assert!(Repository::exists_at(dir.path()));
        let config = std::fs::read_to_string(dir.path().join(".gitme/config")).unwrap();
        assert!(config.contains("ssh://homeserver/gitme_repos/my-project"));
        let ignore = std::fs::read_to_string(dir.path().join(".gitmeignore")).unwrap();
        assert!(ignore.contains("target/"));
        assert!(ignore.contains("*.log"));
    }
}
