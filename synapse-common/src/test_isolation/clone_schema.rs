use super::*;

/// Verify the clone reproduces the template's object inventory.
///
/// A clone that silently lacks tables/functions/views makes every query for the
/// missing objects resolve against the shared `public` schema via the
/// `search_path`. That is the failure mode behind the order-dependent
/// `media::tests` and `*::db_tests` breakage, so it must be an immediate error.
/// The comparison also covers **sequences**, because a clone that owns none
/// while its serial defaults still point at the template's sequences has given
/// up clone-local id allocation — the failure mode behind the duplicate-key
/// error on a default-id insert (see [`clone_table_chunk_statement`] phase 1c).
///
/// The template-only bookkeeping table ([`TEMPLATE_READY_TABLE`]) is excluded
/// from the table count on both sides, matching [`clone_statements`], which does
/// not copy it.
pub(crate) async fn validate_clone(pool: &PgPool, schema: &str, template: &str) -> Result<(), String> {
    // One query against a fixed set of relations, aggregating per schema.
    /// Object inventory for one schema. Named fields rather than an 8-tuple:
    /// positional access to eight `i64`s is exactly the kind of thing that
    /// silently swaps two counts.
    #[derive(sqlx::FromRow)]
    struct Inventory {
        nsp: String,
        tbls: i64,
        fks: i64,
        funcs: i64,
        views: i64,
        mviews: i64,
        triggers: i64,
        seqs: i64,
    }

    let inventory: Vec<Inventory> = sqlx::query_as(
        r#"
        WITH target AS (
            -- Catalog-sourced, deliberately: `SELECT unnest(ARRAY[$1, $2])`
            -- fabricated a row for every name whether or not the schema
            -- existed, which made the `find` guards below dead code and turned
            -- a missing template into a vacuous 0/0 `Ok`.
            SELECT nspname AS nsp FROM pg_namespace WHERE nspname = ANY(ARRAY[$1, $2]::text[])
        )
        SELECT t.nsp,
            (SELECT count(*) FROM pg_tables tb
              WHERE tb.schemaname = t.nsp AND tb.tablename <> $3) AS tbls,
            (SELECT count(*) FROM pg_constraint c
               JOIN pg_class r ON r.oid = c.conrelid
               JOIN pg_namespace n ON n.oid = r.relnamespace
              -- 只数父外键：phase 2 不重放分区子克隆（`conparentid <> 0`），
              -- 两个谓词必须保持同步。
              WHERE n.nspname = t.nsp AND c.contype = 'f' AND c.conparentid = 0) AS fks,
            (SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
              WHERE n.nspname = t.nsp AND p.prokind = 'f'
                -- Extension members are excluded on BOTH sides of this
                -- comparison. `clone_phase2_statement` deliberately does not replay them
                -- (they are database-scoped, and `LANGUAGE c` needs superuser), so
                -- counting them here would declare every clone "incomplete" —
                -- which is exactly how this check fired while the replay skip was
                -- already correct. Keep the two predicates in sync.
                AND NOT EXISTS (
                    SELECT 1 FROM pg_depend d
                    WHERE d.objid = p.oid
                      AND d.classid = 'pg_proc'::regclass
                      AND d.deptype = 'e'
                )) AS funcs,
            (SELECT count(*) FROM pg_views v WHERE v.schemaname = t.nsp) AS views,
            (SELECT count(*) FROM pg_matviews m WHERE m.schemaname = t.nsp) AS mviews,
            (SELECT count(*) FROM pg_trigger tr
               JOIN pg_class c ON c.oid = tr.tgrelid
               JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = t.nsp AND NOT tr.tgisinternal) AS triggers,
            -- Sequences are counted too: `LIKE ... INCLUDING ALL` creates none,
            -- so a clone whose phase 1c failed would own 0 against the
            -- template's ~202 while still belonging to one shared template
            -- sequence. That is the isolation regression, and it must fail here
            -- rather than as a duplicate-key error in a later insert.
            (SELECT count(*) FROM pg_class c
               JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = t.nsp AND c.relkind = 'S') AS seqs
        FROM target t
        "#,
    )
    .bind(schema)
    .bind(template)
    .bind(TEMPLATE_READY_TABLE)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("clone inventory query for {schema} vs template {template} failed: {e}"))?;

    let Some(clone) = inventory.iter().find(|row| row.nsp == schema) else {
        return Err(format!(
            "clone schema {schema} is not visible after cloning from template {template} \
             (the clone may not have been created at all)"
        ));
    };
    let Some(tmpl) = inventory.iter().find(|row| row.nsp == template) else {
        return Err(format!("template schema {template} is not visible while validating clone {schema}"));
    };

    if clone.tbls != tmpl.tbls
        || clone.fks != tmpl.fks
        || clone.funcs != tmpl.funcs
        || clone.views != tmpl.views
        || clone.mviews != tmpl.mviews
        || clone.triggers != tmpl.triggers
        || clone.seqs != tmpl.seqs
    {
        return Err(format!(
            "isolated schema {schema} is incomplete vs template {template}: \
             tables {0}/{1}, fks {2}/{3}, functions {4}/{5}, views {6}/{7}, \
             matviews {8}/{9}, triggers {10}/{11}, sequences {12}/{13}. An incomplete clone \
             silently falls back to `public` via search_path.",
            clone.tbls,
            tmpl.tbls,
            clone.fks,
            tmpl.fks,
            clone.funcs,
            tmpl.funcs,
            clone.views,
            tmpl.views,
            clone.mviews,
            tmpl.mviews,
            clone.triggers,
            tmpl.triggers,
            clone.seqs,
            tmpl.seqs
        ));
    }

    // D-80: counts alone cannot see a rename. `LIKE ... INCLUDING ALL` gives
    // copied PK/UNIQUE/EXCLUDE constraints (and the indexes that back them)
    // PostgreSQL's default names, so a clone could hold exactly as many indexes
    // as the template while **none of them** answered to the expected name —
    // invisible to the count comparison above (and to every test that asserted
    // an index name against the shared `public` schema instead of a clone).
    // Compare the name sets and report the names the clone is missing.
    let missing_names: Vec<String> = sqlx::query_scalar!(
        r#"
        WITH tmpl_idx AS (
            SELECT c.relname AS name
              FROM pg_index i
              JOIN pg_class c ON c.oid = i.indexrelid
              JOIN pg_class t ON t.oid = i.indrelid
              JOIN pg_namespace n ON n.oid = t.relnamespace
             WHERE n.nspname = $2 AND t.relname <> $3
        ), clone_idx AS (
            SELECT c.relname AS name
              FROM pg_index i
              JOIN pg_class c ON c.oid = i.indexrelid
              JOIN pg_class t ON t.oid = i.indrelid
              JOIN pg_namespace n ON n.oid = t.relnamespace
             WHERE n.nspname = $1 AND t.relname <> $3
        )
        -- `EXCEPT` 的输出列拿不到 NOT NULL 透传（R4 ②），而 `name` 取自
        -- `pg_class.relname`（catalog 名，永不为 NULL）⇒ 按 R4 断言。
        SELECT name AS "name!" FROM tmpl_idx
        EXCEPT
        SELECT name AS "name!" FROM clone_idx
        ORDER BY "name!"
        LIMIT 20
        "#,
        schema,
        template,
        TEMPLATE_READY_TABLE
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("clone index-name comparison for {schema} vs template {template} failed: {e}"))?;

    if !missing_names.is_empty() {
        return Err(format!(
            "isolated schema {schema} is missing index names the template {template} defines: {:?}. \
             A rename is invisible to a count-only comparison (D-80); an incomplete clone silently \
             falls back to `public` via search_path, and tests asserting index/constraint names \
             would only pass by accident on the shared schema.",
            missing_names
        ));
    }

    Ok(())
}

/// Clone the complete `template` schema into `schema`, one statement per chunk
/// of baseline tables.
///
/// `seeds` chooses which template tables phase 1b copies the rows of: pass
/// [`SeedSource::Everything`] to reproduce a freshly migrated database in full,
/// or [`SeedSource::Only`] to start from an explicit allowlist such as
/// [`SEED_REFERENCE_TABLES`]. Structure (tables, indexes, constraints,
/// sequences, functions, views, triggers) is copied identically either way.
///
/// The work is split across the statements [`clone_statements`] returns, and
/// **each is its own round trip / implicit transaction**. That is the point, not
/// an implementation detail: one statement covering the whole baseline holds
/// locks on every template object until it commits, which overflows PostgreSQL's
/// shared lock table at the CI service container's `max_locks_per_transaction =
/// 64` and fails the clone with `out of shared memory`. Joining the statements
/// back into one `raw_sql` string would put them all in a single transaction
/// again and restore both the lock peak and the failure, so they must be
/// executed one at a time.
///
/// All statements run on **one** connection, acquired for the duration of the
/// clone: phase 2 rebuilds the session `search_path` from whatever the caller
/// left on its session, so a pool that handed phase 2 a different connection
/// would drop the caller's path (and the clone's) and bind views to the
/// template. The connection is released before [`validate_clone`] so a
/// single-connection admin pool cannot deadlock against itself.
///
/// **Precondition (the caller guarantees it):** `schema` already exists and the
/// connection's `search_path` begins with `schema`. The function does **not**
/// `CREATE SCHEMA` — callers that already created it would otherwise fail with
/// `42P06 duplicate_schema`. Any entries the caller had *after* `schema` are
/// preserved (see [`clone_phase2_statement`]), not replaced with a hard-coded
/// `public`.
///
/// The `DO` blocks embed `pg_get_functiondef` output, so they are executed with
/// [`sqlx::raw_sql`] (simple protocol) rather than `sqlx::query` (extended
/// protocol): the extended protocol's statement description mangles the
/// dollar-quoted bodies into a truncated statement
/// (`42601 syntax error at end of input`). The blocks have no bind parameters, so
/// the simple protocol is both correct and cheaper.
///
/// Finally the clone's object inventory is compared against the template's and
/// a shortfall is returned as an error: an incomplete clone silently falls back
/// to the shared `public` schema through `search_path`, which surfaces much
/// later as bizarre, order-dependent test failures.
pub async fn clone_schema_from_template(
    pool: &sqlx::PgPool,
    schema: &str,
    template: &str,
    seeds: SeedSource<'_>,
) -> Result<(), String> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("failed to acquire a connection to clone {schema} from {template}: {e}"))?;
    let tables = baseline_tables(&mut conn, template).await?;
    for statement in clone_statements(schema, template, seeds, &tables)? {
        sqlx::raw_sql(safe(statement))
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("clone of {schema} from {template} failed: {e}"))?;
    }
    drop(conn);
    validate_clone(pool, schema, template).await
}

/// The ordered baseline table list of `template`, read once per clone.
///
/// Same predicate as the former single-statement clone's table loops, including
/// the [`TEMPLATE_READY_TABLE`] exclusion: the readiness marker is fixture
/// metadata, not baseline inventory, and a clone must not try to copy it (the
/// `INSERT` would fail with `42P01`).
///
/// Read through `sqlx::raw_sql` rather than `sqlx::query_scalar` because the
/// template name is an identifier that cannot be bound as a parameter *and* the
/// dynamic-SQL ratchet counts every non-macro `sqlx::query*` call; this is one
/// `SELECT` with no user input, and its identifier is embedded with
/// [`escape_sql_literal`].
pub(crate) async fn baseline_tables(conn: &mut sqlx::PgConnection, template: &str) -> Result<Vec<String>, String> {
    use sqlx::Row as _;
    let sql = format!(
        "SELECT tablename::text FROM pg_tables \
         WHERE schemaname = '{}' AND tablename <> '{}' ORDER BY tablename",
        escape_sql_literal(template),
        escape_sql_literal(TEMPLATE_READY_TABLE)
    );
    let rows = sqlx::raw_sql(safe(sql))
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| format!("failed to list the baseline tables of template {template}: {e}"))?;
    let mut tables = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String =
            row.try_get(0).map_err(|e| format!("failed to read a baseline table name of template {template}: {e}"))?;
        tables.push(name);
    }
    Ok(tables)
}

/// Advance `schema`'s sequences past the rows its tables already hold.
///
/// Phase 1c of [`clone_table_chunk_statement`] does this as part of a clone. A fixture that
/// **reuses** a schema has to do it too, and the reason is easy to miss:
/// `TRUNCATE ... RESTART IDENTITY` resets every sequence to 1 *without* touching
/// `is_called`, and the rows a fixture then copies back usually carry explicit
/// ids. Re-seeding a table whose row has `id = 1` while the sequence sits at
/// `1, is_called = false` makes the very next default-id insert return 1 and
/// collide — measured on the pooled-schema path:
///
/// ```text
/// ERROR: duplicate key value violates unique constraint "server_media_quota_pkey"
/// DETAIL: Key (id)=(1) already exists.
/// ```
///
/// This is the same rule phase 1c applies, in the same order (raise only ever
/// moves a sequence forward, via `GREATEST` with its current position), so a
/// reused schema and a fresh clone end up in the same state.
///
/// Sequence discovery reuses phase 1c's catalog path — `pg_attrdef` -> the
/// `pg_depend` edge to a `relkind = 'S'` relation — rather than slicing
/// `nextval('...')` default text, and is not limited to serial columns: any
/// column whose default draws from a sequence is covered.
pub async fn advance_schema_sequences(pool: &sqlx::PgPool, schema: &str) -> Result<(), String> {
    if schema.is_empty() || !schema.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Err(format!("refusing to advance sequences for the non-identifier schema name {schema:?}"));
    }
    sqlx::raw_sql(safe(format!(
        r#"
        DO $do$
        DECLARE
            r RECORD;
            seq_q TEXT;
            max_id BIGINT;
        BEGIN
            FOR r IN
                SELECT t.relname AS tbl,
                       a.attname AS col,
                       s.relname AS seq_rel
                FROM pg_attrdef ad
                JOIN pg_class t ON t.oid = ad.adrelid
                JOIN pg_namespace tn ON tn.oid = t.relnamespace
                JOIN pg_attribute a ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum
                JOIN pg_depend d ON d.classid = 'pg_attrdef'::regclass AND d.objid = ad.oid
                JOIN pg_class s ON s.oid = d.refobjid AND s.relkind = 'S'
                WHERE tn.nspname = '{schema}' AND a.attnum > 0 AND NOT a.attisdropped
                ORDER BY t.relname, a.attname
            LOOP
                seq_q := format('%I.%I', '{schema}', r.seq_rel);
                EXECUTE format(
                    'SELECT GREATEST(COALESCE(max(%I), 0), COALESCE(pg_sequence_last_value(%L::regclass), 0)) FROM %I.%I',
                    r.col, seq_q, '{schema}', r.tbl
                ) INTO max_id;
                IF max_id > 0 THEN
                    EXECUTE format('SELECT setval(%L::regclass, %s, true)', seq_q, max_id);
                END IF;
            END LOOP;
        END
        $do$;
        "#
    )))
    .execute(pool)
    .await
    .map_err(|e| format!("failed to advance the sequences of {schema}: {e}"))?;
    Ok(())
}
