# SQL tests

| File | What it is |
|---|---|
| `ci-setup.sql` | creates the owner, database and roles on a throwaway server, as the local environment does |
| `seed.sql` | platform configuration and the worked example (people, groups, teams, systems, components, infrastructure), all written through `catalog.ingest` |
| `invariants.sql` | invariant checks over the seeded database; one transaction, rolled back |

CI runs them in this order around `cargo test`, which applies the migrations
(`crates/catalog-store/tests/migrations.rs`). The seed is test data, not part
of the schema.
