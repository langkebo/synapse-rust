//! 注册令牌的注册范围判定（`allowed_user_ids` / `allowed_email_domains`）。
//!
//! 抽成独立子模块的原因有二：判定逻辑是纯函数、不碰数据库，可以单测；而服务方法
//! 所在的父文件已经接近行数棘轮上限。

/// 注册范围校验的拒绝原因。
///
/// 分开是因为三种情形的处置完全不同：客户端没带邮箱、邮箱域名不在清单、用户名不在清单。
/// 但对外一律不回显清单本身。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeRejection {
    /// 用户名不命中 `allowed_user_ids`。
    Username,
    /// 配了 `allowed_email_domains`，但请求没带可用邮箱。
    EmailMissing,
    /// 邮箱域名不命中 `allowed_email_domains`。
    EmailDomain,
}

/// `allowed_user_ids` / `allowed_email_domains` 是否放行 `(username, email)`。
///
/// 抽成纯函数是为了能单测：服务方法要连库，判定逻辑本身不需要。
pub(crate) fn registration_scope_rejection(
    allowed_user_ids: Option<&[String]>,
    allowed_email_domains: Option<&[String]>,
    username: &str,
    email: Option<&str>,
) -> Option<ScopeRejection> {
    match allowed_user_ids {
        Some(ids) if !ids.is_empty() && !ids.iter().any(|entry| user_entry_matches(entry, username)) => {
            return Some(ScopeRejection::Username);
        }
        _ => {}
    }

    match allowed_email_domains {
        Some(domains) if !domains.is_empty() => {
            let Some(email) = email.map(str::trim).filter(|value| !value.is_empty()) else {
                return Some(ScopeRejection::EmailMissing);
            };
            let Some((_, domain)) = email.rsplit_once('@') else {
                return Some(ScopeRejection::EmailDomain);
            };
            // 必须是完整域名相等：用 ends_with 会让 `evil-example.com` 通过 `example.com` 的清单。
            if !domains.iter().any(|allowed| allowed.trim().eq_ignore_ascii_case(domain)) {
                return Some(ScopeRejection::EmailDomain);
            }
        }
        _ => {}
    }

    None
}

/// 允许清单的某一行（`@user:server` 或裸 localpart）是否就是 `username`。
fn user_entry_matches(entry: &str, username: &str) -> bool {
    let entry = entry.trim();
    if entry.eq_ignore_ascii_case(username) {
        return true;
    }
    // `@user:server` 只比 localpart：清单是在某台服务器上签发的，注册可能落到别的
    // server_name 上，写死服务名会让条目在没有理由的情况下失效。
    entry.trim_start_matches('@').split(':').next().is_some_and(|localpart| localpart.eq_ignore_ascii_case(username))
}

#[cfg(test)]
mod tests {
    use super::{registration_scope_rejection, ScopeRejection};

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn test_scope_allows_without_restrictions() {
        assert_eq!(registration_scope_rejection(None, None, "alice", None), None);
        assert_eq!(registration_scope_rejection(Some(&[]), Some(&[]), "alice", None), None);
    }

    #[test]
    fn test_scope_allows_user_id_allowlist() {
        let list = ids(&["@alice:example.com", "bob"]);
        assert_eq!(registration_scope_rejection(Some(&list), None, "alice", None), None);
        assert_eq!(registration_scope_rejection(Some(&list), None, "bob", None), None);
        assert_eq!(registration_scope_rejection(Some(&list), None, "carol", None), Some(ScopeRejection::Username));
        // localpart 比较不区分大小写（用户名在校验前可能带大写）。
        assert_eq!(registration_scope_rejection(Some(&list), None, "ALICE", None), None);
    }

    #[test]
    fn test_scope_allows_email_domain_allowlist() {
        let domains = ids(&["example.com"]);
        assert_eq!(registration_scope_rejection(None, Some(&domains), "alice", Some("a@Example.COM")), None);
        assert_eq!(
            registration_scope_rejection(None, Some(&domains), "alice", Some("a@other.com")),
            Some(ScopeRejection::EmailDomain)
        );
        // 缺邮箱必须拒绝：否则客户端不填 email 就绕开了域名限制。
        assert_eq!(
            registration_scope_rejection(None, Some(&domains), "alice", None),
            Some(ScopeRejection::EmailMissing)
        );
        assert_eq!(
            registration_scope_rejection(None, Some(&domains), "alice", Some("   ")),
            Some(ScopeRejection::EmailMissing)
        );
        assert_eq!(
            registration_scope_rejection(None, Some(&domains), "alice", Some("no-at-sign")),
            Some(ScopeRejection::EmailDomain)
        );
        // 子域名不算命中：`evil-example.com` 不能借 `example.com` 的清单通过。
        assert_eq!(
            registration_scope_rejection(None, Some(&domains), "alice", Some("a@evil-example.com")),
            Some(ScopeRejection::EmailDomain)
        );
    }

    #[test]
    fn test_scope_allows_both_restrictions_must_pass() {
        let users = ids(&["alice"]);
        let domains = ids(&["example.com"]);
        assert_eq!(registration_scope_rejection(Some(&users), Some(&domains), "alice", Some("a@example.com")), None);
        assert_eq!(
            registration_scope_rejection(Some(&users), Some(&domains), "bob", Some("b@example.com")),
            Some(ScopeRejection::Username)
        );
        assert_eq!(
            registration_scope_rejection(Some(&users), Some(&domains), "alice", Some("a@other.com")),
            Some(ScopeRejection::EmailDomain)
        );
        // 自动生成的随机 localpart 必然不命中用户名清单。
        assert_eq!(
            registration_scope_rejection(Some(&users), None, "auto1a2b3c4d5e6f", None),
            Some(ScopeRejection::Username)
        );
    }
}
