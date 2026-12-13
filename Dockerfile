# The catalog API server and its feeders, in one image: the entrypoint is
# the server; a feeder's Deployment runs its binary as the command. Built on
# Debian (glibc), run on distroless Debian: no shell or package manager in
# the final image, only the binaries, glibc, libgcc and CA certificates. Base
# images are pinned by digest.

FROM docker.io/library/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS build
WORKDIR /src
COPY . .
# Plain RUN (no BuildKit cache mounts), so the legacy builder works too.
RUN cargo build --release --locked -p catalog-server -p catalog-feeder-zitadel \
 && cp target/release/catalog-server target/release/catalog-feeder-zitadel /

# cc: glibc + libgcc (Rust's unwinder needs libgcc_s). nonroot: uid 65532.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /catalog-server /catalog-feeder-zitadel /usr/local/bin/
EXPOSE 8080
# Numeric, so Kubernetes can check runAsNonRoot (distroless "nonroot" is 65532).
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/catalog-server"]
