//! The read path against the seeded database: viewer scoping, visibility,
//! redaction, and that a pooled connection never keeps a viewer.

use std::time::Duration;

use catalog_core::{Error, Kind, Ref, SourceId, Viewer};
use catalog_store::{Store, StoreConfig};
use sqlx::{Connection, PgPool};

fn config() -> StoreConfig {
    StoreConfig::new(SourceId::new("entra-id").unwrap())
}

fn r(s: &str) -> Ref {
    Ref::parse(s).unwrap()
}

fn viewer(user: &str) -> Viewer {
    Viewer::new(r(&format!("user:{user}"))).unwrap()
}

async fn store(pool: &PgPool) -> Store {
    Store::from_pool(pool.clone(), config())
        .await
        .expect("store")
}

/// What a fresh owner connection looks like: no viewer, the owner's own role,
/// no statement timeout.
async fn assert_connection_is_clean(pool: &PgPool) {
    let (user, viewer, timeout): (String, Option<String>, String) = sqlx::query_as(
        "select current_user::text, nullif(current_setting('catalog.viewer', true), ''),
                current_setting('statement_timeout')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(user, "catalog", "the role switch outlived the transaction");
    assert_eq!(viewer, None, "the viewer outlived the transaction");
    assert_eq!(
        timeout, "0",
        "the statement timeout outlived the transaction"
    );
}

#[tokio::test]
async fn viewer_does_not_outlive_its_transaction() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    // One connection, so every step below reuses the same one.
    let pool = db.pool(1).await;
    let store = store(&pool).await;

    let mut tx = store.read(&viewer("carol")).await.unwrap();
    tx.get(&r("component:checkout-service"))
        .await
        .unwrap()
        .expect("visible");
    tx.finish().await.unwrap();
    assert_connection_is_clean(&pool).await;

    // Dropped without finishing, as on an early return or a panic.
    let mut tx = store.read(&viewer("alice")).await.unwrap();
    tx.get(&r("component:checkout-service")).await.unwrap();
    drop(tx);
    assert_connection_is_clean(&pool).await;

    // Dropped after a failed statement.
    let mut tx = store.read(&viewer("alice")).await.unwrap();
    assert!(tx.context(&[], 9, 10).await.is_err());
    drop(tx);
    assert_connection_is_clean(&pool).await;
}

#[tokio::test]
async fn redacts_sensitive_properties_and_hides_owner_only_kinds() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(2).await;
    let store = store(&pool).await;
    let mut tx = store.read(&viewer("carol")).await.unwrap();

    let checkout = tx
        .get(&r("component:checkout-service"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checkout.reference.kind(), "component");
    assert!(!checkout.sensitive_visible);
    assert_eq!(checkout.redacted, ["oncallRota", "monthlyCost"]);
    for hidden in ["oncallRota", "monthlyCost"] {
        assert!(!checkout.properties.contains_key(hidden));
        assert!(!checkout.provenance.contains_key(hidden));
    }
    assert!(checkout.owners.contains(&r("team:payments")));
    assert!(!checkout.freshness.is_empty(), "github reported it");

    let db_instance = r("aws_rds_instance:prod-4711/checkout-db");
    assert_eq!(tx.get(&db_instance).await.unwrap(), None);
    assert_eq!(tx.who_owns(&db_instance).await.unwrap(), None);
    tx.finish().await.unwrap();

    // Alice is in Payments: she sees both, in full.
    let mut tx = store.read(&viewer("alice")).await.unwrap();
    let checkout = tx
        .get(&r("component:checkout-service"))
        .await
        .unwrap()
        .unwrap();
    assert!(checkout.sensitive_visible);
    assert!(checkout.redacted.is_empty());
    assert!(tx.get(&db_instance).await.unwrap().is_some());
}

#[tokio::test]
async fn unknown_viewers_see_nothing() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let mut tx = store.read(&viewer("nobody")).await.unwrap();
    assert_eq!(
        tx.get(&r("component:checkout-service")).await.unwrap(),
        None
    );
    assert!(tx.search("checkout", None, 20).await.unwrap().is_empty());
}

#[tokio::test]
async fn token_subjects_map_to_users() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;

    let carol = store.viewer_for_subject("8e3f…c33").await.unwrap();
    assert_eq!(carol, viewer("carol"));
    assert!(matches!(
        store.viewer_for_subject("no-such-subject").await,
        Err(Error::PermissionDenied(_))
    ));
    assert_connection_is_clean(&pool).await;

    // Subjects are per identity source: the same id from another source is
    // not a login.
    let other = Store::from_pool(
        pool.clone(),
        StoreConfig::new(SourceId::new("github").unwrap()),
    )
    .await
    .unwrap();
    assert!(other.viewer_for_subject("8e3f…c33").await.is_err());
}

#[tokio::test]
async fn search_filters_by_visibility_and_kind() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let mut tx = store.read(&viewer("carol")).await.unwrap();

    let found = tx.search("checkout", None, 20).await.unwrap();
    let refs: Vec<&str> = found.iter().map(|r| r.reference.as_str()).collect();
    assert!(refs.contains(&"component:checkout-service"), "{refs:?}");
    assert!(!refs.iter().any(|r| r.starts_with("aws_")), "{refs:?}");

    let components = tx
        .search("checkout", Some(&Kind::new("component").unwrap()), 20)
        .await
        .unwrap();
    assert!(components.iter().all(|r| r.reference.kind() == "component"));

    assert!(matches!(
        tx.search("checkout", None, 0).await,
        Err(Error::InvalidArgument(_))
    ));
}

#[tokio::test]
async fn ownership_paths_run_from_the_resource_to_the_owner() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let mut tx = store.read(&viewer("alice")).await.unwrap();

    let asked = r("aws_rds_instance:prod-4711/checkout-db");
    let paths = tx.who_owns(&asked).await.unwrap().expect("visible");
    assert!(!paths.is_empty());
    for p in &paths {
        let first = p.steps.first().unwrap();
        let last = p.steps.last().unwrap();
        assert_eq!(first.reference.as_ref(), Some(&asked));
        assert_eq!(first.via, None);
        assert_eq!(last.reference.as_ref(), Some(&p.owner));
        assert!(p.steps[1..].iter().all(|s| s.via.is_some()));
    }
    assert!(paths.iter().any(|p| p.owner == r("team:payments")));
}

#[tokio::test]
async fn context_is_nearest_first_and_closed_over_links() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let mut tx = store.read(&viewer("alice")).await.unwrap();

    let focus = r("component:checkout-service");
    let hood = tx
        .context(std::slice::from_ref(&focus), 2, 60)
        .await
        .unwrap();
    assert_eq!(hood.resources[0].resource.reference, focus);
    assert_eq!(hood.resources[0].depth, 0);
    assert!(hood.resources.windows(2).all(|w| w[0].depth <= w[1].depth));
    let returned: Vec<&Ref> = hood
        .resources
        .iter()
        .map(|c| &c.resource.reference)
        .collect();
    assert!(!hood.links.is_empty());
    for l in &hood.links {
        assert!(
            returned.contains(&&l.from) && returned.contains(&&l.to),
            "{l:?}"
        );
    }

    let small = tx
        .context(std::slice::from_ref(&focus), 2, 2)
        .await
        .unwrap();
    assert_eq!(small.resources.len(), 2);
    assert!(small.truncated);

    let only_focus = tx
        .context(std::slice::from_ref(&focus), 0, 60)
        .await
        .unwrap();
    assert_eq!(only_focus.resources.len(), 1);
    tx.finish().await.unwrap();

    // Carol can't see the database instance, so focusing on it gives nothing.
    let mut tx = store.read(&viewer("carol")).await.unwrap();
    let hidden = tx
        .context(&[r("aws_rds_instance:prod-4711/checkout-db")], 2, 60)
        .await
        .unwrap();
    assert!(hidden.resources.is_empty() && hidden.links.is_empty());
}

#[tokio::test]
async fn statements_are_cut_off_at_the_timeout() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let mut cfg = config();
    cfg.statement_timeout = Duration::from_millis(200);
    let store = Store::from_pool(pool.clone(), cfg).await.unwrap();

    // Another session holds a lock every read must wait for, so the read
    // runs into the timeout instead of finishing.
    let mut locker = sqlx::PgConnection::connect_with(&db.owner).await.unwrap();
    sqlx::raw_sql("begin; lock table catalog.resource in access exclusive mode")
        .execute(&mut locker)
        .await
        .unwrap();

    let mut tx = store.read(&viewer("alice")).await.unwrap();
    let err = tx
        .get(&r("component:checkout-service"))
        .await
        .expect_err("the lock outlasts the timeout");
    assert!(matches!(err, Error::Unavailable(_)), "{err:?}");
    drop(tx);
    sqlx::raw_sql("rollback")
        .execute(&mut locker)
        .await
        .unwrap();
    assert_connection_is_clean(&pool).await;
}

#[tokio::test]
async fn refuses_an_api_role_the_login_cannot_assume() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let mut cfg = config();
    cfg.api_role = Some("no_such_role".into());
    assert!(Store::from_pool(pool.clone(), cfg).await.is_err());
    let mut cfg = config();
    cfg.api_role = Some("postgres".into());
    assert!(Store::from_pool(pool, cfg).await.is_err());
}
