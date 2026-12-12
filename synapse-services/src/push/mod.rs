/// The `gateway` module.
pub mod gateway;
/// `kind: "http"` pusher 的事件投递。
pub mod http_pusher;
/// The `providers` module.
pub mod providers;
/// ERR-03：HTTP pusher 投递失败后的重投后台任务。
pub mod retry_worker;
/// The `service` module.
pub mod service;

// Push domain group — re-exports push::service notification types under `push::`.
pub use providers::NotificationPayload;
pub use service::{PushNotificationService, SendNotificationRequest};

// P7.4 — additional push-domain service re-export (previously a root module only).
pub use crate::client_push_service::*;
pub use synapse_storage::push_notification::{PushDevice, RegisterDeviceRequest};

pub use synapse_storage::push_notification::PushConfigEntry;
