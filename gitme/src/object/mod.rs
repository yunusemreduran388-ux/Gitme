//! The content-addressable object model: `Blob`, `Tree`, and `Commit` nodes
//! in gitme's DAG, unified under `GitmeObject`.
//!
//! On-disk encoding for every object is `<type> <size>\0<content>` — the
//! same convention Git itself uses — which is hashed with SHA-1 to produce
//! the object's address and then zlib-compressed for storage. Keeping
//! `encode`/`hash`/`decode` here (rather than scattered per-type) means
//! there is exactly one place that defines "what bytes get hashed," which
//! matters a great deal for a content-addressable store: any drift between
//! how an object is encoded for hashing versus how it's encoded for storage
//! would silently corrupt the address space.

pub mod blob;
pub mod commit;
pub mod tree;

pub use blob::Blob;
pub use commit::Commit;
pub use tree::{EntryMode, Tree, TreeEntry};

use crate::error::{GitmeError, GitmeResult};
use sha1::{Digest, Sha1};
use std::fmt;

/// The SHA-1 hash of an object, stored as a fixed-size byte array rather
/// than a `String`. This buys three things: hash comparisons are a 20-byte
/// memcmp instead of a 40-byte string compare, `Copy` avoids allocation
/// entirely at call sites that pass hashes around, and the type itself is a
/// proof that the value is exactly 20 bytes — invalid lengths are rejected
/// once, at construction, rather than needing validation at every use site.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectHash([u8; 20]);

impl ObjectHash {
    pub fn from_bytes(bytes: [u8; 20]) -> Self {
        ObjectHash(bytes)
    }

    /// Parses a 40-character hex string into an `ObjectHash`.
    pub fn from_hex(hex: &str) -> GitmeResult<Self> {
        let hex = hex.trim();
        if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(GitmeError::InvalidHash(hex.to_string()));
        }
        let mut bytes = [0u8; 20];
        for i in 0..20 {
            let byte_str = &hex[i * 2..i * 2 + 2];
            // Length and hex-digit-ness were already validated above, so
            // this parse cannot fail; `expect` documents that invariant
            // instead of threading a redundant error path through it.
            bytes[i] = u8::from_str_radix(byte_str, 16)
                .expect("pre-validated hex digit pair failed to parse");
        }
        Ok(ObjectHash(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    /// Splits the hash into (first_2_chars, remaining_38_chars) for the
    /// object store's sharded directory layout:
    /// `.gitme/objects/<first_2_chars>/<remaining_hash>`.
    /// Sharding by the first byte keeps any single objects directory from
    /// accumulating an unbounded flat file count as the repository grows.
    pub fn to_path_parts(&self) -> (String, String) {
        let hex = self.to_hex();
        (hex[0..2].to_string(), hex[2..].to_string())
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{:02x}", b)).collect()
    }

    /// True if `hex` looks like a full 40-character SHA-1 hex string.
    /// Used by `log`/`status` to distinguish a full hash from a path when
    /// scanning free-form input, without needing a full `from_hex` parse.
    pub fn looks_like_hex(hex: &str) -> bool {
        hex.len() == 40 && hex.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

impl fmt::Display for ObjectHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_hex())
    }
}

impl fmt::Debug for ObjectHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectHash({})", self.to_hex())
    }
}

/// The three DAG node types gitme understands. This enum is a closed set by
/// design: the object model is fixed and known at compile time, so a `match`
/// over `GitmeObject` is exhaustive and the compiler — not a runtime
/// registry — enforces that every code path handles all three kinds.
#[derive(Debug, Clone)]
pub enum GitmeObject {
    Blob(Blob),
    Tree(Tree),
    Commit(Commit),
}

impl GitmeObject {
    /// The type tag used in the `<type> <size>\0<content>` header.
    pub fn type_tag(&self) -> &'static str {
        match self {
            GitmeObject::Blob(_) => "blob",
            GitmeObject::Tree(_) => "tree",
            GitmeObject::Commit(_) => "commit",
        }
    }

    /// Serializes the object body (everything after the header).
    fn body_bytes(&self) -> Vec<u8> {
        match self {
            GitmeObject::Blob(b) => b.serialize(),
            GitmeObject::Tree(t) => t.serialize(),
            GitmeObject::Commit(c) => c.serialize(),
        }
    }

    /// Produces the full `<type> <size>\0<content>` byte representation.
    /// This exact sequence is both what gets hashed (`hash`) and what gets
    /// zlib-compressed for storage (`ObjectStore::write_object`) — the two
    /// must always agree, which is why both live behind this one method.
    pub fn encode(&self) -> Vec<u8> {
        let body = self.body_bytes();
        let header = format!("{} {}\0", self.type_tag(), body.len());
        let mut out = Vec::with_capacity(header.len() + body.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Computes the content-addressable hash: SHA-1 over the full encoded
    /// representation (header + body). Two objects with identical type and
    /// content always produce the same hash, which is the whole point of a
    /// content-addressable store: deduplication and integrity checking both
    /// fall out of this for free.
    pub fn hash(&self) -> ObjectHash {
        let encoded = self.encode();
        let mut hasher = Sha1::new();
        hasher.update(&encoded);
        let digest = hasher.finalize();
        let mut bytes = [0u8; 20];
        bytes.copy_from_slice(&digest);
        ObjectHash::from_bytes(bytes)
    }

    /// Parses a raw, decompressed byte buffer back into a `GitmeObject`.
    /// Splits on the header's NUL terminator, cross-checks the declared
    /// size against the actual body length (catching truncation or
    /// corruption early), then dispatches to the matching type's parser.
    pub fn decode(raw: &[u8]) -> GitmeResult<Self> {
        let nul_pos = raw
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| GitmeError::MalformedObject("missing NUL header terminator".into()))?;

        let header = std::str::from_utf8(&raw[..nul_pos])
            .map_err(|_| GitmeError::MalformedObject("header is not valid UTF-8".into()))?;

        let mut parts = header.splitn(2, ' ');
        let type_tag = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| GitmeError::MalformedObject("missing type tag".into()))?;
        let size_str = parts
            .next()
            .ok_or_else(|| GitmeError::MalformedObject("missing size field".into()))?;
        let declared_size: usize = size_str
            .parse()
            .map_err(|_| GitmeError::MalformedObject(format!("invalid size field: '{}'", size_str)))?;

        let body = &raw[nul_pos + 1..];
        if body.len() != declared_size {
            return Err(GitmeError::MalformedObject(format!(
                "size mismatch: header declares {} bytes, body has {} bytes",
                declared_size,
                body.len()
            )));
        }

        match type_tag {
            "blob" => Ok(GitmeObject::Blob(Blob::deserialize(body)?)),
            "tree" => Ok(GitmeObject::Tree(Tree::deserialize(body)?)),
            "commit" => Ok(GitmeObject::Commit(Commit::deserialize(body)?)),
            other => Err(GitmeError::MalformedObject(format!(
                "unknown object type tag: '{}'",
                other
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_roundtrip_through_hex() {
        let bytes: [u8; 20] = [
            0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a,
            0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10,
        ];
        let hash = ObjectHash::from_bytes(bytes);
        let hex = hash.to_hex();
        assert_eq!(hex.len(), 40);
        let parsed = ObjectHash::from_hex(&hex).expect("valid hex must parse");
        assert_eq!(parsed, hash);
    }

    #[test]
    fn from_hex_rejects_wrong_length() {
        assert!(ObjectHash::from_hex("deadbeef").is_err());
        assert!(ObjectHash::from_hex(&"a".repeat(41)).is_err());
    }

    #[test]
    fn from_hex_rejects_non_hex_characters() {
        assert!(ObjectHash::from_hex(&"z".repeat(40)).is_err());
    }

    #[test]
    fn path_parts_split_correctly() {
        let hash = ObjectHash::from_hex("da39a3ee5e6b4b0d3255bfef95601890afd80709").unwrap();
        let (shard, rest) = hash.to_path_parts();
        assert_eq!(shard, "da");
        assert_eq!(rest, "39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(shard.len(), 2);
        assert_eq!(rest.len(), 38);
    }

    #[test]
    fn blob_encode_matches_git_object_format() {
        // "blob 0\0" is the well-known encoding for an empty blob, and its
        // SHA-1 (e5...) is a widely-cited constant in Git internals docs —
        // reproducing it here is a cheap cross-check that our header format
        // exactly matches the `<type> <size>\0<content>` convention.
        let blob = Blob::new(Vec::new());
        let obj = GitmeObject::Blob(blob);
        assert_eq!(obj.encode(), b"blob 0\0".to_vec());
        assert_eq!(obj.hash().to_hex(), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
    }

    #[test]
    fn decode_rejects_size_mismatch() {
        let raw = b"blob 100\0short";
        let result = GitmeObject::decode(raw);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }

    #[test]
    fn decode_rejects_missing_nul() {
        let raw = b"blob 5 nonulhere";
        let result = GitmeObject::decode(raw);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }

    #[test]
    fn decode_rejects_unknown_type_tag() {
        let raw = b"widget 0\0";
        let result = GitmeObject::decode(raw);
        assert!(matches!(result, Err(GitmeError::MalformedObject(_))));
    }

    #[test]
    fn blob_roundtrips_through_encode_decode() {
        let original = GitmeObject::Blob(Blob::new(b"hello, gitme".to_vec()));
        let encoded = original.encode();
        let decoded = GitmeObject::decode(&encoded).expect("must decode");
        match decoded {
            GitmeObject::Blob(b) => assert_eq!(b.content, b"hello, gitme"),
            _ => panic!("expected Blob variant"),
        }
    }

    #[test]
    fn identical_content_produces_identical_hash() {
        let a = GitmeObject::Blob(Blob::new(b"same content".to_vec()));
        let b = GitmeObject::Blob(Blob::new(b"same content".to_vec()));
        assert_eq!(a.hash(), b.hash());
    }

    #[test]
    fn different_content_produces_different_hash() {
        let a = GitmeObject::Blob(Blob::new(b"content A".to_vec()));
        let b = GitmeObject::Blob(Blob::new(b"content B".to_vec()));
        assert_ne!(a.hash(), b.hash());
    }
}
