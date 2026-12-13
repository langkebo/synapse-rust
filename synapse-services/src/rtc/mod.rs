//! RTC (Real-Time Communication) 统一域
//!
//! 本模块将所有实时通信相关服务统一组织：
//!
//! - [`RtcInfraService`]: TURN/STUN 基础设施与凭证签发（原 VoipService）
//! - [`CallOrchestrationService`]: 1:1 通话信令 — invite/answer/candidates/hangup（原 CallService）
//! - [`RtcSessionService`]: MatrixRTC 会话/成员/加密密钥管理（原 MatrixRTCService）
//!
//! # 统一门面
//!
//! [`RtcDomainService`] 提供统一的 RTC 域入口，组合以上子服务，
//! 路由层和 ServiceContainer 应通过此门面访问 RTC 能力。
//!
//! # Feature Gates
//!
//! - 无 feature gate（L0 核心）: `RtcInfraService`
//! - `voip-tracking`: `CallOrchestrationService`, `RtcSessionService`
//!
//! # VoiceService 不在此域
//!
//! 语音消息（VoiceService）属于异步媒体通信，不属于实时通信域，
//! 保留在 `services/voice_service.rs`。

/// The `call` module.
#[cfg(feature = "voip-tracking")]
pub mod call;
/// The `error` module (B3-5 convergence).
pub mod error;
/// The `infra` module.
pub mod infra;
/// MSC4195 LiveKit SFU 控制面（CreateRoom + 建房缓存）。
pub mod livekit_sfu;
/// MSC4195 参与登记表：本机签发过 token 的连接，离开时据此摘除。
pub mod livekit_tracking;
/// The `member_event` module.
#[cfg(feature = "voip-tracking")]
pub mod member_event;
/// The `metrics` module.
pub mod metrics;
/// The `session` module.
#[cfg(feature = "voip-tracking")]
pub mod session;
// Re-export new names
pub use error::RtcError;
pub use infra::RtcInfraService;
pub use infra::RtcInfraSettings;
pub use infra::TurnCredentials;
pub use infra::VoipSettings;

#[cfg(feature = "voip-tracking")]
pub use call::CallOrchestrationService;
#[cfg(feature = "voip-tracking")]
pub use call::{
    CallAnswer, CallAnswerEvent, CallCandidatesEvent, CallHangupEvent, CallInviteEvent, CallOffer, CallState,
    IceCandidate,
};
#[cfg(feature = "voip-tracking")]
pub use session::to_matrix_event;
#[cfg(feature = "voip-tracking")]
pub use session::RtcSessionService;

// Re-exports of the RTC domain types (the former `CallService` / `VoipService` /
// `MatrixRTCService` rename aliases were deleted: nothing consumed them).
pub use infra::RtcInfraService as VoipService;

#[cfg(feature = "voip-tracking")]
pub use call::CallOrchestrationService as CallService;
#[cfg(feature = "voip-tracking")]
pub use session::RtcSessionService as MatrixRTCService;

use std::sync::Arc;

/// RTC 统一域门面
///
/// 组合所有 RTC 子服务，提供统一入口点。
/// ServiceContainer 和路由层应通过此类型访问 RTC 能力。
#[derive(Clone)]
pub struct RtcDomainService {
    /// The `infra` field.
    pub infra: Arc<RtcInfraService>,
    #[cfg(feature = "voip-tracking")]
    /// The `call` field.
    pub call: Arc<CallOrchestrationService>,
    #[cfg(feature = "voip-tracking")]
    /// The `session` field.
    pub session: Arc<RtcSessionService>,
}

impl RtcDomainService {
    /// See [`new`].
    pub fn new(
        infra: Arc<RtcInfraService>,
        #[cfg(feature = "voip-tracking")] call: Arc<CallOrchestrationService>,
        #[cfg(feature = "voip-tracking")] session: Arc<RtcSessionService>,
    ) -> Self {
        Self {
            infra,
            #[cfg(feature = "voip-tracking")]
            call,
            #[cfg(feature = "voip-tracking")]
            session,
        }
    }

    /// See [`infra`].
    pub fn infra(&self) -> &RtcInfraService {
        &self.infra
    }

    /// See [`call`].
    #[cfg(feature = "voip-tracking")]
    pub fn call(&self) -> &CallOrchestrationService {
        &self.call
    }

    /// See [`session`].
    #[cfg(feature = "voip-tracking")]
    pub fn session(&self) -> &RtcSessionService {
        &self.session
    }
}
