//! Configuration from environment variables. None of them is a secret: the
//! service account's credentials are read from OpenBao (see
//! [`credentials`](crate::credentials)).

use std::time::Duration;

/// What the feeder needs to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The catalog API, for example `http://catalog.catalog.svc:8080`.
    pub catalog_url: String,
    /// ZITADEL's issuer URL, for example `https://auth.dev.test`. Tokens
    /// come from it, and its API is read.
    pub issuer: String,
    /// The catalog's ZITADEL project id: catalog tokens need it in their
    /// audience. `None`: read key `catalog_project_id` from the credentials
    /// secret.
    pub catalog_project_id: Option<String>,
    /// OpenBao's address.
    pub openbao_addr: String,
    /// The OpenBao Kubernetes auth role to log in as.
    pub openbao_role: String,
    /// The KV v2 path (mount `secret`) with `client_id` and `client_secret`.
    pub openbao_credentials_path: String,
    /// Where the projected ServiceAccount token is; `None` for the default.
    pub openbao_jwt_path: Option<String>,
    /// How often to scan in full. Default 1 hour.
    pub scan_interval: Duration,
    /// How often to poll for events. Default 30 seconds.
    pub poll_interval: Duration,
    /// Log JSON lines.
    pub json_logs: bool,
}

impl Config {
    /// Reads the configuration through `var` (`std::env::var` in the binary).
    ///
    /// | Variable | Default | Meaning |
    /// |---|---|---|
    /// | `CATALOG_URL` | required | the catalog API |
    /// | `ZITADEL_ISSUER` | required | ZITADEL's issuer URL |
    /// | `CATALOG_PROJECT_ID` | key `catalog_project_id` of the credentials secret | the catalog's ZITADEL project |
    /// | `OPENBAO_ADDR` | required | OpenBao, for example `http://openbao.openbao.svc:8200` |
    /// | `OPENBAO_ROLE` | `catalog-feeder-zitadel` | Kubernetes auth role |
    /// | `OPENBAO_CREDENTIALS_PATH` | `catalog/feeders/zitadel` | KV v2 path of `client_id`, `client_secret` |
    /// | `OPENBAO_JWT_PATH` | `/var/run/secrets/openbao/token` | the projected ServiceAccount token |
    /// | `SCAN_INTERVAL_SECS` | 3600 | full scans |
    /// | `POLL_INTERVAL_SECS` | 30 | events polls |
    /// | `LOG_FORMAT` | text | `json` for JSON lines |
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |k: &str| var(k).filter(|v| !v.trim().is_empty());
        let required = |k: &str| get(k).ok_or_else(|| format!("{k} is required"));
        let secs = |k: &str, default: u64| -> Result<Duration, String> {
            match get(k) {
                None => Ok(Duration::from_secs(default)),
                Some(v) => v
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .map(Duration::from_secs)
                    .ok_or_else(|| format!("{k} must be a positive number of seconds")),
            }
        };
        Ok(Self {
            catalog_url: required("CATALOG_URL")?,
            issuer: required("ZITADEL_ISSUER")?,
            catalog_project_id: get("CATALOG_PROJECT_ID"),
            openbao_addr: required("OPENBAO_ADDR")?,
            openbao_role: get("OPENBAO_ROLE").unwrap_or_else(|| "catalog-feeder-zitadel".into()),
            openbao_credentials_path: get("OPENBAO_CREDENTIALS_PATH")
                .unwrap_or_else(|| "catalog/feeders/zitadel".into()),
            openbao_jwt_path: get("OPENBAO_JWT_PATH"),
            scan_interval: secs("SCAN_INTERVAL_SECS", 3600)?,
            poll_interval: secs("POLL_INTERVAL_SECS", 30)?,
            json_logs: get("LOG_FORMAT").as_deref() == Some("json"),
        })
    }

    /// The scope for catalog tokens: the catalog's project in the audience.
    pub fn catalog_scope(project_id: &str) -> String {
        format!("openid urn:zitadel:iam:org:project:id:{project_id}:aud")
    }

    /// The scope for ZITADEL API tokens.
    pub fn zitadel_scope() -> String {
        "openid urn:zitadel:iam:org:project:id:zitadel:aud".to_owned()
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
    fn requires_the_connection_settings_and_defaults_the_rest() {
        let c = Config::from_vars(vars).unwrap();
        assert_eq!(c.scan_interval, Duration::from_secs(3600));
        assert_eq!(c.openbao_role, "catalog-feeder-zitadel");
        assert_eq!(c.openbao_credentials_path, "catalog/feeders/zitadel");
        assert_eq!(c.catalog_project_id, None);
        assert_eq!(
            Config::catalog_scope("123"),
            "openid urn:zitadel:iam:org:project:id:123:aud"
        );
        let err =
            Config::from_vars(|k| if k == "OPENBAO_ADDR" { None } else { vars(k) }).unwrap_err();
        assert_eq!(err, "OPENBAO_ADDR is required");
        let err = Config::from_vars(|k| {
            if k == "POLL_INTERVAL_SECS" {
                Some("0".into())
            } else {
                vars(k)
            }
        })
        .unwrap_err();
        assert!(err.contains("POLL_INTERVAL_SECS"));
    }
}
