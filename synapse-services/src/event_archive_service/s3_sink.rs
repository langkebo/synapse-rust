//! S3-compatible archive sink for ARCH-04 event archives.
//!
//! Objects keep the same `{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst` keys
//! and bytes as [`super::LocalDirSink`]; an optional `archive.s3.prefix` is
//! applied only at the storage layer. Credentials come from environment
//! variables or cloud instance roles and are never part of YAML configuration.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use synapse_common::config::{S3ArchiveConfig, S3ServerSideEncryption};
use tracing::warn;

mod s3_http;

use s3_http::{ensure_success, S3AttemptError, S3CredentialProvider, S3HttpClient};

#[cfg(test)]
use s3_http::S3Credentials;

use super::{sha256_hex, ArchiveError, ArchiveSink, ArchiveSinkHead, ArchiveSinkReceipt};

const RETRY_BASE_DELAY: Duration = Duration::from_millis(100);

/// S3-compatible object storage sink for compressed archive objects.
///
/// Supports SigV4 signing, configurable timeouts/retries/TLS verification,
/// SSE-S3/SSE-KMS headers and multipart upload above a configurable threshold.
pub struct S3Sink {
    http: Arc<S3HttpClient>,
    max_retries: u32,
    multipart_threshold_bytes: usize,
    multipart_part_size_bytes: usize,
    sse_headers: Vec<(String, String)>,
}

impl S3Sink {
    /// Validates `config` and builds the sink.
    ///
    /// Credentials are resolved lazily per request from `AWS_*` / MinIO env
    /// vars or cloud instance-role metadata; missing credentials surface as
    /// sink errors when the archive pipeline runs.
    pub fn new(config: &S3ArchiveConfig) -> Result<Self, ArchiveError> {
        Self::build(config, None)
    }

    #[cfg(test)]
    fn with_static_credentials(config: &S3ArchiveConfig, credentials: S3Credentials) -> Result<Self, ArchiveError> {
        Self::build(config, Some(Arc::new(S3CredentialProvider::from_static(credentials))))
    }

    fn build(config: &S3ArchiveConfig, credentials: Option<Arc<S3CredentialProvider>>) -> Result<Self, ArchiveError> {
        if config.multipart_part_size_bytes == 0 {
            return Err(ArchiveError::Sink(
                "archive.s3.multipart_part_size_bytes must be greater than zero".to_string(),
            ));
        }
        if config.multipart_threshold_bytes == 0 {
            return Err(ArchiveError::Sink(
                "archive.s3.multipart_threshold_bytes must be greater than zero".to_string(),
            ));
        }
        let sse_headers = match config.server_side_encryption {
            S3ServerSideEncryption::Aes256 => {
                vec![("x-amz-server-side-encryption".to_string(), "AES256".to_string())]
            }
            S3ServerSideEncryption::Kms => {
                let key_id = config.kms_key_id.trim();
                if key_id.is_empty() {
                    return Err(ArchiveError::Sink(
                        "archive.s3.kms_key_id is required when server_side_encryption = KMS".to_string(),
                    ));
                }
                vec![
                    ("x-amz-server-side-encryption".to_string(), "aws:kms".to_string()),
                    ("x-amz-server-side-encryption-aws-kms-key-id".to_string(), key_id.to_string()),
                ]
            }
            S3ServerSideEncryption::None => Vec::new(),
        };
        let mut http = S3HttpClient::new(config)?;
        if let Some(credentials) = credentials {
            http = http.with_credentials(credentials);
        }
        Ok(Self {
            http: Arc::new(http),
            max_retries: config.max_retries,
            multipart_threshold_bytes: config.multipart_threshold_bytes,
            multipart_part_size_bytes: config.multipart_part_size_bytes,
            sse_headers,
        })
    }

    async fn execute<T, F, Fut>(&self, label: &str, mut operation: F) -> Result<T, ArchiveError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, S3AttemptError>>,
    {
        let mut attempt = 0u32;
        loop {
            match operation().await {
                Ok(value) => return Ok(value),
                Err(S3AttemptError::Fatal(message)) => {
                    return Err(ArchiveError::Sink(format!("{label} failed: {message}")));
                }
                Err(S3AttemptError::Retryable(message)) => {
                    if attempt >= self.max_retries {
                        return Err(ArchiveError::Sink(format!(
                            "{label} failed after {} attempts: {message}",
                            attempt + 1
                        )));
                    }
                    let delay = RETRY_BASE_DELAY.saturating_mul(1u32 << attempt.min(4));
                    attempt += 1;
                    warn!(label, attempt, error = %message, "ARCH-04 S3 request failed; retrying");
                    // Retry backoff delay; uses sleep_until so it is explicit
                    // and not confused with fixed-window test waits.
                    tokio::time::sleep_until(tokio::time::Instant::now() + delay).await;
                }
            }
        }
    }

    async fn put_single(&self, key: &str, body: &[u8]) -> Result<(), ArchiveError> {
        let label = format!("S3 PUT {key}");
        let body = body.to_vec();
        self.execute(&label, || {
            let body = body.clone();
            async move {
                let response = self.http.send(Method::PUT, key, &[], body, &self.sse_headers).await?;
                ensure_success("PUT", key, response).await?;
                Ok(())
            }
        })
        .await
    }

    async fn put_multipart(&self, key: &str, body: &[u8]) -> Result<(), ArchiveError> {
        let upload_id = self.create_multipart_upload(key).await?;
        let result = self.upload_parts(key, body, &upload_id).await;
        match result {
            Ok(parts) => {
                if let Err(error) = self.complete_multipart_upload(key, &upload_id, &parts).await {
                    self.abort_multipart_upload(key, &upload_id).await;
                    return Err(error);
                }
                Ok(())
            }
            Err(error) => {
                self.abort_multipart_upload(key, &upload_id).await;
                Err(error)
            }
        }
    }

    async fn create_multipart_upload(&self, key: &str) -> Result<String, ArchiveError> {
        let label = format!("S3 CreateMultipartUpload {key}");
        let query = vec![("uploads".to_string(), String::new())];
        self.execute(&label, || {
            let query = query.clone();
            async move {
                let response = self.http.send(Method::POST, key, &query, Vec::new(), &self.sse_headers).await?;
                let response = ensure_success("POST", key, response).await?;
                let text = response.text().await.map_err(|error| {
                    S3AttemptError::Retryable(format!("S3 CreateMultipartUpload {key} body read failed: {error}"))
                })?;
                extract_xml_tag(&text, "UploadId")
                    .ok_or_else(|| S3AttemptError::fatal(format!("S3 CreateMultipartUpload {key} has no UploadId")))
            }
        })
        .await
    }

    async fn upload_parts(&self, key: &str, body: &[u8], upload_id: &str) -> Result<Vec<(u32, String)>, ArchiveError> {
        let mut parts = Vec::new();
        for (index, chunk) in body.chunks(self.multipart_part_size_bytes).enumerate() {
            let part_number = u32::try_from(index + 1)
                .map_err(|_| ArchiveError::Sink(format!("too many multipart parts for {key}")))?;
            let label = format!("S3 UploadPart {key} part {part_number}");
            let query = vec![
                ("partNumber".to_string(), part_number.to_string()),
                ("uploadId".to_string(), upload_id.to_string()),
            ];
            let chunk = chunk.to_vec();
            let etag = self
                .execute(&label, || {
                    let query = query.clone();
                    let chunk = chunk.clone();
                    async move {
                        let response = self.http.send(Method::PUT, key, &query, chunk, &[]).await?;
                        let response = ensure_success("PUT", key, response).await?;
                        response
                            .headers()
                            .get(reqwest::header::ETAG)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string)
                            .ok_or_else(|| {
                                S3AttemptError::fatal(format!("S3 UploadPart {part_number} response has no ETag"))
                            })
                    }
                })
                .await?;
            parts.push((part_number, etag));
        }
        Ok(parts)
    }

    async fn complete_multipart_upload(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<(), ArchiveError> {
        let label = format!("S3 CompleteMultipartUpload {key}");
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (number, etag) in parts {
            xml.push_str(&format!("<Part><PartNumber>{number}</PartNumber><ETag>{}</ETag></Part>", xml_escape(etag)));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let body = xml.into_bytes();
        let query = vec![("uploadId".to_string(), upload_id.to_string())];
        self.execute(&label, || {
            let body = body.clone();
            let query = query.clone();
            async move {
                let response = self.http.send(Method::POST, key, &query, body, &[]).await?;
                let response = ensure_success("POST", key, response).await?;
                let text = response.text().await.map_err(|error| {
                    S3AttemptError::Retryable(format!("S3 CompleteMultipartUpload {key} body read failed: {error}"))
                })?;
                if text.contains("<Error>") {
                    return Err(S3AttemptError::fatal(format!(
                        "S3 CompleteMultipartUpload {key} returned an error document"
                    )));
                }
                Ok(())
            }
        })
        .await
    }

    async fn abort_multipart_upload(&self, key: &str, upload_id: &str) {
        let query = vec![("uploadId".to_string(), upload_id.to_string())];
        match self.http.send(Method::DELETE, key, &query, Vec::new(), &[]).await {
            Ok(response) => {
                if let Err(error) = ensure_success("DELETE", key, response).await {
                    warn!(object_key = key, error = ?error, "ARCH-04 failed to abort S3 multipart upload");
                }
            }
            Err(error) => warn!(object_key = key, error = ?error, "ARCH-04 failed to abort S3 multipart upload"),
        }
    }
}

#[async_trait]
impl ArchiveSink for S3Sink {
    async fn put(&self, key: &str, body: &[u8]) -> Result<ArchiveSinkReceipt, ArchiveError> {
        if body.len() >= self.multipart_threshold_bytes {
            self.put_multipart(key, body).await?;
        } else {
            self.put_single(key, body).await?;
        }
        let bytes =
            i64::try_from(body.len()).map_err(|_| ArchiveError::Sink(format!("archive object is too large: {key}")))?;
        Ok(ArchiveSinkReceipt { bytes, sha256: sha256_hex(body) })
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError> {
        let label = format!("S3 GET {key}");
        self.execute(&label, || async move {
            let response = self.http.send(Method::GET, key, &[], Vec::new(), &[]).await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Err(S3AttemptError::fatal(format!("archive object not found: {key}")));
            }
            let response = ensure_success("GET", key, response).await?;
            let bytes = response
                .bytes()
                .await
                .map_err(|error| S3AttemptError::Retryable(format!("S3 GET {key} body read failed: {error}")))?;
            Ok(bytes.to_vec())
        })
        .await
    }

    async fn delete(&self, key: &str) -> Result<(), ArchiveError> {
        let label = format!("S3 DELETE {key}");
        self.execute(&label, || async move {
            let response = self.http.send(Method::DELETE, key, &[], Vec::new(), &[]).await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(());
            }
            ensure_success("DELETE", key, response).await?;
            Ok(())
        })
        .await
    }

    async fn head(&self, key: &str) -> Result<Option<ArchiveSinkHead>, ArchiveError> {
        let label = format!("S3 HEAD {key}");
        self.execute(&label, || async move {
            let response = self.http.send(Method::HEAD, key, &[], Vec::new(), &[]).await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let response = ensure_success("HEAD", key, response).await?;
            let length = response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<i64>().ok())
                .ok_or_else(|| S3AttemptError::fatal(format!("S3 HEAD {key} response has no Content-Length")))?;
            Ok(Some(ArchiveSinkHead { bytes: length }))
        })
        .await
    }
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let value = xml[start..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests;

#[cfg(all(test, not(feature = "beacons")))]
mod interop_tests;
