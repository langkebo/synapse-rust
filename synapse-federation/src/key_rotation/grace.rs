//! 服务端签名密钥轮换的宽限期判定。
//!
//! 轮换策略：密钥到期前 `rotation_threshold` 内触发轮换；旧密钥进入历史集，仍可参与验签。
//! 历史密钥的可用窗口由**宽限期** `grace_period_minutes`（默认 5 分钟）决定，判定逻辑见
//! [`is_within_grace_window`]。
//!
//! Matrix 规范（Server-Server API 的 *Retrieving server keys*）只约定了已发布密钥的
//! `valid_until_ts`，并未规定轮换后旧密钥的本地容忍窗口；这里的宽限期是**本服务端对
//! 时钟偏移与密钥传播延迟的本地容忍**，而非规范强制项。

/// 判断 `now_ms` 是否仍落在密钥的宽限期内（毫秒时间戳）。
///
/// 语义（与数据库口径保持一致，见 `key_rotation.rs` 中 `expires_at = 0 OR expires_at > $now`）：
/// - `expires_at == 0` 是「永不过期」哨兵，永远视为有效；
/// - 否则有效窗口上界为 `expires_at + grace`，**边界含等号**（`now == grace_end` 仍接受），
///   超过 1ms 即失效。
pub(crate) fn is_within_grace_window(now_ms: i64, expires_at_ms: i64, grace_minutes: i64) -> bool {
    if expires_at_ms == 0 {
        return true;
    }
    let grace_end = expires_at_ms.saturating_add(grace_minutes.saturating_mul(60_000));
    now_ms <= grace_end
}

#[cfg(test)]
mod tests {
    use super::is_within_grace_window;

    #[test]
    fn boundary_is_inclusive_at_grace_end() {
        let expires = 1_000_000;
        let grace_ms = 5 * 60_000;
        // 恰好落在 `expires_at + grace`：仍接受（边界含等号）。
        assert!(is_within_grace_window(expires + grace_ms, expires, 5));
        // 超出 1ms：拒绝。
        assert!(!is_within_grace_window(expires + grace_ms + 1, expires, 5));
        // 尚未过期：接受。
        assert!(is_within_grace_window(expires - 1, expires, 5));
    }

    #[test]
    fn zero_grace_only_accepts_unexpired() {
        let expires = 1_000_000;
        assert!(is_within_grace_window(expires, expires, 0));
        assert!(!is_within_grace_window(expires + 1, expires, 0));
    }

    #[test]
    fn zero_expiry_means_never_expires() {
        // `expires_at == 0` 为「永不过期」哨兵：任意时刻都在窗口内。
        assert!(is_within_grace_window(0, 0, 5));
        assert!(is_within_grace_window(i64::MAX - 1, 0, 5));
    }

    #[test]
    fn saturates_on_overflow() {
        // 极大 expires_at + 极大 grace 不应 panic，也不应溢出回绕成「已过期」。
        assert!(is_within_grace_window(i64::MAX - 1, i64::MAX - 1, i64::MAX));
    }
}
