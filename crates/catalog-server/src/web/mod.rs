//! Browser sign-in and the UI: the server as a backend-for-frontend.
//!
//! - `/auth/login`, `/auth/callback`: the OIDC authorization code flow with
//!   PKCE. Tokens stay in the server ([`session`]); the browser gets an
//!   `HttpOnly`, `SameSite=Strict`, `__Host-` cookie.
//! - `/auth/session`: who is signed in, as JSON; no tokens.
//! - `/auth/logout` (POST): ends the session and signs out at the provider.
//! - Cookie-authenticated API calls: a gRPC-Web request to the read API from
//!   this origin, with the cookie and no `authorization` header, gets the
//!   session's access token added. It is then verified like any bearer
//!   token. The ingestion API never accepts the cookie.
//! - `/`, `/o/…`: the UI's `index.html`; `/assets/…`: its files, embedded in
//!   the binary when built with the `ui` feature.

pub mod assets;
pub mod oidc;
pub mod session;

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use catalog_auth::JwtAuthenticator;
use serde::Deserialize;

use crate::BoxError;
use crate::config::WebConfig;
use session::{Login, Sessions};

/// The session cookie. `__Host-` makes browsers insist on `Secure`, `Path=/`
/// and no `Domain`.
pub const COOKIE: &str = "__Host-catalog-session";

/// The path prefix of the API the cookie may be used for.
const READ_API: &str = "/catalog.v1.CatalogService/";

/// Everything the web routes share.
pub struct Web {
    config: WebConfig,
    oidc: oidc::Client,
    jwt: Arc<JwtAuthenticator>,
    sessions: Sessions,
    redirect_uri: String,
}

impl std::fmt::Debug for Web {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Web")
            .field("public_url", &self.config.public_url)
            .finish_non_exhaustive()
    }
}

impl Web {
    /// Discovers the provider and prepares the session store.
    pub async fn new(
        config: WebConfig,
        issuer: &str,
        jwt: Arc<JwtAuthenticator>,
        pool: sqlx::PgPool,
    ) -> Result<Arc<Self>, BoxError> {
        let oidc = oidc::Client::discover(
            issuer,
            config.client_id.clone(),
            config.client_secret.clone(),
        )
        .await?;
        let redirect_uri = format!("{}/auth/callback", config.public_url);
        let sessions = Sessions::new(pool, &config.session_key);
        Ok(Arc::new(Self {
            config,
            oidc,
            jwt,
            sessions,
            redirect_uri,
        }))
    }

    /// Deletes ended sessions every hour, until the task is aborted.
    pub async fn clean_forever(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            match self.sessions.clean().await {
                Ok((s, l)) if s + l > 0 => {
                    tracing::info!(sessions = s, logins = l, "expired sessions deleted")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "deleting expired sessions failed"),
            }
        }
    }

    /// The origin people use.
    pub fn public_url(&self) -> &str {
        &self.config.public_url
    }

    fn scope(&self) -> String {
        format!(
            "openid profile email offline_access urn:zitadel:iam:user:resourceowner \
             urn:zitadel:iam:org:project:id:{}:aud",
            self.config.project_id
        )
    }

    fn same_origin(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::ORIGIN)
            .and_then(|o| o.to_str().ok())
            .is_some_and(|o| o == self.config.public_url)
    }
}

/// The routes: sign-in, the UI's files, and the cookie middleware around
/// `api` (the gRPC services).
pub fn router(web: Arc<Web>, api: Router) -> Router {
    let pages = Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/session", get(session_info))
        .route("/auth/logout", post(logout))
        .route("/", get(assets::index))
        .route("/o", get(assets::index))
        .route("/o/{*rest}", get(assets::index))
        .route("/assets/{*file}", get(assets::file))
        .with_state(web.clone());
    api.layer(axum::middleware::from_fn_with_state(web, cookie_auth))
        .merge(pages)
}

fn cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_owned())
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn set_cookie(value: &str, max_age: Duration) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={}",
        max_age.as_secs()
    ))
    .expect("a valid cookie header")
}

fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        message.to_owned(),
    )
        .into_response()
}

/// A local path to return to after sign-in; anything else becomes `/`.
fn safe_return(path: Option<&str>) -> String {
    match path {
        Some(p) if p.starts_with('/') && !p.starts_with("//") && !p.contains('\\') => p.to_owned(),
        _ => "/".to_owned(),
    }
}

async fn cookie_auth(State(web): State<Arc<Web>>, mut req: Request, next: Next) -> Response {
    let wants_cookie = req.uri().path().starts_with(READ_API)
        && !req.headers().contains_key(header::AUTHORIZATION);
    if wants_cookie && let Some(value) = cookie(req.headers()) {
        if !web.same_origin(req.headers()) {
            // Only the UI's own pages may use the cookie.
            return error(StatusCode::FORBIDDEN, "cross-origin request");
        }
        match web.sessions.get(&value, &web.oidc).await {
            Ok(Some(s)) => {
                if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", s.access_token)) {
                    req.headers_mut().insert(header::AUTHORIZATION, v);
                }
            }
            // No session: the call goes on unauthenticated, and the UI
            // signs in again when it sees UNAUTHENTICATED.
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "session lookup failed");
                return error(StatusCode::SERVICE_UNAVAILABLE, "session store unavailable");
            }
        }
    }
    next.run(req).await
}

#[derive(Deserialize)]
struct LoginParams {
    #[serde(rename = "return")]
    return_to: Option<String>,
}

async fn login(State(web): State<Arc<Web>>, Query(p): Query<LoginParams>) -> Response {
    let verifier = session::base64url(&session::random::<32>());
    let nonce = hex::encode(session::random::<16>());
    let challenge = session::pkce_challenge(&verifier);
    let state = match web
        .sessions
        .begin(&Login {
            verifier,
            nonce: nonce.clone(),
            return_to: safe_return(p.return_to.as_deref()),
        })
        .await
    {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "could not start a sign-in");
            return error(StatusCode::SERVICE_UNAVAILABLE, "sign-in unavailable");
        }
    };
    let url = reqwest::Url::parse_with_params(
        &web.oidc.provider.authorization_endpoint,
        &[
            ("response_type", "code"),
            ("client_id", web.oidc.client_id()),
            ("redirect_uri", &web.redirect_uri),
            ("scope", &web.scope()),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ],
    );
    match url {
        Ok(u) => Redirect::to(u.as_str()).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "bad authorization endpoint");
            error(StatusCode::INTERNAL_SERVER_ERROR, "sign-in misconfigured")
        }
    }
}

#[derive(Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Query(p): Query<CallbackParams>,
) -> Response {
    if let Some(e) = p.error {
        tracing::info!(error = e, "sign-in refused by the provider");
        return error(StatusCode::UNAUTHORIZED, "sign-in was not completed");
    }
    let (Some(code), Some(state)) = (p.code, p.state) else {
        return error(StatusCode::BAD_REQUEST, "missing code or state");
    };
    let login = match web.sessions.take(&state).await {
        Ok(Some(l)) => l,
        Ok(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "unknown or expired sign-in; try again",
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "sign-in lookup failed");
            return error(StatusCode::SERVICE_UNAVAILABLE, "sign-in unavailable");
        }
    };
    let tokens = match web
        .oidc
        .exchange(&code, &login.verifier, &web.redirect_uri)
        .await
    {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "code exchange failed");
            return error(StatusCode::BAD_GATEWAY, "sign-in failed at the provider");
        }
    };
    let Some(id_token) = tokens.id_token.clone() else {
        return error(StatusCode::BAD_GATEWAY, "the provider returned no ID token");
    };
    let claims = match web
        .jwt
        .verify_id_token(&id_token, web.oidc.client_id())
        .await
    {
        Ok(c) if c.nonce.as_deref() == Some(login.nonce.as_str()) => c,
        Ok(_) => return error(StatusCode::UNAUTHORIZED, "ID token nonce mismatch"),
        Err(e) => {
            tracing::warn!(error = %e, "ID token rejected");
            return error(StatusCode::UNAUTHORIZED, "ID token rejected");
        }
    };
    let name = claims
        .name
        .clone()
        .or(claims.preferred_username.clone())
        .unwrap_or_default();
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let cookie = match web
        .sessions
        .create(
            &claims.sub,
            &name,
            tokens.access_token,
            tokens.refresh_token,
            Some(id_token),
            Duration::from_secs(tokens.expires_in.unwrap_or(300)),
            ua,
        )
        .await
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "could not store the session");
            return error(StatusCode::SERVICE_UNAVAILABLE, "sign-in unavailable");
        }
    };
    tracing::info!(subject = claims.sub, "signed in");
    let mut resp = Redirect::to(&login.return_to).into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, set_cookie(&cookie, session::ABSOLUTE));
    resp
}

fn json_string(s: &str) -> String {
    serde_json::Value::String(s.to_owned()).to_string()
}

async fn session_info(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    let Some(value) = cookie(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "not signed in");
    };
    match web.sessions.get(&value, &web.oidc).await {
        Ok(Some(s)) => {
            let expires = s
                .expires_at
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let body = format!(
                r#"{{"subject":{},"name":{},"user":{},"expiresAt":{}}}"#,
                json_string(&s.subject),
                json_string(&s.name),
                json_string(&format!("user:{}", s.subject)),
                expires
            );
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                body,
            )
                .into_response()
        }
        Ok(None) => error(StatusCode::UNAUTHORIZED, "not signed in"),
        Err(e) => {
            tracing::warn!(error = %e, "session lookup failed");
            error(StatusCode::SERVICE_UNAVAILABLE, "session store unavailable")
        }
    }
}

async fn logout(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    if !web.same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "cross-origin request");
    }
    let id_token = match cookie(&headers) {
        Some(v) => web.sessions.end(&v).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "ending a session failed");
            None
        }),
        None => None,
    };
    let home = format!("{}/", web.config.public_url);
    let target = match (&web.oidc.provider.end_session_endpoint, id_token) {
        (Some(end), Some(hint)) => reqwest::Url::parse_with_params(
            end,
            &[
                ("id_token_hint", hint.as_str()),
                ("post_logout_redirect_uri", home.as_str()),
                ("client_id", web.oidc.client_id()),
            ],
        )
        .map(|u| u.to_string())
        .unwrap_or(home),
        _ => home,
    };
    let mut resp = Redirect::to(&target).into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, set_cookie("", Duration::ZERO));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_paths_are_returned_to() {
        assert_eq!(
            safe_return(Some("/o/acme/r/component/x")),
            "/o/acme/r/component/x"
        );
        assert_eq!(safe_return(Some("//evil.example")), "/");
        assert_eq!(safe_return(Some("https://evil.example")), "/");
        assert_eq!(safe_return(Some("/\\evil")), "/");
        assert_eq!(safe_return(None), "/");
    }

    #[test]
    fn the_cookie_is_found_and_must_look_like_ours() {
        let mut h = HeaderMap::new();
        let v = "a".repeat(64);
        h.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("x=1; {COOKIE}={v}; y=2")).unwrap(),
        );
        assert_eq!(cookie(&h), Some(v));
        h.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{COOKIE}=short")).unwrap(),
        );
        assert_eq!(cookie(&h), None);
    }
}
