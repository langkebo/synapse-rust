//! 记录型 redactor 与测试辅助函数（从 `fake.rs` 拆出，避免该文件超出行数下限）。

use std::sync::{Arc, Mutex};

/// Records `redact_as_author` calls; `fail` injects a redaction error.
#[derive(Default)]
pub(super) struct RecordingRedactor {
    pub(super) calls: Mutex<Vec<(String, String, String)>>,
    pub(super) fail: bool,
}

#[async_trait::async_trait]
impl crate::burn_after_read_service::ports::BurnRedactor for RecordingRedactor {
    async fn redact_as_author(
        &self,
        room_id: &str,
        event_id: &str,
        author_user_id: &str,
    ) -> Result<(), synapse_common::ApiError> {
        if self.fail {
            return Err(synapse_common::ApiError::internal("injected redaction failure"));
        }
        self.calls.lock().expect("fake mutex poisoned").push((room_id.into(), event_id.into(), author_user_id.into()));
        Ok(())
    }
}

/// 测试用准入端口：始终返回「合格」事实。
///
/// B11 让 `ensure_burn_eligible` 在端口缺失时 fail-closed，因此凡是要穿过准入
/// 到达存储层的测试都必须显式注入准入来源（生产装配同款）。拒绝路径由
/// `eligibility.rs` 的专用 `FixedFacts` 覆盖。
pub(super) struct AllowAllEligibility;

#[async_trait::async_trait]
impl super::ports::BurnEligibilitySource for AllowAllEligibility {
    async fn gather(&self, _room_id: &str, _user_id: &str) -> synapse_common::ApiResult<super::ports::BurnRoomFacts> {
        Ok(super::ports::BurnRoomFacts {
            is_direct: true,
            joined_member_count: 2,
            is_private: true,
            peer: Some("@bob:ex.com".into()),
            is_mutual_friend: true,
            is_encrypted: true,
        })
    }

    // B25：以读者为主体复核时，默认实现是 fail-closed（`false`），会让所有
    // 正向 redaction 用例被判失格。测试端口显式返回「仍在房间、仍是好友」。
    async fn is_joined(&self, _room_id: &str, _user_id: &str) -> synapse_common::ApiResult<bool> {
        Ok(true)
    }

    async fn is_mutual_friend(&self, _a: &str, _b: &str) -> synapse_common::ApiResult<bool> {
        Ok(true)
    }
}

/// 测试用事件读取端口：为任何事件返回固定作者，模拟生产装配的
/// `RoomEventReader`。正常路径的 sweep 需要解析最初作者；若不注入，
/// P0-2 的 fail-closed 规则会把整批行当作「无法解析作者」直接死信。
/// 作者必须与 [`AllowAllEligibility`] 的 `peer` 一致：B25 的撤回前复核要求
/// 「收件人视角的 peer」就是原作者，否则会被判为「有第三人加入」而取消。
pub(super) struct AllowAllEventReader;

#[async_trait::async_trait]
impl super::ports::BurnEventReader for AllowAllEventReader {
    async fn get_event(&self, _room_id: &str, _event_id: &str) -> synapse_common::ApiResult<Option<serde_json::Value>> {
        Ok(Some(serde_json::json!({ "sender": "@bob:ex.com" })))
    }
}

/// 测试用事件读取端口：始终返回「事件不存在」，模拟登记表与事件图都取不到作者。
struct MissingEventReader;

#[async_trait::async_trait]
impl super::ports::BurnEventReader for MissingEventReader {
    async fn get_event(&self, _room_id: &str, _event_id: &str) -> synapse_common::ApiResult<Option<serde_json::Value>> {
        Ok(None)
    }
}

/// 测试用事件读取端口：始终返回「读取失败」，模拟瞬时 DB 故障。
pub(super) struct FailingEventReader;

#[async_trait::async_trait]
impl super::ports::BurnEventReader for FailingEventReader {
    async fn get_event(&self, _room_id: &str, _event_id: &str) -> synapse_common::ApiResult<Option<serde_json::Value>> {
        Err(synapse_common::ApiError::internal("injected event read failure"))
    }
}

pub(super) fn make_service(
    storage: Arc<dyn synapse_storage::burn_after_read::BurnAfterReadStoreApi>,
) -> Arc<super::BurnAfterReadService> {
    Arc::new(
        super::BurnAfterReadService::new(storage)
            .with_eligibility(Arc::new(AllowAllEligibility))
            .with_event_reader(Arc::new(AllowAllEventReader)),
    )
}

/// 构造一个「作者不可解析」的服务：事件读取端口返回不存在，用于验证 dead-letter 路径。
pub(super) fn make_service_missing_author(
    storage: Arc<dyn synapse_storage::burn_after_read::BurnAfterReadStoreApi>,
) -> Arc<super::BurnAfterReadService> {
    Arc::new(
        super::BurnAfterReadService::new(storage)
            .with_eligibility(Arc::new(AllowAllEligibility))
            .with_event_reader(Arc::new(MissingEventReader)),
    )
}

pub(super) fn make_service_failing_reader(
    storage: Arc<dyn synapse_storage::burn_after_read::BurnAfterReadStoreApi>,
) -> Arc<super::BurnAfterReadService> {
    Arc::new(
        super::BurnAfterReadService::new(storage)
            .with_eligibility(Arc::new(AllowAllEligibility))
            .with_event_reader(Arc::new(FailingEventReader)),
    )
}

pub(super) fn assert_bad_request(err: &synapse_common::ApiError) {
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest, "expected a 400, got {err:?}");
}
