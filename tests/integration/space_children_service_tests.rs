//! Integration tests for `synapse_services::room::space::children` module.
//!
//! Background: the `SpaceService` in `synapse-services/src/room/space/` had no
//! dedicated service-level tests — only `api_space_routes_tests.rs` exercised
//! it through the HTTP layer. This file covers the children-management paths
//! directly against a real Postgres schema (the same way
//! `e2ee_audit_service_tests.rs` does), so failures point at the service
//! surface, not at HTTP serialization.
//!
//! Coverage targets (synapse-services/src/room/space/children.rs):
//! - `add_child` happy path (creator → child added, summary updated, event appended)
//! - `add_child` fails when caller is not the space creator
//! - `add_child` fails when child room does not exist
//! - `remove_child` happy path
//! - `remove_child` fails when caller is not the space creator
//! - `get_space_children` returns added children
//! - `get_space_children_paginated` walks pages without overlap
//!
//! Method paths that need separate storage (`hierarchy`, `summary_with_children`,
//! `recursive_hierarchy`) are NOT covered here because they each require a fully
//! populated hierarchy and would replicate the suite in
//! `api_space_routes_tests.rs` (`space_hierarchy_suite`). Keep this file
//! scoped to the child CRUD contract.

#![cfg(feature = "test-utils")]

use std::sync::Arc;
use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_services::room::messaging::service::{MessagingService, MessagingServiceConfig};
use synapse_services::room::space::SpaceService;
use synapse_services::room::summary::RoomSummaryService;
use synapse_storage::event::EventStorage;
use synapse_storage::membership::RoomMemberStorage;
use synapse_storage::relations::RelationsStorage;
use synapse_storage::room::RoomStorage;
use synapse_storage::room_summary::RoomSummaryStorage;
use synapse_storage::space::{AddChildRequest, CreateSpaceRequest, SpaceStorage};
use synapse_storage::RoomStoreApi;

use crate::require_test_pool;

/// Seed a room with resolvable current state (so writing `m.space.child`
/// state events through `MessagingService` has auth events to select) and
/// point `rooms.creator` at the test user so that
/// `SpaceService::ensure_room_creator_access` succeeds.
async fn seed_room_with_creator(pool: &sqlx::PgPool, room_id: &str, creator: &str) {
    crate::ensure_test_room_with_state(pool, room_id, creator).await;
    sqlx::query("UPDATE rooms SET creator = $1 WHERE room_id = $2")
        .bind(creator)
        .bind(room_id)
        .execute(pool)
        .await
        .expect("seed_room_with_creator");
}

/// Create a space via `SpaceStorage` directly (the service's
/// `create_space` also requires a corresponding `rooms` row; we
/// bypass it here because we only want to exercise the `children.rs`
/// methods, not the whole `mod.rs` CRUD surface).
async fn seed_space(pool: &sqlx::PgPool, room_id: &str, creator: &str) -> String {
    let storage = SpaceStorage::new(&Arc::new(pool.clone()), "localhost");
    let req = CreateSpaceRequest {
        room_id: room_id.to_string(),
        name: Some(format!("space-{room_id}")),
        topic: None,
        avatar_url: None,
        creator: creator.to_string(),
        join_rule: Some("invite".to_string()),
        visibility: Some("private".to_string()),
        is_public: Some(false),
        parent_space_id: None,
    };
    storage.create_space(req).await.map(|s| s.space_id).expect("create_space")
}

fn build_messaging(pool: &Arc<sqlx::PgPool>) -> Arc<MessagingService> {
    let event_storage: Arc<EventStorage> = Arc::new(EventStorage::new(pool, "localhost".to_string()));
    let member_storage = Arc::new(RoomMemberStorage::new(pool, "localhost"));
    let room_summary_service = Arc::new(RoomSummaryService::new(
        Arc::new(RoomSummaryStorage::new(pool)),
        event_storage.clone(),
        Some(member_storage.clone()),
    ));
    Arc::new(MessagingService::new(MessagingServiceConfig {
        event_reader: event_storage.clone(),
        event_writer: event_storage,
        room_storage: Arc::new(RoomStorage::new(pool)),
        member_storage,
        server_name: "localhost".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(RelationsStorage::new(pool)),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: synapse_services::room::ResolutionCache::default(),
        event_admission_gate: Arc::new(synapse_services::test_mocks::FakeEventAdmissionGate::new()),
    }))
}

fn build_service(pool: &sqlx::PgPool) -> SpaceService {
    let pool_arc = Arc::new(pool.clone());
    let space_storage = Arc::new(SpaceStorage::new(&pool_arc, "localhost"));
    let room_storage: Arc<dyn RoomStoreApi> = Arc::new(RoomStorage::new(&pool_arc));
    let messaging = build_messaging(&pool_arc);
    SpaceService::new(space_storage, room_storage, messaging, "localhost".to_string())
}

/// Latest persisted `m.space.child` state event for `child_room` in the
/// space's real room, as `(event_id, content)`. `None` means no such event.
async fn latest_space_child_event(
    pool: &sqlx::PgPool,
    space_room_id: &str,
    child_room: &str,
) -> Option<(String, serde_json::Value)> {
    sqlx::query_as(
        "SELECT event_id, content FROM events
         WHERE room_id = $1 AND event_type = 'm.space.child' AND state_key = $2
           AND COALESCE(is_redacted, FALSE) = FALSE
         ORDER BY origin_server_ts DESC, stream_ordering DESC NULLS LAST, event_id DESC
         LIMIT 1",
    )
    .bind(space_room_id)
    .bind(child_room)
    .fetch_optional(pool)
    .await
    .expect("query m.space.child state events")
}

#[tokio::test]
async fn add_child_happy_path_persists_row_and_event() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let child_room = format!("!child_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &child_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    let req = AddChildRequest {
        space_id: space_id.clone(),
        room_id: child_room.clone(),
        sender: creator.clone(),
        is_suggested: true,
        via_servers: vec!["localhost".to_string()],
    };
    let child = svc.add_child(req).await.expect("add_child");

    assert_eq!(space_id, space_room, "K-40: space_id must be the real room_id");
    assert_eq!(child.space_id, space_id);
    assert_eq!(child.room_id, child_room);
    assert!(child.is_suggested);

    // Re-query the children list to confirm persistence (not just return value).
    let listed = svc.get_space_children(&space_id).await.expect("get_space_children");
    assert_eq!(listed.len(), 1, "exactly one child must be persisted");
    assert_eq!(listed[0].room_id, child_room);

    // K-44: the child link must exist as a real `m.space.child` state event in
    // the space's room, keyed by the child's room ID.
    let (event_id, content) =
        latest_space_child_event(&pool, &space_room, &child_room).await.expect("m.space.child state event");
    assert!(!event_id.is_empty());
    assert_eq!(content, serde_json::json!({"via": ["localhost"], "suggested": true}));
}

#[tokio::test]
async fn add_child_rejects_non_creator() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let child_room = format!("!child_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");
    let attacker = format!("@attacker_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &child_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    let req = AddChildRequest {
        space_id: space_id.clone(),
        room_id: child_room.clone(),
        sender: attacker.clone(),
        is_suggested: false,
        via_servers: vec!["localhost".to_string()],
    };
    let err = svc.add_child(req).await.expect_err("non-creator must be rejected");
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("forbidden") || msg.contains("only the space creator"),
        "expected creator-only error, got: {msg}"
    );

    // Side-effect check: no child row should have been written.
    let listed = svc.get_space_children(&space_id).await.expect("get_space_children");
    assert!(listed.is_empty(), "rejected call must not persist anything");
}

#[tokio::test]
async fn add_child_returns_not_found_when_child_room_missing() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let missing_child = format!("!missing_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    let req = AddChildRequest {
        space_id: space_id.clone(),
        room_id: missing_child.clone(),
        sender: creator.clone(),
        is_suggested: false,
        via_servers: vec!["localhost".to_string()],
    };
    let err = svc.add_child(req).await.expect_err("missing child room must error");
    let msg = err.to_string().to_lowercase();
    assert!(msg.contains("not found") || msg.contains("room not found"), "got: {msg}");
}

#[tokio::test]
async fn remove_child_happy_path_drops_row() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let child_room = format!("!child_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &child_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    // Seed an existing child via the service so remove_child has something to
    // delete.
    svc.add_child(AddChildRequest {
        space_id: space_id.clone(),
        room_id: child_room.clone(),
        sender: creator.clone(),
        is_suggested: false,
        via_servers: vec!["localhost".to_string()],
    })
    .await
    .expect("add_child");

    svc.remove_child(&space_id, &child_room, &creator).await.expect("remove_child");

    let listed = svc.get_space_children(&space_id).await.expect("get_space_children");
    assert!(listed.is_empty(), "child row must be gone after remove");

    // K-44: removal is an empty-content `m.space.child` state event under the
    // child's state key.
    let (_, content) = latest_space_child_event(&pool, &space_room, &child_room).await.expect("removal state event");
    assert_eq!(content, serde_json::json!({}), "removal must overwrite the child with empty content");
}

#[tokio::test]
async fn remove_child_rejects_non_creator() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let child_room = format!("!child_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");
    let attacker = format!("@attacker_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &child_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    svc.add_child(AddChildRequest {
        space_id: space_id.clone(),
        room_id: child_room.clone(),
        sender: creator.clone(),
        is_suggested: false,
        via_servers: vec!["localhost".to_string()],
    })
    .await
    .expect("add_child");

    let err = svc.remove_child(&space_id, &child_room, &attacker).await.expect_err("must reject");
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("forbidden") || msg.contains("only the space creator"),
        "expected creator-only error, got: {msg}"
    );

    // The child row should still be there.
    let listed = svc.get_space_children(&space_id).await.expect("get_space_children");
    assert_eq!(listed.len(), 1, "rejected remove must not delete the row");
}

#[tokio::test]
async fn get_space_children_paginated_walks_pages_without_overlap() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    // Add 5 children sequentially so added_ts differ.
    for i in 0..5 {
        let child_room = format!("!c{i}_{suffix}:localhost");
        seed_room_with_creator(&pool, &child_room, &creator).await;
        svc.add_child(AddChildRequest {
            space_id: space_id.clone(),
            room_id: child_room,
            sender: creator.clone(),
            is_suggested: false,
            via_servers: vec!["localhost".to_string()],
        })
        .await
        .expect("add_child");
        // Spread inserts across distinct ts to guarantee stable ordering.
        // sleep-reason: 让相邻插入落在不同 ts 上，保证分页顺序稳定
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let page1 = svc.get_space_children_paginated(&space_id, 2, None, None).await.expect("page1");
    assert_eq!(page1.len(), 2, "page 1 must be size 2");

    let last = page1.last().expect("non-empty");
    let page2 =
        svc.get_space_children_paginated(&space_id, 2, Some(last.added_ts), Some(last.id)).await.expect("page2");
    assert_eq!(page2.len(), 2, "page 2 must be size 2");
    for c in &page2 {
        assert!(!page1.iter().any(|p| p.id == c.id), "pages must not overlap");
    }

    let last2 = page2.last().expect("non-empty");
    let page3 =
        svc.get_space_children_paginated(&space_id, 2, Some(last2.added_ts), Some(last2.id)).await.expect("page3");
    assert_eq!(page3.len(), 1, "page 3 should have the last remaining child");
}

/// BUS-10: an upgrade must not leave a parent space pointing at the tombstoned
/// room. Re-pointing replaces the child row and preserves its `suggested` flag.
#[tokio::test]
async fn repoint_child_references_moves_link_to_replacement_room() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let old_room = format!("!old_{suffix}:localhost");
    let new_room = format!("!new_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &old_room, &creator).await;
    seed_room_with_creator(&pool, &new_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    svc.add_child(AddChildRequest {
        space_id: space_id.clone(),
        room_id: old_room.clone(),
        sender: creator.clone(),
        is_suggested: true,
        via_servers: vec!["localhost".to_string()],
    })
    .await
    .expect("add_child");

    let repointed = svc.repoint_child_references(&old_room, &new_room, &creator).await;
    assert_eq!(repointed, 1, "the single parent space must be re-pointed");

    let listed = svc.get_space_children(&space_id).await.expect("get_space_children");
    assert_eq!(listed.len(), 1, "the tombstoned child must be replaced, not duplicated");
    assert_eq!(listed[0].room_id, new_room);
    assert!(listed[0].is_suggested, "suggested flag must survive the re-point");
}

/// BUS-10: re-pointing is best-effort — a caller without write access to the
/// parent space must leave the existing child untouched.
#[tokio::test]
async fn repoint_child_references_skips_spaces_without_write_access() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let old_room = format!("!old_{suffix}:localhost");
    let new_room = format!("!new_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");
    let attacker = format!("@attacker_{suffix}:localhost");

    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &old_room, &creator).await;
    seed_room_with_creator(&pool, &new_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    svc.add_child(AddChildRequest {
        space_id: space_id.clone(),
        room_id: old_room.clone(),
        sender: creator.clone(),
        is_suggested: false,
        via_servers: vec!["localhost".to_string()],
    })
    .await
    .expect("add_child");

    let repointed = svc.repoint_child_references(&old_room, &new_room, &attacker).await;
    assert_eq!(repointed, 0, "a non-creator must not be able to re-point the space");

    let listed = svc.get_space_children(&space_id).await.expect("get_space_children");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].room_id, old_room, "rejected re-point must not mutate the space");
}

/// K-44: the hierarchy response's `children_state` is sourced from real
/// `m.space.child` state events, not from the `space_children` index. Deleting
/// the index row for a nested child must not hide it from the room's
/// `children_state`.
#[tokio::test]
async fn hierarchy_children_state_reads_real_state_events() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let parent_space = format!("!parent_{suffix}:localhost");
    let child_space = format!("!childspace_{suffix}:localhost");
    let grandchild = format!("!grandchild_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");

    seed_room_with_creator(&pool, &parent_space, &creator).await;
    seed_room_with_creator(&pool, &child_space, &creator).await;
    seed_room_with_creator(&pool, &grandchild, &creator).await;
    seed_space(&pool, &parent_space, &creator).await;
    let child_space_id = seed_space(&pool, &child_space, &creator).await;

    // Public so the anonymous hierarchy call may see the nested space.
    sqlx::query("UPDATE spaces SET is_public = TRUE WHERE space_id = ANY($1)")
        .bind(vec![parent_space.clone(), child_space_id.clone()])
        .execute(pool.as_ref())
        .await
        .expect("make spaces public");
    sqlx::query("UPDATE rooms SET is_public = TRUE WHERE room_id = ANY($1)")
        .bind(vec![parent_space.clone(), child_space_id.clone(), grandchild.clone()])
        .execute(pool.as_ref())
        .await
        .expect("make rooms public");

    // parent -> child space -> grandchild.
    svc.add_child(AddChildRequest {
        space_id: parent_space.clone(),
        room_id: child_space_id.clone(),
        sender: creator.clone(),
        is_suggested: false,
        via_servers: vec!["localhost".to_string()],
    })
    .await
    .expect("add child space");
    svc.add_child(AddChildRequest {
        space_id: child_space_id.clone(),
        room_id: grandchild.clone(),
        sender: creator.clone(),
        is_suggested: true,
        via_servers: vec!["localhost".to_string()],
    })
    .await
    .expect("add grandchild");

    // Drop the index row only; the real state event remains.
    sqlx::query("DELETE FROM space_children WHERE space_id = $1 AND room_id = $2")
        .bind(&child_space_id)
        .bind(&grandchild)
        .execute(pool.as_ref())
        .await
        .expect("delete index row");

    let resp =
        svc.get_space_hierarchy_v1(&parent_space, 2, false, None, None, None).await.expect("get_space_hierarchy_v1");

    let child_node = resp
        .rooms
        .iter()
        .find(|room| room.room_id == child_space_id)
        .expect("child space must appear in the hierarchy");
    let grandchild_state = child_node
        .children_state
        .iter()
        .find(|event| event.get("state_key").and_then(|key| key.as_str()) == Some(grandchild.as_str()))
        .expect("grandchild must come from the real m.space.child state event, not the index");
    assert_eq!(grandchild_state["type"], "m.space.child");
    assert_eq!(grandchild_state["content"], serde_json::json!({"via": ["localhost"], "suggested": true}));
    assert_eq!(grandchild_state["sender"], creator);
}

/// An empty `via` list must be filled with this server's name so the child
/// link is not mistaken for a removal marker.
#[tokio::test]
async fn add_child_with_empty_via_defaults_to_server_name() {
    let pool = require_test_pool().await;
    let svc = build_service(&pool);

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let child_room = format!("!child_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");
    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &child_room, &creator).await;
    let space_id = seed_space(&pool, &space_room, &creator).await;

    let child = svc
        .add_child(AddChildRequest {
            space_id,
            room_id: child_room.clone(),
            sender: creator,
            is_suggested: false,
            via_servers: vec![],
        })
        .await
        .expect("add_child");
    assert_eq!(child.via_servers, vec!["localhost".to_string()]);
    let (_, content) =
        latest_space_child_event(&pool, &space_room, &child_room).await.expect("m.space.child state event");
    assert_eq!(content["via"], serde_json::json!(["localhost"]));
}

/// Generic `m.space.child` state writes (e.g. `/send_state` on a space room)
/// must project into the `space_children` index, and empty content must remove
/// the child row.
#[tokio::test]
async fn generic_space_child_state_event_projects_index() {
    let pool = require_test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let space_room = format!("!space_{suffix}:localhost");
    let child_room = format!("!child_{suffix}:localhost");
    let creator = format!("@creator_{suffix}:localhost");
    seed_room_with_creator(&pool, &space_room, &creator).await;
    seed_room_with_creator(&pool, &child_room, &creator).await;
    seed_space(&pool, &space_room, &creator).await;
    let pool_arc = Arc::new(pool.clone());
    let storage = SpaceStorage::new(&pool_arc, "localhost");
    let messaging = build_messaging(&pool_arc);

    let build_params = |content: serde_json::Value| synapse_storage::CreateEventParams {
        event_id: format!("${}:localhost", uuid::Uuid::new_v4()),
        room_id: space_room.clone(),
        user_id: creator.clone(),
        event_type: "m.space.child".to_string(),
        content,
        state_key: Some(child_room.clone()),
        origin_server_ts: synapse_common::current_timestamp_millis(),
        redacts: None,
    };
    messaging
        .create_event(build_params(serde_json::json!({"via": ["localhost"], "suggested": true})), None)
        .await
        .expect("add m.space.child state event");
    let children = storage.get_space_children(&space_room).await.expect("get_space_children");
    assert_eq!(children.len(), 1, "generic state write must be projected into the index");
    assert_eq!(children[0].room_id, child_room);
    assert!(children[0].is_suggested);

    messaging.create_event(build_params(serde_json::json!({})), None).await.expect("remove state event");
    let children = storage.get_space_children(&space_room).await.expect("get_space_children");
    assert!(children.is_empty(), "empty m.space.child content must remove the index row");
}
