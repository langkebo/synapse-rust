//! Transaction-scoped room version lookups.
//!
//! The graph-metadata write path needs the version **through the caller's
//! transaction**: a transaction that created the room must see its own
//! uncommitted `rooms` row. Keeping the query here (instead of in the service
//! layer) preserves that contract without a service-owned `sqlx::query!`
//! (ARC-03).

use sqlx::Postgres;

use super::RoomStorage;

impl RoomStorage {
    /// Reads the room version through `tx`, so a caller that created the room in
    /// the same transaction still sees it.
    pub async fn get_room_version_only_in_tx(
        &self,
        room_id: &str,
        tx: &mut sqlx::Transaction<'_, Postgres>,
    ) -> Result<Option<String>, sqlx::Error> {
        // Same SQL text as `get_room_version_only`, so both share one `.sqlx`
        // offline entry; only the connection differs.
        let version: Option<String> =
            sqlx::query_scalar!(r#"SELECT room_version AS "room_version!" FROM rooms WHERE room_id = $1"#, room_id)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(version)
    }
}
