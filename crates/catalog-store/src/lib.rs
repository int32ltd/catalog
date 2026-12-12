//! PostgreSQL access: viewer-scoped transactions over the api schema, ingestion, and the user-filtered change stream.
//!
//! The schema itself lives in the workspace's `migrations/` folder and is
//! embedded here, so the server can apply it at start-up or on demand.

/// The catalog schema's migrations, embedded at build time.
///
/// Run them as the database owner. The owner must be able to `SET ROLE` to
/// `<owner>_api`, `<owner>_ingest`, `<owner>_consumer` and `<owner>_auditor`,
/// which must already exist (the first migration checks this).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
