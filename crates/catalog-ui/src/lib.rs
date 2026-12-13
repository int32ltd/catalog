//! The catalog's browser UI: Rust compiled to WebAssembly, for exploring
//! resources and their relationships.
//!
//! Small on purpose: no UI framework, no JavaScript packages. The pieces:
//!
//! - [`grpc_web`]: unary gRPC-Web over `fetch`, to the catalog's read API;
//! - [`router`]: routes ↔ URLs (`/o/{org}/…`);
//! - [`layout`]: deterministic force-directed graph layout;
//! - `dom`, `app`, `views` (browser only): the element builder, the shell,
//!   and the search, resource and graph screens.
//!
//! The server signs people in and keeps their tokens; this code never sees
//! one. Calls carry the session cookie, and an `UNAUTHENTICATED` answer sends
//! the browser to `/auth/login`.

pub mod format;
pub mod grpc_web;
pub mod layout;
pub mod router;

#[cfg(target_arch = "wasm32")]
mod api;
#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod dom;
#[cfg(target_arch = "wasm32")]
mod views;

/// Entry point, called by the generated JavaScript glue once the module is
/// loaded.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&format!("catalog-ui panicked: {info}").into());
    }));
    app::start();
}
