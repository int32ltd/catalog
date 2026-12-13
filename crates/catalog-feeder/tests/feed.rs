//! A feeder against the real server and a seeded database: batched full
//! runs, held runs, errors that aren't retried, writes outside a run and
//! retractions. Auth is the trusted-header mode, with `github-feeder`
//! registered as the github source.

use std::time::Duration;

use catalog_client::{Client, NoToken};
use std::time::SystemTime;

use catalog_feeder::{
    ChangeSet, Feeder, FeederConfig, Observation, Retraction, RetryPolicy, RunStatus,
};
use catalog_server::config::Config;
use tokio::sync::oneshot;
use tonic::Code;
use tonic::transport::Channel;

const HEADER: &str = "x-test-subject";

struct Server {
    url: String,
    stop: Option<oneshot::Sender<()>>,
    _db: catalog_test_db::TestDb,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn server() -> Option<Server> {
    let db = catalog_test_db::seeded().await?;
    let owner_url = std::env::var("CATALOG_TEST_DATABASE_URL").unwrap();
    let (base, _) = owner_url.rsplit_once('/').unwrap();
    let database_url = format!("{base}/{}", db.name);
    let pool = db.pool(1).await;
    sqlx::query(
        "select catalog.ingest('entra-id', 'user', 'carol', p_external_id => 'carol-subject')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let config = Config::from_vars(|k| match k {
        "DATABASE_URL" => Some(database_url.clone()),
        "CATALOG_AUTH" => Some("trusted-header".into()),
        "CATALOG_TRUSTED_SUBJECT_HEADER" => Some(HEADER.into()),
        "CATALOG_SOURCE_CLIENTS" => Some("github-feeder=github, aws-feeder=aws-prod-4711".into()),
        _ => None,
    })
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(catalog_server::serve(config, listener, async {
        let _ = stopped.await;
    }));
    Some(Server {
        url,
        stop: Some(stop),
        _db: db,
    })
}

async fn client(server: &Server, subject: &str) -> Client<Channel> {
    // The server may still be starting: retry the connection briefly.
    for _ in 0..50 {
        if let Ok(c) = Client::connect(server.url.clone(), NoToken).await {
            return c.with_header(HEADER, subject).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("server did not start");
}

fn config(batch_size: usize) -> FeederConfig {
    FeederConfig {
        batch_size,
        retry: RetryPolicy {
            max_attempts: 3,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(20),
        },
    }
}

#[tokio::test]
async fn a_full_run_in_batches_replaces_what_the_source_reported() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await).with_config(config(2));
    let carol = client(&server, "carol-subject").await;

    let mut run = feeder.full_run().await.unwrap();
    for i in 0..5 {
        run.observe(
            Observation::new("component", format!("svc-{i}"))
                .title(format!("Service {i}"))
                .property("language", "rust")
                .property("tier", format!("tier-{i}"))
                .link("owner", ["team:search"]),
        )
        .await
        .unwrap();
    }
    assert_eq!(run.written(), 4, "two full batches sent, one buffered");
    let summary = run.finish().await.unwrap();
    assert_eq!((summary.written, summary.status), (5, RunStatus::Completed));

    let svc = carol.get_resource("component:svc-3").await.unwrap();
    assert_eq!(svc.title, "Service 3");
    assert_eq!(svc.owners, ["team:search"]);
    let props = catalog_client::json::from_struct(svc.properties.unwrap());
    assert_eq!(props["tier"], "tier-3");
    assert_eq!(props["language"], "rust");
    // github reported its components in full and the seed's weren't among
    // them: github no longer vouches for them.
    let checkout = carol
        .get_resource("component:checkout-service")
        .await
        .unwrap();
    assert!(checkout.freshness["github"].stale);
}

#[tokio::test]
async fn a_full_run_that_sees_too_little_is_held() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "aws-feeder").await);
    let mut run = feeder.full_run().await.unwrap();
    run.observe(Observation::new(
        "aws_sqs_queue",
        "prod-4711/checkout-events",
    ))
    .await
    .unwrap();
    assert_eq!(run.finish().await.unwrap().status, RunStatus::Held);
}

#[tokio::test]
async fn bad_data_fails_at_once_and_the_run_can_be_aborted() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await).with_config(config(10));
    let mut run = feeder.delta_run().await.unwrap();
    run.observe(Observation::new("component", "fine"))
        .await
        .unwrap();
    run.observe(Observation::new("user", "mallory"))
        .await
        .unwrap(); // buffered
    let err = run.flush().await.unwrap_err();
    assert_eq!(err.status().code(), Code::PermissionDenied);
    assert!(
        err.status().message().starts_with("observation 1:"),
        "{err}"
    );
    run.abort("github may not write users").await.unwrap();

    // A person can't feed.
    let person = Feeder::new(client(&server, "carol-subject").await);
    let err = person.delta_run().await.unwrap_err();
    assert_eq!(err.status().code(), Code::PermissionDenied);
}

#[tokio::test]
async fn webhooks_write_and_retract_outside_a_run() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await).with_config(config(2));
    let written = feeder
        .write((0..3).map(|i| Observation::new("repository", format!("github/acme/repo-{i}"))))
        .await
        .unwrap();
    assert_eq!(written, 3);
    assert!(
        feeder
            .retract(Retraction::new("repository:github/acme/repo-0").reason("deleted"))
            .await
            .unwrap()
    );
    assert!(
        !feeder
            .retract(Retraction::new("repository:github/acme/repo-0").reason("deleted"))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn events_resume_from_the_stored_cursor_and_late_ones_lose() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await).with_config(config(2));
    let carol = client(&server, "carol-subject").await;
    assert!(feeder.cursors().await.unwrap().is_empty());

    // Three changes in two batches; the cursor goes with the last.
    let read_at = SystemTime::now();
    let applied = feeder
        .apply(
            ChangeSet::new()
                .observe(Observation::new("component", "cart-service").property("language", "rust"))
                .observe(Observation::new("component", "from-a-webhook"))
                .retract(Retraction::new("repository:github/acme/checkout-service"))
                .cursor("events", "delivery-42"),
        )
        .await
        .unwrap();
    assert_eq!((applied.written, applied.retracted), (2, 1));
    assert_eq!(feeder.cursors().await.unwrap()["events"], "delivery-42");

    // A redelivered, older event for cart-service arrives late: ignored.
    feeder
        .write([Observation::new("component", "cart-service")
            .property("language", "cobol")
            .observed_at(read_at - Duration::from_secs(60))])
        .await
        .unwrap();
    let cart = carol.get_resource("component:cart-service").await.unwrap();
    let props = catalog_client::json::from_struct(cart.properties.unwrap());
    assert_eq!(props["language"], "rust");
}

#[tokio::test]
async fn replicas_share_one_full_run_and_learn_what_changed() {
    let Some(server) = server().await else { return };
    let a = Feeder::new(client(&server, "github-feeder").await);
    let b = Feeder::new(client(&server, "github-feeder").await);
    let mut run = a.full_run().await.unwrap();
    let err = b.full_run().await.unwrap_err();
    assert!(err.is_already_running(), "{err}");

    run.observe(Observation::new("component", "checkout-service").title("Checkout Service"))
        .await
        .unwrap();
    run.observe(Observation::new("component", "missed-by-webhooks"))
        .await
        .unwrap();
    let summary = run.finish().await.unwrap();
    assert_eq!((summary.resources_seen, summary.resources_changed), (2, 1));
    // The next scan can start.
    b.full_run().await.unwrap().abort("test").await.unwrap();
}
