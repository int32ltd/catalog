//! Settings from a fake OpenBao: the names they replace, what an empty path
//! skips, and that a missing optional secret is fine but a denied one isn't.

use std::collections::HashMap;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

async fn fake_openbao(with_settings: bool) -> String {
    let app = Router::new()
        .route(
            "/v1/auth/kubernetes/login",
            post(|| async { Json(json!({"auth": {"client_token": "t", "lease_duration": 600}})) }),
        )
        .route(
            "/v1/secret/data/{*path}",
            get(move |Path(path): Path<String>| async move {
                match path.as_str() {
                    "postgres/apps/catalog" => (
                        StatusCode::OK,
                        Json(json!({"data": {"data": {"uri": "postgres://catalog:pw@db/catalog"}}})),
                    ),
                    "zitadel/apps/catalog" => (
                        StatusCode::OK,
                        Json(json!({"data": {"data": {
                            "issuer": "https://auth.dev.test", "project_id": "p1", "client_id": "c1",
                            "client_secret": ""}}})),
                    ),
                    "catalog/server" if with_settings => (
                        StatusCode::OK,
                        Json(json!({"data": {"data": {"source_clients": "u1=zitadel"}}})),
                    ),
                    "forbidden" => (StatusCode::FORBIDDEN, Json(json!({"errors": ["permission denied"]}))),
                    _ => (StatusCode::NOT_FOUND, Json(json!({"errors": []}))),
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn jwt() -> String {
    let path = std::env::temp_dir().join(format!("catalog-server-openbao-{}", std::process::id()));
    std::fs::write(&path, "sa-token").unwrap();
    path.to_string_lossy().into_owned()
}

async fn settings(env: &[(&str, String)]) -> Result<HashMap<String, String>, String> {
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    catalog_server::secrets::from_openbao(|k| env.get(k).cloned())
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn nothing_is_read_without_an_address() {
    assert!(settings(&[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn reads_the_database_oidc_and_feeder_settings() {
    let url = fake_openbao(true).await;
    let s = settings(&[
        ("CATALOG_OPENBAO_ADDR", url),
        ("CATALOG_OPENBAO_JWT_PATH", jwt()),
    ])
    .await
    .unwrap();
    assert_eq!(s["DATABASE_URL"], "postgres://catalog:pw@db/catalog");
    assert_eq!(s["CATALOG_JWT_ISSUER"], "https://auth.dev.test");
    assert_eq!(s["CATALOG_JWT_AUDIENCES"], "p1,c1");
    assert_eq!(s["CATALOG_SOURCE_CLIENTS"], "u1=zitadel");

    // And they make a configuration.
    let config = catalog_server::config::Config::from_vars(|k| s.get(k).cloned()).unwrap();
    assert!(
        !format!("{config:?}").contains("pw"),
        "Debug hides the database URL"
    );
}

#[tokio::test]
async fn settings_are_optional_and_paths_can_be_skipped() {
    let url = fake_openbao(false).await;
    let s = settings(&[
        ("CATALOG_OPENBAO_ADDR", url),
        ("CATALOG_OPENBAO_JWT_PATH", jwt()),
        ("CATALOG_OPENBAO_OIDC_PATH", String::new()),
    ])
    .await
    .unwrap();
    assert!(s.contains_key("DATABASE_URL"));
    assert!(!s.contains_key("CATALOG_JWT_ISSUER"));
    assert!(!s.contains_key("CATALOG_SOURCE_CLIENTS"));
}

#[tokio::test]
async fn a_denied_or_missing_required_secret_stops_start_up() {
    let url = fake_openbao(false).await;
    let err = settings(&[
        ("CATALOG_OPENBAO_ADDR", url.clone()),
        ("CATALOG_OPENBAO_JWT_PATH", jwt()),
        ("CATALOG_OPENBAO_DATABASE_PATH", "forbidden".into()),
    ])
    .await
    .unwrap_err();
    assert!(err.contains("denied"), "{err}");
    let err = settings(&[
        ("CATALOG_OPENBAO_ADDR", url),
        ("CATALOG_OPENBAO_JWT_PATH", jwt()),
        (
            "CATALOG_OPENBAO_DATABASE_PATH",
            "postgres/apps/other".into(),
        ),
    ])
    .await
    .unwrap_err();
    assert!(err.contains("no secret"), "{err}");
}
