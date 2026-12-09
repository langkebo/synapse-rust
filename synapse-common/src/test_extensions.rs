//! Where test fixtures install PostgreSQL extensions.
//!
//! An extension is database-scoped, so it cannot belong to a disposable test
//! schema. [`pin_public_extensions`] is the single place a fixture asks for the
//! baseline extensions, and it installs them where every clone can resolve them.

use sqlx::PgPool;

/// Extensions that must be installed in `public`, never in a template schema.
///
/// PostgreSQL extensions are **database-scoped**, not schema-scoped: a database
/// holds at most one `pgcrypto`, living in exactly one schema. A clone schema
/// therefore *cannot* own its own copy — `CREATE EXTENSION` inside a clone is a
/// no-op once the extension exists anywhere, and `ALTER EXTENSION ... SET SCHEMA`
/// would move the single instance *out of* the template, breaking it for every
/// other clone.
///
/// Clones must instead resolve extension functions through `search_path`, which
/// is `<clone>, public` for every pooled and isolated schema. So any extension
/// the baseline creates has to be pinned to `public`.
///
/// Leaving one in the template schema breaks things two ways:
///   * the clone's function replay used to treat it as ordinary functions and
///     emit `CREATE ... LANGUAGE c` for its C functions. A non-superuser role is
///     refused with `permission denied for language c`, so every pooled-schema
///     test silently skipped instead of running;
///   * the functions would be unreachable from the clone's `search_path`.
///
/// `pgcrypto` is the one that regressed (its C functions ended up in the
/// template); `pg_trgm` had an explicit pin already. Keep both here so the
/// invariant has a single definition.
pub const PUBLIC_EXTENSIONS: &[&str] = &["pgcrypto", "pg_trgm"];

/// Pin [`PUBLIC_EXTENSIONS`] into `public`. Idempotent.
///
/// Failure is reported rather than swallowed: `ALTER EXTENSION ... SET SCHEMA`
/// requires ownership of the extension's **member objects**, not just the
/// extension. A database whose extensions were originally installed by a
/// different (typically superuser) role therefore cannot be repaired by the
/// unprivileged test role — measured here: `must be owner of function digest`
/// while the extension itself is owned by the test role. Historically this
/// failure was hidden by a bare `let _ =`, which is how pgcrypto ended up
/// pinned inside a template schema without anyone noticing.
///
/// Nothing in the baseline or in Rust calls a pgcrypto function by name
/// (`gen_random_uuid()` is a `pg_catalog` built-in since PG13; the only
/// `digest` in the tree is `sha2::Sha256::digest`), and the clone's inventory
/// check ignores extension members, so an unrelocatable extension is currently
/// harmless. The durable fix is for the baseline to say
/// `CREATE EXTENSION ... SCHEMA public` so a fresh template is correct by
/// construction; until then this warning is the visible signal.
pub async fn pin_public_extensions(pool: &PgPool) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    for extension in PUBLIC_EXTENSIONS {
        // `IF NOT EXISTS` is a no-op when the extension already exists in ANY
        // schema, so the `ALTER` is what actually relocates it.
        let created =
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE EXTENSION IF NOT EXISTS {extension} SCHEMA public")))
                .execute(pool)
                .await;
        let moved = sqlx::query(sqlx::AssertSqlSafe(format!("ALTER EXTENSION {extension} SET SCHEMA public")))
            .execute(pool)
            .await;
        if let Err(error) = created {
            tracing::debug!("extension {extension} not pinned: {error}");
        }
        if let Err(error) = moved {
            WARNED.call_once(|| {
                tracing::warn!(
                    extension,
                    error = %error,
                    "cannot relocate extension into `public` (needs member ownership); clones will \
                     not see its functions by name. Fix the baseline to create it with \
                     `SCHEMA public` and rebuild the template."
                );
            });
        }
    }
}
