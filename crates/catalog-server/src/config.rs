//! Configuration from environment variables. Every variable is listed in
//! `deploy/README.md`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use catalog_auth::SourceClients;
use catalog_core::{Error, SourceId};

/// How requests are authenticated.
#[derive(Debug, Clone)]
pub enum AuthMode {
    /// Verify bearer JWTs against the issuer's keys.
    Jwt {
        /// Expected `iss`.
        issuer: String,
        /// Accepted `aud` values.
        audiences: Vec<String>,
        /// Key set URL; `None` uses OIDC discovery.
        jwks_url: Option<String>,
    },
    /// Trust a subject header set by the gateway.
    TrustedHeader {
        /// Header carrying the verified subject.
        header: String,
    },
}

/// Everything the server needs to start. `Debug` leaves out the database
/// URL, which holds the password.
#[derive(Clone)]
pub struct Config {
    /// Where to listen for gRPC and gRPC-Web.
    pub listen: SocketAddr,
    /// PostgreSQL connection URL for the database owner.
    pub database_url: String,
    /// CA certificate to verify the database server with (`verify-full`).
    pub database_ca_file: Option<PathBuf>,
    /// Apply migrations at start-up.
    pub migrate: bool,
    /// The source whose external ids are token subjects.
    pub identity_source: SourceId,
    /// Per-statement time limit for reads.
    pub statement_timeout: Duration,
    /// Database pool size.
    pub max_connections: u32,
    /// Authentication.
    pub auth: AuthMode,
    /// Token subjects that are feeders.
    pub source_clients: SourceClients,
    /// Log as JSON lines instead of text.
    pub json_logs: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("database_url", &"…")
            .field("database_ca_file", &self.database_ca_file)
            .field("migrate", &self.migrate)
            .field("identity_source", &self.identity_source)
            .field("auth", &self.auth)
            .field("source_clients", &self.source_clients)
            .finish_non_exhaustive()
    }
}

impl Config {
    /// Reads the configuration through `var`, normally `std::env::var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let get = |name: &str| var(name).filter(|v| !v.trim().is_empty());
        let required =
            |name: &str| get(name).ok_or_else(|| Error::invalid(format!("{name} is required")));
        let number = |name: &str, default: u64| -> Result<u64, Error> {
            get(name).map_or(Ok(default), |v| {
                v.trim()
                    .parse()
                    .map_err(|_| Error::invalid(format!("{name}={v:?}: expected a whole number")))
            })
        };
        let flag = |name: &str| -> Result<bool, Error> {
            match get(name).as_deref().map(str::trim) {
                None | Some("false" | "0") => Ok(false),
                Some("true" | "1") => Ok(true),
                Some(v) => Err(Error::invalid(format!(
                    "{name}={v:?}: expected true or false"
                ))),
            }
        };

        let listen = get("CATALOG_LISTEN").unwrap_or_else(|| "0.0.0.0:8080".into());
        let listen = listen.parse().map_err(|_| {
            Error::invalid(format!("CATALOG_LISTEN={listen:?}: expected host:port"))
        })?;

        let auth = match get("CATALOG_AUTH").as_deref().unwrap_or("jwt") {
            "jwt" => AuthMode::Jwt {
                issuer: required("CATALOG_JWT_ISSUER")?,
                audiences: required("CATALOG_JWT_AUDIENCES")?
                    .split(',')
                    .map(str::trim)
                    .filter(|a| !a.is_empty())
                    .map(String::from)
                    .collect(),
                jwks_url: get("CATALOG_JWT_JWKS_URL"),
            },
            "trusted-header" => AuthMode::TrustedHeader {
                header: get("CATALOG_TRUSTED_SUBJECT_HEADER").unwrap_or_else(|| "x-jwt-sub".into()),
            },
            other => {
                return Err(Error::invalid(format!(
                    "CATALOG_AUTH={other:?}: expected jwt or trusted-header"
                )));
            }
        };

        Ok(Self {
            listen,
            database_url: required("DATABASE_URL")?,
            database_ca_file: get("CATALOG_DATABASE_CA_FILE").map(PathBuf::from),
            migrate: flag("CATALOG_MIGRATE")?,
            identity_source: SourceId::new(
                get("CATALOG_IDENTITY_SOURCE").unwrap_or_else(|| "entra-id".into()),
            )?,
            statement_timeout: Duration::from_millis(number("CATALOG_STATEMENT_TIMEOUT_MS", 5000)?),
            max_connections: u32::try_from(number("CATALOG_DB_MAX_CONNECTIONS", 10)?)
                .map_err(|_| Error::invalid("CATALOG_DB_MAX_CONNECTIONS is too large"))?,
            auth,
            source_clients: SourceClients::parse(
                &get("CATALOG_SOURCE_CLIENTS").unwrap_or_default(),
            )?,
            json_logs: get("CATALOG_LOG_FORMAT").as_deref() == Some("json"),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn from(pairs: &[(&str, &str)]) -> Result<Config, Error> {
        let vars: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_vars(|k| vars.get(k).cloned())
    }

    #[test]
    fn jwt_is_the_default_and_needs_issuer_and_audience() {
        assert!(from(&[("DATABASE_URL", "postgres://x")]).is_err());
        let c = from(&[
            ("DATABASE_URL", "postgres://x"),
            ("CATALOG_JWT_ISSUER", "https://auth.dev.test"),
            ("CATALOG_JWT_AUDIENCES", "123, 456,"),
        ])
        .unwrap();
        let AuthMode::Jwt {
            issuer,
            audiences,
            jwks_url,
        } = c.auth
        else {
            panic!()
        };
        assert_eq!(issuer, "https://auth.dev.test");
        assert_eq!(audiences, ["123", "456"]);
        assert_eq!(jwks_url, None);
        assert_eq!(c.listen.port(), 8080);
        assert!(!c.migrate);
        assert_eq!(c.identity_source.as_str(), "entra-id");
        assert_eq!(c.statement_timeout, Duration::from_secs(5));
    }

    #[test]
    fn rejects_nonsense() {
        let base = [
            ("DATABASE_URL", "postgres://x"),
            ("CATALOG_AUTH", "trusted-header"),
        ];
        assert!(from(&base).is_ok());
        for bad in [
            ("CATALOG_AUTH", "none"),
            ("CATALOG_MIGRATE", "yes"),
            ("CATALOG_LISTEN", "8080"),
            ("CATALOG_STATEMENT_TIMEOUT_MS", "5s"),
            ("CATALOG_IDENTITY_SOURCE", "Entra ID"),
            ("CATALOG_SOURCE_CLIENTS", "nope"),
        ] {
            let mut vars = base.to_vec();
            vars.retain(|(k, _)| *k != bad.0);
            vars.push(bad);
            assert!(from(&vars).is_err(), "{bad:?} accepted");
        }
    }
}
