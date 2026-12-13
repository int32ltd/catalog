# Catalog

The service catalog's API server, client and feeder SDK, in Rust. The design
lives in the [platform repository](https://github.com/int32ltd/platform):
[service catalog](https://github.com/int32ltd/platform/tree/main/docs/service-catalog)
for the model and API, and [data store](https://github.com/int32ltd/platform/tree/main/docs/data-store)
for the PostgreSQL schema the server sits on.

## Shape

- **Thin server over PostgreSQL.** Ownership, visibility and ingestion rules
  live in the database (`catalog.ingest`, the `api` views and functions). The
  server authenticates the caller, opens a transaction with
  `set local catalog.viewer`, and translates.
- **One protobuf contract.** gRPC for feeders and native apps, gRPC-Web for
  browsers, from the same port. Resource properties travel as
  `google.protobuf.Struct`, because kinds are data.
- **Gateway in front, not in the code.** Envoy Gateway terminates TLS, runs
  the OIDC flow and routes. The server still verifies the bearer token itself,
  so TLS and OIDC can move into the server later without changing its core.
- **Feeders are separate apps** that write through the API as sources. They
  hold no database credentials.

The reasoning behind each choice is in [docs/decisions.md](docs/decisions.md).

## Crates

| Crate | Role |
|---|---|
| [`catalog-proto`](crates/catalog-proto) | generated protobuf messages, gRPC server traits and clients |
| [`catalog-core`](crates/catalog-core) | domain types shared by everything; no I/O, builds for WebAssembly |
| [`catalog-auth`](crates/catalog-auth) | credentials to principal: verified JWT, trusted gateway headers, later OIDC |
| [`catalog-store`](crates/catalog-store) | PostgreSQL: viewer-scoped transactions, ingestion, change stream |
| [`catalog-service`](crates/catalog-service) | gRPC service implementations |
| [`catalog-server`](crates/catalog-server) | the server binary |
| [`catalog-client`](crates/catalog-client) | Rust client for feeders, CLI and WebAssembly front ends |
| [`catalog-feeder`](crates/catalog-feeder) | feeder SDK: runs, batching, retries, and a runtime for scans, polls and webhooks |
| [`catalog-openbao`](crates/catalog-openbao) | reads secrets from OpenBao with Kubernetes auth, into memory only |
| [`catalog-feeder-zitadel`](crates/catalog-feeder-zitadel) | the ZITADEL feeder: users and project role grants, by events poll and hourly scan |
| [`catalog-test-db`](crates/catalog-test-db) | test support only: a seeded template database, copied per test |

Intended dependencies, added as code lands:

```
catalog-server ─► catalog-service ─► catalog-auth ─┐
                         │       └──► catalog-store ┼─► catalog-core
                         └──────────► catalog-proto │
catalog-feeder ─► catalog-client ──► catalog-proto  │
                         └──────────────────────────┘
```

`catalog-core` and `catalog-proto` stay free of server and database
dependencies, so feeders and WebAssembly front ends can use them.

Planned: `catalog-mcp` (MCP server for agents) and `catalog-actions`
(self-service actions, checked against OpenFGA).

## Build

```
cargo build
cargo test
```

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it.

Database tests run when two URLs are set (CI provides both; without them
the tests are skipped):

- `CATALOG_TEST_DATABASE_URL`: an empty database owned by a non-superuser
  with the four `<owner>_<role>` roles (see [`tests/sql/`](tests/sql/README.md));
  the migration test applies the schema to it.
- `CATALOG_TEST_ADMIN_URL`: a role that may create databases. Other tests use
  it to build one migrated and seeded template, then copy it per test.

## Run

The server reads its configuration from environment variables and serves
gRPC and gRPC-Web on one port. [`deploy/`](deploy/README.md) lists every
variable, the image (distroless Debian) and how to run it on the local kind
environment.

## License

[Apache License 2.0](./LICENSE). Contributions need the
[CLA](./CLA.md); see [CONTRIBUTING.md](./CONTRIBUTING.md).
