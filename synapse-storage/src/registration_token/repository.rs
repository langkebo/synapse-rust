use std::sync::Arc;
use synapse_common::current_timestamp_millis;

use sqlx::PgPool;

use super::models::*;

/// The `RegistrationTokenStorage` struct.
#[derive(Clone)]
pub struct RegistrationTokenStorage {
    pool: Arc<PgPool>,
}

/// Fields recorded in the registration token usage audit row.
pub struct TokenAuditInput<'a> {
    /// Surrogate id of the reserved token row.
    pub token_id: i64,
    /// Token string used for registration.
    pub token: &'a str,
    /// Matrix user id created with the token.
    pub user_id: &'a str,
    /// Local username chosen at registration.
    pub username: Option<&'a str>,
    /// Registered email address, if any.
    pub email: Option<&'a str>,
    /// Caller IP address, if known.
    pub ip_address: Option<&'a str>,
    /// Caller User-Agent header, if known.
    pub user_agent: Option<&'a str>,
}

impl RegistrationTokenStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_token`].
    pub async fn create_token(
        &self,
        request: CreateRegistrationTokenRequest,
    ) -> Result<RegistrationToken, sqlx::Error> {
        let now = current_timestamp_millis();
        let token = request.token.unwrap_or_else(Self::generate_token);
        let token_type = request.token_type.unwrap_or_else(|| "single_use".to_string());

        let row = sqlx::query_as!(
            RegistrationToken,
            r#"
            INSERT INTO registration_tokens (
                token, token_type, description, max_uses, expires_at, created_by,
                created_ts, updated_ts, allowed_email_domains, allowed_user_ids,
                auto_join_rooms, display_name, email
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8, $9, $10, $11, $12)
            RETURNING id, token, token_type AS "token_type!", description,
                      max_uses AS "max_uses!", uses_count AS "uses_count!",
                      is_used AS "is_used!", is_enabled AS "is_enabled!",
                      expires_at, created_by, created_ts, updated_ts, last_used_ts,
                      allowed_email_domains, allowed_user_ids, auto_join_rooms,
                      display_name, email
            "#,
            token.as_str(),
            token_type.as_str(),
            request.description.as_deref(),
            request.max_uses.unwrap_or(1),
            request.expires_at,
            request.created_by.as_deref(),
            now,
            request.allowed_email_domains.as_deref(),
            request.allowed_user_ids.as_deref(),
            request.auto_join_rooms.as_deref(),
            request.display_name.as_deref(),
            request.email.as_deref(),
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`generate_token`].
    pub fn generate_token() -> String {
        use rand::Rng;
        let mut rng = rand::rng();
        let chars: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";
        let token: String = (0..32).map(|_| chars[rng.random_range(0..chars.len())] as char).collect();
        token
    }

    /// See [`get_token`].
    pub async fn get_token(&self, token: &str) -> Result<Option<RegistrationToken>, sqlx::Error> {
        let row = sqlx::query_as!(
            RegistrationToken,
            r#"SELECT id, token, token_type AS "token_type!", description, max_uses AS "max_uses!", uses_count AS "uses_count!", is_used AS "is_used!", is_enabled AS "is_enabled!", expires_at, created_by, created_ts, updated_ts, last_used_ts, allowed_email_domains, allowed_user_ids, auto_join_rooms, display_name, email FROM registration_tokens WHERE token = $1"#,
            token,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_token_by_id`].
    pub async fn get_token_by_id(&self, id: i64) -> Result<Option<RegistrationToken>, sqlx::Error> {
        let row = sqlx::query_as!(
            RegistrationToken,
            r#"SELECT id, token, token_type AS "token_type!", description, max_uses AS "max_uses!", uses_count AS "uses_count!", is_used AS "is_used!", is_enabled AS "is_enabled!", expires_at, created_by, created_ts, updated_ts, last_used_ts, allowed_email_domains, allowed_user_ids, auto_join_rooms, display_name, email FROM registration_tokens WHERE id = $1"#,
            id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`update_token`].
    pub async fn update_token(
        &self,
        id: i64,
        request: UpdateRegistrationTokenRequest,
    ) -> Result<RegistrationToken, sqlx::Error> {
        let row = sqlx::query_as!(
            RegistrationToken,
            r#"
            UPDATE registration_tokens SET
                description = COALESCE($2, description),
                max_uses = COALESCE($3, max_uses),
                is_enabled = COALESCE($4, is_enabled),
                expires_at = COALESCE($5, expires_at)
            WHERE id = $1
            RETURNING id, token, token_type AS "token_type!", description,
                      max_uses AS "max_uses!", uses_count AS "uses_count!",
                      is_used AS "is_used!", is_enabled AS "is_enabled!",
                      expires_at, created_by, created_ts, updated_ts, last_used_ts,
                      allowed_email_domains, allowed_user_ids, auto_join_rooms,
                      display_name, email
            "#,
            id,
            request.description.as_deref(),
            request.max_uses,
            request.is_enabled,
            request.expires_at,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_token`].
    pub async fn delete_token(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!("DELETE FROM registration_tokens WHERE id = $1", id).execute(&*self.pool).await?;

        Ok(())
    }

    /// See [`validate_token`].
    pub async fn validate_token(&self, token: &str) -> Result<TokenValidationResult, sqlx::Error> {
        let token_record = self.get_token(token).await?;

        match token_record {
            None => Ok(TokenValidationResult {
                is_valid: false,
                token_id: None,
                error_message: Some("Token not found".to_string()),
            }),
            Some(t) => {
                if !t.is_enabled {
                    return Ok(TokenValidationResult {
                        is_valid: false,
                        token_id: Some(t.id),
                        error_message: Some("Token is not active".to_string()),
                    });
                }

                if t.is_used && t.token_type == "single_use" {
                    return Ok(TokenValidationResult {
                        is_valid: false,
                        token_id: Some(t.id),
                        error_message: Some("Token has already been used".to_string()),
                    });
                }

                if t.max_uses > 0 && t.uses_count >= t.max_uses {
                    return Ok(TokenValidationResult {
                        is_valid: false,
                        token_id: Some(t.id),
                        error_message: Some("Token has reached maximum uses".to_string()),
                    });
                }

                if let Some(expires_at) = t.expires_at {
                    let now = current_timestamp_millis();
                    if expires_at < now {
                        return Ok(TokenValidationResult {
                            is_valid: false,
                            token_id: Some(t.id),
                            error_message: Some("Token has expired".to_string()),
                        });
                    }
                }

                Ok(TokenValidationResult { is_valid: true, token_id: Some(t.id), error_message: None })
            }
        }
    }

    /// Atomically reserve one use of `token` before account creation.
    ///
    /// The quota predicate lives in the `WHERE` clause so concurrent requests
    /// for a single-use or `max_uses` token can never both pass.
    pub async fn reserve_token(&self, token: &str) -> Result<Option<i64>, sqlx::Error> {
        let now = current_timestamp_millis();
        let row = sqlx::query!(
            r"
            UPDATE registration_tokens
            SET uses_count = uses_count + 1,
                is_used = CASE WHEN token_type = 'single_use' THEN TRUE ELSE is_used END,
                last_used_ts = $2
            WHERE token = $1
              AND is_enabled = TRUE
              AND (expires_at IS NULL OR expires_at > $2)
              AND (max_uses = 0 OR uses_count < max_uses)
              AND (token_type <> 'single_use' OR is_used = FALSE)
            RETURNING id
            ",
            token,
            now,
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(row.map(|row| row.id))
    }

    /// Release a reservation when account creation fails after the atomic reserve.
    pub async fn release_token_reservation(&self, token_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE registration_tokens
            SET uses_count = GREATEST(uses_count - 1, 0),
                is_used = CASE WHEN token_type = 'single_use' THEN FALSE ELSE is_used END
            WHERE id = $1
            ",
            token_id,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// Record the usage audit row after the account has been created.
    pub async fn record_token_usage(&self, usage: TokenAuditInput<'_>) -> Result<(), sqlx::Error> {
        let TokenAuditInput { token_id, token, user_id, username, email, ip_address, user_agent } = usage;
        let now = current_timestamp_millis();
        sqlx::query!(
            r"
            INSERT INTO registration_token_usage (
                token_id, token, user_id, username, email, ip_address, user_agent, used_ts
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ",
            token_id,
            token,
            user_id,
            username,
            email,
            ip_address,
            user_agent,
            now,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`use_token`].
    pub async fn use_token(
        &self,
        token: &str,
        user_id: &str,
        username: Option<&str>,
        email: Option<&str>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let Some(token_id) = self.reserve_token(token).await? else {
            return Ok(false);
        };
        self.record_token_usage(TokenAuditInput { token_id, token, user_id, username, email, ip_address, user_agent })
            .await?;
        Ok(true)
    }

    /// See [`get_all_tokens`].
    pub async fn get_all_tokens(
        &self,
        limit: i64,
        from: Option<RegistrationTokenCursor>,
    ) -> Result<(Vec<RegistrationToken>, Option<String>), sqlx::Error> {
        let rows = if let Some(cursor) = from {
            sqlx::query_as!(
                RegistrationToken,
                r#"SELECT id, token, token_type AS "token_type!", description, max_uses AS "max_uses!", uses_count AS "uses_count!", is_used AS "is_used!", is_enabled AS "is_enabled!", expires_at, created_by, created_ts, updated_ts, last_used_ts, allowed_email_domains, allowed_user_ids, auto_join_rooms, display_name, email FROM registration_tokens
                 WHERE (created_ts, id) < ($1, $2)
                 ORDER BY created_ts DESC, id DESC
                 LIMIT $3"#,
                cursor.created_ts,
                cursor.id,
                limit + 1,
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            sqlx::query_as!(
                RegistrationToken,
                r#"SELECT id, token, token_type AS "token_type!", description, max_uses AS "max_uses!", uses_count AS "uses_count!", is_used AS "is_used!", is_enabled AS "is_enabled!", expires_at, created_by, created_ts, updated_ts, last_used_ts, allowed_email_domains, allowed_user_ids, auto_join_rooms, display_name, email FROM registration_tokens
                 ORDER BY created_ts DESC, id DESC
                 LIMIT $1"#,
                limit + 1,
            )
            .fetch_all(&*self.pool)
            .await?
        };

        // P5-fix: anchor the cursor to the LAST RETURNED row, not `get(limit)`.
        // The query fetches `LIMIT limit + 1` to detect a further page, and the
        // continue predicate is the strict `... < cursor`. Using the (limit+1)-th
        // row — which was never returned — made the next page skip it entirely
        // (5 rows with limit=2 yielded pages of 2 + 2 + 0). See P5 report §3.5.
        let next_batch = if rows.len() > limit as usize {
            rows.get(limit.saturating_sub(1) as usize).map(|last_token| {
                encode_registration_token_cursor(&RegistrationTokenCursor {
                    created_ts: last_token.created_ts,
                    id: last_token.id,
                })
            })
        } else {
            None
        };

        let rows = rows.into_iter().take(limit as usize).collect();

        Ok((rows, next_batch))
    }
}
impl RegistrationTokenStorage {
    /// See [`get_active_tokens`].
    pub async fn get_active_tokens(&self) -> Result<Vec<RegistrationToken>, sqlx::Error> {
        let now = current_timestamp_millis();

        let rows = sqlx::query_as!(
            RegistrationToken,
            r#"
            SELECT id, token, token_type AS "token_type!", description, max_uses AS "max_uses!", uses_count AS "uses_count!", is_used AS "is_used!", is_enabled AS "is_enabled!", expires_at, created_by, created_ts, updated_ts, last_used_ts, allowed_email_domains, allowed_user_ids, auto_join_rooms, display_name, email FROM registration_tokens
            WHERE is_enabled = TRUE
            AND (expires_at IS NULL OR expires_at > $1)
            AND (max_uses = 0 OR uses_count < max_uses)
            ORDER BY created_ts DESC, id DESC
            "#,
            now,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_token_usage`].
    pub async fn get_token_usage(&self, token_id: i64) -> Result<Vec<RegistrationTokenUsage>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RegistrationTokenUsage,
            r#"SELECT id, token_id, token AS "token!", user_id, username, email, ip_address, user_agent, used_ts, is_success, error_message FROM registration_token_usage WHERE token_id = $1 ORDER BY used_ts DESC"#,
            token_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`deactivate_token`].
    pub async fn deactivate_token(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!("UPDATE registration_tokens SET is_enabled = FALSE WHERE id = $1 AND is_enabled = TRUE", id,)
            .execute(&*self.pool)
            .await?;

        Ok(())
    }

    /// See [`cleanup_expired_tokens`].
    pub async fn cleanup_expired_tokens(&self) -> Result<i64, sqlx::Error> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            "UPDATE registration_tokens SET is_enabled = FALSE WHERE expires_at IS NOT NULL AND expires_at < $1 AND is_enabled = TRUE",
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() as i64)
    }

    /// See [`create_room_invite`].
    pub async fn create_room_invite(&self, request: CreateRoomInviteRequest) -> Result<RoomInvite, sqlx::Error> {
        let now = current_timestamp_millis();
        let invite_code = Self::generate_token();

        let row = sqlx::query_as!(
            RoomInvite,
            r#"
            INSERT INTO room_invites (
                invite_code, room_id, inviter_user_id, invitee_email, expires_at, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING id, invite_code AS "invite_code!", room_id,
                      inviter_user_id AS "inviter_user_id!", invitee_email,
                      invitee_user_id, is_used, is_revoked, expires_at, created_ts,
                      used_ts, revoked_at, revoked_reason
            "#,
            invite_code.as_str(),
            request.room_id.as_str(),
            request.inviter_user_id.as_str(),
            request.invitee_email.as_deref(),
            request.expires_at,
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_room_invite`].
    pub async fn get_room_invite(&self, invite_code: &str) -> Result<Option<RoomInvite>, sqlx::Error> {
        let row = sqlx::query_as!(
            RoomInvite,
            r#"SELECT id, invite_code AS "invite_code!", room_id, inviter_user_id AS "inviter_user_id!", invitee_email, invitee_user_id, is_used, is_revoked, expires_at, created_ts, used_ts, revoked_at, revoked_reason FROM room_invites WHERE invite_code = $1"#,
            invite_code,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`use_room_invite`].
    pub async fn use_room_invite(&self, invite_code: &str, invitee_user_id: &str) -> Result<bool, sqlx::Error> {
        let invite = self.get_room_invite(invite_code).await?;

        match invite {
            None => Ok(false),
            Some(i) => {
                if i.is_used || i.is_revoked {
                    return Ok(false);
                }

                if let Some(expires_at) = i.expires_at {
                    let now = current_timestamp_millis();
                    if expires_at < now {
                        return Ok(false);
                    }
                }

                let now = current_timestamp_millis();

                sqlx::query!(
                    r"
                    UPDATE room_invites SET
                        is_used = TRUE,
                        invitee_user_id = $2,
                        used_ts = $3
                    WHERE invite_code = $1
                    ",
                    invite_code,
                    invitee_user_id,
                    now,
                )
                .execute(&*self.pool)
                .await?;

                Ok(true)
            }
        }
    }

    /// See [`revoke_room_invite`].
    pub async fn revoke_room_invite(&self, invite_code: &str, reason: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            UPDATE room_invites SET
                is_revoked = TRUE,
                revoked_at = $2,
                revoked_reason = $3
            WHERE invite_code = $1
            ",
            invite_code,
            now,
            reason,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`create_batch`].
    pub async fn create_batch(&self, batch: &RegistrationTokenBatch, tokens: &[String]) -> Result<i64, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            RegistrationTokenBatch,
            r"
            INSERT INTO registration_token_batches (
                batch_id, description, token_count, created_by, created_ts, expires_at,
                allowed_email_domains, auto_join_rooms
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            RETURNING id, batch_id, description, token_count, tokens_used, created_by, created_ts, expires_at, is_enabled, allowed_email_domains, auto_join_rooms
            ",
            batch.batch_id.as_str(),
            batch.description.as_deref(),
            batch.token_count,
            batch.created_by.as_deref(),
            now,
            batch.expires_at,
            batch.allowed_email_domains.as_deref(),
            batch.auto_join_rooms.as_deref(),
        )
        .fetch_one(&*self.pool)
        .await?;

        if !tokens.is_empty() {
            sqlx::query!(
                r"
                INSERT INTO registration_tokens (
                    token, token_type, description, max_uses, expires_at, created_by,
                    created_ts, updated_ts
                )
                SELECT unnest($1::text[]), 'single_use', $2, 1, $3, $4, $5, $5
                ",
                tokens,
                batch.description.as_deref(),
                batch.expires_at,
                batch.created_by.as_deref(),
                now,
            )
            .execute(&*self.pool)
            .await?;
        }

        Ok(row.id)
    }

    /// See [`get_batch`].
    pub async fn get_batch(&self, batch_id: &str) -> Result<Option<RegistrationTokenBatch>, sqlx::Error> {
        let row = sqlx::query_as!(
            RegistrationTokenBatch,
            r#"SELECT id, batch_id, description, token_count, tokens_used, created_by, created_ts, expires_at, is_enabled, allowed_email_domains, auto_join_rooms FROM registration_token_batches WHERE batch_id = $1"#,
            batch_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }
}
