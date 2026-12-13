//! PostgreSQL access: viewer-scoped transactions over the api schema, ingestion, and the user-filtered change stream.
//!
//! The schema itself lives in the workspace's `migrations/` folder and is
//! embedded here, so the server can apply it at start-up or on demand.
//!
//! # Reading
//!
//! Every read on behalf of a user goes through a [`ViewerTx`], and the only
//! way to get one is [`Store::read`], which takes a [`Viewer`]. The
//! transaction starts by switching to the API role and setting
//! `catalog.viewer`, both with `set local` semantics, so they end with the
//! transaction and a pooled connection never carries one request's viewer
//! into the next.
//!
//! # Writing
//!
//! Feeders write through a [`SourceTx`], from [`Store::write_as`]: the
//! ingest role, one source, and runs checked to belong to that source.
//!
//! [`Viewer`]: catalog_core::Viewer

mod error;
mod read;
mod store;
mod write;

use std::sync::LazyLock;

use sqlx::migrate::Migrator;

pub use read::{
    ContextResource, Freshness, Link, OwnershipPath, PathStep, Resource, ResourceContext, ViewerTx,
};
pub use store::{Store, StoreConfig};
pub use write::{Cursor, Observation, Retraction, RunId, RunMode, RunStatus, RunSummary, SourceTx};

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
