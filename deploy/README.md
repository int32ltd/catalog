# Deploy

One image holds the server (`catalog-server`, the entrypoint) and the
feeders (`catalog-feeder-zitadel`), built by the repository's
[`Dockerfile`](../Dockerfile) on Debian and run on distroless Debian
(`gcr.io/distroless/cc-debian13:nonroot`, pinned by digest). The server
listens on one port for gRPC, gRPC-Web, gRPC health and reflection. TLS and browser
login belong to the gateway in front of it.

| Folder | What it is |
|---|---|
| [`local/`](./local) | the local kind environment (localenv): server and feeder Deployments, Service, ServiceAccounts, applied by `localenv apps deploy` |
| [`openbao/`](./openbao) | `setup.sh`: OpenBao roles and policies, the feeder's ZITADEL account and secret |
| [`bootstrap/`](./bootstrap) | SQL for a fresh database: the built-in kinds and the `zitadel` source |

## Local environment

[`.localenv.yaml`](../.localenv.yaml) asks for:

- database `catalog` with its four roles (`catalog_api`, …);
- a ZITADEL client: the issuer and the audiences tokens are checked against;
- the route `https://catalog.dev.test` → Service `catalog:8080`.

[`local/`](./local) runs six Deployments from the one image: the server and
five feeders. None gets a secret from Kubernetes or the environment; see
[Secrets](#secrets).

| Feeder | Source | What it writes | How it stays current |
|---|---|---|---|
| `catalog-feeder-zitadel` | `zitadel` | users, identity groups, ZITADEL projects, OIDC clients | events poll (30 s), hourly scan |
| `catalog-feeder-kubernetes` | `kubernetes` | the cluster, namespaces, workloads, services, service accounts, HTTP routes, certificates, external secrets, Postgres clusters | watches, hourly scan |
| `catalog-feeder-registry` | `registry` | image repositories and images (revision, source repository) | scan every 5 minutes |
| `catalog-feeder-github` | `github` | `int32ltd`'s repositories (an organisation's or a person's) | events poll (2 minutes), hourly scan |
| `catalog-feeder-openbao` | `openbao` | secret paths and versions (never values), policies, Kubernetes auth roles | scan every 5 minutes |

Together they link: hostname → route → service → workload → image → git
repository, and workload → service account → OpenBao role → policy →
secret. What each writes in detail: each feeder crate's documentation.

First time, in this order:

```
localenv apps apply .            # namespace, database and roles, OIDC client, route
deploy/openbao/setup.sh          # OpenBao roles and policies, the feeders' ZITADEL accounts,
                                 # the UI's sign-in client, the session key
localenv apps image .            # build and push the image
localenv apps deploy .           # deploy/local, pinned to the pushed digest

# Once the server is ready (it applies the migrations): the kinds and
# sources the feeder needs. Safe to re-run.
kubectl -n postgres exec -i \
  "$(kubectl -n postgres get pod -l cnpg.io/cluster=postgres,cnpg.io/instanceRole=primary -o name)" \
  -c postgres -- psql -X -q -v ON_ERROR_STOP=1 -d catalog < deploy/bootstrap/zitadel.sql
# … and the same with deploy/bootstrap/platform.sql: the other feeders' kinds and sources.
```

`setup.sh` needs the localenv repository (`LOCALENV_DIR`, default
`~/projects/F28956/kind`) for OpenBao's root token and ZITADEL admin access.
Both stay in the script's shell. It is safe to re-run; what it does is listed
at its top.

The feeders may restart a few times until the bootstrap is done, because
the catalog refuses writes from an unknown source. Then:

```
localenv apps logs catalog       # or: kubectl -n catalog logs deploy/catalog-feeder-zitadel
```

shows a full scan, then an events poll every 30 seconds. Open
`https://catalog.dev.test`: it sends you to ZITADEL to sign in and back to
the UI. Your ZITADEL user is a catalog user, a member of the
`identity_group:<project id>:<role>` groups you hold.

### The UI

The server serves the UI (`crates/catalog-ui`, Rust compiled to
WebAssembly) and signs people in itself, as a confidential OIDC client:

| Path | What |
|---|---|
| `/`, `/o/…` | the UI's page; the UI routes in the browser |
| `/assets/…` | the UI's files, named by content hash, cached for a year |
| `/auth/login?return=/o/…` | starts sign-in (code flow with PKCE) |
| `/auth/callback` | ZITADEL's redirect; sets cookie `__Host-catalog-session` |
| `/auth/session` | who is signed in (JSON), or 401 |
| `/auth/logout` (POST) | ends the session, then ZITADEL's end-session page |

Tokens stay on the server, encrypted (AES-256-GCM) in schema `session` of
the catalog database; the browser only has a random cookie. A UI call to
`/catalog.v1.CatalogService/*` from the same origin with the cookie gets the
session's access token, refreshed when it is about to expire. The cookie is
never used for `IngestService`, or from another origin. Why: the
[UI's reference](https://github.com/int32ltd/platform/tree/main/docs/catalog-ui).

To build the UI outside the image: `crates/catalog-ui/build.sh` (needs the
`wasm32-unknown-unknown` target and `wasm-bindgen-cli` at the version in
`Cargo.lock`), then `cargo build -p catalog-server --features ui`.

The Service port is `appProtocol: kubernetes.io/h2c`, so Envoy Gateway
speaks HTTP/2 to the pod. Native gRPC needs that; gRPC-Web from browsers
reaches Envoy over HTTP/1.1 or HTTP/2 and passes through. With the CA
trusted on the host:

```
grpcurl catalog.dev.test:443 list                                 # reflection
grpcurl catalog.dev.test:443 grpc.health.v1.Health/Check
grpcurl -H "authorization: Bearer $TOKEN" -d '{"ref": "component:checkout-service"}' \
  catalog.dev.test:443 catalog.v1.CatalogService/GetResource
```

## Secrets

Each workload logs in to OpenBao with Kubernetes auth and reads its secrets
into memory at start-up (why: [decisions](../docs/decisions.md#secrets-come-from-openbao-not-kubernetes-secrets-or-the-environment)).

1. The pod has a projected ServiceAccount token, audience `openbao`, valid
   10 minutes, mounted at `/var/run/secrets/openbao/token`. The usual
   Kubernetes API token is not mounted.
2. The workload sends it to `auth/kubernetes/login` with its role. OpenBao
   checks it with the Kubernetes API and returns a 10-minute OpenBao token.
3. The policy of that token reads only the workload's paths.

| Workload | ServiceAccount (ns `catalog`) | OpenBao role and policy | Reads (KV v2 mount `secret/`) |
|---|---|---|---|
| server | `catalog` | `catalog` | `postgres/apps/catalog` (`uri`), `zitadel/apps/catalog` (`issuer`, `project_id`, `client_id`), `catalog/server` (`source_clients`, `session_key`), `catalog/ui-oidc` (`client_id`, `client_secret`) |
| each feeder | `catalog-feeder-<name>` | `catalog-feeder-<name>` | `catalog/feeders/<name>` (`client_id`, `client_secret`, `catalog_project_id`; the GitHub feeder's may add `github_token`) |
| registry feeder | | | also `registry/robots/pull` (`username`, `password`: the registry's read-only robot) |
| OpenBao feeder | | | also list and read `secret/metadata/*`, `sys/policies/acl/*`, `auth/kubernetes/role/*`: metadata, never values |

`postgres/apps/catalog` and `zitadel/apps/catalog` are written by
`localenv apps apply`; the others by `deploy/openbao/setup.sh`.

The equivalent by hand, with `bao` logged in as an admin:

```
bao policy write catalog - <<'HCL'
path "secret/data/postgres/apps/catalog" { capabilities = ["read"] }
path "secret/data/zitadel/apps/catalog"  { capabilities = ["read"] }
path "secret/data/catalog/server"        { capabilities = ["read"] }
path "secret/data/catalog/ui-oidc"       { capabilities = ["read"] }
HCL
bao write auth/kubernetes/role/catalog \
  bound_service_account_names=catalog bound_service_account_namespaces=catalog \
  audience=openbao token_policies=catalog token_ttl=10m token_max_ttl=10m

bao policy write catalog-feeder-zitadel - <<'HCL'
path "secret/data/catalog/feeders/zitadel" { capabilities = ["read"] }
HCL
bao write auth/kubernetes/role/catalog-feeder-zitadel \
  bound_service_account_names=catalog-feeder-zitadel bound_service_account_namespaces=catalog \
  audience=openbao token_policies=catalog-feeder-zitadel token_ttl=10m token_max_ttl=10m
```

In ZITADEL, each feeder is a service account `catalog-feeder-<name>` with
JWT access tokens; its token's subject tells the catalog which source it
writes as (`source_clients`). Only `catalog-feeder-zitadel` has a role:
the instance's `IAM_OWNER_VIEWER` (read-only: users, project grants,
projects, events).

The Kubernetes feeder also reads the Kubernetes API, with its
ServiceAccount's own token and ClusterRole `catalog-feeder-kubernetes`
(get, list and watch on the kinds it records; not Secrets). Its client secret goes from ZITADEL's answer into
OpenBao on stdin, so it is never shown.

The UI signs in with ZITADEL web application `catalog-ui` in the catalog's
project: code flow with refresh tokens, client secret sent as HTTP basic
auth, redirect `https://catalog.dev.test/auth/callback`, JWT access tokens.
Its secret reaches OpenBao the same way. The session key is
`openssl rand -hex 32`, piped into OpenBao and created once: replacing it
signs everyone out.

**Rotating the feeders' secrets:** `deploy/openbao/setup.sh --rotate`.
ZITADEL revokes the old secret at once. The feeder keeps its current access
token until it expires, then is refused, re-reads OpenBao and carries on: no
restart.

**Rotating the database password:** change it in OpenBao and PostgreSQL,
then `kubectl -n catalog rollout restart deploy/catalog`. The server reads
it at start-up only.

**Leftovers:** `localenv apps apply` also syncs Secrets `catalog-db` and
`catalog-oidc` into the namespace for apps that want them. Nothing here
reads them. Until localenv can skip them, delete them after `apply` if they
shouldn't exist:
`kubectl -n catalog delete externalsecret catalog-db catalog-oidc`.

## Configuration

### Server

Environment variables, read once at start-up. With `CATALOG_OPENBAO_ADDR`
set, the secret ones come from OpenBao instead (they take precedence) and
are never put in the environment:

| Variable | Default | Meaning |
|---|---|---|
| `CATALOG_OPENBAO_ADDR` | unset | OpenBao, for example `http://openbao.openbao.svc:8200`. Unset: everything from the environment |
| `CATALOG_OPENBAO_ROLE` | `catalog` | Kubernetes auth role |
| `CATALOG_OPENBAO_JWT_PATH` | `/var/run/secrets/openbao/token` | projected ServiceAccount token |
| `CATALOG_OPENBAO_DATABASE_PATH` | `postgres/apps/catalog` | key `uri` → `DATABASE_URL`; empty: skip |
| `CATALOG_OPENBAO_OIDC_PATH` | `zitadel/apps/catalog` | keys `issuer` → `CATALOG_JWT_ISSUER`, `project_id`,`client_id` → `CATALOG_JWT_AUDIENCES`; empty or `CATALOG_AUTH=trusted-header`: skip |
| `CATALOG_OPENBAO_SETTINGS_PATH` | `catalog/server` | keys `source_clients` → `CATALOG_SOURCE_CLIENTS`, `session_key` → `CATALOG_SESSION_KEY`; may be absent; empty: skip |
| `CATALOG_OPENBAO_UI_OIDC_PATH` | `catalog/ui-oidc` | keys `client_id`, `client_secret` → `CATALOG_UI_CLIENT_ID`, `CATALOG_UI_CLIENT_SECRET`; read only with `CATALOG_PUBLIC_URL` |
| `DATABASE_URL` | required | PostgreSQL URL of the database owner |
| `CATALOG_DATABASE_CA_FILE` | unset | CA certificate for the database server; when set, TLS is `verify-full` |
| `CATALOG_MIGRATE` | `false` | apply migrations before serving (safe with several replicas: sqlx takes an advisory lock) |
| `CATALOG_LISTEN` | `0.0.0.0:8080` | address for gRPC and gRPC-Web |
| `CATALOG_AUTH` | `jwt` | `jwt`: verify bearer tokens; `trusted-header`: trust a subject header set by the gateway |
| `CATALOG_JWT_ISSUER` | required for `jwt` | expected `iss`; keys are found by OIDC discovery |
| `CATALOG_JWT_AUDIENCES` | required for `jwt` | comma-separated accepted `aud` values |
| `CATALOG_JWT_JWKS_URL` | discovery | key set URL, if discovery isn't wanted |
| `CATALOG_TRUSTED_SUBJECT_HEADER` | `x-jwt-sub` | header with the verified subject, for `trusted-header` |
| `CATALOG_PUBLIC_URL` | unset | the UI's origin, for example `https://catalog.dev.test`. Set: serve the UI and sign people in (needs `jwt` and the four below) |
| `CATALOG_UI_CLIENT_ID` | required for the UI | the UI's OIDC client |
| `CATALOG_UI_CLIENT_SECRET` | required for the UI | its secret |
| `CATALOG_PROJECT_ID` | required for the UI; from the OIDC path | the ZITADEL project the access token must be for (`urn:zitadel:iam:org:project:id:<id>:aud`) |
| `CATALOG_SESSION_KEY` | required for the UI | 64 hex digits: AES-256-GCM key for tokens at rest |
| `CATALOG_SOURCE_CLIENTS` | empty | `subject=source,…`: token subjects that are feeders writing as a source |
| `CATALOG_IDENTITY_SOURCE` | `entra-id` | the source whose external ids are users' token subjects |
| `CATALOG_STATEMENT_TIMEOUT_MS` | `5000` | per-statement limit for reads |
| `CATALOG_DB_MAX_CONNECTIONS` | `10` | pool size |
| `CATALOG_LOG_FORMAT` | text | `json` for JSON lines |
| `RUST_LOG` | `info` | log filter |
| `SSL_CERT_FILE` | system roots | CA bundle for fetching the issuer's keys |

### ZITADEL feeder

`catalog-feeder-zitadel` (same image, `command: [/usr/local/bin/catalog-feeder-zitadel]`).
None of its environment variables is a secret:

| Variable | Default | Meaning |
|---|---|---|
| `CATALOG_URL` | required | the catalog API, for example `http://catalog.catalog.svc:8080` |
| `ZITADEL_ISSUER` | required | ZITADEL's issuer URL; tokens come from it, and its API is read |
| `OPENBAO_ADDR` | required | OpenBao |
| `OPENBAO_ROLE` | `catalog-feeder-zitadel` | Kubernetes auth role |
| `OPENBAO_CREDENTIALS_PATH` | `catalog/feeders/zitadel` | KV v2 path with `client_id`, `client_secret`, `catalog_project_id` |
| `OPENBAO_JWT_PATH` | `/var/run/secrets/openbao/token` | projected ServiceAccount token |
| `CATALOG_PROJECT_ID` | key `catalog_project_id` | the catalog's ZITADEL project, for the catalog token's audience |
| `SCAN_INTERVAL_SECS` | `3600` | full scans: the safety net |
| `POLL_INTERVAL_SECS` | `30` | events polls: how quickly changes arrive |
| `LOG_FORMAT` | text | `json` for JSON lines |
| `SSL_CERT_FILE` | system roots | CA bundle for ZITADEL |
| `RUST_LOG` | `info` | log filter. Polls that change something log at info; polls that find nothing at trace (`RUST_LOG=info,catalog_feeder=trace,catalog_feeder_zitadel=trace`) |

What it writes and how it stays current: the crate documentation of
[`catalog-feeder-zitadel`](../crates/catalog-feeder-zitadel/src/lib.rs).

## Probes

Use Kubernetes gRPC probes against the standard health service:

- readiness: service `catalog.v1.CatalogService`. It is NOT_SERVING while the
  database doesn't answer, so the pod leaves rotation without restarting;
- liveness: the overall status (service `""`), which stays SERVING while the
  process runs.

On SIGTERM the server stops accepting connections, finishes in-flight
requests, and closes the pool.
