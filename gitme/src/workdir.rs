//! Bridges the on-disk working directory and the object DAG: walking the
//! worktree respecting `.gitmeignore`, hashing file content into `Blob`s,
//! and assembling the staged `Index` into a nested `Tree` structure ready
//! for a `Commit`.

use crate::error::{io_err, GitmeError, GitmeResult};
use crate::index::Index;
use crate::object::{Blob, EntryMode, GitmeObject, ObjectHash, Tree, TreeEntry};
use crate::store::ObjectStore;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// A minimal glob-ish ignore matcher supporting the common `.gitignore`
/// subset: exact relative-path matches, directory prefixes (`target/`
/// matching anything under `target`), and a single leading/trailing `*`
/// wildcard (`*.log`, `build*`). This deliberately does not implement full
/// gitignore semantics (nested `**`, negation with `!`, anchoring with a
/// leading `/`) — those are real complexity for marginal value in a v0.1
/// engine, and the instruction set only ever *appends* flat patterns via
/// `ignore <path>`.
pub struct IgnoreMatcher {
    patterns: Vec<String>,
}

impl IgnoreMatcher {
    pub fn new(patterns: Vec<String>) -> Self {
        IgnoreMatcher { patterns }
    }

    /// `rel_path` must be relative to the worktree root, with `/`
    /// separators (see `to_portable_str`).
    pub fn is_ignored(&self, rel_path: &str) -> bool {
        // Control/config files gitme itself manages are always implicitly
        // excluded from tracking, independent of user patterns — the same
        // way Git never tracks `.git` itself. `.gitmescript` is bootstrap
        // tooling (analogous to a Makefile that provisions the repo, not
        // project source), so it defaults to untracked; a user who
        // genuinely wants it versioned can still run `gitme add
        // .gitmescript` on that exact path explicitly, since this default
        // only affects directory walks (`add .`, `add <dir>`, `status`'s
        // untracked scan), not direct single-file adds.
        if rel_path == ".gitme" || rel_path.starts_with(".gitme/") {
            return true;
        }
        if rel_path == ".gitmeignore" {
            return true;
        }
        if rel_path == ".gitmescript" {
            return true;
        }

        self.patterns.iter().any(|p| Self::matches_one(p, rel_path))
    }

    fn matches_one(pattern: &str, rel_path: &str) -> bool {
        let pattern = pattern.trim_end_matches('/');

        // Directory-prefix match: "target" ignores "target" itself and
        // everything under "target/...".
        if rel_path == pattern || rel_path.starts_with(&format!("{}/", pattern)) {
            return true;
        }

        // Single-wildcard glob: "*.log" or "build*" (not "a*b*c").
        if let Some(suffix) = pattern.strip_prefix('*') {
            if rel_path.ends_with(suffix) {
                return true;
            }
        }
        if let Some(prefix) = pattern.strip_suffix('*') {
            if rel_path.starts_with(prefix) {
                return true;
            }
        }

        false
    }
}

/// Converts an OS path to a `/`-separated `String` relative representation,
/// which is what gets stored in the index and hashed into tree entries.
/// Using a portable separator (rather than the OS-native one) means an
/// index written on Windows and read on Linux — or vice versa — resolves
/// to the same paths, and it keeps tree-object hashes platform-independent.
pub fn to_portable_str(path: &Path) -> GitmeResult<String> {
    let s = path
        .to_str()
        .ok_or_else(|| GitmeError::NonUtf8Path(path.to_path_buf()))?;
    Ok(s.replace('\\', "/"))
}

/// Reads a file from disk, wraps it in a `Blob`, and writes it to the
/// object store, returning the resulting hash. This is the single entry
/// point `add` uses to turn a working-directory file into a stored object.
pub fn hash_and_store_file(store: &ObjectStore, abs_path: &Path) -> GitmeResult<ObjectHash> {
    let content = std::fs::read(abs_path).map_err(io_err(abs_path))?;
    let blob = GitmeObject::Blob(Blob::new(content));
    store.write_object(&blob)
}

/// Recursively walks `root`, skipping ignored paths, and returns every
/// regular file as a worktree-relative, portable-separator path. Symlinks
/// are not followed (`follow_links(false)`) to avoid infinite loops on
/// cyclic symlinks and to keep tracked content limited to what's actually
/// inside the worktree.
pub fn walk_worktree(root: &Path, ignore: &IgnoreMatcher) -> GitmeResult<Vec<PathBuf>> {
    let mut results = Vec::new();

    for entry in WalkDir::new(root).follow_links(false).into_iter() {
        let entry = entry.map_err(|e| GitmeError::Io {
            path: e.path().unwrap_or(root).to_path_buf(),
            source: std::io::Error::other(e.to_string()),
        })?;

        if entry.file_type().is_dir() {
            continue;
        }
        if !entry.file_type().is_file() {
            continue; // skip symlinks, sockets, etc.
        }

        let rel_path = entry
            .path()
            .strip_prefix(root)
            .expect("WalkDir entries are always rooted under `root`");
        let portable = to_portable_str(rel_path)?;

        if ignore.is_ignored(&portable) {
            continue;
        }

        results.push(rel_path.to_path_buf());
    }

    results.sort();
    Ok(results)
}

/// Builds a nested `Tree` DAG from the flat, sorted `Index` and writes
/// every constituent `Tree` object to the store, returning the hash of the
/// root tree. This is the bridge from "flat staged paths" to "hierarchical
/// snapshot" that `commit` needs.
///
/// Algorithm: group index entries by their top-level path component,
/// recurse into each subdirectory group to build its subtree, then fold
/// the direct-file entries and subtree entries together into one `Tree`
/// for the current level. Because `Index` is a `BTreeMap`, entries within
/// each group already arrive in sorted order.
pub fn build_tree_from_index(store: &ObjectStore, index: &Index) -> GitmeResult<ObjectHash> {
    let entries: Vec<(PathBuf, ObjectHash)> = index
        .entries()
        .iter()
        .map(|(p, h)| (p.clone(), *h))
        .collect();
    build_tree_recursive(store, &entries)
}

fn build_tree_recursive(
    store: &ObjectStore,
    entries: &[(PathBuf, ObjectHash)],
) -> GitmeResult<ObjectHash> {
    // Bucket entries by their first path component. A one-component path
    // ("README.md") is a direct file in this tree; a multi-component path
    // ("src/main.rs") belongs to the "src" subtree bucket, keyed by that
    // first component with the prefix stripped.
    let mut direct_files: Vec<(String, ObjectHash)> = Vec::new();
    let mut subtree_buckets: BTreeMap<String, Vec<(PathBuf, ObjectHash)>> = BTreeMap::new();

    for (path, hash) in entries {
        let mut components = path.components();
        let first = components
            .next()
            .expect("index paths are never empty")
            .as_os_str()
            .to_string_lossy()
            .to_string();
        let remainder: PathBuf = components.collect();

        if remainder.as_os_str().is_empty() {
            direct_files.push((first, *hash));
        } else {
            subtree_buckets
                .entry(first)
                .or_default()
                .push((remainder, *hash));
        }
    }

    let mut tree = Tree::new();

    for (name, hash) in direct_files {
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name,
            hash,
        });
    }

    for (dir_name, sub_entries) in subtree_buckets {
        let subtree_hash = build_tree_recursive(store, &sub_entries)?;
        tree.add_entry(TreeEntry {
            mode: EntryMode::Directory,
            name: dir_name,
            hash: subtree_hash,
        });
    }

    store.write_object(&GitmeObject::Tree(tree))
}

/// Flattens a stored `Tree` DAG back into worktree-relative file paths
/// mapped to their blob hashes — the inverse of `build_tree_from_index`.
/// Used by `status` to compare the last commit's snapshot against the
/// current index without needing a full checkout.
pub fn flatten_tree(
    store: &ObjectStore,
    tree_hash: &ObjectHash,
    prefix: &Path,
) -> GitmeResult<BTreeMap<PathBuf, ObjectHash>> {
    let mut out = BTreeMap::new();
    let object = store.read_object(tree_hash)?;
    let tree = match object {
        GitmeObject::Tree(t) => t,
        other => {
            return Err(GitmeError::MalformedObject(format!(
                "expected tree object at {}, found {}",
                tree_hash,
                other.type_tag()
            )))
        }
    };

    for entry in tree.entries() {
        let entry_path = prefix.join(&entry.name);
        match entry.mode {
            EntryMode::Directory => {
                let nested = flatten_tree(store, &entry.hash, &entry_path)?;
                out.extend(nested);
            }
            EntryMode::RegularFile | EntryMode::Executable => {
                out.insert(entry_path, entry.hash);
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ignore_matcher_matches_exact_path() {
        let matcher = IgnoreMatcher::new(vec!["secrets.txt".to_string()]);
        assert!(matcher.is_ignored("secrets.txt"));
        assert!(!matcher.is_ignored("other.txt"));
    }

    #[test]
    fn ignore_matcher_matches_directory_prefix() {
        let matcher = IgnoreMatcher::new(vec!["target".to_string()]);
        assert!(matcher.is_ignored("target"));
        assert!(matcher.is_ignored("target/debug/binary"));
        assert!(!matcher.is_ignored("targets.txt"));
    }

    #[test]
    fn ignore_matcher_matches_trailing_wildcard() {
        let matcher = IgnoreMatcher::new(vec!["*.log".to_string()]);
        assert!(matcher.is_ignored("debug.log"));
        assert!(matcher.is_ignored("logs/app.log"));
        assert!(!matcher.is_ignored("log.txt"));
    }

    #[test]
    fn ignore_matcher_matches_leading_wildcard() {
        let matcher = IgnoreMatcher::new(vec!["build*".to_string()]);
        assert!(matcher.is_ignored("build-output"));
        assert!(!matcher.is_ignored("rebuild"));
    }

    #[test]
    fn ignore_matcher_always_excludes_gitme_dir() {
        let matcher = IgnoreMatcher::new(vec![]);
        assert!(matcher.is_ignored(".gitme"));
        assert!(matcher.is_ignored(".gitme/objects/ab/cdef"));
        assert!(matcher.is_ignored(".gitmeignore"));
    }

    #[test]
    fn ignore_matcher_always_excludes_gitmescript() {
        // .gitmescript is bootstrap tooling, not project source, so
        // directory-walk-based staging (`add .`, `add <dir>`) must not
        // pick it up implicitly.
        let matcher = IgnoreMatcher::new(vec![]);
        assert!(matcher.is_ignored(".gitmescript"));
    }

    #[test]
    fn walk_worktree_finds_nested_files_and_skips_ignored() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("README.md"), "hi").unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.path().join("target/junk.o"), "binary").unwrap();

        let ignore = IgnoreMatcher::new(vec!["target".to_string()]);
        let files = walk_worktree(dir.path(), &ignore).unwrap();

        assert_eq!(
            files,
            vec![PathBuf::from("README.md"), PathBuf::from("src/main.rs")]
        );
    }

    #[test]
    fn build_tree_from_flat_index_creates_single_level_tree() {
        let store_dir = tempdir().unwrap();
        let store = ObjectStore::new(store_dir.path());

        let mut index = Index::new();
        let blob_hash = store
            .write_object(&GitmeObject::Blob(Blob::new(b"content".to_vec())))
            .unwrap();
        index.stage(PathBuf::from("file.txt"), blob_hash);

        let tree_hash = build_tree_from_index(&store, &index).unwrap();
        let object = store.read_object(&tree_hash).unwrap();
        match object {
            GitmeObject::Tree(t) => {
                assert_eq!(t.entries().len(), 1);
                assert_eq!(t.entries()[0].name, "file.txt");
                assert_eq!(t.entries()[0].hash, blob_hash);
            }
            _ => panic!("expected Tree"),
        }
    }

    #[test]
    fn build_tree_from_nested_index_creates_subtrees() {
        let store_dir = tempdir().unwrap();
        let store = ObjectStore::new(store_dir.path());

        let mut index = Index::new();
        let blob_a = store
            .write_object(&GitmeObject::Blob(Blob::new(b"a".to_vec())))
            .unwrap();
        let blob_b = store
            .write_object(&GitmeObject::Blob(Blob::new(b"b".to_vec())))
            .unwrap();
        index.stage(PathBuf::from("README.md"), blob_a);
        index.stage(PathBuf::from("src/main.rs"), blob_b);

        let root_hash = build_tree_from_index(&store, &index).unwrap();
        let root_object = store.read_object(&root_hash).unwrap();

        let root_tree = match root_object {
            GitmeObject::Tree(t) => t,
            _ => panic!("expected Tree"),
        };
        assert_eq!(root_tree.entries().len(), 2);

        let src_entry = root_tree.get("src").expect("src subtree must exist");
        assert_eq!(src_entry.mode, EntryMode::Directory);

        let src_object = store.read_object(&src_entry.hash).unwrap();
        match src_object {
            GitmeObject::Tree(t) => {
                assert_eq!(t.entries().len(), 1);
                assert_eq!(t.entries()[0].name, "main.rs");
                assert_eq!(t.entries()[0].hash, blob_b);
            }
            _ => panic!("expected Tree for src subdirectory"),
        }
    }

    #[test]
    fn flatten_tree_inverts_build_tree() {
        let store_dir = tempdir().unwrap();
        let store = ObjectStore::new(store_dir.path());

        let mut index = Index::new();
        let blob_a = store
            .write_object(&GitmeObject::Blob(Blob::new(b"a".to_vec())))
            .unwrap();
        let blob_b = store
            .write_object(&GitmeObject::Blob(Blob::new(b"b".to_vec())))
            .unwrap();
        index.stage(PathBuf::from("README.md"), blob_a);
        index.stage(PathBuf::from("src/main.rs"), blob_b);
        index.stage(PathBuf::from("src/lib.rs"), blob_a);

        let root_hash = build_tree_from_index(&store, &index).unwrap();
        let flattened = flatten_tree(&store, &root_hash, Path::new("")).unwrap();

        let expected: BTreeMap<PathBuf, ObjectHash> = index
            .entries()
            .iter()
            .map(|(p, h)| (p.clone(), *h))
            .collect();
        assert_eq!(flattened, expected);
    }
}
