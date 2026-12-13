//! The gRPC services: authenticate, resolve the viewer, call the store, translate to and from protobuf.
//!
//! [`CatalogApi`] implements `catalog.v1.CatalogService` (reads, for people)
//! and [`IngestApi`] `catalog.v1.IngestService` (writes, for feeders, as their
//! source). Each read call:
//!
//! 1. authenticates the request's headers with the configured
//!    [`Authenticator`](catalog_auth::Authenticator);
//! 2. matches the principal to a viewer (people only: sources write, they
//!    don't read as users);
//! 3. validates the request and applies the documented defaults;
//! 4. runs the read in one viewer-scoped transaction;
//! 5. converts the result to protobuf, or the error to a gRPC status.
//!
//! Transport (listeners, gRPC-Web, TLS) is the server's business, not this
//! crate's.

mod convert;
mod ingest;
mod read;
mod status;

pub use ingest::{IngestApi, MAX_BATCH};
pub use read::CatalogApi;
pub use status::to_status;
