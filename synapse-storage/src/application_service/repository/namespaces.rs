//! Namespace persistence helpers for application services (split from `repository.rs`).

use sqlx::PgConnection;
use synapse_common::current_timestamp_millis;

use super::super::models::ApplicationService;
use super::ApplicationServiceStorage;

impl ApplicationServiceStorage {
    /// BE-13: 所有命名空间写入共用调用方传入的连接/事务。
    pub(super) async fn insert_namespaces(
        conn: &mut PgConnection,
        service: &ApplicationService,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        if let Some(users) = service.namespaces.get("users").and_then(|v| v.as_array()) {
            for rule in users {
                if let (Some(regex), Some(exclusive)) =
                    (rule.get("regex").and_then(|r| r.as_str()), rule.get("exclusive").and_then(|e| e.as_bool()))
                {
                    sqlx::query!(
                        r"
                        INSERT INTO application_service_user_namespaces (as_id, namespace, is_exclusive, created_ts)
                        VALUES ($1, $2, $3, $4)
                        ",
                        &service.as_id,
                        regex,
                        exclusive,
                        now,
                    )
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }

        if let Some(aliases) = service.namespaces.get("aliases").and_then(|v| v.as_array()) {
            for rule in aliases {
                if let (Some(regex), Some(exclusive)) =
                    (rule.get("regex").and_then(|r| r.as_str()), rule.get("exclusive").and_then(|e| e.as_bool()))
                {
                    sqlx::query!(
                        r"
                        INSERT INTO application_service_room_alias_namespaces (as_id, namespace, is_exclusive, created_ts)
                        VALUES ($1, $2, $3, $4)
                        ",
                        &service.as_id,
                        regex,
                        exclusive,
                        now,
                    )
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }

        if let Some(rooms) = service.namespaces.get("rooms").and_then(|v| v.as_array()) {
            for rule in rooms {
                if let (Some(regex), Some(exclusive)) =
                    (rule.get("regex").and_then(|r| r.as_str()), rule.get("exclusive").and_then(|e| e.as_bool()))
                {
                    sqlx::query!(
                        r"
                        INSERT INTO application_service_room_namespaces (as_id, namespace, is_exclusive, created_ts)
                        VALUES ($1, $2, $3, $4)
                        ",
                        &service.as_id,
                        regex,
                        exclusive,
                        now,
                    )
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }

        Ok(())
    }

    pub(super) async fn clear_namespaces(conn: &mut PgConnection, as_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(r"DELETE FROM application_service_user_namespaces WHERE as_id = $1", as_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query!(r"DELETE FROM application_service_room_alias_namespaces WHERE as_id = $1", as_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query!(r"DELETE FROM application_service_room_namespaces WHERE as_id = $1", as_id)
            .execute(&mut *conn)
            .await?;

        Ok(())
    }
}
