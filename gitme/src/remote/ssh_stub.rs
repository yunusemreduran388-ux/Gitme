//! `SshTransport`: the intended `ssh2`-backed implementation of
//! `RemoteTransport`, for pushing/pulling raw objects to a home-server peer
//! over SSH.
//!
//! This module is split into two halves by `#[cfg(feature = "remote-ssh")]`:
//!
//! - **Without** the `remote-ssh` feature (the default), `SshTransport` is a
//!   plain data holder. It exists and type-checks so the rest of the crate
//!   — CLI argument parsing, config file handling — can reference the type
//!   unconditionally, but every trait method returns `GitmeError::RemoteError`
//!   explaining that the feature isn't compiled in. This is what makes
//!   `cargo build` and `cargo test` succeed out of the box without requiring
//!   a system libssh2/OpenSSL install.
//! - **With** `--features remote-ssh`, the real `ssh2`-backed methods
//!   compile in and the stub becomes a working (if minimal) transport.
//!
//! The wire protocol implemented here is intentionally simple and specific
//! to gitme, layered directly over an SSH session's exec channels rather
//! than a general-purpose RPC framework:
//!
//! - `push_objects` runs a remote command (`gitme-remote-receive
//!   <repo_path>`) and streams each object as
//!   `<40-hex-hash>\n<8-byte-big-endian-length>\n<compressed-bytes>` — the
//!   remote is expected to run the equivalent of `ObjectStore::write_object`
//!   on each one.
//! - `pull_objects` runs `gitme-remote-send <repo_path> <hash>...` and reads
//!   back the same framed format.
//! - `list_remote_hashes` runs `gitme-remote-list <repo_path>` and reads a
//!   newline-delimited list of 40-character hex hashes.
//!
//! These remote-side commands (`gitme-remote-receive`/`-send`/`-list`) are
//! *not* implemented in this crate — they describe the counterpart daemon
//! or script gitme expects to find in the SSH user's `PATH` on the home
//! server. That daemon is out of scope for this design; this file defines
//! only the client-side transport contract.

use crate::error::GitmeResult;
use crate::object::ObjectHash;

/// Connection parameters for an SSH-based remote. Constructed from a
/// `ssh://user@host/path/to/repo`-style URL, as written by the
/// `set_remote` gitmescript instruction into `.gitme/config`.
///
/// `Clone` and a derived `Debug` are only available in the default
/// (no `remote-ssh`) build, where `session` doesn't exist. Once a real
/// `ssh2::Session` is present it holds a live socket, so cloning it would
/// silently duplicate a connection handle rather than the value semantics
/// `derive(Clone)` implies — see the manual `Debug` impl below for the
/// `remote-ssh` build, which is the feature-gated counterpart to this
/// derive.
#[cfg_attr(not(feature = "remote-ssh"), derive(Debug, Clone))]
pub struct SshTransport {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub remote_repo_path: String,
    #[cfg(feature = "remote-ssh")]
    session: Option<ssh2::Session>,
}

/// Manual `Debug` for the `remote-ssh` build: `ssh2::Session` implements
/// neither `Debug` nor `Clone`, so the connection parameters are shown and
/// the session is represented only by whether it's established — printing
/// a session's internal state isn't meaningful anyway, and this avoids
/// leaking any connection internals into logs.
#[cfg(feature = "remote-ssh")]
impl std::fmt::Debug for SshTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshTransport")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("remote_repo_path", &self.remote_repo_path)
            .field("connected", &self.session.is_some())
            .finish()
    }
}

impl SshTransport {
    /// Parses a `ssh://[user@]host[:port]/path` URL into connection
    /// parameters, without connecting. Kept infallible-shaped at the type
    /// level (`Self`, not `GitmeResult<Self>`) by falling back to sane
    /// defaults (`root` user, port 22) when a component is omitted, since a
    /// URL missing those components is a valid, if unusual, input — actual
    /// connectivity failures surface later, from `connect`.
    pub fn from_ssh_url(url: &str) -> GitmeResult<Self> {
        let without_scheme = url.strip_prefix("ssh://").unwrap_or(url);

        let (userinfo, hostpath) = match without_scheme.split_once('@') {
            Some((user, rest)) => (Some(user), rest),
            None => (None, without_scheme),
        };

        let (hostport, path) = hostpath
            .split_once('/')
            .map(|(h, p)| (h, format!("/{}", p)))
            .unwrap_or((hostpath, String::new()));

        let (host, port) = match hostport.split_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().unwrap_or(22)),
            None => (hostport.to_string(), 22),
        };

        Ok(SshTransport {
            host,
            port,
            username: userinfo.unwrap_or("root").to_string(),
            remote_repo_path: path,
            #[cfg(feature = "remote-ssh")]
            session: None,
        })
    }
}

// ---------------------------------------------------------------------
// Default build: `remote-ssh` feature disabled.
//
// Every trait method is implemented and returns a clear, typed error
// rather than the crate failing to compile or the CLI panicking when a
// user runs a sync command. `cargo build`/`cargo test` succeed without a
// system libssh2 or OpenSSL install; enabling real SSH sync is an opt-in
// `cargo build --features remote-ssh` away.
// ---------------------------------------------------------------------
#[cfg(not(feature = "remote-ssh"))]
mod not_enabled {
    use super::*;
    use crate::error::GitmeError;
    use crate::object::GitmeObject;
    use crate::remote::RemoteTransport;

    const FEATURE_DISABLED_MSG: &str =
        "SSH remote sync is not compiled into this build. Rebuild with \
         `cargo build --features remote-ssh` (requires a system libssh2 \
         and OpenSSL installation) to enable push/pull.";

    impl RemoteTransport for SshTransport {
        fn connect(&mut self) -> GitmeResult<()> {
            Err(GitmeError::RemoteError(FEATURE_DISABLED_MSG.to_string()))
        }

        fn push_objects(&mut self, _objects: &[(ObjectHash, GitmeObject)]) -> GitmeResult<()> {
            Err(GitmeError::RemoteError(FEATURE_DISABLED_MSG.to_string()))
        }

        fn pull_objects(
            &mut self,
            _hashes: &[ObjectHash],
        ) -> GitmeResult<Vec<(ObjectHash, GitmeObject)>> {
            Err(GitmeError::RemoteError(FEATURE_DISABLED_MSG.to_string()))
        }

        fn list_remote_hashes(&mut self) -> GitmeResult<Vec<ObjectHash>> {
            Err(GitmeError::RemoteError(FEATURE_DISABLED_MSG.to_string()))
        }

        fn disconnect(&mut self) -> GitmeResult<()> {
            Ok(()) // nothing to tear down if nothing was ever connected
        }
    }
}

// ---------------------------------------------------------------------
// `remote-ssh` feature enabled: real ssh2-backed transport.
// ---------------------------------------------------------------------
#[cfg(feature = "remote-ssh")]
mod enabled {
    use super::*;
    use crate::error::GitmeError;
    use crate::object::GitmeObject;
    use crate::remote::RemoteTransport;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    impl RemoteTransport for SshTransport {
        fn connect(&mut self) -> GitmeResult<()> {
            let tcp = TcpStream::connect((self.host.as_str(), self.port))
                .map_err(|e| GitmeError::RemoteError(format!("TCP connect failed: {}", e)))?;

            let mut session = ssh2::Session::new()
                .map_err(|e| GitmeError::RemoteError(format!("SSH session init failed: {}", e)))?;
            session.set_tcp_stream(tcp);
            session
                .handshake()
                .map_err(|e| GitmeError::RemoteError(format!("SSH handshake failed: {}", e)))?;

            // Authenticates via the user's default SSH agent. A production
            // implementation would also support key-file and
            // password-prompt fallback, configurable via `.gitme/config`.
            session
                .userauth_agent(&self.username)
                .map_err(|e| GitmeError::RemoteError(format!("SSH agent auth failed: {}", e)))?;

            if !session.authenticated() {
                return Err(GitmeError::RemoteError(
                    "SSH authentication did not succeed".to_string(),
                ));
            }

            self.session = Some(session);
            Ok(())
        }

        fn push_objects(&mut self, objects: &[(ObjectHash, GitmeObject)]) -> GitmeResult<()> {
            let session = self.session.as_ref().ok_or_else(|| {
                GitmeError::RemoteError("push_objects called before connect()".to_string())
            })?;

            let mut channel = session
                .channel_session()
                .map_err(|e| GitmeError::RemoteError(format!("channel open failed: {}", e)))?;
            channel
                .exec(&format!("gitme-remote-receive {}", self.remote_repo_path))
                .map_err(|e| GitmeError::RemoteError(format!("remote exec failed: {}", e)))?;

            for (hash, object) in objects {
                let compressed = compress_object(object)?;
                channel
                    .write_all(hash.to_hex().as_bytes())
                    .and_then(|_| channel.write_all(b"\n"))
                    .and_then(|_| channel.write_all(&(compressed.len() as u64).to_be_bytes()))
                    .and_then(|_| channel.write_all(b"\n"))
                    .and_then(|_| channel.write_all(&compressed))
                    .map_err(|e| GitmeError::RemoteError(format!("object stream write failed: {}", e)))?;
            }

            channel
                .send_eof()
                .map_err(|e| GitmeError::RemoteError(format!("send_eof failed: {}", e)))?;
            channel
                .wait_close()
                .map_err(|e| GitmeError::RemoteError(format!("channel close failed: {}", e)))?;

            let exit_status = channel
                .exit_status()
                .map_err(|e| GitmeError::RemoteError(format!("exit status read failed: {}", e)))?;
            if exit_status != 0 {
                return Err(GitmeError::RemoteError(format!(
                    "remote receive command exited with status {}",
                    exit_status
                )));
            }

            Ok(())
        }

        fn pull_objects(
            &mut self,
            hashes: &[ObjectHash],
        ) -> GitmeResult<Vec<(ObjectHash, GitmeObject)>> {
            let session = self.session.as_ref().ok_or_else(|| {
                GitmeError::RemoteError("pull_objects called before connect()".to_string())
            })?;

            let hash_args: Vec<String> = hashes.iter().map(|h| h.to_hex()).collect();
            let mut channel = session
                .channel_session()
                .map_err(|e| GitmeError::RemoteError(format!("channel open failed: {}", e)))?;
            channel
                .exec(&format!(
                    "gitme-remote-send {} {}",
                    self.remote_repo_path,
                    hash_args.join(" ")
                ))
                .map_err(|e| GitmeError::RemoteError(format!("remote exec failed: {}", e)))?;

            let mut results = Vec::with_capacity(hashes.len());
            loop {
                let mut hash_line = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    match channel.read(&mut byte) {
                        Ok(0) => break, // EOF: no more objects
                        Ok(_) if byte[0] == b'\n' => break,
                        Ok(_) => hash_line.push(byte[0]),
                        Err(e) => {
                            return Err(GitmeError::RemoteError(format!(
                                "object stream read failed: {}",
                                e
                            )))
                        }
                    }
                }
                if hash_line.is_empty() {
                    break; // stream ended cleanly between objects
                }
                let hash_str = String::from_utf8(hash_line).map_err(|e| {
                    GitmeError::RemoteError(format!("non-UTF8 hash in stream: {}", e))
                })?;
                let hash = ObjectHash::from_hex(&hash_str)?;

                let mut len_bytes = [0u8; 8];
                channel.read_exact(&mut len_bytes).map_err(|e| {
                    GitmeError::RemoteError(format!("length prefix read failed: {}", e))
                })?;
                let mut newline = [0u8; 1];
                channel.read_exact(&mut newline).map_err(|e| {
                    GitmeError::RemoteError(format!("framing newline read failed: {}", e))
                })?;
                let len = u64::from_be_bytes(len_bytes) as usize;

                let mut compressed = vec![0u8; len];
                channel.read_exact(&mut compressed).map_err(|e| {
                    GitmeError::RemoteError(format!("object body read failed: {}", e))
                })?;

                let object = decompress_object(&compressed)?;
                results.push((hash, object));
            }

            channel
                .wait_close()
                .map_err(|e| GitmeError::RemoteError(format!("channel close failed: {}", e)))?;

            Ok(results)
        }

        fn list_remote_hashes(&mut self) -> GitmeResult<Vec<ObjectHash>> {
            let session = self.session.as_ref().ok_or_else(|| {
                GitmeError::RemoteError("list_remote_hashes called before connect()".to_string())
            })?;

            let mut channel = session
                .channel_session()
                .map_err(|e| GitmeError::RemoteError(format!("channel open failed: {}", e)))?;
            channel
                .exec(&format!("gitme-remote-list {}", self.remote_repo_path))
                .map_err(|e| GitmeError::RemoteError(format!("remote exec failed: {}", e)))?;

            let mut output = String::new();
            channel
                .read_to_string(&mut output)
                .map_err(|e| GitmeError::RemoteError(format!("output read failed: {}", e)))?;
            channel
                .wait_close()
                .map_err(|e| GitmeError::RemoteError(format!("channel close failed: {}", e)))?;

            output
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(ObjectHash::from_hex)
                .collect()
        }

        fn disconnect(&mut self) -> GitmeResult<()> {
            self.session = None; // drops the Session, closing the underlying TCP stream
            Ok(())
        }
    }

    /// Encodes an object using the same `<type> <size>\0<content>` framing
    /// as local storage, then zlib-compresses it — kept as one shared
    /// helper so wire-format compression can never silently drift from the
    /// on-disk compression `ObjectStore` performs.
    fn compress_object(object: &GitmeObject) -> GitmeResult<Vec<u8>> {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;

        let encoded = object.encode();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&encoded)
            .map_err(|e| GitmeError::Compression(e.to_string()))?;
        encoder
            .finish()
            .map_err(|e| GitmeError::Compression(e.to_string()))
    }

    fn decompress_object(compressed: &[u8]) -> GitmeResult<GitmeObject> {
        use flate2::read::ZlibDecoder;

        let mut decoder = ZlibDecoder::new(compressed);
        let mut raw = Vec::new();
        decoder
            .read_to_end(&mut raw)
            .map_err(|e| GitmeError::Compression(e.to_string()))?;
        GitmeObject::decode(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_url_with_user_and_port() {
        let t = SshTransport::from_ssh_url("ssh://deploy@homeserver:2222/gitme_repos/proj").unwrap();
        assert_eq!(t.username, "deploy");
        assert_eq!(t.host, "homeserver");
        assert_eq!(t.port, 2222);
        assert_eq!(t.remote_repo_path, "/gitme_repos/proj");
    }

    #[test]
    fn parses_url_without_explicit_user_defaults_to_root() {
        let t = SshTransport::from_ssh_url("ssh://homeserver/gitme_repos/proj").unwrap();
        assert_eq!(t.username, "root");
        assert_eq!(t.host, "homeserver");
        assert_eq!(t.port, 22);
        assert_eq!(t.remote_repo_path, "/gitme_repos/proj");
    }

    #[test]
    fn parses_url_without_explicit_port_defaults_to_22() {
        let t = SshTransport::from_ssh_url("ssh://user@homeserver/repo").unwrap();
        assert_eq!(t.port, 22);
    }

    #[test]
    fn parses_url_without_path() {
        let t = SshTransport::from_ssh_url("ssh://user@homeserver").unwrap();
        assert_eq!(t.remote_repo_path, "");
    }

    #[cfg(not(feature = "remote-ssh"))]
    #[test]
    fn disabled_transport_returns_clear_error_on_connect() {
        use crate::remote::RemoteTransport;
        let mut t = SshTransport::from_ssh_url("ssh://homeserver/repo").unwrap();
        let result = t.connect();
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("remote-ssh"));
    }

    #[cfg(not(feature = "remote-ssh"))]
    #[test]
    fn disabled_transport_disconnect_is_a_harmless_noop() {
        use crate::remote::RemoteTransport;
        let mut t = SshTransport::from_ssh_url("ssh://homeserver/repo").unwrap();
        assert!(t.disconnect().is_ok());
    }
}
