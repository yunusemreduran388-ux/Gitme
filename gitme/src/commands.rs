//! Implementations of each CLI subcommand. Each function takes whatever
//! arguments the CLI layer parsed and the current working directory, and
//! performs one unit of work end to end — discovering or initializing the
//! repository as needed, then reading/writing objects, index, and refs.
//!
//! Kept separate from `cli.rs` (grammar) and `main.rs` (dispatch) so each
//! command's actual logic is testable without going through argument
//! parsing or process exit codes.

use crate::error::{GitmeError, GitmeResult};
use crate::object::{Commit, GitmeObject};
use crate::repo::Repository;
use crate::workdir::{self, IgnoreMatcher};
use std::path::{Path, PathBuf};

/// `gitme init`
pub fn cmd_init(cwd: &Path) -> GitmeResult<()> {
    let repo = Repository::init(cwd)?;
    println!(
        "Initialized empty gitme repository in {}",
        repo.gitme_dir.display()
    );
    Ok(())
}

/// `gitme add <path>`
///
/// Accepts either a single file or a directory. A directory is walked
/// recursively (respecting `.gitmeignore`) and every file under it is
/// staged; a single file is staged directly. Each staged file is hashed
/// and written to the object store immediately — the index only ever holds
/// the resulting hash, never file content.
pub fn cmd_add(cwd: &Path, target: &Path) -> GitmeResult<()> {
    let repo = Repository::discover(cwd)?;
    let mut index = repo.load_index()?;

    let abs_target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    };

    if !abs_target.exists() {
        return Err(GitmeError::PathNotFound(target.to_path_buf()));
    }

    let ignore_patterns = repo.load_ignore_patterns()?;
    let ignore = IgnoreMatcher::new(ignore_patterns);

    let files_to_stage: Vec<PathBuf> = if abs_target.is_dir() {
        workdir::walk_worktree(&abs_target, &ignore)?
            .into_iter()
            .map(|rel_to_target| {
                // Re-root the path relative to the worktree root (not the
                // target subdirectory), since that's what the index and
                // tree-builder expect.
                let abs = abs_target.join(&rel_to_target);
                abs.strip_prefix(&repo.worktree_root)
                    .unwrap_or(&abs)
                    .to_path_buf()
            })
            .collect()
    } else {
        // A directly-named single-file target is staged even if it matches
        // an ignore pattern or gitme's implicit exclusions (`.gitmescript`,
        // `.gitmeignore`): ignore rules govern what a *directory walk*
        // picks up implicitly (`add .`, `add <dir>`, `status`'s untracked
        // scan), not what a user explicitly asks for by exact path. This
        // mirrors the general VCS convention that an ignore file curates
        // automatic discovery, not a hard deny-list on every operation.
        let rel = abs_target
            .strip_prefix(&repo.worktree_root)
            .unwrap_or(&abs_target)
            .to_path_buf();
        vec![rel]
    };

    if files_to_stage.is_empty() {
        return Err(GitmeError::EmptyAddTarget(target.to_path_buf()));
    }

    // Staging anything under `.gitme` would let commit content reference
    // — and a checkout later overwrite — gitme's own object store and
    // refs, corrupting the repository. This is a correctness invariant,
    // not a curation preference, so it applies even to an explicitly
    // named path and cannot be bypassed the way an ignore-pattern match
    // can be.
    for rel_path in &files_to_stage {
        let portable = workdir::to_portable_str(rel_path)?;
        if portable == ".gitme" || portable.starts_with(".gitme/") {
            return Err(GitmeError::CannotTrackControlDirectory(rel_path.clone()));
        }
    }

    let mut staged_count = 0usize;
    for rel_path in &files_to_stage {
        let abs_path = repo.worktree_root.join(rel_path);
        let hash = workdir::hash_and_store_file(&repo.store, &abs_path)?;
        index.stage(rel_path.clone(), hash);
        staged_count += 1;
    }

    repo.save_index(&index)?;
    println!(
        "Staged {} file{} from '{}'",
        staged_count,
        if staged_count == 1 { "" } else { "s" },
        target.display()
    );
    Ok(())
}

/// `gitme commit -m <message>`
///
/// Builds a nested `Tree` from the current index, wraps it in a `Commit`
/// pointing at the current HEAD as its parent (or no parent, for the root
/// commit), writes the commit object, and moves HEAD/the current branch
/// forward to it.
pub fn cmd_commit(cwd: &Path, message: &str) -> GitmeResult<()> {
    let repo = Repository::discover(cwd)?;
    let index = repo.load_index()?;

    if index.is_empty() {
        return Err(GitmeError::EmptyCommit);
    }

    let tree_hash = workdir::build_tree_from_index(&repo.store, &index)?;

    let parents = match repo.resolve_head()? {
        Some(parent_hash) => vec![parent_hash],
        None => Vec::new(), // root commit
    };

    // A real deployment would source this from `.gitme/config` (a
    // `user.name`/`user.email` pair, mirroring Git); a fixed placeholder
    // keeps this reference implementation self-contained without adding an
    // interactive setup step.
    let author = std::env::var("GITME_AUTHOR").unwrap_or_else(|_| "gitme user <user@localhost>".to_string());

    let commit = Commit::new(tree_hash, parents, author, message.to_string());
    let commit_hash = repo.store.write_object(&GitmeObject::Commit(commit))?;

    repo.update_head(commit_hash)?;

    let branch = repo.current_branch()?.unwrap_or_else(|| "detached".to_string());
    println!("[{} {}] {}", branch, &commit_hash.to_hex()[..8], message);
    Ok(())
}

/// `gitme status`
///
/// Reports three categories relative to the last commit's tree (or an
/// empty tree, if there is no commit yet):
/// - Staged: paths in the index that differ from HEAD's tree (new or
///   modified).
/// - Untracked: paths present on disk, not ignored, but absent from the
///   index entirely.
///
/// This does not attempt a full three-way diff against a separate
/// "unstaged changes" concept (working tree vs. index) — that would require
/// re-hashing every tracked file on every `status` call, which is a
/// deliberate scope cut for a v0.1 engine; staged-vs-HEAD and
/// untracked-vs-index cover the common case cheaply.
pub fn cmd_status(cwd: &Path) -> GitmeResult<()> {
    let repo = Repository::discover(cwd)?;
    let index = repo.load_index()?;

    let head_tree_entries = match repo.resolve_head()? {
        Some(commit_hash) => {
            let commit_obj = repo.store.read_object(&commit_hash)?;
            let tree_hash = match commit_obj {
                GitmeObject::Commit(c) => c.tree,
                other => {
                    return Err(GitmeError::MalformedObject(format!(
                        "HEAD does not point at a commit object (found {})",
                        other.type_tag()
                    )))
                }
            };
            workdir::flatten_tree(&repo.store, &tree_hash, Path::new(""))?
        }
        None => Default::default(),
    };

    let branch = repo
        .current_branch()?
        .unwrap_or_else(|| "detached HEAD".to_string());
    println!("On branch {}", branch);

    let mut staged_new = Vec::new();
    let mut staged_modified = Vec::new();
    for (path, hash) in index.entries() {
        match head_tree_entries.get(path) {
            None => staged_new.push(path.clone()),
            Some(head_hash) if head_hash != hash => staged_modified.push(path.clone()),
            _ => {}
        }
    }

    if !staged_new.is_empty() || !staged_modified.is_empty() {
        println!("\nChanges to be committed:");
        for path in &staged_new {
            println!("  new file:   {}", path.display());
        }
        for path in &staged_modified {
            println!("  modified:   {}", path.display());
        }
    }

    let ignore_patterns = repo.load_ignore_patterns()?;
    let ignore = IgnoreMatcher::new(ignore_patterns);
    let all_files = workdir::walk_worktree(&repo.worktree_root, &ignore)?;
    let untracked: Vec<&PathBuf> = all_files
        .iter()
        .filter(|p| index.get(p).is_none())
        .collect();

    if !untracked.is_empty() {
        println!("\nUntracked files:");
        for path in &untracked {
            println!("  {}", path.display());
        }
    }

    if staged_new.is_empty()
        && staged_modified.is_empty()
        && untracked.is_empty()
    {
        println!("\nNothing to commit, working tree clean.");
    }

    Ok(())
}

/// `gitme log`
///
/// Walks the commit DAG backward from HEAD via first-parent links, printing
/// each commit's hash, author, timestamp, and message. Stops at a root
/// commit (empty `parents`) rather than assuming a specific depth, so
/// history of any length is fully traversed.
pub fn cmd_log(cwd: &Path) -> GitmeResult<()> {
    let repo = Repository::discover(cwd)?;

    let mut current = repo.resolve_head()?;
    if current.is_none() {
        return Err(GitmeError::NoCommitsYet);
    }

    while let Some(commit_hash) = current {
        let object = repo.store.read_object(&commit_hash)?;
        let commit = match object {
            GitmeObject::Commit(c) => c,
            other => {
                return Err(GitmeError::MalformedObject(format!(
                    "expected commit object at {}, found {}",
                    commit_hash,
                    other.type_tag()
                )))
            }
        };

        println!("commit {}", commit_hash.to_hex());
        println!("Author: {}", commit.author);
        println!("Date:   {}", commit.timestamp.to_rfc3339());
        println!();
        for line in commit.message.lines() {
            println!("    {}", line);
        }
        println!();

        current = commit.parents.first().copied();
    }

    Ok(())
}

/// `gitme run-script <path>`
pub fn cmd_run_script(cwd: &Path, script_path: &Path) -> GitmeResult<()> {
    let abs_script_path = if script_path.is_absolute() {
        script_path.to_path_buf()
    } else {
        cwd.join(script_path)
    };

    if !abs_script_path.exists() {
        return Err(GitmeError::PathNotFound(script_path.to_path_buf()));
    }

    let source = std::fs::read_to_string(&abs_script_path)
        .map_err(crate::error::io_err(&abs_script_path))?;

    let instructions = crate::script::parse_script(&source)?;
    println!(
        "Executing {} instruction(s) from '{}'...",
        instructions.len(),
        script_path.display()
    );
    crate::script::execute_script(&instructions, cwd)?;
    println!("Script execution complete.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn init_then_add_then_commit_end_to_end() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();

        std::fs::write(dir.path().join("README.md"), "hello world").unwrap();
        cmd_add(dir.path(), Path::new("README.md")).unwrap();

        cmd_commit(dir.path(), "Initial commit").unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let head = repo.resolve_head().unwrap();
        assert!(head.is_some());
    }

    #[test]
    fn commit_with_empty_index_fails() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        let result = cmd_commit(dir.path(), "empty");
        assert!(matches!(result, Err(GitmeError::EmptyCommit)));
    }

    #[test]
    fn add_nonexistent_path_fails() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        let result = cmd_add(dir.path(), Path::new("does-not-exist.txt"));
        assert!(matches!(result, Err(GitmeError::PathNotFound(_))));
    }

    #[test]
    fn add_directory_stages_all_files_recursively() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();

        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "// lib").unwrap();

        cmd_add(dir.path(), Path::new("src")).unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let index = repo.load_index().unwrap();
        assert_eq!(index.len(), 2);
        assert!(index.get(Path::new("src/main.rs")).is_some());
        assert!(index.get(Path::new("src/lib.rs")).is_some());
    }

    #[test]
    fn add_respects_gitmeignore() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join(".gitmeignore"), "*.log\n").unwrap();
        std::fs::write(dir.path().join("app.log"), "log data").unwrap();
        std::fs::write(dir.path().join("app.rs"), "code").unwrap();

        cmd_add(dir.path(), Path::new(".")).unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let index = repo.load_index().unwrap();
        assert!(index.get(Path::new("app.rs")).is_some());
        assert!(index.get(Path::new("app.log")).is_none());
    }

    #[test]
    fn directory_add_does_not_implicitly_stage_gitmescript() {
        // .gitmescript is bootstrap tooling, not project source: a broad
        // `add .` after running a script must not silently vacuum it into
        // the commit alongside actual source files.
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join(".gitmescript"), "auto_init\n").unwrap();
        std::fs::write(dir.path().join("main.rs"), "fn main() {}").unwrap();

        cmd_add(dir.path(), Path::new(".")).unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let index = repo.load_index().unwrap();
        assert!(index.get(Path::new("main.rs")).is_some());
        assert!(
            index.get(Path::new(".gitmescript")).is_none(),
            ".gitmescript must not be implicitly staged by a directory add"
        );
    }

    #[test]
    fn explicit_single_file_add_still_stages_an_ignored_pattern() {
        // Ignore rules curate automatic directory-walk discovery; they are
        // not a hard deny-list. A user who explicitly names an
        // ignore-matched path is presumed to mean it.
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join(".gitmeignore"), "*.log\n").unwrap();
        std::fs::write(dir.path().join("important.log"), "actually needed").unwrap();

        cmd_add(dir.path(), Path::new("important.log")).unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let index = repo.load_index().unwrap();
        assert!(index.get(Path::new("important.log")).is_some());
    }

    #[test]
    fn explicit_single_file_add_can_still_stage_gitmescript_itself() {
        // Unlike an ignore-pattern match, .gitmescript's exclusion is only
        // from *implicit* directory-walk discovery; a user who explicitly
        // wants it versioned can still add it by exact path.
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join(".gitmescript"), "auto_init\n").unwrap();

        cmd_add(dir.path(), Path::new(".gitmescript")).unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let index = repo.load_index().unwrap();
        assert!(index.get(Path::new(".gitmescript")).is_some());
    }

    #[test]
    fn adding_gitme_control_directory_directly_is_rejected() {
        // Even an explicit, direct request to add `.gitme` itself must be
        // refused: staging the object store/refs as tracked content would
        // let a future checkout overwrite and corrupt the repository.
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();

        let result = cmd_add(dir.path(), Path::new(".gitme"));
        assert!(matches!(
            result,
            Err(GitmeError::CannotTrackControlDirectory(_))
        ));
    }

    #[test]
    fn adding_file_inside_gitme_control_directory_is_rejected() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();

        let result = cmd_add(dir.path(), Path::new(".gitme/HEAD"));
        assert!(matches!(
            result,
            Err(GitmeError::CannotTrackControlDirectory(_))
        ));
    }

    #[test]
    fn second_commit_has_first_as_parent() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();

        std::fs::write(dir.path().join("file.txt"), "v1").unwrap();
        cmd_add(dir.path(), Path::new("file.txt")).unwrap();
        cmd_commit(dir.path(), "First").unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let first_commit_hash = repo.resolve_head().unwrap().unwrap();

        std::fs::write(dir.path().join("file.txt"), "v2").unwrap();
        cmd_add(dir.path(), Path::new("file.txt")).unwrap();
        cmd_commit(dir.path(), "Second").unwrap();

        let second_commit_hash = repo.resolve_head().unwrap().unwrap();
        let second_obj = repo.store.read_object(&second_commit_hash).unwrap();
        match second_obj {
            GitmeObject::Commit(c) => {
                assert_eq!(c.parents, vec![first_commit_hash]);
            }
            _ => panic!("expected Commit"),
        }
    }

    #[test]
    fn status_before_any_commit_shows_untracked_and_staged() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join("staged.txt"), "staged").unwrap();
        std::fs::write(dir.path().join("untracked.txt"), "untracked").unwrap();
        cmd_add(dir.path(), Path::new("staged.txt")).unwrap();

        // Primarily a "does not error" check; output correctness is
        // covered indirectly via the index/workdir unit tests. Capturing
        // stdout isn't wired up here to keep this a fast smoke test.
        cmd_status(dir.path()).unwrap();
    }

    #[test]
    fn log_without_commits_fails_clearly() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        let result = cmd_log(dir.path());
        assert!(matches!(result, Err(GitmeError::NoCommitsYet)));
    }

    #[test]
    fn log_after_commits_succeeds() {
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        cmd_add(dir.path(), Path::new("a.txt")).unwrap();
        cmd_commit(dir.path(), "First").unwrap();
        cmd_log(dir.path()).unwrap();
    }

    #[test]
    fn run_script_bootstraps_repo_from_scratch() {
        let dir = tempdir().unwrap();
        let script_path = dir.path().join(".gitmescript");
        std::fs::write(
            &script_path,
            "auto_init\nset_remote ssh://homeserver/gitme_repos/proj\nignore target/\n",
        )
        .unwrap();

        cmd_run_script(dir.path(), Path::new(".gitmescript")).unwrap();

        assert!(Repository::exists_at(dir.path()));
        let config = std::fs::read_to_string(dir.path().join(".gitme/config")).unwrap();
        assert!(config.contains("ssh://homeserver/gitme_repos/proj"));
    }

    #[test]
    fn run_script_missing_file_fails_clearly() {
        let dir = tempdir().unwrap();
        let result = cmd_run_script(dir.path(), Path::new("does-not-exist.gitmescript"));
        assert!(matches!(result, Err(GitmeError::PathNotFound(_))));
    }

    #[test]
    fn committing_identical_tree_twice_produces_different_commits_same_tree() {
        // Same content committed twice should reuse the same tree/blob
        // hashes (content-addressability) but produce two distinct commit
        // objects (different parent pointers / timestamps).
        let dir = tempdir().unwrap();
        cmd_init(dir.path()).unwrap();
        std::fs::write(dir.path().join("f.txt"), "same content").unwrap();
        cmd_add(dir.path(), Path::new("f.txt")).unwrap();
        cmd_commit(dir.path(), "First").unwrap();

        let repo = Repository::discover(dir.path()).unwrap();
        let first_hash = repo.resolve_head().unwrap().unwrap();
        let first_commit = match repo.store.read_object(&first_hash).unwrap() {
            GitmeObject::Commit(c) => c,
            _ => panic!("expected commit"),
        };

        // Re-stage identical content and commit again.
        cmd_add(dir.path(), Path::new("f.txt")).unwrap();
        cmd_commit(dir.path(), "Second, no actual changes").unwrap();

        let second_hash = repo.resolve_head().unwrap().unwrap();
        let second_commit = match repo.store.read_object(&second_hash).unwrap() {
            GitmeObject::Commit(c) => c,
            _ => panic!("expected commit"),
        };

        assert_ne!(first_hash, second_hash, "commits themselves must differ");
        assert_eq!(
            first_commit.tree, second_commit.tree,
            "identical content must produce identical tree hash"
        );
    }
}
