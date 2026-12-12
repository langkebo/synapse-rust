//! MSC4195 — LiveKit token 派生与签发。
//!
//! 本模块只做**纯计算**：不碰网络、不碰数据库、不读时钟之外的全局状态，
//! 因此可以被测试向量逐字节校验（见本文件 `tests` 与
//! `docs/synapse-rust/UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5.2.7.2）。
//!
//! ## 规范来源
//!
//! - 派生规则：`proposals/4195-matrixrtc-livekit.md` 的
//!   *LiveKit room names* / *LiveKit participant identities* / *Hash derivation test vectors*
//! - claims：同文的 *Access token properties* 与示例 payload
//!
//! ## 为什么必须用 Canonical JSON
//!
//! 规范 Alternatives 一节明确否定了「用分隔符拼接」的做法（会被输入里的分隔符注入）。
//! JSON 数组 + Canonical JSON 让 `["a","b"]` 与 `["a\" ,\"b"]` 这类构造无法混淆。

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::canonical_json::canonical_json;

/// LiveKit JWT 的默认有效期（秒）。
///
/// 规范未强制具体时长，只要求「在 token 撤销未落地前用足够短的 `exp`」。
/// 参考实现用 1 小时，与之对齐。
pub const DEFAULT_LIVEKIT_TOKEN_TTL_SECS: i64 = 3600;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, thiserror::Error)]
/// Errors produced by the LiveKit token helpers.
pub enum LivekitTokenError {
    /// Canonical JSON serialization failed (should not happen for string arrays).
    #[error("canonical JSON serialization failed: {0}")]
    CanonicalJson(String),
    /// The API secret was empty (misconfiguration; `MatrixRtcConfig::validate` catches it).
    #[error("livekit api secret is empty")]
    EmptySecret,
    /// JSON serialization of the JWT header/payload failed.
    #[error("livekit jwt serialization failed: {0}")]
    Serialize(String),
}

/// `Base64( SHA256( Canonicalize( [ room_id, slot_id ] ) ) )` —— 无填充。
///
/// 用于给 LiveKit 的 room name 做伪名化，避免把 Matrix 房间 ID 与 slot ID
/// 泄漏给 SFU。
pub fn livekit_room_name(room_id: &str, slot_id: &str) -> Result<String, LivekitTokenError> {
    hash_canonical_pair(room_id, slot_id)
}

/// `Base64( SHA256( Canonicalize( [ sender, member_id ] ) ) )` —— 无填充。
///
/// 规范里这两项的语义是 `m.rtc.member` 事件的 **`sender`** 与 **`member.id`**。
/// 把 `sender` 纳入输入的用意：用户只能冒充**自己**名下某个 `member.id`，
/// 无法冒充他人。又因 `member.id` 每次加入都会重新随机生成，
/// 参与者标识也会随之轮换。
pub fn livekit_participant_identity(sender: &str, member_id: &str) -> Result<String, LivekitTokenError> {
    hash_canonical_pair(sender, member_id)
}

/// 两个字符串 → Canonical JSON 数组 → UTF-8 → SHA-256 → unpadded base64。
fn hash_canonical_pair(first: &str, second: &str) -> Result<String, LivekitTokenError> {
    let array = serde_json::json!([first, second]);
    let canonical = canonical_json(&array).map_err(|e| LivekitTokenError::CanonicalJson(e.to_string()))?;

    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    Ok(STANDARD_NO_PAD.encode(hasher.finalize()))
}

/// JWT 的 `video` 授权片段（MSC4195 *Access token properties*）。
///
/// 字段取值为规范要求的固定组合，唯一可变的是 `canPublish`：
/// 规范要求**本机用户**必须为 `true`；远端用户的 `SHOULD` 为 `true`
/// 但服务端可自行限制。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoGrant {
    /// LiveKit room name（`livekit_room_name` 的输出）。
    pub room: String,
    /// 是否能发布音视频。
    pub can_publish: bool,
}

impl VideoGrant {
    /// 序列化为 JWT 的 `video` 对象。
    ///
    /// 注意 `roomCreate` 必须是 `false` —— 该权限同时允许持有者**删除任意**
    /// LiveKit 房间并踢出所有参与者，是一个 DoS 面；建房只由 homeserver 预建。
    /// `hidden` 必须是 `false`，否则参与者可潜伏窃听。
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "room": self.room,
            "roomCreate": false,
            "roomJoin": true,
            "canPublish": self.can_publish,
            "canSubscribe": true,
            "canUpdateOwnMetadata": false,
            "hidden": false,
        })
    }
}

/// 一个已签好的 LiveKit 访问令牌。
#[derive(Debug, Clone)]
pub struct LivekitToken {
    /// 完整的 JWT 字符串（`header.payload.signature`）。
    pub jwt: String,
    /// 过期时刻（Unix 秒），便于调用方设置缓存头或日志。
    pub exp: i64,
}

/// 签发 LiveKit JWT（HS256）。
///
/// # 参数
/// - `api_key`：LiveKit 的 API key，同时作为 JWT 的 `iss`
/// - `api_secret`：HS256 的签名密钥
/// - `participant_identity`：`livekit_participant_identity` 的输出（作为 `sub`）
/// - `grant`：`video` 授权
/// - `now_secs`：当前时刻（Unix 秒）；显式传入以便测试可复现
///
/// # 规范对齐
/// `nbf` 取 `now_secs`（规范**要求**为当前时刻，因为 token 撤销依赖 `nbf`）。
/// `exp` 取 `now_secs + DEFAULT_LIVEKIT_TOKEN_TTL_SECS`。
pub fn sign_livekit_jwt(
    api_key: &str,
    api_secret: &str,
    participant_identity: &str,
    grant: &VideoGrant,
    now_secs: i64,
) -> Result<LivekitToken, LivekitTokenError> {
    if api_secret.is_empty() {
        return Err(LivekitTokenError::EmptySecret);
    }

    let exp = now_secs.saturating_add(DEFAULT_LIVEKIT_TOKEN_TTL_SECS);

    // header：LiveKit 只接受 HS256
    let header = serde_json::json!({ "alg": "HS256", "typ": "JWT" });

    let payload = serde_json::json!({
        "iss": api_key,
        "sub": participant_identity,
        "nbf": now_secs,
        "exp": exp,
        "video": grant.to_json(),
    });

    // JWT 的 header/payload 用**普通** JSON + unpadded base64url。
    // 注意：这里不是 Canonical JSON —— JWT 段只需要是有效 JSON，
    // 而 Canonical JSON 会重排键序，虽不影响验签（验签只认原始字节），
    // 但会与 LiveKit 其他实现产生的 token 长得不一样，徒增排障难度。
    // `json!` 产出的一定可序列化，但**不**据此写 `expect`：本仓 clippy 把
    // `expect_used` 当错误，且 panic 出现在签发路径上会变成 500。改为传播错误。
    let header_bytes = serde_json::to_vec(&header).map_err(|e| LivekitTokenError::Serialize(format!("header: {e}")))?;
    let payload_bytes =
        serde_json::to_vec(&payload).map_err(|e| LivekitTokenError::Serialize(format!("payload: {e}")))?;

    let header_b64 = base64_url_encode(&header_bytes);
    let payload_b64 = base64_url_encode(&payload_bytes);

    let signing_input = format!("{header_b64}.{payload_b64}");

    #[allow(clippy::expect_used, reason = "HmacSha256 accepts a key of any length")]
    let mut mac = HmacSha256::new_from_slice(api_secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(signing_input.as_bytes());
    let signature = mac.finalize().into_bytes();

    Ok(LivekitToken { jwt: format!("{signing_input}.{}", base64_url_encode(&signature)), exp })
}

/// unpadded base64url（JWT 各段要求 url-safe 且无填充）。
fn base64_url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    //! **规范测试向量**（`proposals/4195-matrixrtc-livekit.md` 的
    //! *Hash derivation test vectors* 一节）。
    //!
    //! 这两组期望值已用 `openssl` 独立复核过，与规范表格逐字节一致。
    //! 它们是本模块唯一的正确性依据 —— 派生错一个字节，客户端就连不上 SFU，
    //! 且只表现为「token 无效」，极难定位。

    use super::*;

    /// LiveKit room name 向量。
    #[test]
    fn msc4195_vector_room_name() {
        let got = livekit_room_name("!roomid:example.com", "slot1234").expect("derive");
        assert_eq!(got, "O8437W3+jmzMVjoIP3tNwbm+XxHQk2iKpOA7aqw3qSc");
    }

    /// LiveKit participant identity 向量。
    #[test]
    fn msc4195_vector_participant_identity() {
        let got = livekit_participant_identity("@alice:example.com", "memberABC").expect("derive");
        assert_eq!(got, "M3VnsLXrkbxIDINXO64u8PZzFyD9ZYFiQULR2dshWYs");
    }

    /// 派生结果必须是 unpadded base64（含 `+` 与 `/` 这类标准表字符，
    /// 说明用的是 STANDARD_NO_PAD 而不是 URL_SAFE_NO_PAD）。
    ///
    /// 这一条单独断言的理由：两个 base64 表的差异只在 `+/` 与 `-_`，
    /// 而向量里恰好出现了 `+`（`O8437W3+...`）。如果哪天有人「顺手」改成
    /// URL_SAFE，期望值会变，但若只有向量测试，报错信息不会指出原因。
    #[test]
    fn derivation_uses_standard_base64_without_padding() {
        let v = livekit_room_name("!roomid:example.com", "slot1234").expect("derive");
        assert!(v.contains('+') || v.contains('/'), "规范向量含 `+`，应为 STANDARD 表: {v}");
        assert!(!v.contains('='), "必须无填充: {v}");
        assert!(!v.contains('-') && !v.contains('_'), "不应是 URL_SAFE 表: {v}");
    }

    /// 派生对输入顺序敏感（`[a,b]` 不等于 `[b,a]`）。
    #[test]
    fn derivation_is_order_sensitive() {
        let ab = livekit_room_name("!room:example.com", "slot1").expect("derive");
        let ba = livekit_room_name("slot1", "!room:example.com").expect("derive");
        assert_ne!(ab, ba);
    }

    /// 空字符串也是合法输入（不应 panic / 返回错误）。
    #[test]
    fn derivation_accepts_empty_strings() {
        assert!(livekit_room_name("", "").is_ok());
    }

    /// **注入测试**：输入含引号 / 反斜杠 / 换行时必须走真正的 Canonical JSON 转义。
    ///
    /// 存在理由（实测发现）：上面两组规范向量里的输入都是「干净字符串」，
    /// 因此**手拼 `format!("[\"{a}\",\"{b}\"]")` 也能通过那两个向量**。
    /// 我把实现改成手拼后跑了一遍，11 个测试全绿 —— 说明规范向量本身
    /// 无法区分正确实现与「对简单输入恰好正确」的实现。
    ///
    /// 本用例的期望值用 **Python `json.dumps(separators=(',',':'))`** 独立算出
    /// （即第二份实现，不是从 Rust 实现反推），因此能抓住手拼。
    #[test]
    fn derivation_escapes_special_characters() {
        // 输入含双引号：手拼会生成 ["!r:"x"","slot"1"] —— 非法 JSON
        assert_eq!(
            livekit_room_name("!r:\"x\"", "slot\"1").expect("derive"),
            "G1C8LcHEM7ba46UC+v0NeroePmKdrVxTFr/PcKvjbyg"
        );
        // 输入含反斜杠：手拼不做转义
        assert_eq!(
            livekit_room_name("!r:\\x", "slot1").expect("derive"),
            "rq+jH5k3XHY3Y9ZR8lFa6vv5M99tmVXLFpJ08HQ16mQ"
        );
        // 输入含换行：JSON 必须转义成 \n，而不是原样写入
        assert_eq!(livekit_room_name("!r:\n", "slot1").expect("derive"), "4pOvgoMDf1PzgYyN270fY0i1QnPXdlwY8YRtITgIgm0");
    }

    /// `video` 授权里三个安全相关的固定值：`roomCreate` / `hidden` / `canUpdateOwnMetadata`。
    ///
    /// `roomCreate: true` 会让 token 持有者能**删除任意 LiveKit 房间**（含踢出所有
    /// 参与者），是明确的 DoS 面；`hidden: true` 允许潜伏窃听。这两条一旦被改成
    /// `true`，必须让测试失败。
    #[test]
    fn video_grant_pins_security_sensitive_flags() {
        let g = VideoGrant { room: "r".into(), can_publish: true }.to_json();
        assert_eq!(g["roomCreate"], false);
        assert_eq!(g["hidden"], false);
        assert_eq!(g["roomJoin"], true);
        assert_eq!(g["canSubscribe"], true);
        assert_eq!(g["canUpdateOwnMetadata"], false);
        assert_eq!(g["canPublish"], true);
    }

    /// `canPublish` 可被显式关掉（远端用户策略）。
    #[test]
    fn video_grant_honours_can_publish_false() {
        let g = VideoGrant { room: "r".into(), can_publish: false }.to_json();
        assert_eq!(g["canPublish"], false);
    }

    /// 空 secret 必须被拒绝，而不是签出一个「看起来正常」的 token。
    #[test]
    fn sign_rejects_empty_secret() {
        let grant = VideoGrant { room: "r".into(), can_publish: true };
        let err = sign_livekit_jwt("key", "", "sub", &grant, 1_000).expect_err("empty secret must fail");
        assert!(matches!(err, LivekitTokenError::EmptySecret));
    }

    /// 签名产物结构：三段、url-safe、无填充、`exp = nbf + 3600`。
    #[test]
    fn sign_produces_well_formed_jwt() {
        let grant = VideoGrant { room: "room-x".into(), can_publish: true };
        let tok = sign_livekit_jwt("APIKEY", "secret", "identity-x", &grant, 1_726_760_839).expect("sign");

        let parts: Vec<&str> = tok.jwt.split('.').collect();
        assert_eq!(parts.len(), 3, "JWT 必须三段: {}", tok.jwt);
        assert!(
            parts.iter().all(|p| !p.contains('=') && !p.contains('+') && !p.contains('/')),
            "各段应为 url-safe 无填充"
        );
        assert_eq!(tok.exp, 1_726_760_839 + DEFAULT_LIVEKIT_TOKEN_TTL_SECS);
    }

    /// **用 HMAC 独立复算签名**，确认签名段覆盖的正是 `header.payload` 的原始字节。
    ///
    /// 这条不依赖任何外部 crate 的 JWT 实现：自己按 HS256 定义重算一遍，
    /// 因此能抓住「签名输错内容（例如用了 canonical 化的 payload）」这类错误。
    #[test]
    fn sign_signature_covers_exact_header_and_payload_bytes() {
        let grant = VideoGrant { room: "room-x".into(), can_publish: true };
        let tok = sign_livekit_jwt("APIKEY", "topsecret", "id-1", &grant, 1_700_000_000).expect("sign");

        let (signing_input, sig_b64) = tok.jwt.rsplit_once('.').expect("three parts");
        #[allow(clippy::expect_used, reason = "HMAC accepts any key length")]
        let mut mac = HmacSha256::new_from_slice(b"topsecret").expect("hmac key");
        mac.update(signing_input.as_bytes());
        let expected = base64_url_encode(&mac.finalize().into_bytes());

        assert_eq!(sig_b64, expected, "签名必须覆盖 header.payload 的原始字节");

        // 并且 payload 里的字段与规范一致（解出 payload 段来核对）。
        let payload_b64 = signing_input.split('.').nth(1).expect("payload segment");
        let payload_bytes =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload_b64).expect("payload should be base64url");
        let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).expect("payload json");

        assert_eq!(payload["iss"], "APIKEY");
        assert_eq!(payload["sub"], "id-1");
        assert_eq!(payload["nbf"], 1_700_000_000);
        assert_eq!(payload["exp"], 1_700_000_000 + DEFAULT_LIVEKIT_TOKEN_TTL_SECS);
        assert_eq!(payload["video"]["room"], "room-x");
        assert_eq!(payload["video"]["roomCreate"], false);
        assert_eq!(payload["video"]["hidden"], false);
    }

    /// header 必须声明 HS256 —— LiveKit 拒绝其他 alg。
    #[test]
    fn sign_header_declares_hs256() {
        let grant = VideoGrant { room: "r".into(), can_publish: true };
        let tok = sign_livekit_jwt("k", "s", "i", &grant, 0).expect("sign");
        let header_b64 = tok.jwt.split('.').next().expect("header");
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(header_b64).expect("header b64");
        let header: serde_json::Value = serde_json::from_slice(&bytes).expect("header json");
        assert_eq!(header["alg"], "HS256");
        assert_eq!(header["typ"], "JWT");
    }
}
