//! Core Matrix value types (`EventId`, `UserId`, `RoomAlias`, `Membership`, `SecretString`).

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

// ─────────────────────────────────────────────────────────────────────────────
// P3-9: Matrix ID newtypes — single source of truth
//
// All Matrix identifiers (user, room, event, alias, device, server) are wrapped
// in typed newtypes so that:
//   * the type system prevents `RoomId` being passed where `UserId` is wanted,
//   * `Eq + Hash` enables direct use in HashSet / HashMap / ordering,
//   * `FromStr` provides a single validation entry-point,
//   * `Display` emits the canonical Matrix wire form.
//
// Migration note: these types are introduced alongside existing `String`
// usage and may be adopted incrementally. They are *not* `Deref<Target=str>`
// to avoid accidentally bypassing `Display`; use `.as_str()` or `&*id`.
// ─────────────────────────────────────────────────────────────────────────────

/// Internal macro: define a Matrix ID newtype with the standard impls.
///
/// Usage:
///   `matrix_id!(UserId, "matrix.user_id");`
///
/// Generates:
///   * `pub struct $name(pub String);` (pub field for incremental adoption)
///   * `Display`, `FromStr`, `AsRef<str>`, `From<String>`, `From<&str>`
///   * `Serialize` / `Deserialize` (transparent string pass-through)
///   * `PartialEq` / `Eq` / `Hash`
///   * `Deref<Target = str>` (read-only convenience)
///
/// `kind` is a stable name used for error messages and Debug output.
macro_rules! matrix_id {
    ($name:ident, $kind:literal $(, doc = $doc:literal)?) => {
        $(#[doc = $doc])?
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            /// Construct from a raw, **unvalidated** string.
            ///
            /// Use `FromStr::from_str` for validated construction.
            #[inline]
            /// News the unchecked.
            pub fn new_unchecked(s: impl Into<String>) -> Self {
                Self(s.into())
            }

            /// Borrow the underlying raw string slice.
            #[inline]
            /// Returns a view as str.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            #[inline]
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl std::ops::Deref for $name {
            type Target = str;
            #[inline]
            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            #[inline]
            fn from(s: String) -> Self {
                Self(s)
            }
        }

        impl From<&str> for $name {
            #[inline]
            fn from(s: &str) -> Self {
                Self(s.to_string())
            }
        }

        impl PartialEq<str> for $name {
            #[inline]
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            #[inline]
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl FromStr for $name {
            type Err = $crate::types::IdParseError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                if s.is_empty() {
                    return Err(Self::Err { kind: $kind, reason: "empty".into() });
                }
                Ok(Self(s.to_string()))
            }
        }
    };
}

/// Error returned by `FromStr` impls when a Matrix ID fails validation.
#[derive(Debug, Clone, PartialEq, Eq)]
/// Represents IdParseError.
pub struct IdParseError {
    /// `kind` field.
    pub kind: &'static str,
    /// `reason` field.
    pub reason: String,
}

impl fmt::Display for IdParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {} id: {}", self.kind, self.reason)
    }
}

impl std::error::Error for IdParseError {}

matrix_id!(ServerName, "server_name", doc = "Homeserver name, e.g. `matrix.org`.");
matrix_id!(UserId, "user_id", doc = "Matrix user ID, e.g. `@alice:matrix.org`.");
matrix_id!(RoomId, "room_id", doc = "Matrix room ID, e.g. `!room:matrix.org`.");
matrix_id!(EventId, "event_id", doc = "Matrix event ID, e.g. `$event:matrix.org`.");
matrix_id!(RoomAlias, "room_alias", doc = "Matrix room alias, e.g. `#room:matrix.org`.");
matrix_id!(DeviceId, "device_id", doc = "Matrix device ID, e.g. `JLAIKJWLEI`.");
matrix_id!(TransactionId, "transaction_id", doc = "Client-generated transaction ID, e.g. `tn12345`.");
matrix_id!(MxcUri, "mxc_uri", doc = "MXC media URI, e.g. `mxc://matrix.org/AQDaVF...`.");
matrix_id!(MediaId, "media_id", doc = "Media upload ID generated by the server, e.g. `AQDaVFlbkQoErdOgqWRgiGSV`.");
matrix_id!(SessionId, "session_id", doc = "MSC4108 rendezvous session ID, opaque token.");
matrix_id!(BackupId, "backup_id", doc = "E2EE key backup version ID, e.g. `backup-1234567890`.");

/// Extract the server-name (domain) portion of a Matrix **user** MXID.
///
/// Returns `None` when `mxid` does not start with `@`, contains no `:`, or has
/// an empty server part. `@alice:example.com` → `Some("example.com")`.
///
/// This is the single implementation behind
/// `synapse_federation::signing::sender_server_name` and the federation web
/// module's copy of it (RD-1).
pub fn mxid_server_name(mxid: &str) -> Option<&str> {
    mxid.strip_prefix('@').and_then(|user| user.rsplit_once(':').map(|(_, server)| server)).filter(|s| !s.is_empty())
}

/// Return the last `:`-delimited segment of a Matrix ID.
///
/// For classic `@user:server` / `!opaque:server` IDs this is the server-name
/// part. When `id` contains no `:`, the whole input is returned unchanged,
/// matching the `.split(':').next_back()` idiom this replaces (RD-1).
pub fn mxid_server_segment(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(_, server)| server)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Represents RoomVersion.
pub struct RoomVersion {
    /// `identifier` field.
    pub identifier: String,
    /// `needs_authentication` field.
    pub needs_authentication: bool,
    /// `unstable_features` field.
    pub unstable_features: Option<serde_json::Value>,
}

impl RoomVersion {
    /// Performs v1.
    pub fn v1() -> Self {
        Self { identifier: "1".to_string(), needs_authentication: false, unstable_features: None }
    }

    /// Performs v2.
    pub fn v2() -> Self {
        Self {
            identifier: "2".to_string(),
            needs_authentication: true,
            unstable_features: Some(serde_json::json!({
                "org.matrix.msc2705.avi": true
            })),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
/// Represents Membership; see per-variant docs.
pub enum Membership {
    /// `Join` variant.
    Join,
    /// `Leave` variant.
    Leave,
    /// `Invite` variant.
    Invite,
    /// `Ban` variant.
    Ban,
    /// `Knock` variant.
    Knock,
}

impl fmt::Display for Membership {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Join => write!(f, "join"),
            Self::Leave => write!(f, "leave"),
            Self::Invite => write!(f, "invite"),
            Self::Ban => write!(f, "ban"),
            Self::Knock => write!(f, "knock"),
        }
    }
}

impl FromStr for Membership {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "join" => Ok(Self::Join),
            "leave" => Ok(Self::Leave),
            "invite" => Ok(Self::Invite),
            "ban" => Ok(Self::Ban),
            "knock" => Ok(Self::Knock),
            _ => Err(()),
        }
    }
}

/// Unified presence state enum used across the entire codebase.
///
/// Replaces the previously scattered `Presence` (common/types.rs),
/// `PresenceState` (worker/protocol.rs), and raw string comparisons
/// (`"online"`, `"offline"`, `"unavailable"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
/// Represents PresenceState; see per-variant docs.
pub enum PresenceState {
    /// `Online` variant.
    Online,
    /// `Unavailable` variant.
    Unavailable,
    /// `Offline` variant.
    Offline,
    /// `Busy` variant.
    Busy,
}

impl PresenceState {
    /// Returns a view as str.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Offline => "offline",
            Self::Unavailable => "unavailable",
            Self::Busy => "busy",
        }
    }

    /// Derive `last_active_ago` and `currently_active` from the presence
    /// state and an optional absolute timestamp (ms).
    pub fn derive_activity(&self, last_active_ts: Option<i64>, now_ts: i64) -> (Option<i64>, Option<bool>) {
        const CURRENTLY_ACTIVE_THRESHOLD_MS: i64 = 5 * 60 * 1000;
        match self {
            PresenceState::Offline => (None, None),
            PresenceState::Online => {
                let last_active_ago = last_active_ts.map(|ts| (now_ts - ts).max(0));
                let currently_active =
                    Some(last_active_ts.is_some_and(|ts| (now_ts - ts) <= CURRENTLY_ACTIVE_THRESHOLD_MS));
                (last_active_ago, currently_active)
            }
            PresenceState::Unavailable | PresenceState::Busy => {
                let last_active_ago = last_active_ts.map(|ts| (now_ts - ts).max(0));
                (last_active_ago, Some(false))
            }
        }
    }

    /// Whether this state represents an active (non-offline) user.
    pub fn is_active(&self) -> bool {
        !matches!(self, PresenceState::Offline)
    }

    /// All valid presence status strings (for validation).
    pub fn valid_strs() -> &'static [&'static str] {
        &["online", "offline", "unavailable", "away", "busy"]
    }

    /// Attempt to parse a presence string, returning `None` for unknown values.
    /// Maps `"away"` to `Unavailable` for compatibility.
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "online" => Some(PresenceState::Online),
            "offline" => Some(PresenceState::Offline),
            "unavailable" | "away" => Some(PresenceState::Unavailable),
            "busy" => Some(PresenceState::Busy),
            _ => None,
        }
    }
}

impl fmt::Display for PresenceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Online => write!(f, "online"),
            Self::Offline => write!(f, "offline"),
            Self::Unavailable => write!(f, "unavailable"),
            Self::Busy => write!(f, "busy"),
        }
    }
}

impl FromStr for PresenceState {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or_else(|| format!("Invalid presence state: {}", s))
    }
}

impl From<&str> for PresenceState {
    fn from(s: &str) -> Self {
        Self::from_str_opt(s).unwrap_or(PresenceState::Offline)
    }
}

/// Backward-compatible alias so existing `Presence` references can be
/// updated incrementally if desired.
pub type Presence = PresenceState;

#[derive(Clone, Default)]
/// Represents SecretString.
pub struct SecretString(String);

impl SecretString {
    /// Constructs a new instance.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Performs expose.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Exposes the owned.
    pub fn expose_owned(self) -> String {
        self.0
    }

    /// Constructs from env or.
    pub fn from_env_or(env_key: &str, default: &str) -> Self {
        Self(std::env::var(env_key).unwrap_or_else(|_| default.to_string()))
    }

    /// Constructs from env.
    pub fn from_env(env_key: &str) -> Option<Self> {
        std::env::var(env_key).ok().map(Self)
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretString([REDACTED])")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED]")
    }
}

impl Serialize for SecretString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str("[REDACTED]")
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Ok(Self(s))
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

#[cfg(test)]
mod tests;
