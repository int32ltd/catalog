//! Protobuf contract of the catalog API: generated messages and, with the
//! default `services` feature, gRPC server traits and clients.
//!
//! The source of truth is `proto/` at the repository root. Messages use
//! `prost_types` for the well-known types (`Struct`, `Timestamp`).

/// `catalog.v1`: the first version of the API. It only grows; see
/// `proto/README.md` for the compatibility rules.
pub mod v1 {
    #![allow(missing_docs, clippy::all)]
    include!(concat!(env!("OUT_DIR"), "/catalog.v1.rs"));
}

/// The encoded `FileDescriptorSet` of every file in `proto/`, including the
/// well-known types they import. Servers hand it to gRPC reflection so tools
/// like grpcurl can call the API without the `.proto` files.
pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/catalog_descriptor.bin"));
