//! Receiving webhooks: signature checks, then changes applied before the
//! source gets its answer.

use std::sync::Arc;

use aws_lc_rs::hmac;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::routing::{get, post};
use tonic::Code;

use crate::FeedError;
use crate::retry::transient;
use crate::run::{ChangeSet, Feeder};

/// Largest body accepted: GitHub's limit for a webhook payload.
const MAX_BODY: usize = 25 * 1024 * 1024;

/// Decides whether a delivery really comes from the source, from its
/// headers and raw body. Checked before the body is parsed.
pub trait Verifier: Send + Sync + 'static {
    /// Whether the delivery is authentic.
    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> bool;
}

/// An HMAC-SHA256 signature of the raw body in a header, as hex after a
/// prefix: GitHub's `X-Hub-Signature-256: sha256=<hex>`, and the scheme many
/// other sources copy. Compared in constant time.
pub struct HmacSha256 {
    header: HeaderName,
    prefix: String,
    key: hmac::Key,
}

impl std::fmt::Debug for HmacSha256 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HmacSha256")
            .field("header", &self.header)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl HmacSha256 {
    /// Signatures in `header`, after `prefix`, keyed with `secret`.
    pub fn new(header: HeaderName, prefix: impl Into<String>, secret: &[u8]) -> Self {
        Self {
            header,
            prefix: prefix.into(),
            key: hmac::Key::new(hmac::HMAC_SHA256, secret),
        }
    }

    /// GitHub's scheme: `X-Hub-Signature-256: sha256=<hex>`.
    pub fn github(secret: &[u8]) -> Self {
        Self::new(
            HeaderName::from_static("x-hub-signature-256"),
            "sha256=",
            secret,
        )
    }
}

impl Verifier for HmacSha256 {
    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> bool {
        let Some(sig) = headers
            .get(&self.header)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix(self.prefix.as_str()))
            .and_then(|hex_sig| hex::decode(hex_sig).ok())
        else {
            return false;
        };
        hmac::verify(&self.key, body, &sig).is_ok()
    }
}

/// One authentic webhook delivery.
#[derive(Debug, Clone)]
pub struct Delivery {
    /// The request headers, for example `X-GitHub-Event`.
    pub headers: HeaderMap,
    /// The raw body.
    pub body: Bytes,
}

impl Delivery {
    /// A header's value, if present and text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// The body parsed as JSON. An error is `INVALID_ARGUMENT`: the source
    /// sent something the feeder doesn't understand.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, FeedError> {
        serde_json::from_slice(&self.body).map_err(|e| {
            FeedError(tonic::Status::invalid_argument(format!(
                "webhook body: {e}"
            )))
        })
    }
}

/// Turns a delivery into changes. Treat the event as a hint: read the
/// object's current state from the source and observe that, and retract
/// only once the source confirms the object is gone.
#[async_trait::async_trait]
pub trait WebhookHandler: Send + Sync + 'static {
    /// The changes this delivery implies; an empty set for events the
    /// feeder ignores.
    async fn handle(&self, delivery: Delivery) -> Result<ChangeSet, FeedError>;
}

struct Receiver {
    feeder: Feeder,
    verifier: Box<dyn Verifier>,
    handler: Box<dyn WebhookHandler>,
}

/// The webhook receiver as an axum router: `POST /webhook` and
/// `GET /healthz`. Mount it under the path the gateway routes, for example
/// `/feeders/<source>`.
///
/// Answers, so the source knows whether to redeliver:
///
/// | Status | When |
/// |---|---|
/// | `204` | the changes are committed in the catalog |
/// | `401` | missing or wrong signature (logged, nothing parsed) |
/// | `400` | the handler couldn't make sense of the delivery |
/// | `503` | the catalog or the source is unavailable: redeliver later |
/// | `500` | anything else |
pub fn router(feeder: Feeder, verifier: impl Verifier, handler: impl WebhookHandler) -> Router {
    let receiver = Arc::new(Receiver {
        feeder,
        verifier: Box::new(verifier),
        handler: Box::new(handler),
    });
    Router::new()
        .route("/webhook", post(receive))
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(receiver)
}

async fn receive(State(r): State<Arc<Receiver>>, headers: HeaderMap, body: Bytes) -> StatusCode {
    if !r.verifier.verify(&headers, &body) {
        tracing::warn!(
            bytes = body.len(),
            "webhook with a missing or wrong signature"
        );
        return StatusCode::UNAUTHORIZED;
    }
    let delivery = Delivery { headers, body };
    let changes = match r.handler.handle(delivery).await {
        Ok(c) => c,
        Err(e) => return failed("handling the webhook", &e),
    };
    match r.feeder.apply(changes).await {
        Ok(applied) => {
            tracing::debug!(
                written = applied.written,
                retracted = applied.retracted,
                "webhook applied"
            );
            StatusCode::NO_CONTENT
        }
        Err(e) => failed("applying the webhook's changes", &e),
    }
}

fn failed(doing: &str, e: &FeedError) -> StatusCode {
    let code = e.status().code();
    let status = if transient(code) {
        StatusCode::SERVICE_UNAVAILABLE
    } else if matches!(code, Code::InvalidArgument | Code::NotFound) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    tracing::warn!(error = %e, http = status.as_u16(), "{doing} failed");
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &[u8], body: &[u8]) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
        format!("sha256={}", hex::encode(hmac::sign(&key, body).as_ref()))
    }

    #[test]
    fn github_signatures_are_checked_over_the_raw_body() {
        let v = HmacSha256::github(b"s3cret");
        let body = br#"{"action":"opened"}"#;
        let mut h = HeaderMap::new();
        assert!(!v.verify(&h, body), "unsigned");
        h.insert(
            "x-hub-signature-256",
            sign(b"s3cret", body).parse().unwrap(),
        );
        assert!(v.verify(&h, body));
        assert!(!v.verify(&h, br#"{"action":"closed"}"#), "body changed");
        h.insert("x-hub-signature-256", sign(b"other", body).parse().unwrap());
        assert!(!v.verify(&h, body), "wrong secret");
        h.insert("x-hub-signature-256", "sha256=zz".parse().unwrap());
        assert!(!v.verify(&h, body), "not hex");
        h.insert(
            "x-hub-signature-256",
            sign(b"s3cret", body)
                .replace("sha256=", "sha1=")
                .parse()
                .unwrap(),
        );
        assert!(!v.verify(&h, body), "wrong prefix");
    }
}
