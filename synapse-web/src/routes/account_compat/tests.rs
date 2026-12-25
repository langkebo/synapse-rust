#[cfg(test)]
mod single_profile_field_tests {
    use super::super::single_profile_field;
    use serde_json::json;

    /// The V-8 contract: `GET /profile/{userId}/{field}` omits an unset field
    /// entirely (`{}`) instead of materialising `null`/`""`.
    ///
    /// This is the coverage the external `account_compat_route_tests` claimed but
    /// did not have: those cases asserted on a hand-built `json!({})` literal
    /// rather than on this function, so they would have stayed green with the
    /// behaviour reverted.
    #[test]
    fn unset_fields_are_omitted_never_materialised() {
        // Set value → `{ "<field>": value }`.
        assert_eq!(
            single_profile_field(&json!({"displayname": "Alice"}), "displayname"),
            json!({"displayname": "Alice"})
        );

        // Empty string counts as unset (upstream omits it).
        assert_eq!(single_profile_field(&json!({"displayname": ""}), "displayname"), json!({}));

        // Explicit null counts as unset.
        assert_eq!(single_profile_field(&json!({"displayname": null}), "displayname"), json!({}));

        // Absent key counts as unset.
        assert_eq!(single_profile_field(&json!({"avatar_url": "mxc://x/y"}), "displayname"), json!({}));

        // A non-string value cannot be a profile field, so it is dropped rather
        // than echoed as a wrong-typed field.
        assert_eq!(single_profile_field(&json!({"displayname": 42}), "displayname"), json!({}));

        // Only the requested field is projected, never the whole profile.
        assert_eq!(
            single_profile_field(&json!({"displayname": "Alice", "avatar_url": "mxc://x/y"}), "avatar_url"),
            json!({"avatar_url": "mxc://x/y"})
        );
    }
}

#[cfg(test)]
mod rc_profile_limit_tests {
    use super::super::take_rc_profile_token;
    use synapse_cache::{CacheConfig, CacheManager};
    use synapse_common::RateLimitRule;

    fn cache() -> CacheManager {
        CacheManager::new(&CacheConfig::default())
    }

    #[tokio::test]
    async fn rc_profile_bucket_blocks_after_burst() {
        let cache = cache();
        let rule = RateLimitRule { per_second: 1, burst_size: 1 };
        assert!(take_rc_profile_token(&cache, "@alice:example.com", &rule).await.is_ok(), "首个请求应放行");
        let second = take_rc_profile_token(&cache, "@alice:example.com", &rule).await;
        let err = second.expect_err("突发额度用尽后必须限流");
        assert!(err.is_rate_limited(), "必须是 429 M_LIMIT_EXCEEDED，实际：{err}");
    }

    #[tokio::test]
    async fn rc_profile_bucket_is_per_user() {
        let cache = cache();
        let rule = RateLimitRule { per_second: 1, burst_size: 1 };
        assert!(take_rc_profile_token(&cache, "@alice:example.com", &rule).await.is_ok());
        assert!(
            take_rc_profile_token(&cache, "@bob:example.com", &rule).await.is_ok(),
            "限流桶必须按用户隔离，否则一个用户可耗尽他人的 profile 额度"
        );
    }

    #[test]
    fn rc_profile_config_key_exists() {
        // Guard: ensure the `rc_profile` key is present in RateLimitConfig.
        // If this test fails after a refactor, the default rate limit for
        // profile endpoints has been lost.
        let config = synapse_common::config::RateLimitConfig::default();
        assert_eq!(config.rc_profile.per_second, 1, "rc_profile.per_second 默认值必须为 1");
        assert_eq!(config.rc_profile.burst_size, 5, "rc_profile.burst_size 默认值必须为 5");
    }
}

// ============================================================================
// B-4: spec body fields that were read from the wrong place / not declared
// ============================================================================
#[cfg(test)]
mod spec_body_field_tests {
    use super::super::{reject_unsupported_account_erasure, ChangePasswordBody, DeactivateAccountBody};

    /// `logout_devices` is a top-level body field, defaulting to true.
    #[test]
    fn change_password_reads_top_level_logout_devices() {
        let body: ChangePasswordBody =
            serde_json::from_value(serde_json::json!({"new_password": "pw", "logout_devices": false}))
                .expect("logout_devices must be accepted at the top level");
        assert_eq!(body.logout_devices, Some(false), "顶层 logout_devices=false 必须被读到");

        let defaulted: ChangePasswordBody = serde_json::from_value(serde_json::json!({"new_password": "pw"})).unwrap();
        assert_eq!(defaulted.logout_devices, None, "缺省时交给调用点按规范默认 true");

        // A copy inside the `auth` envelope is not the spec location and must not
        // be mistaken for the top-level field.
        let nested: ChangePasswordBody = serde_json::from_value(serde_json::json!({
            "new_password": "pw",
            "auth": {"type": "m.login.password", "logout_devices": false}
        }))
        .unwrap();
        assert_eq!(nested.logout_devices, None, "auth 内部的 logout_devices 不是规范字段位置");
    }

    /// `erase` is declared so `erase: true` can be rejected instead of ignored.
    #[test]
    fn deactivate_declares_erase() {
        let body: DeactivateAccountBody =
            serde_json::from_value(serde_json::json!({"erase": true})).expect("erase must be accepted");
        assert_eq!(body.erase, Some(true));

        let defaulted: DeactivateAccountBody = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(defaulted.erase, None);

        let off: DeactivateAccountBody = serde_json::from_value(serde_json::json!({"erase": false})).unwrap();
        assert_eq!(off.erase, Some(false), "erase=false 仍按常规停用流程处理");
    }

    /// ARCH-03 语义表：**端点可用、请求字段被拒** ⇒ 501 + `M_UNKNOWN`（不是 404）。
    ///
    /// 变异：把 `reject_unsupported_account_erasure` 换成 `not_implemented`（404）⇒ 红。
    #[test]
    fn erase_true_pins_501_m_unknown() {
        let err = reject_unsupported_account_erasure();
        assert_eq!(
            err.code.as_str(),
            "M_UNKNOWN",
            "erase 是字段级不支持，必须用 M_UNKNOWN，不能复用「端点不存在」的 M_UNRECOGNIZED"
        );
        assert_eq!(
            err.http_status(),
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "端点本身可用 ⇒ 501；404 会让客户端以为 /account/deactivate 不存在"
        );
        assert!(err.message.contains("erase=true is not supported"));
        assert!(err.message.contains("API_COVERAGE_REPORT.md"), "message 要指路，别让客户端猜");
    }
}

#[cfg(test)]
mod extended_profile_merge_tests {
    use super::super::profile::merge_extended_profile_fields;
    use serde_json::json;

    #[test]
    fn merges_extended_fields_into_profile_response() {
        let mut profile = json!({
            "user_id": "@alice:test",
            "displayname": "Alice",
            "avatar_url": "mxc://test/abc"
        });
        merge_extended_profile_fields(
            &mut profile,
            Some(json!({
                "displayname": "Should Not Override",
                "resume": "D-13 merged",
                "gender": "female"
            })),
        );
        assert_eq!(profile["displayname"], "Alice");
        assert_eq!(profile["resume"], "D-13 merged");
        assert_eq!(profile["gender"], "female");
    }

    #[test]
    fn ignores_missing_or_non_object_extended_document() {
        let mut profile = json!({ "user_id": "@alice:test" });
        merge_extended_profile_fields(&mut profile, None);
        merge_extended_profile_fields(&mut profile, Some(json!("not-object")));
        assert_eq!(profile, json!({ "user_id": "@alice:test" }));
    }
}
