//! `edu_tests.rs` 的尾部用例（signing key EDU 内容解析）。
//!
//! 2026-11-21 继续外置：父文件受 `check_file_size_ratchet.py` 冻结。

use super::*;
use serde_json::json;

#[test]
fn test_parse_signing_key_content_present() {
    let edu = json!({ "content": { "@alice:example.com": {} } });
    assert!(parse_signing_key_content(&edu).is_some());
}

#[test]
fn test_parse_signing_key_content_missing() {
    let edu = json!({});
    assert!(parse_signing_key_content(&edu).is_none());
}
