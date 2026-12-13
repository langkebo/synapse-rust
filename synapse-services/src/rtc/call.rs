use super::error::RtcError;
use super::metrics::RtcMetrics;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use synapse_storage::call_session::{CallSession, CreateCallSessionParams};

/// 呼叫状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallState {
    /// The `RingING` variant.
    RingING,
    /// The `Connected` variant.
    Connected,
    /// The `Held` variant.
    Held,
    /// The `Ended` variant.
    Ended,
}

impl CallState {
    /// See [`as_str`].
    pub fn as_str(&self) -> &str {
        match self {
            CallState::RingING => "ringing",
            CallState::Connected => "connected",
            CallState::Held => "held",
            CallState::Ended => "ended",
        }
    }
}

/// 呼叫邀请事件内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallInviteEvent {
    /// The `call_id` field.
    pub call_id: String,
    /// The `version` field.
    pub version: i32,
    /// The `offer` field.
    pub offer: Option<CallOffer>,
    /// The `invitee` field.
    pub invitee: Option<serde_json::Value>,
    /// The `lifetime` field.
    pub lifetime: Option<i64>,
}

/// 呼叫提议
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallOffer {
    #[serde(rename = "type")]
    /// The `offer_type` field.
    pub offer_type: String,
    /// The `sdp` field.
    pub sdp: String,
}

/// 呼叫候选人事件内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallCandidatesEvent {
    /// The `call_id` field.
    pub call_id: String,
    /// The `version` field.
    pub version: i32,
    /// The `candidates` field.
    pub candidates: Vec<IceCandidate>,
}

/// ICE 候选人
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IceCandidate {
    /// The `candidate` field.
    pub candidate: String,
    #[serde(rename = "sdpMid")]
    /// The `sdp_mid` field.
    pub sdp_mid: Option<String>,
    #[serde(rename = "sdpMLineIndex")]
    /// The `sdp_mline_index` field.
    pub sdp_mline_index: Option<i32>,
    #[serde(rename = "type")]
    /// The `candidate_type` field.
    pub candidate_type: Option<String>,
}

/// 呼叫应答事件内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallAnswerEvent {
    /// The `call_id` field.
    pub call_id: String,
    /// The `version` field.
    pub version: i32,
    /// The `answer` field.
    pub answer: CallAnswer,
}

/// 呼叫应答
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallAnswer {
    #[serde(rename = "type")]
    /// The `answer_type` field.
    pub answer_type: String,
    /// The `sdp` field.
    pub sdp: String,
}

/// 呼叫挂断事件内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallHangupEvent {
    /// The `call_id` field.
    pub call_id: String,
    /// The `version` field.
    pub version: i32,
}

/// The `CallOrchestrationService` struct.
pub struct CallOrchestrationService {
    storage: Arc<synapse_storage::call_session::CallSessionStorage>,
}

impl CallOrchestrationService {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::call_session::CallSessionStorage>) -> Self {
        Self { storage }
    }

    /// 处理呼叫邀请
    pub async fn handle_invite(
        &self,
        room_id: &str,
        sender_id: &str,
        content: CallInviteEvent,
    ) -> Result<CallSession, RtcError> {
        // 检查是否已存在会话
        if let Some(existing) = self.storage.get_session(&content.call_id, room_id).await? {
            if existing.state != "ended" {
                // 同一呼叫者重发同一 call_id 是客户端重试：会话已经建好，直接沿用，
                // 让路由层按 txn 去重的事件写入补上首轮可能失败的那条事件。
                if existing.caller_id == sender_id {
                    return Ok(existing);
                }
                return Err(RtcError::SessionAlreadyExists);
            }
        }

        // 创建新会话
        let params = CreateCallSessionParams {
            call_id: content.call_id.clone(),
            room_id: room_id.to_string(),
            caller_id: sender_id.to_string(),
            callee_id: content.invitee.as_ref().and_then(|v| v.as_str().map(|s| s.to_string())),
            offer_sdp: content.offer.as_ref().map(|o| o.sdp.clone()),
            lifetime: content.lifetime,
        };

        let session = self.storage.create_session(params).await?;

        RtcMetrics::increment_call_started();

        Ok(session)
    }

    /// 处理 ICE 候选人
    pub async fn handle_candidates(
        &self,
        room_id: &str,
        sender_id: &str,
        content: CallCandidatesEvent,
    ) -> Result<(), RtcError> {
        // 验证会话存在
        let session = self
            .storage
            .get_session(&content.call_id, room_id)
            .await?
            .ok_or_else(|| RtcError::SessionNotFound("call session not found".to_string()))?;

        // 验证发送者是呼叫的参与者
        if session.caller_id != sender_id && session.callee_id.as_deref() != Some(sender_id) {
            return Err(RtcError::NotAuthorized);
        }

        // 同一发送者的相同 candidate 只存一次：客户端重试（即使换了 txn_id）
        // 不应该把 ICE 列表翻倍。
        let stored = self.storage.get_candidates(&content.call_id, room_id).await?;
        let mut seen: Vec<serde_json::Value> = stored
            .iter()
            .filter(|candidate| candidate.sender_id == sender_id)
            .map(|candidate| candidate.candidate.clone())
            .collect();

        // 添加所有候选人
        for candidate in content.candidates {
            let value = serde_json::to_value(candidate)
                .map_err(|e| RtcError::Internal(format!("failed to serialize candidate: {e}")))?;
            if seen.contains(&value) {
                continue;
            }
            self.storage.add_candidate(&content.call_id, room_id, sender_id, value.clone()).await?;
            seen.push(value);
        }

        Ok(())
    }

    /// 处理呼叫应答
    pub async fn handle_answer(
        &self,
        room_id: &str,
        sender_id: &str,
        content: CallAnswerEvent,
    ) -> Result<CallSession, RtcError> {
        // 验证会话存在
        let session = self
            .storage
            .get_session(&content.call_id, room_id)
            .await?
            .ok_or_else(|| RtcError::SessionNotFound("call session not found".to_string()))?;

        // 验证发送者是被邀请方
        if session.callee_id.as_deref() != Some(sender_id) {
            return Err(RtcError::NotAuthorized);
        }

        // 更新会话状态
        self.storage.set_answer(&content.call_id, room_id, &content.answer.sdp).await?;

        // 返回更新后的会话
        self.storage
            .get_session(&content.call_id, room_id)
            .await?
            .ok_or_else(|| RtcError::SessionNotFound("call session not found after answer".to_string()))
    }

    /// 处理呼叫挂断
    pub async fn handle_hangup(
        &self,
        room_id: &str,
        sender_id: &str,
        content: CallHangupEvent,
    ) -> Result<(), RtcError> {
        // 验证会话存在
        let session = self
            .storage
            .get_session(&content.call_id, room_id)
            .await?
            .ok_or_else(|| RtcError::SessionNotFound("call session not found".to_string()))?;

        // 验证发送者是呼叫的参与者
        if session.caller_id != sender_id && session.callee_id.as_deref() != Some(sender_id) {
            return Err(RtcError::NotAuthorized);
        }

        // 已经是终态：重放挂断是空操作（不重复计数、不改时间戳）。
        if session.state == "ended" {
            return Ok(());
        }

        // 结束会话
        self.storage.end_session(&content.call_id, room_id).await?;

        RtcMetrics::increment_call_ended();

        Ok(())
    }

    /// 获取呼叫会话
    pub async fn get_session(&self, call_id: &str, room_id: &str) -> Result<Option<CallSession>, RtcError> {
        self.storage.get_session(call_id, room_id).await.map_err(Into::into)
    }

    /// 获取会话的候选人
    pub async fn get_candidates(&self, call_id: &str, room_id: &str) -> Result<Vec<serde_json::Value>, RtcError> {
        let candidates = self.storage.get_candidates(call_id, room_id).await?;

        Ok(candidates.into_iter().map(|c| c.candidate).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_call_state_as_str() {
        assert_eq!(CallState::RingING.as_str(), "ringing");
        assert_eq!(CallState::Connected.as_str(), "connected");
        assert_eq!(CallState::Held.as_str(), "held");
        assert_eq!(CallState::Ended.as_str(), "ended");
    }

    #[test]
    fn test_call_state_serialization() {
        let state = CallState::Connected;
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, "\"connected\"");

        let parsed: CallState = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, CallState::Connected);
    }

    #[test]
    fn test_call_invite_event_deserialization() {
        let json = r#"{
            "call_id": "call123",
            "version": 1,
            "offer": {
                "type": "offer",
                "sdp": "v=0..."
            },
            "invitee": "@alice:example.com",
            "lifetime": 60000
        }"#;

        let event: CallInviteEvent = serde_json::from_str(json).unwrap();
        assert_eq!(event.call_id, "call123");
        assert_eq!(event.version, 1);
        assert!(event.offer.is_some());
        let offer = event.offer.unwrap();
        assert_eq!(offer.offer_type, "offer");
        assert_eq!(offer.sdp, "v=0...");
        assert_eq!(event.invitee, Some(serde_json::json!("@alice:example.com")));
        assert_eq!(event.lifetime, Some(60_000));
    }

    #[test]
    fn test_call_candidates_event() {
        let event = CallCandidatesEvent {
            call_id: "call123".to_string(),
            version: 1,
            candidates: vec![IceCandidate {
                candidate: "candidate:1".to_string(),
                sdp_mid: Some("0".to_string()),
                sdp_mline_index: Some(0),
                candidate_type: Some("host".to_string()),
            }],
        };

        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"call_id\":\"call123\""));
        assert!(json.contains("\"sdpMid\":\"0\""));
        assert!(json.contains("\"sdpMLineIndex\":0"));
    }

    #[test]
    fn test_call_answer_event() {
        let event = CallAnswerEvent {
            call_id: "call123".to_string(),
            version: 1,
            answer: CallAnswer { answer_type: "answer".to_string(), sdp: "v=0...answer".to_string() },
        };

        let json = serde_json::to_string(&event).unwrap();
        let parsed: CallAnswerEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.call_id, "call123");
        assert_eq!(parsed.answer.answer_type, "answer");
        assert_eq!(parsed.answer.sdp, "v=0...answer");
    }

    #[test]
    fn test_call_hangup_event() {
        let event = CallHangupEvent { call_id: "call123".to_string(), version: 1 };

        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"call_id":"call123","version":1}"#);
    }

    #[test]
    fn test_ice_candidate_serialization() {
        let candidate = IceCandidate {
            candidate: "candidate:1 1 UDP 2122260223 192.168.1.1 54321 typ host".to_string(),
            sdp_mid: Some("0".to_string()),
            sdp_mline_index: Some(0),
            candidate_type: Some("host".to_string()),
        };

        let json = serde_json::to_string(&candidate).unwrap();
        assert!(json.contains("\"candidate\":\"candidate:1"));
        assert!(json.contains("\"sdpMid\":\"0\""));
        assert!(json.contains("\"sdpMLineIndex\":0"));
        assert!(json.contains("\"type\":\"host\""));
    }

    #[test]
    fn test_call_offer_serialization() {
        let offer =
            CallOffer { offer_type: "offer".to_string(), sdp: "v=0\r\no=- 123456 2 IN IP4 127.0.0.1".to_string() };

        let json = serde_json::to_string(&offer).unwrap();
        assert!(json.contains("\"type\":\"offer\""));
        assert!(json.contains("\"sdp\":\"v=0"));
    }

    #[test]
    fn test_call_answer_serialization() {
        let answer =
            CallAnswer { answer_type: "answer".to_string(), sdp: "v=0\r\no=- 654321 2 IN IP4 127.0.0.1".to_string() };

        let json = serde_json::to_string(&answer).unwrap();
        assert!(json.contains("\"type\":\"answer\""));
        assert!(json.contains("\"sdp\":\"v=0"));
    }
}
