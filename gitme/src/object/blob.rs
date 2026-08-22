//! `Blob`: raw file content, uninterpreted.
//!
//! A blob carries no filename, path, or permission mode — that metadata
//! belongs to whichever `TreeEntry` references it. This separation is what
//! lets identical file content across different paths (or different
//! commits) share a single stored object instead of being duplicated.

use crate::error::GitmeResult;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub content: Vec<u8>,
}

impl Blob {
    pub fn new(content: Vec<u8>) -> Self {
        Blob { content }
    }

    pub fn serialize(&self) -> Vec<u8> {
        self.content.clone()
    }

    /// A blob body is opaque bytes, so deserialization cannot fail on its
    /// own terms. `GitmeResult` is kept as the return type anyway so
    /// `Blob::deserialize`, `Tree::deserialize`, and `Commit::deserialize`
    /// share one call signature — that uniformity is what lets
    /// `GitmeObject::decode` dispatch to all three with a plain `match`
    /// instead of type-specific handling per arm.
    pub fn deserialize(body: &[u8]) -> GitmeResult<Self> {
        Ok(Blob {
            content: body.to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_blob_roundtrips() {
        let blob = Blob::new(Vec::new());
        let serialized = blob.serialize();
        let deserialized = Blob::deserialize(&serialized).unwrap();
        assert_eq!(blob, deserialized);
    }

    #[test]
    fn binary_content_roundtrips() {
        let content = vec![0u8, 255, 128, 1, 2, 3, 0, 0, 254];
        let blob = Blob::new(content.clone());
        let deserialized = Blob::deserialize(&blob.serialize()).unwrap();
        assert_eq!(deserialized.content, content);
    }
}
