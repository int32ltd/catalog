//! Bearer tokens verified against the identity provider's JSON Web Key Set.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use catalog_core::{Error, Principal};
use http::HeaderMap;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use tokio::sync::{Mutex, RwLock};

use crate::{Authenticator, SourceClients};

/// Signature algorithms accepted. Symmetric (`HS*`) algorithms are never
/// accepted: the server would have to hold the signing secret.
const ALLOWED: &[Algorithm] = &[
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Where tokens come from and who they are for.
#[derive(Debug, Clone)]
pub struct JwtConfig {
    /// The `iss` every token must carry, for example `https://auth.dev.test`.
    pub issuer: String,
    /// Accepted `aud` values; a token must name at least one.
    pub audiences: Vec<String>,
    /// The key set URL. `None` reads `jwks_uri` from the issuer's
    /// `/.well-known/openid-configuration`.
    pub jwks_url: Option<String>,
    /// Subjects that are feeders rather than people.
    pub sources: SourceClients,
    /// Clock skew allowed on `exp` and `nbf`.
    pub leeway: Duration,
    /// How long fetched keys are used before fetching again.
    pub keys_ttl: Duration,
    /// Least time between fetches triggered by an unknown key id, so a flood
    /// of tokens with made-up key ids can't turn into a flood of fetches.
    pub min_refresh_interval: Duration,
}

impl JwtConfig {
    /// Defaults: discovery, 60 s leeway, keys kept 10 minutes, at most one
    /// unknown-key refresh every 30 seconds.
    pub fn new(issuer: impl Into<String>, audiences: Vec<String>) -> Self {
        Self {
            issuer: issuer.into(),
            audiences,
            jwks_url: None,
            sources: SourceClients::none(),
            leeway: Duration::from_secs(60),
            keys_ttl: Duration::from_secs(600),
            min_refresh_interval: Duration::from_secs(30),
        }
    }
}

#[derive(Default)]
struct Keys {
    by_id: HashMap<String, (DecodingKey, Option<Algorithm>)>,
    fetched_at: Option<Instant>,
}

/// Verifies `Authorization: Bearer <jwt>`: signature against the provider's
/// published keys, `iss`, `aud`, `exp` and `nbf`.
pub struct JwtAuthenticator {
    config: JwtConfig,
    http: reqwest::Client,
    keys: RwLock<Keys>,
    /// Serialises fetches; also remembers the discovered key set URL.
    fetch: Mutex<Option<String>>,
}

impl std::fmt::Debug for JwtAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtAuthenticator")
            .field("issuer", &self.config.issuer)
            .field("audiences", &self.config.audiences)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    azp: Option<String>,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

impl JwtAuthenticator {
    /// Builds the authenticator with its own HTTP client. Keys are fetched
    /// on first use.
    pub fn new(config: JwtConfig) -> Result<Self, Error> {
        if config.audiences.is_empty() {
            return Err(Error::invalid("at least one accepted audience is required"));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| Error::Internal(format!("HTTP client: {e}")))?;
        let jwks_url = config.jwks_url.clone();
        Ok(Self {
            config,
            http,
            keys: RwLock::default(),
            fetch: Mutex::new(jwks_url),
        })
    }

    /// Fetches the key set now, so a misconfiguration shows at start-up
    /// rather than on the first request.
    pub async fn prefetch(&self) -> Result<usize, Error> {
        self.refresh(None).await?;
        Ok(self.keys.read().await.by_id.len())
    }

    async fn key(&self, kid: &str) -> Result<(DecodingKey, Option<Algorithm>), Error> {
        {
            let keys = self.keys.read().await;
            let fresh = keys
                .fetched_at
                .is_some_and(|t| t.elapsed() < self.config.keys_ttl);
            if let (true, Some(k)) = (fresh, keys.by_id.get(kid)) {
                return Ok(k.clone());
            }
        }
        match self.refresh(Some(kid)).await {
            Ok(()) => {}
            // Keep serving with the keys we have if the provider is briefly
            // unreachable; fail only when the key is unknown.
            Err(e) => {
                if let Some(k) = self.keys.read().await.by_id.get(kid) {
                    tracing::warn!(error = %e, "using cached signing keys: refresh failed");
                    return Ok(k.clone());
                }
                return Err(e);
            }
        }
        self.keys
            .read()
            .await
            .by_id
            .get(kid)
            .cloned()
            .ok_or_else(|| Error::Unauthenticated("token signed with an unknown key".into()))
    }

    /// Fetches the key set unless another caller just did. With `kid`, a
    /// fetch is skipped if that key arrived meanwhile.
    async fn refresh(&self, kid: Option<&str>) -> Result<(), Error> {
        let mut url = self.fetch.lock().await;
        {
            let keys = self.keys.read().await;
            if let Some(t) = keys.fetched_at {
                let have_it = kid.is_some_and(|k| keys.by_id.contains_key(k));
                let fresh = t.elapsed() < self.config.keys_ttl;
                if (have_it && fresh)
                    || (kid.is_some() && t.elapsed() < self.config.min_refresh_interval)
                {
                    return Ok(());
                }
            }
        }
        let jwks_url = match url.as_ref() {
            Some(u) => u.clone(),
            None => {
                let u = self.discover().await?;
                *url = Some(u.clone());
                u
            }
        };
        let set: JwkSet = self.get_json(&jwks_url).await?;
        let mut by_id = HashMap::new();
        for jwk in &set.keys {
            let Some(id) = jwk.common.key_id.clone() else {
                continue;
            };
            match DecodingKey::from_jwk(jwk) {
                Ok(key) => {
                    let alg = jwk
                        .common
                        .key_algorithm
                        .and_then(|a| a.to_string().parse::<Algorithm>().ok());
                    by_id.insert(id, (key, alg));
                }
                Err(e) => tracing::debug!(kid = %id, error = %e, "skipping unusable JWK"),
            }
        }
        tracing::debug!(keys = by_id.len(), "fetched signing keys");
        *self.keys.write().await = Keys {
            by_id,
            fetched_at: Some(Instant::now()),
        };
        Ok(())
    }

    async fn discover(&self) -> Result<String, Error> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.config.issuer.trim_end_matches('/')
        );
        let d: Discovery = self.get_json(&url).await?;
        if d.issuer != self.config.issuer {
            return Err(Error::Internal(format!(
                "discovery at {url} names issuer {:?}, expected {:?}",
                d.issuer, self.config.issuer
            )));
        }
        Ok(d.jwks_uri)
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, url: &str) -> Result<T, Error> {
        let unavailable = |e: reqwest::Error| Error::Unavailable(format!("{url}: {e}"));
        self.http
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(unavailable)?
            .json()
            .await
            .map_err(unavailable)
    }
}

fn bearer(headers: &HeaderMap) -> Result<&str, Error> {
    let value = headers
        .get(http::header::AUTHORIZATION)
        .ok_or_else(|| Error::Unauthenticated("missing bearer token".into()))?
        .to_str()
        .map_err(|_| Error::Unauthenticated("malformed authorization header".into()))?;
    match value.split_once(' ') {
        Some((scheme, token))
            if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() =>
        {
            Ok(token.trim())
        }
        _ => Err(Error::Unauthenticated("expected a bearer token".into())),
    }
}

fn rejected(e: jsonwebtoken::errors::Error) -> Error {
    Error::Unauthenticated(format!("invalid token: {e}"))
}

impl JwtAuthenticator {
    /// Verifies a JWT's signature, `iss`, `exp`, `nbf` and that `aud` names
    /// one of `audiences`, and returns its claims.
    async fn verify<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        audiences: &[String],
    ) -> Result<T, Error> {
        let header = jsonwebtoken::decode_header(token).map_err(rejected)?;
        if !ALLOWED.contains(&header.alg) {
            return Err(Error::Unauthenticated(format!(
                "signature algorithm {:?} is not accepted",
                header.alg
            )));
        }
        let kid = header
            .kid
            .as_deref()
            .ok_or_else(|| Error::Unauthenticated("token has no key id".into()))?;
        let (key, key_alg) = self.key(kid).await?;
        if key_alg.is_some_and(|a| a != header.alg) {
            return Err(Error::Unauthenticated(
                "token algorithm does not match its key".into(),
            ));
        }

        let mut v = Validation::new(header.alg);
        v.set_issuer(&[&self.config.issuer]);
        v.set_audience(audiences);
        v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        v.leeway = self.config.leeway.as_secs();
        v.validate_nbf = true;
        Ok(jsonwebtoken::decode::<T>(token, &key, &v)
            .map_err(rejected)?
            .claims)
    }

    /// Verifies an OpenID Connect ID token issued to `client_id`: signature,
    /// issuer, audience, expiry. The caller checks the nonce.
    pub async fn verify_id_token(&self, token: &str, client_id: &str) -> Result<IdToken, Error> {
        let claims: IdToken = self.verify(token, &[client_id.to_owned()]).await?;
        if claims.sub.is_empty() {
            return Err(Error::Unauthenticated(
                "ID token has an empty subject".into(),
            ));
        }
        Ok(claims)
    }
}

/// The claims of a verified ID token that sign-in uses.
#[derive(Debug, Clone, Deserialize)]
pub struct IdToken {
    /// The user: the same subject as their access tokens.
    pub sub: String,
    /// Echo of the nonce sent with the authorization request.
    #[serde(default)]
    pub nonce: Option<String>,
    /// Display name, when the provider includes it.
    #[serde(default)]
    pub name: Option<String>,
    /// Login name, when the provider includes it.
    #[serde(default)]
    pub preferred_username: Option<String>,
    /// Expiry, seconds since the epoch.
    pub exp: u64,
}

#[async_trait::async_trait]
impl Authenticator for JwtAuthenticator {
    async fn authenticate(&self, headers: &HeaderMap) -> Result<Principal, Error> {
        let token = bearer(headers)?;
        let claims: Claims = self.verify(token, &self.config.audiences).await?;
        if claims.sub.is_empty() {
            return Err(Error::Unauthenticated("token has an empty subject".into()));
        }
        let client = claims.client_id.as_deref().or(claims.azp.as_deref());
        Ok(self.config.sources.principal(&claims.sub, client))
    }
}
