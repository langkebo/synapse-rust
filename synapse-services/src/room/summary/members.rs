//! 房间摘要成员分页查询（BE-02）。
//!
//! 原 `get_members` 无 `LIMIT`，HTTP 端点会把房间全量成员一次性返回；
//! 这里提供带 `limit`/`from` 的分页入口，并在服务层统一做上限收敛，
//! 保证任何调用方都拿不到无界结果。

use synapse_common::{ApiError, ApiResult};
use synapse_storage::room_summary::RoomSummaryMember;

use super::service::RoomSummaryService;
use super::{ROOM_SUMMARY_MEMBERS_PAGE_DEFAULT, ROOM_SUMMARY_MEMBERS_PAGE_MAX};

impl RoomSummaryService {
    /// 分页读取房间摘要成员。
    ///
    /// `limit` 缺省取 [`ROOM_SUMMARY_MEMBERS_PAGE_DEFAULT`]，并 clamp 到
    /// `1..=ROOM_SUMMARY_MEMBERS_PAGE_MAX`；`from` 负数按 0 处理。
    pub async fn get_members_page(
        &self,
        room_id: &str,
        limit: Option<i64>,
        from: Option<i64>,
    ) -> ApiResult<Vec<RoomSummaryMember>> {
        let limit = synapse_common::pagination::clamp_page_limit(
            limit,
            ROOM_SUMMARY_MEMBERS_PAGE_DEFAULT,
            ROOM_SUMMARY_MEMBERS_PAGE_MAX,
        );
        let offset = synapse_common::pagination::clamp_page_offset(from);

        self.storage
            .get_members_page(room_id, limit, offset)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get members page", e))
    }
}
