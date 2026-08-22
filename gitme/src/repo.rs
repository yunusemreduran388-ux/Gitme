//! Repository discovery and initialization.
//!
//! `Repository` is the handle every CLI command operates through: it knows
//! where the worktree root and `.gitme` directory are, and owns the
//! `ObjectStore`. Discovery walks upward from the current directory looking
//! for `.gitme`, the same convention Git uses, so subcommands work from any
//! subdirectory of the worktree rather than only from the root.

use crate::error::{io_err, GitmeError, GitmeResult};
use crate::index::Index;
use crate::object::ObjectHash;
use crate::store::ObjectStore;
use std::path::{Path, PathBuf};

pub const GITME_DIR: &str = ".gitme";
pub const INDEX_FILE: &str = "index";
pub const CONFIG_FILE: &str = "config";
pub const HEAD_FILE: &str = "HEAD";
pub const IGNORE_FILE: &str = ".gitmeignore";
pub const REFS_HEADS_DIR: &str = "refs/heads";
pub const DEFAULT_BRANCH: &str = "main";

pub struct Repository {
    pub worktree_root: PathBuf,
    pub gitme_dir: PathBuf,
    pub store: ObjectStore,
}

impl Repository {
    /// Initializes a new repository at `root`: creates `.gitme/objects`,
    /// `.gitme/refs/heads`, an empty index, a HEAD pointing at the unborn
    /// default branch, and an empty config. Fails if `.gitme` already
    /// exists — callers that want "init if missing, else reuse" semantics
    /// (the `auto_init` gitmescript instruction) check `exists_at` first
    /// rather than relying on this being idempotent.
    pub fn init(root: impl AsRef<Path>) -> GitmeResult<Self> {
        let root = root.as_ref().to_path_buf();
        let gitme_dir = root.join(GITME_DIR);

        if gitme_dir.exists() {
            return Err(GitmeError::AlreadyInitialized(root));
        }

        std::fs::create_dir_all(gitme_dir.join("objects")).map_err(io_err(&gitme_dir))?;
        std::fs::create_dir_all(gitme_dir.join(REFS_HEADS_DIR))
            .map_err(io_err(gitme_dir.join(REFS_HEADS_DIR)))?;

        // HEAD holds a symbolic ref, not a hash, until the first commit
        // exists — there is nothing for a hash to point to yet.
        std::fs::write(
            gitme_dir.join(HEAD_FILE),
            format!("ref: {}/{}\n", REFS_HEADS_DIR, DEFAULT_BRANCH),
        )
        .map_err(io_err(gitme_dir.join(HEAD_FILE)))?;

        Index::new().write_to(&gitme_dir.join(INDEX_FILE))?;

        std::fs::write(gitme_dir.join(CONFIG_FILE), "")
            .map_err(io_err(gitme_dir.join(CONFIG_FILE)))?;

        Ok(Repository {
            store: ObjectStore::new(&gitme_dir),
            worktree_root: root,
            gitme_dir,
        })
    }

    /// Walks upward from `start` looking for a `.gitme` directory.
    pub fn discover(start: impl AsRef<Path>) -> GitmeResult<Self> {
        let start = start.as_ref();
        let mut current = start.to_path_buf();
        loop {
            let candidate = current.join(GITME_DIR);
            if candidate.is_dir() {
                return Ok(Repository {
                    store: ObjectStore::new(&candidate),
                    worktree_root: current,
                    gitme_dir: candidate,
                });
            }
            if !current.pop() {
                return Err(GitmeError::RepositoryNotFound(start.to_path_buf()));
            }
        }
    }

    /// Non-fatal existence check, used by `auto_init` in the gitmescript
    /// interpreter, which needs to branch on presence rather than treat
    /// "not found" as an error.
    pub fn exists_at(root: impl AsRef<Path>) -> bool {
        root.as_ref().join(GITME_DIR).is_dir()
    }

    pub fn load_index(&self) -> GitmeResult<Index> {
        Index::load_from(&self.gitme_dir.join(INDEX_FILE))
    }

    pub fn save_index(&self, index: &Index) -> GitmeResult<()> {
        index.write_to(&self.gitme_dir.join(INDEX_FILE))
    }

    pub fn config_path(&self) -> PathBuf {
        self.gitme_dir.join(CONFIG_FILE)
    }

    pub fn ignore_path(&self) -> PathBuf {
        self.worktree_root.join(IGNORE_FILE)
    }

    pub fn head_path(&self) -> PathBuf {
        self.gitme_dir.join(HEAD_FILE)
    }

    /// Resolves HEAD to a commit hash, if one exists. Returns `Ok(None)`
    /// for an unborn branch (repository initialized but nothing committed
    /// yet) rather than an error — that's a normal, expected state, not a
    /// failure.
    pub fn resolve_head(&self) -> GitmeResult<Option<ObjectHash>> {
        let head_path = self.head_path();
        let head_content = std::fs::read_to_string(&head_path)
            .map_err(io_err(&head_path))?;
        let head_content = head_content.trim();

        if let Some(ref_path) = head_content.strip_prefix("ref: ") {
            let full_ref_path = self.gitme_dir.join(ref_path);
            if !full_ref_path.exists() {
                return Ok(None); // unborn branch: ref file doesn't exist yet
            }
            let hash_str = std::fs::read_to_string(&full_ref_path)
                .map_err(io_err(&full_ref_path))?;
            let hash_str = hash_str.trim();
            if hash_str.is_empty() {
                return Ok(None);
            }
            return Ok(Some(ObjectHash::from_hex(hash_str)?));
        }

        // Detached HEAD: file holds a hash directly rather than a ref path.
        Ok(Some(ObjectHash::from_hex(head_content)?))
    }

    /// Updates the branch that HEAD currently points at to `new_commit`.
    /// If HEAD is a symbolic ref (the normal case), writes the ref file,
    /// creating `refs/heads/` if this is the very first commit on the
    /// branch. If HEAD is detached, writes directly to the HEAD file
    /// instead, matching the usual "detached HEAD moves HEAD itself"
    /// semantics.
    pub fn update_head(&self, new_commit: ObjectHash) -> GitmeResult<()> {
        let head_path = self.head_path();
        let head_content = std::fs::read_to_string(&head_path).map_err(io_err(&head_path))?;
        let head_content = head_content.trim();

        if let Some(ref_path) = head_content.strip_prefix("ref: ") {
            let full_ref_path = self.gitme_dir.join(ref_path);
            if let Some(parent) = full_ref_path.parent() {
                std::fs::create_dir_all(parent).map_err(io_err(parent))?;
            }
            std::fs::write(&full_ref_path, format!("{}\n", new_commit.to_hex()))
                .map_err(io_err(&full_ref_path))?;
        } else {
            std::fs::write(&head_path, format!("{}\n", new_commit.to_hex()))
                .map_err(io_err(&head_path))?;
        }

        Ok(())
    }

    /// Returns the current branch name, or `None` if HEAD is detached.
    pub fn current_branch(&self) -> GitmeResult<Option<String>> {
        let head_path = self.head_path();
        let head_content = std::fs::read_to_string(&head_path).map_err(io_err(&head_path))?;
        let head_content = head_content.trim();

        if let Some(ref_path) = head_content.strip_prefix("ref: ") {
            let branch_name = ref_path
                .strip_prefix(&format!("{}/", REFS_HEADS_DIR))
                .unwrap_or(ref_path);
            Ok(Some(branch_name.to_string()))
        } else {
            Ok(None)
        }
    }

    /// Reads `.gitmeignore` patterns from the worktree root, if present.
    /// A missing ignore file simply means "nothing is ignored" rather than
    /// an error, since it's entirely optional.
    pub fn load_ignore_patterns(&self) -> GitmeResult<Vec<String>> {
        let ignore_path = self.ignore_path();
        if !ignore_path.exists() {
            return Ok(Vec::new());
        }
        let content = std::fs::read_to_string(&ignore_path).map_err(io_err(&ignore_path))?;
        Ok(content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn init_creates_expected_layout() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();

        assert!(repo.gitme_dir.join("objects").is_dir());
        assert!(repo.gitme_dir.join(REFS_HEADS_DIR).is_dir());
        assert!(repo.gitme_dir.join(HEAD_FILE).is_file());
        assert!(repo.gitme_dir.join(INDEX_FILE).is_file());
        assert!(repo.gitme_dir.join(CONFIG_FILE).is_file());
    }

    #[test]
    fn init_twice_fails() {
        let dir = tempdir().unwrap();
        Repository::init(dir.path()).unwrap();
        let result = Repository::init(dir.path());
        assert!(matches!(result, Err(GitmeError::AlreadyInitialized(_))));
    }

    #[test]
    fn discover_finds_repo_from_subdirectory() {
        let dir = tempdir().unwrap();
        Repository::init(dir.path()).unwrap();

        let nested = dir.path().join("a/b/c");
        std::fs::create_dir_all(&nested).unwrap();

        let repo = Repository::discover(&nested).unwrap();
        assert_eq!(repo.worktree_root, dir.path());
    }

    #[test]
    fn discover_fails_outside_any_repo() {
        let dir = tempdir().unwrap();
        let result = Repository::discover(dir.path());
        assert!(matches!(result, Err(GitmeError::RepositoryNotFound(_))));
    }

    #[test]
    fn exists_at_reflects_repo_presence() {
        let dir = tempdir().unwrap();
        assert!(!Repository::exists_at(dir.path()));
        Repository::init(dir.path()).unwrap();
        assert!(Repository::exists_at(dir.path()));
    }

    #[test]
    fn fresh_repo_has_no_resolvable_head() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        assert_eq!(repo.resolve_head().unwrap(), None);
    }

    #[test]
    fn update_head_then_resolve_roundtrips() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();

        let fake_commit = ObjectHash::from_hex("1111111111111111111111111111111111111111").unwrap();
        repo.update_head(fake_commit).unwrap();

        assert_eq!(repo.resolve_head().unwrap(), Some(fake_commit));
    }

    #[test]
    fn current_branch_defaults_to_main() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        assert_eq!(repo.current_branch().unwrap(), Some("main".to_string()));
    }

    #[test]
    fn missing_ignore_file_yields_empty_patterns() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        assert!(repo.load_ignore_patterns().unwrap().is_empty());
    }

    #[test]
    fn ignore_patterns_skip_comments_and_blanks() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        std::fs::write(
            repo.ignore_path(),
            "# comment\n\ntarget/\n*.log\n",
        )
        .unwrap();

        let patterns = repo.load_ignore_patterns().unwrap();
        assert_eq!(patterns, vec!["target/", "*.log"]);
    }
}
