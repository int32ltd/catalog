//! PostgreSQL access: viewer-scoped transactions over the api schema, ingestion, and the user-filtered change stream.
//!
//! The schema itself lives in the workspace's `migrations/` folder and is
//! embedded here, so the server can apply it at start-up or on demand.

use std::sync::LazyLock;

use sqlx::migrate::Migrator;

/// Where sqlx records applied migrations, schema-qualified.
///
/// Unqualified, the table would follow `search_path`, whose default starts
/// with `"$user"`. When the owner role is called `catalog` (as it is for an app
/// named `catalog` on the local environment), the schema created by the second
/// migration would capture it, and the next run would start from an empty
/// table and try to re-apply everything.
pub const MIGRATIONS_TABLE: &str = "public._sqlx_migrations";

/// The catalog schema's migrations, embedded at build time.
///
/// Run them as the database owner. The owner must be able to `SET ROLE` to
/// `<owner>_api`, `<owner>_ingest`, `<owner>_consumer` and `<owner>_auditor`,
/// which must already exist (the first migration checks this).
pub static MIGRATOR: LazyLock<Migrator> = LazyLock::new(|| {
    let mut migrator = sqlx::migrate!("../../migrations");
    migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
    migrator
});
