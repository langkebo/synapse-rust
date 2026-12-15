use std::collections::HashMap;
use std::time::{Duration, Instant};

use synapse_common::config::{S3ArchiveConfig, S3ServerSideEncryption};

use crate::event_archive_service::sha256_hex;
use crate::event_archive_service::{ArchiveSink, ArchiveSinkHead};

use super::s3_http::{S3Credentials, S3Endpoint};
use super::test_support::{test_credentials, MockS3};
use super::{extract_xml_tag, xml_escape, S3Sink};

#[tokio::test]
async fn put_get_head_delete_roundtrip_with_prefix() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.prefix = "events/".to_string();
    let sink = mock.sink(&config);
    let key = "!room:test/1000-7.ndjson.zst";
    let body: &[u8] = b"compressed archive payload";

    let receipt = sink.put(key, body).await.expect("put");
    assert_eq!(receipt.bytes, body.len() as i64);
    assert_eq!(receipt.sha256, sha256_hex(body));

    let object_path = "/test-bucket/events/%21room%3Atest/1000-7.ndjson.zst";
    assert_eq!(mock.objects().get(object_path).map(Vec::as_slice), Some(body));
    assert_eq!(sink.head(key).await.expect("head"), Some(ArchiveSinkHead { bytes: body.len() as i64 }));
    assert_eq!(sink.get(key).await.expect("get"), body);

    sink.delete(key).await.expect("delete");
    assert_eq!(sink.head(key).await.expect("head missing"), None);
    assert!(sink.get(key).await.is_err(), "deleted object must not be readable");
    sink.delete(key).await.expect("delete is idempotent");
    assert!(mock.objects().is_empty());
}

#[tokio::test]
async fn sigv4_authorization_and_default_sse_headers() {
    let mock = MockS3::start().await;
    let config = mock.config();
    let sink = mock.sink(&config);
    let body: &[u8] = b"payload";

    sink.put("room/key.ndjson.zst", body).await.expect("put");
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "PUT");
    assert_eq!(request.path, "/test-bucket/room/key.ndjson.zst");
    assert!(request.query.is_empty());

    let authorization = request.header("authorization").expect("authorization header");
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/"), "{authorization}");
    assert!(authorization.contains("/us-east-1/s3/aws4_request"), "{authorization}");
    assert!(
        authorization.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-server-side-encryption"),
        "{authorization}"
    );
    let signature = authorization.split("Signature=").nth(1).expect("signature component");
    assert_eq!(signature.len(), 64);
    assert!(signature.bytes().all(|byte| byte.is_ascii_hexdigit()));

    let expected_hash = sha256_hex(body);
    assert_eq!(request.header("x-amz-content-sha256"), Some(expected_hash.as_str()));
    let amz_date = request.header("x-amz-date").expect("x-amz-date header");
    assert_eq!(amz_date.len(), 16);
    assert!(amz_date.ends_with('Z'));
    assert_eq!(request.header("x-amz-server-side-encryption"), Some("AES256"));
    assert!(request.header("x-amz-security-token").is_none());
}

#[tokio::test]
async fn session_token_and_sse_kms_or_none_headers() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.server_side_encryption = S3ServerSideEncryption::Kms;
    config.kms_key_id = "arn:aws:kms:us-east-1:123456789012:key/abc".to_string();
    let mut credentials = test_credentials();
    credentials.session_token = Some("session-token".to_string());
    let sink = S3Sink::with_static_credentials(&config, credentials).expect("sink");
    sink.put("room/kms.ndjson.zst", b"x").await.expect("put kms");

    let request = mock.requests().remove(0);
    assert_eq!(request.header("x-amz-security-token"), Some("session-token"));
    assert_eq!(request.header("x-amz-server-side-encryption"), Some("aws:kms"));
    assert_eq!(
        request.header("x-amz-server-side-encryption-aws-kms-key-id"),
        Some("arn:aws:kms:us-east-1:123456789012:key/abc")
    );
    assert!(
        request.header("authorization").expect("authorization header").contains(
            "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token;x-amz-server-side-encryption;x-amz-server-side-encryption-aws-kms-key-id"
        ),
        "unexpected signed headers"
    );

    let mut none_config = mock.config();
    none_config.server_side_encryption = S3ServerSideEncryption::None;
    let none_sink = mock.sink(&none_config);
    none_sink.put("room/none.ndjson.zst", b"y").await.expect("put none");
    let last = mock.requests().pop().expect("request recorded");
    assert!(last.header("x-amz-server-side-encryption").is_none());
}

#[tokio::test]
async fn retryable_5xx_is_retried_then_succeeds() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.max_retries = 2;
    mock.fail_next_puts(&[503, 500]);
    let sink = mock.sink(&config);

    sink.put("room/retry.ndjson.zst", b"body").await.expect("put after retries");
    assert_eq!(mock.requests_matching("PUT").len(), 3);
    assert_eq!(mock.objects().len(), 1);
}

#[tokio::test]
async fn retryable_get_5xx_is_retried_then_succeeds() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.max_retries = 2;
    let sink = mock.sink(&config);
    sink.put("room/getretry.ndjson.zst", b"body").await.expect("put");
    mock.fail_next_gets(&[502, 503]);

    assert_eq!(sink.get("room/getretry.ndjson.zst").await.expect("get after retries"), b"body");
    assert_eq!(mock.requests_matching("GET").len(), 3);
}

#[tokio::test]
async fn persistent_5xx_exhausts_retries_without_storing_object() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.max_retries = 2;
    mock.fail_next_puts(&[500, 500, 500]);
    let sink = mock.sink(&config);

    let error = sink.put("room/fail.ndjson.zst", b"body").await.expect_err("put must fail");
    assert!(error.to_string().contains("after 3 attempts"), "unexpected error: {error}");
    assert_eq!(mock.requests_matching("PUT").len(), 3);
    assert!(mock.objects().is_empty());
}

#[tokio::test]
async fn fatal_4xx_is_not_retried() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.max_retries = 3;
    mock.fail_next_puts(&[403]);
    let sink = mock.sink(&config);

    let error = sink.put("room/forbidden.ndjson.zst", b"body").await.expect_err("put must fail");
    assert!(error.to_string().contains("403"), "unexpected error: {error}");
    assert_eq!(mock.requests_matching("PUT").len(), 1);
    assert!(mock.objects().is_empty());
}

#[tokio::test]
async fn put_timeout_is_bounded_by_request_timeout() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.request_timeout_secs = 1;
    config.max_retries = 0;
    mock.set_put_delay_ms(1_500);
    let sink = mock.sink(&config);

    let started = Instant::now();
    let error = sink.put("room/slow.ndjson.zst", b"body").await.expect_err("put must time out");
    assert!(error.to_string().contains("S3 PUT"), "unexpected error: {error}");
    assert!(started.elapsed() < Duration::from_millis(1_400), "request timeout must bound the call");
}

#[tokio::test]
async fn multipart_upload_roundtrip_above_threshold() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.multipart_threshold_bytes = 4;
    config.multipart_part_size_bytes = 3;
    let sink = mock.sink(&config);
    let body: &[u8] = b"abcdefgh";

    let receipt = sink.put("room/multi.ndjson.zst", body).await.expect("multipart put");
    assert_eq!(receipt.bytes, 8);
    assert_eq!(receipt.sha256, sha256_hex(body));
    assert_eq!(sink.get("room/multi.ndjson.zst").await.expect("get"), body);
    assert_eq!(sink.head("room/multi.ndjson.zst").await.expect("head"), Some(ArchiveSinkHead { bytes: 8 }));

    let requests = mock.requests();
    assert!(requests.iter().any(|r| r.method == "POST" && r.query == "uploads="), "create request missing");
    let part_puts = requests.iter().filter(|r| r.method == "PUT" && r.query.contains("partNumber=")).count();
    assert_eq!(part_puts, 3);
    assert!(requests.iter().any(|r| r.method == "POST" && r.query.contains("uploadId=")));
    assert!(mock.aborted_uploads().is_empty());
    assert_eq!(mock.objects().len(), 1);
}

#[tokio::test]
async fn multipart_failure_aborts_upload() {
    let mock = MockS3::start().await;
    let mut config = mock.config();
    config.multipart_threshold_bytes = 4;
    config.multipart_part_size_bytes = 3;
    config.max_retries = 0;
    mock.fail_next_puts(&[403]);
    let sink = mock.sink(&config);

    let error = sink.put("room/abort.ndjson.zst", b"abcdefgh").await.expect_err("multipart must fail");
    assert!(error.to_string().contains("403"), "unexpected error: {error}");
    assert_eq!(mock.aborted_uploads().len(), 1);
    assert!(mock.objects().is_empty());
}

#[test]
fn s3_config_validation_rejects_invalid_settings() {
    let base = S3ArchiveConfig {
        bucket: "bucket".to_string(),
        endpoint: "http://127.0.0.1:9000".to_string(),
        force_path_style: true,
        ..S3ArchiveConfig::default()
    };
    let mut empty_bucket = base.clone();
    empty_bucket.bucket = " ".to_string();
    assert!(S3Sink::new(&empty_bucket).is_err());

    let mut kms_without_key = base.clone();
    kms_without_key.server_side_encryption = S3ServerSideEncryption::Kms;
    assert!(S3Sink::new(&kms_without_key).is_err());

    let mut zero_timeout = base.clone();
    zero_timeout.request_timeout_secs = 0;
    assert!(S3Sink::new(&zero_timeout).is_err());

    let mut zero_part = base.clone();
    zero_part.multipart_part_size_bytes = 0;
    assert!(S3Sink::new(&zero_part).is_err());

    let mut zero_threshold = base.clone();
    zero_threshold.multipart_threshold_bytes = 0;
    assert!(S3Sink::new(&zero_threshold).is_err());

    let mut ip_virtual_host = base.clone();
    ip_virtual_host.force_path_style = false;
    assert!(S3Sink::new(&ip_virtual_host).is_err());

    let mut bad_scheme = base.clone();
    bad_scheme.endpoint = "ftp://example.com".to_string();
    assert!(S3Sink::new(&bad_scheme).is_err());

    assert!(S3Sink::new(&base).is_ok());
}

#[test]
fn endpoint_builds_aws_and_custom_urls_and_validates_keys() {
    let virtual_host = S3Endpoint::from_config(&S3ArchiveConfig {
        bucket: "b".to_string(),
        region: "cn-north-1".to_string(),
        prefix: "events/".to_string(),
        ..S3ArchiveConfig::default()
    })
    .expect("virtual-host endpoint");
    assert_eq!(
        virtual_host.describe_url("!r:test/1.ndjson.zst").expect("describe"),
        "https://b.s3.cn-north-1.amazonaws.com.cn/events/%21r%3Atest/1.ndjson.zst"
    );

    let path_style = S3Endpoint::from_config(&S3ArchiveConfig {
        bucket: "b".to_string(),
        region: "us-east-1".to_string(),
        force_path_style: true,
        ..S3ArchiveConfig::default()
    })
    .expect("path-style endpoint");
    assert_eq!(
        path_style.describe_url("r/k.ndjson.zst").expect("describe"),
        "https://s3.us-east-1.amazonaws.com/b/r/k.ndjson.zst"
    );

    let custom = S3Endpoint::from_config(&S3ArchiveConfig {
        bucket: "b".to_string(),
        endpoint: "http://127.0.0.1:9000/base".to_string(),
        force_path_style: true,
        ..S3ArchiveConfig::default()
    })
    .expect("custom endpoint");
    assert_eq!(custom.describe_url("r/k").expect("describe"), "http://127.0.0.1:9000/base/b/r/k");

    assert!(virtual_host.describe_url("../escape").is_err());
    assert!(virtual_host.describe_url("a//b").is_err());
    let bad_prefix = S3Endpoint::from_config(&S3ArchiveConfig {
        bucket: "b".to_string(),
        prefix: "../x".to_string(),
        ..S3ArchiveConfig::default()
    })
    .expect("endpoint");
    assert!(bad_prefix.describe_url("r/k").is_err());
}

#[test]
fn credentials_lookup_prefers_aws_then_minio_and_ignores_empty() {
    let minio = HashMap::from([
        ("AWS_ACCESS_KEY_ID", ""),
        ("MINIO_ROOT_USER", "minio"),
        ("MINIO_ROOT_PASSWORD", "miniosecret"),
    ]);
    let credentials =
        S3Credentials::from_lookup(|name| minio.get(name).map(|value| (*value).to_string())).expect("minio creds");
    assert_eq!(credentials.access_key_id, "minio");
    assert_eq!(credentials.secret_access_key, "miniosecret");
    assert!(credentials.session_token.is_none());

    let both = HashMap::from([
        ("AWS_ACCESS_KEY_ID", "aws"),
        ("AWS_SECRET_ACCESS_KEY", "awssecret"),
        ("AWS_SESSION_TOKEN", "token"),
        ("MINIO_ROOT_USER", "minio"),
        ("MINIO_ROOT_PASSWORD", "miniosecret"),
    ]);
    let credentials =
        S3Credentials::from_lookup(|name| both.get(name).map(|value| (*value).to_string())).expect("aws creds");
    assert_eq!(credentials.access_key_id, "aws");
    assert_eq!(credentials.secret_access_key, "awssecret");
    assert_eq!(credentials.session_token.as_deref(), Some("token"));

    assert!(S3Credentials::from_lookup(|_| None).is_none());
}

#[test]
fn xml_helpers_extract_upload_id_and_escape_etags() {
    assert_eq!(extract_xml_tag("<Root><UploadId> id-1 </UploadId></Root>", "UploadId").as_deref(), Some("id-1"));
    assert_eq!(extract_xml_tag("<Root></Root>", "UploadId"), None);
    assert_eq!(xml_escape("a&b<c>"), "a&amp;b&lt;c&gt;");
}
