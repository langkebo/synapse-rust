//! JWT Claims struct and builder used by the auth subsystem.

use serde::{Deserialize, Serialize};

/// JWT Claims structure used for authentication tokens.
/// Moved to common to resolve circular dependency between cache and auth modules.
#[derive(Debug, Serialize, Deserialize, Clone)]
/// Represents Claims.
pub struct Claims {
    /// `sub` field.
    pub sub: String,
    /// `user_id` field.
    pub user_id: String,
    /// `jti` field.
    pub jti: String,
    #[serde(rename = "admin")]
    /// `is_admin` field.
    pub is_admin: bool,
    /// `exp` field.
    pub exp: i64,
    /// `iat` field.
    pub iat: i64,
    /// B-07: 毫秒级签发时间，用于关闭 `user:logout_all` 秒级边界绕过；旧 token 无此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// `iat_ms` field.
    pub iat_ms: Option<i64>,
    /// `device_id` field.
    pub device_id: Option<String>,
    /// P1-18: JWT issuer claim — prevents token confusion when jwt_secret is reused across services.
    #[serde(skip_serializing_if = "Option::is_none")]
    /// `iss` field.
    pub iss: Option<String>,
    /// P1-18: JWT audience claim — ensures token is only accepted by the intended server.
    #[serde(skip_serializing_if = "Option::is_none")]
    /// `aud` field.
    pub aud: Option<String>,
    /// MSC4190: the application service that impersonated this user, if any.
    /// Set only on tokens minted through `m.login.application_service`; lets
    /// appservices manage devices without user-interactive auth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// `appservice_id` field.
    pub appservice_id: Option<String>,
}

/// Builder for constructing [`Claims`] with consistent defaults.
pub struct ClaimsBuilder {
    sub: Option<String>,
    user_id: Option<String>,
    jti: Option<String>,
    is_admin: bool,
    exp: Option<i64>,
    iat: Option<i64>,
    iat_ms: Option<i64>,
    device_id: Option<String>,
    iss: Option<String>,
    aud: Option<String>,
    appservice_id: Option<String>,
}

/// Error returned by [`ClaimsBuilder::build`] when a required claim is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimsBuildError(&'static str);

impl std::fmt::Display for ClaimsBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ClaimsBuildError {}

impl ClaimsBuilder {
    /// Constructs a new instance.
    pub fn new() -> Self {
        Self {
            sub: None,
            user_id: None,
            jti: None,
            is_admin: false,
            exp: None,
            iat: None,
            iat_ms: None,
            device_id: None,
            iss: None,
            aud: None,
            appservice_id: None,
        }
    }

    // reason: `sub` 是链式构建器（消费 self、无返回值语义），不是 `Sub` trait 实现
    #[allow(clippy::should_implement_trait)]
    /// Subtracts the given delta.
    pub fn sub(mut self, sub: impl Into<String>) -> Self {
        self.sub = Some(sub.into());
        self
    }

    /// Users the id.
    pub fn user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// Performs jti.
    pub fn jti(mut self, jti: impl Into<String>) -> Self {
        self.jti = Some(jti.into());
        self
    }

    /// Returns true if admin.
    pub fn is_admin(mut self, is_admin: bool) -> Self {
        self.is_admin = is_admin;
        self
    }

    /// Performs exp.
    pub fn exp(mut self, exp: i64) -> Self {
        self.exp = Some(exp);
        self
    }

    /// Performs iat.
    pub fn iat(mut self, iat: i64) -> Self {
        self.iat = Some(iat);
        self
    }

    /// Sets the millisecond-precision issuance timestamp.
    pub fn iat_ms(mut self, iat_ms: i64) -> Self {
        self.iat_ms = Some(iat_ms);
        self
    }

    /// Devices the id.
    pub fn device_id(mut self, device_id: Option<String>) -> Self {
        self.device_id = device_id;
        self
    }

    /// P1-18: Set the JWT issuer claim (typically the server_name).
    pub fn iss(mut self, iss: impl Into<String>) -> Self {
        self.iss = Some(iss.into());
        self
    }

    /// P1-18: Set the JWT audience claim (typically the server_name).
    pub fn aud(mut self, aud: impl Into<String>) -> Self {
        self.aud = Some(aud.into());
        self
    }

    /// MSC4190: Record the application service that impersonated the user.
    pub fn appservice_id(mut self, appservice_id: Option<String>) -> Self {
        self.appservice_id = appservice_id;
        self
    }

    /// Builds the configured value.
    ///
    /// Returns an error instead of panicking when `sub` or `exp` is unset.
    pub fn build(self) -> Result<Claims, ClaimsBuildError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let now = now_ms / 1000;
        let explicit_iat = self.iat;
        let iat = explicit_iat.unwrap_or(now);
        let iat_ms =
            self.iat_ms.or_else(|| Some(if explicit_iat.is_some() { iat.saturating_mul(1000) } else { now_ms }));
        let sub = self.sub.ok_or(ClaimsBuildError("ClaimsBuilder: sub is required"))?;
        let exp = self.exp.ok_or(ClaimsBuildError("ClaimsBuilder: exp is required"))?;
        Ok(Claims {
            sub: sub.clone(),
            user_id: self.user_id.unwrap_or(sub),
            jti: self.jti.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            is_admin: self.is_admin,
            exp,
            iat,
            iat_ms,
            device_id: self.device_id,
            iss: self.iss,
            aud: self.aud,
            appservice_id: self.appservice_id,
        })
    }
}

impl Default for ClaimsBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_builder_minimal() {
        let claims = ClaimsBuilder::new().sub("@alice:ex.com").exp(9999999999).build().expect("valid claims");
        assert_eq!(claims.sub, "@alice:ex.com");
        assert_eq!(claims.user_id, "@alice:ex.com"); // defaults to sub
        assert!(!claims.is_admin);
        assert_eq!(claims.exp, 9999999999);
        assert!(claims.iat > 0);
        assert!(claims.device_id.is_none());
    }

    #[test]
    fn claims_builder_full() {
        let claims = ClaimsBuilder::new()
            .sub("@alice:ex.com")
            .user_id("@alice:ex.com")
            .jti("jti-123")
            .is_admin(true)
            .exp(9999999999)
            .iat(1000000)
            .device_id(Some("DEVICE1".into()))
            .iss("ex.com")
            .aud("ex.com")
            .build()
            .expect("valid claims");
        assert_eq!(claims.sub, "@alice:ex.com");
        assert_eq!(claims.user_id, "@alice:ex.com");
        assert_eq!(claims.jti, "jti-123");
        assert!(claims.is_admin);
        assert_eq!(claims.exp, 9999999999);
        assert_eq!(claims.iat, 1000000);
        assert_eq!(claims.device_id, Some("DEVICE1".into()));
        assert_eq!(claims.iss, Some("ex.com".into()));
        assert_eq!(claims.aud, Some("ex.com".into()));
    }

    #[test]
    fn claims_builder_user_id_falls_back_to_sub() {
        let claims = ClaimsBuilder::new().sub("@bob:ex.com").exp(9999999999).build().expect("valid claims");
        assert_eq!(claims.user_id, "@bob:ex.com");
    }

    #[test]
    fn claims_builder_jti_auto_generated() {
        let claims = ClaimsBuilder::new().sub("@alice:ex.com").exp(9999999999).build().expect("valid claims");
        // jti should be a valid UUID
        assert!(uuid::Uuid::parse_str(&claims.jti).is_ok());
    }

    #[test]
    fn claims_builder_iat_defaults_to_now() {
        let now = chrono::Utc::now().timestamp();
        let claims = ClaimsBuilder::new().sub("@alice:ex.com").exp(9999999999).build().expect("valid claims");
        assert!((claims.iat - now).abs() < 5);
    }

    #[test]
    fn claims_builder_is_admin_defaults_false() {
        let claims = ClaimsBuilder::new().sub("@alice:ex.com").exp(9999999999).build().expect("valid claims");
        assert!(!claims.is_admin);
    }

    #[test]
    fn claims_serialization_roundtrip() {
        let claims = ClaimsBuilder::new()
            .sub("@alice:ex.com")
            .jti("jti-1")
            .is_admin(false)
            .exp(9999999999)
            .iat(1000000)
            .build()
            .expect("valid claims");
        let json = serde_json::to_string(&claims).unwrap();
        let deserialized: Claims = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.sub, claims.sub);
        assert_eq!(deserialized.jti, claims.jti);
        assert_eq!(deserialized.exp, claims.exp);
    }

    #[test]
    fn claims_serialization_skips_none_optional_fields() {
        let claims = ClaimsBuilder::new().sub("@alice:ex.com").exp(9999999999).build().expect("valid claims");
        let json = serde_json::to_string(&claims).unwrap();
        // iss and aud have skip_serializing_if, device_id does not
        assert!(!json.contains("\"iss\""));
        assert!(!json.contains("\"aud\""));
    }

    #[test]
    fn claims_build_errors_when_required_claims_missing() {
        assert!(ClaimsBuilder::new().exp(9999999999).build().is_err());
        assert!(ClaimsBuilder::new().sub("@alice:ex.com").build().is_err());
    }

    #[test]
    fn claims_default_builder() {
        let builder = ClaimsBuilder::default();
        assert!(builder.sub.is_none());
        assert!(builder.user_id.is_none());
        assert!(!builder.is_admin);
    }
}
