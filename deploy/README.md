# Deploy

The server is one container: `catalog-server`, built by the repository's
[`Dockerfile`](../Dockerfile) on Debian and run on distroless Debian
(`gcr.io/distroless/cc-debian13:nonroot`, pinned by digest). It listens on
one port for gRPC, gRPC-Web, gRPC health and reflection. TLS and browser
login belong to the gateway in front of it.

| Folder | What it is |
|---|---|
| [`local/`](./local) | the local kind environment (localenv): Deployment and Service, applied by `localenv apps deploy` |

## Local environment

[`.localenv.yaml`](../.localenv.yaml) asks for:

- database `catalog` with its four roles (`catalog_api`, …);
- a ZITADEL client (Secret `catalog-oidc`): the issuer and the audiences
  tokens are checked against;
- the route `https://catalog.dev.test` → Service `catalog:8080`.

```
localenv apps apply .     # namespace, database and roles, OIDC client, route
localenv apps image .     # build and push the image
localenv apps deploy .    # deploy/local, pinned to the pushed digest
```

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

The database starts empty: migrations run at start-up (`CATALOG_MIGRATE`),
but nothing is seeded. Until a `zitadel` identity source reports users, every
token is valid but maps to no user, so calls return `PERMISSION_DENIED`.

## Configuration

Environment variables, read once at start-up:

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL` | required | PostgreSQL URL of the database owner |
| `CATALOG_DATABASE_CA_FILE` | unset | CA certificate for the database server; when set, TLS is `verify-full` |
| `CATALOG_MIGRATE` | `false` | apply migrations before serving (safe with several replicas: sqlx takes an advisory lock) |
| `CATALOG_LISTEN` | `0.0.0.0:8080` | address for gRPC and gRPC-Web |
| `CATALOG_AUTH` | `jwt` | `jwt`: verify bearer tokens; `trusted-header`: trust a subject header set by the gateway |
| `CATALOG_JWT_ISSUER` | required for `jwt` | expected `iss`; keys are found by OIDC discovery |
| `CATALOG_JWT_AUDIENCES` | required for `jwt` | comma-separated accepted `aud` values |
| `CATALOG_JWT_JWKS_URL` | discovery | key set URL, if discovery isn't wanted |
| `CATALOG_TRUSTED_SUBJECT_HEADER` | `x-jwt-sub` | header with the verified subject, for `trusted-header` |
| `CATALOG_SOURCE_CLIENTS` | empty | `subject=source,…`: token subjects that are feeders writing as a source |
| `CATALOG_IDENTITY_SOURCE` | `entra-id` | the source whose external ids are users' token subjects |
| `CATALOG_STATEMENT_TIMEOUT_MS` | `5000` | per-statement limit for reads |
| `CATALOG_DB_MAX_CONNECTIONS` | `10` | pool size |
| `CATALOG_LOG_FORMAT` | text | `json` for JSON lines |
| `RUST_LOG` | `info` | log filter |
| `SSL_CERT_FILE` | system roots | CA bundle for fetching the issuer's keys |

## Probes

Use Kubernetes gRPC probes against the standard health service:

- readiness: service `catalog.v1.CatalogService`. It is NOT_SERVING while the
  database doesn't answer, so the pod leaves rotation without restarting;
- liveness: the overall status (service `""`), which stays SERVING while the
  process runs.

On SIGTERM the server stops accepting connections, finishes in-flight
requests, and closes the pool.
