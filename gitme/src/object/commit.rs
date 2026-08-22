//! `Commit`: a DAG node pointing to exactly one `Tree` (a complete snapshot)
//! and zero or more parent commits.
//!
//! Zero parents means a root commit; more than one parent means a merge
//! commit. The data model supports merges even though this crate's CLI
//! surface doesn't yet expose a `merge` subcommand — the `Vec<ObjectHash>`
//! shape costs nothing extra for the single-parent case and means adding
//! `merge` later is a CLI-layer change, not an object-model change.

use crate::error::{GitmeError, GitmeResult};
use crate::object::ObjectHash;
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub tree: ObjectHash,
    pub parents: Vec<ObjectHash>,
    pub author: String,
    pub timestamp: DateTime<Utc>,
    pub message: String,
}

impl Commit {
    pub fn new(
        tree: ObjectHash,
        parents: Vec<ObjectHash>,
        author: String,
        message: String,
    ) -> Self {
        Commit {
            tree,
            parents,
            author,
            timestamp: Utc::now(),
            message,
        }
    }

    /// Serializes as `key value` header lines (`tree`, one `parent` line per
    /// parent, `author`, `timestamp`), a blank separator line, then the
    /// free-form commit message. This mirrors Git's own commit format,
    /// which keeps the object human-readable via `zlib -d` + `less` during
    /// debugging, and makes the parser below a simple line-oriented scan
    /// rather than a real grammar.
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(&format!("tree {}\n", self.tree.to_hex()));
        for parent in &self.parents {
            out.push_str(&format!("parent {}\n", parent.to_hex()));
        }
        out.push_str(&format!("author {}\n", self.author));
        // RFC 3339 with a fixed UTC offset is unambiguous across machine
        // locales and trivially re-parseable, unlike a locale-formatted
        // timestamp.
        out.push_str(&format!("timestamp {}\n", self.timestamp.to_rfc3339()));
        out.push('\n');
        out.push_str(&self.message);
        out.into_bytes()
    }

    pub fn deserialize(body: &[u8]) -> GitmeResult<Self> {
        let text = std::str::from_utf8(body)
            .map_err(|_| GitmeError::MalformedObject("commit body is not valid UTF-8".into()))?;

        let mut tree: Option<ObjectHash> = None;
        let mut parents = Vec::new();
        let mut author: Option<String> = None;
        let mut timestamp: Option<DateTime<Utc>> = None;

        let mut lines = text.lines();
        for line in lines.by_ref() {
            if line.is_empty() {
                break; // blank line separates headers from the message body
            }
            let (key, value) = line.split_once(' ').ok_or_else(|| {
                GitmeError::MalformedObject(format!("malformed commit header line: '{}'", line))
            })?;
            match key {
                "tree" => tree = Some(ObjectHash::from_hex(value)?),
                "parent" => parents.push(ObjectHash::from_hex(value)?),
                "author" => author = Some(value.to_string()),
                "timestamp" => {
                    timestamp = Some(
                        DateTime::parse_from_rfc3339(value)
                            .map_err(|e| {
                                GitmeError::MalformedObject(format!(
                                    "invalid commit timestamp '{}': {}",
                                    value, e
                                ))
                            })?
                            .with_timezone(&Utc),
                    )
                }
                other => {
                    return Err(GitmeError::MalformedObject(format!(
                        "unknown commit header field: '{}'",
                        other
                    )))
                }
            }
        }

        // Whatever remains after the blank-line separator is the message,
        // rejoined with '\n' since `Lines` strips the terminators.
        let message = lines.collect::<Vec<_>>().join("\n");

        Ok(Commit {
            tree: tree.ok_or_else(|| {
                GitmeError::MalformedObject("commit is missing required 'tree' header".into())
            })?,
            parents,
            author: author.ok_or_else(|| {
                GitmeError::MalformedObject("commit is missing required 'author' header".into())
            })?,
            timestamp: timestamp.ok_or_else(|| {
                GitmeError::MalformedObject("commit is missing required 'timestamp' header".into())
            })?,
            message,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_hash(seed: u8) -> ObjectHash {
        ObjectHash::from_bytes([seed; 20])
    }

    #[test]
    fn root_commit_roundtrips() {
        let commit = Commit::new(
            dummy_hash(1),
            Vec::new(),
            "Ada Lovelace <ada@example.com>".to_string(),
            "Initial commit".to_string(),
        );
        let serialized = commit.serialize();
        let deserialized = Commit::deserialize(&serialized).unwrap();
        assert_eq!(commit, deserialized);
        assert!(deserialized.parents.is_empty());
    }

    #[test]
    fn merge_commit_preserves_multiple_parents() {
        let commit = Commit::new(
            dummy_hash(1),
            vec![dummy_hash(2), dummy_hash(3)],
            "Author <a@example.com>".to_string(),
            "Merge branch 'feature'".to_string(),
        );
        let deserialized = Commit::deserialize(&commit.serialize()).unwrap();
        assert_eq!(deserialized.parents.len(), 2);
        assert_eq!(deserialized.parents[0], dummy_hash(2));
        assert_eq!(deserialized.parents[1], dummy_hash(3));
    }

    #[test]
    fn multiline_message_is_preserved() {
        let commit = Commit::new(
            dummy_hash(1),
            Vec::new(),
            "Author <a@example.com>".to_string(),
            "Summary line\n\nBody paragraph explaining the change\nin more detail.".to_string(),
        );
        let deserialized = Commit::deserialize(&commit.serialize()).unwrap();
        assert_eq!(deserialized.message, commit.message);
    }

    #[test]
    fn empty_message_roundtrips() {
        let commit = Commit::new(
            dummy_hash(1),
            Vec::new(),
            "Author <a@example.com>".to_string(),
            String::new(),
        );
        let deserialized = Commit::deserialize(&commit.serialize()).unwrap();
        assert_eq!(deserialized.message, "");
    }

    #[test]
    fn deserialize_rejects_missing_tree_header() {
        let body = b"author Someone\ntimestamp 2024-01-01T00:00:00Z\n\nmsg";
        let result = Commit::deserialize(body);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }

    #[test]
    fn deserialize_rejects_unknown_header() {
        let body = b"tree 0000000000000000000000000000000000000000\nbogus value\nauthor a\ntimestamp 2024-01-01T00:00:00Z\n\nmsg";
        let result = Commit::deserialize(body);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }
}
