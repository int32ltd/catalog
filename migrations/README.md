# Migrations

The catalog's PostgreSQL schema, applied by sqlx and embedded in
`catalog-store` (`catalog_store::MIGRATOR`). Moved from
[`platform/demos/data-store/sql`](https://github.com/int32ltd/platform/tree/main/demos/data-store/sql);
the design is in [`platform/docs/data-store`](https://github.com/int32ltd/platform/tree/main/docs/data-store).

| Migration | Holds |
|---|---|
| `0001_roles.sql` | checks the `<owner>_api`, `_ingest`, `_consumer`, `_auditor` roles exist and the owner may `SET ROLE` to them |
| `0002_schema.sql` | schemas, types, tables, indexes, change-log partitions |
| `0003_graph.sql` | link integrity, ownership resolution, property merge |
| `0004_write.sql` | `catalog.ingest`, `retract`, runs, the outbox |
| `0005_access.sql` | `authz` projections, the `api` read surface, privileges |
| `0006_serialize_membership_refresh.sql` | membership rebuilds run one at a time (concurrent privileged-link writes no longer collide) |
| `0007_api_lookups.sql` | `api.who_owns_paths` (ownership paths as arrays) and `api.user_for_subject` (token subject to user) |
| `0008_run_ownership.sql` | `catalog.claim_run` (a run belongs to the source that started it) and `catalog.fail_run` |
| `0009_feeder_modes.sql` | ordering by `observedAt` (`source_retraction`), cursors (`source_cursor`), one running full run per source, idle runs failed, `resources_changed` |

Rules:

- Run as the database owner, which is not a superuser. The four roles must
  exist first: on the local environment they come from `databaseRoles` in
  `.localenv.yaml`; elsewhere create them `NOLOGIN` and grant them to the
  owner `WITH SET TRUE`.
- A merged migration never changes (sqlx checks each one's checksum). Change
  the schema with a new file.
- A change to the schema's shape also updates the schema page and
  `docs/data-store/reference.md` in int32ltd/platform.
