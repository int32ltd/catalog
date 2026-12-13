//! The runtime against the real server: webhooks are verified and applied
//! before the answer, and an expired cursor turns into a full scan that sets
//! a new one, which the poller then continues from.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use aws_lc_rs::hmac;
use catalog_feeder::webhook::Delivery;
use catalog_feeder::{
    ChangeSet, FeedError, Feeder, HmacSha256, Observation, Poll, Poller, Retraction, Run, Runtime,
    Scanner, WebhookHandler,
};
use common::{client, server};
use serde::Deserialize;
use tokio::sync::oneshot;

const SECRET: &[u8] = b"webhook-test-secret";

/// A made-up payload: `{"component": "x"}`, or with `"deleted": true`.
#[derive(Deserialize)]
struct Event {
    component: String,
    #[serde(default)]
    deleted: bool,
}

struct Components;

#[async_trait::async_trait]
impl WebhookHandler for Components {
    async fn handle(&self, d: Delivery) -> Result<ChangeSet, FeedError> {
        let e: Event = d.json()?;
        let r = format!("component:{}", e.component);
        Ok(if e.deleted {
            ChangeSet::new().retract(Retraction::new(r).reason("deleted upstream"))
        } else {
            ChangeSet::new().observe(Observation::new("component", e.component))
        })
    }
}

fn signed(body: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, SECRET);
    format!(
        "sha256={}",
        hex::encode(hmac::sign(&key, body.as_bytes()).as_ref())
    )
}

#[tokio::test]
async fn webhooks_are_verified_and_applied_before_the_answer() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await);
    let carol = client(&server, "carol-subject").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/webhook", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel::<()>();
    let runtime = Runtime::new(feeder).webhooks(listener, HmacSha256::github(SECRET), Components);
    let handle = tokio::spawn(runtime.run(async {
        let _ = stopped.await;
    }));

    let http = reqwest::Client::new();
    let post = |body: &'static str, sig: Option<String>| {
        let mut req = http.post(&url).body(body);
        if let Some(sig) = sig {
            req = req.header("x-hub-signature-256", sig);
        }
        req.send()
    };

    let created = r#"{"component": "hooked"}"#;
    assert_eq!(post(created, None).await.unwrap().status(), 401);
    assert_eq!(
        post(created, Some(signed("other body")))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        post(created, Some(signed(created))).await.unwrap().status(),
        204
    );
    // Committed before the answer: readable at once.
    assert!(carol.get_resource("component:hooked").await.is_ok());

    let deleted = r#"{"component": "hooked", "deleted": true}"#;
    assert_eq!(
        post(deleted, Some(signed(deleted))).await.unwrap().status(),
        204
    );
    assert!(carol.get_resource("component:hooked").await.is_err());

    // Authentic but not understood: 400, so it shows in the source's
    // delivery log instead of being retried.
    let garbage = "not json";
    assert_eq!(
        post(garbage, Some(signed(garbage))).await.unwrap().status(),
        400
    );
    // A kind github may not write: the catalog refuses, the source is told.
    let _ = stop.send(());
    handle.await.unwrap();
}

/// A source with one change stream. Without a cursor it can't poll; the
/// full scan lists one component and yields cursor "1"; polling from "1"
/// finds one more component and moves to "2".
struct Source {
    scans: AtomicU32,
}

#[async_trait::async_trait]
impl Scanner for Source {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        self.scans.fetch_add(1, Ordering::SeqCst);
        run.observe(Observation::new("component", "scanned"))
            .await?;
        Ok(vec![("events".into(), "1".into())])
    }
}

#[async_trait::async_trait]
impl Poller for Source {
    fn stream(&self) -> &str {
        "events"
    }

    async fn poll(&self, cursor: Option<String>) -> Result<Poll, FeedError> {
        Ok(match cursor.as_deref() {
            None => Poll::CursorExpired,
            Some("1") => Poll::Changes(
                ChangeSet::new()
                    .observe(Observation::new("component", "polled"))
                    .cursor("events", "2"),
            ),
            Some(_) => Poll::Changes(ChangeSet::new()),
        })
    }
}

#[tokio::test]
async fn an_expired_cursor_triggers_a_scan_and_polling_continues_from_it() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await);
    let carol = client(&server, "carol-subject").await;
    let source = Arc::new(Source {
        scans: AtomicU32::new(0),
    });

    let (stop, stopped) = oneshot::channel::<()>();
    let runtime = Runtime::new(feeder.clone())
        // Long enough that only the expired cursor can trigger the scan.
        .scan_every(Duration::from_secs(3600), source.clone())
        .first_scan_within(Duration::from_secs(3600))
        .poll_every(Duration::from_millis(50), source.clone());
    let handle = tokio::spawn(runtime.run(async {
        let _ = stopped.await;
    }));

    let mut cursor = None;
    for _ in 0..100 {
        cursor = feeder.cursors().await.unwrap().remove("events");
        if cursor.as_deref() == Some("2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = stop.send(());
    handle.await.unwrap();

    assert_eq!(cursor.as_deref(), Some("2"));
    assert_eq!(source.scans.load(Ordering::SeqCst), 1);
    assert!(carol.get_resource("component:scanned").await.is_ok());
    assert!(carol.get_resource("component:polled").await.is_ok());
}

/// A scanner that never sets the poller's cursor.
struct Forgetful {
    scans: AtomicU32,
}

#[async_trait::async_trait]
impl Scanner for Forgetful {
    async fn scan(&self, _run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        self.scans.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
}

#[async_trait::async_trait]
impl Poller for Forgetful {
    fn stream(&self) -> &str {
        "events"
    }

    async fn poll(&self, _cursor: Option<String>) -> Result<Poll, FeedError> {
        Ok(Poll::CursorExpired)
    }
}

#[tokio::test]
async fn a_scan_that_sets_no_cursor_is_not_repeated() {
    let Some(server) = server().await else { return };
    let feeder = Feeder::new(client(&server, "github-feeder").await);
    let source = Arc::new(Forgetful {
        scans: AtomicU32::new(0),
    });
    let (stop, stopped) = oneshot::channel::<()>();
    let runtime = Runtime::new(feeder)
        .scan_every(Duration::from_secs(3600), source.clone())
        .first_scan_within(Duration::from_secs(3600))
        .poll_every(Duration::from_millis(20), source.clone());
    let handle = tokio::spawn(runtime.run(async {
        let _ = stopped.await;
    }));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let _ = stop.send(());
    handle.await.unwrap();
    assert_eq!(source.scans.load(Ordering::SeqCst), 1);
}
