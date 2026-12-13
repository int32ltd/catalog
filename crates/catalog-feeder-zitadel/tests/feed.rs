//! The feeder end to end: a fake ZITADEL (users, grants and events in
//! memory) and the real catalog server over a seeded database. The full
//! scan writes users and groups; then a deactivation and a revoked grant
//! reach the catalog through the events poll alone.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use catalog_client::{Client, NoToken};
use catalog_feeder::{Feeder, Runtime};
use catalog_feeder_zitadel::{Zitadel, ZitadelSource};
use catalog_server::config::Config;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tonic::transport::Channel;

const HEADER: &str = "x-test-subject";

#[derive(Default)]
struct Fake {
    users: Vec<Value>,
    grants: Vec<Value>,
    events: Vec<Value>,
}

type Shared = Arc<Mutex<Fake>>;

fn person(id: &str, name: &str, state: &str) -> Value {
    json!({
        "userId": id, "state": state, "username": name.to_lowercase(),
        "preferredLoginName": format!("{}@dev.auth.dev.test", name.to_lowercase()),
        "details": {"resourceOwner": "org1"},
        "human": {"profile": {"displayName": name}, "email": {"email": format!("{}@dev.test", name.to_lowercase())}}
    })
}

fn grant(id: &str, user: &str, roles: &[&str]) -> Value {
    json!({
        "id": id, "state": "STATE_ACTIVE", "user": {"id": user},
        "project": {"id": "p9", "name": "Catalog"},
        "roles": roles.iter().map(|r| json!({"key": r})).collect::<Vec<_>>()
    })
}

fn event(kind: &str, id: &str) -> Value {
    json!({
        "aggregate": {"id": id, "type": {"type": kind}},
        "type": {"type": format!("{kind}.changed")},
        "creationDate": Utc::now().to_rfc3339(),
    })
}

/// Pages like ZITADEL: offset and limit in, totalResult out.
fn page(all: &[Value], body: &Value, key: &str) -> (Vec<Value>, usize) {
    let q = &body[key];
    let offset = q["offset"].as_u64().unwrap_or(0) as usize;
    let limit = q["limit"].as_u64().unwrap_or(100) as usize;
    (
        all.iter().skip(offset).take(limit).cloned().collect(),
        all.len(),
    )
}

async fn fake_zitadel(state: Shared) -> String {
    let app = Router::new()
        .route(
            "/v2/users",
            post(|State(s): State<Shared>, Json(body): Json<Value>| async move {
                let (result, total) = page(&s.lock().unwrap().users, &body, "query");
                Json(json!({"details": {"totalResult": total.to_string()}, "result": result}))
            }),
        )
        .route(
            "/zitadel.authorization.v2.AuthorizationService/ListAuthorizations",
            post(|State(s): State<Shared>, Json(body): Json<Value>| async move {
                let (result, total) = page(&s.lock().unwrap().grants, &body, "pagination");
                Json(json!({"pagination": {"totalResult": total.to_string()}, "authorizations": result}))
            }),
        )
        .route(
            "/admin/v1/events/_search",
            post(|State(s): State<Shared>, Json(body): Json<Value>| async move {
                let from = chrono::DateTime::parse_from_rfc3339(body["from"].as_str().unwrap()).unwrap();
                let events: Vec<Value> = s
                    .lock()
                    .unwrap()
                    .events
                    .iter()
                    .filter(|e| chrono::DateTime::parse_from_rfc3339(e["creationDate"].as_str().unwrap()).unwrap() >= from)
                    .cloned()
                    .collect();
                Json(json!({"events": events}))
            }),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn client(url: &str, subject: &str) -> Client<Channel> {
    for _ in 0..50 {
        if let Ok(c) = Client::connect(url.to_owned(), NoToken).await {
            return c.with_header(HEADER, subject).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("catalog did not start");
}

/// The members of a group, as Carol sees them.
async fn members(carol: &Client<Channel>, group: &str) -> Option<Vec<String>> {
    carol.get_resource(group).await.ok()?;
    let ctx = carol.context(&[group], Some(1), 0).await.ok()?;
    let mut m: Vec<String> = ctx
        .links
        .into_iter()
        .filter(|l| l.from == group && l.name == "members")
        .map(|l| l.to)
        .collect();
    m.sort();
    Some(m)
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..100 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
async fn scans_then_follows_events() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let owner_url = std::env::var("CATALOG_TEST_DATABASE_URL").unwrap();
    let (base, _) = owner_url.rsplit_once('/').unwrap();
    let database_url = format!("{base}/{}", db.name);
    let pool = db.pool(1).await;
    sqlx::query(
        r#"select catalog.define_source('{"identifier": "zitadel", "connector": "zitadel",
             "writes": {"kinds": ["user", "identity_group"],
                        "ownsProperties": {"user": ["email"], "identity_group": ["provider", "objectId"]}}}')"#,
    )
    .execute(&pool)
    .await
    .unwrap();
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
        "CATALOG_SOURCE_CLIENTS" => Some("zitadel-feeder=zitadel".into()),
        _ => None,
    })
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog_url = format!("http://{}", listener.local_addr().unwrap());
    let (stop_server, server_stopped) = oneshot::channel::<()>();
    tokio::spawn(catalog_server::serve(config, listener, async {
        let _ = server_stopped.await;
    }));

    let state: Shared = Arc::new(Mutex::new(Fake {
        users: vec![
            person("1", "Alice", "USER_STATE_ACTIVE"),
            person("2", "Bob", "USER_STATE_ACTIVE"),
        ],
        grants: vec![
            grant("g1", "1", &["admin", "reader"]),
            grant("g2", "2", &["admin"]),
        ],
        events: vec![],
    }));
    let zitadel_url = fake_zitadel(state.clone()).await;

    let feeder = Feeder::new(client(&catalog_url, "zitadel-feeder").await);
    let carol = client(&catalog_url, "carol-subject").await;
    let source = Arc::new(ZitadelSource::new(Zitadel::new(zitadel_url, NoToken)));
    let (stop, stopped) = oneshot::channel::<()>();
    let runtime = Runtime::new(feeder)
        .scan_every(Duration::from_secs(3600), source.clone())
        .first_scan_within(Duration::from_millis(50))
        .poll_every(Duration::from_millis(50), source);
    let running = tokio::spawn(runtime.run(async {
        let _ = stopped.await;
    }));

    // The scan: users, and groups with their members.
    eventually("the scan's groups", || async {
        members(&carol, "identity_group:p9:admin").await
            == Some(vec!["user:1".into(), "user:2".into()])
    })
    .await;
    let alice = carol.get_resource("user:1").await.unwrap();
    assert_eq!(alice.title, "Alice");
    assert_eq!(
        members(&carol, "identity_group:p9:reader").await,
        Some(vec!["user:1".into()])
    );

    // Bob is deactivated and Alice loses reader; only events say so.
    {
        let mut s = state.lock().unwrap();
        s.users[1] = person("2", "Bob", "USER_STATE_INACTIVE");
        s.grants[0] = grant("g1", "1", &["admin"]);
        s.events.push(event("user", "2"));
        s.events.push(event("usergrant", "g1"));
    }
    eventually("Bob's removal and the reader role's retraction", || async {
        carol.get_resource("user:2").await.is_err()
            && carol
                .get_resource("identity_group:p9:reader")
                .await
                .is_err()
    })
    .await;
    assert_eq!(
        members(&carol, "identity_group:p9:admin").await,
        Some(vec!["user:1".into()])
    );

    // Alice is deleted outright: the next event retracts her.
    {
        let mut s = state.lock().unwrap();
        s.users.remove(0);
        s.grants.clear();
        s.events.push(event("user", "1"));
    }
    eventually("Alice's retraction", || async {
        carol.get_resource("user:1").await.is_err()
    })
    .await;

    let _ = stop.send(());
    running.await.unwrap();
    let _ = stop_server.send(());
}
