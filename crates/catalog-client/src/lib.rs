//! Rust client for the catalog API, for feeders, the CLI and WebAssembly front ends.
//!
//! [`Client`] wraps the generated gRPC clients and adds credentials to every
//! call, from a [`TokenSource`]. With the default `transport` feature it can
//! [`connect`](Client::connect) over TLS itself, and fetch tokens with OAuth
//! client credentials ([`ClientCredentials`]). Without it, give
//! [`Client::new`] any tonic service, such as a gRPC-Web channel in the
//! browser.

mod client;
pub mod json;
mod token;

pub use catalog_proto::v1 as pb;
pub use client::Client;
#[cfg(feature = "transport")]
pub use token::ClientCredentials;
pub use token::{NoToken, StaticToken, TokenSource};
