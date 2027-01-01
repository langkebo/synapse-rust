use super::*;

/// P2-16: `POST /_matrix/key/v2/query` — spec-defined batch notary query.
///
/// Accepts a request body of the form:
/// ```json
/// { "server_keys": { "example.org": { "ed25519:abc": { "minimum_valid_until_ts": 123 } } } }
/// ```
/// Returns the spec-compliant wrapped format:
/// ```json
/// { "server_keys": [ { "server_name": ..., "verify_keys": ..., ... } ] }
/// ```
///
/// Per spec: "If no servers are given, the notary server must return an empty
/// server_keys array in the response."
pub(crate) async fn key_query_batch(
    State(ctx): State<FederationContext>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    enforce_notary_rate_limit(&ctx).await?;
    let Some(request_map) = body.get("server_keys").and_then(|v| v.as_object()) else {
        return Ok(Json(json!({ "server_keys": [] })));
    };

    if request_map.is_empty() {
        // Spec: empty request → empty server_keys array.
        return Ok(Json(json!({ "server_keys": [] })));
    }
    if request_map.len() > NOTARY_MAX_BATCH_ENTRIES {
        return Err(ApiError::bad_request(format!(
            "Too many servers in notary query (max {NOTARY_MAX_BATCH_ENTRIES})"
        )));
    }
    for server_name in request_map.keys() {
        validate_notary_server_name(server_name)?;
    }

    let entries: Vec<(String, Value)> = request_map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let results: Vec<Value> = tokio::time::timeout(NOTARY_QUERY_TIMEOUT, async {
        use futures::StreamExt;
        futures::stream::iter(entries.into_iter().map(|(server_name, criteria)| {
            let ctx = ctx.clone();
            async move {
                // Local server: return own keys.
                if server_name == ctx.server_name || server_name == ctx.config.federation.server_name {
                    return match resolve_server_keys(&ctx).await {
                        Ok(key) => Some(key),
                        Err(e) => {
                            ::tracing::warn!(
                                server_name = %server_name,
                                error = ?e,
                                "Failed to resolve own server keys for batch notary query"
                            );
                            None
                        }
                    };
                }

                // Remote server: fetch from origin. Use "*" for "all keys".
                // Extract a specific key_id if the criteria object has one.
                let key_id = criteria.as_object().and_then(|obj| obj.keys().next()).map_or("*", |k| k.as_str());
                match fetch_remote_server_keys_response(&ctx, &server_name, key_id).await {
                    Ok(response) => {
                        if validate_server_key_response(&response, &server_name).is_none() {
                            ::tracing::warn!(
                                server_name = %server_name,
                                key_id = %key_id,
                                "Batch notary query response failed validation; skipping"
                            );
                            return None;
                        }
                        Some(response)
                    }
                    Err(e) => {
                        ::tracing::warn!(
                            server_name = %server_name,
                            key_id = %key_id,
                            error = ?e,
                            "Failed to fetch remote server keys for batch notary query"
                        );
                        // Per spec: "Servers which are offline and have no cached keys
                        // will not be included in the result."
                        None
                    }
                }
            }
        }))
        .buffer_unordered(NOTARY_BATCH_CONCURRENCY)
        .filter_map(|item| async move { item })
        .collect()
        .await
    })
    .await
    .map_err(|_| ApiError::internal("Notary batch query timed out".to_string()))?;

    Ok(Json(json!({ "server_keys": results })))
}
