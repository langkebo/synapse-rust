use super::backend::MediaStorageBackend;
use super::models::*;
use async_trait::async_trait;
use std::path::PathBuf;
use synapse_common::error::ApiError;
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;

/// Recursively accumulate file count/size and oldest/newest mtime under `path`.
///
/// B7: pure blocking `std::fs` traversal — callers must run this on the
/// blocking pool (`tokio::task::spawn_blocking`), never directly on an async
/// task.
fn process_directory(
    path: &PathBuf,
    total_files: &mut u64,
    total_size: &mut u64,
    oldest: &mut Option<chrono::DateTime<chrono::Utc>>,
    newest: &mut Option<chrono::DateTime<chrono::Utc>>,
) -> Result<(), ApiError> {
    let entries = std::fs::read_dir(path).map_err(|e| ApiError::internal_with_cause("Failed to read directory", e))?;

    for entry in entries {
        let entry = entry.map_err(|e| ApiError::internal_with_cause("Failed to read entry", e))?;

        let path = entry.path();
        if path.is_dir() {
            process_directory(&path, total_files, total_size, oldest, newest)?;
        } else {
            let metadata =
                std::fs::metadata(&path).map_err(|e| ApiError::internal_with_cause("Failed to get metadata", e))?;

            *total_files += 1;
            *total_size += metadata.len();

            if let Ok(modified) = metadata.modified() {
                let datetime: chrono::DateTime<chrono::Utc> = modified.into();

                if oldest.as_ref().is_none_or(|&old| datetime < old) {
                    *oldest = Some(datetime);
                }
                if newest.as_ref().is_none_or(|&new| datetime > new) {
                    *newest = Some(datetime);
                }
            }
        }
    }

    Ok(())
}

/// The `FilesystemBackend` struct.
pub struct FilesystemBackend {
    base_path: PathBuf,
    thumbnail_path: PathBuf,
    max_path_depth: u32,
}

impl FilesystemBackend {
    /// See [`new`].
    pub fn new(config: &FilesystemConfig) -> Result<Self, ApiError> {
        let base_path = PathBuf::from(&config.storage_path);
        let thumbnail_path = base_path.join("thumbnails");

        if config.create_directories {
            std::fs::create_dir_all(&base_path)
                .map_err(|e| ApiError::internal_with_cause("Failed to create media directory", e))?;
            std::fs::create_dir_all(&thumbnail_path)
                .map_err(|e| ApiError::internal_with_cause("Failed to create thumbnail directory", e))?;
        }

        Ok(Self { base_path, thumbnail_path, max_path_depth: config.max_path_depth })
    }

    fn validate_media_id(media_id: &str) -> Result<(), ApiError> {
        let valid = !media_id.is_empty()
            && media_id.len() <= 255
            && media_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'='));
        if !valid {
            tracing::warn!("Rejected invalid media_id: {}", &media_id[..media_id.len().min(32)]);
            return Err(ApiError::bad_request("Invalid media ID"));
        }
        Ok(())
    }

    fn validate_thumbnail_method(method: &str) -> Result<(), ApiError> {
        if matches!(method, "crop" | "scale") {
            Ok(())
        } else {
            tracing::warn!("Rejected invalid thumbnail method: {}", &method[..method.len().min(32)]);
            Err(ApiError::bad_request("Invalid thumbnail method"))
        }
    }

    fn get_media_path(&self, media_id: &str) -> Result<PathBuf, ApiError> {
        Self::validate_media_id(media_id)?;
        let mut path = self.base_path.clone();

        if self.max_path_depth > 0 {
            let chars: Vec<char> = media_id.chars().collect();
            for i in 0..self.max_path_depth.min(chars.len() as u32) {
                path.push(chars[i as usize].to_string());
            }
        }

        path.push(media_id);
        Ok(path)
    }

    fn get_thumbnail_path(&self, media_id: &str, width: u32, height: u32, method: &str) -> Result<PathBuf, ApiError> {
        Self::validate_media_id(media_id)?;
        Self::validate_thumbnail_method(method)?;
        let filename = format!("{media_id}_{width}x{height}_{method}.jpg");
        Ok(self.thumbnail_path.join(filename))
    }
}

#[async_trait]
impl MediaStorageBackend for FilesystemBackend {
    async fn store(&self, media_id: &str, data: &[u8], _content_type: &str) -> Result<(), ApiError> {
        let path = self.get_media_path(media_id)?;

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to create directory", e))?;
        }

        let mut file =
            fs::File::create(&path).await.map_err(|e| ApiError::internal_with_cause("Failed to create file", e))?;

        if let Err(e) = file.write_all(data).await {
            // Clean up the partially written file to prevent corrupted media
            // from being served on subsequent retrievals.
            drop(fs::remove_file(&path).await);
            return Err(ApiError::internal_with_cause("Failed to write file", e));
        }

        Ok(())
    }

    async fn retrieve(&self, media_id: &str) -> Result<Option<Vec<u8>>, ApiError> {
        let path = self.get_media_path(media_id)?;

        if !path.exists() {
            return Ok(None);
        }

        let mut file = match fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(ApiError::internal_with_cause("Failed to open file", e)),
        };

        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer).await.map_err(|e| ApiError::internal_with_cause("Failed to read file", e))?;

        Ok(Some(buffer))
    }

    async fn delete(&self, media_id: &str) -> Result<bool, ApiError> {
        let path = self.get_media_path(media_id)?;

        if !path.exists() {
            return Ok(false);
        }

        fs::remove_file(&path).await.map_err(|e| ApiError::internal_with_cause("Failed to delete file", e))?;

        Ok(true)
    }

    async fn exists(&self, media_id: &str) -> Result<bool, ApiError> {
        let path = self.get_media_path(media_id)?;
        Ok(path.exists())
    }

    async fn get_size(&self, media_id: &str) -> Result<Option<u64>, ApiError> {
        let path = self.get_media_path(media_id)?;

        if !path.exists() {
            return Ok(None);
        }

        let metadata =
            fs::metadata(&path).await.map_err(|e| ApiError::internal_with_cause("Failed to get file metadata", e))?;

        Ok(Some(metadata.len()))
    }

    async fn store_thumbnail(
        &self,
        media_id: &str,
        width: u32,
        height: u32,
        method: &str,
        data: &[u8],
    ) -> Result<(), ApiError> {
        let path = self.get_thumbnail_path(media_id, width, height, method)?;

        fs::create_dir_all(&self.thumbnail_path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create thumbnail directory", e))?;

        let mut file = fs::File::create(&path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create thumbnail file", e))?;

        if let Err(e) = file.write_all(data).await {
            drop(fs::remove_file(&path).await);
            return Err(ApiError::internal_with_cause("Failed to write thumbnail", e));
        }

        Ok(())
    }

    async fn retrieve_thumbnail(
        &self,
        media_id: &str,
        width: u32,
        height: u32,
        method: &str,
    ) -> Result<Option<Vec<u8>>, ApiError> {
        let path = self.get_thumbnail_path(media_id, width, height, method)?;

        if !path.exists() {
            return Ok(None);
        }

        let mut file = match fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(ApiError::internal_with_cause("Failed to open thumbnail", e)),
        };

        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read thumbnail", e))?;

        Ok(Some(buffer))
    }

    async fn delete_thumbnails(&self, media_id: &str) -> Result<u64, ApiError> {
        Self::validate_media_id(media_id)?;
        let prefix = format!("{media_id}_");
        let mut count = 0u64;

        let mut entries = match fs::read_dir(&self.thumbnail_path).await {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(ApiError::internal_with_cause("Failed to read thumbnail directory", e)),
        };

        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read directory entry", e))?
        {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();

            let Some(rest) = name.strip_prefix(&prefix) else { continue };
            let Some((dimensions, variant)) = rest.split_once('_') else { continue };
            let Some((width, height)) = dimensions.split_once('x') else { continue };
            let dimensions_valid = !width.is_empty()
                && !height.is_empty()
                && width.bytes().all(|b| b.is_ascii_digit())
                && height.bytes().all(|b| b.is_ascii_digit());
            let variant_valid =
                matches!(variant, "crop.jpg" | "scale.jpg" | "crop_animated.webp" | "scale_animated.webp");
            if dimensions_valid && variant_valid && fs::remove_file(entry.path()).await.is_ok() {
                count += 1;
            }
        }

        Ok(count)
    }

    async fn get_stats(&self) -> Result<MediaStorageStats, ApiError> {
        // B7: the recursive walk is blocking `std::fs` I/O; offload it to the
        // blocking pool so a large media tree cannot stall the async runtime.
        let base_path = self.base_path.clone();
        let (total_files, total_size, oldest_file, newest_file) = tokio::task::spawn_blocking(move || {
            let mut total_files = 0u64;
            let mut total_size = 0u64;
            let mut oldest_file: Option<chrono::DateTime<chrono::Utc>> = None;
            let mut newest_file: Option<chrono::DateTime<chrono::Utc>> = None;

            process_directory(&base_path, &mut total_files, &mut total_size, &mut oldest_file, &mut newest_file)?;

            Ok::<_, ApiError>((total_files, total_size, oldest_file, newest_file))
        })
        .await
        .map_err(|e| ApiError::internal_with_cause("media stats blocking task failed", e))??;

        Ok(MediaStorageStats {
            total_files,
            total_size,
            by_content_type: std::collections::HashMap::new(),
            oldest_file,
            newest_file,
        })
    }

    async fn health_check(&self) -> Result<bool, ApiError> {
        Ok(self.base_path.exists() && self.base_path.is_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_backend(base_path: &str, max_depth: u32) -> FilesystemBackend {
        FilesystemBackend {
            base_path: PathBuf::from(base_path),
            thumbnail_path: PathBuf::from(base_path).join("thumbnails"),
            max_path_depth: max_depth,
        }
    }

    // ── get_media_path ────────────────────────────────────────────────

    #[test]
    fn media_path_basic() {
        let backend = make_backend("/media", 0);
        let path = backend.get_media_path("abc123").unwrap();
        assert_eq!(path, PathBuf::from("/media/abc123"));
    }

    #[test]
    fn media_path_with_depth() {
        let backend = make_backend("/media", 2);
        let path = backend.get_media_path("abc123").unwrap();
        assert_eq!(path, PathBuf::from("/media/a/b/abc123"));
    }

    #[test]
    fn media_path_depth_exceeds_id_length() {
        let backend = make_backend("/media", 10);
        let path = backend.get_media_path("ab").unwrap();
        // Only 2 chars available, depth=10 but media_id is only "ab", so 2 dirs
        assert_eq!(path, PathBuf::from("/media/a/b/ab"));
    }

    #[test]
    fn media_path_rejects_dot_dot_traversal() {
        let backend = make_backend("/media", 2);
        assert!(backend.get_media_path("../etc/passwd").is_err());
    }

    #[test]
    fn media_path_rejects_slash_traversal() {
        let backend = make_backend("/media", 2);
        assert!(backend.get_media_path("foo/bar").is_err());
    }

    #[test]
    fn media_path_rejects_backslash_traversal() {
        let backend = make_backend("/media", 2);
        assert!(backend.get_media_path("foo\\bar").is_err());
    }

    #[test]
    fn media_path_depth_zero_no_subdirs() {
        let backend = make_backend("/media", 0);
        let path = backend.get_media_path("abcdef").unwrap();
        assert_eq!(path, PathBuf::from("/media/abcdef"));
    }

    // ── get_thumbnail_path ────────────────────────────────────────────

    #[test]
    fn thumbnail_path_basic() {
        let backend = make_backend("/media", 0);
        let path = backend.get_thumbnail_path("abc123", 100, 200, "scale").unwrap();
        assert_eq!(path, PathBuf::from("/media/thumbnails/abc123_100x200_scale.jpg"));
    }

    #[test]
    fn thumbnail_path_rejects_traversal() {
        let backend = make_backend("/media", 0);
        assert!(backend.get_thumbnail_path("../bad", 100, 100, "crop").is_err());
        assert!(backend.get_thumbnail_path("abc123", 100, 100, "../escape").is_err());
    }

    #[test]
    fn thumbnail_path_zero_dimensions() {
        let backend = make_backend("/media", 0);
        let path = backend.get_thumbnail_path("abc", 0, 0, "crop").unwrap();
        assert_eq!(path, PathBuf::from("/media/thumbnails/abc_0x0_crop.jpg"));
    }
}
