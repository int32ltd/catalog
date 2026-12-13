//! Protobuf contract of the catalog API: generated messages, gRPC server traits and clients.
//!
//! The source of truth is `proto/` at the repository root. Messages use
//! `prost_types` for the well-known types (`Struct`, `Timestamp`).

/// `catalog.v1`: the first version of the API. It only grows; see
/// `proto/README.md` for the compatibility rules.
pub mod v1 {
    #![allow(missing_docs, clippy::all)]
    tonic::include_proto!("catalog.v1");
}
