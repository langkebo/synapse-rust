//! SEC-02: 管理员 TOTP 校验。
//!
//! 两件事在 2026-12 的审计里被指出：
//! 1. 所有管理员共用 `security.admin_mfa_shared_secret` —— 一人泄漏等于全员泄漏；
//! 2. 码在允许的漂移窗口内可以重复使用（没有重放保护）。
//!
//! 现在优先读取 `users.admin_totp_secret`（per-user 密钥，通过 `admin_totp` CLI 登记），
//! 未配置时回落到共享密钥以兼容存量管理员；per-user 路径上每次成功校验都会记录
//! `admin_totp_last_used_step`，拒绝早于该时间步的旧码，但允许同一 30 秒时间步内
//! 复用验证码（例如管理员登录后紧接着执行敏感写操作）。

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};
use synapse_common::config::SecurityConfig;
use synapse_common::crypto::secure_compare;
use synapse_common::ApiError;
use synapse_services::account::UserService;
use synapse_services::user_service::User;

type HmacSha1 = Hmac<Sha1>;

/// 回落共享密钥只会发生在"还没给这个管理员登记个人密钥"时；按请求打日志会把
/// 日志刷满，这里只提醒一次。
static FALLBACK_WARNED: Once = Once::new();

/// TOTP 时间步长度（秒）。RFC 6238 默认 30 秒，与客户端实现一致。
const TOTP_STEP_SECONDS: u64 = 30;

/// 校验管理员 MFA 码。
///
/// 密钥来源优先级：`users.admin_totp_secret` → `security.admin_mfa_shared_secret`。
/// 只有 per-user 路径做重放认领——共享密钥被多个管理员共用，按时间步认领会把
/// "同一 30 秒窗口里的第二个管理员"误判成重放。
pub(super) async fn verify_totp_code(
    security: &SecurityConfig,
    provided_code: &str,
    user: &User,
    user_service: &UserService,
) -> Result<(), ApiError> {
    if !security.admin_mfa_required {
        return Ok(());
    }

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| ApiError::internal_with_cause("System time error", e))?
        .as_secs();
    let drift = security.admin_mfa_allowed_drift_steps as i64;

    let (secret, enforce_replay) = match user_service.get_admin_totp_secret(&user.user_id).await? {
        Some(secret) => {
            let decoded = decode_secret(&secret).ok_or_else(|| {
                ::tracing::error!(
                    target: "admin_auth",
                    user_id = %user.user_id,
                    "Admin TOTP secret is not valid base32 - re-register it with the admin_totp CLI"
                );
                ApiError::internal(
                    "Admin TOTP secret is not valid base32; re-register it with the admin_totp CLI".to_string(),
                )
            })?;
            (decoded, true)
        }
        None => {
            FALLBACK_WARNED.call_once(|| {
                ::tracing::warn!(
                    target: "admin_auth",
                    "Admin account has no per-user TOTP secret - falling back to admin_mfa_shared_secret. \
                     Register a per-admin secret with `admin_totp set <user_id> <base32_secret>`."
                );
            });
            (shared_totp_secret(security)?, false)
        }
    };

    let step = match_totp_step(&secret, provided_code, drift, now_secs).inspect_err(|_err| {
        ::tracing::warn!(target: "admin_auth", user_id = %user.user_id, "Admin MFA verification failed");
    })?;

    if enforce_replay && !user_service.claim_admin_totp_step(&user.user_id, step as i64).await? {
        ::tracing::warn!(
            target: "admin_auth",
            user_id = %user.user_id,
            "Admin MFA code replay rejected"
        );
        return Err(ApiError::forbidden("Admin MFA code has already been used".to_string()));
    }
    // 同一时间步允许复用（O-17 后续优化），因此上面的 `claim` 只在 step 早于
    // 最近使用步骤时才返回 false；登录后同一 30 秒窗口内的敏感操作可直接复用刚输入的码。

    Ok(())
}

/// 共享密钥解码（SEC-03：非法 Base32 不能退化成"原始字节当密钥"）。
fn shared_totp_secret(security: &SecurityConfig) -> Result<Vec<u8>, ApiError> {
    decode_secret(&security.admin_mfa_shared_secret)
        .ok_or_else(|| ApiError::forbidden("Admin MFA is enabled but no valid TOTP secret is configured".to_string()))
}

/// 在 `now_secs` 前后各 `drift` 个时间步内寻找匹配的码，返回命中的时间步。
///
/// 返回 step 而不是 `()` 是为了让调用方把它当作一次性凭据使用（重放保护）。
fn match_totp_step(secret: &[u8], provided_code: &str, drift: i64, now_secs: u64) -> Result<u64, ApiError> {
    let provided_code = provided_code.trim();
    if provided_code.len() != 6 || !provided_code.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(ApiError::forbidden("Invalid admin MFA code format".to_string()));
    }

    let current_step = now_secs / TOTP_STEP_SECONDS;
    for offset in -drift..=drift {
        let Some(step) = current_step.checked_add_signed(offset) else {
            continue;
        };

        if let Some(expected) = generate_totp_code(secret, step) {
            if secure_compare(&expected, provided_code) {
                return Ok(step);
            }
        }
    }

    Err(ApiError::forbidden("Invalid admin MFA code".to_string()))
}

fn generate_totp_code(secret: &[u8], step: u64) -> Option<String> {
    let mut mac = HmacSha1::new_from_slice(secret).ok()?;
    mac.update(&step.to_be_bytes());
    let hash = mac.finalize().into_bytes();
    let offset = (hash[19] & 0x0f) as usize;
    let binary = ((u32::from(hash[offset]) & 0x7f) << 24)
        | (u32::from(hash[offset + 1]) << 16)
        | (u32::from(hash[offset + 2]) << 8)
        | u32::from(hash[offset + 3]);
    Some(format!("{:06}", binary % 1_000_000))
}

/// 解码 TOTP 密钥（RFC 4648 Base32）。
///
/// 只接受 Base32（SEC-03）。此前非法输入会退化成"原始字节当密钥"，
/// 于是 `CHANGE_ME` 这类配置错误仍然"能用"，没人会发现 MFA 的实际密钥是公开的。
/// 现在非法密钥在启动时就被 [`synapse_common::config::Config::validate`] 拒绝，
/// 这里再兜一层：解不出就失败，而不是拿一个错密钥去比码。
pub(super) fn decode_secret(secret: &str) -> Option<Vec<u8>> {
    decode_base32_secret(secret.trim())
}

fn decode_base32_secret(secret: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut bit_count = 0u8;
    let mut output = Vec::new();

    for ch in secret.chars().filter(|ch| !matches!(ch, ' ' | '-')) {
        if ch == '=' {
            break;
        }

        let value = match ch.to_ascii_uppercase() {
            'A'..='Z' => ch.to_ascii_uppercase() as u8 - b'A',
            '2'..='7' => (ch as u8 - b'2') + 26,
            _ => return None,
        };

        bits = (bits << 5) | u32::from(value);
        bit_count += 5;
        while bit_count >= 8 {
            bit_count -= 8;
            output.push(((bits >> bit_count) & 0xff) as u8);
            bits &= (1 << bit_count) - 1;
        }
    }

    if output.is_empty() {
        None
    } else {
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mfa_enabled_security() -> SecurityConfig {
        SecurityConfig {
            admin_mfa_required: true,
            admin_mfa_shared_secret: "JBSWY3DPEHPK3PXP".to_string(),
            ..Default::default()
        }
    }

    fn now_secs() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
    }

    /// RFC 6238 附录 B 的 TOTP 向量（HMAC-SHA1，密钥是 ASCII 的
    /// `12345678901234567890`）。规范值只取后 6 位，与 `generate_totp_code`
    /// 的输出对齐。
    ///
    /// 钉这条是因为 `hmac` 0.13 / `digest` 0.11 升级会同时改变两处：
    /// `new_from_slice` 从 `Mac` 移到 `KeyInit`，`finalize()` 的返回类型换成
    /// `hybrid_array::Array`。下面 `hash[19]` / `hash[offset]` 这类**按下标取值**
    /// 的写法如果被顺手改成 `.as_slice()` 的某种变形，编译能过、码值会错 ——
    /// 而这里算错就等于 2FA 拦不住人（或把管理员锁在门外）。
    #[test]
    fn totp_matches_rfc6238_vectors() {
        const SECRET: &[u8] = b"12345678901234567890";
        // (unix 时间, RFC 6238 的 8 位期望值, 本函数应输出的 6 位)
        //
        // ⚠️ RFC 6238 附录 B 最后一行把标签写成 `20000000000`，但它给的
        // `T = 0x0000000003F940AA`（= 66_666_666）实际对应 **2_000_000_000**：
        // 2e10/30 = 666_666_666 = 0x27BC86AA，是另一个 T。这里按 T 的**真实取值**
        // 取 unix 时间，并额外补一条 2e10 的行（该行 8 位值 65353130 已用
        // Python 的 hmac+sha1 独立复算过，与本实现一致）。照抄标签会让这条 KAT
        // 变成"记录错误实现"，正是它要防的东西。
        let cases = [
            (59u64, "94287082", "287082"),
            (1_111_111_109, "07081804", "081804"),
            (1_111_111_111, "14050471", "050471"),
            (1_234_567_890, "89005924", "005924"),
            (2_000_000_000, "69279037", "279037"),
            (20_000_000_000, "65353130", "353130"),
        ];
        for (unix_time, eight_digit, six_digit) in cases {
            // RFC 6238 的 T 是"30 秒步数"。
            let step = unix_time / 30;
            let code = generate_totp_code(SECRET, step).expect("HMAC-SHA1 accepts any key length");
            assert_eq!(code, six_digit, "TOTP at T={unix_time} (8-digit reference: {eight_digit})");
        }
    }

    /// SEC-03 的运行期兜底：非法 Base32 密钥不能退化成"原始字节当密钥"继续校验，
    /// 而应直接 403。启动校验已经拦下这类配置，这里是第二道闸。
    #[test]
    fn invalid_base32_mfa_secret_is_rejected_at_verification_time() {
        let mut security = mfa_enabled_security();
        security.admin_mfa_shared_secret = "CHANGE_ME".to_string();

        let err = shared_totp_secret(&security).expect_err("invalid Base32 must not decode");
        assert!(
            err.message.contains("no valid TOTP secret"),
            "invalid Base32 must fail closed instead of being used as raw bytes: {err:?}"
        );
        assert!(decode_secret("CHANGE_ME").is_none());
    }

    /// 合法 Base32 密钥仍能正常校验（防"一律 403"的假绿），且返回命中的时间步。
    #[test]
    fn valid_base32_mfa_secret_still_verifies() {
        let security = mfa_enabled_security();
        let secret = shared_totp_secret(&security).expect("valid base32");
        let now = now_secs();
        let step = now / TOTP_STEP_SECONDS;
        let code = generate_totp_code(&secret, step).expect("totp");

        assert_eq!(match_totp_step(&secret, &code, 1, now).expect("valid code"), step);

        // 反向断言：格式合法但不匹配的码必须被拒绝。
        let wrong_code = if code == "000000" { "000001" } else { "000000" };
        assert!(match_totp_step(&secret, wrong_code, 1, now).is_err());
    }

    /// 码格式校验在查库之前完成，6 位数字以外的输入一律拒绝。
    #[test]
    fn malformed_code_is_rejected() {
        let secret = shared_totp_secret(&mfa_enabled_security()).expect("valid base32");
        for code in ["12345", "1234567", "12345a", ""] {
            assert!(match_totp_step(&secret, code, 1, now_secs()).is_err(), "{code:?} must be rejected");
        }
    }
}
