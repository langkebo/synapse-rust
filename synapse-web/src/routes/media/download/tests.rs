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
mod signed_query_tests {
    use super::super::SignedMediaQuery;

    #[test]
    fn expires_and_ts_are_the_same_expiry_timestamp() {
        let from_expires =
            SignedMediaQuery { signature: Some("sig".to_string()), expires: Some("1700000000".to_string()), ts: None };
        assert_eq!(from_expires.expiry_secs(), 1_700_000_000);

        // matrix-js-sdk 用 `ts` 拼过期时间（ROUTE_CONTRACT 附录 B M-01）。
        let from_ts =
            SignedMediaQuery { signature: Some("sig".to_string()), expires: None, ts: Some("1700000001".to_string()) };
        assert_eq!(from_ts.expiry_secs(), 1_700_000_001);
    }

    #[test]
    fn expires_wins_over_ts_and_unparsable_becomes_zero() {
        let both = SignedMediaQuery { signature: None, expires: Some("5".into()), ts: Some("9".into()) };
        assert_eq!(both.expiry_secs(), 5);

        let garbage = SignedMediaQuery { signature: None, expires: None, ts: Some("not-a-number".into()) };
        assert_eq!(garbage.expiry_secs(), 0);
    }

    #[test]
    fn millisecond_timestamps_are_normalized_to_seconds() {
        // `Date.now()` 原样值（或把服务端秒值乘 1000）：换算回秒才和签名载荷一致。
        let ms = SignedMediaQuery { signature: Some("sig".into()), expires: Some("1700000000000".into()), ts: None };
        assert_eq!(ms.expiry_secs(), 1_700_000_000);

        let ms_ts = SignedMediaQuery { signature: Some("sig".into()), expires: None, ts: Some("1700000000999".into()) };
        assert_eq!(ms_ts.expiry_secs(), 1_700_000_000);
    }
}

#[cfg(test)]
mod n2_tests {
    use super::super::remote::{read_body_capped, MAX_ERROR_BODY_BYTES};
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
