//! `m.room.member` 事件投影到房间的 resolved-state record（MSC4297 v2.1）。
//!
//! 从 `service.rs` 抽出（该文件是体积基线的 grandfathered 文件，只许变短）。
//!
//! 这里是**所有**成员关系变更的汇点：本地 join/leave/kick/ban 与联邦入站
//! `m.room.member` 都经过它。因此除了投影，SFU 侧的收尾（成员离开即摘除
//! LiveKit 连接，MSC4195 §5.2.9）也挂在这里 —— 见
//! [`MembershipService::after_membership_committed`]。

use super::service::MembershipService;

impl MembershipService {
    /// 把一个**已提交**的 `m.room.member` 事件投影到房间的 resolved state record。
    ///
    /// 本模块里每条成员关系路径都直接走
    /// [`EventWriter::create_event`](synapse_storage::event::EventWriter::create_event)，
    /// 绕过了 `MessagingService::create_event_with_graph` —— 那条通常维护 record 的缝。
    /// 不补这一次调用，record 会停在房间最后一次非成员状态写入上，于是 `/state`、
    /// `/sync` 与历史可见性判定继续给出**旧的**成员关系（P0-2 / I-13：invite 成功了，
    /// 但被邀请人永远不出现在 current state 里）。
    ///
    /// 调用方只能传已提交的事件：record 的回溯通过连接池读 DAG。
    /// 尽力而为 —— 事件已经落库，投影失败只记日志，退化为「从事件日志推导」。
    pub(crate) async fn project_member_state(&self, room_id: &str, event_id: &str, state_key: &str) {
        if !self.room_storage.room_exists(room_id).await.unwrap_or(false) {
            // 不存在的房间，事件不可能属于任何 record。
            return;
        }
        let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.event_writer.pool());
        let record = crate::room::state_record::StateRecord {
            event_reader: self.event_reader.as_ref(),
            room_storage: self.room_storage.as_ref(),
            state_groups: &state_groups,
            resolution_cache: &self.resolution_cache,
        };
        if let Err(error) = record.after_state_event(room_id, event_id, "m.room.member", state_key).await {
            ::tracing::warn!(
                room_id = %room_id,
                event_id = %event_id,
                state_key = %state_key,
                error = %error,
                "Failed to project the membership event onto the room's resolved-state record"
            );
        }

        // 投影失败也要收尾：SFU 清理只依赖「事件已提交」这一事实，与 record 无关。
        self.after_membership_committed(room_id, event_id, state_key).await;

        // O-14：投影完成后再失效一次 `room_state:{room_id}`。
        //
        // 各 membership 调用方此前只在投影**前**清缓存；投影期间如果有 sliding sync
        // 读到了旧的 resolved state 并回填缓存，投影完成后不会再清，旧 invite 就会
        // 一直留在缓存里直到 TTL 到期或下一次状态事件。放在汇点里兜底，保证所有
        // 成员关系路径（本地与联邦）最终都清掉投影完成后的缓存。
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;
    }
}
