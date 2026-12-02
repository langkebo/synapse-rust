//! B2：enable / track / mark 三个入口的 1:1 私密好友准入。
//!
//! 发送入口的准入在 `synapse-web` 的 send handler 里调用同一个
//! [`BurnAfterReadService::ensure_burn_eligible`]，因此这里覆盖服务层即可。

use async_trait::async_trait;
use serde_json::{json, Value};
use synapse_common::{ApiErrorKind, ApiResult};

use super::ports::{BurnEligibilitySource, BurnEventReader};
use super::*;

fn eligible_facts() -> BurnRoomFacts {
    BurnRoomFacts {
        is_direct: true,
        joined_member_count: 2,
        is_private: true,
        peer: Some("@bob:ex.com".into()),
        is_mutual_friend: true,
        is_encrypted: true,
    }
}

struct FixedFacts(BurnRoomFacts);

#[async_trait]
impl BurnEligibilitySource for FixedFacts {
    async fn gather(&self, _room_id: &str, _user_id: &str) -> ApiResult<BurnRoomFacts> {
        Ok(self.0.clone())
    }
}

struct FixedEvent(Option<Value>);

#[async_trait]
impl BurnEventReader for FixedEvent {
    async fn get_event(&self, _room_id: &str, _event_id: &str) -> ApiResult<Option<Value>> {
        Ok(self.0.clone())
    }
}

fn service_with(facts: BurnRoomFacts, event: Option<Value>) -> (Arc<BurnAfterReadService>, Arc<FakeBurnStore>) {
    let store = Arc::new(FakeBurnStore::new());
    let svc = Arc::new(
        BurnAfterReadService::new(store.clone())
            .with_eligibility(Arc::new(FixedFacts(facts)))
            .with_event_reader(Arc::new(FixedEvent(event))),
    );
    (svc, store)
}

#[tokio::test]
async fn enable_rejects_ineligible_room_without_touching_storage() {
    let mut facts = eligible_facts();
    facts.is_private = false;
    let (svc, store) = service_with(facts, None);

    let err = svc.set_burn_enabled("@alice:ex.com", "!room:ex.com", true, 60_000).await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.message, "burn_after_read_requires_private_room");
    assert!(store.state.lock().expect("mutex poisoned").set_settings_calls.is_empty());
}

#[tokio::test]
async fn disable_is_allowed_even_when_room_is_ineligible() {
    let mut facts = eligible_facts();
    facts.is_direct = false;
    let (svc, store) = service_with(facts, None);

    svc.set_burn_enabled("@alice:ex.com", "!room:ex.com", false, 60_000)
        .await
        .expect("turning burn-after-read off must never be blocked");

    assert_eq!(store.state.lock().expect("mutex poisoned").set_settings_calls.len(), 1);
}

#[tokio::test]
async fn mark_rejects_when_a_third_member_joined() {
    let mut facts = eligible_facts();
    facts.joined_member_count = 3;
    facts.peer = None;
    let (svc, store) = service_with(facts, None);

    let err = svc.schedule_burn("@alice:ex.com", "!room:ex.com", "$event", 60_000).await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.message, "burn_after_read_requires_two_members");
    assert!(store.state.lock().expect("mutex poisoned").schedule_burn_calls.is_empty());
}

#[tokio::test]
async fn delete_rejects_ineligible_room() {
    let mut facts = eligible_facts();
    facts.is_mutual_friend = false;
    let (svc, _store) = service_with(facts, None);

    let err = svc.delete_burned_message("@alice:ex.com", "!room:ex.com", "$event").await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.message, "burn_after_read_requires_mutual_friend");
}

#[tokio::test]
async fn track_rejects_ineligible_room_before_reading_the_event() {
    let mut facts = eligible_facts();
    facts.is_encrypted = false;
    let (svc, store) = service_with(facts, None);

    let err = svc.track_burn("@alice:ex.com", "!room:ex.com", "$event", 60_000, Vec::new()).await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.message, "burn_after_read_requires_encryption");
    assert!(store.state.lock().expect("mutex poisoned").register_burn_event_calls.is_empty());
}

#[tokio::test]
async fn track_rejects_invalid_ttl() {
    let (svc, _store) = service_with(eligible_facts(), None);

    let err = svc.track_burn("@alice:ex.com", "!room:ex.com", "$event", 0, Vec::new()).await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::BadRequest);
}

#[tokio::test]
async fn track_rejects_event_owned_by_someone_else() {
    let (svc, _store) = service_with(eligible_facts(), Some(json!({ "sender": "@mallory:ex.com" })));

    let err = svc.track_burn("@alice:ex.com", "!room:ex.com", "$event", 60_000, Vec::new()).await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.message, "burn_track_only_by_sender");
}

#[tokio::test]
async fn missing_eligibility_port_fails_closed() {
    // B11：未注入准入端口属于装配错误，必须拒绝而不是放行。
    let store = Arc::new(FakeBurnStore::new());
    let svc = Arc::new(BurnAfterReadService::new(store));

    let err = svc.ensure_burn_eligible("@alice:ex.com", "!room:ex.com").await.unwrap_err();

    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.message, "burn_after_read_eligibility_not_wired");
}

#[tokio::test]
async fn track_registers_event_and_media_for_its_author() {
    let (svc, store) = service_with(eligible_facts(), Some(json!({ "sender": "@alice:ex.com" })));

    svc.track_burn(
        "@alice:ex.com",
        "!room:ex.com",
        "$event",
        60_000,
        vec![BurnMediaInput { url: "mxc://ex.com/a".into(), thumbnail_url: None }],
    )
    .await
    .expect("eligible track must succeed");

    let state = store.state.lock().expect("mutex poisoned");
    assert_eq!(state.register_burn_event_calls.len(), 1);
    assert_eq!(state.register_burn_event_calls[0].0, "$event");
    assert_eq!(state.add_burn_media_calls.len(), 1);
}
