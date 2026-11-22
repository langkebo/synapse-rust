//! MSC4388 rendezvous transport for QR code sign-in.
//!
//! MSC4388 replaces MSC4108's ETag/`text/plain` relay with a JSON API guarded by
//! a `sequence_token` compare-and-swap. The two devices exchange opaque strings;
//! a stale token is reported as `409 IO_ELEMENT_MSC4388_CONCURRENT_WRITE`, and a
//! repeated `{txnId}` replays the recorded response instead of re-applying it.
//!
//! Endpoints (unstable `io.element.msc4388` prefix):
//!   GET    /rendezvous                — discover / `create_available`
//!   POST   /rendezvous                — create session
//!   GET    /rendezvous/{id}           — read session (poll)
//!   PUT    /rendezvous/{id}/{txnId}   — CAS update
//!   DELETE /rendezvous/{id}           — close session
//!
//! Everything is gated by `experimental.msc4388_mode` (`off` by default). The
//! session store itself lives in [`synapse_services::msc4388_rendezvous`].

use crate::routes::context::AuthContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::OptionalAuthenticatedUser;
use crate::routes::AppState;
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use synapse_common::config::Msc4388Mode;
use synapse_common::ApiError;
use synapse_services::msc4388_rendezvous::Msc4388SendOutcome;

/// Unstable errcode for a lost CAS race, per MSC4388 §Unstable prefix.
const CONCURRENT_WRITE_ERRCODE: &str = "IO_ELEMENT_MSC4388_CONCURRENT_WRITE";

/// See [`create_msc4388_rendezvous_router`].
pub fn create_msc4388_rendezvous_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/_matrix/client/unstable/io.element.msc4388/rendezvous", get(discover).post(create_session))
        .route("/_matrix/client/unstable/io.element.msc4388/rendezvous/{id}", get(read_session).delete(delete_session))
        .route("/_matrix/client/unstable/io.element.msc4388/rendezvous/{id}/{txn_id}", axum::routing::put(send))
        .with_state(state)
}

/// `POST /rendezvous` body. `data` may be absent (the MSC treats it as empty).
#[derive(Debug, Deserialize)]
struct CreateRequest {
    #[serde(default)]
    data: String,
}

/// `PUT /rendezvous/{id}/{txnId}` body.
#[derive(Debug, Deserialize)]
struct UpdateRequest {
    sequence_token: String,
    data: String,
}

#[derive(Debug, Serialize)]
struct DiscoverResponse {
    create_available: bool,
}

#[derive(Debug, Serialize)]
struct CreateResponse {
    id: String,
    sequence_token: String,
    expires_in_ms: i64,
}

#[derive(Debug, Serialize)]
struct ReadResponse {
    data: String,
    sequence_token: String,
    expires_in_ms: i64,
}

#[derive(Debug, Serialize)]
struct UpdateResponse {
    sequence_token: String,
}

/// GET /rendezvous — advertise whether this requester may create a session.
///
/// Answers `404 M_UNRECOGNIZED` when the feature is off, per the MSC's "404 when
/// the API is not enabled" rule.
async fn discover(State(ctx): State<AuthContext>, user: OptionalAuthenticatedUser) -> Result<Response, ApiError> {
    let mode = enabled_mode(&ctx)?;
    let create_available = match mode {
        Msc4388Mode::Off => return Err(disabled()),
        Msc4388Mode::Open => true,
        // `Authenticated` is only reachable when the caller is logged in.
        Msc4388Mode::Authenticated => user.user_id.is_some(),
    };

    Ok(axum::Json(DiscoverResponse { create_available }).into_response())
}

/// POST /rendezvous — create a session and return its id / first token.
///
/// The body is parsed *after* the `msc4388_mode` check on purpose: when the
/// feature is off the endpoint must answer `404 M_UNRECOGNIZED` even for a
/// request that carries no JSON body (an extractor would answer `400` first).
async fn create_session(
    State(ctx): State<AuthContext>,
    user: OptionalAuthenticatedUser,
    body: Bytes,
) -> Result<Response, ApiError> {
    let mode = enabled_mode(&ctx)?;
    if mode == Msc4388Mode::Authenticated && user.user_id.is_none() {
        return Err(ApiError::forbidden("Only authenticated users may create a rendezvous session"));
    }

    let request = parse_create_body(&body)?;
    let created = ctx.rendezvous_service.msc4388_create(request.data, user.user_id.is_some()).await?;
    Ok(axum::Json(CreateResponse {
        id: created.id,
        sequence_token: created.sequence_token,
        expires_in_ms: created.expires_in_ms,
    })
    .into_response())
}

/// GET /rendezvous/{id} — poll the current payload and next sequence token.
async fn read_session(
    State(ctx): State<AuthContext>,
    MatrixPath(id): MatrixPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    enabled_mode(&ctx)?;

    // The session id is a bearer capability, so it must never be reachable by
    // navigating to the URL directly (the id would land in history / Referer).
    if is_top_level_navigation(&headers) {
        return Err(ApiError::forbidden("Rendezvous sessions must be accessed by a Matrix client, not a browser"));
    }

    let snapshot = ctx.rendezvous_service.msc4388_get(&id).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(ReadResponse {
            data: snapshot.data,
            sequence_token: snapshot.sequence_token,
            expires_in_ms: snapshot.expires_in_ms,
        }),
    )
        .into_response())
}

/// PUT /rendezvous/{id}/{txnId} — compare-and-swap the payload.
///
/// Like [`create_session`], the body is parsed only once the feature is known to
/// be enabled so a disabled endpoint keeps answering `404`.
async fn send(
    State(ctx): State<AuthContext>,
    MatrixPath((id, txn_id)): MatrixPath<(String, String)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    enabled_mode(&ctx)?;

    let request: UpdateRequest =
        serde_json::from_slice(&body).map_err(|error| ApiError::not_json(format!("Invalid JSON body: {error}")))?;

    match ctx.rendezvous_service.msc4388_send(&id, &txn_id, &request.sequence_token, request.data).await? {
        Msc4388SendOutcome::Updated { sequence_token } => {
            Ok(axum::Json(UpdateResponse { sequence_token }).into_response())
        }
        Msc4388SendOutcome::ConcurrentWrite => Ok(concurrent_write_response()),
    }
}

/// DELETE /rendezvous/{id} — close the session. Unknown ids are `404`.
async fn delete_session(
    State(ctx): State<AuthContext>,
    MatrixPath(id): MatrixPath<String>,
) -> Result<Response, ApiError> {
    enabled_mode(&ctx)?;
    ctx.rendezvous_service.msc4388_delete(&id).await?;
    Ok((StatusCode::OK, axum::Json(json!({}))).into_response())
}

/// Read the serving policy, mapping `off` to the "endpoint not enabled" 404.
fn enabled_mode(ctx: &AuthContext) -> Result<Msc4388Mode, ApiError> {
    match ctx.config.experimental.msc4388_mode {
        Msc4388Mode::Off => Err(disabled()),
        mode => Ok(mode),
    }
}

fn disabled() -> ApiError {
    ApiError::unrecognized("MSC4388 rendezvous endpoints are not enabled on this homeserver".to_string())
}

/// Decode the create body, treating an absent body as `{ "data": "" }` per the MSC.
fn parse_create_body(body: &Bytes) -> Result<CreateRequest, ApiError> {
    if body.is_empty() {
        return Ok(CreateRequest { data: String::new() });
    }
    serde_json::from_slice(body).map_err(|error| ApiError::not_json(format!("Invalid JSON body: {error}")))
}

fn concurrent_write_response() -> Response {
    (
        StatusCode::CONFLICT,
        axum::Json(json!({
            "errcode": CONCURRENT_WRITE_ERRCODE,
            "error": "The provided sequence token is stale; re-read the session and retry with a new transaction id"
        })),
    )
        .into_response()
}

/// Detect a top-level, cross-site browser navigation using Fetch Metadata.
///
/// `Sec-Fetch-Mode: navigate` covers every browser navigation; the fallback
/// covers older browsers that only send `Sec-Fetch-Dest`/`Sec-Fetch-Site`.
fn is_top_level_navigation(headers: &HeaderMap) -> bool {
    let value = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());

    match value("sec-fetch-mode") {
        Some("navigate") => true,
        Some(_) => false,
        None => value("sec-fetch-dest") == Some("document") && value("sec-fetch-site") == Some("cross-site"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn navigation_detection_matches_fetch_metadata() {
        assert!(is_top_level_navigation(&headers(&[("sec-fetch-mode", "navigate")])));
        assert!(is_top_level_navigation(&headers(
            &[("sec-fetch-dest", "document"), ("sec-fetch-site", "cross-site"),]
        )));
        assert!(!is_top_level_navigation(&headers(&[("sec-fetch-mode", "cors"), ("sec-fetch-dest", "empty"),])));
        // Same-origin script fetches are not browser navigations.
        assert!(!is_top_level_navigation(&headers(&[
            ("sec-fetch-dest", "document"),
            ("sec-fetch-site", "same-origin"),
        ])));
        assert!(!is_top_level_navigation(&HeaderMap::new()));
    }
}
