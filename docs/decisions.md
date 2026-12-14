# Design decisions

The decisions this repository starts from. Each one lists what was chosen,
what else was considered, and why. The catalog's model, authorization and
schema are designed in the platform repository
([service catalog](https://github.com/int32ltd/platform/tree/main/docs/service-catalog),
[data store](https://github.com/int32ltd/platform/tree/main/docs/data-store));
this page covers only the server and its clients.

## The server is a thin adapter over PostgreSQL

Ownership resolution, visibility, ingestion and the change log are
implemented in the database: `catalog.ingest`, the `api` views and functions,
and `catalog.change_log`. The server authenticates the caller, opens a
transaction that starts with `set local catalog.viewer = '<user ref>'`, calls
the database, and translates the result.

The one rule that matters most: every request made on behalf of a user runs
in a transaction whose viewer is set first. `catalog-store` makes this
structural. Its read and write calls are only reachable through a
viewer-scoped transaction type, which can only be obtained by setting the
viewer.

## Envoy Gateway in front; the server verifies the token anyway

| Concern | Now | Later, if needed |
|---|---|---|
| TLS | Envoy terminates it; plain HTTP/2 to the pod | `tls` feature on the server's listener (rustls) |
| OIDC login | Envoy `SecurityPolicy`: OIDC for browsers, JWT for native apps and feeders | an `oidc` feature with login routes in the server |
| Identity reaching the server | the bearer token, forwarded | the same |
| Routing | `GRPCRoute` / `HTTPRoute` | none |

The server verifies the forwarded JWT itself (signature against the
provider's JWKS, issuer, audience) rather than trusting claim headers set by
Envoy. That costs a cached key lookup, keeps a mis-routed or directly reached
pod from accepting forged identity, and means removing Envoy changes nothing
in the server. Trusted headers remain available as a configured alternative.
Authentication sits behind an `Authenticator` trait in `catalog-auth` that
returns a principal: a user or a source.

## Wire protocol: protobuf, served as gRPC and gRPC-Web

| Option | Why not chosen |
|---|---|
| **gRPC + gRPC-Web, one `.proto` contract** | chosen |
| Connect protocol | attractive (JSON and binary from one schema), but the Rust server side is young; revisit later |
| CBOR or MessagePack over REST | no shared schema across languages |
| bincode or postcard | Rust only; feeders may not be |
| Cap'n Proto or FlatBuffers | weak web and mobile support; zero-copy is not needed at this scale |

Feeders and native apps use gRPC; browsers use gRPC-Web (server streaming
only), from the same port via tonic and tonic-web. Mobile apps generate Swift
and Kotlin clients from the same files. The MCP server speaks JSON-RPC, as
the MCP specification requires, and is its own binary over the Rust client.

Resource properties are `google.protobuf.Struct`. Kinds are data, so
properties cannot have a static protobuf type; `Struct` is understood by
every protobuf runtime. Everything around them (ref, kind, identifier,
title, owners, freshness, version, redacted keys) is typed.

## GraphQL is deferred

The service catalog design names GraphQL for reads. Typed RPCs (`Get`,
`Search`, `Context`, `WhoOwns`, `Neighbourhood`, `ChangesSince`) cover the
documented use cases. A GraphQL layer can be added later as its own crate.

## Feeders write through the API, as sources

Feeders are standalone applications. They authenticate with a
client-credentials JWT from the identity provider, the server maps that
token to a `source`, and writes go through `catalog.ingest` on the feeder's
behalf. Feeders hold no database credentials. This also answers the data
store's open question on binding a connector to its source: the binding is
made at the API.

Writes are unary `Ingest` calls of up to 1000 observations, each one
transaction, within a run (`StartRun`, `Ingest`, …, `FinishRun`, or
`AbortRun`). A client stream was the first plan; unary batches won because
a retry or an error then covers exactly one batch, and resending a batch is
safe since every write is an upsert. `catalog-feeder` wraps the run
lifecycle, batching and retries.

A run belongs to the source that started it. The database checks this
(`catalog.claim_run`, migration 0008) before a batch is written to a run or
a run is finished: otherwise one feeder could inflate another source's run
count and defeat its guard against mass deletion.

Feeders that both listen (webhooks, delta queries, watches) and scan
(migration 0009, "Feeder modes" in the platform's service catalog design):

- Every observation and retraction carries `observed_at`, and the database
  ignores ones older than the source's last word on the resource. The SDK
  stamps them when they are created, which is just after the feeder read
  the state.
- A batch can carry retractions and cursor updates, all in one
  transaction, so a stored cursor is never ahead of the writes it covers.
- At most one full run per source is running (a partial unique index, and
  `ALREADY_EXISTS` from `StartRun`). Replicas don't need leader election.
- `claim_run` now locks the run `FOR NO KEY UPDATE` instead of `FOR
  SHARE`. Two batches for the same run could otherwise deadlock when both
  upgrade their lock to update the run's counters.

## Internal consumers read the database directly

`openfga-sync`, scorecards and the Kafka relay read `catalog.change_log`
through `catalog.poll_changes` with the consumer role, as the data store
specifies. The API streams only the user-filtered `api.change` view, for user
interfaces.

## A token's subject maps to the user's external id

The verified token's `sub` claim is matched to the `external_id` of a `user`
resource, which gives the viewer ref. Emails change; the subject does not.
The match is per identity source (`CATALOG_IDENTITY_SOURCE`): only external
ids reported by the identity provider's connector count, so another source
can't make a subject into a login.

## Health follows the database; liveness doesn't

Readiness is the gRPC health status of `catalog.v1.CatalogService`, which
follows a database ping. Liveness is the overall status, which stays
SERVING: a database outage takes pods out of rotation rather than
restarting them all at once.

## One HTTPRoute with an h2c backend, not a GRPCRoute

The local environment exposes the server with an `HTTPRoute` to a Service
whose port is `appProtocol: kubernetes.io/h2c`. Native gRPC and gRPC-Web
(which browsers may send over HTTP/1.1) then share one route and one
hostname; a `GRPCRoute` would match native gRPC only.

## sqlx for database access

Most calls are typed function calls. sqlx's offline mode keeps builds from
needing a database.

## The schema moves here

The SQL in `platform/demos/data-store/sql` moves into `migrations/`, owned
by `catalog-store`. The platform demo then loads the schema from this
repository.

## Crates

```
catalog-server ─► catalog-service ─► catalog-auth ─┐
                         │       └──► catalog-store ┼─► catalog-core
                         └──────────► catalog-proto │
catalog-feeder ─► catalog-client ──► catalog-proto  │
                         └──────────────────────────┘
catalog-feeder-{zitadel,kubernetes,registry,github,openbao} ─► catalog-feeder (service), catalog-openbao
catalog-server ─► catalog-openbao
catalog-ui ─► catalog-proto (no tonic)   embedded by catalog-server --features ui
```

`catalog-core` and `catalog-proto` have no server or database dependencies,
so feeders and WebAssembly front ends can use them. Each boundary has a
reason:

- `proto` and `core` are what clients depend on;
- `auth` is where TLS-adjacent and OIDC work lands when it moves into the
  server;
- `store` holds the viewer-scoped transaction rule;
- `feeder` keeps run, batch and retry logic out of each feeder;
- `server` is the only crate that knows about listeners;
- `openbao` is the one place that logs in to OpenBao and holds secrets;
- each feeder (`feeder-zitadel`, …) is its own crate and binary, so a
  source's API client never reaches the server;
- `ui` runs in the browser; the server only embeds its built files.

Planned: `catalog-mcp` (MCP server) and `catalog-actions` (self-service
actions, the only crate that calls OpenFGA).

## Secrets come from OpenBao, not Kubernetes Secrets or the environment

The server and the feeders log in to OpenBao with Kubernetes auth and read
their secrets into memory at start-up: the database URL, the OIDC settings,
a feeder's client credentials.

- A Kubernetes Secret is plain text to anyone who may read Secrets in the
  namespace, and to etcd backups.
- Environment variables are readable through `/proc/<pid>/environ`, are
  inherited by child processes, and appear in `kubectl describe` and crash
  reports.
- With Kubernetes auth the pod proves who it is with a short-lived projected
  ServiceAccount token (audience `openbao`, 10 minutes), and gets an OpenBao
  token (10 minutes) whose policy reads only that workload's paths.
  Nothing secret is configured, mounted or written.

Alternatives considered: the OpenBao Agent sidecar and the Secrets Store CSI
driver write the secret to an in-memory file in the pod, which any process
in the pod can read, and need components localenv doesn't have. Encrypting
Secrets at rest protects etcd, not the API. Federated workload identity
(ZITADEL accepting the pod's token) would remove the stored secret
altogether, but ZITADEL doesn't offer it for service accounts.

A feeder re-reads its credentials when the identity provider refuses them,
so rotating a secret needs no restart. Settings that aren't secret (URLs,
intervals) stay in the environment; the server still accepts every setting
from the environment when `CATALOG_OPENBAO_ADDR` is unset, for tests and
other deployments.

## The UI: WebAssembly, served and signed in by the server

The UI (`catalog-ui`) is Rust compiled to WebAssembly, with no UI framework
and no JavaScript packages: `wasm-bindgen`, `web-sys`, `js-sys`, and the
protobuf types from `catalog-proto` built without tonic (feature `services`
off: 15 crates instead of 44). It speaks gRPC-Web with `fetch`, so the API
it uses is the one every client uses. The design and why:
[platform `docs/catalog-ui`](https://github.com/int32ltd/platform/tree/main/docs/catalog-ui).

The server is also the UI's OIDC client (a backend for frontend), rather
than Envoy Gateway's OIDC filter, because that filter reads its client
secret from a Kubernetes Secret, and this repository keeps secrets in
OpenBao only. The browser holds a random cookie; the tokens stay on the
server, encrypted, in schema `session`, which the API roles can't read. The
cookie works only for the read API and only from the UI's origin, so
another site can't make the browser call the catalog with it, and a
browser session can never write as a source.

One origin for the UI, sign-in and the API: no CORS, `SameSite=Strict`, and
a Content Security Policy of `'self'` (plus `'wasm-unsafe-eval'` to run
WebAssembly).

## ZITADEL: events poll now, webhooks planned

The ZITADEL feeder polls the events API every 30 seconds, plus an hourly full
scan. ZITADEL v4 can also push: Actions v2 sends matching events to a
webhook. That is planned, not built; checked against the v4.19.2 source:

- **Setup.** A target (`POST /v2/actions/targets`, returns a signing key)
  and an execution on an event prefix (`PUT /v2/actions/executions`,
  condition `{"event": {"group": "user"}}`). The group is a plain string
  prefix, so `user` also matches `user.grant.*`. Needs
  `action.target.write` and `action.execution.write`.
- **Request.** `POST`, JSON: `aggregateID`, `aggregateType`, `event_type`,
  `sequence`, `created_at`, `userID` (who made the change), `event_payload`.
- **Signature.** Header `ZITADEL-Signature: t=<unix>,v1=<hex>` (not
  `X-ZITADEL-Signature`, as the API reference says), HMAC-SHA256 over
  `<t>.<raw body>`. ZITADEL's own check allows 300 s of skew. One `v1` per
  active key during rotation.
- **Delivery is best effort.** One worker, no retries: a refused, failed or
  timed-out call is logged and dropped; a job older than 5 minutes is
  cancelled. An event during a feeder restart is lost.

So webhooks can't replace the poll. The plan, when latency matters:

1. A `ZitadelSignature` verifier next to `HmacSha256` (timestamp and
   multi-signature aware), and a webhook handler that re-reads the changed
   user or grant (an event is a hint).
2. A Service for the feeder, so ZITADEL can reach it in the cluster.
3. `setup.sh` creates the target and execution and pipes the signing key
   into OpenBao, like the client secret.
4. The poll stays as the safety net, every 5 minutes instead of 30 s; the
   hourly scan stays.

The receiver must ignore changes it causes itself if it ever writes back to
ZITADEL: nothing filters them.

## Platform feeders: plain HTTP, and watches as long polls

The Kubernetes, registry, GitHub and OpenBao feeders call their APIs with
`reqwest` and `serde_json`, not client libraries (`kube`, `octocrab`,
`oci-client`): each needs a handful of read calls, and a client library
would add more crates than the feeder has lines.

A Kubernetes watch runs as a `Poller` whose poll holds the watch open until
changes arrive (or 50 seconds pass) and returns them with the new
`resourceVersion` as the cursor; `410 Gone` asks for a full scan, as the
feeder modes describe. The runtime needed no new mode for it. Services'
`selects` links come from a cache of the listed workloads, so a fresh
process scans before it watches.

Shared feeder plumbing (settings, OpenBao credentials, logging, shutdown)
is `catalog_feeder::service`, behind the `service` feature, so a feeder
binary is its source plus a short `main`.

## Open

- Whether a Rust UI (Leptos, Dioxus, Tauri) shares crates with the server.
  Either way, `catalog-core` and `catalog-proto` stay free of I/O, so it
  stays possible.
