//! `FederationClient` 的联邦端点包装方法（事务 / 房间 / 媒体等）。

use super::*;

impl FederationClient {
    /// See [`send_transaction`.
    pub async fn send_transaction(
        &self,
        destination: &str,
        transaction: &FederationTransaction,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = format!("/_matrix/federation/v1/send/{}", transaction.transaction_id);
        let body =
            serde_json::to_string(transaction).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;

        // FED-07: send_signed_request handles HTTP retries internally (MAX_RETRIES=3).
        // When it returns Ok, the response was received but may still be an HTTP
        // error (e.g. 5xx). handle_response converts non-2xx responses into
        // FederationClientError::Remote. Both paths must be caught by the DLQ
        // so that a 5xx from the remote server is also persisted.
        let result = match self.send_signed_request("PUT", &path, destination, Some(&body)).await {
            Ok(response) => self.handle_response(response).await,
            Err(error) => Err(error),
        };

        // FED-07: If the transaction failed (either during send or response
        // handling), persist it to the dead letter queue for audit trail and
        // manual retry. The DLQ enqueue is best-effort: if it fails we log
        // but still return the original federation error.
        if let Err(error) = &result {
            if let Some(dlq) = &self.dlq {
                tracing::warn!(
                    txn_id = %transaction.transaction_id,
                    destination = %destination,
                    error = %error,
                    "federation transaction failed, moving to DLQ"
                );
                let payload = serde_json::to_value(transaction).unwrap_or_else(|e| {
                    tracing::error!(
                        txn_id = %transaction.transaction_id,
                        error = %e,
                        "failed to serialize transaction for DLQ payload"
                    );
                    serde_json::json!({
                        "transaction_id": transaction.transaction_id,
                        "serialization_error": e.to_string(),
                    })
                });
                // retry_count records the maximum configured retry attempts
                // (MAX_RETRIES), not the exact number of attempts actually
                // made. send_signed_request may succeed on the first try and
                // then fail at handle_response (0 HTTP retries), but the DLQ
                // entry still records the configured ceiling for audit
                // purposes. Tracking the actual attempt count would require
                // send_signed_request to return it alongside the result.
                let entry = DlqEntry::new(
                    transaction.transaction_id.clone(),
                    destination.to_string(),
                    self.server_name.clone(),
                    payload,
                    error.to_string(),
                    MAX_RETRIES as i32,
                );
                if let Err(dlq_err) = dlq.enqueue(&entry).await {
                    tracing::error!(
                        txn_id = %transaction.transaction_id,
                        destination = %destination,
                        error = %dlq_err,
                        "failed to enqueue federation transaction to DLQ"
                    );
                }
            }
        }

        result
    }

    /// See [`make_join`.
    pub async fn make_join(
        &self,
        destination: &str,
        room_id: &str,
        user_id: &str,
    ) -> Result<MakeJoinResponse, FederationClientError> {
        let path = format!(
            "/_matrix/federation/v1/make_join/{}/{}?ver=v10",
            urlencoding::encode(room_id),
            urlencoding::encode(user_id)
        );
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`send_join`.
    pub async fn send_join(
        &self,
        destination: &str,
        room_id: &str,
        event_id: &str,
        event: &serde_json::Value,
    ) -> Result<SendJoinResponse, FederationClientError> {
        let path = format!(
            "/_matrix/federation/v2/send_join/{}/{}",
            urlencoding::encode(room_id),
            urlencoding::encode(event_id)
        );
        let body = serde_json::to_string(event).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("PUT", &path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`make_leave`.
    pub async fn make_leave(
        &self,
        destination: &str,
        room_id: &str,
        user_id: &str,
    ) -> Result<MakeLeaveResponse, FederationClientError> {
        let path = format!(
            "/_matrix/federation/v1/make_leave/{}/{}",
            urlencoding::encode(room_id),
            urlencoding::encode(user_id)
        );
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`send_leave`.
    pub async fn send_leave(
        &self,
        destination: &str,
        room_id: &str,
        event_id: &str,
        event: &serde_json::Value,
    ) -> Result<SendLeaveResponse, FederationClientError> {
        let path = format!(
            "/_matrix/federation/v2/send_leave/{}/{}",
            urlencoding::encode(room_id),
            urlencoding::encode(event_id)
        );
        let body = serde_json::to_string(event).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("PUT", &path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`invite`.
    pub async fn invite(
        &self,
        destination: &str,
        room_id: &str,
        event_id: &str,
        room_version: &str,
        event: &serde_json::Value,
        invite_room_state: &[serde_json::Value],
    ) -> Result<InviteResponse, FederationClientError> {
        let path =
            format!("/_matrix/federation/v2/invite/{}/{}", urlencoding::encode(room_id), urlencoding::encode(event_id));
        // The body is NOT the bare event: the resident server reads
        // `room_version` from it (a v3+ PDU carries neither a version nor an
        // `event_id` of its own), so an unwrapped body is unprocessable
        // upstream (`FederationV2InviteServlet`).
        //
        // `invite_room_state` is the stripped state the invitee renders the
        // invite from. MSC4311 requires it to include `m.room.create`: an empty
        // list makes every conforming receiver log
        // `Stripped state must include m.room.create event` and leaves the
        // invitee without a room version — this used to be hardcoded `[]`.
        let body = serde_json::to_string(&serde_json::json!({
            "event": event,
            "room_version": room_version,
            "invite_room_state": invite_room_state,
        }))
        .map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("PUT", &path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`get_state`.
    pub async fn get_state(&self, destination: &str, room_id: &str) -> Result<StateResponse, FederationClientError> {
        let path = format!("/_matrix/federation/v1/state/{}", urlencoding::encode(room_id));
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`get_state_ids`.
    pub async fn get_state_ids(
        &self,
        destination: &str,
        room_id: &str,
    ) -> Result<StateIdsResponse, FederationClientError> {
        let path = format!("/_matrix/federation/v1/state_ids/{}", urlencoding::encode(room_id));
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`backfill`.
    pub async fn backfill(
        &self,
        destination: &str,
        room_id: &str,
        room_version: &str,
        from_event_id: &str,
        limit: u32,
    ) -> Result<BackfillResponse, FederationClientError> {
        // The spec's `from` is a single pagination cursor and `v` the room
        // version; sending event ids under `v` (pre-D-9) made spec-compliant
        // servers 400 the request.
        let path = format!(
            "/_matrix/federation/v1/backfill/{}?v={}&from={}&limit={}",
            urlencoding::encode(room_id),
            urlencoding::encode(room_version),
            urlencoding::encode(from_event_id),
            limit
        );
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`get_missing_events`.
    pub async fn get_missing_events(
        &self,
        destination: &str,
        room_id: &str,
        earliest_events: &[String],
        latest_events: &[String],
        limit: u32,
        min_depth: Option<i64>,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = format!("/_matrix/federation/v1/get_missing_events/{}", urlencoding::encode(room_id));
        let body = serde_json::json!({
            "earliest_events": earliest_events,
            "latest_events": latest_events,
            "limit": limit,
            "min_depth": min_depth.unwrap_or(0),
        });
        let body_str =
            serde_json::to_string(&body).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("POST", &path, destination, Some(&body_str)).await?;
        self.handle_response(response).await
    }

    /// See [`get_user_devices`.
    pub async fn get_user_devices(
        &self,
        destination: &str,
        user_id: &str,
    ) -> Result<UserDevicesResponse, FederationClientError> {
        let path = format!("/_matrix/federation/v1/user/devices/{}", urlencoding::encode(user_id));
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`query_profile`.
    pub async fn query_profile(
        &self,
        destination: &str,
        user_id: &str,
    ) -> Result<ProfileResponse, FederationClientError> {
        let path = format!("/_matrix/federation/v1/query/profile?user_id={}", urlencoding::encode(user_id));
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`query_directory`.
    pub async fn query_directory(
        &self,
        destination: &str,
        room_alias: &str,
    ) -> Result<DirectoryResponse, FederationClientError> {
        let path = format!("/_matrix/federation/v1/query/directory?room_alias={}", urlencoding::encode(room_alias));
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`claim_keys`.
    pub async fn claim_keys(
        &self,
        destination: &str,
        claims: &serde_json::Value,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = "/_matrix/federation/v1/user/keys/claim";
        let body = serde_json::to_string(claims).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("POST", path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`query_keys`.
    pub async fn query_keys(
        &self,
        destination: &str,
        query: &serde_json::Value,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = "/_matrix/federation/v1/user/keys/query";
        let body = serde_json::to_string(query).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("POST", path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`get_account_status`].
    ///
    /// MSC3720 account status over federation. Unstable path only — the MSC has
    /// not been stabilised, matching upstream Synapse. Returns the raw response
    /// body: the domain layer (`AccountStatusService`) parses it and enforces
    /// the MSC's rule that a remote server may only report statuses for users
    /// on its own server.
    pub async fn get_account_status(
        &self,
        destination: &str,
        user_ids: &[String],
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = "/_matrix/federation/unstable/org.matrix.msc3720/account_status";
        let body = serde_json::to_string(&serde_json::json!({ "user_ids": user_ids }))
            .map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("POST", path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`timestamp_to_event`.
    pub async fn timestamp_to_event(
        &self,
        destination: &str,
        room_id: &str,
        timestamp: i64,
        direction: &str,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = format!(
            "/_matrix/federation/v1/timestamp_to_event/{}?timestamp={}&direction={}",
            urlencoding::encode(room_id),
            timestamp,
            direction
        );
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`get_public_rooms`.
    pub async fn get_public_rooms(
        &self,
        destination: &str,
        limit: Option<u32>,
        since: Option<&str>,
    ) -> Result<serde_json::Value, FederationClientError> {
        let mut path = "/_matrix/federation/v1/publicRooms".to_string();
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(format!("limit={l}"));
        }
        if let Some(s) = since {
            params.push(format!("since={}", urlencoding::encode(s)));
        }
        if !params.is_empty() {
            path = format!("{}?{}", path, params.join("&"));
        }
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        self.handle_response(response).await
    }

    /// See [`post_public_rooms`].
    pub async fn post_public_rooms(
        &self,
        destination: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, FederationClientError> {
        let body = serde_json::to_string(body).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response =
            self.send_signed_request("POST", "/_matrix/federation/v1/publicRooms", destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`knock_room`.
    pub async fn knock_room(
        &self,
        destination: &str,
        room_id: &str,
        user_id: &str,
        event: &serde_json::Value,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path =
            format!("/_matrix/federation/v1/knock/{}/{}", urlencoding::encode(room_id), urlencoding::encode(user_id));
        let body = serde_json::to_string(event).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("PUT", &path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`exchange_third_party_invite`.
    pub async fn exchange_third_party_invite(
        &self,
        destination: &str,
        room_id: &str,
        event: &serde_json::Value,
    ) -> Result<serde_json::Value, FederationClientError> {
        let path = format!("/_matrix/federation/v1/exchange_third_party_invite/{}", urlencoding::encode(room_id));
        let body = serde_json::to_string(event).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
        let response = self.send_signed_request("PUT", &path, destination, Some(&body)).await?;
        self.handle_response(response).await
    }

    /// See [`media_download`.
    pub async fn media_download(
        &self,
        destination: &str,
        server_name: &str,
        media_id: &str,
    ) -> Result<reqwest::Response, FederationClientError> {
        let path = format!(
            "/_matrix/federation/v1/media/download/{}/{}",
            urlencoding::encode(server_name),
            urlencoding::encode(media_id)
        );
        self.send_signed_request("GET", &path, destination, None).await
    }

    /// See [`media_thumbnail`].
    ///
    /// `animated` **必须透传**：它决定上游生成静图还是动图（WebP）。此前本函数没有这个参数，
    /// 而调用方 `routes/media/download.rs` 却按客户端的 `animated` 设置 `Content-Type` ——
    /// 于是 `animated=true` 的**远端**缩略图是 JPEG 字节却标着 `image/webp`（审计 NEW-01）。
    #[expect(clippy::too_many_arguments, reason = "同 trait 声明：联邦缩略图端点有 5 个查询参数，签名必须一一对应")]
    pub async fn media_thumbnail(
        &self,
        destination: &str,
        server_name: &str,
        media_id: &str,
        width: u32,
        height: u32,
        method: &str,
        animated: bool,
    ) -> Result<reqwest::Response, FederationClientError> {
        let path = media_thumbnail_path(server_name, media_id, width, height, method, animated);
        self.send_signed_request("GET", &path, destination, None).await
    }
}
