use super::*;
use crate::crypto::{hash_password_with_params, verify_password};

#[test]
fn legacy_email_hash_deadline_rejects_after_cutoff() {
    let runtime = AuthSecretsRuntime { legacy_email_hash_deadline_ts: Some(1_000), ..Default::default() };
    assert!(legacy_email_hash_allowed_for(Some(&runtime), 1_000));
    assert!(!legacy_email_hash_allowed_for(Some(&runtime), 1_001));
    let keyring = ring("v1", &[("v1", "secret-1")]);
    let legacy = hash_token("email-token");
    assert!(verify_with_ring_policy(Some(&keyring), "email-token", &legacy, true));
    assert!(!verify_with_ring_policy(Some(&keyring), "email-token", &legacy, false));
    assert!(!candidates_with_ring_policy(Some(&keyring), "email-token", false).contains(&legacy));
}

#[test]
fn legacy_hs256_policy_defaults_to_allowed_only_without_token_signing() {
    let legacy_only = AuthSecretsRuntime { allow_legacy_hs256: true, ..Default::default() };
    let strict_asymmetric = AuthSecretsRuntime { allow_legacy_hs256: false, ..Default::default() };
    let migration_window = AuthSecretsRuntime { allow_legacy_hs256: true, ..Default::default() };

    assert!(legacy_hs256_allowed_for(None));
    assert!(legacy_hs256_allowed_for(Some(&legacy_only)));
    assert!(!legacy_hs256_allowed_for(Some(&strict_asymmetric)));
    assert!(legacy_hs256_allowed_for(Some(&migration_window)));
}

fn ring(active_kid: &str, keys: &[(&str, &str)]) -> KeyRing {
    KeyRing {
        active_kid: active_kid.to_string(),
        keys: keys
            .iter()
            .map(|(kid, secret)| KeyMaterial { kid: (*kid).to_string(), secret: secret.as_bytes().to_vec() })
            .collect(),
    }
}

fn parsed_entry(kid: &str, env_var: &str) -> SecretKeyEntry {
    serde_norway::from_str(&format!("kid: \"{kid}\"\nkey: \"env:{env_var}\"\n")).expect("secret key entry")
}

#[test]
fn email_token_hash_is_tagged_and_verifies_across_rotation() {
    let old = ring("2026-11", &[("2026-11", "old-email-hmac-secret-000000000000000000")]);
    let rotated = ring(
        "2026-12",
        &[
            ("2026-12", "new-email-hmac-secret-000000000000000000"),
            ("2026-11", "old-email-hmac-secret-000000000000000000"),
        ],
    );

    let old_token_hash = digest_with_ring(Some(&old), "token-1");
    assert!(old_token_hash.starts_with("v1:"));
    assert!(verify_with_ring(Some(&rotated), "token-1", &old_token_hash));
    assert!(!verify_with_ring(Some(&rotated), "other-token", &old_token_hash));

    let new_token_hash = digest_with_ring(Some(&rotated), "token-2");
    assert_ne!(old_token_hash, new_token_hash);
    assert!(verify_with_ring(Some(&rotated), "token-2", &new_token_hash));

    let candidates = candidates_with_ring(Some(&rotated), "token-2");
    assert!(candidates.contains(&new_token_hash));
    assert!(candidates.contains(&hash_token("token-2")));
}

#[test]
fn email_token_legacy_hash_remains_verifiable_during_rollout() {
    let ring = ring("2026-12", &[("2026-12", "email-hmac-secret-0000000000000000000000")]);
    let legacy = hash_token("legacy-token");
    assert!(verify_with_ring(Some(&ring), "legacy-token", &legacy));
    assert!(verify_with_ring(None, "legacy-token", &legacy));
    assert_eq!(digest_with_ring(None, "legacy-token"), legacy);
    assert_eq!(candidates_with_ring(None, "legacy-token"), vec![legacy]);
}

#[test]
fn peppered_hash_round_trips_and_rotation_marks_rehash() {
    let old_ring = ring("k1", &[("k1", "pepper-secret-k1-000000000000000000000000")]);
    let (input, prefix) = prepare_hash_with_ring(Some(&old_ring), "correct horse").expect("pepper input");
    assert!(prefix.starts_with(PASSWORD_PEPPER_HASH_PREFIX));
    let inner = hash_password_with_params(&input, 1024, 1, 1).expect("argon2 hash");
    let stored = format!("{prefix}{inner}");

    let (kid, inner_part) = split_pepper_hash_with_prefix(&stored).expect("pepper marker");
    assert_eq!(kid, "k1");
    assert_eq!(inner_part, inner);
    assert!(is_argon2_password_hash_with_hash(&stored));

    let derived = pepper_input_for_kid_with_ring(Some(&old_ring), &kid, "correct horse").expect("derive");
    assert_eq!(derived, input);
    assert!(verify_password(&derived, inner_part, false).expect("argon2 verify"));

    let wrong = pepper_input_for_kid_with_ring(Some(&old_ring), &kid, "wrong horse").expect("derive");
    assert!(!verify_password(&wrong, inner_part, false).expect("argon2 verify"));
    assert!(pepper_input_for_kid_with_ring(Some(&old_ring), "missing", "correct horse").is_none());

    // 轮换到 k2 但保留 k1：旧哈希可验证且需要重算到 active_kid。
    let rotated = ring(
        "k2",
        &[("k2", "pepper-secret-k2-000000000000000000000000"), ("k1", "pepper-secret-k1-000000000000000000000000")],
    );
    assert!(!needs_pepper_rehash_with_ring(Some(&old_ring), &stored));
    assert!(needs_pepper_rehash_with_ring(Some(&rotated), &stored));
    let derived_after = pepper_input_for_kid_with_ring(Some(&rotated), &kid, "correct horse").expect("derive");
    assert!(verify_password(&derived_after, inner_part, false).expect("argon2 verify"));

    // 未带 prefix 的旧 Argon2 哈希在启用 pepper 后仍按原密码验证，并标记需要重算。
    let unpeppered = hash_password_with_params("legacy-password", 1024, 1, 1).expect("argon2 hash");
    assert!(needs_pepper_rehash_with_ring(Some(&rotated), &unpeppered));
    assert!(!needs_pepper_rehash_with_ring(None, &unpeppered));
    assert!(verify_password("legacy-password", &unpeppered, false).expect("argon2 verify"));
}

#[test]
fn resolve_ring_rejects_invalid_active_and_short_secret() {
    let short_var = format!("TEST_AUTH_RUNTIME_SHORT_{}", std::process::id());
    std::env::set_var(&short_var, "short");
    let entries = vec![parsed_entry("k1", &short_var)];
    assert!(resolve_ring("k1", &entries, "email_token_hmac").err().expect("must reject").contains("too short"));

    let long_var = format!("TEST_AUTH_RUNTIME_LONG_{}", std::process::id());
    std::env::set_var(&long_var, "long-enough-secret-000000000000000000000");
    let entries = vec![parsed_entry("k1", &long_var)];
    assert!(resolve_ring("k2", &entries, "email_token_hmac")
        .err()
        .expect("must reject")
        .contains("does not exist in keys"));
}

#[test]
fn validated_secret_is_reused_without_second_resolution() {
    use crate::config::auth_secrets::{SecretRef, SecretRingConfig};

    let path = std::env::temp_dir().join(format!("tjg-auth-secret-{}.txt", std::process::id()));
    std::fs::write(&path, "email-hmac-secret-for-prepared-runtime-000000000000").expect("write temp secret");
    let config = AuthSecretsConfig {
        email_token_hmac: Some(SecretRingConfig {
            active_kid: "v1".to_string(),
            keys: vec![SecretKeyEntry {
                kid: "v1".to_string(),
                algorithm: None,
                key: SecretRef::from(format!("file:{}", path.display()).as_str()),
            }],
        }),
        legacy_email_hash_valid_until: Some("2099-01-01T00:00:00Z".to_string()),
        ..Default::default()
    };
    config.validate().expect("validate resolves and prepares runtime");
    std::fs::remove_file(&path).expect("remove temp secret before initialize");
    if AUTH_SECRETS_RUNTIME.get().is_none() {
        initialize_from_config(&config).expect("initialize must reuse prepared runtime without rereading file");
        assert!(email_token_ring().is_some());
    }
}
