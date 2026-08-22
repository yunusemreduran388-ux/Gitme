//! `ObjectStore`: owns `.gitme/objects` and performs the
//! encode -> hash -> zlib-compress -> write pipeline (and its inverse on
//! read).
//!
//! Every write is content-addressed, so the same content always resolves
//! to the same path and writes are naturally idempotent — storing an
//! object that's already present is a cheap existence check, not a
//! duplicate write.

use crate::error::{io_err, GitmeError, GitmeResult};
use crate::object::{GitmeObject, ObjectHash};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub struct ObjectStore {
    objects_dir: PathBuf,
}

impl ObjectStore {
    /// `gitme_dir` is the `.gitme` directory itself; the store manages the
    /// `objects` subdirectory beneath it.
    pub fn new(gitme_dir: impl AsRef<Path>) -> Self {
        ObjectStore {
            objects_dir: gitme_dir.as_ref().join("objects"),
        }
    }

    /// Resolves the sharded on-disk path for a hash:
    /// `.gitme/objects/<first_2_chars>/<remaining_38_chars>`.
    fn path_for_hash(&self, hash: &ObjectHash) -> PathBuf {
        let (shard, rest) = hash.to_path_parts();
        self.objects_dir.join(shard).join(rest)
    }

    /// Writes an object to the store, returning its hash so callers (e.g.
    /// `Tree`/`Commit` builders assembling parent-to-child references) can
    /// immediately reference it by address.
    pub fn write_object(&self, object: &GitmeObject) -> GitmeResult<ObjectHash> {
        let encoded = object.encode();
        let hash = object.hash();
        let dest_path = self.path_for_hash(&hash);

        // Content-addressing means identical content always lands at the
        // same path; if it's already there, the write is a no-op.
        if dest_path.exists() {
            return Ok(hash);
        }

        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent).map_err(io_err(parent))?;
        }

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&encoded)
            .map_err(|e| GitmeError::Compression(e.to_string()))?;
        let compressed = encoder
            .finish()
            .map_err(|e| GitmeError::Compression(e.to_string()))?;

        // Write to a sibling temp file, then rename into place. `rename`
        // within the same filesystem is atomic, so a concurrent reader can
        // never observe a partially-written object — it sees either the old
        // state (nothing) or the new state (the complete file), never a
        // half-written one.
        let tmp_path = dest_path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp_path, &compressed).map_err(io_err(&tmp_path))?;
        std::fs::rename(&tmp_path, &dest_path).map_err(io_err(&dest_path))?;

        Ok(hash)
    }

    /// Reads and fully decodes an object by hash.
    pub fn read_object(&self, hash: &ObjectHash) -> GitmeResult<GitmeObject> {
        let path = self.path_for_hash(hash);
        if !path.exists() {
            return Err(GitmeError::ObjectNotFound(hash.to_hex()));
        }

        let compressed = std::fs::read(&path).map_err(io_err(&path))?;
        let mut decoder = ZlibDecoder::new(&compressed[..]);
        let mut raw = Vec::new();
        decoder
            .read_to_end(&mut raw)
            .map_err(|e| GitmeError::Compression(e.to_string()))?;

        GitmeObject::decode(&raw)
    }

    pub fn exists(&self, hash: &ObjectHash) -> bool {
        self.path_for_hash(hash).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::Blob;
    use tempfile::tempdir;

    #[test]
    fn write_then_read_roundtrips() {
        let dir = tempdir().unwrap();
        let store = ObjectStore::new(dir.path());

        let obj = GitmeObject::Blob(Blob::new(b"hello store".to_vec()));
        let hash = store.write_object(&obj).unwrap();

        assert!(store.exists(&hash));

        let read_back = store.read_object(&hash).unwrap();
        match read_back {
            GitmeObject::Blob(b) => assert_eq!(b.content, b"hello store"),
            _ => panic!("expected Blob"),
        }
    }

    #[test]
    fn write_is_idempotent_for_identical_content() {
        let dir = tempdir().unwrap();
        let store = ObjectStore::new(dir.path());

        let obj_a = GitmeObject::Blob(Blob::new(b"same".to_vec()));
        let obj_b = GitmeObject::Blob(Blob::new(b"same".to_vec()));

        let hash_a = store.write_object(&obj_a).unwrap();
        let hash_b = store.write_object(&obj_b).unwrap();

        assert_eq!(hash_a, hash_b);
    }

    #[test]
    fn read_missing_object_returns_not_found() {
        let dir = tempdir().unwrap();
        let store = ObjectStore::new(dir.path());

        let fake_hash = ObjectHash::from_hex("0000000000000000000000000000000000000000").unwrap();
        let result = store.read_object(&fake_hash);
        assert!(matches!(result, Err(GitmeError::ObjectNotFound(_))));
    }

    #[test]
    fn objects_are_sharded_by_hash_prefix() {
        let dir = tempdir().unwrap();
        let store = ObjectStore::new(dir.path());

        let obj = GitmeObject::Blob(Blob::new(b"shard test".to_vec()));
        let hash = store.write_object(&obj).unwrap();
        let (shard, rest) = hash.to_path_parts();

        let expected_path = dir.path().join("objects").join(&shard).join(&rest);
        assert!(expected_path.exists());
    }

    #[test]
    fn stored_bytes_are_actually_compressed() {
        let dir = tempdir().unwrap();
        let store = ObjectStore::new(dir.path());

        // Highly repetitive content compresses well; if the on-disk bytes
        // were the same size as the raw encoding, compression wouldn't be
        // happening at all.
        let repetitive = vec![b'a'; 10_000];
        let obj = GitmeObject::Blob(Blob::new(repetitive));
        let raw_len = obj.encode().len();

        let hash = store.write_object(&obj).unwrap();
        let (shard, rest) = hash.to_path_parts();
        let on_disk_len = std::fs::metadata(dir.path().join("objects").join(shard).join(rest))
            .unwrap()
            .len() as usize;

        assert!(
            on_disk_len < raw_len,
            "compressed size ({}) should be smaller than raw size ({})",
            on_disk_len,
            raw_len
        );
    }
}
