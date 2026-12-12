//! `admin_totp` - 管理员 per-user TOTP 密钥登记工具（SEC-02）。
//!
//! 用法：
//! ```bash
//! DATABASE_URL=postgres://user:pass@host:5432/db cargo run --bin admin_totp -- set  @admin:example.com JBSWY3DPEHPK3PXP
//! DATABASE_URL=postgres://user:pass@host:5432/db cargo run --bin admin_totp -- show @admin:example.com
//! DATABASE_URL=postgres://user:pass@host:5432/db cargo run --bin admin_totp -- clear @admin:example.com
//! ```
//!
//! ## 为什么是 CLI 而不是管理 API
//!
//! 登记 2FA 种子等价于"给这个账号绑定一个新的第二因素"。一旦做成管理 HTTP 端点，
//! 任何拿到管理 access token 的攻击者都能顺手把自己的 TOTP 绑上去，从而把 MFA
//! 变成自己的通关凭证；CLI 需要主机级访问，把这个动作留在运维边界内。
//!
//! `show` 只回显"是否已配置"，不打印密钥本身：终端历史、CI 日志、`ps` 输出
//! 都是种子泄漏的常见通道。
//!
//! ## 回落语义
//!
//! `clear` 之后该管理员回落到 `security.admin_mfa_shared_secret`（存量兼容），
//! 不会因为没登记个人密钥而无法登录。

use std::process::ExitCode;
use std::time::Duration;

use sqlx::postgres::{PgPool, PgPoolOptions};

const USAGE: &str = "\
Usage:
  admin_totp set   <user_id> <base32_secret>   register a per-admin TOTP secret
  admin_totp show  <user_id>                   report whether a secret is registered
  admin_totp clear <user_id>                   remove the secret (fall back to shared secret)

Requires DATABASE_URL.";

#[tokio::main]
async fn main() -> ExitCode {
    // CODE-01b：`src/bin/` 的每个入口都必须**在 main 第一件事**校验 TOKEN_HASH_SECRET。
    // 本工具会经 `hash_token` 间接依赖它（`--bin` 与主服务共享同一 hash 路径），
    // release 构建缺 secret 时若不在此提前退出，会在第一次调用处 panic，
    // 表现为"跑到一半崩"而不是"启动即拒绝"。
    synapse_rust::common::crypto::ensure_token_hash_secret_or_exit("admin_totp");

    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let Some(user_id) = args.next() else {
        eprintln!("ERROR: missing <user_id>\n\n{USAGE}");
        return ExitCode::from(2);
    };

    let outcome: Result<(), String> = match command.as_str() {
        "set" => match args.next() {
            Some(raw_secret) => match normalize_secret(&raw_secret) {
                Ok(secret) => set_secret(&user_id, &secret).await,
                Err(error) => Err(error),
            },
            None => Err(format!("missing <base32_secret>\n\n{USAGE}")),
        },
        "show" => show_secret(&user_id).await,
        "clear" => clear_secret(&user_id).await,
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    };

    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ERROR: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn connect() -> Result<PgPool, String> {
    let database_url =
        std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL environment variable is not set".to_string())?;
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&database_url)
        .await
        .map_err(|e| format!("failed to connect to database: {e}"))
}

/// 规范化并校验 Base32 密钥。
///
/// 只接受 RFC 4648 Base32（A-Z、2-7，可带 `=` 填充与空格/`-` 分隔符）——与
/// `synapse_common::config` 对 `admin_mfa_shared_secret` 的启动校验同一口径。
/// 在这里拦下非法值，比让管理员带着一个解不出来的种子被锁在门外要好。
fn normalize_secret(raw: &str) -> Result<String, String> {
    let compact: String = raw.chars().filter(|ch| !matches!(ch, ' ' | '-')).map(|ch| ch.to_ascii_uppercase()).collect();
    let body = compact.trim_end_matches('=');

    if body.len() < 16 {
        return Err("secret is too short: need at least 16 Base32 characters (10 bytes)".to_string());
    }
    if let Some(invalid) = body.chars().find(|ch| !matches!(ch, 'A'..='Z' | '2'..='7')) {
        return Err(format!("invalid Base32 character {invalid:?}: expected A-Z and 2-7"));
    }

    Ok(body.to_string())
}

async fn set_secret(user_id: &str, secret: &str) -> Result<(), String> {
    let pool = connect().await?;
    // 轮换密钥时清空重放计数：新种子的时间步与旧种子无关，沿用旧计数会把
    // 当前 30 秒窗口里的合法码当成"重放"。
    let result = sqlx::query!(
        r#"
        UPDATE users
        SET admin_totp_secret = $1, admin_totp_last_used_step = NULL
        WHERE user_id = $2 AND is_admin
        "#,
        secret,
        user_id
    )
    .execute(&pool)
    .await
    .map_err(|e| format!("failed to update user: {e}"))?;

    if result.rows_affected() == 0 {
        return Err(format!("admin user {user_id} not found (or is_admin is false)"));
    }
    println!("Registered per-user TOTP secret for {user_id}.");
    Ok(())
}

async fn show_secret(user_id: &str) -> Result<(), String> {
    let pool = connect().await?;
    let row = sqlx::query!(
        r#"
        SELECT COALESCE(is_admin, FALSE) AS "is_admin!", admin_totp_secret IS NOT NULL AS "configured!",
               admin_totp_last_used_step
        FROM users
        WHERE user_id = $1
        "#,
        user_id
    )
    .fetch_optional(&pool)
    .await
    .map_err(|e| format!("failed to read user: {e}"))?
    .ok_or_else(|| format!("user {user_id} not found"))?;

    if !row.is_admin {
        println!("{user_id} is not an admin; MFA settings do not apply to it.");
    }
    println!(
        "{user_id}: per-user TOTP secret {} (last used step: {})",
        if row.configured { "is registered" } else { "is NOT registered (falls back to shared secret)" },
        row.admin_totp_last_used_step.map_or_else(|| "none".to_string(), |step| step.to_string()),
    );
    Ok(())
}

async fn clear_secret(user_id: &str) -> Result<(), String> {
    let pool = connect().await?;
    let result = sqlx::query!(
        r#"
        UPDATE users
        SET admin_totp_secret = NULL, admin_totp_last_used_step = NULL
        WHERE user_id = $1
        "#,
        user_id
    )
    .execute(&pool)
    .await
    .map_err(|e| format!("failed to update user: {e}"))?;

    if result.rows_affected() == 0 {
        return Err(format!("user {user_id} not found"));
    }
    println!("Cleared per-user TOTP secret for {user_id}; it now uses the shared secret.");
    Ok(())
}
