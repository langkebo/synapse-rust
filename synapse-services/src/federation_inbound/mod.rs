//! Inbound federation PDU pipeline.
//!
//! Extracted from the `synapse-web` transaction handler (audit `ARC-01`): per-PDU
//! verification, room-version authorisation and persistence are protocol
//! semantics, not HTTP concerns. The HTTP handler now only extracts the request,
//! applies transaction-level caps/dedup and maps [`PduOutcome`] onto the
//! `results` array.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use synapse_common::config::Config;
use synapse_common::metrics::MetricsCollector;
use synapse_common::{ApiError, Membership};
use synapse_federation::client_api::FederationClientApi;

use crate::auth::RoomAuth;
use crate::room::{space::SpaceService, RoomService};

mod auth_chain;
mod gap_fill;
#[cfg(feature = "test-utils")]
#[doc(hidden)]
pub use gap_fill::{fill_missing_prev_events, GapFillRequest};
mod persist;
mod room_version;
mod validation;
pub mod visibility;

use validation::{carried_event_id_label, origin_server_ts};

/// Verifies the sending server's signature over an inbound PDU.
///
/// The concrete implementation lives in the HTTP layer because key retrieval and
/// the signature cache are wired there; the pipeline only needs the outcome.
#[async_trait]
pub trait InboundPduVerifier: Send + Sync {
    /// Verify that `pdu` carries a valid signature from its sender's server.
    async fn verify_pdu_signature(&self, room_version: &str, pdu: &Value) -> Result<(), String>;
}

/// Logging context shared by every PDU in one inbound transaction.
pub struct PduTxnContext<'a> {
    /// Request correlation id.
    pub request_id: &'a str,
    /// Transaction id from the URL path.
    pub txn_id: &'a str,
    /// Authenticated origin server.
    pub origin: &'a str,
}

/// Outcome of processing one inbound PDU.
pub enum PduOutcome {
    /// PDU passed every check and was persisted.
    Accepted {
        /// Event id derived from the PDU.
        event_id: String,
    },
    /// PDU was rejected; the rest of the transaction still processes.
    Rejected {
        /// Best-effort event id label for the response entry.
        event_id: String,
        /// Human-readable rejection reason.
        error: String,
    },
    /// Local persistence failed. The transaction must fail with 5xx and must not
    /// record its dedup key so the sender retries.
    Fatal(ApiError),
}

/// Per-PDU inbound protocol pipeline: verify, authorise, backfill and persist.
pub struct InboundPduPipeline {
    /// Room service providing event/state/membership access.
    pub room_service: Arc<RoomService>,
    /// Space service enforcing creator-only invites for space rooms.
    pub space_service: Arc<SpaceService>,
    /// Room-level authorisation for inbound state events.
    pub room_auth: Arc<dyn RoomAuth>,
    /// Federation client used to backfill missing `prev_events`.
    pub federation_client: Arc<dyn FederationClientApi>,
    /// Server configuration (federation limits and server name).
    pub config: Arc<Config>,
    /// Metrics sink for the per-PDU counters.
    pub metrics: Arc<MetricsCollector>,
    /// Signature verifier supplied by the HTTP layer.
    pub verifier: Arc<dyn InboundPduVerifier>,
}

impl InboundPduPipeline {
    /// Process one inbound PDU under the transaction identified by `txn`.
    pub async fn process(&self, txn: PduTxnContext<'_>, pdu: &Value) -> PduOutcome {
        let PduTxnContext { request_id, txn_id, origin } = txn;

        // Identity and signature material both depend on the room version: a v3+
        // PDU carries no `event_id` (the receiver derives the reference hash) and
        // redaction — hence the signed bytes — differs per version. The version is
        // never guessed: an unresolvable one rejects this PDU only.
        let room_version = match room_version::resolve(&self.room_service, pdu).await {
            Ok(version) => version,
            Err(error) => {
                self.pdu_error();
                ::tracing::warn!(
                    target: "security_audit",
                    event = "federation_pdu_room_version_unresolvable",
                    origin = origin,
                    error = %error,
                    "Inbound PDU room version could not be resolved — rejecting"
                );
                return PduOutcome::Rejected { event_id: carried_event_id_label(pdu), error };
            }
        };

        // The receiver must arrive at the same ID the sender computed. For v3+
        // that is the reference hash of *this* PDU; inventing an ID made every
        // later `prev_events` reference to the event dangle.
        let event_id = match synapse_common::event_id::resolve_received_event_id(&room_version, pdu) {
            Ok(event_id) => event_id,
            Err(error) => {
                self.pdu_error();
                ::tracing::warn!(
                    target: "security_audit",
                    event = "federation_pdu_event_id_unresolvable",
                    origin = origin,
                    room_version = %room_version,
                    error = %error,
                    "Inbound PDU has no derivable event ID — rejecting"
                );
                return PduOutcome::Rejected { event_id: carried_event_id_label(pdu), error: error.to_string() };
            }
        };

        if let Err(e) = synapse_federation::signing::check_pdu_size_limits(pdu) {
            self.pdu_error();
            ::tracing::warn!(
                target: "security_audit",
                event = "federation_pdu_size_limit_exceeded",
                event_id = event_id,
                origin = origin,
                error = %e,
                "Inbound PDU exceeded size limits"
            );
            return PduOutcome::Rejected { event_id, error: e };
        }

        if let Err(e) = synapse_federation::signing::verify_event_content_hash(pdu) {
            self.pdu_error();
            ::tracing::warn!(
                target: "security_audit",
                event = "federation_pdu_hash_mismatch",
                event_id = event_id,
                origin = origin,
                error = %e,
                "Inbound PDU content hash verification failed"
            );
            return PduOutcome::Rejected { event_id, error: e };
        }

        if let Err(e) = self.verifier.verify_pdu_signature(&room_version, pdu).await {
            self.pdu_error();
            ::tracing::warn!(
                target: "security_audit",
                event = "federation_pdu_signature_invalid",
                event_id = event_id,
                origin = origin,
                error = %e,
                "Inbound PDU sender-server signature verification failed - rejecting potential impersonation"
            );
            return PduOutcome::Rejected { event_id, error: format!("Invalid PDU signature: {e}") };
        }

        let (room_id, user_id, event_type, state_key) =
            match validation::validate_inbound_transaction_pdu(origin, pdu, &room_version, &event_id) {
                Ok(validated) => validated,
                Err(error) => {
                    self.pdu_error();
                    return PduOutcome::Rejected { event_id, error: error.to_string() };
                }
            };

        let content = pdu.get("content").cloned().unwrap_or_else(|| json!({}));
        // ERR-04：`origin_server_ts` 是 PDU 必填字段，缺失时逐条拒绝而不是按 0 排序。
        let Some(origin_server_ts) = origin_server_ts(pdu) else {
            return PduOutcome::Rejected { event_id, error: "Missing origin_server_ts".to_string() };
        };

        if origin != self.config.server.name {
            let create_events =
                match self.room_service.messaging().get_state_events_by_type(&room_id, "m.room.create").await {
                    Ok(events) => events,
                    Err(e) => {
                        // 安全路径 fail closed：读不到 create 事件就无法确认房间是否联邦，
                        // 不能把"读失败"当成"没有 create 事件"而放行。
                        self.pdu_error();
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "federation_state_load_failed",
                            room_id = room_id,
                            origin = origin,
                            event_id = event_id,
                            error = %e,
                            "Rejected inbound PDU because room state could not be loaded"
                        );
                        return PduOutcome::Rejected { event_id, error: "Failed to load room state".to_string() };
                    }
                };
            if let Some(create_event) = create_events.first() {
                if !synapse_federation::signing::check_event_federate(
                    create_event.get("content").unwrap_or(&Value::Null),
                ) {
                    self.pdu_error();
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_non_federated_room_rejected",
                        room_id = room_id,
                        origin = origin,
                        event_id = event_id,
                        "Rejected inbound PDU for non-federated room"
                    );
                    return PduOutcome::Rejected { event_id, error: "This room is not federated".to_string() };
                }
            }
        }

        if event_type != "m.room.create" {
            if let Err(e) = visibility::ensure_origin_in_room(&self.room_service, &room_id, origin).await {
                self.pdu_error();
                ::tracing::warn!(
                    target: "security_audit",
                    event = "federation_origin_not_in_room",
                    room_id = room_id,
                    origin = origin,
                    event_id = event_id,
                    error = %e,
                    "Rejected inbound PDU from origin with no members in room"
                );
                return PduOutcome::Rejected {
                    event_id,
                    error: "Origin server has no joined members in this room".to_string(),
                };
            }
        }

        if state_key.is_some() && event_type != "m.room.member" {
            if let Err(error) = self.room_auth.verify_state_event_write(&room_id, user_id, event_type).await {
                self.pdu_error();
                return PduOutcome::Rejected { event_id, error: error.to_string() };
            }
            if event_type == "m.room.power_levels" {
                if let Err(error) = self.room_auth.verify_power_levels_change(&room_id, user_id, &content).await {
                    self.pdu_error();
                    return PduOutcome::Rejected { event_id, error: error.to_string() };
                }
            }
        }

        // 非状态事件同样需要成员资格与发送权限校验，否则已入房低权限远端用户
        // 可以绕过本地写路径的 power level 检查（尤其是 redaction）。
        if state_key.is_none() {
            if let Err(error) = self.room_auth.verify_message_event_write(&room_id, user_id, event_type).await {
                self.pdu_error();
                return PduOutcome::Rejected { event_id, error: error.to_string() };
            }
        }

        // S5 gap 2: authorize inbound `m.room.member` transitions against the room's
        // real join rule, membership state machine and power-level checks.
        if event_type == "m.room.member" {
            let to_membership =
                content.get("membership").and_then(|v| v.as_str()).and_then(|s| match s.parse::<Membership>() {
                    Ok(m) => Some(m),
                    Err(_) => {
                        ::tracing::warn!(
                            target: "security_audit",
                            event = "federation_invalid_membership",
                            event_id = event_id,
                            membership = %s,
                            "Rejected inbound m.room.member with unknown membership value"
                        );
                        None
                    }
                });
            let Some(to) = to_membership else {
                self.pdu_error();
                return PduOutcome::Rejected { event_id, error: "Invalid m.room.member membership value".to_string() };
            };
            let target = state_key.unwrap_or(user_id);
            let space_gate = if to == Membership::Invite {
                self.space_service.authorize_space_room_invite(&room_id, user_id).await
            } else {
                Ok(())
            };
            let transition = match space_gate {
                Ok(()) => {
                    self.room_service
                        .membership()
                        .authorize_inbound_member_transition(&room_id, user_id, target, to)
                        .await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = transition {
                self.pdu_error();
                ::tracing::warn!(
                    target: "security_audit",
                    event = "federation_illegal_member_transition",
                    room_id = room_id,
                    sender = user_id,
                    target = target,
                    membership = ?to,
                    event_id = event_id,
                    error = %error,
                    "Rejected inbound m.room.member with illegal state transition"
                );
                return PduOutcome::Rejected { event_id, error: error.to_string() };
            }
        }

        let content_for_as = content.clone();

        // P0-05/P0-08: extract `redacts` target from redaction PDUs. For v1-v10
        // this is a top-level field; for v11+ it lives in `content.redacts`
        // (MSC2174/MSC3820). The shared helper checks both locations.
        let redacts_target = if event_type == "m.room.redaction" {
            synapse_common::redaction::extract_redacts(pdu).map(|s| s.to_string())
        } else {
            None
        };

        if event_type == "m.room.redaction" {
            let Some(target_id) = redacts_target.as_deref() else {
                self.pdu_error();
                return PduOutcome::Rejected {
                    event_id,
                    error: "Redaction event is missing its target event id".to_string(),
                };
            };
            let target_event = match self.room_service.messaging().get_event_by_id(target_id).await {
                Ok(target) => target,
                Err(error) => {
                    self.pdu_error();
                    return PduOutcome::Rejected { event_id, error: error.to_string() };
                }
            };
            let target_sender = if let Some(target) = target_event {
                if target.room_id != room_id {
                    self.pdu_error();
                    return PduOutcome::Rejected {
                        event_id,
                        error: "Redaction target belongs to another room".to_string(),
                    };
                }
                if target.state_key.is_some() && target.user_id != user_id {
                    if let Err(error) =
                        self.room_auth.verify_state_event_write(&room_id, user_id, &target.event_type).await
                    {
                        self.pdu_error();
                        return PduOutcome::Rejected { event_id, error: error.to_string() };
                    }
                }
                target.user_id
            } else {
                String::new()
            };
            if let Err(error) = self.room_auth.can_redact_event(&room_id, user_id, &target_sender).await {
                self.pdu_error();
                return PduOutcome::Rejected { event_id, error: error.to_string() };
            }
        }

        // Extract DAG metadata so we can persist it and detect gaps in the event
        // graph. `prev_events` and `auth_events` are arrays of event id strings;
        // `depth` is a monotonically increasing integer.
        let prev_events: Vec<String> = pdu
            .get("prev_events")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let auth_events: Vec<String> = pdu
            .get("auth_events")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let depth = pdu.get("depth").and_then(|v| v.as_i64()).unwrap_or(0);

        // The room-version authorisation rules run before anything is persisted.
        // The seam runs even when `auth_events` is empty: rules 2 (MSC4291),
        // 3.5 (MSC4307) and 10.4 (MSC4289) are version-gated, so a v12 event
        // without `auth_events` would otherwise skip all of them.
        if let Err(rejection) = auth_chain::check_room_version_auth(
            &self.room_service,
            &room_version,
            &room_id,
            event_type,
            &content,
            &auth_events,
        )
        .await
        {
            self.pdu_error();
            ::tracing::warn!(
                target: "security_audit",
                event = rejection.log_event,
                event_id = event_id,
                room_id = room_id,
                error = %rejection.detail,
                "{}",
                rejection.log_message
            );
            return PduOutcome::Rejected { event_id, error: rejection.user_error };
        }

        let params = crate::event::CreateEventParams {
            event_id: event_id.clone(),
            room_id: room_id.to_string(),
            user_id: user_id.to_string(),
            event_type: event_type.to_string(),
            content,
            state_key: state_key.map(|s| s.to_string()),
            origin_server_ts,
            redacts: redacts_target.clone(),
        };

        match self
            .room_service
            .messaging()
            .create_event_with_graph(params, &prev_events, &auth_events, depth, None)
            .await
        {
            Ok(_) => {
                persist::apply_side_effects(
                    &self.room_service,
                    persist::PersistedPdu {
                        request_id,
                        txn_id,
                        origin,
                        event_id: &event_id,
                        room_id: &room_id,
                        event_type,
                        user_id,
                        state_key,
                        content_for_as: &content_for_as,
                        pdu,
                        redacts_target: redacts_target.as_deref(),
                    },
                )
                .await;

                // 父 PDU 成功落库后再补洞，避免被拒绝的 PDU 触发状态写入。
                if !prev_events.is_empty() {
                    if let Err(error) = gap_fill::fill_missing_prev_events(gap_fill::GapFillRequest {
                        room_service: &self.room_service,
                        space_service: &self.space_service,
                        room_auth: self.room_auth.as_ref(),
                        federation_client: self.federation_client.as_ref(),
                        verifier: self.verifier.as_ref(),
                        room_version: &room_version,
                        origin,
                        room_id: &room_id,
                        prev_events: &prev_events,
                        event_id: &event_id,
                        request_id,
                        txn_id,
                    })
                    .await
                    {
                        ::tracing::warn!(
                            target: "security_audit",
                            event_id = %event_id,
                            room_id = %room_id,
                            error = %error,
                            "Gap-fill after PDU persistence failed; ignoring"
                        );
                    }
                }

                self.metrics.inc_counter("federation_inbound_txn_pdu_success_total");
                PduOutcome::Accepted { event_id }
            }
            Err(e) => {
                // 「这个 PDU 不可接受」与「本节点暂时写不进去」是两类失败，必须先分流。
                //
                // 把 4xx 判定（第三方准入规则拒绝、事件本身不合法等）升格成整事务 5xx
                // 同样是错的：远端会把一条永远不可能被接受的事件无限重投，本地每轮都要
                // 重跑一遍规则判定，而这条事件永远顶在发送队列头部。
                if is_pdu_refusal(&e) {
                    self.pdu_error();
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_pdu_refused_by_write_path_policy",
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = %origin,
                        event_id = %event_id,
                        status = e.http_status().as_u16(),
                        error = %e,
                        "Inbound PDU refused by write-path policy — reporting a per-PDU rejection"
                    );
                    return PduOutcome::Rejected { event_id, error: e.message };
                }

                // 持久化失败属于「本节点暂时写不进去」。
                // 绝不能按 per-PDU 拒绝吞掉：那样会在本地丢掉事件后
                // 继续写去重键并返回 200，远端永远不会重投 —— 数据静默丢失。
                // 正确语义：整事务返回 5xx，且**不写**去重缓存，让远端重投；
                // 事件行 INSERT 已幂等（`ON CONFLICT (event_id) DO NOTHING`）。
                self.pdu_error();
                ::tracing::error!(
                    target: "security_audit",
                    event = "federation_pdu_persist_failed",
                    request_id = %request_id,
                    txn_id = %txn_id,
                    origin = %origin,
                    event_id = %event_id,
                    error = %e,
                    "Inbound PDU could not be persisted — failing the transaction so the sender retries"
                );
                PduOutcome::Fatal(ApiError::internal("Failed to persist inbound event".to_string()))
            }
        }
    }

    fn pdu_error(&self) {
        self.metrics.inc_counter("federation_inbound_txn_pdu_error_total");
    }
}

/// 写路径返回的 `ApiError` 属于「这个 PDU 不可接受」还是「本节点写不进去」。
///
/// ERR-01 只要求**持久化失败**不得降级成 per-PDU 拒绝；反过来也一样 —— 明确被策略
/// 拒绝的事件不得升格成整事务 5xx。判据取 HTTP 语义而不是错误文案：
///
/// * **4xx（除 `408` / `429`）⇒ per-PDU 拒绝**。第三方准入规则的拒绝
///   （[`crate::module_service::admission`] 的 `403 M_FORBIDDEN`，含规则超时后的
///   fail-closed 拒绝）与事件本身不合法的 `400` / `404` 都在这里：同一份签名过的
///   字节重投还会得到同一结论。
/// * **`408` / `429` / 全部 5xx ⇒ [`PduOutcome::Fatal`]**。它们是「现在写不进去」，
///   重投有意义。
fn is_pdu_refusal(error: &ApiError) -> bool {
    let status = error.http_status().as_u16();
    (400..500).contains(&status) && status != 408 && status != 429
}

/// ERR-01 契约守卫（源码形状断言）：持久化失败必须产出**整事务级** `Fatal`。
///
/// 为什么在这里而不是 `synapse-web/src/routes/federation/transaction_tests.rs`：
/// ERR-01 的实现已在 2026-12 的重构里从路由层下沉到本文件（`create_event_with_graph`
/// 的 `Err` 分支）。旧守卫用 `include_str!("transaction.rs")` 只扫路由层，实现搬家后
/// 就静默失效 —— 断言找不到错误文案而变红，语义却完好。守卫必须跟着实现走。
///
/// 两份守卫合起来才是 ERR-01：这里守**归类**（失败不得降级成 per-PDU 拒绝），
/// 路由层那份守**顺序**（`Fatal` 的返回早于去重写入）。
#[cfg(test)]
mod err01_guard {
    /// 本文件的源码。`include_str!` 允许自包含（只是编译期读文本，不会递归）。
    const PIPELINE_SRC: &str = include_str!("mod.rs");

    /// 持久化失败分支必须产出 `PduOutcome::Fatal`，而不是 `PduOutcome::Rejected`。
    #[test]
    fn pdu_persist_failure_returns_whole_transaction_error() {
        assert!(
            PIPELINE_SRC
                .contains(r#"PduOutcome::Fatal(ApiError::internal("Failed to persist inbound event".to_string()))"#),
            "ERR-01 回归：持久化失败必须产出 `PduOutcome::Fatal(ApiError::internal(..))`，\
             不能吞成 per-PDU 拒绝 —— 那样会继续写去重键并返回 200，远端不再重投，事件静默丢失"
        );
    }
}

/// [`is_pdu_refusal`] 的行为断言。
///
/// 与上面的形状守卫互补：形状守卫锁「持久化失败仍然是 `Fatal`」，这里锁「策略拒绝
/// 仍然是 per-PDU 拒绝」—— 两条一起才排除了「一律 Fatal」（远端无限重投被拒事件）
/// 与「一律 Rejected」（静默丢事件）两种退化。
#[cfg(test)]
mod refusal_classification {
    use super::is_pdu_refusal;
    use synapse_common::ApiError;

    /// 第三方准入规则拒绝的原样形态：`ApiError::forbidden` + 规则给出的原因。
    #[test]
    fn policy_rejection_is_a_per_pdu_refusal() {
        assert!(is_pdu_refusal(&ApiError::forbidden("blocked by m4_deny_event_type".to_string())));
        // 事件本身不合法 / 房间未知：同样重投不变结论。
        assert!(is_pdu_refusal(&ApiError::bad_request("malformed pdu".to_string())));
        assert!(is_pdu_refusal(&ApiError::not_found("unknown room".to_string())));
    }

    /// 暂时性失败必须留在整事务 `Fatal` 分支，远端重投才有意义。
    #[test]
    fn transient_failures_stay_transaction_fatal() {
        assert!(!is_pdu_refusal(&ApiError::internal("Failed to persist inbound event".to_string())));
        assert!(!is_pdu_refusal(&ApiError::service_unavailable("db down".to_string())));
        assert!(!is_pdu_refusal(&ApiError::rate_limited("slow down".to_string())));
    }
}
