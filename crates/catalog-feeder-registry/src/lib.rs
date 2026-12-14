//! Feeds an OCI registry (the distribution API, as zot serves it) into the
//! catalog, as the source `registry`.
//!
//! | Kind | Identifier | Links |
//! |---|---|---|
//! | `oci_repository` | `registry.dev.test/catalog` | |
//! | `oci_image` | `registry.dev.test/catalog@sha256:…` | `repository`, `sourceRepository` (`git_repository`) |
//!
//! An image's `revision` is its `org.opencontainers.image.revision` label,
//! or the commit in a `git-<sha>` tag; `sourceRepository` comes from the
//! `org.opencontainers.image.source` label when it names a GitHub
//! repository. A Kubernetes workload running a digest-pinned image links to
//! the same `oci_image`, so the catalog can answer "what code runs here".
//!
//! Full scans only, every few minutes: the registry is small and has no
//! change feed. Credentials (a read-only robot) come from OpenBao.

pub mod model;
pub mod source;

pub use source::{Registry, RegistrySource};
