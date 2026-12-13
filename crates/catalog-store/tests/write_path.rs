//! The write path against the seeded database: sources write only their
//! kinds, batches are all or nothing, runs belong to their source, and full
//! runs are held on a suspicious drop.

use catalog_core::{Error, Kind, Ref, SourceId, Viewer};
use catalog_store::{Observation, Retraction, RunMode, RunStatus, Store, StoreConfig};
use serde_json::json;
use sqlx::PgPool;

fn source(s: &str) -> SourceId {
    SourceId::new(s).unwrap()
}

fn r(s: &str) -> Ref {
    Ref::parse(s).unwrap()
}

fn component(id: &str) -> Observation {
    Observation::new(Kind::new("component").unwrap(), id)
}

/// The seed's three AWS resources, as the aws-prod-4711 feeder sees them.
fn aws(ids: &[&str]) -> Vec<Observation> {
    ids.iter()
        .map(|id| {
            let kind = if id.ends_with("-db") {
                "aws_rds_instance"
            } else {
                "aws_sqs_queue"
            };
            Observation::new(Kind::new(kind).unwrap(), format!("prod-4711/{id}"))
        })
        .collect()
}

async fn store(pool: &PgPool) -> Store {
    Store::from_pool(pool.clone(), StoreConfig::new(source("entra-id")))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_source_writes_and_people_read_it() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;

    let mut o = component("ranking-service");
    o.title = Some("Ranking Service".into());
    o.properties = json!({"tier": "tier-2", "language": "rust"})
        .as_object()
        .unwrap()
        .clone();
    o.links.insert("owner".into(), vec![r("team:search")]);
    let mut tx = store.write_as(&source("github")).await.unwrap();
    assert_eq!(tx.ingest(None, &[o]).await.unwrap(), 1);
    tx.commit().await.unwrap();

    let carol = Viewer::new(r("user:carol")).unwrap();
    let mut read = store.read(&carol).await.unwrap();
    let got = read
        .get(&r("component:ranking-service"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.title, "Ranking Service");
    assert_eq!(got.owners, [r("team:search")]);
    assert_eq!(got.provenance["language"], "github");
    assert!(got.freshness.contains_key("github"));
    read.finish().await.unwrap();

    // The role switch ended with the transaction.
    let user: String = sqlx::query_scalar("select current_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(user, "catalog");
}

#[tokio::test]
async fn sources_write_only_their_kinds() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let mut tx = store.write_as(&source("github")).await.unwrap();
    let err = tx
        .ingest(
            None,
            &[Observation::new(Kind::new("user").unwrap(), "mallory")],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::PermissionDenied(m) if m.starts_with("observation 0:")),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_batch_is_all_or_nothing() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;

    let good = component("first-of-two");
    let mut bad = component("second-of-two");
    bad.links.insert("owner".into(), vec![r("system:commerce")]); // owner must be a team
    let mut tx = store.write_as(&source("github")).await.unwrap();
    let err = tx.ingest(None, &[good, bad]).await.unwrap_err();
    assert!(
        matches!(&err, Error::InvalidArgument(m) if m.starts_with("observation 1:")),
        "{err:?}"
    );
    drop(tx);

    let frank = Viewer::new(r("user:frank")).unwrap(); // admin: sees everything
    let mut read = store.read(&frank).await.unwrap();
    assert_eq!(read.get(&r("component:first-of-two")).await.unwrap(), None);
}

#[tokio::test]
async fn runs_belong_to_the_source_that_started_them() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(2).await;
    let store = store(&pool).await;

    let mut tx = store.write_as(&source("aws-prod-4711")).await.unwrap();
    let run = tx.start_run(RunMode::Delta).await.unwrap();
    tx.commit().await.unwrap();

    // github can't write into it, finish it or fail it: to github it
    // doesn't exist.
    let mut tx = store.write_as(&source("github")).await.unwrap();
    assert!(matches!(
        tx.ingest(Some(run), &[component("x")]).await,
        Err(Error::NotFound(_))
    ));
    drop(tx);
    let mut tx = store.write_as(&source("github")).await.unwrap();
    assert!(matches!(tx.finish_run(run).await, Err(Error::NotFound(_))));
    drop(tx);
    let mut tx = store.write_as(&source("github")).await.unwrap();
    assert!(matches!(
        tx.fail_run(run, None).await,
        Err(Error::NotFound(_))
    ));
    drop(tx);

    // Its own source can.
    let mut tx = store.write_as(&source("aws-prod-4711")).await.unwrap();
    assert_eq!(
        tx.finish_run(run).await.unwrap().status,
        RunStatus::Completed
    );
    tx.commit().await.unwrap();

    // A finished run takes no more writes.
    let mut tx = store.write_as(&source("aws-prod-4711")).await.unwrap();
    let late = tx.ingest(Some(run), &aws(&["checkout-events"])).await;
    assert!(
        matches!(late, Err(Error::FailedPrecondition(_))),
        "{late:?}"
    );
}

#[tokio::test]
async fn a_full_run_that_sees_too_little_is_held() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let source = source("aws-prod-4711");

    // The seed's last full run saw 3 resources; this one sees 1.
    let mut tx = store.write_as(&source).await.unwrap();
    let run = tx.start_run(RunMode::Full).await.unwrap();
    tx.ingest(Some(run), &aws(&["checkout-events"]))
        .await
        .unwrap();
    assert_eq!(tx.finish_run(run).await.unwrap().status, RunStatus::Held);
    tx.commit().await.unwrap();

    // Seeing all three completes.
    let mut tx = store.write_as(&source).await.unwrap();
    let run = tx.start_run(RunMode::Full).await.unwrap();
    tx.ingest(
        Some(run),
        &aws(&["checkout-events", "checkout-db", "legacy-orders-dlq"]),
    )
    .await
    .unwrap();
    assert_eq!(
        tx.finish_run(run).await.unwrap().status,
        RunStatus::Completed
    );
    tx.commit().await.unwrap();

    // An abandoned run is failed and takes no more writes.
    let mut tx = store.write_as(&source).await.unwrap();
    let run = tx.start_run(RunMode::Full).await.unwrap();
    tx.fail_run(run, Some("listing timed out")).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.write_as(&source).await.unwrap();
    assert!(matches!(
        tx.finish_run(run).await,
        Err(Error::FailedPrecondition(_))
    ));
}

#[tokio::test]
async fn retracting_twice_is_harmless() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let repo = r("repository:github/acme/checkout-service");
    let mut tx = store.write_as(&source("github")).await.unwrap();
    let gone = Retraction {
        reference: repo,
        reason: Some("archived".into()),
        observed_at: None,
    };
    assert!(tx.retract(&gone).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx = store.write_as(&source("github")).await.unwrap();
    assert!(!tx.retract(&gone).await.unwrap());
}

#[tokio::test]
async fn a_second_full_run_is_refused_while_one_runs() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let mut tx = store.write_as(&source("github")).await.unwrap();
    tx.start_run(RunMode::Full).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.write_as(&source("github")).await.unwrap();
    let err = tx.start_run(RunMode::Full).await.unwrap_err();
    assert!(matches!(err, Error::AlreadyExists(_)), "{err:?}");
    drop(tx);
    // Delta runs, and other sources' full runs, are unaffected.
    let mut tx = store.write_as(&source("github")).await.unwrap();
    tx.start_run(RunMode::Delta).await.unwrap();
    drop(tx);
    let mut tx = store.write_as(&source("hris")).await.unwrap();
    tx.start_run(RunMode::Full).await.unwrap();
}

#[tokio::test]
async fn cursors_commit_with_the_batch_or_not_at_all() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let github = source("github");

    // A batch that fails takes its cursor update with it.
    let mut tx = store.write_as(&github).await.unwrap();
    tx.set_cursor("events", Some("41")).await.unwrap();
    assert!(
        tx.ingest(
            None,
            &[Observation::new(Kind::new("user").unwrap(), "mallory")]
        )
        .await
        .is_err()
    );
    drop(tx);
    let mut tx = store.write_as(&github).await.unwrap();
    assert!(tx.cursors().await.unwrap().is_empty());

    tx.ingest(None, &[component("from-an-event")])
        .await
        .unwrap();
    tx.set_cursor("events", Some("42")).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.write_as(&github).await.unwrap();
    let cursors = tx.cursors().await.unwrap();
    assert_eq!(cursors.len(), 1);
    assert_eq!(
        (cursors[0].stream.as_str(), cursors[0].value.as_str()),
        ("events", "42")
    );
    tx.set_cursor("events", None).await.unwrap();
    assert!(tx.cursors().await.unwrap().is_empty());

    // Invalid stream names are the feeder's mistake.
    let err = tx.set_cursor("Not Valid", Some("1")).await.unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");
}

#[tokio::test]
async fn late_writes_are_ignored() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let pool = db.pool(1).await;
    let store = store(&pool).await;
    let github = source("github");
    let now = chrono::Utc::now();
    let at = |secs: i64, lang: &str| {
        let mut o = component("cart-service");
        o.properties = json!({"language": lang}).as_object().unwrap().clone();
        o.observed_at = Some(now + chrono::Duration::seconds(secs));
        o
    };
    for o in [at(10, "rust"), at(5, "cobol")] {
        let mut tx = store.write_as(&github).await.unwrap();
        tx.ingest(None, &[o]).await.unwrap();
        tx.commit().await.unwrap();
    }
    let frank = Viewer::new(r("user:frank")).unwrap();
    let mut read = store.read(&frank).await.unwrap();
    let cart = read
        .get(&r("component:cart-service"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cart.properties["language"], "rust");
}
