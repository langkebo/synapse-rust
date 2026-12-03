/// 成员分页查询（BE-02）。
pub mod members;
/// The `service` module.
pub mod service;
/// The `state` module.
pub mod state;
/// The `stats` module.
pub mod stats;

/// `/summary` 返回的 hero 数量上限（`get_heroes` / `get_heroes_batch` 共用）。
pub const ROOM_SUMMARY_HERO_LIMIT: i64 = 5;
/// 成员分页单页默认条数。
pub const ROOM_SUMMARY_MEMBERS_PAGE_DEFAULT: i64 = 100;
/// 成员分页单页上限。
pub const ROOM_SUMMARY_MEMBERS_PAGE_MAX: i64 = 500;

pub use service::{
    CreateRoomSummaryRequest, CreateSummaryMemberRequest, RoomSummaryMember, RoomSummaryResponse, RoomSummaryService,
    RoomSummaryState, RoomSummaryStats, UpdateRoomSummaryRequest, UpdateSummaryMemberRequest,
};
