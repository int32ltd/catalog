//! Compiles `proto/` with protox (pure Rust, no `protoc`) and generates the
//! messages, the server trait and the client with tonic-prost-build.
//!
//! No transport code is generated: the client works over any tonic channel,
//! including tonic-web-wasm-client in the browser. Without the `services`
//! feature, only the messages are generated.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = "../../proto";
    let files = [
        "catalog/v1/resource.proto",
        "catalog/v1/catalog_service.proto",
        "catalog/v1/ingest_service.proto",
    ];
    for f in &files {
        println!("cargo:rerun-if-changed={root}/{f}");
    }
    let fds = protox::compile(files, [root])?;
    // The descriptor set, for gRPC server reflection.
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR")?);
    std::fs::write(
        out.join("catalog_descriptor.bin"),
        prost::Message::encode_to_vec(&fds),
    )?;
    let services = std::env::var_os("CARGO_FEATURE_SERVICES").is_some();
    tonic_prost_build::configure()
        .build_transport(false)
        .build_client(services)
        .build_server(services)
        .compile_fds(fds)?;
    Ok(())
}
