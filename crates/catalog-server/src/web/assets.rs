//! The UI's files, embedded at build time (feature `ui`) from
//! `crates/catalog-ui/dist`, or from `CATALOG_UI_DIST`.
//!
//! `index.html` is served for `/` and every `/o/…` route, uncached; files
//! under `/assets/` have content-hashed names and are cached for a year.
//! Every response carries the UI's Content Security Policy.

use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));

/// The policy for the UI's pages: only this origin, and WebAssembly
/// compilation; no inline script, no framing. No `form-action`: browsers
/// apply it to the redirect after a form is sent too, and signing out is a
/// form whose answer redirects to the identity provider.
pub const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; \
base-uri 'none'";

/// Whether this binary carries the UI.
pub fn embedded() -> bool {
    ASSETS.iter().any(|(name, _)| *name == "index.html")
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

fn serve(name: &str, cache: &'static str) -> Response {
    let Some((_, bytes)) = ASSETS.iter().find(|(n, _)| *n == name) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let mut resp = (*bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(name)),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    resp
}

/// `index.html`, for `/` and every UI route.
pub async fn index() -> Response {
    serve("index.html", "no-cache")
}

/// A file under `/assets/`.
pub async fn file(Path(file): Path<String>) -> Response {
    if file.contains("..") || file.contains('/') {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    serve(
        &format!("assets/{file}"),
        "public, max-age=31536000, immutable",
    )
}
