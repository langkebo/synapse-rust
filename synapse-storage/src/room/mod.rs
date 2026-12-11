/// The `admin` module.
pub mod admin;
/// The `api` module.
pub(crate) mod api;
/// The `models` module.
pub(crate) mod models;

pub use api::RoomStoreApi;
pub use models::*;

// Room domain group — re-exports room-related storage modules under `room::`.
// Consumers should prefer `synapse_storage::room::RoomMemberStorage` over the
// flat `synapse_storage::RoomMemberStorage`.
pub use crate::membership::{
    MemberStoreApi, RoomMember, RoomMemberStorage, SyncRoomsCursor, SyncRoomsPage, UserRoomMembership,
    SYNC_ROOMS_PAGE_SIZE,
};
pub use crate::room_account_data::{RoomAccountDataRecord, RoomAccountDataStorage, RoomAccountDataStoreApi};
pub use crate::thread::{
    CreateThreadReplyParams, CreateThreadRootParams, ThreadListParams, ThreadReadReceipt, ThreadRelation, ThreadReply,
    ThreadRoot, ThreadStatistics, ThreadStorage, ThreadStoreApi, ThreadSubscription, ThreadSummary, ThreadWithReplies,
};

// P7.3: relations/retention/room_summary/room_tag/beacon/widget/burn_after_read/friend_room
// are room-related storage modules, grouped under `room::` and re-exported via `pub use room::*;`.
#[cfg(feature = "beacons")]
pub use crate::beacon::{
    BeaconInfo, BeaconInfoWithLocations, BeaconLocation, BeaconStorage, CreateBeaconInfoParams,
    CreateBeaconLocationParams,
};
#[cfg(feature = "burn-after-read")]
pub use crate::burn_after_read::*;
#[cfg(feature = "friends")]
pub use crate::friend_room::{
    AddFriendToGroupParams, CreateFriendGroupParams, DirectRoomFallbackLink, DmPartnerRecord, FriendDmLink,
    FriendRequestRecord, FriendRoomStorage, RemoveFriendFromGroupParams, RenameFriendGroupParams,
};
pub use crate::relations::*;
pub use crate::retention::*;
pub use crate::room_summary::*;
pub use crate::room_tag::*;
#[cfg(feature = "widgets")]
pub use crate::widget::{CreateWidgetParams, Widget, WidgetPermission, WidgetSession, WidgetStorage, WidgetStoreApi};

mod cleanup;
#[cfg(test)]
mod cleanup_tests;

// CQ-04（2026-12-11）：原 `impl RoomStorage` 独占约 1480 行。按职责拆到下列子模块后，
// 本文件只保留类型/重导出、构造函数与仍在原地的单元测试；行为不变。
mod alias;
mod create;
mod directory;
mod lifecycle;
mod read;
mod read_marker;
mod receipt;
mod update;
mod version_tx;

use sqlx::{Pool, Postgres};
use std::sync::Arc;

impl RoomStorage {
    /// See [`encryption_from_is_encrypted`].
    pub(crate) fn encryption_from_is_encrypted(is_encrypted: Option<bool>) -> Option<String> {
        if is_encrypted.unwrap_or(false) {
            Some("m.megolm.v1.aes-sha2".to_string())
        } else {
            None
        }
    }

    /// B-7: Normalize a room alias by lowercasing the server_name portion.
    ///
    /// Per Matrix spec v1.11 § 4.3, the `server_name` part of a room alias is
    /// case-insensitive and is always lowercased before processing. The
    /// `localpart` is left as-is (spec-mandated case-sensitive).
    ///
    /// Example: `#Foo:Example.com` → `#Foo:example.com`
    pub(crate) fn normalize_alias_server(alias: &str) -> String {
        if let Some((local, server)) = alias.rsplit_once(':') {
            format!("{}:{}", local, server.to_ascii_lowercase())
        } else {
            // No `:` found; treat the whole string as localpart (edge case).
            alias.to_string()
        }
    }

    /// See [`new`].
    pub fn new(pool: &Arc<Pool<Postgres>>) -> Self {
        Self { pool: pool.clone() }
    }
}

#[cfg(test)]
mod db_tests;

#[cfg(test)]
mod remediation_db_tests;

#[cfg(test)]
mod api_dyn_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_from_is_encrypted_true() {
        let result = RoomStorage::encryption_from_is_encrypted(Some(true));
        assert_eq!(result, Some("m.megolm.v1.aes-sha2".to_string()));
    }

    #[test]
    fn encryption_from_is_encrypted_false() {
        let result = RoomStorage::encryption_from_is_encrypted(Some(false));
        assert_eq!(result, None);
    }

    #[test]
    fn encryption_from_is_encrypted_none() {
        let result = RoomStorage::encryption_from_is_encrypted(None);
        assert_eq!(result, None);
    }
}
