use super::*;
use std::collections::HashMap;
use synapse_common::current_timestamp_millis;

/// 一条成员投影写入对 `room_summaries` 三个计数的增量。
///
/// PRF-16：此前每条写路径结束后都跑一次整房全量聚合（`COUNT(*) FILTER (...)` 扫
/// 该房间全部成员行）。写放大是 O(成员数)，而且并发写各自基于同一份旧快照算出的
/// 绝对值会互相覆盖 —— 后提交者的聚合结果包含前者的行，但前者先提交的值被覆盖后
/// 若顺序反转就会永久漂移。现在改为「锁聚合根 → 读旧 membership → 写投影 →
/// 原子累加 delta」：每次写入只做常数次往返，计数以 `x = x + delta` 累加，不覆盖。
#[derive(Default, Clone, Copy)]
struct MemberCountDelta {
    members: i64,
    joined: i64,
    invited: i64,
}

impl MemberCountDelta {
    /// 单个成员 `old -> new` 的状态迁移。`None` 表示该侧不存在（新增 / 删除）。
    fn transition(old: Option<&str>, new: Option<&str>) -> Self {
        fn bit(value: Option<&str>, target: &str) -> i64 {
            if value == Some(target) {
                1
            } else {
                0
            }
        }
        fn present(value: Option<&str>) -> i64 {
            if value.is_some() {
                1
            } else {
                0
            }
        }

        Self {
            members: present(new) - present(old),
            joined: bit(new, "join") - bit(old, "join"),
            invited: bit(new, "invite") - bit(old, "invite"),
        }
    }

    fn merge(&mut self, other: Self) {
        self.members += other.members;
        self.joined += other.joined;
        self.invited += other.invited;
    }
}

impl RoomSummaryStorage {
    /// 锁住 `room_id` 的聚合根行，把同一房间的成员投影写入串行化。
    ///
    /// 必须先锁再读旧 membership：否则两个并发写会基于同一份旧状态各算一次 delta，
    /// 计数随提交顺序漂移。返回 `false` 表示聚合根缺失（联邦房间在 `ensure_summary`
    /// 之前、或房间已删除），此时调用方照旧写投影，计数更新影响 0 行。
    async fn lock_summary_row<'e, E>(executor: E, room_id: &str) -> Result<bool, sqlx::Error>
    where
        E: sqlx::PgExecutor<'e>,
    {
        let locked =
            sqlx::query_scalar!(r#"SELECT 1::INT AS "one" FROM room_summaries WHERE room_id = $1 FOR UPDATE"#, room_id)
                .fetch_optional(executor)
                .await?;
        Ok(locked.is_some())
    }

    /// 读投影里该成员当前的 membership（调用方必须已持有聚合根行锁）。
    async fn read_member_membership<'e, E>(
        executor: E,
        room_id: &str,
        user_id: &str,
    ) -> Result<Option<String>, sqlx::Error>
    where
        E: sqlx::PgExecutor<'e>,
    {
        sqlx::query_scalar!(
            "SELECT membership FROM room_summary_members WHERE room_id = $1 AND user_id = $2",
            room_id,
            user_id
        )
        .fetch_optional(executor)
        .await
    }

    /// 把增量原子累加到聚合根上（`x = x + delta`，不是重新求值）。
    ///
    /// 三个计数都包 `GREATEST(..., 0)`，与 `room_memberships` 上的
    /// `sync_room_member_count` 触发器同口径：那份触发器的每次减法本来就有下界钳位，
    /// 投影这条路径没有，于是一份漂移过的计数会把房间变成「任何人都 join 不进来」
    /// （`ck_room_summaries_member_count_nonneg` → 500）。钳位只保证不把房间写坏，
    /// 真正的修复在 [`RoomSummaryStorage::insert_summary_root_if_absent`]：根物化时
    /// 的初值改为从子表聚合而不是硬编码 0。
    async fn apply_member_count_delta<'e, E>(
        executor: E,
        room_id: &str,
        delta: &MemberCountDelta,
        now: i64,
    ) -> Result<(), sqlx::Error>
    where
        E: sqlx::PgExecutor<'e>,
    {
        sqlx::query!(
            r"
            UPDATE room_summaries
            SET member_count = GREATEST(member_count + $2, 0),
                joined_member_count = GREATEST(joined_member_count + $3, 0),
                invited_member_count = GREATEST(invited_member_count + $4, 0),
                updated_ts = $5
            WHERE room_id = $1
            ",
            room_id,
            delta.members,
            delta.joined,
            delta.invited,
            now
        )
        .execute(executor)
        .await?;

        Ok(())
    }

    /// See [`add_member`].
    pub async fn add_member(&self, request: CreateSummaryMemberRequest) -> Result<RoomSummaryMember, sqlx::Error> {
        tracing::info!(room_id = %request.room_id, user_id = %request.user_id, membership = %request.membership, "Adding member to room summary");
        // Ensure the aggregate root exists before the child row lands, otherwise
        // the count update below hits zero rows and the member becomes an orphan.
        self.ensure_summary(&request.room_id).await?;
        let now = current_timestamp_millis();

        let mut tx = self.pool.begin().await?;
        Self::lock_summary_row(&mut *tx, &request.room_id).await?;
        let previous = Self::read_member_membership(&mut *tx, &request.room_id, &request.user_id).await?;

        let row = sqlx::query_as!(
            RoomSummaryMember,
            r"
            INSERT INTO room_summary_members (
                room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
            ON CONFLICT (room_id, user_id) DO UPDATE SET
                display_name = COALESCE(EXCLUDED.display_name, room_summary_members.display_name),
                avatar_url = COALESCE(EXCLUDED.avatar_url, room_summary_members.avatar_url),
                membership = EXCLUDED.membership,
                is_hero = COALESCE(EXCLUDED.is_hero, room_summary_members.is_hero),
                last_active_ts = COALESCE(EXCLUDED.last_active_ts, room_summary_members.last_active_ts),
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            ",
            &request.room_id,
            &request.user_id,
            request.display_name.as_deref(),
            request.avatar_url.as_deref(),
            &request.membership,
            request.is_hero.unwrap_or(false),
            request.last_active_ts,
            now
        )
        .fetch_one(&mut *tx)
        .await?;

        Self::apply_member_count_delta(
            &mut *tx,
            &request.room_id,
            &MemberCountDelta::transition(previous.as_deref(), Some(row.membership.as_str())),
            now,
        )
        .await?;
        tx.commit().await?;

        Ok(row)
    }

    /// DB-06 / P0-2: transactional variant of `add_member`. Writes the
    /// `room_summary_members` row inside the caller's transaction and keeps the
    /// three counters consistent with `room_memberships`: the rows written by
    /// the caller are already counted by `trg_sync_member_count`, so the delta
    /// is only applied when this call had to materialise the aggregate root.
    pub async fn add_member_in_tx(
        &self,
        request: CreateSummaryMemberRequest,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<RoomSummaryMember, sqlx::Error> {
        tracing::info!(room_id = %request.room_id, user_id = %request.user_id, membership = %request.membership, "Adding member to room summary (in tx)");
        let now = current_timestamp_millis();

        // 聚合根缺失时必须在**本事务内**补出来：否则这一次写入的 delta 只影响 0 行，
        // 子表多一行而计数不动，等根在别处被物化时计数从 0 起算 —— 之后任意一次
        // `invite -> join` 都会减成负数（见 `insert_summary_root_if_absent` 的说明）。
        //
        // PRF-16 之后计数有两套写入方：`room_memberships` 上的
        // `trg_sync_member_count` 触发器（每次成员行落库就累加）和本函数的
        // `MemberCountDelta`。本函数的调用方都在同一事务里先写 `room_memberships`，
        // 所以聚合根已存在时触发器已经记过一次，这里再累加就是同一次落库记两次
        // （server notice 房 2 个成员被记成 3，见 `api_protocol_alignment_tests`
        // 对 `member_count == 2` 的断言）。只有聚合根当时不存在、触发器那条 UPDATE
        // 影响 0 行时，才由这里补根初值并补上本次增量。
        let root_present = Self::lock_summary_row(&mut **tx, &request.room_id).await?;
        if !root_present {
            Self::insert_summary_root_if_absent(&mut **tx, &request.room_id, now).await?;
            Self::lock_summary_row(&mut **tx, &request.room_id).await?;
        }
        let previous = Self::read_member_membership(&mut **tx, &request.room_id, &request.user_id).await?;

        let row = sqlx::query_as!(
            RoomSummaryMember,
            r"
            INSERT INTO room_summary_members (
                room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
            ON CONFLICT (room_id, user_id) DO UPDATE SET
                display_name = COALESCE(EXCLUDED.display_name, room_summary_members.display_name),
                avatar_url = COALESCE(EXCLUDED.avatar_url, room_summary_members.avatar_url),
                membership = EXCLUDED.membership,
                is_hero = COALESCE(EXCLUDED.is_hero, room_summary_members.is_hero),
                last_active_ts = COALESCE(EXCLUDED.last_active_ts, room_summary_members.last_active_ts),
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            ",
            &request.room_id,
            &request.user_id,
            request.display_name.as_deref(),
            request.avatar_url.as_deref(),
            &request.membership,
            request.is_hero.unwrap_or(false),
            request.last_active_ts,
            now
        )
        .fetch_one(&mut **tx)
        .await?;

        if !root_present {
            Self::apply_member_count_delta(
                &mut **tx,
                &request.room_id,
                &MemberCountDelta::transition(previous.as_deref(), Some(row.membership.as_str())),
                now,
            )
            .await?;
        }

        Ok(row)
    }

    /// See [`add_members_batch`].
    pub async fn add_members_batch(
        &self,
        room_id: &str,
        members: Vec<CreateSummaryMemberRequest>,
    ) -> Result<usize, sqlx::Error> {
        if members.is_empty() {
            return Ok(0);
        }

        tracing::info!(room_id = %room_id, count = members.len(), "Batch adding members to room summary");

        // Ensure the aggregate root exists before the child rows land, otherwise
        // the count update below hits zero rows and the members become orphans.
        self.ensure_summary(room_id).await?;

        let now = current_timestamp_millis();
        let mut user_ids: Vec<String> = Vec::with_capacity(members.len());
        let mut display_names: Vec<Option<String>> = Vec::with_capacity(members.len());
        let mut avatar_urls: Vec<Option<String>> = Vec::with_capacity(members.len());
        let mut memberships: Vec<String> = Vec::with_capacity(members.len());
        let mut is_heroes: Vec<bool> = Vec::with_capacity(members.len());
        let mut last_active_tss: Vec<Option<i64>> = Vec::with_capacity(members.len());
        let mut nows: Vec<i64> = Vec::with_capacity(members.len());

        for m in &members {
            user_ids.push(m.user_id.clone());
            display_names.push(m.display_name.clone());
            avatar_urls.push(m.avatar_url.clone());
            memberships.push(m.membership.clone());
            is_heroes.push(m.is_hero.unwrap_or(false));
            last_active_tss.push(m.last_active_ts);
            nows.push(now);
        }

        let mut tx = self.pool.begin().await?;
        Self::lock_summary_row(&mut *tx, room_id).await?;

        // 一次取回本批成员在投影里的旧状态，用于逐条算 delta。
        let previous: HashMap<String, String> = sqlx::query!(
            r"
            SELECT user_id, membership
            FROM room_summary_members
            WHERE room_id = $1 AND user_id = ANY($2::TEXT[])
            ",
            room_id,
            &user_ids
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|row| (row.user_id, row.membership))
        .collect();

        // NOTE(C9): intentionally dynamic. `query!` cannot type-check this call because the
        // per-element-nullable arrays below (`Vec<Option<String>>` / `Vec<Option<i64>>`) have no
        // mapping in sqlx-postgres' `param_type_for_id` (only non-null element arrays such as
        // `Vec<String> | &[String]` are registered), so the macro rejects `&[Option<String>]`
        // with E0308. Tightening direction: pass one `jsonb_to_recordset($2)` argument instead of
        // seven parallel arrays, or wait for sqlx to register `Vec<Option<T>>` params.
        let result = sqlx::query(
            r"
            INSERT INTO room_summary_members (
                room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            )
            SELECT $1, u, d, a, m, h, l, n, n
            FROM UNNEST($2::TEXT[], $3::TEXT[], $4::TEXT[], $5::TEXT[], $6::BOOLEAN[], $7::BIGINT[], $8::BIGINT[])
            AS t(u, d, a, m, h, l, n)
            ON CONFLICT (room_id, user_id) DO UPDATE SET
                display_name = COALESCE(EXCLUDED.display_name, room_summary_members.display_name),
                avatar_url = COALESCE(EXCLUDED.avatar_url, room_summary_members.avatar_url),
                membership = EXCLUDED.membership,
                is_hero = COALESCE(EXCLUDED.is_hero, room_summary_members.is_hero),
                last_active_ts = COALESCE(EXCLUDED.last_active_ts, room_summary_members.last_active_ts),
                updated_ts = EXCLUDED.updated_ts
            ",
        )
        .bind(room_id)
        .bind(&user_ids)
        .bind(&display_names)
        .bind(&avatar_urls)
        .bind(&memberships)
        .bind(&is_heroes)
        .bind(&last_active_tss)
        .bind(&nows)
        .execute(&mut *tx)
        .await?;

        let mut delta = MemberCountDelta::default();
        for m in &members {
            delta.merge(MemberCountDelta::transition(
                previous.get(&m.user_id).map(String::as_str),
                Some(m.membership.as_str()),
            ));
        }
        Self::apply_member_count_delta(&mut *tx, room_id, &delta, now).await?;
        tx.commit().await?;

        Ok(result.rows_affected() as usize)
    }

    /// See [`update_member`].
    pub async fn update_member(
        &self,
        room_id: &str,
        user_id: &str,
        request: UpdateSummaryMemberRequest,
    ) -> Result<RoomSummaryMember, sqlx::Error> {
        tracing::info!(room_id = %room_id, user_id = %user_id, "Updating room summary member");
        let now = current_timestamp_millis();

        let mut tx = self.pool.begin().await?;
        Self::lock_summary_row(&mut *tx, room_id).await?;
        let previous = Self::read_member_membership(&mut *tx, room_id, user_id).await?;

        let row = sqlx::query_as!(
            RoomSummaryMember,
            r"
            UPDATE room_summary_members SET
                display_name = COALESCE($3, display_name),
                avatar_url = COALESCE($4, avatar_url),
                membership = COALESCE($5, membership),
                is_hero = COALESCE($6, is_hero),
                last_active_ts = COALESCE($7, last_active_ts),
                updated_ts = $8
            WHERE room_id = $1 AND user_id = $2
            RETURNING id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            ",
            room_id,
            user_id,
            request.display_name.as_deref(),
            request.avatar_url.as_deref(),
            request.membership.as_deref(),
            request.is_hero,
            request.last_active_ts,
            now
        )
        .fetch_one(&mut *tx)
        .await?;

        Self::apply_member_count_delta(
            &mut *tx,
            room_id,
            &MemberCountDelta::transition(previous.as_deref(), Some(row.membership.as_str())),
            now,
        )
        .await?;
        tx.commit().await?;

        Ok(row)
    }

    /// See [`remove_member`].
    pub async fn remove_member(&self, room_id: &str, user_id: &str) -> Result<(), sqlx::Error> {
        tracing::info!(room_id = %room_id, user_id = %user_id, "Removing member from room summary");
        let now = current_timestamp_millis();

        let mut tx = self.pool.begin().await?;
        Self::lock_summary_row(&mut *tx, room_id).await?;
        let previous = Self::read_member_membership(&mut *tx, room_id, user_id).await?;

        sqlx::query!("DELETE FROM room_summary_members WHERE room_id = $1 AND user_id = $2", room_id, user_id)
            .execute(&mut *tx)
            .await?;

        Self::apply_member_count_delta(
            &mut *tx,
            room_id,
            &MemberCountDelta::transition(previous.as_deref(), None),
            now,
        )
        .await?;
        tx.commit().await?;

        Ok(())
    }

    /// I-01: transactional variant of `remove_member`. Deletes the
    /// `room_summary_members` row inside the caller's transaction and
    /// applies the member-count delta in the same transaction so a
    /// `room_memberships` leave/kick/ban cannot leave a stale projection
    /// row behind.
    pub async fn remove_member_in_tx(
        &self,
        room_id: &str,
        user_id: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), sqlx::Error> {
        tracing::info!(room_id = %room_id, user_id = %user_id, "Removing member from room summary (in tx)");
        let now = current_timestamp_millis();

        Self::lock_summary_row(&mut **tx, room_id).await?;
        let previous = Self::read_member_membership(&mut **tx, room_id, user_id).await?;

        sqlx::query!("DELETE FROM room_summary_members WHERE room_id = $1 AND user_id = $2", room_id, user_id)
            .execute(&mut **tx)
            .await?;

        Self::apply_member_count_delta(
            &mut **tx,
            room_id,
            &MemberCountDelta::transition(previous.as_deref(), None),
            now,
        )
        .await?;

        Ok(())
    }
}
