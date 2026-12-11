use crate::routes::context::{CoreContext, FederationContext};
use crate::utils::encoding::decode_base64_32;
use axum::extract::State;
use axum::http::Request;
use axum::response::IntoResponse;
use axum::{body::Body, middleware::Next, response::Response};
use base64::Engine;
use serde_json::Value;
use std::sync::Arc;
use synapse_common::check_url_and_resolve;
use synapse_common::current_timestamp_millis;
use synapse_common::server_metrics::global_server_metrics;
use synapse_common::ApiError;
use tokio::sync::Semaphore;

mod middleware;
mod verify;

use middleware::*;
use verify::*;

pub(crate) use middleware::{is_local_federation_destination, verify_federation_signature_with_cache};

pub use middleware::{
    authenticate_federation_request, federation_auth_middleware, replication_http_auth_middleware,
    FederationRequestAuth,
};

#[cfg(test)]
mod tests;
