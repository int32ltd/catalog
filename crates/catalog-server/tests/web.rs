//! Browser sign-in end to end, against a stand-in identity provider: the
//! code flow with PKCE, the session cookie, cookie-authenticated gRPC-Web,
//! refresh, the origin check, and signing out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use catalog_proto::v1 as pb;
use catalog_server::config::Config;
use catalog_server::web::session::{base64url, pkce_challenge};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use prost::Message;
use serde_json::{Value, json};
use tokio::sync::Mutex;

const CAROL: &str = "carol-subject";
const PROJECT: &str = "project-1";
const CLIENT: &str = "catalog-ui";
const SECRET: &str = "ui-secret";
const ORIGIN: &str = "https://catalog.test";

struct Key {
    pkcs8: Vec<u8>,
    jwk: Value,
}

fn key() -> Key {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let rng = aws_lc_rs::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap();
    let point = pair.public_key().as_ref();
    Key {
        pkcs8: pkcs8.as_ref().to_vec(),
        jwk: json!({"kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": "k1",
                    "x": base64url(&point[1..33]), "y": base64url(&point[33..65])}),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The stand-in provider's state.
struct Idp {
    issuer: String,
    key: Key,
    challenge: Mutex<String>,
    nonce: Mutex<String>,
    access_ttl: Mutex<u64>,
    refreshes: AtomicUsize,
    refresh_revoked: AtomicBool,
}

impl Idp {
    fn sign(&self, claims: &Value) -> String {
        let mut h = Header::new(Algorithm::ES256);
        h.kid = Some("k1".into());
        jsonwebtoken::encode(&h, claims, &EncodingKey::from_ec_der(&self.key.pkcs8)).unwrap()
    }

    async fn tokens(&self, refresh: &str) -> Value {
        let ttl = *self.access_ttl.lock().await;
        let access = self.sign(
            &json!({"iss": self.issuer, "aud": [PROJECT, CLIENT], "sub": CAROL,
                                       "exp": now() + ttl, "iat": now()}),
        );
        let id = self.sign(
            &json!({"iss": self.issuer, "aud": CLIENT, "sub": CAROL, "exp": now() + 3600,
                                   "nonce": *self.nonce.lock().await, "name": "Carol"}),
        );
        json!({"access_token": access, "refresh_token": refresh, "id_token": id,
               "expires_in": ttl, "token_type": "Bearer"})
    }
}

async fn token(
    State(idp): State<Arc<Idp>>,
    headers: HeaderMap,
    Form(f): Form<Vec<(String, String)>>,
) -> (StatusCode, Json<Value>) {
    let field = |k: &str| {
        f.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let basic = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if basic != format!("Basic {}", base64_std(&format!("{CLIENT}:{SECRET}"))) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid_client"})),
        );
    }
    match field("grant_type").as_str() {
        "authorization_code" => {
            if field("code") != "good-code"
                || pkce_challenge(&field("code_verifier")) != *idp.challenge.lock().await
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_grant"})),
                );
            }
            (StatusCode::OK, Json(idp.tokens("r1").await))
        }
        "refresh_token" => {
            if idp.refresh_revoked.load(Ordering::SeqCst) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_grant"})),
                );
            }
            idp.refreshes.fetch_add(1, Ordering::SeqCst);
            *idp.access_ttl.lock().await = 3600;
            (StatusCode::OK, Json(idp.tokens("r2").await))
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        ),
    }
}

fn base64_std(s: &str) -> String {
    // Standard alphabet with padding, from the url-safe one.
    let mut b = base64url(s.as_bytes()).replace('-', "+").replace('_', "/");
    while !b.len().is_multiple_of(4) {
        b.push('=');
    }
    b
}

async fn start_idp() -> Arc<Idp> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let idp = Arc::new(Idp {
        issuer: issuer.clone(),
        key: key(),
        challenge: Mutex::new(String::new()),
        nonce: Mutex::new(String::new()),
        access_ttl: Mutex::new(30),
        refreshes: AtomicUsize::new(0),
        refresh_revoked: AtomicBool::new(false),
    });
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(|State(i): State<Arc<Idp>>| async move {
                Json(
                    json!({"issuer": i.issuer, "jwks_uri": format!("{}/keys", i.issuer),
                            "authorization_endpoint": format!("{}/authorize", i.issuer),
                            "token_endpoint": format!("{}/token", i.issuer),
                            "end_session_endpoint": format!("{}/logout", i.issuer)}),
                )
            }),
        )
        .route(
            "/keys",
            get(|State(i): State<Arc<Idp>>| async move { Json(json!({"keys": [i.key.jwk]})) }),
        )
        .route("/token", post(token))
        .with_state(idp.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    idp
}

fn query(url: &str) -> Vec<(String, String)> {
    let u = reqwest::Url::parse(url).unwrap();
    u.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn param(q: &[(String, String)], k: &str) -> String {
    q.iter()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

/// A gRPC-Web call; returns the grpc-status and the first data frame.
async fn grpc_web(
    http: &reqwest::Client,
    url: &str,
    path: &str,
    msg: &impl Message,
    cookie: Option<&str>,
    origin: &str,
) -> (u16, String, Vec<u8>) {
    let m = msg.encode_to_vec();
    let mut body = vec![0u8];
    body.extend_from_slice(&(m.len() as u32).to_be_bytes());
    body.extend_from_slice(&m);
    let mut req = http
        .post(format!("{url}{path}"))
        .header("content-type", "application/grpc-web+proto")
        .header("x-grpc-web", "1")
        .header("origin", origin)
        .body(body);
    if let Some(c) = cookie {
        req = req.header("cookie", format!("__Host-catalog-session={c}"));
    }
    let resp = req.send().await.unwrap();
    let http_status = resp.status().as_u16();
    let header_status = resp
        .headers()
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let bytes = resp.bytes().await.unwrap().to_vec();
    if http_status != 200 {
        return (http_status, String::new(), bytes);
    }
    let (mut status, mut data, mut rest) =
        (header_status.unwrap_or_default(), Vec::new(), &bytes[..]);
    while rest.len() >= 5 {
        let len = u32::from_be_bytes(rest[1..5].try_into().unwrap()) as usize;
        let payload = &rest[5..5 + len];
        if rest[0] & 0x80 != 0 {
            let t = String::from_utf8_lossy(payload);
            if let Some(s) = t.lines().find_map(|l| l.strip_prefix("grpc-status:")) {
                status = s.trim().to_owned();
            }
        } else {
            data = payload.to_vec();
        }
        rest = &rest[5 + len..];
    }
    (http_status, status, data)
}

fn session_cookie(resp: &reqwest::Response) -> String {
    let set = resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    for attr in ["HttpOnly", "SameSite=Strict", "Secure", "Path=/"] {
        assert!(set.contains(attr), "{set} lacks {attr}");
    }
    set.split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned()
}

async fn sign_in(http: &reqwest::Client, url: &str, idp: &Idp) -> String {
    let resp = http
        .get(format!(
            "{url}/auth/login?return=/o/default/r/component/checkout-service"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303);
    let location = resp.headers()["location"].to_str().unwrap().to_owned();
    assert!(
        location.starts_with(&format!("{}/authorize?", idp.issuer)),
        "{location}"
    );
    let q = query(&location);
    assert_eq!(param(&q, "client_id"), CLIENT);
    assert_eq!(param(&q, "code_challenge_method"), "S256");
    assert_eq!(param(&q, "redirect_uri"), format!("{ORIGIN}/auth/callback"));
    assert!(param(&q, "scope").contains(&format!("urn:zitadel:iam:org:project:id:{PROJECT}:aud")));
    *idp.challenge.lock().await = param(&q, "code_challenge");
    *idp.nonce.lock().await = param(&q, "nonce");
    let state = param(&q, "state");

    let resp = http
        .get(format!("{url}/auth/callback?code=good-code&state={state}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303);
    assert_eq!(
        resp.headers()["location"],
        "/o/default/r/component/checkout-service"
    );
    let cookie = session_cookie(&resp);

    // A state is single use.
    let replay = http
        .get(format!("{url}/auth/callback?code=good-code&state={state}"))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 400);
    cookie
}

#[tokio::test]
async fn signs_in_and_uses_the_session_for_the_read_api_only() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let owner_url = std::env::var("CATALOG_TEST_DATABASE_URL").unwrap();
    let (base, _) = owner_url.rsplit_once('/').unwrap();
    let database_url = format!("{base}/{}", db.name);
    let pool = db.pool(1).await;
    sqlx::query("select catalog.ingest('entra-id', 'user', 'carol', p_external_id => $1)")
        .bind(CAROL)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let idp = start_idp().await;
    let issuer = idp.issuer.clone();
    let config = Config::from_vars(|k| match k {
        "DATABASE_URL" => Some(database_url.clone()),
        "CATALOG_JWT_ISSUER" => Some(issuer.clone()),
        "CATALOG_JWT_AUDIENCES" => Some(PROJECT.into()),
        "CATALOG_PUBLIC_URL" => Some(ORIGIN.into()),
        "CATALOG_UI_CLIENT_ID" => Some(CLIENT.into()),
        "CATALOG_UI_CLIENT_SECRET" => Some(SECRET.into()),
        "CATALOG_PROJECT_ID" => Some(PROJECT.into()),
        "CATALOG_SESSION_KEY" => Some("11".repeat(32)),
        _ => None,
    })
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(catalog_server::serve(config, listener, async {
        let _ = stopped.await;
    }));
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .build()
        .unwrap();
    for _ in 0..50 {
        if http.get(format!("{url}/auth/session")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Not signed in.
    let resp = http
        .get(format!("{url}/auth/session"))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    assert_eq!(status, 401, "{}", resp.text().await.unwrap());

    let cookie = sign_in(&http, &url, &idp).await;

    // The session: who, and no token. The 30 s access token was refreshed
    // on first use (less than a minute left), once.
    let resp = http
        .get(format!("{url}/auth/session"))
        .header("cookie", format!("__Host-catalog-session={cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["subject"], CAROL);
    assert_eq!(body["name"], "Carol");
    assert!(
        !body.to_string().contains("ey"),
        "no token in the session answer"
    );
    assert_eq!(idp.refreshes.load(Ordering::SeqCst), 1);

    // The read API with the cookie, from our origin: Carol's view.
    let get = pb::GetResourceRequest {
        r#ref: "component:checkout-service".into(),
    };
    let path = "/catalog.v1.CatalogService/GetResource";
    let (_, status, data) = grpc_web(&http, &url, path, &get, Some(&cookie), ORIGIN).await;
    assert_eq!(status, "0");
    let res = pb::GetResourceResponse::decode(data.as_slice())
        .unwrap()
        .resource
        .unwrap();
    assert_eq!(res.redacted, ["oncallRota", "monthlyCost"]);
    assert_eq!(
        idp.refreshes.load(Ordering::SeqCst),
        1,
        "no refresh while the token is fresh"
    );

    // From another origin: refused. Without the cookie: unauthenticated.
    let (http_status, _, _) =
        grpc_web(&http, &url, path, &get, Some(&cookie), "https://evil.test").await;
    assert_eq!(http_status, 403);
    let (_, status, _) = grpc_web(&http, &url, path, &get, None, ORIGIN).await;
    assert_eq!(status, "16");

    // The ingestion API never takes the cookie.
    let start = pb::StartRunRequest::default();
    let (_, status, _) = grpc_web(
        &http,
        &url,
        "/catalog.v1.IngestService/StartRun",
        &start,
        Some(&cookie),
        ORIGIN,
    )
    .await;
    assert_eq!(status, "16");

    // Signing out: the session ends, and the browser goes to the provider.
    let resp = http
        .post(format!("{url}/auth/logout"))
        .header("cookie", format!("__Host-catalog-session={cookie}"))
        .header("origin", ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303);
    let location = resp.headers()["location"].to_str().unwrap();
    assert!(
        location.starts_with(&format!("{}/logout?", idp.issuer)),
        "{location}"
    );
    assert!(location.contains("id_token_hint="));
    let resp = http
        .get(format!("{url}/auth/session"))
        .header("cookie", format!("__Host-catalog-session={cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // A refresh the provider refuses ends the session.
    *idp.access_ttl.lock().await = 30;
    let cookie = sign_in(&http, &url, &idp).await;
    idp.refresh_revoked.store(true, Ordering::SeqCst);
    let resp = http
        .get(format!("{url}/auth/session"))
        .header("cookie", format!("__Host-catalog-session={cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // The UI's pages, when this build carries the UI (feature `ui`): the
    // page for every UI route, its assets, and the policy on both.
    if catalog_server::web::assets::embedded() {
        for path in ["/", "/o/default/r/component/checkout-service"] {
            let resp = http.get(format!("{url}{path}")).send().await.unwrap();
            assert_eq!(resp.status(), 200, "{path}");
            assert_eq!(resp.headers()["cache-control"], "no-cache");
            assert!(resp.headers().contains_key("content-security-policy"));
            let page = resp.text().await.unwrap();
            let wasm_loader = page
                .split("/assets/")
                .nth(2)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_owned();
            let resp = http
                .get(format!("{url}/assets/{wasm_loader}"))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200, "{wasm_loader}");
            assert!(
                resp.headers()["cache-control"]
                    .to_str()
                    .unwrap()
                    .contains("immutable")
            );
        }
        let resp = http
            .get(format!("{url}/assets/nope.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404);
    } else {
        let resp = http.get(format!("{url}/")).send().await.unwrap();
        assert_eq!(resp.status(), 404);
    }

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
