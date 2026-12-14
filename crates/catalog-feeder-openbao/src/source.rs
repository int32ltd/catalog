//! The scan.

use std::sync::Arc;

use catalog_feeder::{FeedError, Run, Scanner};
use catalog_openbao::OpenBao;

use crate::model;

fn failed(e: impl std::fmt::Display) -> FeedError {
    FeedError(tonic::Status::unavailable(format!("openbao: {e}")))
}

/// OpenBao, as the catalog source `openbao`.
#[derive(Debug)]
pub struct OpenBaoSource {
    bao: Arc<OpenBao>,
    kv_mount: String,
    auth_mount: String,
    cluster: String,
}

impl OpenBaoSource {
    /// Reads through `bao`: the KV v2 mount `kv_mount`, the Kubernetes auth
    /// mount `auth_mount`, whose ServiceAccounts are in cluster `cluster`.
    pub fn new(bao: Arc<OpenBao>, kv_mount: &str, auth_mount: &str, cluster: &str) -> Self {
        Self {
            bao,
            kv_mount: kv_mount.to_owned(),
            auth_mount: auth_mount.to_owned(),
            cluster: cluster.to_owned(),
        }
    }

    /// Every secret path under the KV mount, depth first.
    async fn secret_paths(&self) -> Result<Vec<String>, FeedError> {
        let mut out = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(prefix) = folders.pop() {
            let keys = self
                .bao
                .list(&format!("{}/metadata/{prefix}", self.kv_mount))
                .await
                .map_err(failed)?;
            for k in keys {
                let full = format!("{prefix}{k}");
                if k.ends_with('/') {
                    folders.push(full);
                } else {
                    out.push(full);
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

#[async_trait::async_trait]
impl Scanner for OpenBaoSource {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        for path in self.secret_paths().await? {
            let meta = self
                .bao
                .get(&format!("{}/metadata/{path}", self.kv_mount))
                .await
                .map_err(failed)?;
            if let Some(meta) = meta {
                run.observe(model::secret(&self.kv_mount, &path, &meta))
                    .await?;
            }
        }
        for name in self.bao.list("sys/policies/acl").await.map_err(failed)? {
            if name == "root" {
                continue;
            }
            let body = self
                .bao
                .get(&format!("sys/policies/acl/{name}"))
                .await
                .map_err(failed)?;
            if let Some(body) = body {
                let hcl = body["data"]["policy"].as_str().unwrap_or_default();
                run.observe(model::policy(&self.kv_mount, &name, hcl))
                    .await?;
            }
        }
        let roles = self
            .bao
            .list(&format!("auth/{}/role", self.auth_mount))
            .await
            .map_err(failed)?;
        for name in roles {
            let body = self
                .bao
                .get(&format!("auth/{}/role/{name}", self.auth_mount))
                .await
                .map_err(failed)?;
            if let Some(body) = body {
                run.observe(model::role(&self.auth_mount, &self.cluster, &name, &body))
                    .await?;
            }
        }
        Ok(Vec::new())
    }
}
