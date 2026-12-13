//! Where a client's bearer tokens come from.

use tonic::Status;

/// Supplies the bearer token sent with each call. Called before every call,
/// so implementations should cache.
#[async_trait::async_trait]
pub trait TokenSource: Send + Sync + 'static {
    /// The token, or `None` to send no `authorization` header. An error
    /// fails the call; use `UNAVAILABLE` for problems worth retrying.
    async fn token(&self) -> Result<Option<String>, Status>;
}

/// No credentials: for servers that trust a gateway-set header, and tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoToken;

#[async_trait::async_trait]
impl TokenSource for NoToken {
    async fn token(&self) -> Result<Option<String>, Status> {
        Ok(None)
    }
}

/// The same token every time, such as one passed on a command line.
#[derive(Clone)]
pub struct StaticToken(pub String);

impl std::fmt::Debug for StaticToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StaticToken(…)")
    }
}

#[async_trait::async_trait]
impl TokenSource for StaticToken {
    async fn token(&self) -> Result<Option<String>, Status> {
        Ok(Some(self.0.clone()))
    }
}

#[cfg(feature = "transport")]
pub use credentials::ClientCredentials;

#[cfg(feature = "transport")]
mod credentials {
    use std::time::{Duration, Instant};

    use serde::Deserialize;
    use tokio::sync::Mutex;
    use tonic::Status;

    use super::TokenSource;

    /// Renew this long before the token expires.
    const EARLY: Duration = Duration::from_secs(60);

    /// OAuth 2.0 client credentials: how a feeder gets its tokens. The token
    /// is cached and renewed a minute before it expires.
    pub struct ClientCredentials {
        token_url: String,
        client_id: String,
        client_secret: String,
        scope: Option<String>,
        http: reqwest::Client,
        cached: Mutex<Option<(String, Instant)>>,
    }

    impl std::fmt::Debug for ClientCredentials {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("ClientCredentials")
                .field("token_url", &self.token_url)
                .field("client_id", &self.client_id)
                .finish_non_exhaustive()
        }
    }

    #[derive(Deserialize)]
    struct TokenResponse {
        access_token: String,
        #[serde(default)]
        expires_in: Option<u64>,
    }

    #[derive(Deserialize)]
    struct Discovery {
        token_endpoint: String,
    }

    impl ClientCredentials {
        /// Client credentials against `token_url`. `scope` is what the
        /// provider needs to put the catalog in the token's audience; for
        /// ZITADEL, `openid urn:zitadel:iam:org:project:id:<project id>:aud`.
        pub fn new(
            token_url: impl Into<String>,
            client_id: impl Into<String>,
            client_secret: impl Into<String>,
            scope: Option<String>,
        ) -> Self {
            Self {
                token_url: token_url.into(),
                client_id: client_id.into(),
                client_secret: client_secret.into(),
                scope,
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .expect("HTTP client"),
                cached: Mutex::new(None),
            }
        }

        /// Like [`new`](Self::new), finding the token URL from the issuer's
        /// OIDC discovery document.
        pub async fn discover(
            issuer: &str,
            client_id: impl Into<String>,
            client_secret: impl Into<String>,
            scope: Option<String>,
        ) -> Result<Self, Status> {
            let url = format!(
                "{}/.well-known/openid-configuration",
                issuer.trim_end_matches('/')
            );
            let d: Discovery = reqwest::get(&url)
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| Status::unavailable(format!("{url}: {e}")))?
                .json()
                .await
                .map_err(|e| Status::unavailable(format!("{url}: {e}")))?;
            Ok(Self::new(d.token_endpoint, client_id, client_secret, scope))
        }

        async fn fetch(&self) -> Result<(String, Instant), Status> {
            let mut form = vec![("grant_type", "client_credentials")];
            if let Some(s) = &self.scope {
                form.push(("scope", s));
            }
            let resp = self
                .http
                .post(&self.token_url)
                .basic_auth(&self.client_id, Some(&self.client_secret))
                .form(&form)
                .send()
                .await
                .map_err(|e| Status::unavailable(format!("token endpoint: {e}")))?;
            let status = resp.status();
            if status.is_client_error() {
                // Bad credentials or scope: retrying won't help.
                return Err(Status::unauthenticated(format!(
                    "token endpoint refused the client credentials ({status})"
                )));
            }
            let t: TokenResponse = resp
                .error_for_status()
                .map_err(|e| Status::unavailable(format!("token endpoint: {e}")))?
                .json()
                .await
                .map_err(|e| Status::unavailable(format!("token endpoint: {e}")))?;
            let lifetime = Duration::from_secs(t.expires_in.unwrap_or(300));
            Ok((t.access_token, Instant::now() + lifetime))
        }
    }

    #[async_trait::async_trait]
    impl TokenSource for ClientCredentials {
        async fn token(&self) -> Result<Option<String>, Status> {
            let mut cached = self.cached.lock().await;
            if let Some((token, expires)) = cached.as_ref()
                && Instant::now() + EARLY < *expires
            {
                return Ok(Some(token.clone()));
            }
            let (token, expires) = self.fetch().await?;
            *cached = Some((token.clone(), expires));
            Ok(Some(token))
        }
    }
}
