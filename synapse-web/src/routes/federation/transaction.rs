use crate::middleware::FederationRequestAuth;
use crate::routes::context::FederationContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::TransactionId;
use crate::routes::MatrixJson;
use crate::utils::auth::resolve_request_id;
use axum::{
    extract::{Extension, Json, State},
    http::HeaderMap,
};
use serde_json::{json, Value};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::*;
use synapse_services::federation_inbound::{InboundPduPipeline, InboundPduVerifier, PduOutcome, PduTxnContext};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

mod edus;
use crate::routes::federation::transaction::edus::log_edu_summary;
use crate::routes::federation::transaction::edus::process_inbound_edus_or_dropped as process_edus;

/// See [`send_transaction`].
pub(super) async fn send_transaction(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    headers: HeaderMap,
    MatrixPath(txn_id): MatrixPath<TransactionId>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    super::increment_counter(&ctx, "federation_inbound_txn_total");
    let request_id = resolve_request_id(&headers);

    let origin = body
        .get("origin")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("Origin required".to_string()))?;
    super::validate_federation_origin(&auth.origin, Some(origin))?;

    {
        let dedup_key = format!("federation_txn:{origin}:{txn_id}");
        let already_processed: Option<bool> = match ctx.cache.get(&dedup_key).await {
            Ok(val) => val,
            Err(e) => {
                ::tracing::warn!(
                    request_id = %request_id,
                    txn_id = %txn_id,
                    origin = %origin,
                    error = %e,
                    "Failed to read transaction dedup cache, proceeding as not processed"
                );
                None
            }
        };
        if already_processed.unwrap_or(false) {
            ::tracing::debug!(
                request_id = %request_id,
                txn_id = %txn_id,
                origin = %origin,
                "Dedup: transaction already processed, returning empty result"
            );
            super::increment_counter(&ctx, "federation_inbound_txn_dedup_total");
            return Ok(Json(json!({ "results": [] })));
        }
    }
    let pdus = body
        .get("pdus")
        .or_else(|| body.get("pdu"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| ApiError::bad_request("PDUs required".to_string()))?;
    let edus = body.get("edus").and_then(|v| v.as_array());
    let process_inbound_edus = ctx.config.federation.process_inbound_edus;
    let process_inbound_presence_edus = ctx.config.federation.process_inbound_presence_edus;
    let inbound_edus_max_per_txn = ctx.config.federation.inbound_edus_max_per_txn;
    let inbound_presence_updates_max_per_txn = ctx.config.federation.inbound_presence_updates_max_per_txn;

    let edus_array_ref = if process_inbound_edus { edus } else { None };
    let edus_total = edus_array_ref.map_or(0, Vec::len);

    // Validate BOTH count caps before any side effect runs. EDU dispatch persists
    // and forwards state, so an unbounded EDU list must not be processed ahead of
    // the PDU check (the previous order did exactly that). Exceeding either cap
    // truncates rather than rejects, which keeps the transaction idempotent: the
    // extras are simply not processed.
    //
    // F-02: PDU count cap is a config-driven value (default 50, Matrix spec
    // §4.1). Hard-coded 100 was generous but could be exploited for CPU
    // exhaustion on large txns — now bounded by configuration.
    let max_pdus = ctx.config.federation.inbound_max_pdus_per_txn.max(1);
    if pdus.len() > max_pdus {
        ::tracing::warn!(
            target: "security_audit",
            event = "federation_pdu_count_exceeded",
            origin = origin,
            pdu_count = pdus.len(),
            max = max_pdus,
            "Transaction contains too many PDUs - truncating"
        );
    }
    let pdus_to_process = &pdus[..capped_len(pdus.len(), max_pdus)];

    let edus_to_process = edus_array_ref.map(|edus| {
        if edus.len() > inbound_edus_max_per_txn {
            ::tracing::warn!(
                target: "security_audit",
                event = "federation_edu_count_exceeded",
                origin = origin,
                edu_count = edus.len(),
                max = inbound_edus_max_per_txn,
                "Transaction contains too many EDUs - truncating"
            );
        }
        &edus[..capped_len(edus.len(), inbound_edus_max_per_txn)]
    });

    if let Some(edus) = edus_to_process {
        let stats = process_edus(
            &ctx,
            origin,
            &txn_id,
            &request_id,
            edus,
            process_inbound_presence_edus,
            inbound_edus_max_per_txn,
            inbound_presence_updates_max_per_txn,
        )
        .await;
        log_edu_summary(&request_id, &txn_id, origin, pdus.len(), edus_total, &stats);
    }
    let mut results = Vec::new();

    // ARC-01: the per-PDU protocol pipeline (verify → authorise → backfill →
    // persist) lives in `synapse-services`. This handler only extracts the
    // request, applies the transaction-level caps/dedup and maps each outcome
    // onto the `results` array.
    let pipeline = InboundPduPipeline {
        room_service: ctx.room_service.clone(),
        space_service: ctx.space_service.clone(),
        room_auth: ctx.room_auth.clone(),
        federation_client: ctx.federation_client.clone(),
        config: ctx.config.clone(),
        metrics: ctx.metrics.clone(),
        verifier: Arc::new(ctx.clone()),
    };
    for pdu in pdus_to_process {
        let txn = PduTxnContext { request_id: &request_id, txn_id: &txn_id, origin };
        match pipeline.process(txn, pdu).await {
            PduOutcome::Accepted { event_id } => {
                results.push(json!({
                    "event_id": event_id,
                    "success": true
                }));
            }
            PduOutcome::Rejected { event_id, error } => {
                results.push(json!({
                    "event_id": event_id,
                    "error": error
                }));
            }
            PduOutcome::Fatal(error) => return Err(error),
        }
    }

    ::tracing::info!(
        request_id = %request_id,
        txn_id = %txn_id,
        origin = %origin,
        pdu_count = pdus.len(),
        "Processed federation transaction"
    );

    {
        let dedup_key = format!("federation_txn:{origin}:{txn_id}");
        let dedup_ttl = ctx.config.federation.txn_dedup_ttl_secs;
        if dedup_ttl > 0 {
            if let Err(e) = ctx.cache.set(&dedup_key, true, dedup_ttl).await {
                ::tracing::warn!(
                    request_id = %request_id,
                    txn_id = %txn_id,
                    origin = %origin,
                    error = %e,
                    "Failed to set transaction dedup cache"
                );
            }
        }
    }

    Ok(Json(json!({
        "results": results
    })))
}

/// HTTP-side [`InboundPduVerifier`]: the signature cache and key retrieval are
/// wired in this layer, so the service pipeline asks back through this adapter.
#[async_trait::async_trait]
impl InboundPduVerifier for FederationContext {
    async fn verify_pdu_signature(&self, room_version: &str, pdu: &Value) -> Result<(), String> {
        verify_pdu_sender_signature(self, room_version, pdu).await
    }
}

pub(crate) async fn verify_pdu_sender_signature(
    ctx: &FederationContext,
    room_version: &str,
    pdu: &Value,
) -> Result<(), String> {
    let sender = pdu.get("sender").and_then(|v| v.as_str()).ok_or_else(|| "Missing sender on PDU".to_string())?;
    let sender_server =
        super::sender_server_name(sender).ok_or_else(|| format!("Unparseable sender mxid: {sender}"))?;

    let signatures =
        pdu.get("signatures").and_then(|v| v.as_object()).ok_or_else(|| "PDU missing signatures field".to_string())?;
    let server_sigs = signatures
        .get(sender_server)
        .and_then(|v| v.as_object())
        .ok_or_else(|| format!("PDU has no signatures from sender server {sender_server}"))?;
    if server_sigs.is_empty() {
        return Err(format!("PDU signatures.{sender_server} is empty"));
    }

    // The signed bytes come from the same definition the signer uses
    // (`signature_material_bytes`): redaction per room version, minus
    // `age_ts`/`unsigned`, minus `event_id` for v3+.  Canonicalising the raw PDU
    // here (the previous behaviour) meant our own valid signatures failed our
    // own verification.
    let signed_bytes = synapse_federation::signing::signature_material_bytes(room_version, pdu)?;

    let mut last_error: Option<String> = None;
    for (key_id, sig_value) in server_sigs {
        let Some(signature) = sig_value.as_str() else {
            continue;
        };
        match crate::middleware::verify_federation_signature_with_cache(
            ctx,
            sender_server,
            key_id,
            signature,
            &signed_bytes,
            false,
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(e) => last_error = Some(e.message()),
        }
    }

    Err(last_error.unwrap_or_else(|| "No verifiable PDU signature".to_string()))
}

/// B5: Upper bound on the number of per-origin EDU semaphores retained in
/// `FederationContext::federation_inbound_edu_origin_semaphores`. Without a
/// bound, every distinct federation origin observed over the process lifetime
/// leaves a permanent entry (unbounded memory growth driven by remote peers).
const MAX_ORIGIN_EDU_SEMAPHORES: usize = 4096;

async fn acquire_origin_edu_permit(
    ctx: &FederationContext,
    origin: &str,
) -> Result<(OwnedSemaphorePermit, u64), ApiError> {
    let per_origin_limit = ctx.config.federation.inbound_edu_per_origin_max_concurrency.max(1);
    let semaphore = {
        let mut guard = ctx.federation_inbound_edu_origin_semaphores.lock().await;
        if !guard.contains_key(origin) && guard.len() >= MAX_ORIGIN_EDU_SEMAPHORES {
            // Evict idle entries first (all permits available => no in-flight
            // EDU processing is holding a reference), so eviction cannot let a
            // concurrent burst exceed the per-origin concurrency limit.
            guard.retain(|_, sem| sem.available_permits() < per_origin_limit);
            // If every entry is busy, drop one arbitrary entry to keep the map
            // hard-capped; the in-flight holder keeps its own `Arc` alive, so
            // only the map binding is reclaimed.
            if guard.len() >= MAX_ORIGIN_EDU_SEMAPHORES {
                if let Some(key) = guard.keys().next().cloned() {
                    guard.remove(&key);
                }
            }
        }
        guard.entry(origin.to_string()).or_insert_with(|| Arc::new(Semaphore::new(per_origin_limit))).clone()
    };

    super::acquire_with_timeout(semaphore, ctx.config.federation.inbound_edu_acquire_timeout_ms).await
}

async fn get_presence_backoff_remaining_ms(ctx: &FederationContext, origin: &str) -> Option<u64> {
    let now = current_timestamp_millis();
    let guard = ctx.federation_presence_backoff_until.read().await;
    let until = guard.get(origin).copied()?;
    (until > now).then_some((until - now) as u64)
}

/// Number of leading items to process for a configured cap.
///
/// Truncation (rather than rejection) matches the pre-existing PDU behaviour and
/// keeps the transaction idempotent — the surplus items are simply not
/// processed. A cap of `0` yields an empty slice.
fn capped_len(len: usize, cap: usize) -> usize {
    len.min(cap)
}

#[cfg(test)]
mod count_cap_tests {
    use super::capped_len;

    #[test]
    fn capped_len_never_exceeds_the_cap() {
        assert_eq!(capped_len(5, 10), 5);
        assert_eq!(capped_len(10, 5), 5);
        assert_eq!(capped_len(5, 5), 5);
    }

    #[test]
    fn capped_len_handles_empty_input_and_zero_cap() {
        assert_eq!(capped_len(0, 10), 0);
        assert_eq!(capped_len(3, 0), 0);
    }
}
