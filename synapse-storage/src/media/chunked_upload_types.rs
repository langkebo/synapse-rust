//! Data types for the chunked-upload storage module.
//!
//! Split out of `chunked_upload.rs` so that file stays under its file-size
//! ceiling; the wire/row shapes are re-exported from `super::chunked_upload`
//! and therefore remain available at `synapse_storage::media::*`.
use serde::{Deserialize, Serialize};

/// The `UploadProgress` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct UploadProgress {
    /// The `upload_id` field.
    pub upload_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `filename` field.
    pub filename: Option<String>,
    /// The `content_type` field.
    pub content_type: Option<String>,
    /// The `total_size` field.
    pub total_size: Option<i64>,
    /// The `uploaded_size` field.
    pub uploaded_size: i64,
    /// The `total_chunks` field.
    pub total_chunks: i32,
    /// The `uploaded_chunks` field.
    pub uploaded_chunks: i32,
    /// The `status` field.
    pub status: String,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
    /// The `expires_at` field.
    pub expires_at: Option<i64>,
}

/// The `ChunkUploadRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkUploadRequest {
    /// The `upload_id` field.
    pub upload_id: Option<String>,
    /// The `chunk_index` field.
    pub chunk_index: i32,
    /// The `total_chunks` field.
    pub total_chunks: i32,
    /// The `chunk_data` field.
    pub chunk_data: Vec<u8>,
    /// The `filename` field.
    pub filename: Option<String>,
    /// The `content_type` field.
    pub content_type: Option<String>,
    /// The `total_size` field.
    pub total_size: Option<i64>,
}

/// The `ChunkUploadResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkUploadResponse {
    /// The `upload_id` field.
    pub upload_id: String,
    /// The `chunk_index` field.
    pub chunk_index: i32,
    /// The `uploaded_chunks` field.
    pub uploaded_chunks: i32,
    /// The `total_chunks` field.
    pub total_chunks: i32,
    /// The `uploaded_size` field.
    pub uploaded_size: i64,
    /// The `status` field.
    pub status: String,
}

/// The `CompletedUploadData` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletedUploadData {
    /// The `filename` field.
    pub filename: Option<String>,
    /// The `content_type` field.
    pub content_type: Option<String>,
    /// The `data` field.
    pub data: Vec<u8>,
}

/// The `CreateChunkedUploadRequest` struct.
#[derive(Debug, Clone)]
pub struct CreateChunkedUploadRequest {
    /// The `upload_id` field.
    pub upload_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `filename` field.
    pub filename: Option<String>,
    /// The `content_type` field.
    pub content_type: Option<String>,
    /// The `total_size` field.
    pub total_size: Option<i64>,
    /// The `total_chunks` field.
    pub total_chunks: i32,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `expires_at` field.
    pub expires_at: i64,
}

/// The `StoreUploadChunkRequest` struct.
#[derive(Debug, Clone)]
pub struct StoreUploadChunkRequest {
    /// The `upload_id` field.
    pub upload_id: String,
    /// The `chunk_index` field.
    pub chunk_index: i32,
    /// The `chunk_data` field.
    pub chunk_data: Vec<u8>,
    /// The `chunk_size` field.
    pub chunk_size: i64,
    /// The `created_ts` field.
    pub created_ts: i64,
}
