//! `Tree`: one directory level, as a sorted list of named entries pointing
//! at either `Blob`s (files) or other `Tree`s (subdirectories).
//!
//! Sorting by name is not cosmetic — it's what makes tree serialization
//! deterministic. Two directories with identical contents (same files, same
//! bytes, same subdirectory structure) must serialize to identical bytes
//! and therefore hash identically; if entry order depended on insertion
//! order instead of name, the same directory could hash differently
//! depending on the order `add` happened to visit files in, breaking
//! content-addressability at the tree level.

use crate::error::{GitmeError, GitmeResult};
use crate::object::ObjectHash;
use std::cmp::Ordering;

/// Simplified permission mode, mirroring Git's own mode set closely enough
/// to be familiar, without attempting to model every POSIX bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryMode {
    RegularFile, // 100644
    Executable,  // 100755
    Directory,   // 040000 (points to another Tree object)
}

impl EntryMode {
    fn as_octal_str(&self) -> &'static str {
        match self {
            EntryMode::RegularFile => "100644",
            EntryMode::Executable => "100755",
            EntryMode::Directory => "040000",
        }
    }

    fn from_octal_str(s: &str) -> GitmeResult<Self> {
        match s {
            "100644" => Ok(EntryMode::RegularFile),
            "100755" => Ok(EntryMode::Executable),
            "040000" => Ok(EntryMode::Directory),
            other => Err(GitmeError::MalformedObject(format!(
                "unknown tree entry mode: '{}'",
                other
            ))),
        }
    }

    /// Derives the mode from a file's Unix permission bits. On non-Unix
    /// targets the executable bit isn't meaningful, so everything is
    /// treated as a regular file — a conservative default rather than a
    /// guess.
    #[cfg(unix)]
    pub fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let mode_bits = metadata.permissions().mode();
        if mode_bits & 0o111 != 0 {
            EntryMode::Executable
        } else {
            EntryMode::RegularFile
        }
    }

    #[cfg(not(unix))]
    pub fn from_metadata(_metadata: &std::fs::Metadata) -> Self {
        EntryMode::RegularFile
    }
}

/// One named entry in a `Tree`.
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub mode: EntryMode,
    pub name: String,
    pub hash: ObjectHash,
}

impl PartialEq for TreeEntry {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl Eq for TreeEntry {}
impl PartialOrd for TreeEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TreeEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.name.cmp(&other.name)
    }
}

/// A flat, name-sorted list of entries representing one directory level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree {
    entries: Vec<TreeEntry>,
}

impl Tree {
    pub fn new() -> Self {
        Tree {
            entries: Vec::new(),
        }
    }

    /// Inserts an entry, keeping `entries` sorted by name at all times via
    /// binary search. An existing entry with the same name is replaced —
    /// this is what lets a tree be rebuilt incrementally (e.g. re-adding a
    /// modified file) without needing to filter duplicates separately.
    pub fn add_entry(&mut self, entry: TreeEntry) {
        match self.entries.binary_search_by(|e| e.name.cmp(&entry.name)) {
            Ok(idx) => self.entries[idx] = entry,
            Err(idx) => self.entries.insert(idx, entry),
        }
    }

    pub fn entries(&self) -> &[TreeEntry] {
        &self.entries
    }

    pub fn get(&self, name: &str) -> Option<&TreeEntry> {
        self.entries
            .binary_search_by(|e| e.name.as_str().cmp(name))
            .ok()
            .map(|idx| &self.entries[idx])
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Serializes as back-to-back `<mode> <name>\0<20-raw-hash-bytes>`
    /// records. The hash is stored as raw bytes rather than hex text —
    /// half the size for the same information, which matters because tree
    /// objects are the most repetitive object kind in the store (one per
    /// directory per commit).
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for entry in &self.entries {
            out.extend_from_slice(entry.mode.as_octal_str().as_bytes());
            out.push(b' ');
            out.extend_from_slice(entry.name.as_bytes());
            out.push(0);
            out.extend_from_slice(entry.hash.as_bytes());
        }
        out
    }

    pub fn deserialize(body: &[u8]) -> GitmeResult<Self> {
        let mut entries = Vec::new();
        let mut cursor = 0usize;

        while cursor < body.len() {
            let space_pos = body[cursor..]
                .iter()
                .position(|&b| b == b' ')
                .ok_or_else(|| {
                    GitmeError::MalformedObject("tree entry missing mode separator".into())
                })?
                + cursor;
            let mode_str = std::str::from_utf8(&body[cursor..space_pos]).map_err(|_| {
                GitmeError::MalformedObject("tree entry mode is not valid UTF-8".into())
            })?;
            let mode = EntryMode::from_octal_str(mode_str)?;

            let nul_pos = body[space_pos + 1..]
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| {
                    GitmeError::MalformedObject("tree entry missing name terminator".into())
                })?
                + space_pos
                + 1;
            let name = std::str::from_utf8(&body[space_pos + 1..nul_pos])
                .map_err(|_| {
                    GitmeError::MalformedObject("tree entry name is not valid UTF-8".into())
                })?
                .to_string();

            let hash_start = nul_pos + 1;
            let hash_end = hash_start + 20;
            if hash_end > body.len() {
                return Err(GitmeError::MalformedObject(
                    "tree entry hash truncated".into(),
                ));
            }
            let mut hash_bytes = [0u8; 20];
            hash_bytes.copy_from_slice(&body[hash_start..hash_end]);

            entries.push(TreeEntry {
                mode,
                name,
                hash: ObjectHash::from_bytes(hash_bytes),
            });

            cursor = hash_end;
        }

        // Defensive re-sort: guarantees the invariant holds even if this
        // buffer originated somewhere other than `Tree::serialize` (e.g. a
        // future remote sync path receiving objects from a peer).
        entries.sort();

        Ok(Tree { entries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_hash(seed: u8) -> ObjectHash {
        ObjectHash::from_bytes([seed; 20])
    }

    #[test]
    fn add_entry_keeps_sorted_order() {
        let mut tree = Tree::new();
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name: "zeta.txt".into(),
            hash: dummy_hash(1),
        });
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name: "alpha.txt".into(),
            hash: dummy_hash(2),
        });
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name: "mid.txt".into(),
            hash: dummy_hash(3),
        });

        let names: Vec<&str> = tree.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha.txt", "mid.txt", "zeta.txt"]);
    }

    #[test]
    fn add_entry_replaces_same_name() {
        let mut tree = Tree::new();
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name: "file.txt".into(),
            hash: dummy_hash(1),
        });
        tree.add_entry(TreeEntry {
            mode: EntryMode::Executable,
            name: "file.txt".into(),
            hash: dummy_hash(2),
        });

        assert_eq!(tree.entries().len(), 1);
        assert_eq!(tree.entries()[0].hash, dummy_hash(2));
        assert_eq!(tree.entries()[0].mode, EntryMode::Executable);
    }

    #[test]
    fn tree_roundtrips_through_serialize_deserialize() {
        let mut tree = Tree::new();
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name: "readme.md".into(),
            hash: dummy_hash(0xaa),
        });
        tree.add_entry(TreeEntry {
            mode: EntryMode::Directory,
            name: "src".into(),
            hash: dummy_hash(0xbb),
        });
        tree.add_entry(TreeEntry {
            mode: EntryMode::Executable,
            name: "build.sh".into(),
            hash: dummy_hash(0xcc),
        });

        let serialized = tree.serialize();
        let deserialized = Tree::deserialize(&serialized).unwrap();
        assert_eq!(tree, deserialized);
    }

    #[test]
    fn empty_tree_roundtrips() {
        let tree = Tree::new();
        let serialized = tree.serialize();
        assert!(serialized.is_empty());
        let deserialized = Tree::deserialize(&serialized).unwrap();
        assert!(deserialized.is_empty());
    }

    #[test]
    fn get_finds_entry_by_name() {
        let mut tree = Tree::new();
        tree.add_entry(TreeEntry {
            mode: EntryMode::RegularFile,
            name: "target.txt".into(),
            hash: dummy_hash(0x42),
        });
        let found = tree.get("target.txt").expect("entry must be found");
        assert_eq!(found.hash, dummy_hash(0x42));
        assert!(tree.get("missing.txt").is_none());
    }

    #[test]
    fn deserialize_rejects_truncated_hash() {
        // "100644 a\0" followed by only 3 bytes instead of the required 20.
        let mut malformed = Vec::new();
        malformed.extend_from_slice(b"100644 a\0");
        malformed.extend_from_slice(&[1, 2, 3]);
        let result = Tree::deserialize(&malformed);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }

    #[test]
    fn deserialize_rejects_unknown_mode() {
        let mut malformed = Vec::new();
        malformed.extend_from_slice(b"999999 a\0");
        malformed.extend_from_slice(&[0u8; 20]);
        let result = Tree::deserialize(&malformed);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }
}
