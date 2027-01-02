//! Persistent storage for the Key Transparency log (Top 10 #5).
//!
//! Three append-only tables back the log:
//!
//! * `key_transparency_entries` — one row per `(log_id, leaf_index)` holding
//!   the key binding and its RFC 6962 leaf hash. Appends are serialised with a
//!   transaction-scoped advisory lock so leaf indices stay contiguous.
//! * `key_transparency_heads` — every signed tree head ever published, keyed
//!   by `(log_id, tree_size)`. A second head for the same size must carry the
//!   same root; any mismatch is equivocation and is reported by the caller.
//! * `key_transparency_gossip_observations` — witness STH observations used to
//!   detect split views (same size, different root).

use std::sync::Arc;

use sqlx::PgPool;
use synapse_common::current_timestamp_millis;

/// Advisory-lock key serialising leaf appends across worker instances.
/// Chosen as a fixed 64-bit constant ("KTLEAF01" in ASCII) that cannot collide
/// with the small integer keys used by other advisory-lock call sites.
const APPEND_LOCK_KEY: i64 = 0x4b54_4c45_4146_3031;

/// A persisted key-binding entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTransparencyEntryRow {
    /// Log identifier.
    pub log_id: String,
    /// Zero-based append index.
    pub leaf_index: i64,
    /// Matrix user ID.
    pub user_id: String,
    /// Matrix device ID.
    pub device_id: String,
    /// Matrix key ID (for example `ed25519:DEVICE`).
    pub key_id: String,
    /// Base64 public key material.
    pub public_key: String,
    /// RFC 6962 leaf hash (32 bytes).
    pub leaf_hash: Vec<u8>,
    /// Insertion timestamp in milliseconds.
    pub created_ts: i64,
}

/// A new binding to append to the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKeyTransparencyEntry<'a> {
    /// Log identifier.
    pub log_id: &'a str,
    /// Matrix user ID.
    pub user_id: &'a str,
    /// Matrix device ID.
    pub device_id: &'a str,
    /// Matrix key ID.
    pub key_id: &'a str,
    /// Base64 public key material.
    pub public_key: &'a str,
    /// RFC 6962 leaf hash (32 bytes).
    pub leaf_hash: &'a [u8],
}

/// A persisted signed tree head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTransparencyHeadRow {
    /// Log identifier.
    pub log_id: String,
    /// Number of leaves covered.
    pub tree_size: i64,
    /// Merkle root hash (32 bytes).
    pub root_hash: Vec<u8>,
    /// Signature timestamp in milliseconds.
    pub signed_ts: i64,
    /// Base64 Ed25519 signature.
    pub signature: String,
}

/// A new signed tree head to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKeyTransparencyHead<'a> {
    /// Log identifier.
    pub log_id: &'a str,
    /// Number of leaves covered.
    pub tree_size: i64,
    /// Merkle root hash (32 bytes).
    pub root_hash: &'a [u8],
    /// Signature timestamp in milliseconds.
    pub signed_ts: i64,
    /// Base64 Ed25519 signature.
    pub signature: &'a str,
}

/// A witness STH observation recorded for gossip comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTransparencyGossipRow {
    /// Witness source identifier (origin or URL).
    pub source: String,
    /// Tree size claimed by the witness.
    pub tree_size: i64,
    /// Root hash claimed by the witness (base64).
    pub root_hash: String,
    /// Signature timestamp in milliseconds.
    pub signed_ts: i64,
    /// Base64 Ed25519 signature claimed by the witness.
    pub signature: String,
    /// Local observation timestamp in milliseconds.
    pub observed_ts: i64,
}

/// A new gossip observation to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKeyTransparencyGossipObservation<'a> {
    /// Log identifier.
    pub log_id: &'a str,
    /// Tree size claimed by the witness.
    pub tree_size: i64,
    /// Root hash claimed by the witness (base64).
    pub root_hash: &'a str,
    /// Witness source identifier.
    pub source: &'a str,
    /// Signature timestamp in milliseconds.
    pub signed_ts: i64,
    /// Base64 Ed25519 signature claimed by the witness.
    pub signature: &'a str,
}

/// Storage facade for the Key Transparency tables.
#[derive(Clone)]
pub struct KeyTransparencyStorage {
    pool: Arc<PgPool>,
}

impl KeyTransparencyStorage {
    /// Create a storage facade over the given pool.
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// Append a binding if absent and return its leaf index.
    ///
    /// Idempotent on `(log_id, user_id, device_id, key_id, public_key)`: a
    /// retry after a partial failure returns the original index instead of
    /// appending a duplicate leaf.
    pub async fn append_entry(&self, entry: &NewKeyTransparencyEntry<'_>) -> Result<u64, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let _locked =
            sqlx::query_scalar!(r#"SELECT (pg_advisory_xact_lock($1) IS NULL) AS "locked!""#, APPEND_LOCK_KEY)
                .fetch_one(&mut *tx)
                .await?;

        let existing = sqlx::query_scalar!(
            r#"
            SELECT leaf_index
            FROM key_transparency_entries
            WHERE log_id = $1 AND user_id = $2 AND device_id = $3 AND key_id = $4 AND public_key = $5
            LIMIT 1
            "#,
            entry.log_id,
            entry.user_id,
            entry.device_id,
            entry.key_id,
            entry.public_key
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(index) = existing {
            tx.commit().await?;
            return Ok(index as u64);
        }

        let next_index = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(MAX(leaf_index) + 1, 0) AS "next_index!"
            FROM key_transparency_entries
            WHERE log_id = $1
            "#,
            entry.log_id
        )
        .fetch_one(&mut *tx)
        .await?;

        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            INSERT INTO key_transparency_entries
                (log_id, leaf_index, user_id, device_id, key_id, public_key, leaf_hash, created_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            "#,
            entry.log_id,
            next_index,
            entry.user_id,
            entry.device_id,
            entry.key_id,
            entry.public_key,
            entry.leaf_hash,
            now
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(next_index as u64)
    }

    /// Load every leaf hash for a log ordered by `leaf_index`.
    pub async fn leaf_hashes(&self, log_id: &str) -> Result<Vec<Vec<u8>>, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT leaf_hash
            FROM key_transparency_entries
            WHERE log_id = $1
            ORDER BY leaf_index ASC
            "#,
            log_id
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// Count the leaves currently in a log.
    pub async fn entry_count(&self, log_id: &str) -> Result<u64, sqlx::Error> {
        let count = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM key_transparency_entries WHERE log_id = $1"#,
            log_id
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count as u64)
    }

    /// Find the most recent binding for a device key.
    pub async fn find_entry(
        &self,
        log_id: &str,
        user_id: &str,
        device_id: &str,
        key_id: &str,
    ) -> Result<Option<KeyTransparencyEntryRow>, sqlx::Error> {
        sqlx::query_as!(
            KeyTransparencyEntryRow,
            r#"
            SELECT log_id, leaf_index, user_id, device_id, key_id, public_key, leaf_hash, created_ts
            FROM key_transparency_entries
            WHERE log_id = $1 AND user_id = $2 AND device_id = $3 AND key_id = $4
            ORDER BY leaf_index DESC
            LIMIT 1
            "#,
            log_id,
            user_id,
            device_id,
            key_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// List every binding for a user in append order.
    pub async fn entries_for_user(
        &self,
        log_id: &str,
        user_id: &str,
    ) -> Result<Vec<KeyTransparencyEntryRow>, sqlx::Error> {
        sqlx::query_as!(
            KeyTransparencyEntryRow,
            r#"
            SELECT log_id, leaf_index, user_id, device_id, key_id, public_key, leaf_hash, created_ts
            FROM key_transparency_entries
            WHERE log_id = $1 AND user_id = $2
            ORDER BY leaf_index ASC
            "#,
            log_id,
            user_id
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// Fetch a signed head by tree size.
    pub async fn get_head(&self, log_id: &str, tree_size: i64) -> Result<Option<KeyTransparencyHeadRow>, sqlx::Error> {
        sqlx::query_as!(
            KeyTransparencyHeadRow,
            r#"
            SELECT log_id, tree_size, root_hash, signed_ts, signature
            FROM key_transparency_heads
            WHERE log_id = $1 AND tree_size = $2
            "#,
            log_id,
            tree_size
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// Fetch the newest signed head for a log.
    pub async fn latest_head(&self, log_id: &str) -> Result<Option<KeyTransparencyHeadRow>, sqlx::Error> {
        sqlx::query_as!(
            KeyTransparencyHeadRow,
            r#"
            SELECT log_id, tree_size, root_hash, signed_ts, signature
            FROM key_transparency_heads
            WHERE log_id = $1
            ORDER BY tree_size DESC
            LIMIT 1
            "#,
            log_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// Insert a signed head; returns `false` when the same `(log_id, tree_size)`
    /// already exists (caller must compare roots for equivocation).
    pub async fn insert_head(&self, head: &NewKeyTransparencyHead<'_>) -> Result<bool, sqlx::Error> {
        let now = current_timestamp_millis();
        let result = sqlx::query!(
            r#"
            INSERT INTO key_transparency_heads (log_id, tree_size, root_hash, signed_ts, signature, created_ts)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (log_id, tree_size) DO NOTHING
            "#,
            head.log_id,
            head.tree_size,
            head.root_hash,
            head.signed_ts,
            head.signature,
            now
        )
        .execute(&*self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Record a witness STH observation (deduplicated per source and root).
    pub async fn record_gossip_observation(
        &self,
        observation: &NewKeyTransparencyGossipObservation<'_>,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            INSERT INTO key_transparency_gossip_observations
                (log_id, tree_size, root_hash, source, signed_ts, signature, observed_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (log_id, tree_size, root_hash, source) DO NOTHING
            "#,
            observation.log_id,
            observation.tree_size,
            observation.root_hash,
            observation.source,
            observation.signed_ts,
            observation.signature,
            now
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// List observations for the same `(log_id, tree_size)` carrying a root
    /// different from `root_hash`; non-empty means a split view was observed.
    pub async fn conflicting_observations(
        &self,
        log_id: &str,
        tree_size: i64,
        root_hash: &str,
    ) -> Result<Vec<KeyTransparencyGossipRow>, sqlx::Error> {
        sqlx::query_as!(
            KeyTransparencyGossipRow,
            r#"
            SELECT source, tree_size, root_hash, signed_ts, signature, observed_ts
            FROM key_transparency_gossip_observations
            WHERE log_id = $1 AND tree_size = $2 AND root_hash <> $3
            ORDER BY observation_id ASC
            "#,
            log_id,
            tree_size,
            root_hash
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// List all observations for a log in insertion order.
    pub async fn list_gossip_observations(&self, log_id: &str) -> Result<Vec<KeyTransparencyGossipRow>, sqlx::Error> {
        sqlx::query_as!(
            KeyTransparencyGossipRow,
            r#"
            SELECT source, tree_size, root_hash, signed_ts, signature, observed_ts
            FROM key_transparency_gossip_observations
            WHERE log_id = $1
            ORDER BY observation_id ASC
            "#,
            log_id
        )
        .fetch_all(&*self.pool)
        .await
    }
}
