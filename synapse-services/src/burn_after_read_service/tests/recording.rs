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

pub(super) fn make_service(
    storage: Arc<dyn synapse_storage::burn_after_read::BurnAfterReadStoreApi>,
) -> Arc<super::BurnAfterReadService> {
    Arc::new(super::BurnAfterReadService::new(storage))
}

pub(super) fn assert_bad_request(err: &synapse_common::ApiError) {
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest, "expected a 400, got {err:?}");
}
