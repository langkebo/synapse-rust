//! In-memory S3-compatible mock server backed by wiremock for sink tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use synapse_common::config::S3ArchiveConfig;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::s3_http::S3Credentials;
use super::S3Sink;

/// One request observed by the mock S3 server.
#[derive(Debug, Clone)]
pub(super) struct RecordedRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) headers: HashMap<String, String>,
}

impl RecordedRequest {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

#[derive(Default)]
pub(super) struct S3MockState {
    pub(super) objects: HashMap<String, Vec<u8>>,
    pub(super) uploads: HashMap<String, Vec<u8>>,
    pub(super) aborted_uploads: Vec<String>,
    pub(super) requests: Vec<RecordedRequest>,
    put_failures: Vec<u16>,
    get_failures: Vec<u16>,
    delete_failures: Vec<u16>,
    tamper_get: bool,
    put_delay_ms: u64,
    upload_seq: u32,
}

pub(super) struct MockS3 {
    pub(super) server: MockServer,
    state: Arc<Mutex<S3MockState>>,
}

impl MockS3 {
    pub(super) async fn start() -> Self {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(S3MockState::default()));
        let handler_state = state.clone();
        Mock::given(any()).respond_with(move |req: &Request| handle_request(&handler_state, req)).mount(&server).await;
        Self { server, state }
    }

    pub(super) fn config(&self) -> S3ArchiveConfig {
        S3ArchiveConfig {
            bucket: "test-bucket".to_string(),
            endpoint: self.server.uri(),
            region: "us-east-1".to_string(),
            force_path_style: true,
            request_timeout_secs: 5,
            max_retries: 3,
            ..S3ArchiveConfig::default()
        }
    }

    pub(super) fn sink(&self, config: &S3ArchiveConfig) -> S3Sink {
        S3Sink::with_static_credentials(config, test_credentials()).expect("build test S3 sink")
    }

    pub(super) fn fail_next_puts(&self, statuses: &[u16]) {
        self.state.lock().expect("lock state").put_failures.extend_from_slice(statuses);
    }

    pub(super) fn fail_next_gets(&self, statuses: &[u16]) {
        self.state.lock().expect("lock state").get_failures.extend_from_slice(statuses);
    }

    #[cfg(not(feature = "beacons"))]
    pub(super) fn fail_next_deletes(&self, statuses: &[u16]) {
        self.state.lock().expect("lock state").delete_failures.extend_from_slice(statuses);
    }

    #[cfg(not(feature = "beacons"))]
    pub(super) fn set_tamper_get(&self, tamper: bool) {
        self.state.lock().expect("lock state").tamper_get = tamper;
    }

    pub(super) fn set_put_delay_ms(&self, delay_ms: u64) {
        self.state.lock().expect("lock state").put_delay_ms = delay_ms;
    }

    pub(super) fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().expect("lock state").requests.clone()
    }

    pub(super) fn requests_matching(&self, method: &str) -> Vec<RecordedRequest> {
        self.requests().into_iter().filter(|request| request.method == method).collect()
    }

    pub(super) fn objects(&self) -> HashMap<String, Vec<u8>> {
        self.state.lock().expect("lock state").objects.clone()
    }

    pub(super) fn aborted_uploads(&self) -> Vec<String> {
        self.state.lock().expect("lock state").aborted_uploads.clone()
    }
}

pub(super) fn test_credentials() -> S3Credentials {
    S3Credentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
        session_token: None,
    }
}

fn handle_request(state: &Arc<Mutex<S3MockState>>, req: &Request) -> ResponseTemplate {
    let mut guard = state.lock().expect("lock state");
    guard.requests.push(RecordedRequest {
        method: req.method.as_str().to_string(),
        path: req.url.path().to_string(),
        query: req.url.query().unwrap_or_default().to_string(),
        headers: req
            .headers
            .iter()
            .map(|(name, value)| (name.as_str().to_string(), value.to_str().unwrap_or_default().to_string()))
            .collect(),
    });

    let path = req.url.path().to_string();
    let has_query = |name: &str| req.url.query_pairs().any(|(key, _)| key == name);
    let upload_id = req.url.query_pairs().find(|(key, _)| key == "uploadId").map(|(_, value)| value.into_owned());
    let part_number = req
        .url
        .query_pairs()
        .find(|(key, _)| key == "partNumber")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();

    match (req.method.as_str(), upload_id.as_deref(), has_query("uploads")) {
        ("POST", None, true) => {
            guard.upload_seq += 1;
            let id = format!("upload-{}", guard.upload_seq);
            guard.uploads.insert(id.clone(), Vec::new());
            ResponseTemplate::new(200).set_body_string(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult><Bucket>test-bucket</Bucket><Key>{path}</Key><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"
            ))
        }
        ("PUT", Some(id), _) if has_query("partNumber") => {
            if let Some(status) = pop_failure(&mut guard.put_failures) {
                return ResponseTemplate::new(status);
            }
            let Some(buffer) = guard.uploads.get_mut(id) else {
                return ResponseTemplate::new(404);
            };
            buffer.extend_from_slice(&req.body);
            ResponseTemplate::new(200).insert_header("ETag", format!("\"etag-{part_number}\""))
        }
        ("POST", Some(id), false) => {
            let Some(data) = guard.uploads.remove(id) else {
                return ResponseTemplate::new(404);
            };
            guard.objects.insert(path, data);
            ResponseTemplate::new(200).set_body_string(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult><Bucket>test-bucket</Bucket></CompleteMultipartUploadResult>",
            )
        }
        ("DELETE", Some(id), _) => {
            guard.uploads.remove(id);
            guard.aborted_uploads.push(id.to_string());
            ResponseTemplate::new(204)
        }
        ("PUT", None, _) => {
            if let Some(status) = pop_failure(&mut guard.put_failures) {
                return ResponseTemplate::new(status);
            }
            let delay_ms = guard.put_delay_ms;
            guard.objects.insert(path, req.body.clone());
            let template = ResponseTemplate::new(200).insert_header("ETag", "\"etag-single\"");
            if delay_ms > 0 {
                template.set_delay(Duration::from_millis(delay_ms))
            } else {
                template
            }
        }
        ("GET", None, _) => {
            if let Some(status) = pop_failure(&mut guard.get_failures) {
                return ResponseTemplate::new(status);
            }
            let tamper = guard.tamper_get;
            let Some(data) = guard.objects.get_mut(&path) else {
                return ResponseTemplate::new(404);
            };
            if tamper {
                if let Some(last) = data.last_mut() {
                    *last ^= 0xFF;
                }
            }
            ResponseTemplate::new(200).set_body_bytes(data.clone())
        }
        ("HEAD", None, _) => match guard.objects.get(&path) {
            Some(data) => ResponseTemplate::new(200)
                .insert_header("Content-Length", data.len().to_string())
                .set_body_bytes(Vec::new()),
            None => ResponseTemplate::new(404),
        },
        ("DELETE", None, _) => {
            if let Some(status) = pop_failure(&mut guard.delete_failures) {
                return ResponseTemplate::new(status);
            }
            guard.objects.remove(&path);
            ResponseTemplate::new(204)
        }
        _ => ResponseTemplate::new(400),
    }
}

fn pop_failure(failures: &mut Vec<u16>) -> Option<u16> {
    if failures.is_empty() {
        None
    } else {
        Some(failures.remove(0))
    }
}
