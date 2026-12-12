//! Applies the embedded migrations to the database named by
//! `CATALOG_TEST_DATABASE_URL`, connecting as the database owner.
//!
//! CI sets the variable, and the test fails there without it; elsewhere it is
//! skipped with a message. After
//! it passes the database holds the full schema, ready for
//! `tests/sql/seed.sql` and `tests/sql/invariants.sql`.

use sqlx::{Connection, PgConnection};

#[tokio::test]
async fn migrations_apply_and_are_idempotent() {
    let Ok(url) = std::env::var("CATALOG_TEST_DATABASE_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CATALOG_TEST_DATABASE_URL must be set in CI"
        );
        eprintln!("skipped: CATALOG_TEST_DATABASE_URL is not set");
        return;
    };
    let mut conn = PgConnection::connect(&url).await.expect("connect");

    catalog_store::MIGRATOR
        .run(&mut conn)
        .await
        .expect("first run");
    catalog_store::MIGRATOR
        .run(&mut conn)
        .await
        .expect("second run is a no-op");

    let schemas: Vec<String> = sqlx::query_scalar(
        "select nspname::text from pg_namespace where nspname in ('api', 'authz', 'catalog') order by 1",
    )
    .fetch_all(&mut conn)
    .await
    .expect("list schemas");
    assert_eq!(schemas, ["api", "authz", "catalog"]);
}
