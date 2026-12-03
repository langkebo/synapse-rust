//! E 类试点基准：并行数组 `UNNEST` vs `jsonb_to_recordset`。
//!
//! 只用于人工对比（`#[ignore]`），不参与 CI：
//!
//! ```text
//! TEST_DATABASE_URL=... cargo nextest run -p synapse-storage --lib --all-features \
//!     -E 'test(jsonb_batch_bench)' --run-ignored only --no-capture
//! ```
//!
//! 用**同构临时表**而不是真实表：`presence` / `room_summary_members` 各有
//! `user_id → users`、`room_id → rooms` 的外键，种父行会把基准变成"建数据"测试。
//! 临时表保留同一套列类型与 `PRIMARY KEY`（`ON CONFLICT` 才有效），两侧 SQL 与生产
//! 语句同形。计时包含 Rust 侧数据准备（构造并行数组 / 构造 JSON），因为这正是新方案的
//! 成本项。

use std::time::{Duration, Instant};

const ROWS: usize = 2_000;
const ITERS: usize = 15;

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn report(label: &str, old: Duration, new: Duration) {
    eprintln!(
        "{label} rows={ROWS} iters={ITERS}: UNNEST median {:.2} ms | jsonb median {:.2} ms | Δ {:+.1}%",
        ms(old),
        ms(new),
        (ms(new) - ms(old)) / ms(old) * 100.0
    );
}

/// presence 批量写：4 个并行数组 → 1 个 jsonb。
#[tokio::test]
#[ignore = "manual benchmark; needs TEST_DATABASE_URL"]
async fn bench_presence_batch_old_vs_new() {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    let mut conn = pool.acquire().await.expect("conn");
    let now = synapse_common::current_timestamp_millis();

    sqlx::query(
        "CREATE TEMP TABLE bench_presence (
             user_id text PRIMARY KEY, presence text, status_msg text,
             last_active_ts bigint, created_ts bigint, updated_ts bigint
         ) ON COMMIT PRESERVE ROWS",
    )
    .execute(&mut *conn)
    .await
    .expect("temp table");

    let base: Vec<(String, String, Option<String>)> = (0..ROWS)
        .map(|i| {
            (
                format!("@bench{i}:example.com"),
                "online".to_string(),
                if i % 2 == 0 { None } else { Some(format!("m{i}")) },
            )
        })
        .collect();

    let old_sql = r#"
        INSERT INTO bench_presence (user_id, presence, status_msg, last_active_ts, created_ts, updated_ts)
        SELECT u, p, s, n, n, n
        FROM UNNEST($1::TEXT[], $2::TEXT[], $3::TEXT[], $4::BIGINT[])
        AS t(u, p, s, n)
        ON CONFLICT (user_id) DO UPDATE SET
            presence = EXCLUDED.presence, status_msg = EXCLUDED.status_msg,
            last_active_ts = EXCLUDED.last_active_ts, updated_ts = EXCLUDED.updated_ts
    "#;
    let new_sql = r#"
        INSERT INTO bench_presence (user_id, presence, status_msg, last_active_ts, created_ts, updated_ts)
        SELECT u.user_id, u.presence, u.status_msg, $1, $1, $1
        FROM jsonb_to_recordset($2) AS u(user_id text, presence text, status_msg text)
        ON CONFLICT (user_id) DO UPDATE SET
            presence = EXCLUDED.presence, status_msg = EXCLUDED.status_msg,
            last_active_ts = EXCLUDED.last_active_ts, updated_ts = EXCLUDED.updated_ts
    "#;

    let mut old_times = Vec::new();
    let mut new_times = Vec::new();
    for iter in 0..ITERS + 2 {
        let t = Instant::now();
        let user_ids: Vec<&str> = base.iter().map(|(u, _, _)| u.as_str()).collect();
        let presences: Vec<&str> = base.iter().map(|(_, p, _)| p.as_str()).collect();
        let status_msgs: Vec<Option<&str>> = base.iter().map(|(_, _, s)| s.as_deref()).collect();
        let nows: Vec<i64> = vec![now; base.len()];
        sqlx::query(old_sql)
            .bind(&user_ids)
            .bind(&presences)
            .bind(&status_msgs)
            .bind(&nows)
            .execute(&mut *conn)
            .await
            .expect("old presence batch");
        let old_elapsed = t.elapsed();

        let t = Instant::now();
        let payload = serde_json::Value::Array(
            base.iter().map(|(u, p, s)| serde_json::json!({ "user_id": u, "presence": p, "status_msg": s })).collect(),
        );
        sqlx::query(new_sql).bind(now).bind(payload).execute(&mut *conn).await.expect("new presence batch");
        let new_elapsed = t.elapsed();

        if iter >= 2 {
            old_times.push(old_elapsed);
            new_times.push(new_elapsed);
        }
    }
    report("presence", median(old_times), median(new_times));
}

/// room_summary_members 批量写：7 个并行数组 → 1 个 jsonb。
#[tokio::test]
#[ignore = "manual benchmark; needs TEST_DATABASE_URL"]
async fn bench_members_batch_old_vs_new() {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    let mut conn = pool.acquire().await.expect("conn");
    let now = synapse_common::current_timestamp_millis();
    let room_id = "!bench_members:example.com";

    sqlx::query(
        "CREATE TEMP TABLE bench_members (
             room_id text, user_id text, display_name text, avatar_url text, membership text,
             is_hero boolean, last_active_ts bigint, updated_ts bigint, created_ts bigint,
             PRIMARY KEY (room_id, user_id)
         ) ON COMMIT PRESERVE ROWS",
    )
    .execute(&mut *conn)
    .await
    .expect("temp table");

    let base: Vec<(String, Option<String>, Option<String>, String, bool, Option<i64>)> = (0..ROWS)
        .map(|i| {
            (
                format!("@m{i}:example.com"),
                Some(format!("Display {i}")),
                if i % 2 == 0 { None } else { Some(format!("https://a/{i}")) },
                "join".to_string(),
                i % 3 == 0,
                if i % 2 == 0 { None } else { Some(1_700_000_000_000 + i as i64) },
            )
        })
        .collect();

    let old_sql = r#"
        INSERT INTO bench_members (
            room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
        )
        SELECT $1, u, d, a, m, h, l, n, n
        FROM UNNEST($2::TEXT[], $3::TEXT[], $4::TEXT[], $5::TEXT[], $6::BOOLEAN[], $7::BIGINT[], $8::BIGINT[])
        AS t(u, d, a, m, h, l, n)
        ON CONFLICT (room_id, user_id) DO UPDATE SET
            display_name = COALESCE(EXCLUDED.display_name, bench_members.display_name),
            avatar_url = COALESCE(EXCLUDED.avatar_url, bench_members.avatar_url),
            membership = EXCLUDED.membership,
            is_hero = COALESCE(EXCLUDED.is_hero, bench_members.is_hero),
            last_active_ts = COALESCE(EXCLUDED.last_active_ts, bench_members.last_active_ts),
            updated_ts = EXCLUDED.updated_ts
    "#;
    let new_sql = r#"
        INSERT INTO bench_members (
            room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
        )
        SELECT $1, u.user_id, u.display_name, u.avatar_url, u.membership, u.is_hero, u.last_active_ts, $2, $2
        FROM jsonb_to_recordset($3) AS u(
            user_id text, display_name text, avatar_url text,
            membership text, is_hero boolean, last_active_ts bigint
        )
        ON CONFLICT (room_id, user_id) DO UPDATE SET
            display_name = COALESCE(EXCLUDED.display_name, bench_members.display_name),
            avatar_url = COALESCE(EXCLUDED.avatar_url, bench_members.avatar_url),
            membership = EXCLUDED.membership,
            is_hero = COALESCE(EXCLUDED.is_hero, bench_members.is_hero),
            last_active_ts = COALESCE(EXCLUDED.last_active_ts, bench_members.last_active_ts),
            updated_ts = EXCLUDED.updated_ts
    "#;

    let mut old_times = Vec::new();
    let mut new_times = Vec::new();
    for iter in 0..ITERS + 2 {
        let t = Instant::now();
        let user_ids: Vec<&str> = base.iter().map(|r| r.0.as_str()).collect();
        let display_names: Vec<Option<&str>> = base.iter().map(|r| r.1.as_deref()).collect();
        let avatar_urls: Vec<Option<&str>> = base.iter().map(|r| r.2.as_deref()).collect();
        let memberships: Vec<&str> = base.iter().map(|r| r.3.as_str()).collect();
        let is_heroes: Vec<bool> = base.iter().map(|r| r.4).collect();
        let last_active: Vec<Option<i64>> = base.iter().map(|r| r.5).collect();
        let nows: Vec<i64> = vec![now; base.len()];
        sqlx::query(old_sql)
            .bind(room_id)
            .bind(&user_ids)
            .bind(&display_names)
            .bind(&avatar_urls)
            .bind(&memberships)
            .bind(&is_heroes)
            .bind(&last_active)
            .bind(&nows)
            .execute(&mut *conn)
            .await
            .expect("old members batch");
        let old_elapsed = t.elapsed();

        let t = Instant::now();
        let payload = serde_json::Value::Array(
            base.iter()
                .map(|(u, d, a, m, h, l)| {
                    serde_json::json!({
                        "user_id": u, "display_name": d, "avatar_url": a,
                        "membership": m, "is_hero": h, "last_active_ts": l,
                    })
                })
                .collect(),
        );
        sqlx::query(new_sql)
            .bind(room_id)
            .bind(now)
            .bind(payload)
            .execute(&mut *conn)
            .await
            .expect("new members batch");
        let new_elapsed = t.elapsed();

        if iter >= 2 {
            old_times.push(old_elapsed);
            new_times.push(new_elapsed);
        }
    }
    report("members", median(old_times), median(new_times));
}
