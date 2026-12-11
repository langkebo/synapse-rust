//! 联邦客户端请求/响应的 serde 模型。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `ServerKeys` type.
pub struct ServerKeys {
    /// The `server_name` field.
    pub server_name: String,
    /// The `verify_keys` field.
    pub verify_keys: serde_json::Value,
    /// The `old_verify_keys` field.
    pub old_verify_keys: serde_json::Value,
    /// The `signatures` field.
    pub signatures: serde_json::Value,
    /// The `valid_until_ts` field.
    pub valid_until_ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `FederationTransaction` type.
pub struct FederationTransaction {
    /// The `transaction_id` field.
    pub transaction_id: String,
    /// The `origin` field.
    pub origin: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// The `destination` field.
    pub destination: String,
    /// The `pdus` field.
    pub pdus: Vec<serde_json::Value>,
    /// The `edus` field.
    pub edus: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `MakeJoinResponse` type.
pub struct MakeJoinResponse {
    /// The `room_id` field.
    ///
    /// Not part of the `/make_join` response per the Matrix spec (which only
    /// returns `event` + `room_version`); kept optional so peers that do include
    /// it still deserialize, but our own server omits it.
    pub room_id: Option<String>,
    /// The `event` field.
    pub event: serde_json::Value,
    /// The `room_version` field.
    pub room_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `SendJoinResponse` type.
pub struct SendJoinResponse {
    /// The `room_id` field.
    pub room_id: String,
    /// The `origin` field.
    pub origin: String,
    /// The `state` field.
    pub state: Vec<serde_json::Value>,
    /// The `auth_chain` field.
    pub auth_chain: Vec<serde_json::Value>,
    /// The `event` field.
    pub event: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `MakeLeaveResponse` type.
pub struct MakeLeaveResponse {
    /// The `room_id` field.
    pub room_id: String,
    /// The `event` field.
    pub event: serde_json::Value,
    /// The `room_version` field (MSC1813 / spec `make_leave` response).
    ///
    /// `None` when the resident server did not state a version; the caller must
    /// not guess one, because the signature material is room-version dependent.
    pub room_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `SendLeaveResponse` type.
pub struct SendLeaveResponse {
    /// The `room_id` field.
    pub room_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `InviteResponse` type.
pub struct InviteResponse {
    /// The `event` field.
    pub event: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `BackfillResponse` type.
pub struct BackfillResponse {
    /// The `origin` field.
    pub origin: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// The `pdus` field.
    pub pdus: Vec<serde_json::Value>,
    /// The `auth_chain` field.
    pub auth_chain: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `StateResponse` type.
pub struct StateResponse {
    /// The `room_id` field.
    pub room_id: String,
    /// The `origin` field.
    pub origin: String,
    /// The `pdus` field.
    pub pdus: Vec<serde_json::Value>,
    /// The `auth_chain` field.
    pub auth_chain: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `StateIdsResponse` type.
pub struct StateIdsResponse {
    /// The `room_id` field.
    pub room_id: String,
    /// The `origin` field.
    pub origin: String,
    /// The `pdu_ids` field.
    pub pdu_ids: Vec<String>,
    /// The `auth_chain_ids` field.
    pub auth_chain_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `UserDevicesResponse` type.
pub struct UserDevicesResponse {
    /// The `user_id` field.
    pub user_id: String,
    /// The `devices` field.
    pub devices: Vec<serde_json::Value>,
    /// The `master_key` field.
    pub master_key: Option<serde_json::Value>,
    /// The `self_signing_key` field.
    pub self_signing_key: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `ProfileResponse` type.
pub struct ProfileResponse {
    /// The `displayname` field.
    pub displayname: Option<String>,
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `DirectoryResponse` type.
pub struct DirectoryResponse {
    /// The `room_id` field.
    pub room_id: String,
    /// The `servers` field.
    pub servers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `VersionResponse` type.
pub struct VersionResponse {
    /// The `server` field.
    pub server: ServerInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `ServerInfo` type.
pub struct ServerInfo {
    /// The `name` field.
    pub name: String,
    /// The `version` field.
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// The `ResolvedServer` type.
pub struct ResolvedServer {
    /// The `server_name` field.
    pub server_name: String,
    /// The `host` field.
    pub host: String,
    /// The `port` field.
    pub port: u16,
}
