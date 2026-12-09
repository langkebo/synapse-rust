use super::*;

/// Number of baseline tables cloned by each per-statement chunk.
///
/// The clone used to be a single `DO` block, i.e. **one implicit transaction**
/// holding locks on every template object it touched from its first `LIKE` to
/// its last trigger. On the v12 baseline (227 tables, 707 indexes, 182
/// sequences, 106 foreign keys) that is several thousand lock entries for one
/// clone. With the CI command's `--test-threads 4` four such clones run
/// concurrently and overflow PostgreSQL's shared lock table at the CI service
/// container's `max_locks_per_transaction = 64`, so the clone dies with
/// `out of shared memory` before it commits anything (measured 2026-09-20 on
/// `postgres:16 -c max_locks_per_transaction=64`: the media fixture failed with
/// exactly the CI message and `pg_locks` peaked at 23,313 rows).
///
/// Splitting the per-table phases into one statement (one implicit transaction,
/// autocommit) per chunk releases each chunk's locks at its end, so the peak is
/// one chunk rather than the whole baseline. 24 keeps the full v12 baseline at
/// ten round trips while a chunk of 24 tables plus its indexes and sequences
/// stays a small fraction of the lock table. Lowering the bound is always safe;
/// raising it back towards the baseline size re-introduces the exhaustion,
/// which is why
/// `clone_statements_split_the_clone_into_per_chunk_transactions` in
/// `tests/unit/test_isolation_unification_tests.rs` pins it.
pub const CLONE_TABLES_PER_STATEMENT: usize = 24;

/// Build the statements that clone `template` into `schema`.
///
/// The clone is `N > 1` statements, each executed as its own round trip /
/// implicit transaction by [`clone_schema_from_template`]:
///
/// 1. one `DO` block per chunk of at most [`CLONE_TABLES_PER_STATEMENT`]
///    baseline tables, running phases 1, 1b, 1c and 1d for **that chunk only**
///    ([`clone_table_chunk_statement`]);
/// 2. one `DO` block creating the template sequences that no column default in
///    the template references, exactly once
///    ([`clone_unowned_sequences_statement`]);
/// 3. one `DO` block running the global phase 2 — functions, views,
///    materialized views, foreign keys and triggers
///    ([`clone_phase2_statement`]).
///
/// That order keeps every invariant of the former single statement: phase 1b
/// still copies rows before the foreign keys of phase 2 are replayed (all
/// chunks finish before phase 2 starts), and the materialized views of phase 2
/// are still created after every base table holds its rows. Sequences still
/// exist before phase 2's functions and views, so an unqualified `nextval`
/// resolves. What changed is the granularity: phase 1c's sequence rebinding and
/// phase 1d's index rename are now scoped to their chunk's tables, and the
/// sequences no chunk owns are created by the second statement.
///
/// `tables` is the ordered baseline table list, read once by
/// [`clone_schema_from_template`] from
/// `SELECT tablename FROM pg_tables WHERE schemaname = $1 AND tablename <> $2
/// ORDER BY tablename` (the template's bookkeeping table excluded, exactly as
/// before). Chunking in Rust rather than with an in-SQL predicate (a
/// `row_number()` window, a hash bucket) keeps the partition deterministic and
/// testable without a database, and bounds every chunk by a constant rather
/// than by a fraction of an unknown table count.
///
/// The error contract is unchanged: a non-identifier `SeedSource::Only` name is
/// returned as `Err(String)` by [`seed_where_clause`], never swallowed into an
/// empty clone.
pub fn clone_statements(
    schema: &str,
    template: &str,
    seeds: SeedSource<'_>,
    tables: &[String],
) -> Result<Vec<String>, String> {
    let seed_where = seed_where_clause(seeds)?;
    let mut statements: Vec<String> = tables
        .chunks(CLONE_TABLES_PER_STATEMENT)
        .map(|chunk| clone_table_chunk_statement(schema, template, &seed_where, chunk))
        .collect();
    statements.push(clone_unowned_sequences_statement(schema, template));
    statements.push(clone_phase2::clone_phase2_statement(schema, template));
    Ok(statements)
}

/// Phases 1, 1b, 1c and 1d of the clone for one chunk of baseline tables.
///
/// * Phase 1 (`search_path` unchanged): `CREATE TABLE ... (LIKE ... INCLUDING
///   ALL)`. This carries columns, defaults, generated expressions, identity,
///   indexes and PRIMARY KEY / UNIQUE / CHECK constraints. It does **not**
///   carry FOREIGN KEYs (measured: 0/127 survived the copy), so those are
///   replayed explicitly by [`clone_phase2_statement`]. It does **not** carry
///   row data either, so phase 1b copies the rows.
///
/// * Phase 1b (`search_path` unchanged, fully-qualified): `INSERT INTO
///   <clone>.<t> SELECT * FROM <template>.<t>` for the chunk's tables selected
///   by `seed_where`. `LIKE` copies structure only, which silently dropped the
///   v12 baseline's singleton seeds (`sync_stream_id`, `server_retention_policy`,
///   `server_media_quota`) from every clone. This runs after phase 1 (the tables
///   must exist) and before the materialized views of phase 2, because a matview
///   is populated at creation time and would otherwise be stale at 0 rows. It
///   also runs before the FOREIGN KEYs are replayed, so the arbitrary `ORDER BY
///   tablename` copy order cannot trip a not-yet-satisfied FK — across chunks as
///   well, because **every** chunk's phase 1b commits before phase 2 starts.
///
/// * Phase 1c (fully-qualified): create a clone-owned copy of every template
///   sequence this chunk's columns default from and rebind those columns to it,
///   then advance it past the rows phase 1b copied. `LIKE ... INCLUDING ALL`
///   copies a serial column's DEFAULT *expression*, which still names the
///   **template's** sequence, and creates no sequence in the clone — so without
///   this phase every clone drew ids from one shared template sequence and owned
///   none of its own. That is a real isolation regression: the pre-unification
///   fixture gave each schema fresh sequences, and a copied row `id = 1` plus a
///   template sequence still at `last_value = 1, is_called = false` made an
///   `INSERT` that omits `id` fail with `duplicate key value violates unique
///   constraint`. Sequences the template never binds to a column (e.g.
///   `to_device_stream_id_seq`, `sliding_sync_pos_seq`, which an unqualified
///   `nextval` would otherwise fail to find) are not covered here; they are
///   created exactly once by [`clone_unowned_sequences_statement`]. The sequence
///   is derived from the catalog (`pg_attrdef` -> the `pg_depend` edge to a
///   `relkind = 'S'` relation), never by slicing the default expression text.
///
/// * Phase 1d: restore index and UNIQUE-constraint NAMES for the chunk's
///   tables. `LIKE ... INCLUDING ALL` copies indexes but PostgreSQL assigns
///   auto-generated names (a template's `idx_t_v_named` becomes `t_v_idx`), and
///   it renames PK/UNIQUE/EXCLUDE constraints (`uq_c_pid_named` -> `c_pid_key`,
///   `pk_t` -> `c_pkey`) while **preserving** CHECK names. Tests assert on those
///   names (`has_index_named` has 24 call sites in
///   `tests/integration/schema_contract_p0_tests_migrated.rs`), and
///   `validate_clone` used to compare only COUNTS, so a rename was invisible —
///   both gaps are D-80, fixed by phase 1e and by the index-name comparison in
///   `validate_clone`.
///   Measured on a two-table probe: template `idx_t_v_named,uq_c_pid_named` ->
///   clone `t_v_idx,c_pid_key`. An index that backs a constraint cannot be
///   renamed independently of it, so those are renamed with their constraint in
///   phase 1e; plain indexes are **renamed** in phase 1d, never rebuilt —
///   `LIKE ... INCLUDING ALL` already copied the template's exact definition
///   (expression / partial predicate / opclass / INCLUDE), so only the name is
///   wrong. The earlier DROP + CREATE rebuilt 577 indexes per clone over the
///   rows phase 1b had just copied — measured 6.3 s of an 11.3 s clone on a
///   catalog-bloated database. A rename is catalog-only; on a fresh database
///   the wall time is within noise (3.5 s vs 3.7 s), because an index build is
///   cheap when the catalog is small. The gain is 577 fewer DDL statements and
///   577 fewer index builds per clone, i.e. a lower catalog and CPU floor.
///   Pairing is by ORDINALITY within the table, which the chunk filter does not
///   disturb.
pub(crate) fn clone_table_chunk_statement(schema: &str, template: &str, seed_where: &str, tables: &[String]) -> String {
    let chunk = table_array_literal(tables);
    format!(
        r#"
        DO $do$
        DECLARE
            r RECORD;
            seq_q TEXT;
            max_id BIGINT;
            park_oids BIGINT[];
            park_names TEXT[];
            i INT;
        BEGIN
            -- Phase 1: this chunk's baseline tables, with indexes / defaults /
            -- CHECK / PK. The chunk list is built from pg_tables, so the
            -- template's bookkeeping table is never in it.
            FOR r IN
                SELECT tablename FROM pg_tables
                WHERE schemaname = '{template}' AND tablename = ANY({chunk})
                ORDER BY tablename
            LOOP
                EXECUTE format(
                    'CREATE TABLE %I.%I (LIKE %I.%I INCLUDING ALL)',
                    '{schema}', r.tablename, '{template}', r.tablename
                );
            END LOOP;

            -- Phase 1b: copy this chunk's template row data. See the doc comment
            -- on `clone_table_chunk_statement` for why the copy happens here,
            -- before the materialized views and foreign keys of phase 2.
            --
            -- Which of the chunk's tables are copied is the caller's choice:
            -- `SeedSource::Everything` (the historical behaviour, and what every
            -- production call site passes) copies all of them, while
            -- `SeedSource::Only` restricts the set to the baseline's seeded
            -- reference tables. The clause below is built by
            -- `seed_where_clause`, never by a caller-supplied string.
            FOR r IN
                SELECT tablename FROM pg_tables
                WHERE schemaname = '{template}' AND tablename = ANY({chunk}) AND {seed_where}
                ORDER BY tablename
            LOOP
                EXECUTE format(
                    'INSERT INTO %I.%I SELECT * FROM %I.%I',
                    '{schema}', r.tablename, '{template}', r.tablename
                );
            END LOOP;

            -- Phase 1c: clone-owned sequences for this chunk's columns. See the
            -- doc comment on `clone_table_chunk_statement` for the isolation
            -- regression this repairs. Only sequences some column of THIS chunk
            -- defaults from are created here; the rest (unowned ones) are
            -- created exactly once by `clone_unowned_sequences_statement`.
            FOR r IN
                SELECT t.relname AS tbl,
                       a.attname AS col,
                       s.relname AS seq_rel,
                       COALESCE(ps.seqtypid::regtype::text, 'bigint') AS seq_type
                FROM pg_attrdef ad
                JOIN pg_class t ON t.oid = ad.adrelid
                JOIN pg_namespace tn ON tn.oid = t.relnamespace
                JOIN pg_attribute a ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum
                JOIN pg_depend d ON d.classid = 'pg_attrdef'::regclass AND d.objid = ad.oid
                JOIN pg_class s ON s.oid = d.refobjid AND s.relkind = 'S'
                -- `pg_sequence` by `seqrelid`, never the catalog's sequence-listing
                -- view: the view's `schemaname` filter cannot be pushed below its join, so it runs one
                -- `Seq Scan on pg_class` per defaulted column, and the cost then scales
                -- with every sequence in the database (measured 2026-12-08: 1,835 ms and
                -- 868,740 buffers for one chunk on a database with 116 leaked schemas,
                -- against 0.6 ms here, for identical results).
                LEFT JOIN pg_sequence ps ON ps.seqrelid = s.oid
                WHERE tn.nspname = '{template}'
                  AND t.relname = ANY({chunk})
                  AND a.attnum > 0 AND NOT a.attisdropped
                ORDER BY t.relname, a.attname
            LOOP
                EXECUTE format(
                    'CREATE SEQUENCE IF NOT EXISTS %I.%I AS %s',
                    '{schema}', r.seq_rel, r.seq_type
                );
                seq_q := format('%I.%I', '{schema}', r.seq_rel);
                -- `OWNED BY` matters and is easy to leave out: a plain
                -- `CREATE SEQUENCE` plus `SET DEFAULT nextval(...)` leaves the
                -- sequence with no ownership edge, so `pg_get_serial_sequence`
                -- returns NULL for the column and `TRUNCATE ... RESTART IDENTITY`
                -- **silently does not reset it** (measured: an unowned sequence
                -- stayed at 42 while an owned one went to 1). Fixtures that reuse
                -- a schema depend on that reset to return an emptied schema to a
                -- known state, so the clone's sequence must be owned by the
                -- clone's column exactly like the template's `bigserial` is.
                -- `OWNED BY` also makes PostgreSQL drop the sequence with its
                -- column, which is what keeps a dropped clone schema from
                -- leaking sequences.
                EXECUTE format(
                    'ALTER SEQUENCE %I.%I OWNED BY %I.%I.%I',
                    '{schema}', r.seq_rel, '{schema}', r.tbl, r.col
                );
                EXECUTE format(
                    'ALTER TABLE %I.%I ALTER COLUMN %I SET DEFAULT nextval(%L::regclass)',
                    '{schema}', r.tbl, r.col, seq_q
                );
                -- `pg_sequence_last_value` is the clone sequence's own position
                -- (NULL until first called), so this never lowers a sequence a
                -- previous iteration already advanced, even if two columns share
                -- one sequence. An empty clone table leaves the fresh sequence
                -- at its start, so its first `nextval` is 1 with no row to
                -- collide with.
                EXECUTE format(
                    'SELECT GREATEST(COALESCE(max(%I), 0), COALESCE(pg_sequence_last_value(%L::regclass), 0)) FROM %I.%I',
                    r.col, seq_q, '{schema}', r.tbl
                ) INTO max_id;
                IF max_id > 0 THEN
                    EXECUTE format('SELECT setval(%L::regclass, %s, true)', seq_q, max_id);
                END IF;
            END LOOP;

            -- Phase 1d: restore index NAMES (see `clone_table_chunk_statement`).
            -- Rename, never rebuild: `LIKE ... INCLUDING ALL` already copied the
            -- template's definition, only the auto-generated name is wrong.
            -- Two phases so a canonical name held by another clone index's auto
            -- name cannot collide: park all, then move onto canonical names.
            SELECT array_agg(indexrelid ORDER BY tbl_name, rn),
                   array_agg(tmpl_idx_name ORDER BY tbl_name, rn)
              INTO park_oids, park_names
              FROM (
                -- Pair by ORDINALITY within the table, the order `LIKE` copies.
                WITH clone_idx AS (
                    SELECT ci.indexrelid,
                           ct.relname AS tbl_name,
                           cidx.relname AS idx_name,
                           row_number() OVER (PARTITION BY ct.relname ORDER BY cidx.relname) AS rn
                    FROM pg_index ci
                    JOIN pg_class cidx ON cidx.oid = ci.indexrelid
                    JOIN pg_class ct ON ct.oid = ci.indrelid
                    JOIN pg_namespace cn ON cn.oid = ct.relnamespace
                    WHERE cn.nspname = '{schema}'
                      AND ct.relname = ANY({chunk})
                      -- `conrelid` first: it is the indexed column. A probe on
                      -- `conindid` alone is a `Seq Scan on pg_constraint` per
                      -- outer row (no index on that column), and a brand-new
                      -- clone has no statistics, so the planner under-estimates
                      -- the outer side and picks that plan. Measured
                      -- 2026-12-08 with a 281 MB `pg_constraint`: 44.7 s of a
                      -- 47.7 s clone in phase 1d, 0.1 s chunks included.
                      AND NOT EXISTS (
                          SELECT 1 FROM pg_constraint cc
                          WHERE cc.conrelid = ci.indrelid AND cc.conindid = ci.indexrelid
                      )
                ),
                tmpl_idx AS (
                    -- Constraint-backed indexes belong to phase 1e (D-80).
                    SELECT ti.indexrelid,
                           tt.relname AS tbl_name,
                           tidx.relname AS tmpl_idx_name,
                           row_number() OVER (PARTITION BY tt.relname ORDER BY tidx.relname) AS rn
                    FROM pg_index ti
                    JOIN pg_class tidx ON tidx.oid = ti.indexrelid
                    JOIN pg_class tt ON tt.oid = ti.indrelid
                    JOIN pg_namespace tn ON tn.oid = tt.relnamespace
                    WHERE tn.nspname = '{template}'
                      AND tt.relname = ANY({chunk})
                      -- `conrelid` first: it is the indexed column. A probe on
                      -- `conindid` alone is a `Seq Scan on pg_constraint` per
                      -- outer row (no index on that column), and a brand-new
                      -- clone has no statistics, so the planner under-estimates
                      -- the outer side and picks that plan. Measured
                      -- 2026-12-08 with a 281 MB `pg_constraint`: 44.7 s of a
                      -- 47.7 s clone in phase 1d, 0.1 s chunks included.
                      AND NOT EXISTS (
                          SELECT 1 FROM pg_constraint cc
                          WHERE cc.conrelid = ti.indrelid AND cc.conindid = ti.indexrelid
                      )
                )
                SELECT c.indexrelid, c.tbl_name, c.rn, t.tmpl_idx_name
                FROM clone_idx c
                JOIN tmpl_idx t ON t.tbl_name = c.tbl_name AND t.rn = c.rn
                WHERE c.idx_name <> t.tmpl_idx_name
              ) AS paired;

            IF park_oids IS NOT NULL THEN
                -- The OID is rename-stable and schema-unique; an index name is
                -- capped at 63 bytes while table names are not.
                FOR i IN 1 .. array_length(park_oids, 1) LOOP
                    EXECUTE format('ALTER INDEX %s RENAME TO %I', park_oids[i]::regclass, 'zz_parked_idx_' || park_oids[i]);
                END LOOP;
                FOR i IN 1 .. array_length(park_oids, 1) LOOP
                    EXECUTE format(
                        'ALTER INDEX %I.%I RENAME TO %I',
                        '{schema}',
                        'zz_parked_idx_' || park_oids[i],
                        park_names[i]
                    );
                END LOOP;
            END IF;

            -- Phase 1e (D-80): restore PK / UNIQUE / EXCLUDE constraint NAMES for
            -- this chunk's tables. Phase 1d deliberately skips constraint-backed
            -- indexes, on the belief that "LIKE already preserves the PRIMARY KEY
            -- name". Measured 2026-09-26: it does **not** — PostgreSQL applies its
            -- default naming rules to copied PK/UNIQUE/EXCLUDE constraints
            -- (`pk_users` -> `users_pkey`, `uq_users_username` ->
            -- `users_username_key`), the same rule phase 1d already compensates
            -- for on plain indexes. CHECK names *are* preserved, so only
            -- index-backed constraint types need this.
            --
            -- A constraint's index cannot be dropped or renamed independently of
            -- it, so the constraint itself is renamed in place — which renames its
            -- index too. Pairing is by (table, contype, pg_get_constraintdef):
            -- the definition text carries no name (`PRIMARY KEY (id)`,
            -- `UNIQUE (v)`, `EXCLUDE USING gist (...)`) and `LIKE` preserves
            -- column order, so identical definitions in the template and the clone
            -- describe the same constraint. `row_number()` makes the pairing
            -- deterministic even if a table ever carried two identical
            -- definitions, and the chunk filter keeps it per-table.
            FOR r IN
                SELECT * FROM (
                WITH clone_con AS (
                    SELECT ct.relname AS tbl_name,
                           cc.conname AS clone_name,
                           cc.contype AS con_type,
                           pg_get_constraintdef(cc.oid) AS con_def,
                           row_number() OVER (
                               PARTITION BY ct.relname, cc.contype, pg_get_constraintdef(cc.oid)
                               ORDER BY cc.conname
                           ) AS rn
                    FROM pg_constraint cc
                    JOIN pg_class ct ON ct.oid = cc.conrelid
                    JOIN pg_namespace cn ON cn.oid = ct.relnamespace
                    WHERE cn.nspname = '{schema}'
                      AND ct.relname = ANY({chunk})
                      AND cc.contype IN ('p', 'u', 'x')
                ),
                tmpl_con AS (
                    SELECT tt.relname AS tbl_name,
                           tc.conname AS tmpl_name,
                           tc.contype AS con_type,
                           pg_get_constraintdef(tc.oid) AS con_def,
                           row_number() OVER (
                               PARTITION BY tt.relname, tc.contype, pg_get_constraintdef(tc.oid)
                               ORDER BY tc.conname
                           ) AS rn
                    FROM pg_constraint tc
                    JOIN pg_class tt ON tt.oid = tc.conrelid
                    JOIN pg_namespace tn ON tn.oid = tt.relnamespace
                    WHERE tn.nspname = '{template}'
                      AND tt.relname = ANY({chunk})
                      AND tc.contype IN ('p', 'u', 'x')
                )
                SELECT c.tbl_name, c.clone_name, t.tmpl_name
                FROM clone_con c
                JOIN tmpl_con t
                  ON t.tbl_name = c.tbl_name
                 AND t.con_type = c.con_type
                 AND t.con_def = c.con_def
                 AND t.rn = c.rn
                WHERE c.clone_name <> t.tmpl_name
                ) AS paired_con
            LOOP
                EXECUTE format(
                    'ALTER TABLE %I.%I RENAME CONSTRAINT %I TO %I',
                    '{schema}', r.tbl_name, r.clone_name, r.tmpl_name
                );
            END LOOP;
        END
        $do$;
        "#
    )
}

/// Phase 1c's sequence creation for the template sequences that **no** column
/// default references.
///
/// The per-chunk statement creates every sequence a chunk's columns default
/// from. Two sequences in the baseline are bound to no column at all
/// (`to_device_stream_id_seq`, `sliding_sync_pos_seq`), and the template may
/// reference them from a function or view whose unqualified `nextval` must
/// resolve inside the clone. They belong to no chunk, so they are created
/// exactly once here, deterministically, rather than being duplicated into
/// every chunk or skipped.
///
/// Membership is computed from the catalog — a template sequence with no
/// `pg_attrdef` -> `pg_depend` edge to it — which is the exact complement of the
/// per-chunk loop, so no sequence is created twice and none is missed.
pub(crate) fn clone_unowned_sequences_statement(schema: &str, template: &str) -> String {
    format!(
        r#"
        DO $do$
        DECLARE
            r RECORD;
        BEGIN
            FOR r IN
                SELECT c.relname AS seq_rel,
                       COALESCE(ps.seqtypid::regtype::text, 'bigint') AS seq_type
                FROM pg_class c
                JOIN pg_namespace n ON n.oid = c.relnamespace
                -- Same substitution as phase 1c: `pg_sequence` by `seqrelid`.
                LEFT JOIN pg_sequence ps ON ps.seqrelid = c.oid
                WHERE n.nspname = '{template}' AND c.relkind = 'S'
                  AND NOT EXISTS (
                      SELECT 1
                      FROM pg_depend d
                      JOIN pg_attrdef ad ON d.classid = 'pg_attrdef'::regclass AND d.objid = ad.oid
                      JOIN pg_class t ON t.oid = ad.adrelid
                      JOIN pg_namespace tn ON tn.oid = t.relnamespace
                      WHERE d.refobjid = c.oid AND tn.nspname = '{template}'
                  )
                ORDER BY c.relname
            LOOP
                EXECUTE format(
                    'CREATE SEQUENCE IF NOT EXISTS %I.%I AS %s',
                    '{schema}', r.seq_rel, r.seq_type
                );
            END LOOP;
        END
        $do$;
        "#
    )
}

/// `ARRAY['a', 'b', …]` for a chunk of catalog table names.
///
/// The names come from `pg_tables`, so they are real identifiers, but they are
/// embedded as *string literals* here (not `%I`-quoted identifiers) because the
/// chunk is consumed by `tablename = ANY(...)`. Embedded single quotes are
/// doubled rather than assumed away.
pub(crate) fn table_array_literal(tables: &[String]) -> String {
    let names = tables.iter().map(|name| format!("'{}'", escape_sql_literal(name))).collect::<Vec<_>>().join(", ");
    format!("ARRAY[{names}]")
}

/// Quote a value for a single-quoted SQL literal by doubling embedded quotes.
pub(crate) fn escape_sql_literal(value: &str) -> String {
    value.replace('\'', "''")
}
