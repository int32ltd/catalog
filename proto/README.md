# Protobuf contract

The `.proto` files here are the catalog API's contract. They are compiled by
`crates/catalog-proto` (with [protox](https://crates.io/crates/protox), so no
`protoc` is needed), and other languages (feeders, mobile apps) generate
their clients from the same files.

| File | What it holds |
|---|---|
| [`catalog/v1/resource.proto`](./catalog/v1/resource.proto) | `Resource`, `Freshness`, `Link`: the shapes of the `api.resource` and `api.link` views |
| [`catalog/v1/catalog_service.proto`](./catalog/v1/catalog_service.proto) | `CatalogService`: `GetResource`, `SearchResources`, `WhoOwns`, `GetContext`, and the error codes |
| [`catalog/v1/ingest_service.proto`](./catalog/v1/ingest_service.proto) | `IngestService`, for feeders: runs (`StartRun`, `FinishRun`, `AbortRun`), `Ingest` batches and `Retract` |

Rules for changing them:

- **`v1` only grows.** Add fields and RPCs; never renumber, retype or reuse a
  field number. Removing a field means `reserved` for its number and name.
  A breaking change is a new package, `catalog.v2`, served alongside.
- **Visibility is not an error.** A resource the viewer may not see is
  `NOT_FOUND`, never `PERMISSION_DENIED`, so the API doesn't confirm that it
  exists.
- **Zero means default.** Numeric limits treat 0 as "use the default", so a
  client that never sets them gets sensible behaviour. Where 0 is a
  meaningful value (`GetContextRequest.depth`), the field is `optional`.
- Names follow the [Google API style](https://google.aip.dev/): `VerbNoun`
  RPCs, one request and one response message per RPC.
