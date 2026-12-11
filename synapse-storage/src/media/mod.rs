/// The `backend` module.
pub mod backend;
/// The `chunked_upload` module.
pub mod chunked_upload;
/// The `chunked_upload_types` module.
pub mod chunked_upload_types;
/// The `filesystem` module.
pub mod filesystem;
/// The `models` module.
pub mod models;
/// The `quarantine_stream` module.
pub mod quarantine_stream;
/// 房间媒体访问判定（MSC3916 / SEC-06）。
pub mod room_access;
/// The `s3` module.
pub mod s3;

pub use backend::*;
pub use chunked_upload::*;
pub use models::*;
pub use quarantine_stream::*;
pub use room_access::*;

// Media domain group — re-exports media_quota types under `media::`.
// Consumers should prefer `synapse_storage::media::MediaQuotaStorage` over
// the flat `synapse_storage::MediaQuotaStorage`.
pub use crate::media_quota::{
    CreateQuotaConfigRequest, MediaQuotaAlert, MediaQuotaConfig, MediaQuotaStorage, MediaUsageLog, QuotaCheckResult,
    ServerMediaQuota, SetUserQuotaRequest, UpdateUsageRequest, UserMediaQuota,
};

// P7.3: url_preview_storage and voice are media-related storage modules —
// group them under `media::` so they are flat-re-exported via
// `pub use media::*;` rather than via explicit flat re-exports in lib.rs.
#[cfg(feature = "voice-extended")]
pub use crate::voice::{VoiceAggregatedStats, VoiceStorage, VoiceUsageRecord, VoiceUserAggregatedStats};
