use super::{
    decode_media_cursor, encode_media_cursor, map_media_row, quarantine_status_to_bool, AdminMediaRow, MediaCursor,
};

#[test]
fn test_media_cursor_round_trip() {
    let cursor = encode_media_cursor(&MediaCursor { created_ts: 1_700_000_000_000, media_id: "abc123".to_string() });
    assert_eq!(
        decode_media_cursor(Some(&cursor)),
        Some(MediaCursor { created_ts: 1_700_000_000_000, media_id: "abc123".to_string() })
    );
}

#[test]
fn test_media_cursor_rejects_invalid_value() {
    assert_eq!(decode_media_cursor(Some("bad-cursor")), None);
    assert_eq!(decode_media_cursor(Some("123|")), None);
}

// ── quarantine_status_to_bool ──────────────────────────────────

#[test]
fn quarantine_status_quarantined_is_true() {
    assert!(quarantine_status_to_bool(Some("quarantined")));
}

#[test]
fn quarantine_status_true_is_true() {
    assert!(quarantine_status_to_bool(Some("true")));
}

#[test]
fn quarantine_status_1_is_true() {
    assert!(quarantine_status_to_bool(Some("1")));
}

#[test]
fn quarantine_status_yes_is_true() {
    assert!(quarantine_status_to_bool(Some("yes")));
}

#[test]
fn quarantine_status_other_is_false() {
    assert!(!quarantine_status_to_bool(Some("no")));
    assert!(!quarantine_status_to_bool(Some("false")));
    assert!(!quarantine_status_to_bool(Some("")));
}

#[test]
fn quarantine_status_none_is_false() {
    assert!(!quarantine_status_to_bool(None));
}

// ── map_media_row ──────────────────────────────────────────────

fn make_media_row() -> AdminMediaRow {
    AdminMediaRow {
        media_id: "media_1".to_string(),
        content_type: Some("image/png".to_string()),
        file_name: Some("photo.png".to_string()),
        size: 1024,
        uploader_user_id: Some("@alice:ex.com".to_string()),
        created_ts: 1_700_000_000_000,
        last_accessed_at: Some(1_700_000_001_000),
        quarantine_status: None,
        server_name: "ex.com".to_string(),
    }
}

#[test]
fn map_media_row_transfers_fields() {
    let row = make_media_row();
    let info = map_media_row(row);
    assert_eq!(info.media_id, "media_1");
    assert_eq!(info.content_type, Some("image/png".to_string()));
    assert_eq!(info.file_name, Some("photo.png".to_string()));
    assert_eq!(info.size, 1024);
    assert_eq!(info.uploader_user_id, Some("@alice:ex.com".to_string()));
    assert_eq!(info.created_ts, 1_700_000_000_000);
    assert_eq!(info.last_accessed_at, Some(1_700_000_001_000));
    assert!(!info.quarantined);
    assert_eq!(info.server_name, "ex.com");
}

#[test]
fn map_media_row_sets_quarantined_true() {
    let mut row = make_media_row();
    row.quarantine_status = Some("quarantined".to_string());
    let info = map_media_row(row);
    assert!(info.quarantined);
}

#[test]
fn map_media_row_handles_nulls() {
    let mut row = make_media_row();
    row.content_type = None;
    row.file_name = None;
    row.uploader_user_id = None;
    row.last_accessed_at = None;
    let info = map_media_row(row);
    assert_eq!(info.content_type, None);
    assert_eq!(info.file_name, None);
    assert_eq!(info.uploader_user_id, None);
    assert_eq!(info.last_accessed_at, None);
}
