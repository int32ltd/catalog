//! The identity provider's endpoints the sign-in flow uses: discovery, the
//! token endpoint (code exchange and refresh) and the end-session URL.

use std::time::Duration;

use serde::Deserialize;

use crate::BoxError;

/// What discovery says about the provider.
#[derive(Debug, Clone, Deserialize)]
pub struct Provider {
    /// Where the browser goes to sign in.
    pub authorization_endpoint: String,
    /// Where codes and refresh tokens are exchanged.
    pub token_endpoint: String,
    /// Where the browser goes to sign out, if the provider has one.
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
}

/// The provider's answer to a code exchange or refresh.
#[derive(Clone, Deserialize)]
pub struct Tokens {
    /// The access token: what the API verifies.
    pub access_token: String,
    /// For refreshing; a refresh may return a new one.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// The ID token; a refresh may leave it out.
    #[serde(default)]
    pub id_token: Option<String>,
    /// Seconds until the access token expires.
    #[serde(default)]
    pub expires_in: Option<u64>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

/// Why the provider didn't hand out tokens.
#[derive(Debug)]
pub enum TokenError {
    /// The grant was refused (bad code, revoked refresh token): sign in again.
    Refused(String),
    /// The provider couldn't be reached or failed.
    Unavailable(String),
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(m) => write!(f, "refused: {m}"),
            Self::Unavailable(m) => write!(f, "unavailable: {m}"),
        }
    }
}

/// The client side of the provider, for one confidential client.
#[derive(Debug, Clone)]
pub struct Client {
    pub(crate) provider: Provider,
    client_id: String,
    client_secret: String,
    http: reqwest::Client,
}

impl Client {
    /// Reads `issuer`'s discovery document.
    pub async fn discover(
        issuer: &str,
        client_id: String,
        client_secret: String,
    ) -> Result<Self, BoxError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let provider: Provider = http
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(Self {
            provider,
            client_id,
            client_secret,
            http,
        })
    }

    /// The client id.
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Exchanges an authorization code (with its PKCE verifier).
    pub async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<Tokens, TokenError> {
        self.token(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect_uri),
        ])
        .await
    }

    /// Uses a refresh token.
    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens, TokenError> {
        self.token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .await
    }

    async fn token(&self, form: &[(&str, &str)]) -> Result<Tokens, TokenError> {
        let resp = self
            .http
            .post(&self.provider.token_endpoint)
            .basic_auth(&self.client_id, Some(&self.client_secret))
            .form(form)
            .send()
            .await
            .map_err(|e| TokenError::Unavailable(e.to_string()))?;
        let status = resp.status();
        if status.is_client_error() {
            let body = resp.text().await.unwrap_or_default();
            let error = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| status.to_string());
            return Err(TokenError::Refused(error));
        }
        resp.error_for_status()
            .map_err(|e| TokenError::Unavailable(e.to_string()))?
            .json()
            .await
            .map_err(|e| TokenError::Unavailable(e.to_string()))
    }
}
