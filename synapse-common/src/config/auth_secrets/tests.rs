use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ENV_ID: AtomicU64 = AtomicU64::new(0);

fn unique_env(prefix: &str) -> String {
    format!("{prefix}_{}_{}", std::process::id(), NEXT_ENV_ID.fetch_add(1, Ordering::Relaxed))
}

#[test]
fn smtp_password_secret_overrides_smtp_password_on_config_load() {
    let var = unique_env("TEST_AUTH_SMTP_PASSWORD");
    crate::config::test_env::set(&var, "resolved-smtp-secret");
    let mut config = crate::config::Config::default();
    config.smtp.enabled = true;
    config.smtp.password = "yaml-plaintext".to_string();
    config.auth_secrets = serde_norway::from_str(&format!("smtp_password: \"env:{var}\"")).expect("yaml");
    config.resolve_env_variables().expect("resolve env variables");
    assert_eq!(config.smtp.password, "resolved-smtp-secret");
    crate::config::test_env::remove(&var);
}

#[test]
fn smtp_password_can_be_supplied_only_by_auth_secrets_when_smtp_enabled() {
    let var = unique_env("TEST_AUTH_SMTP_PASSWORD_ONLY");
    crate::config::test_env::set(&var, "resolved-smtp-secret");
    let mut config = crate::config::Config::default();
    config.smtp.enabled = true;
    config.smtp.password = String::new();
    config.auth_secrets = serde_norway::from_str(&format!("smtp_password: \"env:{var}\"")).expect("yaml");
    config.resolve_env_variables().expect("auth_secrets password must satisfy enabled smtp");
    assert_eq!(config.smtp.password, "resolved-smtp-secret");
    crate::config::test_env::remove(&var);
}

fn es256_pem() -> String {
    use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
    p256::SecretKey::from_slice(&[7u8; 32]).expect("secret key").to_pkcs8_pem(LineEnding::LF).expect("pem").to_string()
}

fn eddsa_pem() -> String {
    use ed25519_dalek::pkcs8::EncodePrivateKey as _;
    ed25519_dalek::SigningKey::from_bytes(&[9u8; 32])
        .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
        .expect("pem")
        .to_string()
}

fn parse_plan_yaml() -> AuthSecretsConfig {
    let email_var = unique_env("TEST_AUTH_EMAIL_HMAC");
    let pepper_var = unique_env("TEST_AUTH_PEPPER");
    let smtp_var = unique_env("TEST_SMTP_PASSWORD");
    let pem_var = unique_env("TEST_AUTH_SIGNING_PEM");
    std::env::set_var(&email_var, "email-hmac-secret-value-12345678901234567890");
    std::env::set_var(&pepper_var, "pepper-secret-value-123456789012345678901234");
    std::env::set_var(&smtp_var, "smtp-password-value");
    std::env::set_var(&pem_var, es256_pem());
    let yaml = format!(
        r#"
token_signing:
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      algorithm: "ES256"
      key: "env:{pem_var}"
email_token_hmac:
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      key: "env:{email_var}"
legacy_email_hash_valid_until: "2027-06-30T00:00:00Z"
password_pepper:
  enabled: false
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      key: "env:{pepper_var}"
smtp_password: "env:{smtp_var}"
"#
    );
    serde_norway::from_str(&yaml).expect("auth_secrets yaml")
}

#[test]
fn parses_plan_yaml_shape_and_redacts_debug() {
    let config = parse_plan_yaml();
    config.validate().expect("valid auth_secrets");
    let debug = format!("{config:?}");
    assert!(debug.contains("[REDACTED"));
    assert!(!debug.contains("email-hmac-secret-value"));
    assert!(!debug.contains("smtp-password-value"));
    assert!(debug.contains("2026-12"));
}

#[test]
fn rejects_missing_active_kid_duplicate_and_short_secret() {
    let missing_active: AuthSecretsConfig = serde_norway::from_str(
        r#"
email_token_hmac:
  active_kid: "missing"
  keys:
    - kid: "other"
      key: "env:UNUSED"
"#,
    )
    .unwrap();
    assert!(missing_active.validate().unwrap_err().contains("does not exist in keys"));

    let duplicate: AuthSecretsConfig = serde_norway::from_str(
        r#"
email_token_hmac:
  active_kid: "a"
  keys:
    - kid: "a"
      key: "env:UNUSED"
    - kid: "a"
      key: "env:UNUSED"
"#,
    )
    .unwrap();
    assert!(duplicate.validate().unwrap_err().contains("duplicate kid"));

    let short_var = unique_env("TEST_AUTH_SHORT");
    std::env::set_var(&short_var, "too-short");
    let short: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
email_token_hmac:
  active_kid: "a"
  keys:
    - kid: "a"
      key: "env:{short_var}"
"#
    ))
    .unwrap();
    assert!(short.validate().unwrap_err().contains("too short"));
}

#[test]
fn password_pepper_disabled_skips_unresolved_reference_and_enabled_requires_it() {
    let disabled: AuthSecretsConfig = serde_norway::from_str(
        r#"
password_pepper:
  enabled: false
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      key: "env:DEFINITELY_NOT_SET_AUTH_PEPPER_TEST"
"#,
    )
    .unwrap();
    disabled.validate().expect("disabled pepper ignored");

    let mut enabled = disabled;
    enabled.password_pepper.as_mut().unwrap().enabled = true;
    assert!(enabled.validate().unwrap_err().contains("environment variable not found"));
}

#[test]
fn token_signing_requires_private_pem_and_supported_algorithm() {
    let var = unique_env("TEST_AUTH_PLAIN");
    std::env::set_var(&var, "plain-secret-value-123456789012345678901234567890");
    let config: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "ES256"
      key: "env:{var}"
"#
    ))
    .unwrap();
    assert!(config.validate().unwrap_err().contains("private key PEM"));

    let bad_alg: AuthSecretsConfig = serde_norway::from_str(
        r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "RS256"
      key: "env:UNUSED"
"#,
    )
    .unwrap();
    assert!(bad_alg.validate().unwrap_err().contains("unsupported algorithm"));
}

#[test]
fn token_signing_rejects_algorithm_mismatch_and_accepts_eddsa() {
    let var = unique_env("TEST_AUTH_EDDSA_PEM");
    std::env::set_var(&var, eddsa_pem());
    let mismatch: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "ES256"
      key: "env:{var}"
"#
    ))
    .unwrap();
    assert!(mismatch.validate().unwrap_err().contains("not a valid ES256 private key PEM"));

    let matched: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "EdDSA"
      key: "env:{var}"
"#
    ))
    .unwrap();
    matched.validate().expect("EdDSA key matches declared algorithm");
}

#[test]
fn production_rejects_sample_or_placeholder_symmetric_secrets() {
    let var = unique_env("TEST_AUTH_SAMPLE_SECRET");
    std::env::set_var(&var, "CHANGE_ME-example-sample-placeholder-0123456789abcdef");
    let config: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "env:{var}"
legacy_email_hash_valid_until: "2027-06-30T00:00:00Z"
allow_local_secret_refs: true
"#
    ))
    .unwrap();
    config.validate_with_production(false).expect("non-production keeps compatibility");
    let error = config.validate_with_production(true).unwrap_err();
    assert!(error.contains("sample/default secret"), "{error}");

    let weak_var = unique_env("TEST_AUTH_WEAK_SECRET");
    std::env::set_var(&weak_var, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    let weak: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "env:{weak_var}"
legacy_email_hash_valid_until: "2027-06-30T00:00:00Z"
allow_local_secret_refs: true
"#
    ))
    .unwrap();
    assert!(weak.validate_with_production(true).unwrap_err().contains("too weak for production"));
}

#[test]
fn kid_charset_is_validated_and_old_email_hash_requires_deadline() {
    let pem_var = unique_env("TEST_AUTH_SIGNING_KID_CHARSET");
    std::env::set_var(&pem_var, es256_pem());
    for bad_kid in ["bad kid", "kid/1", "kid:1", &"a".repeat(65)] {
        let bad: AuthSecretsConfig = serde_norway::from_str(&format!(
            r#"
token_signing:
  active_kid: "{bad_kid}"
  keys:
    - kid: "{bad_kid}"
      algorithm: "ES256"
      key: "env:{pem_var}"
"#
        ))
        .unwrap();
        assert!(bad.validate().unwrap_err().contains("[A-Za-z0-9._-]{1,64}"), "kid '{bad_kid}' must be rejected");
    }
    let ok: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
token_signing:
  active_kid: "2026.12_a-b"
  keys:
    - kid: "2026.12_a-b"
      algorithm: "ES256"
      key: "env:{pem_var}"
"#
    ))
    .unwrap();
    ok.validate().expect("valid kid charset");
    std::env::remove_var(&pem_var);

    let email_var = unique_env("TEST_AUTH_EMAIL_DEADLINE");
    std::env::set_var(&email_var, "email-hmac-secret-value-12345678901234567890");
    let missing_deadline: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "env:{email_var}"
"#
    ))
    .unwrap();
    assert!(missing_deadline.validate().unwrap_err().contains("legacy_email_hash_valid_until is required"));

    let invalid_deadline: AuthSecretsConfig = serde_norway::from_str(&format!(
        r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "env:{email_var}"
legacy_email_hash_valid_until: "not-a-timestamp"
"#
    ))
    .unwrap();
    assert!(invalid_deadline.validate().unwrap_err().contains("RFC3339"));
    std::env::remove_var(&email_var);
}

#[test]
fn allow_legacy_hs256_defaults_false_and_can_be_enabled_for_migration() {
    let pem_var = unique_env("TEST_AUTH_SIGNING_PEM_STRICT");
    std::env::set_var(&pem_var, es256_pem());
    let base = format!(
        r#"
token_signing:
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      algorithm: "ES256"
      key: "env:{pem_var}"
allow_local_secret_refs: true
"#
    );
    let strict: AuthSecretsConfig = serde_norway::from_str(&base).expect("strict yaml");
    assert!(!strict.allow_legacy_hs256);
    strict.validate_with_production(true).expect("strict token_signing valid");

    let migration: AuthSecretsConfig =
        serde_norway::from_str(&format!("{base}allow_legacy_hs256: true\n")).expect("migration yaml");
    assert!(migration.allow_legacy_hs256);
    migration.validate_with_production(true).expect("migration token_signing valid");
    std::env::remove_var(&pem_var);
}

#[cfg(unix)]
#[test]
fn kms_and_hsm_references_resolve_through_external_resolver() {
    use std::os::unix::fs::PermissionsExt;

    let resolver_path =
        std::env::temp_dir().join(format!("auth-secret-resolver-{}-{}.sh", std::process::id(), unique_env("R")));
    std::fs::write(
            &resolver_path,
            "#!/bin/sh\ncase \"$1\" in\n  kms:test:key) printf 'kms-resolved-secret-123456789012345678901234' ;;\n  hsm:test:key) printf 'hsm-resolved-secret-123456789012345678901234' ;;\n  *) exit 3 ;;\nesac\n",
        )
        .expect("write resolver");
    let mut permissions = std::fs::metadata(&resolver_path).expect("metadata").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&resolver_path, permissions).expect("chmod");

    let previous = std::env::var("SYNAPSE_AUTH_SECRETS_RESOLVER").ok();
    std::env::set_var("SYNAPSE_AUTH_SECRETS_RESOLVER", &resolver_path);
    assert_eq!(
        SecretRef("kms:test:key".to_string()).resolve().unwrap(),
        "kms-resolved-secret-123456789012345678901234"
    );
    assert_eq!(
        SecretRef("hsm:test:key".to_string()).resolve().unwrap(),
        "hsm-resolved-secret-123456789012345678901234"
    );
    assert!(SecretRef("kms:test:missing".to_string()).resolve().unwrap_err().contains("exited with status"));
    assert!(SecretRef("kms:".to_string()).resolve().unwrap_err().contains("reference is empty"));

    let kms_config: AuthSecretsConfig = serde_norway::from_str(
        r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "kms:test:key"
legacy_email_hash_valid_until: "2027-06-30T00:00:00Z"
"#,
    )
    .expect("kms config");
    kms_config.validate_with_production(true).expect("kms reference allowed in production");

    let local_config: AuthSecretsConfig = serde_norway::from_str(
        r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "file:/tmp/not-active-in-production"
legacy_email_hash_valid_until: "2027-06-30T00:00:00Z"
"#,
    )
    .expect("local config");
    let err = local_config.validate_with_production(true).expect_err("local ref must be rejected");
    assert!(err.contains("rejected in production"), "{err}");

    std::env::remove_var("SYNAPSE_AUTH_SECRETS_RESOLVER");
    assert!(SecretRef("kms:test:key".to_string()).resolve().unwrap_err().contains("SYNAPSE_AUTH_SECRETS_RESOLVER"));
    if let Some(previous) = previous {
        std::env::set_var("SYNAPSE_AUTH_SECRETS_RESOLVER", previous);
    }
    let _ = std::fs::remove_file(&resolver_path);
}

#[test]
fn secret_ref_expands_env_placeholder_defaults() {
    std::env::remove_var("SYNAPSE_STAGE1_TEST_KEY_REF");
    let reference = SecretRef("${SYNAPSE_STAGE1_TEST_KEY_REF:-kms:stage1:default}".to_string());
    assert_eq!(reference.source_kind(), "kms_or_hsm");
    assert!(reference.is_external_provider());
}
