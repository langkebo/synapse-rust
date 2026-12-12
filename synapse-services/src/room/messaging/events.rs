//! Room event operations: state events, event CRUD, signatures, create_event.

use synapse_common::error::ApiError;

mod queries;
mod reads;
mod writes;

#[cfg(test)]
mod tests;

/// Whether a PostgreSQL error is the btree "index tuple too large" rejection.
///
/// SQLSTATE `54000` covers every `program_limit_exceeded`; the message check
/// keeps us from mislabelling a different limit as a payload problem.
fn is_storage_limit_exceeded(code: Option<&str>, message: &str) -> bool {
    code == Some("54000") && message.contains("index row size")
}

/// Translate an event-row INSERT failure into the client-facing error.
///
/// An oversized btree tuple is a property of the payload, not a server fault:
/// returning `500 M_UNKNOWN` made clients retry an event that can never be
/// stored. `413 M_TOO_LARGE` tells them to shrink or split it (BE-12).
fn event_write_error(context: &'static str, err: sqlx::Error) -> ApiError {
    let limit_exceeded =
        err.as_database_error().is_some_and(|db| is_storage_limit_exceeded(db.code().as_deref(), db.message()));
    if limit_exceeded {
        tracing::warn!(%context, error = %err, "event rejected: exceeds a PostgreSQL storage limit");
        return ApiError::too_large("Event is too large to be stored");
    }
    ApiError::internal_with_cause(context, err)
}
