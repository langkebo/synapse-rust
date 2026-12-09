//! Phase 2 of a template clone: the objects `CREATE TABLE ... LIKE` cannot copy.
//!
//! Functions, views, triggers, foreign keys and indexes are replayed from the
//! template into the clone. Kept apart from the orchestration in
//! `test_isolation.rs` because it is one large SQL builder with no logic of
//! its own outside the statement text.

/// Phase 2 of the clone: every non-table object, once all tables exist and hold
/// their copied rows.
///
/// This must be its own final statement (not part of a chunk): foreign keys can
/// reference a table from any chunk, and materialized views must be populated
/// *after* the base tables' rows were copied, or they would be permanently
/// stale at 0 rows.
///
/// The `search_path` matters for *correctness* because views, materialized views
/// and FK constraint definitions are **parsed and OID-bound at creation time**:
/// their definitions are replayed with the template qualifier stripped, so
/// `search_path` must already name the clone or the unqualified references bind
/// to the template (or, when the template lacks them, to `public`). PL/pgSQL
/// bodies are the opposite case — they resolve unqualified names at
/// **execution** time through the calling session's `search_path` — and every
/// caller's session path starts with the clone, so the clone's functions read
/// and write the clone's tables. (The baseline's six functions are all
/// PL/pgSQL; a `LANGUAGE sql` body *is* parsed at creation time and would depend
/// on this switch as well.) The caller's tail (everything after the clone) is
/// preserved rather than replaced with a literal `public`, so a caller path such
/// as `<clone>, public, extensions` keeps its `extensions` entry. Rebuilding it
/// here is safe precisely because all clone statements run on one connection
/// (see [`clone_schema_from_template`]).
pub(super) fn clone_phase2_statement(schema: &str, template: &str) -> String {
    format!(
        r#"
        DO $do$
        DECLARE
            r RECORD;
            idx RECORD;
            def TEXT;
            rest TEXT;
        BEGIN
            -- Phase 2: non-table objects must bind to the clone, not the template.
            -- Rebuild the path as the clone followed by the caller's remaining
            -- entries. The documented precondition only guarantees the caller's
            -- path *begins* with the clone, so hard-coding `public` here would
            -- silently drop e.g. an `extensions` entry. `current_schemas(false)`
            -- yields the effective path (existing schemas only) and, with the
            -- clone filtered out, leaves the caller's tail intact. This also
            -- covers callers that never set a path (fresh session: `"$user",
            -- public`), which still end up with `<clone>, public`.
            SELECT string_agg(quote_ident(s), ', ') INTO rest
            FROM unnest(current_schemas(false)) AS s
            WHERE s <> '{schema}';
            IF rest IS NULL THEN
                EXECUTE format('SET search_path TO %I', '{schema}');
            ELSE
                EXECUTE format('SET search_path TO %I, %s', '{schema}', rest);
            END IF;

            -- Functions. `pg_get_functiondef` renders the name template-qualified;
            -- strip the qualifier so it is created inside the clone.
            --
            -- Extension members are excluded (`deptype = 'e'`). PostgreSQL
            -- extensions are DATABASE-scoped, so a clone schema cannot own its
            -- own copy — replaying `pg_get_functiondef` for e.g. pgcrypto's
            -- `digest()` emits `LANGUAGE c`, which a non-superuser role is
            -- refused with `permission denied for language c`; every
            -- pooled-schema test then silently skipped. Extension functions
            -- stay reachable from the clone because `public` is on its
            -- search_path (`<clone>, public`) and `pin_public_extensions`
            -- keeps every baseline extension pinned there.
            FOR r IN
                SELECT p.proname AS name,
                       pg_get_function_identity_arguments(p.oid) AS args,
                       pg_get_functiondef(p.oid) AS def
                FROM pg_proc p
                JOIN pg_namespace n ON n.oid = p.pronamespace
                WHERE n.nspname = '{template}' AND p.prokind = 'f'
                  AND NOT EXISTS (
                      SELECT 1 FROM pg_depend d
                      WHERE d.objid = p.oid
                        AND d.classid = 'pg_proc'::regclass
                        AND d.deptype = 'e'
                  )
            LOOP
                def := replace(r.def, '{template}.', '');
                def := replace(def, '"{template}".', '');
                EXECUTE def;
            END LOOP;

            -- Views / materialized views. `depth` counts an object's transitive
            -- dependencies (the recursion walks *below* an object), so the
            -- deepest objects are the leaves and must be created first:
            -- descending depth. Ascending created a view before the view or
            -- materialized view it reads, which bound the stripped,
            -- unqualified reference to `public` (or failed with `relation ...
            -- does not exist` when `public` lacked it). Measured on the real
            -- v11 template: `public_room_directory` (depth 0) reads
            -- `rooms_summaries_mv` (depth 1), and ascending left all 13 of its
            -- references pointing at `public.rooms_summaries_mv`.
            FOR r IN
                WITH RECURSIVE deps AS (
                    SELECT c.oid, 0 AS depth
                    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                    WHERE n.nspname = '{template}' AND c.relkind IN ('v','m')
                    UNION ALL
                    SELECT d.refobjid, deps.depth + 1
                    FROM deps
                    JOIN pg_rewrite w ON w.ev_class = deps.oid
                    JOIN pg_depend d ON d.objid = w.oid AND d.refobjid <> deps.oid
                    JOIN pg_class rc ON rc.oid = d.refobjid
                    WHERE rc.relkind IN ('v','m')
                )
                SELECT c.relname AS name,
                       c.relkind AS kind,
                       pg_get_viewdef(c.oid) AS def,
                       max(deps.depth) AS depth
                FROM deps
                JOIN pg_class c ON c.oid = deps.oid
                GROUP BY c.relname, c.relkind, c.oid
                ORDER BY max(deps.depth) DESC, c.relname
            LOOP
                -- `pg_get_viewdef` renders referenced tables template-qualified
                -- (`FROM test_isolation_template_x.workers`). Left as-is the clone's
                -- views would read the *template's* rows, so strip the qualifier
                -- and let `search_path` (now the clone) resolve them. Without the
                -- strip the DDL is also rejected: `42601 syntax error at end of input`.
                def := replace(r.def, '{template}.', '');
                def := replace(def, '"{template}".', '');
                IF r.kind = 'm' THEN
                    EXECUTE format('CREATE MATERIALIZED VIEW %I.%I AS %s', '{schema}', r.name, def);
                    -- D-80（第二处）：物化视图上的索引此前**根本没被搬运** ——
                    -- `LIKE ... INCLUDING ALL` 只处理表，phase 1d/1e 也只在表上工作，
                    -- 于是克隆出来的 matview 一个索引都没有（模板/`public` 上有 6 个：
                    -- `idx_rooms_summaries_mv_*` ×4、`idx_public_room_directory_*` ×2）。
                    -- `validate_clone` 加了索引名比对后立刻失败，遂在此逐个重建。
                    -- `pg_get_indexdef` 返回完整 DDL 且带模板限定名，去掉限定名后
                    -- 由 `search_path`（此刻已是克隆）解析到克隆的 matview；索引名保持
                    -- 模板的名字（与 phase 1d 的"尾巴重建"手法不同，这里直接复用整条 DDL）。
                    FOR idx IN
                        SELECT ci.relname AS idx_name,
                               replace(
                                   replace(pg_get_indexdef(i.indexrelid), '{template}.', ''),
                                   '"{template}".', ''
                               ) AS idx_def
                        FROM pg_index i
                        JOIN pg_class ci ON ci.oid = i.indexrelid
                        JOIN pg_class t ON t.oid = i.indrelid
                        JOIN pg_namespace tn ON tn.oid = t.relnamespace
                        WHERE tn.nspname = '{template}' AND t.relname = r.name
                        ORDER BY ci.relname
                    LOOP
                        EXECUTE idx.idx_def;
                    END LOOP;
                ELSE
                    EXECUTE format('CREATE VIEW %I.%I AS %s', '{schema}', r.name, def);
                END IF;
            END LOOP;

            -- Foreign keys. `LIKE ... INCLUDING ALL` copies PRIMARY KEY /
            -- UNIQUE / CHECK but NOT FOREIGN KEYs (measured: 0/127 carried
            -- over), so replay them. The existence test is computed in the
            -- query and returned as a column, so the `IF` has one simple
            -- condition; a duplicate means the FK is already present, which is
            -- the desired end state. This loop spans every chunk's tables, which
            -- is why it cannot live in a chunk statement.
            --
            -- 只重放父外键：分区被引用表上的外键带 `conparentid <> 0` 的
            -- 分区子克隆，而克隆里没有分区关系，重放它们只会得到指向空
            -- `_pN` 表的外键（见 `clone_does_not_replay_partition_child_foreign_keys`）。
            -- `validate_clone` 的外键计数用同一个谓词，两边必须同步。
            FOR r IN
                SELECT fkrel.relname AS tbl,
                       con.conname AS name,
                       replace(pg_get_constraintdef(con.oid), format('%I.', tn.nspname), '') AS def,
                       EXISTS (
                           SELECT 1
                           FROM pg_constraint cc
                           JOIN pg_namespace cn ON cn.oid = cc.connamespace
                           JOIN pg_class crel ON crel.oid = cc.conrelid
                           WHERE cc.contype = 'f'
                             AND cc.conname = con.conname
                             AND cn.nspname = '{schema}'
                             AND crel.relname = fkrel.relname
                       ) AS already_cloned
                FROM pg_constraint con
                JOIN pg_namespace tn ON tn.oid = con.connamespace
                JOIN pg_class fkrel ON fkrel.oid = con.conrelid
                WHERE con.contype = 'f' AND con.conparentid = 0 AND tn.nspname = '{template}'
            LOOP
                IF NOT r.already_cloned THEN
                    EXECUTE format('ALTER TABLE %I.%I ADD CONSTRAINT %I %s',
                                   '{schema}', r.tbl, r.name, r.def);
                END IF;
            END LOOP;

            -- Triggers. Both the `ON` table and the executed function must be
            -- re-pointed at the clone: `pg_get_triggerdef` renders the function
            -- template-qualified (`EXECUTE FUNCTION {template}.f()`), and
            -- leaving that in place gives every clone a real dependency on the
            -- template schema. `ensure_template_schema` drops an incomplete
            -- template with `CASCADE`, which would then cascade into every
            -- clone's triggers. Runtime row routing kept working anyway because
            -- the PL/pgSQL body resolves unqualified names via the session
            -- `search_path`, which is why the dependency was easy to miss.
            FOR r IN
                SELECT c.relname AS tbl, t.tgname AS name, pg_get_triggerdef(t.oid) AS def
                FROM pg_trigger t
                JOIN pg_class c ON c.oid = t.tgrelid
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = '{template}' AND NOT t.tgisinternal
            LOOP
                def := replace(r.def, ' ON {template}.', ' ON {schema}.');
                def := replace(def, ' ON "{template}".', ' ON "{schema}".');
                def := replace(def, 'EXECUTE FUNCTION {template}.', 'EXECUTE FUNCTION {schema}.');
                def := replace(def, 'EXECUTE FUNCTION "{template}".', 'EXECUTE FUNCTION "{schema}".');
                EXECUTE def;
            END LOOP;
        END
        $do$;
        "#
    )
}
