//! Test databases: one migrated and seeded template, copied for each test.
//!
//! Needs two URLs, both set in CI:
//!
//! - `CATALOG_TEST_DATABASE_URL`: the database owner (not a superuser), as
//!   the server and migrations connect. Its database name is ignored here.
//! - `CATALOG_TEST_ADMIN_URL`: a role that may create databases, used only to
//!   create the template and the per-test copies.
//!
//! Without them a test is skipped, except in CI, where it fails.

#![allow(dead_code)]

use std::hash::{DefaultHasher, Hash, Hasher};
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{ConnectOptions, Connection, Executor, PgConnection};

const TEMPLATE: &str = "catalog_template";
const SEED: &str = include_str!("../../../../tests/sql/seed.sql");

/// A fresh copy of the seeded database, owned by the catalog owner role.
pub struct TestDb {
    /// Connection options for the owner, pointing at this copy.
    pub owner: PgConnectOptions,
    /// The copy's name.
    pub name: String,
}

impl TestDb {
    /// A pool of owner connections to this copy.
    pub async fn pool(&self, max: u32) -> PgPool {
        PgPoolOptions::new()
            .max_connections(max)
            .connect_with(self.owner.clone())
            .await
            .expect("connect to test database")
    }
}

/// Returns `None` (and prints why) when no test database is configured.
pub async fn seeded() -> Option<TestDb> {
    let (Ok(owner_url), Ok(admin_url)) = (
        std::env::var("CATALOG_TEST_DATABASE_URL"),
        std::env::var("CATALOG_TEST_ADMIN_URL"),
    ) else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CATALOG_TEST_DATABASE_URL and CATALOG_TEST_ADMIN_URL must be set in CI"
        );
        eprintln!("skipped: CATALOG_TEST_DATABASE_URL or CATALOG_TEST_ADMIN_URL is not set");
        return None;
    };
    let owner = PgConnectOptions::from_str(&owner_url).expect("owner URL");
    let owner_role = owner.get_username().to_owned();
    let mut admin = PgConnection::connect(&admin_url)
        .await
        .expect("admin connect");

    // Tests in one binary run in parallel: build the template once, under a lock.
    admin
        .execute("select pg_advisory_lock(hashtext('catalog_template'))")
        .await
        .expect("lock");
    ensure_template(&mut admin, &owner, &owner_role).await;
    admin
        .execute("select pg_advisory_unlock(hashtext('catalog_template'))")
        .await
        .expect("unlock");

    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        "catalog_test_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    exec(&mut admin, format!(r#"drop database if exists "{name}""#))
        .await
        .expect("drop old copy");
    exec(
        &mut admin,
        format!(r#"create database "{name}" template {TEMPLATE} owner "{owner_role}""#),
    )
    .await
    .expect("copy template");

    Some(TestDb {
        owner: owner.database(&name),
        name,
    })
}

/// Runs one dynamically built statement (names can't be bind parameters).
async fn exec(conn: &mut PgConnection, sql: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(conn)
        .await
        .map(|_| ())
}

/// Creates the template unless one built from the same migrations and seed exists.
async fn ensure_template(admin: &mut PgConnection, owner: &PgConnectOptions, owner_role: &str) {
    let mut hasher = DefaultHasher::new();
    for m in catalog_store::MIGRATOR.iter() {
        m.checksum.hash(&mut hasher);
    }
    SEED.hash(&mut hasher);
    let stamp = format!("{:x}", hasher.finish());

    let current: Option<String> = sqlx::query_scalar(
        "select shobj_description(oid, 'pg_database') from pg_database where datname = $1",
    )
    .bind(TEMPLATE)
    .fetch_optional(&mut *admin)
    .await
    .expect("read template stamp")
    .flatten();
    if current.as_deref() == Some(stamp.as_str()) {
        return;
    }

    exec(&mut *admin, format!("drop database if exists {TEMPLATE}"))
        .await
        .expect("drop stale template");
    exec(
        &mut *admin,
        format!(r#"create database {TEMPLATE} owner "{owner_role}""#),
    )
    .await
    .expect("create template");

    let mut conn = owner
        .clone()
        .database(TEMPLATE)
        .connect()
        .await
        .expect("connect to template as owner");
    catalog_store::MIGRATOR
        .run(&mut conn)
        .await
        .expect("migrate template");
    sqlx::raw_sql(SEED)
        .execute(&mut conn)
        .await
        .expect("seed template");
    conn.close().await.expect("close template connection");

    exec(
        &mut *admin,
        format!("comment on database {TEMPLATE} is '{stamp}'"),
    )
    .await
    .expect("stamp template");
}
