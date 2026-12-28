//! Stage 2 of room creation: the ordered sequence of events a fresh room emits.
//!
//! Extracted from `create.rs`（体积门禁：单文件 ≤600/800 行）——这些方法仍由
//! [`create_room_inner`](super::create) 在**同一个事务**里调用，事件顺序保持不变
//! （create → member → power_levels → join_rules → … → initial_state → privacy）。

use super::super::service::CreateRoomConfig;
use super::create::RoomCreationPrep;
use super::creation_graph::CreationGraph;
use super::dm_privacy_policy::allow_single_dm_privacy_write;
use super::service::LifecycleService;
use serde_json::json;
use std::collections::BTreeSet;
use synapse_common::{ApiError, ApiResult};

impl LifecycleService {
    /// Stage 2 of [`Self::create_room_inner`]: write every event of the fresh
    /// room through the caller's transaction, in the one linear order that the
    /// creation graph records.
    ///
    /// Returns the room's effective join rule, which `initial_state` may have
    /// overridden.
    pub(super) async fn write_creation_events(
        &self,
        prep: RoomCreationPrep,
        user_id: &str,
        config: &CreateRoomConfig,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<String> {
        let RoomCreationPrep {
            room_id,
            create_event_id,
            room_version,
            create_content,
            creators,
            join_rule,
            is_public,
            is_trusted_private,
            now,
        } = prep;
        let ctx =
            CreationContext { room_id: &room_id, user_id, room_version, now, join_rule, is_public, is_trusted_private };

        self.write_create_event(&ctx, create_content, &create_event_id, graph, tx).await?;
        self.write_creator_membership(&ctx, graph, tx).await?;
        self.write_initial_power_levels(&ctx, config, &creators, graph, tx).await?;
        self.write_default_state_events(&ctx, config, graph, tx).await?;
        self.write_room_metadata_and_invites(&ctx, config, graph, tx).await?;

        let (initial_join_rule, has_encryption_in_initial_state) =
            self.apply_client_initial_state(&ctx, config, &creators, graph, tx).await?;

        self.apply_initial_state_overrides(
            &ctx,
            config,
            has_encryption_in_initial_state,
            initial_join_rule.as_deref(),
            graph,
            tx,
        )
        .await
    }

    /// Write `m.room.create` and prove that the id it persisted still derives the
    /// room id derived from its content (MSC4291). A divergence means the
    /// derivation and the write path disagree, so the transaction must not commit
    /// a room whose `rooms` row and create event name different identities.
    async fn write_create_event(
        &self,
        ctx: &CreationContext<'_>,
        content: serde_json::Value,
        create_event_id: &str,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<()> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let result = self
            .write_creation_event(
                graph,
                Some(create_event_id),
                room_id,
                user_id,
                "m.room.create",
                Some(""),
                content,
                ctx.now,
                // The create event's content hash *is* the room id (MSC4291):
                // a rewrite would desync the identity already derived above.
                false,
                Some(&mut *tx),
            )
            .await;
        if let Err(e) = &result {
            ::tracing::error!(
                room_id = %room_id,
                user_id = %user_id,
                room_version = %ctx.room_version,
                error = %e,
                "m.room.create event failed"
            );
            return Err(e.clone());
        }
        // The create event's persisted identity must be the one the room id was
        // derived from, or the `rooms` row and its create event would disagree
        // about the room's identity (MSC4291). Divergence would mean the
        // derivation and the write path disagree, so fail the transaction rather
        // than persist an unresolvable room.
        if let Ok(persisted_event_id) = &result {
            let expected_room_id = synapse_common::room_id::room_id_from_create_event_id(persisted_event_id);
            if expected_room_id.as_deref() != Ok(room_id) {
                ::tracing::error!(
                    room_id = %room_id,
                    create_event_id = %persisted_event_id,
                    "the v12 room id does not derive from the persisted create event"
                );
                return Err(ApiError::internal_with_cause(
                    "The create event id does not derive the room id",
                    std::io::Error::other(format!("create event id {persisted_event_id}, room id {room_id}")),
                ));
            }
        }
        Ok(())
    }

    /// Write the creator's `m.room.member` join event (plus the membership row).
    async fn write_creator_membership(
        &self,
        ctx: &CreationContext<'_>,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<()> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let result = self.add_creator_to_room(room_id, user_id, Some(&mut *tx)).await;
        if let Err(e) = &result {
            ::tracing::error!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "add_creator_to_room failed"
            );
            return Err(e.clone());
        }

        let result = self
            .write_creation_event(
                graph,
                None,
                room_id,
                user_id,
                "m.room.member",
                Some(user_id),
                json!({
                    "membership": "join",
                    "displayname": user_id.trim_start_matches('@').split(':').next().unwrap_or(user_id),
                }),
                ctx.now + 1,
                true,
                Some(&mut *tx),
            )
            .await;
        result.map(|_| ())
    }

    /// Write the initial `m.room.power_levels`.
    async fn write_initial_power_levels(
        &self,
        ctx: &CreationContext<'_>,
        config: &CreateRoomConfig,
        creators: &BTreeSet<String>,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<()> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let now = ctx.now;
        let is_v12_plus = ctx.is_v12_plus();

        // MSC4289 (v12): the room-upgrade path must be out of reach of an ordinary PL-100
        // admin. A tombstone upgrades the room, and the upgrading user becomes the
        // **creator** of the replacement — so if an admin could send one, they could
        // launder themselves into creator privileges. Upstream (Synapse) therefore sets
        // `m.room.tombstone` to 150, above `state_default` (50) and above an admin (100);
        // only a creator (unlimited) clears it by default.
        let tombstone_level: i64 = if is_v12_plus { 150 } else { 100 };
        let mut power_levels = json!({
            "users": { user_id: 100 },
            "users_default": 0,
            "events": {
                "m.room.name": 50,
                "m.room.power_levels": 100,
                "m.room.history_visibility": 100,
                "m.room.canonical_alias": 50,
                "m.room.avatar": 50,
                "m.room.tombstone": tombstone_level,
                "m.room.server_acl": 100,
                "m.room.encryption": 100,
            },
            "events_default": 0,
            "state_default": 50,
            "ban": 50,
            "kick": 50,
            "redact": 50,
            "invite": 0,
        });
        if let Some(override_obj) = config.power_level_content_override.as_ref().and_then(|v| v.as_object()) {
            if let Some(target) = power_levels.as_object_mut() {
                for (k, v) in override_obj {
                    target.insert(k.clone(), v.clone());
                }
            }
        }
        // B-18：1:1 DM 双方都应能切换/恢复 `com.hula.privacy`（私密聊天/防截屏）。
        // v12+ 初始 `users` 会剥离创建者，非创建者成员等级为 0；若 `events` 未显式
        // 声明该事件，会落到 `state_default`(50) 导致「移出私密并打开」返回 403。
        allow_single_dm_privacy_write(&mut power_levels, config);
        // MSC4289 rule 10.4: a v12+ `m.room.power_levels` must **not** name a creator in
        // `users`. The creator's power is unlimited (`AuthService::CREATOR_POWER_LEVEL`), so
        // the entry can never be enforced — but it does make the event itself invalid, and
        // that breaks every client that does a read-modify-write of this state:
        // `GET …/state/m.room.power_levels` hands the entry back, the client adds its own
        // change and PUTs the whole blob, and `verify_power_levels_change` rejects it with
        // 403 (`power_levels.users must not name a room creator`). `setPowerLevel` would
        // then be unusable in every room this server creates.
        //
        // Stripped **after** the `power_level_content_override` merge, because that merge
        // replaces the whole `users` map and real clients do send the creator at 100
        // (Element Call always does). Upstream does the same, for the same reason:
        // Synapse `_copy_and_remove_creators_from_pl_users_map`, Dendrite #509.
        if is_v12_plus {
            let stripped = strip_creators_from_power_levels(&mut power_levels, creators);
            if !stripped.is_empty() {
                ::tracing::info!(
                    room_id = %room_id,
                    stripped_creators = ?stripped,
                    "stripped creator(s) from the initial m.room.power_levels.users (MSC4289 rule 10.4)"
                );
            }
        }

        let result = self
            .write_creation_event(
                graph,
                None,
                room_id,
                user_id,
                "m.room.power_levels",
                Some(""),
                power_levels,
                now + 2,
                true,
                Some(&mut *tx),
            )
            .await;
        result.map(|_| ())
    }

    /// Write the default `m.room.join_rules`, `m.room.history_visibility` and
    /// `m.room.guest_access` state events.
    async fn write_default_state_events(
        &self,
        ctx: &CreationContext<'_>,
        config: &CreateRoomConfig,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<()> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let now = ctx.now;

        let result = self
            .write_creation_event(
                graph,
                None,
                room_id,
                user_id,
                "m.room.join_rules",
                Some(""),
                json!({ "join_rule": ctx.join_rule }),
                now + 3,
                true,
                Some(&mut *tx),
            )
            .await;
        result?;

        let history_visibility = config.history_visibility.clone().unwrap_or_else(|| {
            if ctx.is_trusted_private {
                "invited".to_string()
            } else {
                "shared".to_string()
            }
        });
        let result = self
            .write_creation_event(
                graph,
                None,
                room_id,
                user_id,
                "m.room.history_visibility",
                Some(""),
                json!({ "history_visibility": history_visibility }),
                now + 4,
                true,
                Some(&mut *tx),
            )
            .await;
        result?;

        let guest_access = if ctx.is_public { "can_join" } else { "forbidden" };
        let result = self
            .write_creation_event(
                graph,
                None,
                room_id,
                user_id,
                "m.room.guest_access",
                Some(""),
                json!({ "guest_access": guest_access }),
                now + 5,
                true,
                Some(&mut *tx),
            )
            .await;
        result.map(|_| ())
    }

    /// Write the optional `m.room.name` / `m.room.topic` and the pending invites.
    async fn write_room_metadata_and_invites(
        &self,
        ctx: &CreationContext<'_>,
        config: &CreateRoomConfig,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<()> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let now = ctx.now;

        let result = self
            .set_room_metadata(
                room_id,
                user_id,
                config.name.as_deref(),
                config.topic.as_deref(),
                now + 6,
                graph,
                Some(&mut *tx),
            )
            .await;
        result?;

        let result = self
            .process_invites(
                room_id,
                config.invite_list.as_ref(),
                config.invite_reasons.as_ref(),
                user_id,
                now + 7,
                graph,
                &mut *tx,
            )
            .await;
        result.map(|_| ())
    }

    /// Apply the caller-supplied `initial_state` events.
    ///
    /// Returns the join rule the caller may have overridden, and whether the
    /// caller already supplied `m.room.encryption` (so the default is skipped).
    async fn apply_client_initial_state(
        &self,
        ctx: &CreationContext<'_>,
        config: &CreateRoomConfig,
        creators: &BTreeSet<String>,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<(Option<String>, bool)> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let now = ctx.now;
        let is_v12_plus = ctx.is_v12_plus();
        let mut initial_join_rule: Option<String> = None;
        let mut has_encryption_in_initial_state = false;
        if let Some(extra_state) = config.initial_state.as_ref() {
            for (idx, evt) in extra_state.iter().enumerate() {
                let Some(obj) = evt.as_object() else { continue };
                let Some(event_type) = obj.get("type").and_then(|v| v.as_str()) else {
                    continue;
                };
                if matches!(event_type, "m.room.create" | "m.room.member" | "m.room.tombstone") {
                    return Err(ApiError::invalid_param(format!("{event_type} cannot be supplied in initial_state")));
                }
                let state_key = obj.get("state_key").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let mut content = obj.get("content").cloned().unwrap_or_else(|| json!({}));

                // Third door into the same defect: `initial_state` may carry a
                // `m.room.power_levels` event (only create/member/tombstone are refused
                // above), and it is written verbatim through `write_creation_event` too —
                // so a client that lists the creator here would poison the room exactly the
                // same way as the default map does.
                if is_v12_plus && event_type == "m.room.power_levels" {
                    let stripped = strip_creators_from_power_levels(&mut content, creators);
                    if !stripped.is_empty() {
                        ::tracing::info!(
                            room_id = %room_id,
                            stripped_creators = ?stripped,
                            "stripped creator(s) from an initial_state m.room.power_levels (MSC4289 rule 10.4)"
                        );
                    }
                }

                if event_type == "m.room.encryption" {
                    has_encryption_in_initial_state = true;
                }

                let result = self
                    .write_creation_event(
                        graph,
                        None,
                        room_id,
                        user_id,
                        event_type,
                        Some(&state_key),
                        content,
                        now + 9 + idx as i64,
                        true,
                        Some(&mut *tx),
                    )
                    .await;
                if let Err(e) = result {
                    ::tracing::error!(
                        room_id = %room_id,
                        user_id = %user_id,
                        event_type = %event_type,
                        error = %e,
                        "Failed to apply initial_state event"
                    );
                    return Err(e);
                }

                if event_type == "m.room.join_rules" {
                    if let Some(jr) = evt.get("content").and_then(|c| c.get("join_rule")).and_then(|v| v.as_str()) {
                        initial_join_rule = Some(jr.to_string());
                    }
                }
            }
        }

        Ok((initial_join_rule, has_encryption_in_initial_state))
    }

    /// Apply the overrides that follow `initial_state` inside the creation
    /// transaction: the default `m.room.encryption` (when the caller did not
    /// supply one), the join rule the caller overrode on the `rooms` row, and the
    /// trusted-private privacy event.
    ///
    /// Returns the effective join rule, which the committed room summary then
    /// mirrors.
    async fn apply_initial_state_overrides(
        &self,
        ctx: &CreationContext<'_>,
        config: &CreateRoomConfig,
        has_encryption_in_initial_state: bool,
        initial_join_rule: Option<&str>,
        graph: &mut CreationGraph,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> ApiResult<String> {
        let room_id = ctx.room_id;
        let user_id = ctx.user_id;
        let now = ctx.now;

        if let Some(ref algorithm) = config.encryption {
            if !has_encryption_in_initial_state {
                let encryption_ts = config.initial_state.as_ref().map_or(now + 9, |s| now + 9 + s.len() as i64);
                // B-6：Megolm **没有 break-in recovery**，一旦叶棘轮泄露，泄露前的内容
                // 在旧 session 里永久可解。缩短 session 生命周期是唯一可用的缓解，
                // 所以轮换参数必须显式写进状态事件（不写就等于交给客户端默认值，
                // 线上出现过不同客户端默认值不一致的情况）。
                let mut content = json!({ "algorithm": algorithm });
                if let Some(obj) = content.as_object_mut() {
                    if let Some(ms) = config.encryption_rotation_period_ms {
                        obj.insert("rotation_period_ms".to_string(), json!(ms));
                    }
                    if let Some(msgs) = config.encryption_rotation_period_msgs {
                        obj.insert("rotation_period_msgs".to_string(), json!(msgs));
                    }
                }
                let result = self
                    .write_creation_event(
                        graph,
                        None,
                        room_id,
                        user_id,
                        "m.room.encryption",
                        Some(""),
                        content,
                        encryption_ts,
                        true,
                        Some(&mut *tx),
                    )
                    .await;
                result?;
            }
        }

        let join_rule = match initial_join_rule {
            Some(jr) => {
                if let Err(e) = self.room_storage.update_join_rule_in_tx(&mut *tx, room_id, jr).await {
                    ::tracing::warn!(error = %e, room_id = %room_id, join_rule = %jr, "Failed to update join_rules on rooms table");
                }
                jr.to_string()
            }
            None => ctx.join_rule.to_string(),
        };

        if ctx.is_trusted_private {
            let privacy_content = json!({ "action": "block_screenshot" });
            let result = self
                .write_creation_event(
                    graph,
                    None,
                    room_id,
                    user_id,
                    "com.hula.privacy",
                    Some(""),
                    privacy_content,
                    now + 8,
                    true,
                    Some(&mut *tx),
                )
                .await;
            result?;
        }

        Ok(join_rule)
    }
}

/// The per-request constants threaded through the creation-event writers, so
/// each stage takes one context argument instead of repeating five.
struct CreationContext<'a> {
    room_id: &'a str,
    user_id: &'a str,
    room_version: &'a str,
    now: i64,
    join_rule: &'a str,
    is_public: bool,
    is_trusted_private: bool,
}

impl CreationContext<'_> {
    fn is_v12_plus(&self) -> bool {
        synapse_common::room_versions::room_version_at_least(self.room_version, 12)
    }
}

/// Drop every creator from an `m.room.power_levels` content's `users` map, returning
/// the user ids that were removed (empty when there was nothing to do).
///
/// MSC4289 rule 10.4 forbids naming a creator there, and the reason is not cosmetic:
/// a creator's power is unlimited (`AuthService::CREATOR_POWER_LEVEL`), so the number
/// can never be enforced — but its **presence** makes the event invalid, and this
/// server writes its initial `m.room.power_levels` through `write_creation_event`,
/// which does not run the auth check. Without this strip the room is born with a
/// state event that every client then reads back and re-sends verbatim, only to be
/// rejected with 403 (`power_levels.users must not name a room creator`).
///
/// Missing/non-object `users` is a no-op, not an error: the creation path is
/// deliberately tolerant here (a malformed override must not fail room creation;
/// the *client* write path is where malformed power levels get rejected).
pub(super) fn strip_creators_from_power_levels(
    content: &mut serde_json::Value,
    creators: &BTreeSet<String>,
) -> Vec<String> {
    let Some(users) = content.get_mut("users").and_then(|users| users.as_object_mut()) else {
        return Vec::new();
    };
    let stripped: Vec<String> = users.keys().filter(|target| creators.contains(*target)).cloned().collect();
    for target in &stripped {
        users.remove(target);
    }
    stripped
}
