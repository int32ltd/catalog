# The catalog API server (with the UI embedded) and its feeders, in one
# image: the entrypoint is the server; a feeder's Deployment runs its binary
# as the command. Built on
# Debian (glibc), run on distroless Debian: no shell or package manager in
# the final image, only the binaries, glibc, libgcc and CA certificates. Base
# images are pinned by digest.

FROM docker.io/library/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS build
# The UI's toolchain, before the sources so the layer is cached: the
# WebAssembly target and wasm-bindgen-cli at exactly the version in Cargo.lock.
ARG WASM_BINDGEN_VERSION=0.2.130
RUN rustup target add wasm32-unknown-unknown \
 && cargo install wasm-bindgen-cli --version "$WASM_BINDGEN_VERSION" --locked \
 && rm -rf /usr/local/cargo/registry
WORKDIR /src
COPY . .
# Plain RUN (no BuildKit cache mounts), so the legacy builder works too. The
# UI first: the server embeds it (feature `ui`).
RUN crates/catalog-ui/build.sh \
 && cargo build --release --locked -p catalog-server --features catalog-server/ui -p catalog-feeder-zitadel \
    -p catalog-feeder-kubernetes -p catalog-feeder-registry -p catalog-feeder-github -p catalog-feeder-openbao \
 && for b in catalog-server catalog-feeder-zitadel catalog-feeder-kubernetes catalog-feeder-registry \
             catalog-feeder-github catalog-feeder-openbao; do cp "target/release/$b" /; done

# cc: glibc + libgcc (Rust's unwinder needs libgcc_s). nonroot: uid 65532.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /catalog-server /catalog-feeder-zitadel /catalog-feeder-kubernetes \
     /catalog-feeder-registry /catalog-feeder-github /catalog-feeder-openbao /usr/local/bin/
EXPOSE 8080
# Numeric, so Kubernetes can check runAsNonRoot (distroless "nonroot" is 65532).
USER 65532:65532
LABEL org.opencontainers.image.source="https://github.com/int32ltd/catalog"
ENTRYPOINT ["/usr/local/bin/catalog-server"]
