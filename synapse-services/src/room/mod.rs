// =============================================================================
// Room service module — consolidated room-related services
// =============================================================================
//
// This module combines room_service, room_summary_service, and space_service
// under a single `room/` module for structural convergence (Phase P2-1, P2-2).
//
// Domain-group re-exports:
//   pub use room::service as room_service;
//   pub use room::summary as room_summary_service;
//   pub use room::space as space_service;

/// The `backfill` module.
pub mod backfill;

/// 房间默认的 Megolm 算法标识。
///
/// DM 创建端点必须用它写 `m.room.encryption`（见 B-1）：
/// 只给 `preset: private_chat` **不等于加密房间**——`private_chat` 只管
/// join_rule / history_visibility，消息照样是明文，任何直连 vendor 端点的客户端都会造出明文私聊。
pub const MEGOLM_V1_ALGORITHM: &str = "m.megolm.v1.aes-sha2";

/// 私密房间（DM）的 Megolm 时间轮换周期：1 天。
///
/// 规范/客户端默认是 **7 天**。Megolm 没有 break-in recovery —— 叶棘轮一旦泄露，
/// 泄露前的内容在旧 session 里永久可解，缩短 session 生命周期是唯一可用的缓解，
/// 所以私聊按天轮换，而不是按周。
pub const DM_MEGOLM_ROTATION_PERIOD_MS: i64 = 86_400_000;

/// 私密房间（DM）的 Megolm 消息条数轮换阈值：50 条（默认 100）。
pub const DM_MEGOLM_ROTATION_PERIOD_MSGS: i64 = 50;

/// 私密 DM（`is_private: true`）的默认 retention：7 天。
///
/// B-5 只提供了 per-room retention 端点，没有默认值——客户端不显式设置就没有 TTL，
/// 「私密房间 N 天后消失」的承诺就永远依赖客户端自觉。这里给私密 DM 一个服务端默认值。
///
/// 注意：retention 只删除本服务器事件，不会联邦删除、也不删媒体（见交接文档 §3）。
pub const PRIVATE_DM_RETENTION_MAX_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// State event types carried from the old room into its replacement by
/// [`RoomService::upgrade_room`] (§10.3-2 的单一真相源).
///
/// Upstream `RoomUpgradeHandler._upgrade_room` copies exactly these types through
/// `initial_state`; the create transaction then writes them as real state events
/// (`create.rs` uses the copied `m.room.join_rules` to update `rooms.join_rule`
/// too, so sync and the directory stay honest). `name` / `topic` travel through
/// their dedicated `CreateRoomConfig` fields instead.
///
/// **Adding a type here is not enough**: the integration test
/// `room_service_tests_migrated::test_upgrade_transfers_every_listed_state_type`
/// iterates this slice, seeds one event per entry, and asserts each survives the
/// upgrade — a new entry without copy support turns that test red. Conversely,
/// dropping a type from this slice makes the same test verify one less type, so
/// the list cannot silently shrink either.
pub const UPGRADE_MIGRATED_STATE_TYPES: [&str; 12] = [
    "m.room.join_rules",
    "m.room.power_levels",
    "m.room.canonical_alias",
    "m.room.server_acl",
    "m.room.avatar",
    "m.room.guest_access",
    "m.room.retention",
    "m.room.history_visibility",
    "m.room.encryption",
    "m.space.child",
    "m.space.parent",
    // MSC4143: upstream v1.165 #20425 explicitly added the RTC slot to the
    // clone list so a call keeps working after an upgrade.
    "m.rtc.slot",
];

/// Outbound federation PDU construction/broadcast (single implementation).
pub(crate) mod federation_broadcast;
/// ERR-03: 补偿 worker，重投"签名前/广播中"失败的事件。
pub(crate) mod federation_broadcast_retry;
/// The `infrastructure` module.
pub mod infrastructure;
/// Canonical MSC3083 `allow`-array parsing shared by membership and summary.
mod join_rules;
/// The `lifecycle` module.
pub mod lifecycle;
pub use lifecycle::service::LifecycleService;
/// The `membership` module.
pub mod membership;
pub use membership::service::MembershipService;
/// The `messaging` module.
pub mod messaging;
pub use messaging::service::MessagingService;
/// MSC4140 dispatch of one due delayed event (extracted from the server loop).
pub mod scheduled_dispatch;
/// The `service` module.
pub mod service;
/// The `space` module.
pub mod space;
/// The `state` module.
pub mod state;
/// The room's resolved-state record (MSC4297 v2.1 wiring, F-1 write half).
pub(crate) mod state_record;
/// MSC4354 联邦 sticky 事件的补发（UG-7 catch-up）。
pub mod sticky_catch_up;
pub use state::service::RoomStateService;
pub use state_record::ResolutionCache;
/// The `summary` module.
pub mod summary;
/// The `utils` module.
pub mod utils;

// Room domain group — re-exports room sub-module types and sibling room-related
// service modules (typing_service) under `room::` so that
// Consumers reach these through the `synapse_services::room::*` paths.
pub use crate::typing_service::{TypingService, TypingUser};
pub use service::{
    decode_room_search_cursor, encode_room_search_cursor, CreateRoomConfig, RoomSearchCursor, RoomSearchOrder,
    RoomService, RoomServiceConfig, RoomTag, StickyEvent, MAX_STICKY_DURATION_MS,
};
pub use space::SpaceService;
pub use summary::{
    CreateRoomSummaryRequest, CreateSummaryMemberRequest, RoomSummaryMember, RoomSummaryResponse, RoomSummaryService,
    RoomSummaryState, RoomSummaryStats, UpdateRoomSummaryRequest, UpdateSummaryMemberRequest,
};

// P7.4 — additional room-domain service re-exports (previously flat in lib.rs).
#[cfg(feature = "beacons")]
pub use crate::beacon_service::BeaconService;
#[cfg(feature = "friends")]
pub use crate::friend_room_service::{
    decode_friend_list_cursor, encode_friend_list_cursor, DirectMapUpdateAction, DirectRoomSnapshot, DmPartnerInfo,
    EnsureDirectRoomResult, FriendListCursor, FriendListEntry, FriendListPage, FriendListRequest,
    FriendRoomCreateRoomConfig, FriendRoomService,
};
pub use crate::relations_service::*;
pub use crate::retention_service::*;
pub use crate::thread_service::*;
