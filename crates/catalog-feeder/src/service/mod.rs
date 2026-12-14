//! What every feeder binary does around its source (feature `service`):
//! configuration shared by all feeders, credentials from OpenBao, the
//! catalog connection, logging and shutdown.
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use catalog_feeder::service::{Settings, init_logging, shutdown_signal};
//!
//! let settings = Settings::from_env("github")?;
//! init_logging(settings.json_logs);
//! let started = settings.start().await?;
//! catalog_feeder::Runtime::new(started.feeder.clone())
//!     // .scan_every(settings.scan_interval, my_source)
//!     .run(shutdown_signal())
//!     .await;
//! # Ok(()) }
//! ```
//!
//! No secret is configured through the environment: a feeder logs in to
//! OpenBao with its ServiceAccount (Kubernetes auth) and reads its ZITADEL
//! service account's `client_id` and `client_secret` into memory.

mod credentials;

use std::sync::Arc;
use std::time::Duration;

use catalog_openbao::OpenBao;
pub use credentials::{OpenBaoCredentials, token_endpoint};

use crate::Feeder;

/// Settings every feeder reads from its environment. None is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The feeder's name, as in `catalog-feeder-<name>`: the default
    /// OpenBao role and credentials path derive from it.
    pub name: String,
    /// The catalog API.
    pub catalog_url: String,
    /// ZITADEL's issuer URL: catalog tokens come from it.
    pub issuer: String,
    /// The catalog's ZITADEL project id (catalog tokens need it in their
    /// audience); `None`: key `catalog_project_id` of the credentials.
    pub catalog_project_id: Option<String>,
    /// OpenBao's address.
    pub openbao_addr: String,
    /// The OpenBao Kubernetes auth role.
    pub openbao_role: String,
    /// The KV v2 path (mount `secret`) with `client_id` and `client_secret`.
    pub openbao_credentials_path: String,
    /// Where the projected ServiceAccount token is; `None` for the default.
    pub openbao_jwt_path: Option<String>,
    /// How often to scan in full.
    pub scan_interval: Duration,
    /// How often to poll, for feeders that poll.
    pub poll_interval: Duration,
    /// Log JSON lines.
    pub json_logs: bool,
}

/// What [`Settings::start`] set up.
pub struct Started {
    /// The catalog connection, writing as this feeder's source.
    pub feeder: Feeder,
    /// OpenBao, logged in as this feeder, for other secrets it needs.
    pub bao: Arc<OpenBao>,
    /// The issuer's token endpoint.
    pub token_url: String,
}

impl std::fmt::Debug for Started {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Started")
            .field("token_url", &self.token_url)
            .finish_non_exhaustive()
    }
}

impl Settings {
    /// Reads the settings of feeder `name` from the environment.
    pub fn from_env(name: &str) -> Result<Self, String> {
        Self::from_vars(name, 3600, 30, |k| std::env::var(k).ok())
    }

    /// Reads the settings through `var`, with default intervals.
    ///
    /// | Variable | Default | Meaning |
    /// |---|---|---|
    /// | `CATALOG_URL` | required | the catalog API |
    /// | `ZITADEL_ISSUER` | required | ZITADEL's issuer URL |
    /// | `CATALOG_PROJECT_ID` | key `catalog_project_id` of the credentials | the catalog's ZITADEL project |
    /// | `OPENBAO_ADDR` | required | OpenBao |
    /// | `OPENBAO_ROLE` | `catalog-feeder-<name>` | Kubernetes auth role |
    /// | `OPENBAO_CREDENTIALS_PATH` | `catalog/feeders/<name>` | KV v2 path of `client_id`, `client_secret` |
    /// | `OPENBAO_JWT_PATH` | `/var/run/secrets/openbao/token` | the projected ServiceAccount token |
    /// | `SCAN_INTERVAL_SECS` | per feeder | full scans |
    /// | `POLL_INTERVAL_SECS` | per feeder | polls |
    /// | `LOG_FORMAT` | text | `json` for JSON lines |
    pub fn from_vars(
        name: &str,
        scan_secs: u64,
        poll_secs: u64,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let get = |k: &str| var(k).filter(|v| !v.trim().is_empty());
        let required = |k: &str| get(k).ok_or_else(|| format!("{k} is required"));
        Ok(Self {
            name: name.to_owned(),
            catalog_url: required("CATALOG_URL")?,
            issuer: required("ZITADEL_ISSUER")?,
            catalog_project_id: get("CATALOG_PROJECT_ID"),
            openbao_addr: required("OPENBAO_ADDR")?,
            openbao_role: get("OPENBAO_ROLE").unwrap_or_else(|| format!("catalog-feeder-{name}")),
            openbao_credentials_path: get("OPENBAO_CREDENTIALS_PATH")
                .unwrap_or_else(|| format!("catalog/feeders/{name}")),
            openbao_jwt_path: get("OPENBAO_JWT_PATH"),
            scan_interval: secs(&var, "SCAN_INTERVAL_SECS", scan_secs)?,
            poll_interval: secs(&var, "POLL_INTERVAL_SECS", poll_secs)?,
            json_logs: get("LOG_FORMAT").as_deref() == Some("json"),
        })
    }

    /// The scope for catalog tokens: the catalog's project in the audience.
    pub fn catalog_scope(project_id: &str) -> String {
        format!("openid urn:zitadel:iam:org:project:id:{project_id}:aud")
    }

    /// Logs in to OpenBao, reads the credentials and connects to the
    /// catalog. Fails at start-up on a wrong role, policy or path.
    pub async fn start(&self) -> Result<Started, Box<dyn std::error::Error>> {
        let mut bao = OpenBao::kubernetes(&self.openbao_addr, &self.openbao_role);
        if let Some(path) = &self.openbao_jwt_path {
            bao = bao.with_jwt_path(path);
        }
        let bao = Arc::new(bao);
        let token_url = token_endpoint(&self.issuer).await?;
        let project_id = match &self.catalog_project_id {
            Some(id) => id.clone(),
            None => bao
                .read(&self.openbao_credentials_path)
                .await?
                .get("catalog_project_id")
                .map(|v| v.expose().to_owned())
                .ok_or_else(|| {
                    format!(
                        "set CATALOG_PROJECT_ID, or key catalog_project_id in OpenBao secret/{}",
                        self.openbao_credentials_path
                    )
                })?,
        };
        let tokens = OpenBaoCredentials::new(
            bao.clone(),
            &self.openbao_credentials_path,
            &token_url,
            Self::catalog_scope(&project_id),
        );
        tokens.load().await?;
        let feeder = Feeder::connect(self.catalog_url.clone(), tokens).await?;
        Ok(Started {
            feeder,
            bao,
            token_url,
        })
    }
}

/// A positive number of seconds from `k`, or `default`.
pub fn secs(
    var: &impl Fn(&str) -> Option<String>,
    k: &str,
    default: u64,
) -> Result<Duration, String> {
    match var(k).filter(|v| !v.trim().is_empty()) {
        None => Ok(Duration::from_secs(default)),
        Some(v) => v
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("{k} must be a positive number of seconds")),
    }
}

/// Completes on Ctrl-C or SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
}

/// Logs to stderr, filtered by `RUST_LOG` (default `info`), as text or JSON
/// lines.
pub fn init_logging(json: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt = tracing_subscriber::fmt().with_env_filter(filter);
    if json {
        fmt.json().init();
    } else {
        fmt.init();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(k: &str) -> Option<String> {
        match k {
            "CATALOG_URL" => Some("http://catalog:8080".into()),
            "ZITADEL_ISSUER" => Some("https://auth.dev.test".into()),
            "OPENBAO_ADDR" => Some("http://openbao.openbao.svc:8200".into()),
            _ => None,
        }
    }

    #[test]
    fn defaults_derive_from_the_feeder_name() {
        let s = Settings::from_vars("github", 3600, 120, vars).unwrap();
        assert_eq!(s.openbao_role, "catalog-feeder-github");
        assert_eq!(s.openbao_credentials_path, "catalog/feeders/github");
        assert_eq!(s.poll_interval, Duration::from_secs(120));
        let err = Settings::from_vars("github", 1, 1, |k| {
            if k == "SCAN_INTERVAL_SECS" {
                Some("soon".into())
            } else {
                vars(k)
            }
        })
        .unwrap_err();
        assert!(err.contains("SCAN_INTERVAL_SECS"));
        assert!(Settings::from_vars("x", 1, 1, |_| None).is_err());
    }
}
