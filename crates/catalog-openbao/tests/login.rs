//! Against a fake OpenBao: login with the projected token, KV v2 reads,
//! re-login when the token is revoked, and clear errors for denied paths.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use catalog_openbao::{Error, OpenBao};
use serde_json::{Value, json};

#[derive(Default)]
struct Fake {
    logins: AtomicU32,
}

async fn fake() -> (String, Arc<Fake>) {
    let state = Arc::new(Fake::default());
    let app = Router::new()
        .route(
            "/v1/auth/kubernetes/login",
            post(|State(s): State<Arc<Fake>>, Json(body): Json<Value>| async move {
                if body["role"] != "catalog" || body["jwt"] != "sa-token" {
                    return (StatusCode::FORBIDDEN, Json(json!({"errors": ["permission denied"]})));
                }
                let n = s.logins.fetch_add(1, Ordering::SeqCst) + 1;
                (StatusCode::OK, Json(json!({"auth": {"client_token": format!("t{n}"), "lease_duration": 600}})))
            }),
        )
        .route(
            "/v1/secret/data/{*path}",
            get(|Path(path): Path<String>, h: HeaderMap| async move {
                let token = h.get("x-vault-token").and_then(|v| v.to_str().ok()).unwrap_or("");
                // Token t1 is "revoked" for this path: the client must log in again.
                if path == "revoked" && token == "t1" {
                    return (StatusCode::FORBIDDEN, Json(json!({"errors": ["permission denied"]})));
                }
                match path.as_str() {
                    "postgres/apps/catalog" | "revoked" => (
                        StatusCode::OK,
                        Json(json!({"data": {"data": {"uri": "postgres://catalog:pw@db/catalog", "port": 5432}}})),
                    ),
                    "other/app" => (StatusCode::FORBIDDEN, Json(json!({"errors": ["permission denied"]}))),
                    _ => (StatusCode::NOT_FOUND, Json(json!({"errors": []}))),
                }
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, state)
}

fn jwt_file(contents: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openbao-test-{}-{}",
        std::process::id(),
        contents.len()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("token");
    std::fs::write(&path, contents).unwrap();
    path
}

#[tokio::test]
async fn logs_in_once_and_reads_kv2() {
    let (url, state) = fake().await;
    let bao = OpenBao::kubernetes(&url, "catalog").with_jwt_path(jwt_file("sa-token\n"));
    let db = bao.read("postgres/apps/catalog").await.unwrap();
    assert_eq!(db["uri"].expose(), "postgres://catalog:pw@db/catalog");
    assert_eq!(db["port"].expose(), "5432");
    bao.read("/postgres/apps/catalog/").await.unwrap();
    assert_eq!(
        state.logins.load(Ordering::SeqCst),
        1,
        "the token is reused"
    );
    assert!(
        !format!("{db:?}").contains("pw"),
        "values are redacted in Debug"
    );
}

#[tokio::test]
async fn a_revoked_token_means_one_more_login() {
    let (url, state) = fake().await;
    let bao = OpenBao::kubernetes(&url, "catalog").with_jwt_path(jwt_file("sa-token"));
    bao.read("revoked").await.unwrap();
    assert_eq!(state.logins.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn denials_and_missing_paths_are_told_apart() {
    let (url, _) = fake().await;
    let bao = OpenBao::kubernetes(&url, "catalog").with_jwt_path(jwt_file("sa-token"));
    assert!(matches!(bao.read("other/app").await, Err(Error::Denied(_))));
    assert!(matches!(
        bao.read("nothing/here").await,
        Err(Error::NotFound(_))
    ));

    let wrong_role = OpenBao::kubernetes(&url, "intruder").with_jwt_path(jwt_file("sa-token"));
    let err = wrong_role.read("postgres/apps/catalog").await.unwrap_err();
    assert!(
        matches!(&err, Error::Denied(m) if m.contains("intruder")),
        "{err}"
    );

    let no_token = OpenBao::kubernetes(&url, "catalog").with_jwt_path("/nonexistent/token");
    assert!(matches!(
        no_token.read("postgres/apps/catalog").await,
        Err(Error::Other(_))
    ));
}
