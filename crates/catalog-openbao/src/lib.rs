//! Reads secrets from OpenBao with Kubernetes auth, into memory only.
//!
//! The pod proves who it is with a projected ServiceAccount token whose
//! audience is OpenBao's (`openbao`); OpenBao checks it with the Kubernetes
//! API and returns a short-lived OpenBao token whose policy can read only
//! this workload's paths. Secrets are held in memory as [`Secret`]s: never
//! written to disk, never put in the environment, and redacted in `Debug`.
//!
//! ```no_run
//! # async fn f() -> Result<(), catalog_openbao::Error> {
//! let bao = catalog_openbao::OpenBao::kubernetes("http://openbao.openbao.svc:8200", "catalog");
//! let db = bao.read("postgres/apps/catalog").await?;
//! let url = db.get("uri").map(|s| s.expose());
//! # Ok(()) }
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Mutex;

/// Where the pod's projected ServiceAccount token for OpenBao is mounted.
pub const DEFAULT_JWT_PATH: &str = "/var/run/secrets/openbao/token";

/// Why a secret couldn't be read.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// OpenBao is unreachable or failing; retrying may help.
    #[error("openbao unavailable: {0}")]
    Unavailable(String),
    /// The login was refused, or the policy doesn't allow the path.
    #[error("openbao denied: {0}")]
    Denied(String),
    /// No secret at the path.
    #[error("openbao: no secret at {0}")]
    NotFound(String),
    /// Something else: an unreadable token file, an unexpected response.
    #[error("openbao: {0}")]
    Other(String),
}

/// A secret value: kept in memory, never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// The value, for the one place that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// An OpenBao client that logs in with Kubernetes auth.
pub struct OpenBao {
    addr: String,
    role: String,
    auth_mount: String,
    kv_mount: String,
    jwt_path: PathBuf,
    http: reqwest::Client,
    token: Mutex<Option<(Secret, Instant)>>,
}

impl std::fmt::Debug for OpenBao {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenBao")
            .field("addr", &self.addr)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl OpenBao {
    /// OpenBao at `addr`, logging in as Kubernetes auth role `role`, with the
    /// token at [`DEFAULT_JWT_PATH`], auth mount `kubernetes` and KV v2 mount
    /// `secret`.
    pub fn kubernetes(addr: impl Into<String>, role: impl Into<String>) -> Self {
        Self {
            addr: addr.into().trim_end_matches('/').to_owned(),
            role: role.into(),
            auth_mount: "kubernetes".into(),
            kv_mount: "secret".into(),
            jwt_path: PathBuf::from(DEFAULT_JWT_PATH),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("HTTP client"),
            token: Mutex::new(None),
        }
    }

    /// Reads the ServiceAccount token from `path` instead.
    pub fn with_jwt_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.jwt_path = path.into();
        self
    }

    /// Uses a KV v2 mount other than `secret`.
    pub fn with_kv_mount(mut self, mount: impl Into<String>) -> Self {
        self.kv_mount = mount.into();
        self
    }

    /// Uses a Kubernetes auth mount other than `kubernetes`.
    pub fn with_auth_mount(mut self, mount: impl Into<String>) -> Self {
        self.auth_mount = mount.into();
        self
    }

    /// The latest version of the KV v2 secret at `path` (for example
    /// `postgres/apps/catalog`), as strings. Non-string values are kept as
    /// their JSON text.
    pub async fn read(&self, path: &str) -> Result<BTreeMap<String, Secret>, Error> {
        let path = path.trim_matches('/');
        let url = format!("{}/v1/{}/data/{path}", self.addr, self.kv_mount);
        let mut fresh = false;
        loop {
            let token = self.token(fresh).await?;
            let resp = self
                .http
                .get(&url)
                .header("X-Vault-Token", token.expose())
                .send()
                .await
                .map_err(|e| Error::Unavailable(e.to_string()))?;
            match resp.status().as_u16() {
                200 => {
                    let body: Value = resp.json().await.map_err(|e| Error::Other(e.to_string()))?;
                    let data = body["data"]["data"]
                        .as_object()
                        .ok_or_else(|| Error::Other(format!("{path}: not a KV v2 secret")))?;
                    return Ok(data
                        .iter()
                        .map(|(k, v)| {
                            let s = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                            (k.clone(), Secret(s))
                        })
                        .collect());
                }
                404 => return Err(Error::NotFound(path.to_owned())),
                // The cached token may have been revoked: log in once more.
                403 if !fresh => fresh = true,
                403 => {
                    return Err(Error::Denied(format!(
                        "role {} may not read {path}: check the policy",
                        self.role
                    )));
                }
                s => return Err(Error::Unavailable(format!("{path}: HTTP {s}"))),
            }
        }
    }

    /// `GET /v1/<api_path>` as JSON: any read the role's policy allows,
    /// such as `sys/policies/acl/catalog` or `secret/metadata/catalog`.
    /// `Ok(None)` when there is nothing at that path.
    pub async fn get(&self, api_path: &str) -> Result<Option<Value>, Error> {
        self.call(reqwest::Method::GET, api_path).await
    }

    /// The keys under `api_path` (`LIST /v1/<api_path>`): names, with a
    /// trailing `/` for folders. Empty when there is nothing there.
    pub async fn list(&self, api_path: &str) -> Result<Vec<String>, Error> {
        let method =
            reqwest::Method::from_bytes(b"LIST").map_err(|e| Error::Other(e.to_string()))?;
        Ok(self
            .call(method, api_path)
            .await?
            .and_then(|v| {
                v["data"]["keys"].as_array().map(|keys| {
                    keys.iter()
                        .filter_map(|k| k.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .unwrap_or_default())
    }

    async fn call(&self, method: reqwest::Method, api_path: &str) -> Result<Option<Value>, Error> {
        let api_path = api_path.trim_matches('/');
        let url = format!("{}/v1/{api_path}", self.addr);
        let mut fresh = false;
        loop {
            let token = self.token(fresh).await?;
            let resp = self
                .http
                .request(method.clone(), &url)
                .header("X-Vault-Token", token.expose())
                .send()
                .await
                .map_err(|e| Error::Unavailable(e.to_string()))?;
            match resp.status().as_u16() {
                200 => {
                    return resp
                        .json()
                        .await
                        .map(Some)
                        .map_err(|e| Error::Other(e.to_string()));
                }
                204 | 404 => return Ok(None),
                403 if !fresh => fresh = true,
                403 => {
                    return Err(Error::Denied(format!(
                        "role {} may not {method} {api_path}: check the policy",
                        self.role
                    )));
                }
                s => return Err(Error::Unavailable(format!("{api_path}: HTTP {s}"))),
            }
        }
    }

    /// An OpenBao token: the cached one until 80% of its lease has passed,
    /// or a new login.
    async fn token(&self, force: bool) -> Result<Secret, Error> {
        let mut cached = self.token.lock().await;
        if !force
            && let Some((t, until)) = cached.as_ref()
            && Instant::now() < *until
        {
            return Ok(t.clone());
        }
        // Read each time: the kubelet rotates the projected token.
        let jwt = tokio::fs::read_to_string(&self.jwt_path)
            .await
            .map_err(|e| Error::Other(format!("reading {}: {e}", self.jwt_path.display())))?;
        let url = format!("{}/v1/auth/{}/login", self.addr, self.auth_mount);
        let resp = self
            .http
            .post(&url)
            .json(&json!({"role": self.role, "jwt": jwt.trim()}))
            .send()
            .await
            .map_err(|e| Error::Unavailable(e.to_string()))?;
        let status = resp.status();
        if status.as_u16() == 400 || status.as_u16() == 403 {
            return Err(Error::Denied(format!(
                "Kubernetes auth login as role {} refused (HTTP {status}): check the role's bound \
                 service account, namespace and audience",
                self.role
            )));
        }
        if !status.is_success() {
            return Err(Error::Unavailable(format!("login: HTTP {status}")));
        }
        let body: Value = resp.json().await.map_err(|e| Error::Other(e.to_string()))?;
        let token = body["auth"]["client_token"]
            .as_str()
            .ok_or_else(|| Error::Other("login: no client_token".into()))?;
        let lease = body["auth"]["lease_duration"].as_u64().unwrap_or(300);
        let until = Instant::now() + Duration::from_secs(lease * 8 / 10);
        tracing::debug!(role = self.role, lease_secs = lease, "logged in to OpenBao");
        let token = Secret(token.to_owned());
        *cached = Some((token.clone(), until));
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted() {
        let s = Secret("hunter2".into());
        assert_eq!(format!("{s:?}"), "Secret(…)");
        assert_eq!(s.expose(), "hunter2");
    }
}
