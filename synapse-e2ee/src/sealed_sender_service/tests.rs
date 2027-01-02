use super::*;
use crate::sealed_sender::{open_envelope, seal_envelope, SealedPayload, SealedSenderKeys};
use base64::engine::general_purpose::STANDARD;

fn limits(max_pending: usize) -> SealedSenderLimits {
    SealedSenderLimits {
        token_ttl_ms: 60_000,
        token_max_uses: 1,
        tokens_per_window: 60,
        token_window_ms: 60_000,
        max_pending_per_recipient: max_pending,
        max_delivery_logs: 16,
        max_abuse_reports: 16,
    }
}

fn recipient_keys() -> SealedSenderKeys {
    SealedSenderKeys::from_seed([7u8; 32])
}

fn payload(sender: &str, room: &str) -> SealedPayload {
    SealedPayload {
        version: 1,
        sender_user_id: sender.to_string(),
        sender_device_id: "DEV1".to_string(),
        room_id: room.to_string(),
        event_type: "m.room.message".to_string(),
        timestamp_ms: 1_700_000_000_000,
        content: "{\"msgtype\":\"m.text\",\"body\":\"hello\"}".to_string(),
    }
}

#[test]
fn published_key_round_trips_and_rejects_malformed_values() {
    let service = SealedSenderService::new(limits(4)).expect("service");
    let key = STANDARD.encode(recipient_keys().public_key());

    assert_eq!(service.recipient_public_key("@bob:test"), Err(SealedSenderError::RecipientKeyNotFound));
    assert_eq!(
        service.publish_key("@bob:test", &STANDARD.encode([0u8; 32])),
        Err(SealedSenderError::InvalidRecipientKey)
    );
    assert_eq!(
        service.publish_key("@bob:test", "not-base64"),
        Err(SealedSenderError::MalformedEnvelope("recipient public key"))
    );
    service.publish_key("@bob:test", &key).expect("publish");
    assert_eq!(service.recipient_public_key("@bob:test").expect("lookup"), recipient_keys().public_key());
}

#[test]
fn delivery_round_trips_and_audit_log_minimizes_metadata() {
    let service = SealedSenderService::new(limits(4)).expect("service");
    let recipient = recipient_keys();
    let token = service.issue_token("@bob:test", "!room:test", 1_000).expect("issue");
    let envelope =
        seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &token.token).expect("seal");

    let receipt = service.deliver(envelope, 1_100).expect("deliver");
    assert_eq!(receipt.token_id, token.token_id);
    assert_eq!(receipt.remaining_uses, 0);
    assert_eq!(receipt.received_at_ms, 1_100);

    let claimed = service.claim_inbox("@bob:test").expect("claim");
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].room_id, "!room:test");
    let opened = open_envelope(&recipient, &claimed[0].envelope, "!room:test").expect("open");
    assert_eq!(opened.sender_user_id, "@alice:test");
    assert_eq!(opened.content, payload("@alice:test", "!room:test").content);
    assert!(service.claim_inbox("@bob:test").expect("second claim").is_empty());

    let logs = service.delivery_log_snapshot();
    assert_eq!(logs.len(), 1);
    let json = logs[0].to_log_json().expect("log json");
    assert!(!json.contains("@alice:test"));
    assert!(!json.contains(&token.token));
    let value: serde_json::Value = serde_json::from_str(&json).expect("json");
    let object = value.as_object().expect("object");
    assert!(!object.contains_key("sender_user_id"));
    assert!(!object.contains_key("relay_token"));
    assert_eq!(object.get("token_id").and_then(|v| v.as_str()), Some(token.token_id.as_str()));

    // Recipient can file a metadata-minimized abuse report only for that delivery.
    assert_eq!(
        service.report_abuse("@alice:test", &token.token_id, "!room:test", None, "spam", 1_200),
        Err(SealedSenderError::DeliveryNotFound)
    );
    assert_eq!(
        service.report_abuse("@bob:test", &token.token_id, "!other:test", None, "spam", 1_200),
        Err(SealedSenderError::DeliveryNotFound)
    );
    assert_eq!(
        service.report_abuse("@bob:test", &token.token_id, "!room:test", Some("bad"), "spam", 1_200),
        Err(SealedSenderError::InvalidReport("event_id"))
    );
    let report = service
        .report_abuse("@bob:test", &token.token_id, "!room:test", Some("$evt:test"), " spam ", 1_200)
        .expect("report");
    assert_eq!(report.token_id, token.token_id);
    assert_eq!(report.reporter_user_id, "@bob:test");
    assert_eq!(report.reason, "spam");
    assert_eq!(report.event_id.as_deref(), Some("$evt:test"));
    assert_eq!(report.reported_at_ms, 1_200);
    assert!(!report.report_id.is_empty());
    let reports = service.abuse_report_snapshot();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0], report);
    let report_json = serde_json::to_string(&reports[0]).expect("report json");
    assert!(!report_json.contains("@alice:test"));
    assert!(!report_json.contains(&token.token));
}

#[test]
fn replay_expiry_revocation_and_scope_checks_fail_closed() {
    let service = SealedSenderService::new(limits(4)).expect("service");
    let recipient = recipient_keys();
    let token = service.issue_token("@bob:test", "!room:test", 1_000).expect("issue");
    let envelope =
        seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &token.token).expect("seal");

    service.deliver(envelope.clone(), 1_100).expect("first");
    assert_eq!(service.deliver(envelope, 1_200), Err(SealedSenderError::TokenConsumed));

    let expiring = service.issue_token("@bob:test", "!room:test", 2_000).expect("issue expiring");
    let expiring_envelope =
        seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &expiring.token).expect("seal");
    assert_eq!(service.deliver(expiring_envelope, 62_000), Err(SealedSenderError::TokenExpired));

    let revoked = service.issue_token("@bob:test", "!room:test", 3_000).expect("issue revoked");
    assert_eq!(
        service.revoke_token("@alice:test", &revoked.token_id),
        Err(SealedSenderError::ScopeMismatch("recipient"))
    );
    service.revoke_token("@bob:test", &revoked.token_id).expect("revoke");
    let revoked_envelope =
        seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &revoked.token).expect("seal");
    assert_eq!(service.deliver(revoked_envelope, 3_100), Err(SealedSenderError::TokenRevoked));

    let unknown = seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), "bogus")
        .expect("seal with bogus token");
    assert_eq!(service.deliver(unknown, 3_200), Err(SealedSenderError::UnknownToken));

    let claimed = service.claim_inbox("@bob:test").expect("claim");
    assert_eq!(claimed.len(), 1);
    assert!(service.claim_inbox("@alice:test").expect("alice claim").is_empty());
}

#[test]
fn inbox_bound_rejects_without_consuming_token_and_malformed_is_not_redeemed() {
    let service = SealedSenderService::new(limits(1)).expect("service");
    let recipient = recipient_keys();
    let first = service.issue_token("@bob:test", "!room:test", 1_000).expect("first token");
    let second = service.issue_token("@bob:test", "!room:test", 1_001).expect("second token");

    let malformed = SealedEnvelope {
        relay_token: first.token.clone(),
        ephemeral_key: STANDARD.encode(recipient.public_key()),
        ciphertext: STANDARD.encode([1u8; 16]),
    };
    assert_eq!(service.deliver(malformed, 1_100), Err(SealedSenderError::MalformedEnvelope("ciphertext length")));

    let first_envelope = seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &first.token)
        .expect("seal first");
    service.deliver(first_envelope, 1_200).expect("first delivery");

    let second_envelope = seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &second.token)
        .expect("seal second");
    assert_eq!(service.deliver(second_envelope.clone(), 1_300), Err(SealedSenderError::InboxFull));

    let claimed = service.claim_inbox("@bob:test").expect("claim");
    assert_eq!(claimed.len(), 1);
    service.deliver(second_envelope, 1_400).expect("capacity restored, token still usable");
}

#[test]
fn abuse_reports_are_bounded_by_limit() {
    let mut limits = limits(4);
    limits.max_abuse_reports = 1;
    let service = SealedSenderService::new(limits).expect("service");
    let recipient = recipient_keys();
    let mut last_report = None;
    for index in 0..2 {
        let token = service.issue_token("@bob:test", "!room:test", 1_000 + index).expect("issue");
        let envelope =
            seal_envelope(&recipient.public_key(), &payload("@alice:test", "!room:test"), &token.token).expect("seal");
        service.deliver(envelope, 1_100 + index).expect("deliver");
        last_report = Some(
            service
                .report_abuse("@bob:test", &token.token_id, "!room:test", None, "spam", 1_200 + index)
                .expect("report"),
        );
    }
    let reports = service.abuse_report_snapshot();
    assert_eq!(reports.len(), 1);
    assert_eq!(Some(&reports[0]), last_report.as_ref());
}
