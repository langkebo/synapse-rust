//! Cold-storage object sink abstraction for ARCH-04 event archives.
//!
//! `ArchiveSink` is the narrow object-storage boundary used by
//! [`super::EventArchiveService`]: upload one compressed NDJSON object and read
//! it back for verification. [`LocalDirSink`] is the filesystem backend used by
//! the local-directory deployment and recovery drill.

use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tracing::debug;

use super::{sha256_hex, ArchiveError};

/// Result of a successful [`ArchiveSink::put`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSinkReceipt {
    /// Object size in bytes as stored by the sink.
    pub bytes: i64,
    /// SHA-256 hex digest of the stored bytes.
    pub sha256: String,
}

/// Metadata returned by [`ArchiveSink::head`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSinkHead {
    /// Object size in bytes reported by the storage backend.
    pub bytes: i64,
}

/// Object storage boundary for compressed event archive objects.
#[async_trait]
pub trait ArchiveSink: Send + Sync {
    /// Stores `body` under `key`, overwriting any previous object atomically.
    async fn put(&self, key: &str, body: &[u8]) -> Result<ArchiveSinkReceipt, ArchiveError>;

    /// Reads the full object stored under `key`.
    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError>;

    /// Deletes the object under `key` if present; missing objects succeed.
    async fn delete(&self, key: &str) -> Result<(), ArchiveError>;

    /// Returns object metadata when `key` exists, or `None` when it is absent.
    async fn head(&self, key: &str) -> Result<Option<ArchiveSinkHead>, ArchiveError>;
}

/// Fail-closed sink used when the configured backend cannot be constructed.
///
/// Every operation returns the construction error so misconfiguration is never
/// masked by silently writing archives to a different backend.
#[derive(Debug, Clone)]
pub struct UnavailableSink {
    reason: String,
}

impl UnavailableSink {
    /// Creates a sink that rejects every operation with `reason`.
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }

    fn error(&self) -> ArchiveError {
        ArchiveError::Sink(self.reason.clone())
    }
}

#[async_trait]
impl ArchiveSink for UnavailableSink {
    async fn put(&self, _key: &str, _body: &[u8]) -> Result<ArchiveSinkReceipt, ArchiveError> {
        Err(self.error())
    }

    async fn get(&self, _key: &str) -> Result<Vec<u8>, ArchiveError> {
        Err(self.error())
    }

    async fn delete(&self, _key: &str) -> Result<(), ArchiveError> {
        Err(self.error())
    }

    async fn head(&self, _key: &str) -> Result<Option<ArchiveSinkHead>, ArchiveError> {
        Err(self.error())
    }
}

/// Local-directory archive sink.
///
/// Objects are written to a temporary file in the destination directory,
/// `fsync`ed, then atomically renamed into place so an interrupted write can
/// never be mistaken for a complete archive object.
#[derive(Debug, Clone)]
pub struct LocalDirSink {
    root: PathBuf,
}

impl LocalDirSink {
    /// Creates a sink rooted at `root` (the configured `archive.local_dir`).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Returns the sink root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, key: &str) -> Result<PathBuf, ArchiveError> {
        let relative = Path::new(key);
        if key.is_empty() {
            return Err(ArchiveError::Sink("archive object key must not be empty".to_string()));
        }
        let mut clean = PathBuf::new();
        for component in relative.components() {
            match component {
                Component::Normal(part) if !part.is_empty() => clean.push(part),
                _ => {
                    return Err(ArchiveError::Sink(format!("archive object key must be a safe relative path: {key}")));
                }
            }
        }
        Ok(self.root.join(clean))
    }
}

#[async_trait]
impl ArchiveSink for LocalDirSink {
    async fn put(&self, key: &str, body: &[u8]) -> Result<ArchiveSinkReceipt, ArchiveError> {
        let target = self.resolve(key)?;
        let parent = target
            .parent()
            .ok_or_else(|| ArchiveError::Sink(format!("archive object key has no parent directory: {key}")))?;
        fs::create_dir_all(parent)
            .await
            .map_err(|e| ArchiveError::Sink(format!("failed to create archive directory: {e}")))?;

        let file_name = target
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| ArchiveError::Sink(format!("archive object key has no file name: {key}")))?;
        let temp_path = parent.join(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4().simple()));

        let write_result = async {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .await
                .map_err(|e| ArchiveError::Sink(format!("failed to create archive temp file: {e}")))?;
            file.write_all(body)
                .await
                .map_err(|e| ArchiveError::Sink(format!("failed to write archive object: {e}")))?;
            file.sync_all().await.map_err(|e| ArchiveError::Sink(format!("failed to fsync archive object: {e}")))?;
            fs::rename(&temp_path, &target)
                .await
                .map_err(|e| ArchiveError::Sink(format!("failed to rename archive object into place: {e}")))?;
            Ok::<(), ArchiveError>(())
        }
        .await;

        if let Err(error) = write_result {
            if let Err(remove_error) = fs::remove_file(&temp_path).await {
                debug!(path = %temp_path.display(), error = %remove_error, "failed to clean up archive temp file");
            }
            return Err(error);
        }

        if let Ok(dir) = fs::File::open(parent).await {
            if let Err(error) = dir.sync_all().await {
                debug!(dir = %parent.display(), error = %error, "archive directory fsync is unsupported or failed");
            }
        }

        Ok(ArchiveSinkReceipt { bytes: body.len() as i64, sha256: sha256_hex(body) })
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError> {
        let path = self.resolve(key)?;
        fs::read(&path).await.map_err(|e| ArchiveError::Sink(format!("failed to read archive object {key}: {e}")))
    }

    async fn delete(&self, key: &str) -> Result<(), ArchiveError> {
        let path = self.resolve(key)?;
        match fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ArchiveError::Sink(format!("failed to delete archive object {key}: {error}"))),
        }
    }

    async fn head(&self, key: &str) -> Result<Option<ArchiveSinkHead>, ArchiveError> {
        let path = self.resolve(key)?;
        match fs::metadata(&path).await {
            Ok(metadata) => {
                let bytes = i64::try_from(metadata.len())
                    .map_err(|_| ArchiveError::Sink(format!("archive object is too large to stat: {key}")))?;
                Ok(Some(ArchiveSinkHead { bytes }))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ArchiveError::Sink(format!("failed to stat archive object {key}: {error}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_dir_sink_roundtrip_and_overwrite_are_atomic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sink = LocalDirSink::new(dir.path());
        let key = "!room:test/1000-1.ndjson.zst";

        let receipt = sink.put(key, b"first").await.expect("put first");
        assert_eq!(receipt.bytes, 5);
        assert_eq!(sink.get(key).await.expect("get first"), b"first");

        assert_eq!(sink.head(key).await.expect("head").expect("object exists").bytes, 5);
        let receipt = sink.put(key, b"second payload").await.expect("overwrite");
        assert_eq!(receipt.bytes, 14);
        assert_eq!(sink.get(key).await.expect("get second"), b"second payload");

        let parent = dir.path().join("!room:test");
        let mut entries = fs::read_dir(&parent).await.expect("read archive dir");
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.expect("entry") {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        assert_eq!(names, vec!["1000-1.ndjson.zst".to_string()], "no temp files left behind");

        sink.delete(key).await.expect("delete");
        assert_eq!(sink.head(key).await.expect("head after delete"), None);
        assert!(sink.get(key).await.is_err(), "deleted object must be gone");
        sink.delete(key).await.expect("delete is idempotent");
    }

    #[tokio::test]
    async fn local_dir_sink_rejects_path_traversal_and_absolute_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sink = LocalDirSink::new(dir.path());
        for key in ["", "../escape", "/abs/path", "room/../../escape"] {
            assert!(sink.put(key, b"x").await.is_err(), "key {key} must be rejected");
            assert!(sink.get(key).await.is_err(), "key {key} must be rejected");
            assert!(sink.delete(key).await.is_err(), "key {key} must be rejected");
            assert!(sink.head(key).await.is_err(), "key {key} must be rejected");
        }
    }
}
