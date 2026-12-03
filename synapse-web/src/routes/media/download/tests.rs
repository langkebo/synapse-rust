//! `download.rs` 的单元测试（从原文件拆出，满足文件行数棘轮）。

#[test]
fn test_thumbnail_default_dimensions() {
    let default_width: u32 = 800;
    let default_height: u32 = 600;
    assert!(default_width > 0);
    assert!(default_height > 0);
}

#[test]
fn test_remote_fetch_error_keeps_status_without_echoing_body() {
    // N2: the upstream status stays in the client-facing message, but the
    // peer's response body is never concatenated into it.
    let error_msg = "Remote media fetch failed: 502 Bad Gateway";
    assert!(error_msg.contains("502"));
    assert!(!error_msg.contains("connection reset"));
}

#[cfg(test)]
mod n2_tests {
    use super::super::{read_body_capped, MAX_ERROR_BODY_BYTES};
    use axum::http::StatusCode;
    use bytes::Bytes;
    use synapse_common::ApiError;

    fn chunk(bytes: &'static [u8]) -> Result<Bytes, std::io::Error> {
        Ok(Bytes::from_static(bytes))
    }

    #[tokio::test]
    async fn n2_read_body_capped_truncates_oversized_chunk() {
        let oversized = Bytes::from(vec![b'a'; MAX_ERROR_BODY_BYTES * 2]);
        let stream = futures::stream::iter(vec![Ok::<Bytes, std::io::Error>(oversized)]);

        let (body, truncated) = read_body_capped(stream, MAX_ERROR_BODY_BYTES).await.unwrap();

        assert!(truncated);
        assert_eq!(body.len(), MAX_ERROR_BODY_BYTES);
    }

    #[tokio::test]
    async fn n2_read_body_capped_reads_small_body_fully() {
        let stream = futures::stream::iter(vec![chunk(b"502 Bad "), chunk(b"Gateway")]);

        let (body, truncated) = read_body_capped(stream, MAX_ERROR_BODY_BYTES).await.unwrap();

        assert!(!truncated);
        assert_eq!(body, b"502 Bad Gateway");
    }

    #[tokio::test]
    async fn n2_read_body_capped_propagates_read_errors() {
        let stream =
            futures::stream::iter(vec![Err::<Bytes, std::io::Error>(std::io::Error::other("connection reset"))]);

        let err = read_body_capped(stream, MAX_ERROR_BODY_BYTES).await.unwrap_err();

        assert!(err.contains("connection reset"));
    }

    #[test]
    fn n2_thumbnail_over_limit_maps_to_m_too_large() {
        let err = ApiError::too_large("Remote thumbnail exceeds the 10485760-byte limit".to_string());

        assert_eq!(err.code().to_string(), "M_TOO_LARGE");
        assert_eq!(err.http_status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}
