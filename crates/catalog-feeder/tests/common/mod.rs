//! A catalog server on a local port, over a seeded database, with
//! trusted-header auth: `github-feeder` and `aws-feeder` are sources,
//! `carol-subject` is Carol.

#![allow(dead_code)]

use std::time::Duration;

use catalog_client::{Client, NoToken};
use catalog_server::config::Config;
use tokio::sync::oneshot;
use tonic::transport::Channel;

pub const HEADER: &str = "x-test-subject";

pub struct Server {
    pub url: String,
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

pub async fn server() -> Option<Server> {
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

pub async fn client(server: &Server, subject: &str) -> Client<Channel> {
    // The server may still be starting: retry the connection briefly.
    for _ in 0..50 {
        if let Ok(c) = Client::connect(server.url.clone(), NoToken).await {
            return c.with_header(HEADER, subject).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("server did not start");
}
