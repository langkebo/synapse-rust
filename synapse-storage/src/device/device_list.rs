use super::*;

impl DeviceStorage {
    /// Record one device-list change (`device_lists_stream` + `device_lists_changes`).
    ///
    /// **这是全仓唯一的实现**（D-37 / 铁律 2）：`synapse-e2ee` 的
    /// `DeviceKeyStoreApi::record_device_list_change` 直接委托到这里，
    /// 不再自带一份逐字相同的 SQL。返回新写入的 `stream_id`。
    pub async fn record_device_list_change(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        change_type: &str,
    ) -> Result<i64, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let stream_id = Self::record_device_list_change_tx(&mut tx, user_id, device_id, change_type).await?;
        tx.commit().await?;
        Ok(stream_id)
    }

    /// [`Self::record_device_list_change`] 的**事务内**实现。
    ///
    /// 游标行（`device_lists_stream`）与变更行（`device_lists_changes`）必须同生共死：
    /// 分两条语句各自 autocommit 时，进程在中间退出会留下"游标前进了但没有变更记录"
    /// （或反过来），`/sync` 的 device_lists 增量就永久错位 —— 而两者都只写不删。
    pub(super) async fn record_device_list_change_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        device_id: Option<&str>,
        change_type: &str,
    ) -> Result<i64, sqlx::Error> {
        let now = current_timestamp_millis();
        let stream_id: i64 = sqlx::query_scalar!(
            r"
            INSERT INTO device_lists_stream (user_id, device_id, created_ts)
            VALUES ($1, $2, $3)
            RETURNING stream_id
            ",
            user_id,
            device_id,
            now
        )
        .fetch_one(&mut **tx)
        .await?;

        sqlx::query!(
            r#"
            INSERT INTO device_lists_changes (user_id, device_id, change_type, stream_id, created_ts)
            VALUES ($1, $2, $3, $4, $5)
            "#,
            user_id,
            device_id,
            change_type,
            stream_id,
            now
        )
        .execute(&mut **tx)
        .await?;

        Ok(stream_id)
    }

    /// 批量记录 device-list 变更（`device_lists_stream` + `device_lists_changes`），**事务内**。
    ///
    /// 与 [`Self::record_device_list_change_tx`] 同一理由：游标行与变更行同生共死，
    /// 否则 `/sync` 的 device_lists 增量会永久错位。
    pub(super) async fn record_device_list_changes_batch_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        device_ids: &[String],
        change_type: &str,
    ) -> Result<(), sqlx::Error> {
        if device_ids.is_empty() {
            return Ok(());
        }
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            WITH inserted AS (
                INSERT INTO device_lists_stream (user_id, device_id, created_ts)
                SELECT $1, device_id, $2 FROM UNNEST($3::TEXT[]) AS device_id
                RETURNING stream_id, device_id
            )
            INSERT INTO device_lists_changes (user_id, device_id, change_type, stream_id, created_ts)
            SELECT $1, device_id, $4, stream_id, $2 FROM inserted
            "#,
            user_id,
            now,
            device_ids,
            change_type
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// See [`get_lazy_loaded_members`].
    ///
    /// Returns the stored `(member, position)` pairs **unfiltered**: comparing a
    /// position against the caller's `since` is a decision for the sync layer
    /// (`LazyLoadedMemberState`), which is the only place that knows whether the
    /// request was incremental at all.
    pub async fn get_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
    ) -> Result<Vec<LazyLoadedMemberRow>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT member_user_id, last_sent_position
            FROM lazy_loaded_members
            WHERE user_id = $1 AND device_id = $2 AND room_id = $3
            "#,
            user_id,
            device_id,
            room_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| LazyLoadedMemberRow {
                member_user_id: row.member_user_id,
                last_sent_position: row.last_sent_position,
            })
            .collect())
    }

    /// See [`upsert_lazy_loaded_members`].
    ///
    /// Each member carries **its own** position: members recorded in different
    /// responses must keep the position of the response that actually carried
    /// them, otherwise pruning by `since` would either drop a member the client
    /// did receive or keep one it did not.
    ///
    /// A member without a position ([`LazyLoadedMemberRow::last_sent_position`] is
    /// `None`) is **skipped**: a row that cannot say when it was sent can never
    /// suppress anything, so storing it would only mislead the next reader. This
    /// also keeps the parameter a plain `BIGINT[]` — the element type sqlx's
    /// offline metadata pins.
    pub async fn upsert_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        members: &[LazyLoadedMemberRow],
    ) -> Result<u64, sqlx::Error> {
        let members: Vec<&LazyLoadedMemberRow> =
            members.iter().filter(|member| member.last_sent_position.is_some()).collect();
        if members.is_empty() {
            return Ok(0);
        }

        let now = current_timestamp_millis();
        let member_user_ids: Vec<String> = members.iter().map(|m| m.member_user_id.clone()).collect();
        // The filter above guarantees `Some`, and the sync layer only ever
        // persists members it just sent, whose position is the response's.
        let positions: Vec<i64> = members.iter().filter_map(|m| m.last_sent_position).collect();
        let result = sqlx::query!(
            r#"
            INSERT INTO lazy_loaded_members (
                user_id,
                device_id,
                room_id,
                member_user_id,
                created_ts,
                updated_ts,
                last_sent_position
            )
            SELECT $1, $2, $3, member_user_id, $4, $4, last_sent_position
            FROM UNNEST($5::TEXT[], $6::BIGINT[]) AS t(member_user_id, last_sent_position)
            ON CONFLICT (user_id, device_id, room_id, member_user_id)
            DO UPDATE SET updated_ts = EXCLUDED.updated_ts, last_sent_position = EXCLUDED.last_sent_position
            "#,
            user_id,
            device_id,
            room_id,
            now,
            &member_user_ids[..],
            &positions[..]
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// 批量清掉某用户若干设备上的懒加载成员行，**事务内**（CODE-03）。
    pub(super) async fn delete_lazy_loaded_members_for_devices_batch_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        device_ids: &[String],
    ) -> Result<u64, sqlx::Error> {
        if device_ids.is_empty() {
            return Ok(0);
        }
        sqlx::query!(
            r#"
            DELETE FROM lazy_loaded_members
            WHERE user_id = $1 AND device_id = ANY($2)
            "#,
            user_id,
            device_ids
        )
        .execute(&mut **tx)
        .await
        .map(|result| result.rows_affected())
    }

    /// [`Self::delete_lazy_loaded_members_for_user`] 的事务内版本（CODE-03：与删设备同一笔事务）。
    pub(super) async fn delete_lazy_loaded_members_for_user_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
    ) -> Result<u64, sqlx::Error> {
        sqlx::query!(
            r#"
            DELETE FROM lazy_loaded_members
            WHERE user_id = $1
            "#,
            user_id
        )
        .execute(&mut **tx)
        .await
        .map(|result| result.rows_affected())
    }

    pub(super) async fn delete_lazy_loaded_members_for_device_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        device_id: &str,
    ) -> Result<u64, sqlx::Error> {
        sqlx::query!(
            r#"
            DELETE FROM lazy_loaded_members
            WHERE user_id = $1 AND device_id = $2
            "#,
            user_id,
            device_id
        )
        .execute(&mut **tx)
        .await
        .map(|result| result.rows_affected())
    }
}
