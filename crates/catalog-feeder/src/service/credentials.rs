//! A feeder's ZITADEL service account, read from OpenBao.
//!
//! The client id and secret are read into memory at start-up and again
//! whenever ZITADEL refuses them, so rotating the secret is: write the new
//! one to OpenBao, then revoke the old one in ZITADEL. No restart, and the
//! secret is never in the environment, a file or a Kubernetes Secret.

use std::sync::Arc;

use crate::{ClientCredentials, TokenSource};
use catalog_openbao::OpenBao;
use tokio::sync::Mutex;
use tonic::Status;

/// Client credentials whose id and secret live in OpenBao.
pub struct OpenBaoCredentials {
    bao: Arc<OpenBao>,
    path: String,
    token_url: String,
    scope: String,
    current: Mutex<Option<Arc<ClientCredentials>>>,
}

impl std::fmt::Debug for OpenBaoCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenBaoCredentials")
            .field("path", &self.path)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl OpenBaoCredentials {
    /// Credentials from the KV secret at `path` (keys `client_id` and
    /// `client_secret`), exchanged at `token_url` for tokens with `scope`.
    pub fn new(
        bao: Arc<OpenBao>,
        path: impl Into<String>,
        token_url: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            bao,
            path: path.into(),
            token_url: token_url.into(),
            scope: scope.into(),
            current: Mutex::new(None),
        }
    }

    /// Reads the secret now, so a wrong path or policy fails at start-up.
    pub async fn load(&self) -> Result<(), Status> {
        let fresh = self.read().await?;
        *self.current.lock().await = Some(fresh);
        Ok(())
    }

    async fn read(&self) -> Result<Arc<ClientCredentials>, Status> {
        let s = self.bao.read(&self.path).await.map_err(|e| match e {
            catalog_openbao::Error::Unavailable(m) => Status::unavailable(m),
            e => Status::failed_precondition(e.to_string()),
        })?;
        let key = |k: &str| {
            s.get(k).map(|v| v.expose().to_owned()).ok_or_else(|| {
                Status::failed_precondition(format!("openbao {}: no key {k}", self.path))
            })
        };
        Ok(Arc::new(ClientCredentials::new(
            self.token_url.clone(),
            key("client_id")?,
            key("client_secret")?,
            Some(self.scope.clone()),
        )))
    }

    async fn credentials(&self, reload: bool) -> Result<Arc<ClientCredentials>, Status> {
        let mut current = self.current.lock().await;
        match current.as_ref() {
            Some(c) if !reload => Ok(c.clone()),
            _ => {
                let fresh = self.read().await?;
                *current = Some(fresh.clone());
                Ok(fresh)
            }
        }
    }
}

#[async_trait::async_trait]
impl TokenSource for OpenBaoCredentials {
    async fn token(&self) -> Result<Option<String>, Status> {
        match self.credentials(false).await?.token().await {
            Err(e) if e.code() == tonic::Code::Unauthenticated => {
                // Perhaps rotated: read OpenBao again and try once more.
                tracing::info!(
                    path = self.path,
                    "ZITADEL refused the client credentials; re-reading them"
                );
                self.credentials(true).await?.token().await
            }
            other => other,
        }
    }
}

/// The token endpoint from the issuer's OIDC discovery document.
pub async fn token_endpoint(issuer: &str) -> Result<String, Status> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let doc: serde_json::Value = reqwest::get(&url)
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| Status::unavailable(format!("{url}: {e}")))?
        .json()
        .await
        .map_err(|e| Status::unavailable(format!("{url}: {e}")))?;
    doc["token_endpoint"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Status::failed_precondition(format!("{url}: no token_endpoint")))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::json;

    use super::*;

    /// A fake OpenBao and token endpoint in one: the secret's current
    /// version, and which basic auth the token endpoint accepts.
    #[derive(Default)]
    struct Fake {
        stored: StdMutex<String>,
        accepted: StdMutex<String>,
        reads: StdMutex<u32>,
    }

    async fn serve(fake: Arc<Fake>) -> String {
        let app = Router::new()
            .route(
                "/v1/auth/kubernetes/login",
                post(|| async {
                    Json(json!({"auth": {"client_token": "t", "lease_duration": 600}}))
                }),
            )
            .route(
                "/v1/secret/data/catalog/feeders/zitadel",
                get(|State(f): State<Arc<Fake>>| async move {
                    *f.reads.lock().unwrap() += 1;
                    let secret = f.stored.lock().unwrap().clone();
                    Json(
                        json!({"data": {"data": {"client_id": "feeder", "client_secret": secret}}}),
                    )
                }),
            )
            .route(
                "/oauth/v2/token",
                post(|State(f): State<Arc<Fake>>, h: HeaderMap| async move {
                    // `accepted` is the expected basic auth value.
                    let auth = h["authorization"]
                        .to_str()
                        .unwrap()
                        .trim_start_matches("Basic ");
                    if auth == *f.accepted.lock().unwrap() {
                        (
                            StatusCode::OK,
                            Json(json!({"access_token": "ok", "expires_in": 3600})),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "invalid_client"})),
                        )
                    }
                }),
            )
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// `feeder:old` and `feeder:new`, base64.
    const OLD: &str = "ZmVlZGVyOm9sZA==";
    const NEW: &str = "ZmVlZGVyOm5ldw==";

    #[tokio::test]
    async fn a_rotated_secret_is_read_again_from_openbao() {
        let fake = Arc::new(Fake::default());
        *fake.stored.lock().unwrap() = "old".into();
        *fake.accepted.lock().unwrap() = OLD.into();
        let url = serve(fake.clone()).await;
        let jwt =
            std::env::temp_dir().join(format!("feeder-credentials-test-{}", std::process::id()));
        std::fs::write(&jwt, "sa-token").unwrap();
        let bao = Arc::new(OpenBao::kubernetes(&url, "catalog-feeder-zitadel").with_jwt_path(&jwt));
        let creds = OpenBaoCredentials::new(
            bao,
            "catalog/feeders/zitadel",
            format!("{url}/oauth/v2/token"),
            "openid",
        );
        creds.load().await.unwrap();
        assert_eq!(creds.token().await.unwrap().as_deref(), Some("ok"));

        // Rotation: the new secret is written to OpenBao and the old one
        // revoked. The next token request (here forced by dropping the
        // cached token) is refused, so OpenBao is read again.
        *fake.stored.lock().unwrap() = "new".into();
        *fake.accepted.lock().unwrap() = NEW.into();
        let reads = *fake.reads.lock().unwrap();
        *creds.current.lock().await = Some(Arc::new(ClientCredentials::new(
            format!("{url}/oauth/v2/token"),
            "feeder",
            "old",
            Some("openid".into()),
        )));
        assert_eq!(creds.token().await.unwrap().as_deref(), Some("ok"));
        assert_eq!(
            *fake.reads.lock().unwrap(),
            reads + 1,
            "OpenBao was read again"
        );

        // A secret neither OpenBao nor ZITADEL agree on stays an error.
        *fake.accepted.lock().unwrap() = "something else".into();
        *creds.current.lock().await = None;
        let err = creds.token().await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
        let _ = std::fs::remove_file(jwt);
    }
}
