//! Matrix user-ID compliance predicates.
//!
//! 拆分自 `validation.rs`：`check_file_size_ratchet.py` 冻结了父文件上限（只许缩小），
//! 新增/相关判据按域挂到子模块。

/// Returns `true` if `localpart` is a **compliant** user-ID localpart.
///
/// Per the Matrix spec appendices ("Historical user IDs"), a user ID is
/// non-compliant if its localpart is empty or contains any character outside the
/// range `U+0021..=U+007E`. Servers must ignore such "historical" user IDs in
/// inbound device list updates (upstream parity with Synapse PR #20115).
pub fn is_compliant_user_id_localpart(localpart: &str) -> bool {
    !localpart.is_empty() && localpart.chars().all(|c| ('\u{21}'..='\u{7E}').contains(&c))
}

/// Returns `true` if `user_id` (`@localpart:server`) has a compliant localpart.
///
/// Full-ID wrapper around [`is_compliant_user_id_localpart`] so inbound
/// federation handlers and `/sync` assembly share one predicate instead of each
/// re-deriving the localpart boundary (P2-4).
pub fn is_compliant_user_id(user_id: &str) -> bool {
    user_id
        .strip_prefix('@')
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(localpart, _)| is_compliant_user_id_localpart(localpart))
}
