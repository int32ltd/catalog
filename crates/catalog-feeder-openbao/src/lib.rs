//! Feeds OpenBao's metadata into the catalog, as the source `openbao`.
//! Never a secret's value: its policy only allows `list` and reads of
//! metadata, policies and roles.
//!
//! | Kind | Identifier | Links |
//! |---|---|---|
//! | `openbao_secret` | `secret/<path>` (KV v2 mount and path) | |
//! | `openbao_policy` | the policy's name | `grants` (secrets it names exactly) |
//! | `openbao_role` | `kubernetes/<role>` | `policies`, `serviceAccounts` (`k8s_service_account`s it is bound to) |
//!
//! With the Kubernetes feeder's links, the catalog can answer "which
//! workloads can read this secret": workload → ServiceAccount → role →
//! policy → secret. A policy path with a wildcard is kept in the policy's
//! `rules`, but links nothing.
//!
//! Full scans every few minutes: OpenBao has no change feed short of its
//! audit log.

pub mod model;
pub mod source;

pub use source::OpenBaoSource;
