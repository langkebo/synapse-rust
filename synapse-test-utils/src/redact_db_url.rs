//! 测试辅助：把数据库 URL 里的口令脱敏后再写进错误信息。
/// `postgresql://user:password@host/db` → `postgresql://user:***@host/db`。
///
/// 错误信息会进 CI 日志，口令不能跟着进去。
pub(super) fn redact_db_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let Some((credentials, tail)) = rest.rsplit_once('@') else {
        return url.to_string();
    };
    // 必须是**第一个**冒号：`user:pa:ss` 用 rsplit 会算出 `user:pa:***`，把口令前半段留在
    // 日志里。用户名里不允许冒号（RFC 3986 userinfo），所以第一次切分就是对的边界。
    let masked = match credentials.split_once(':') {
        Some((user, _password)) => format!("{user}:***"),
        None => credentials.to_string(),
    };
    format!("{scheme}://{masked}@{tail}")
}

#[cfg(test)]
mod tests {
    use super::redact_db_url;

    #[test]
    fn password_is_masked_but_the_rest_survives() {
        assert_eq!(
            redact_db_url("postgresql://synapse:s3cr3t@localhost:5432/synapse_test"),
            "postgresql://synapse:***@localhost:5432/synapse_test"
        );
    }

    #[test]
    fn urls_without_credentials_or_scheme_pass_through() {
        // 没有 `@`：整串原样返回（不能把库名当口令吞掉）。
        assert_eq!(redact_db_url("postgresql://localhost/synapse_test"), "postgresql://localhost/synapse_test");
        assert_eq!(redact_db_url("not-a-url"), "not-a-url");
    }

    #[test]
    fn a_password_containing_colons_is_still_masked() {
        // `rsplit_once(':')`：口令里带 `:` 也只把最后一段替换掉，用户名保留。
        assert_eq!(
            redact_db_url("postgres://user:pa:ss@db.example.com:5432/x"),
            "postgres://user:***@db.example.com:5432/x"
        );
    }
}
