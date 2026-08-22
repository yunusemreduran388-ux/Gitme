//! The staging index: a `BTreeMap<PathBuf, ObjectHash>` recording which
//! blob each staged path currently points to.
//!
//! `BTreeMap` (rather than `HashMap`) is a deliberate choice: it keeps
//! entries sorted by path automatically, which gives `status` and the
//! tree-builder in `commit` deterministic, already-sorted iteration for
//! free — no separate sort step, and no risk of `status` output reordering
//! between runs due to hash-map iteration order.
//!
//! Memory footprint per staged file is one `PathBuf` plus a 20-byte hash;
//! file *content* is never held here, only its address in the object
//! store.

use crate::error::{io_err, GitmeError, GitmeResult};
use crate::object::ObjectHash;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Index {
    entries: BTreeMap<PathBuf, ObjectHash>,
}

impl Index {
    pub fn new() -> Self {
        Index {
            entries: BTreeMap::new(),
        }
    }

    pub fn stage(&mut self, path: PathBuf, hash: ObjectHash) {
        self.entries.insert(path, hash);
    }

    pub fn unstage(&mut self, path: &Path) -> Option<ObjectHash> {
        self.entries.remove(path)
    }

    pub fn get(&self, path: &Path) -> Option<&ObjectHash> {
        self.entries.get(path)
    }

    pub fn entries(&self) -> &BTreeMap<PathBuf, ObjectHash> {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Serializes as one `<40-hex-hash> <path>\n` line per entry. Plain
    /// text trades a few bytes of size against trivial inspectability
    /// (`cat .gitme/index`) and forward-compatible parsing — no binary
    /// format versioning needed for a v0.1 tool.
    pub fn write_to(&self, path: &Path) -> GitmeResult<()> {
        let mut buf = String::new();
        for (file_path, hash) in &self.entries {
            let path_str = file_path.to_str().ok_or_else(|| {
                GitmeError::NonUtf8Path(file_path.clone())
            })?;
            buf.push_str(&format!("{} {}\n", hash.to_hex(), path_str));
        }
        std::fs::write(path, buf).map_err(io_err(path))
    }

    /// Loads the index from disk. A missing file is *not* an error — it
    /// simply means an empty staging area, which is the correct state
    /// immediately after `init` before anything has been staged.
    pub fn load_from(path: &Path) -> GitmeResult<Self> {
        if !path.exists() {
            return Ok(Index::new());
        }

        let content = std::fs::read_to_string(path).map_err(io_err(path))?;
        let mut entries = BTreeMap::new();

        for (line_no, line) in content.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let (hash_str, path_str) =
                line.split_once(' ')
                    .ok_or_else(|| GitmeError::IndexCorruption {
                        line: line_no + 1,
                        reason: "expected '<hash> <path>' format".to_string(),
                    })?;
            let hash = ObjectHash::from_hex(hash_str).map_err(|_| GitmeError::IndexCorruption {
                line: line_no + 1,
                reason: format!("invalid hash: '{}'", hash_str),
            })?;
            entries.insert(PathBuf::from(path_str), hash);
        }

        Ok(Index { entries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn dummy_hash(seed: u8) -> ObjectHash {
        ObjectHash::from_bytes([seed; 20])
    }

    #[test]
    fn stage_then_get_returns_hash() {
        let mut index = Index::new();
        index.stage(PathBuf::from("src/main.rs"), dummy_hash(1));
        assert_eq!(index.get(Path::new("src/main.rs")), Some(&dummy_hash(1)));
    }

    #[test]
    fn staging_same_path_twice_overwrites() {
        let mut index = Index::new();
        index.stage(PathBuf::from("file.txt"), dummy_hash(1));
        index.stage(PathBuf::from("file.txt"), dummy_hash(2));
        assert_eq!(index.len(), 1);
        assert_eq!(index.get(Path::new("file.txt")), Some(&dummy_hash(2)));
    }

    #[test]
    fn unstage_removes_entry() {
        let mut index = Index::new();
        index.stage(PathBuf::from("file.txt"), dummy_hash(1));
        let removed = index.unstage(Path::new("file.txt"));
        assert_eq!(removed, Some(dummy_hash(1)));
        assert!(index.is_empty());
    }

    #[test]
    fn entries_iterate_in_sorted_path_order() {
        let mut index = Index::new();
        index.stage(PathBuf::from("zeta.txt"), dummy_hash(1));
        index.stage(PathBuf::from("alpha.txt"), dummy_hash(2));
        index.stage(PathBuf::from("mid.txt"), dummy_hash(3));

        let paths: Vec<&PathBuf> = index.entries().keys().collect();
        assert_eq!(
            paths,
            vec![
                &PathBuf::from("alpha.txt"),
                &PathBuf::from("mid.txt"),
                &PathBuf::from("zeta.txt"),
            ]
        );
    }

    #[test]
    fn roundtrips_through_disk() {
        let dir = tempdir().unwrap();
        let index_path = dir.path().join("index");

        let mut index = Index::new();
        index.stage(PathBuf::from("src/main.rs"), dummy_hash(0xaa));
        index.stage(PathBuf::from("README.md"), dummy_hash(0xbb));
        index.write_to(&index_path).unwrap();

        let loaded = Index::load_from(&index_path).unwrap();
        assert_eq!(loaded, index);
    }

    #[test]
    fn missing_index_file_loads_as_empty() {
        let dir = tempdir().unwrap();
        let index_path = dir.path().join("does-not-exist");
        let loaded = Index::load_from(&index_path).unwrap();
        assert!(loaded.is_empty());
    }

    #[test]
    fn load_rejects_corrupted_line() {
        let dir = tempdir().unwrap();
        let index_path = dir.path().join("index");
        std::fs::write(&index_path, "not-a-valid-line-at-all\n").unwrap();

        let result = Index::load_from(&index_path);
        assert!(matches!(result, Err(GitmeError::IndexCorruption { .. })));
    }

    #[test]
    fn load_rejects_invalid_hash_in_line() {
        let dir = tempdir().unwrap();
        let index_path = dir.path().join("index");
        std::fs::write(&index_path, "not-a-hash path/to/file\n").unwrap();

        let result = Index::load_from(&index_path);
        assert!(matches!(result, Err(GitmeError::IndexCorruption { .. })));
    }

    #[test]
    fn blank_lines_are_skipped_on_load() {
        let dir = tempdir().unwrap();
        let index_path = dir.path().join("index");
        let hash = dummy_hash(1).to_hex();
        std::fs::write(&index_path, format!("\n{} file.txt\n\n", hash)).unwrap();

        let loaded = Index::load_from(&index_path).unwrap();
        assert_eq!(loaded.len(), 1);
    }
}
