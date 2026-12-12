//! Outbound federation backfill: fetch historical events from peer servers
//! when local history is insufficient.
//!
//! Reference: `element-hq/synapse` `synapse/handlers/federation.py::FederationHandler.backfill`
//! and `synapse/federation/federation_client.py::FederationClient.backfill`.
//!
//! Trigger points:
//!   - Admin endpoint `POST /_synapse/admin/v1/rooms/{room_id}/backfill`
//!     (manual / testing — always fires immediately)
//!   - `/messages` backward pagination when local results are insufficient
//!     (best-effort, async — rate-limited via a per-room cooldown)
//!
//! Candidate-server selection: servers with a currently-joined member are
//! guaranteed (by Matrix federation invariants) to hold the room's history.
//! We iterate them in the order returned by the database; the first server
//! that returns a non-empty PDU batch wins.  This is simpler than Synapse's
//! depth-absolute-distance ranking but sufficient for the common case where
//! the room has a small number of federated peers.
//!
//! Rate limiting: the `/messages` best-effort trigger uses a per-room
//! cooldown (default 60 s) to avoid hammering peer servers when a client
//! retries backward pagination rapidly.  The admin endpoint bypasses the
//! cooldown for manual/testing use.

use std::sync::{Arc, LazyLock};
use std::time::Duration;
use synapse_common::current_timestamp_millis;

use synapse_common::error::{ApiError, ApiResult};
use synapse_federation::client_api::FederationClientApi;
use synapse_federation::signing::{check_pdu_size_limits, verify_event_content_hash, verify_pdu_signature_with_client};
use synapse_storage::CreateEventParams;

use super::service::RoomService;

/// Default number of events to request per `/backfill` call.
const DEFAULT_BACKFILL_LIMIT: u32 = 100;

/// Per-room cooldown for the `/messages` best-effort backfill trigger, in
/// milliseconds.  Prevents excessive federation requests when a client
/// retries backward pagination rapidly.
const BACKFILL_COOLDOWN_MS: i64 = 60_000;

/// Global per-room cooldown map for the `/messages` best-effort trigger.
/// Maps `room_id` → last backfill trigger timestamp (ms since epoch).
///
/// 有界 + TTL：`time_to_live` 使条目在最后一次触发 60s 后自动淘汰，
/// `max_capacity` 作为硬上限兜底，避免历史房间数增长导致 map 无界累积。
static BACKFILL_COOLDOWN: LazyLock<moka::sync::Cache<String, i64>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .time_to_live(Duration::from_millis(BACKFILL_COOLDOWN_MS as u64))
        .max_capacity(10_000)
        .build()
});

/// Result of a single backfill attempt against one candidate server.
#[derive(Debug, Clone)]
pub struct BackfillOutcome {
    /// Server we successfully backfilled from, if any.
    pub source_server: Option<String>,
    /// Number of events persisted (after dedup against existing local events).
    pub persisted_events: usize,
    /// Number of candidate servers that were tried.
    pub candidates_tried: usize,
}

/// Checks the per-room backfill cooldown.  Returns `true` if a backfill is
/// allowed to proceed (and records the trigger timestamp), or `false` if the
/// room is still within its cooldown window.
///
/// This is used by the `/messages` best-effort trigger to avoid hammering
/// peer servers when a client retries backward pagination rapidly.  The
/// admin endpoint does **not** use this check — manual triggers always fire
/// immediately.
pub fn check_backfill_cooldown(room_id: &str) -> bool {
    let now = current_timestamp_millis();
    if let Some(last_ts) = BACKFILL_COOLDOWN.get(room_id) {
        if now - last_ts < BACKFILL_COOLDOWN_MS {
            return false;
        }
    }
    BACKFILL_COOLDOWN.insert(room_id.to_string(), now);
    true
}

/// P1a 修复：批量存在性检查（替代循环内逐 PDU `get_event` 的 N+1 查询）。
///
/// 调用方先为每个 PDU 解析出规范事件 ID（v3+ 无 `event_id`，须按 reference
/// hash 推导，见 `resolve_received_event_id`），这里再把这些 ID 一次交给
/// `find_missing_event_ids`（底层 `WHERE event_id = ANY($1)`）。持久化循环用
/// 返回集合做 O(1) 去重，并在持久化成功后移除对应 ID，以保持"批内重复 PDU
/// 静默跳过"的原语义。
///
/// 只接收**已解析**的 ID：此前这里直接从 PDU 里读 `event_id`，于是 v3+ 的
/// 每个 PDU 都收集不到 ID ⇒ 缺失集合为空 ⇒ 回填把整批事件静默跳过。
async fn compute_missing_event_ids(
    event_reader: &Arc<dyn synapse_storage::event::EventReader>,
    event_ids: &[String],
) -> ApiResult<std::collections::HashSet<String>> {
    if event_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let missing = event_reader
        .find_missing_event_ids(event_ids)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to batch-check existing events for backfill", e))?;
    Ok(missing.into_iter().collect())
}

impl RoomService {
    /// Fetch historical events for `room_id` from federated peers and persist
    /// them locally (including DAG metadata via `create_event_with_graph`).
    ///
    /// The method is **best-effort**: errors from individual candidate servers
    /// are logged and the next candidate is tried.  Only errors that prevent
    /// any progress (e.g. no candidates, no seed events) are surfaced to the
    /// caller.
    pub async fn backfill_room_history(
        &self,
        federation_client: &Arc<dyn FederationClientApi>,
        room_id: &str,
        limit: Option<u32>,
    ) -> ApiResult<BackfillOutcome> {
        let limit = limit.unwrap_or(DEFAULT_BACKFILL_LIMIT);

        // 1. Collect candidate servers (joined members' home servers).
        let mut candidates = self
            .member_storage
            .get_joined_servers_in_room(room_id, &self.server_name)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load joined servers for backfill", e))?;

        if candidates.is_empty() {
            ::tracing::debug!(
                room_id = %room_id,
                "Backfill skipped: no federated candidates in room"
            );
            return Ok(BackfillOutcome { source_server: None, persisted_events: 0, candidates_tried: 0 });
        }

        // 2. Seed event IDs — the most recent events we already have.  The
        //    remote server walks backwards from these.
        let seed_event_ids = self
            .event_reader
            .get_latest_event_ids_in_room(room_id, 20)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load seed event IDs for backfill", e))?;

        if seed_event_ids.is_empty() {
            ::tracing::debug!(
                room_id = %room_id,
                "Backfill skipped: no local seed events"
            );
            return Ok(BackfillOutcome {
                source_server: None,
                persisted_events: 0,
                candidates_tried: candidates.len(),
            });
        }

        // 3. Room version — the federation `backfill` request needs it as the
        //    spec's required `v` parameter. Read once, before the candidate
        //    loop (it used to be read inside, after the response arrived).
        let room_version = self
            .room_storage
            .get_room_version_only(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room version for backfill", e))?
            .ok_or_else(|| ApiError::bad_request(format!("Backfill requested for unknown room {room_id}")))?;

        // The spec's `from` is a single pagination cursor, so walk backwards
        // from the newest locally-known event.
        let from_event_id = &seed_event_ids[0];

        // 4. Iterate candidates.  The first server that returns a non-empty
        //    PDU batch wins; remaining candidates are not tried.
        //
        //    Synapse additionally ranks candidates by absolute depth
        //    distance, but for rooms with a small federated footprint the
        //    simpler "first that answers" strategy is adequate and avoids
        //    an extra round of `get_event` probes.
        let mut tried = 0;
        for candidate in candidates.drain(..) {
            tried += 1;
            ::tracing::debug!(
                room_id = %room_id,
                candidate = %candidate,
                from_event_id = %from_event_id,
                limit = limit,
                "Requesting backfill from candidate"
            );

            let response =
                match federation_client.backfill(&candidate, room_id, &room_version, from_event_id, limit).await {
                    Ok(response) => response,
                    Err(error) => {
                        ::tracing::info!(
                            room_id = %room_id,
                            candidate = %candidate,
                            error = %error,
                            "Backfill candidate failed; trying next"
                        );
                        continue;
                    }
                };

            if response.pdus.is_empty() {
                ::tracing::debug!(
                    room_id = %room_id,
                    candidate = %candidate,
                    "Backfill candidate returned no PDUs"
                );
                continue;
            }

            // 4. Persist each PDU.  Skip events we already have locally —
            //    `create_event_with_graph` will fail on the unique event_id
            //    constraint, so we check first to avoid noisy error logs.
            //
            //    P1a 修复：一次性批量查询缺失集合（此前循环内逐 PDU 一次
            //    `get_event`，100 个 PDU = 100 次串行 DB 往返）。
            //
            //    U-13：v3+ 的 PDU **不带** `event_id`，必须按 reference hash
            //    推导。此前这里（以及 `compute_missing_event_ids`）只读
            //    `event_id` 字段 ⇒ v3+ 的每个回填 PDU 都被当成"缺 ID"跳过，
            //    回填对现代房间等于完全不工作；而签名校验也必须按房间版本
            //    的 redaction 取签名字节（房间版本在候选循环前已解析一次）。
            let resolved: Vec<(String, &serde_json::Value)> = response
                .pdus
                .iter()
                .filter_map(|pdu| match synapse_common::event_id::resolve_received_event_id(&room_version, pdu) {
                    Ok(event_id) => Some((event_id, pdu)),
                    Err(error) => {
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "backfill_pdu_event_id_unresolvable",
                            room_id = %room_id,
                            candidate = %candidate,
                            room_version = %room_version,
                            error = %error,
                            "Backfill PDU has no derivable event ID — skipping"
                        );
                        None
                    }
                })
                .collect();
            let resolved_ids: Vec<String> = resolved.iter().map(|(event_id, _)| event_id.clone()).collect();
            let mut missing_ids = compute_missing_event_ids(&self.event_reader, &resolved_ids).await?;
            let mut persisted = 0usize;
            for (event_id, pdu) in &resolved {
                let event_id = event_id.as_str();

                // Skip if already present locally (O(1) 内存判断；持久化成功后
                // 从集合移除，保持批内重复 PDU 静默跳过的原语义).
                if !missing_ids.contains(event_id) {
                    continue;
                }

                // N4: Verify PDU integrity before persisting.  Backfilled
                // events come from a remote server and must be validated the
                // same way as inbound transaction PDUs — a compromised peer
                // could otherwise inject forged events into room history.
                if let Err(e) = check_pdu_size_limits(pdu) {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "backfill_pdu_size_exceeded",
                        room_id = %room_id,
                        candidate = %candidate,
                        event_id = %event_id,
                        error = %e,
                        "Backfill PDU exceeded size limits — skipping"
                    );
                    continue;
                }

                if let Err(e) = verify_event_content_hash(pdu) {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "backfill_pdu_hash_mismatch",
                        room_id = %room_id,
                        candidate = %candidate,
                        event_id = %event_id,
                        error = %e,
                        "Backfill PDU content hash verification failed — skipping"
                    );
                    continue;
                }

                if let Err(e) = verify_pdu_signature_with_client(federation_client.as_ref(), &room_version, pdu).await {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "backfill_pdu_signature_invalid",
                        room_id = %room_id,
                        candidate = %candidate,
                        event_id = %event_id,
                        error = %e,
                        "Backfill PDU sender signature verification failed — skipping"
                    );
                    continue;
                }

                let pdu_room_id = pdu.get("room_id").and_then(|v| v.as_str()).unwrap_or(room_id);
                let pdu_user_id = pdu.get("sender").and_then(|v| v.as_str()).unwrap_or("");
                let pdu_event_type = pdu.get("type").and_then(|v| v.as_str()).unwrap_or("m.room.message");
                let pdu_content = pdu.get("content").cloned().unwrap_or(serde_json::json!({}));
                let pdu_state_key = pdu.get("state_key").and_then(|v| v.as_str()).map(String::from);
                let pdu_ost = pdu.get("origin_server_ts").and_then(|v| v.as_i64()).unwrap_or(0);
                let pdu_prev: Vec<String> = pdu
                    .get("prev_events")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let pdu_auth: Vec<String> = pdu
                    .get("auth_events")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let pdu_depth = pdu.get("depth").and_then(|v| v.as_i64()).unwrap_or(0);
                let pdu_redacts = pdu.get("redacts").and_then(|v| v.as_str()).map(String::from);

                let params = CreateEventParams {
                    event_id: event_id.to_string(),
                    room_id: pdu_room_id.to_string(),
                    user_id: pdu_user_id.to_string(),
                    event_type: pdu_event_type.to_string(),
                    content: pdu_content,
                    state_key: pdu_state_key,
                    origin_server_ts: pdu_ost,
                    redacts: pdu_redacts,
                };

                if let Err(error) =
                    self.messaging.create_event_with_graph(params, &pdu_prev, &pdu_auth, pdu_depth, None).await
                {
                    ::tracing::warn!(
                        room_id = %room_id,
                        candidate = %candidate,
                        event_id = %event_id,
                        error = %error,
                        "Failed to persist backfilled event"
                    );
                    continue;
                }
                // Persist the origin's signature/hash pair alongside the row, so
                // re-emitting this PDU stays byte-identical to what the origin
                // signed (`SignatureAction::KeepStored`); otherwise only our own
                // signature would accompany it.
                if let Some((hashes, signatures)) =
                    synapse_common::event_utils::signature_material(pdu.get("hashes"), pdu.get("signatures"))
                {
                    if let Err(error) =
                        self.messaging.update_event_signatures_and_hashes(event_id, &signatures, &hashes).await
                    {
                        ::tracing::warn!(
                            room_id = %room_id,
                            candidate = %candidate,
                            event_id = %event_id,
                            error = %error,
                            "failed to persist the origin server's signature material for a backfilled event"
                        );
                    }
                }
                // 持久化成功：从缺失集合移除，批内重复 PDU 将静默跳过。
                missing_ids.remove(event_id);
                persisted += 1;
            }

            ::tracing::info!(
                room_id = %room_id,
                source_server = %candidate,
                received_pdus = response.pdus.len(),
                persisted_events = persisted,
                "Backfill completed from candidate"
            );

            return Ok(BackfillOutcome {
                source_server: Some(candidate),
                persisted_events: persisted,
                candidates_tried: tried,
            });
        }

        ::tracing::info!(
            room_id = %room_id,
            candidates_tried = tried,
            "Backfill exhausted all candidates without receiving PDUs"
        );
        Ok(BackfillOutcome { source_server: None, persisted_events: 0, candidates_tried: tried })
    }
}

#[cfg(test)]
mod tests {
    //! P1a 修复的 TDD 测试：backfill 去重从"逐 PDU 一次 `get_event`"（N+1）
    //! 改为一次 `find_missing_event_ids` 批量查询。

    use super::*;
    use synapse_storage::event::{EventReader, RoomEvent};
    use synapse_storage::test_mocks::InMemoryEventStore;

    fn seeded_event(event_id: &str) -> RoomEvent {
        RoomEvent {
            event_id: event_id.to_string(),
            room_id: "!room:test.server".to_string(),
            user_id: "@alice:test.server".to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({}),
            state_key: None,
            depth: 1,
            origin_server_ts: 1_700_000_000_000,
            processed_ts: 1_700_000_000_000,
            not_before: 0,
            status: None,
            origin: "test.server".to_string(),
            stream_ordering: None,
            redacts: None,
            unsigned: None,
        }
    }

    #[tokio::test]
    async fn missing_event_ids_computed_in_one_batch() {
        let store = InMemoryEventStore::new();
        store.seed_events(vec![seeded_event("$existing1"), seeded_event("$existing2")]).await;
        let reader: Arc<dyn EventReader> = Arc::new(store);

        // U-13：调用方先为每个 PDU 解析出规范 ID（v3+ 由 reference hash 推导），
        // 再交给这里批量查询；无 ID 的 PDU 在解析阶段就被跳过，不会到达此处。
        let resolved_ids = vec![
            "$existing1".to_string(), // 已存在 → 不在缺失集
            "$new1".to_string(),      // 缺失
            "$new2".to_string(),      // 缺失
            "$new1".to_string(),      // 批内重复 → 仍在缺失集（持久化后由循环移除）
        ];

        let missing = compute_missing_event_ids(&reader, &resolved_ids).await.expect("batch query must succeed");

        assert!(missing.contains("$new1"));
        assert!(missing.contains("$new2"));
        assert!(!missing.contains("$existing1"));
        assert!(!missing.contains("$existing2"));
        assert_eq!(missing.len(), 2, "缺失集应恰好包含两个新事件（批内重复只计一次）");
    }

    #[tokio::test]
    async fn missing_event_ids_empty_when_all_present() {
        let store = InMemoryEventStore::new();
        store.seed_events(vec![seeded_event("$a"), seeded_event("$b")]).await;
        let reader: Arc<dyn EventReader> = Arc::new(store);

        let resolved_ids = vec!["$a".to_string(), "$b".to_string()];
        let missing = compute_missing_event_ids(&reader, &resolved_ids).await.unwrap();
        assert!(missing.is_empty());
    }

    #[tokio::test]
    async fn missing_event_ids_empty_input_short_circuits() {
        let reader: Arc<dyn EventReader> = Arc::new(InMemoryEventStore::new());
        let missing = compute_missing_event_ids(&reader, &[]).await.unwrap();
        assert!(missing.is_empty());
    }
}
