//! JwtAuthenticator against a local stand-in for the identity provider:
//! discovery, key set, rotation, and every way a token can be wrong.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use catalog_auth::{Authenticator, JwtAuthenticator, JwtConfig, SourceClients};
use catalog_core::{Error, Principal, SourceId};
use http::HeaderMap;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const AUDIENCE: &str = "catalog-api";

/// A P-256 key pair made for one test run: the private half signs tokens,
/// the public half is published by the stand-in provider as a JWK.
struct TestKey {
    pkcs8: Vec<u8>,
    jwk: Value,
}

impl TestKey {
    fn generate(kid: &'static str) -> Self {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
        use base64::Engine;
        let rng = aws_lc_rs::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap();
        // Uncompressed point: 0x04, then x and y, 32 bytes each.
        let point = pair.public_key().as_ref();
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        Self {
            pkcs8: pkcs8.as_ref().to_vec(),
            jwk: json!({"kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": kid,
                        "x": b64(&point[1..33]), "y": b64(&point[33..65])}),
        }
    }
}

/// A minimal identity provider: discovery and a key set that tests can
/// change. Counts key set fetches.
struct Provider {
    issuer: String,
    jwks: Arc<Mutex<Vec<Value>>>,
    fetches: Arc<AtomicUsize>,
    discovery_issuer: Arc<Mutex<Option<String>>>,
}

impl Provider {
    async fn start(keys: &[&TestKey]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let jwks = Arc::new(Mutex::new(keys.iter().map(|k| k.jwk.clone()).collect()));
        let fetches = Arc::new(AtomicUsize::new(0));
        let discovery_issuer = Arc::new(Mutex::new(None::<String>));
        let (j, f, d, iss) = (
            jwks.clone(),
            fetches.clone(),
            discovery_issuer.clone(),
            issuer.clone(),
        );
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("").to_owned();
                let body = if path == "/.well-known/openid-configuration" {
                    let claimed = d.lock().await.clone().unwrap_or(iss.clone());
                    json!({"issuer": claimed, "jwks_uri": format!("{iss}/keys")}).to_string()
                } else if path == "/keys" {
                    f.fetch_add(1, Ordering::SeqCst);
                    json!({"keys": *j.lock().await}).to_string()
                } else {
                    String::new()
                };
                let status = if body.is_empty() {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        Self {
            issuer,
            jwks,
            fetches,
            discovery_issuer,
        }
    }

    fn config(&self) -> JwtConfig {
        let mut c = JwtConfig::new(self.issuer.clone(), vec![AUDIENCE.into()]);
        c.min_refresh_interval = Duration::ZERO;
        c
    }

    fn auth(&self) -> JwtAuthenticator {
        JwtAuthenticator::new(self.config()).unwrap()
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn claims(iss: &str) -> Value {
    json!({"iss": iss, "aud": [AUDIENCE, "other"], "sub": "8e3f", "exp": now() + 300, "iat": now()})
}

/// Signs with `key`, naming key id `kid` in the header.
fn sign(claims: &Value, key: &TestKey, kid: &str) -> String {
    let mut h = Header::new(Algorithm::ES256);
    h.kid = Some(kid.into());
    jsonwebtoken::encode(&h, claims, &EncodingKey::from_ec_der(&key.pkcs8)).unwrap()
}

fn bearer(token: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("authorization", format!("Bearer {token}").parse().unwrap());
    h
}

async fn rejects(auth: &JwtAuthenticator, headers: HeaderMap, why: &str) {
    match auth.authenticate(&headers).await {
        Err(Error::Unauthenticated(_)) => {}
        other => panic!("{why}: expected Unauthenticated, got {other:?}"),
    }
}

#[tokio::test]
async fn accepts_a_valid_token_as_a_person() {
    let a = TestKey::generate("key-a");
    let idp = Provider::start(&[&a]).await;
    let auth = idp.auth();
    assert_eq!(auth.prefetch().await.unwrap(), 1);
    let token = sign(&claims(&idp.issuer), &a, "key-a");
    assert_eq!(
        auth.authenticate(&bearer(&token)).await.unwrap(),
        Principal::User {
            subject: "8e3f".into()
        }
    );
    // Cached: no further fetch.
    auth.authenticate(&bearer(&token)).await.unwrap();
    assert_eq!(idp.fetches(), 1);
}

#[tokio::test]
async fn registered_subjects_are_sources() {
    let a = TestKey::generate("key-a");
    let idp = Provider::start(&[&a]).await;
    let mut cfg = idp.config();
    cfg.sources = SourceClients::none().with("feeder-1", SourceId::new("github").unwrap());
    let auth = JwtAuthenticator::new(cfg).unwrap();
    let mut c = claims(&idp.issuer);
    c["sub"] = "feeder-1".into();
    c["client_id"] = "github-feeder".into();
    assert_eq!(
        auth.authenticate(&bearer(&sign(&c, &a, "key-a")))
            .await
            .unwrap(),
        Principal::Source {
            source: SourceId::new("github").unwrap(),
            client_id: "github-feeder".into()
        }
    );
}

#[tokio::test]
async fn rejects_every_kind_of_bad_token() {
    let (a, b) = (TestKey::generate("key-a"), TestKey::generate("key-b"));
    let idp = Provider::start(&[&a]).await;
    let auth = idp.auth();
    let iss = idp.issuer.clone();

    rejects(&auth, HeaderMap::new(), "no header").await;
    let mut basic = HeaderMap::new();
    basic.insert("authorization", "Basic dXNlcjpwYXNz".parse().unwrap());
    rejects(&auth, basic, "not a bearer token").await;
    rejects(&auth, bearer("not.a.jwt"), "garbage").await;

    let mut c = claims(&iss);
    c["exp"] = (now() - 3600).into();
    rejects(&auth, bearer(&sign(&c, &a, "key-a")), "expired").await;

    let mut c = claims(&iss);
    c["nbf"] = (now() + 3600).into();
    rejects(&auth, bearer(&sign(&c, &a, "key-a")), "not yet valid").await;

    let mut c = claims(&iss);
    c["iss"] = "https://evil.example".into();
    rejects(&auth, bearer(&sign(&c, &a, "key-a")), "wrong issuer").await;

    let mut c = claims(&iss);
    c["aud"] = "someone-else".into();
    rejects(&auth, bearer(&sign(&c, &a, "key-a")), "wrong audience").await;

    let mut c = claims(&iss);
    c.as_object_mut().unwrap().remove("sub");
    rejects(&auth, bearer(&sign(&c, &a, "key-a")), "no subject").await;

    // Signed by key b but claiming to be key a.
    rejects(
        &auth,
        bearer(&sign(&claims(&iss), &b, "key-a")),
        "bad signature",
    )
    .await;

    // No key id.
    let no_kid = jsonwebtoken::encode(
        &Header::new(Algorithm::ES256),
        &claims(&iss),
        &EncodingKey::from_ec_der(&a.pkcs8),
    )
    .unwrap();
    rejects(&auth, bearer(&no_kid), "no key id").await;

    // A symmetric token: the server holds no shared secret and must not
    // accept one, whatever key it names.
    let mut h = Header::new(Algorithm::HS256);
    h.kid = Some("key-a".into());
    let hs = jsonwebtoken::encode(
        &h,
        &claims(&iss),
        &EncodingKey::from_secret(b"guess").unwrap(),
    )
    .unwrap();
    rejects(&auth, bearer(&hs), "HS256").await;
}

#[tokio::test]
async fn picks_up_rotated_keys_but_throttles_unknown_ones() {
    let (a, b) = (TestKey::generate("key-a"), TestKey::generate("key-b"));
    let idp = Provider::start(&[&a]).await;
    let mut cfg = idp.config();
    cfg.min_refresh_interval = Duration::from_secs(3600);
    let auth = JwtAuthenticator::new(cfg).unwrap();
    auth.prefetch().await.unwrap();
    assert_eq!(idp.fetches(), 1);

    // Unknown key ids within the refresh interval don't fetch again.
    for _ in 0..5 {
        rejects(
            &auth,
            bearer(&sign(&claims(&idp.issuer), &b, "key-b")),
            "unknown key",
        )
        .await;
    }
    assert_eq!(idp.fetches(), 1);

    // With no throttle, a new key is fetched on first sight.
    let auth = idp.auth();
    auth.prefetch().await.unwrap();
    idp.jwks.lock().await.push(b.jwk.clone());
    let before = idp.fetches();
    auth.authenticate(&bearer(&sign(&claims(&idp.issuer), &b, "key-b")))
        .await
        .unwrap();
    assert_eq!(idp.fetches(), before + 1);
}

#[tokio::test]
async fn an_unreachable_provider_is_unavailable_not_unauthenticated() {
    let mut cfg = JwtConfig::new("http://127.0.0.1:9", vec![AUDIENCE.into()]);
    cfg.jwks_url = Some("http://127.0.0.1:9/keys".into());
    let auth = JwtAuthenticator::new(cfg).unwrap();
    let a = TestKey::generate("key-a");
    let token = sign(&claims("http://127.0.0.1:9"), &a, "key-a");
    assert!(matches!(
        auth.authenticate(&bearer(&token)).await,
        Err(Error::Unavailable(_))
    ));
}

#[tokio::test]
async fn discovery_must_name_the_configured_issuer() {
    let a = TestKey::generate("key-a");
    let idp = Provider::start(&[&a]).await;
    *idp.discovery_issuer.lock().await = Some("https://elsewhere.example".into());
    assert!(idp.auth().prefetch().await.is_err());
}
