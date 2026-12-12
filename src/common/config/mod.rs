// Re-export config types directly from synapse_common
pub use synapse_common::config::auth::*;
pub use synapse_common::config::builtin_oidc::*;
pub use synapse_common::config::database::*;
pub use synapse_common::config::error::*;
pub use synapse_common::config::experimental::*;
pub use synapse_common::config::federation::*;
pub use synapse_common::config::identity::*;
pub use synapse_common::config::logging::*;
pub use synapse_common::config::mas::*;
pub use synapse_common::config::performance::*;
pub use synapse_common::config::policy_server::*;
pub use synapse_common::config::push::*;
pub use synapse_common::config::rate_limit::*;
pub use synapse_common::config::rendezvous::*;
pub use synapse_common::config::retention::*;
pub use synapse_common::config::search::*;
pub use synapse_common::config::security::*;
pub use synapse_common::config::self_destruct::*;
pub use synapse_common::config::server::*;
pub use synapse_common::config::sms::*;
pub use synapse_common::config::smtp::*;
pub use synapse_common::config::task_scheduler::*;
pub use synapse_common::config::translate::*;
pub use synapse_common::config::voip::*;
pub use synapse_common::config::worker::*;
pub use synapse_common::config::Config;
pub use synapse_common::config::MediaConfig;
pub use synapse_common::config::{ThirdPartyRuleConfig, ThirdPartyRuleModification, ThirdPartyRulesConfig};

// 2026-12-03（RD-5）：此薄壳层原有的 `#[cfg(test)] mod tests;` 已删除。
// 12 个测试与 synapse-common 的 32 个测试同名重复，其中仅有的 2 个独有场景
// （`server.map_style_url` 与 worker replication 的 `${VAR}` 插值）已迁入
// `synapse-common/src/config/tests.rs`。
