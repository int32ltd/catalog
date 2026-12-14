//! Feeds a Kubernetes cluster into the catalog, as the source `kubernetes`.
//!
//! What it writes (refs start with the cluster's name, so several clusters
//! can feed one catalog):
//!
//! | Kind | From | Links |
//! |---|---|---|
//! | `k8s_cluster` | `/version` | |
//! | `k8s_namespace` | namespaces | `cluster` |
//! | `k8s_workload` | Deployments, StatefulSets, DaemonSets | `namespace`, `serviceAccount`, `images` (digest-pinned `oci_image`s) |
//! | `k8s_service` | Services | `namespace`, `selects` (workloads whose pod labels match) |
//! | `k8s_service_account` | ServiceAccounts | `namespace` |
//! | `k8s_route` | Gateway API HTTPRoutes | `namespace`, `backends` (services) |
//! | `tls_certificate` | cert-manager Certificates | `namespace` |
//! | `k8s_external_secret` | External Secrets | `namespace`, `reads` (`openbao_secret`s) |
//! | `postgres_cluster` | CloudNativePG Clusters | `namespace` |
//!
//! It never reads Secrets, and its ClusterRole doesn't allow it to.
//!
//! How it stays current: one Kubernetes watch per kind of object, from the
//! position a list returned, written as changes arrive (a deletion is a
//! retraction). The position is the stream's cursor in the catalog; when the
//! API server no longer has it (`410 Gone`), a full scan lists again. An
//! hourly full scan is the safety net. A kind the cluster doesn't serve (a
//! CRD that isn't installed) is skipped.

pub mod kube;
pub mod model;
pub mod source;

pub use kube::Kube;
pub use source::KubeSource;
