use super::*;

#[test]
fn test_parse_stream_id_with_s_prefix() {
    assert_eq!(parse_stream_id("s12345"), Some(12345));
}

#[test]
fn test_parse_stream_id_zero() {
    assert_eq!(parse_stream_id("s0"), Some(0));
}

#[test]
fn test_parse_stream_id_max_i64() {
    assert_eq!(parse_stream_id("s9223372036854775807"), Some(9223372036854775807));
}

#[test]
fn test_parse_stream_id_empty_string() {
    assert_eq!(parse_stream_id(""), None);
}

#[test]
fn test_parse_stream_id_no_s_prefix() {
    assert_eq!(parse_stream_id("12345"), None);
}

#[test]
fn test_parse_stream_id_non_numeric() {
    assert_eq!(parse_stream_id("sabc"), None);
}

#[test]
fn test_parse_stream_id_negative() {
    assert_eq!(parse_stream_id("s-1"), None);
}

#[test]
fn test_parse_stream_id_overflow() {
    assert_eq!(parse_stream_id("s9223372036854775808"), None);
}
