//! Minimal S3 HTTP transport for the ARCH-04 archive sink (SigV4 signing,
//! credential resolution and request execution).
//!
//! Client selection rationale is recorded in
//! `docs/audit/ARCH04_S3_CLIENT_ADR_2026-12-15.md`: compared with
//! `object_store` and `aws-sdk-s3`, this in-tree client reuses the existing
//! `reqwest`/`hmac`/`sha2` stack without adding heavyweight SDK dependency
//! trees, while still handling SigV4, TLS verification, timeouts and retries.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Client, Method, Response, StatusCode};
use serde::Deserialize;
use sha2::Sha256;
use synapse_common::config::S3ArchiveConfig;
use synapse_common::crypto::encode_hex;
use tokio::sync::RwLock;
use url::Url;

use super::super::{sha256_hex, ArchiveError};

type HmacSha256 = Hmac<Sha256>;

/// One HTTP attempt failure, split so the sink can decide whether to retry.
#[derive(Debug)]
pub(super) enum S3AttemptError {
    /// Transport error, timeout, throttling or 5xx that may succeed on retry.
    Retryable(String),
    /// Deterministic failure that must not be retried.
    Fatal(String),
}

impl S3AttemptError {
    pub(super) fn fatal(message: impl Into<String>) -> Self {
        Self::Fatal(message.into())
    }
}

/// Resolved addressing mode for one configured bucket.
#[derive(Debug, Clone)]
pub(super) struct S3Endpoint {
    scheme: String,
    authority: String,
    base_path: String,
    prefix: String,
}

impl S3Endpoint {
    pub(super) fn from_config(config: &S3ArchiveConfig) -> Result<Self, ArchiveError> {
        let bucket = config.bucket.trim();
        if bucket.is_empty() {
            return Err(ArchiveError::Sink("archive.s3.bucket must be configured for backend s3".to_string()));
        }
        if bucket.contains('/') || bucket.contains(char::is_whitespace) {
            return Err(ArchiveError::Sink(format!("archive.s3.bucket is invalid: {bucket}")));
        }
        let prefix = config.prefix.trim_matches('/').trim().to_string();
        if config.endpoint.trim().is_empty() {
            let region = config.region.trim();
            if region.is_empty() {
                return Err(ArchiveError::Sink("archive.s3.region must not be empty".to_string()));
            }
            let domain = if region.starts_with("cn-") { "amazonaws.com.cn" } else { "amazonaws.com" };
            return Ok(if config.force_path_style {
                Self {
                    scheme: "https".to_string(),
                    authority: format!("s3.{region}.{domain}"),
                    base_path: format!("/{bucket}"),
                    prefix,
                }
            } else {
                Self {
                    scheme: "https".to_string(),
                    authority: format!("{bucket}.s3.{region}.{domain}"),
                    base_path: String::new(),
                    prefix,
                }
            });
        }
        let endpoint = Url::parse(config.endpoint.trim())
            .map_err(|error| ArchiveError::Sink(format!("archive.s3.endpoint is not a valid URL: {error}")))?;
        if endpoint.scheme() != "http" && endpoint.scheme() != "https" {
            return Err(ArchiveError::Sink("archive.s3.endpoint must use http or https".to_string()));
        }
        let host = endpoint
            .host_str()
            .ok_or_else(|| ArchiveError::Sink("archive.s3.endpoint must include a host".to_string()))?;
        let port_suffix = endpoint.port().map(|port| format!(":{port}")).unwrap_or_default();
        let base = endpoint.path().trim_end_matches('/').to_string();
        if config.force_path_style {
            Ok(Self {
                scheme: endpoint.scheme().to_string(),
                authority: format!("{host}{port_suffix}"),
                base_path: format!("{base}/{bucket}"),
                prefix,
            })
        } else {
            if host.parse::<std::net::IpAddr>().is_ok() || host.contains(':') {
                return Err(ArchiveError::Sink(
                    "archive.s3.force_path_style must be true for an IP endpoint".to_string(),
                ));
            }
            Ok(Self {
                scheme: endpoint.scheme().to_string(),
                authority: format!("{bucket}.{host}{port_suffix}"),
                base_path: base,
                prefix,
            })
        }
    }

    fn object_path(&self, key: &str) -> Result<String, ArchiveError> {
        if key.is_empty() {
            return Err(ArchiveError::Sink("archive object key must not be empty".to_string()));
        }
        let mut encoded_segments = Vec::new();
        if !self.prefix.is_empty() {
            for segment in self.prefix.split('/') {
                if segment.is_empty() || segment == "." || segment == ".." {
                    return Err(ArchiveError::Sink(format!("archive.s3.prefix is invalid: {}", self.prefix)));
                }
                encoded_segments.push(uri_encode(segment));
            }
        }
        for segment in key.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(ArchiveError::Sink(format!("archive object key must be a safe relative path: {key}")));
            }
            encoded_segments.push(uri_encode(segment));
        }
        Ok(format!("{}/{}", self.base_path, encoded_segments.join("/")))
    }

    #[cfg(test)]
    pub(super) fn describe_url(&self, key: &str) -> Result<String, ArchiveError> {
        let path = self.object_path(key)?;
        Ok(format!("{}://{}{path}", self.scheme, self.authority))
    }
}

/// Static or temporary credentials used to sign S3 requests.
#[derive(Debug, Clone)]
pub(super) struct S3Credentials {
    pub(super) access_key_id: String,
    pub(super) secret_access_key: String,
    pub(super) session_token: Option<String>,
}

impl S3Credentials {
    pub(super) fn from_env() -> Option<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub(super) fn from_lookup<F: Fn(&str) -> Option<String>>(lookup: F) -> Option<Self> {
        let read = |name: &str| lookup(name).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
        for (access_key, secret_key, token_key) in [
            ("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", Some("AWS_SESSION_TOKEN")),
            ("MINIO_ROOT_USER", "MINIO_ROOT_PASSWORD", None),
            ("MINIO_ACCESS_KEY", "MINIO_SECRET_KEY", None),
        ] {
            if let (Some(access_key_id), Some(secret_access_key)) = (read(access_key), read(secret_key)) {
                let session_token = token_key.and_then(read);
                return Some(Self { access_key_id, secret_access_key, session_token });
            }
        }
        None
    }
}

#[derive(Debug, Deserialize)]
struct MetadataCredentials {
    #[serde(rename = "AccessKeyId")]
    access_key_id: String,
    #[serde(rename = "SecretAccessKey")]
    secret_access_key: String,
    #[serde(rename = "Token")]
    token: Option<String>,
    #[serde(rename = "Expiration")]
    expiration: Option<String>,
}

#[derive(Debug, Clone)]
struct CachedCredentials {
    credentials: S3Credentials,
    expires_at: Option<Instant>,
}

/// Credential source: environment variables first, then cloud instance roles.
pub(super) struct S3CredentialProvider {
    metadata_client: Client,
    cached: RwLock<Option<CachedCredentials>>,
}

impl S3CredentialProvider {
    pub(super) fn new() -> Self {
        let metadata_client = Client::builder()
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { metadata_client, cached: RwLock::new(None) }
    }

    #[cfg(test)]
    pub(super) fn from_static(credentials: S3Credentials) -> Self {
        let mut provider = Self::new();
        provider.cached = RwLock::new(Some(CachedCredentials { credentials, expires_at: None }));
        provider
    }

    pub(super) async fn resolve(&self) -> Result<S3Credentials, ArchiveError> {
        if let Some(credentials) = S3Credentials::from_env() {
            return Ok(credentials);
        }
        if let Some(cached) = self.cached.read().await.as_ref() {
            let usable = match cached.expires_at {
                Some(expires_at) => Instant::now() + Duration::from_secs(60) < expires_at,
                None => true,
            };
            if usable {
                return Ok(cached.credentials.clone());
            }
        }
        let (credentials, expires_at) = self.fetch_instance_role().await?;
        self.cached.write().await.replace(CachedCredentials { credentials: credentials.clone(), expires_at });
        Ok(credentials)
    }

    async fn fetch_instance_role(&self) -> Result<(S3Credentials, Option<Instant>), ArchiveError> {
        let ecs_uri = std::env::var("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|path| format!("http://169.254.170.2{path}"))
            .or_else(|| {
                std::env::var("AWS_CONTAINER_CREDENTIALS_FULL_URI").ok().filter(|value| !value.trim().is_empty())
            });
        if let Some(uri) = ecs_uri {
            let mut request = self.metadata_client.get(uri);
            if let Ok(token) = std::env::var("AWS_CONTAINER_AUTHORIZATION_TOKEN") {
                if !token.trim().is_empty() {
                    request = request.header("authorization", token);
                }
            }
            let response = request
                .send()
                .await
                .map_err(|error| ArchiveError::Sink(format!("failed to request ECS S3 credentials: {error}")))?;
            if !response.status().is_success() {
                return Err(ArchiveError::Sink(format!(
                    "ECS S3 credential endpoint returned HTTP {}",
                    response.status().as_u16()
                )));
            }
            let parsed: MetadataCredentials = response
                .json()
                .await
                .map_err(|error| ArchiveError::Sink(format!("invalid ECS S3 credentials response: {error}")))?;
            let expires_at = expiry_instant(parsed.expiration.as_deref());
            return Ok((credentials_from_metadata(parsed), expires_at));
        }
        let token = self
            .metadata_client
            .put("http://169.254.169.254/latest/api/token")
            .header("x-aws-ec2-metadata-token-ttl-seconds", "21600")
            .send()
            .await
            .map_err(|error| {
                ArchiveError::Sink(format!("no S3 credentials configured and IMDS is unreachable: {error}"))
            })?
            .text()
            .await
            .map_err(|error| ArchiveError::Sink(format!("failed to read IMDS token: {error}")))?;
        let role = self
            .metadata_client
            .get("http://169.254.169.254/latest/meta-data/iam/security-credentials/")
            .header("x-aws-ec2-metadata-token", &token)
            .send()
            .await
            .map_err(|error| ArchiveError::Sink(format!("failed to query instance role name: {error}")))?
            .text()
            .await
            .map_err(|error| ArchiveError::Sink(format!("failed to read instance role name: {error}")))?;
        let role = role.lines().next().unwrap_or_default().trim();
        if role.is_empty() {
            return Err(ArchiveError::Sink(
                "no S3 credentials configured and no instance role is attached".to_string(),
            ));
        }
        let url = format!("http://169.254.169.254/latest/meta-data/iam/security-credentials/{role}");
        let response = self
            .metadata_client
            .get(url)
            .header("x-aws-ec2-metadata-token", &token)
            .send()
            .await
            .map_err(|error| ArchiveError::Sink(format!("failed to fetch instance role credentials: {error}")))?;
        if !response.status().is_success() {
            return Err(ArchiveError::Sink(format!(
                "instance role credential endpoint returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let parsed: MetadataCredentials = response
            .json()
            .await
            .map_err(|error| ArchiveError::Sink(format!("invalid instance role credentials response: {error}")))?;
        let expires_at = expiry_instant(parsed.expiration.as_deref());
        Ok((credentials_from_metadata(parsed), expires_at))
    }
}

fn credentials_from_metadata(parsed: MetadataCredentials) -> S3Credentials {
    S3Credentials {
        access_key_id: parsed.access_key_id,
        secret_access_key: parsed.secret_access_key,
        session_token: parsed.token,
    }
}

fn expiry_instant(expiration: Option<&str>) -> Option<Instant> {
    let parsed = chrono::DateTime::parse_from_rfc3339(expiration?).ok()?;
    let remaining = parsed.signed_duration_since(Utc::now()).to_std().ok()?;
    Some(Instant::now() + remaining)
}

/// Signed HTTP client bound to one bucket/endpoint/credential source.
pub(super) struct S3HttpClient {
    client: Client,
    endpoint: S3Endpoint,
    region: String,
    credentials: Arc<S3CredentialProvider>,
}

impl S3HttpClient {
    pub(super) fn new(config: &S3ArchiveConfig) -> Result<Self, ArchiveError> {
        if config.request_timeout_secs == 0 {
            return Err(ArchiveError::Sink("archive.s3.request_timeout_secs must be greater than zero".to_string()));
        }
        if config.region.trim().is_empty() {
            return Err(ArchiveError::Sink("archive.s3.region must not be empty".to_string()));
        }
        let endpoint = S3Endpoint::from_config(config)?;
        let timeout = Duration::from_secs(config.request_timeout_secs);
        let client = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| ArchiveError::Sink(format!("failed to build S3 HTTP client: {error}")))?;
        Ok(Self {
            client,
            endpoint,
            region: config.region.trim().to_string(),
            credentials: Arc::new(S3CredentialProvider::new()),
        })
    }

    pub(super) fn with_credentials(mut self, credentials: Arc<S3CredentialProvider>) -> Self {
        self.credentials = credentials;
        self
    }

    pub(super) async fn send(
        &self,
        method: Method,
        key: &str,
        query: &[(String, String)],
        body: Vec<u8>,
        extra_headers: &[(String, String)],
    ) -> Result<Response, S3AttemptError> {
        let credentials = self.credentials.resolve().await.map_err(|error| S3AttemptError::fatal(error.to_string()))?;
        let path = self.endpoint.object_path(key).map_err(|error| S3AttemptError::fatal(error.to_string()))?;
        let canonical_query = canonical_query(query);
        let host = self.endpoint.authority.clone();
        let payload_hash = sha256_hex(&body);
        let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut headers = BTreeMap::new();
        headers.insert("host".to_string(), host);
        headers.insert("x-amz-content-sha256".to_string(), payload_hash.clone());
        headers.insert("x-amz-date".to_string(), amz_date.clone());
        if let Some(token) = &credentials.session_token {
            headers.insert("x-amz-security-token".to_string(), token.clone());
        }
        for (name, value) in extra_headers {
            headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
        }
        let signed_headers_list = headers.keys().cloned().collect::<Vec<_>>().join(";");
        let canonical_headers = headers.iter().map(|(name, value)| format!("{name}:{value}\n")).collect::<String>();
        let canonical_request =
            format!("{method}\n{path}\n{canonical_query}\n{canonical_headers}\n{signed_headers_list}\n{payload_hash}");
        let date = &amz_date[..8];
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha256_hex(canonical_request.as_bytes()));
        let signing_key = signing_key(&credentials.secret_access_key, date, &self.region)
            .map_err(|error| S3AttemptError::fatal(error.to_string()))?;
        let signature = hmac_sha256(&signing_key, string_to_sign.as_bytes())
            .map_err(|error| S3AttemptError::fatal(error.to_string()))?;
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers_list}, Signature={}",
            credentials.access_key_id,
            encode_hex(signature)
        );
        let mut url = format!("{}://{}{path}", self.endpoint.scheme, self.endpoint.authority);
        if !canonical_query.is_empty() {
            url.push('?');
            url.push_str(&canonical_query);
        }
        let key_label = key.to_string();
        let mut request = self.client.request(method.clone(), &url);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        request = request.header("authorization", authorization);
        if matches!(method, Method::PUT | Method::POST) {
            request = request.body(body);
        }
        request.send().await.map_err(|error| {
            let message = format!("S3 {} {key_label} request failed: {error}", method.as_str());
            if error.is_timeout() || error.is_connect() || error.is_request() || error.is_body() {
                S3AttemptError::Retryable(message)
            } else {
                S3AttemptError::Fatal(message)
            }
        })
    }
}

/// Converts a non-2xx S3 response into a retryable or fatal attempt error.
pub(super) async fn ensure_success(method: &str, key: &str, response: Response) -> Result<Response, S3AttemptError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let snippet = match response.text().await {
        Ok(text) => text.chars().take(256).collect::<String>(),
        Err(error) => {
            return Err(S3AttemptError::Retryable(format!("S3 {method} {key} response body read failed: {error}")));
        }
    };
    let message = format!("S3 {method} {key} returned HTTP {}: {snippet}", status.as_u16());
    if status == StatusCode::REQUEST_TIMEOUT || status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Err(S3AttemptError::Retryable(message))
    } else {
        Err(S3AttemptError::Fatal(message))
    }
}

fn signing_key(secret: &str, date: &str, region: &str) -> Result<Vec<u8>, ArchiveError> {
    let date_key = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes())?;
    let region_key = hmac_sha256(&date_key, region.as_bytes())?;
    let service_key = hmac_sha256(&region_key, b"s3")?;
    hmac_sha256(&service_key, b"aws4_request")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>, ArchiveError> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| ArchiveError::Sink("failed to initialize S3 request HMAC".to_string()))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn canonical_query(query: &[(String, String)]) -> String {
    let mut encoded = query.iter().map(|(key, value)| (uri_encode(key), uri_encode(value))).collect::<Vec<_>>();
    encoded.sort();
    encoded.into_iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join("&")
}

fn uri_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
