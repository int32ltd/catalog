//! The registry client and the scan.

use std::collections::BTreeMap;

use catalog_feeder::{FeedError, Run, Scanner};
use serde_json::Value;

use crate::model::{self, Image};

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
application/vnd.oci.image.manifest.v1+json, \
application/vnd.docker.distribution.manifest.list.v2+json, \
application/vnd.docker.distribution.manifest.v2+json";

fn unavailable(e: impl std::fmt::Display) -> FeedError {
    FeedError(tonic::Status::unavailable(format!("registry: {e}")))
}

/// The registry's API, with basic auth.
#[derive(Clone)]
pub struct Registry {
    api: String,
    user: String,
    password: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("api", &self.api)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

impl Registry {
    /// The API at `api` (for example `http://zot.registry.svc:5000`).
    pub fn new(api: &str, user: String, password: String) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
            user,
            password,
            http: reqwest::Client::new(),
        }
    }

    async fn get(&self, path: &str) -> Result<reqwest::Response, FeedError> {
        let resp = self
            .http
            .get(format!("{}{path}", self.api))
            .basic_auth(&self.user, Some(&self.password))
            .header("accept", ACCEPT)
            .send()
            .await
            .map_err(unavailable)?;
        match resp.status().as_u16() {
            200 => Ok(resp),
            s => Err(unavailable(format!("GET {path}: HTTP {s}"))),
        }
    }

    async fn json(&self, path: &str) -> Result<Value, FeedError> {
        self.get(path).await?.json().await.map_err(unavailable)
    }

    /// Every repository.
    pub async fn repositories(&self) -> Result<Vec<String>, FeedError> {
        let v = self.json("/v2/_catalog?n=1000").await?;
        Ok(strings(&v["repositories"]))
    }

    /// The tagged images of `repo`, one per digest.
    pub async fn images(&self, repo: &str) -> Result<Vec<Image>, FeedError> {
        let tags = strings(&self.json(&format!("/v2/{repo}/tags/list")).await?["tags"]);
        let mut by_digest: BTreeMap<String, Image> = BTreeMap::new();
        for tag in tags {
            let resp = self.get(&format!("/v2/{repo}/manifests/{tag}")).await?;
            let digest = resp
                .headers()
                .get("docker-content-digest")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            if let Some(img) = by_digest.get_mut(&digest) {
                img.tags.push(tag);
                continue;
            }
            let manifest: Value = resp.json().await.map_err(unavailable)?;
            let mut media_type = manifest["mediaType"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            // An index (several platforms): labels from its first image.
            let manifest = match manifest["manifests"].as_array().and_then(|m| m.first()) {
                Some(first) => {
                    let d = first["digest"].as_str().unwrap_or_default();
                    self.json(&format!("/v2/{repo}/manifests/{d}")).await?
                }
                None => manifest,
            };
            if media_type.is_empty() {
                media_type = manifest["mediaType"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
            }
            let config = match manifest["config"]["digest"].as_str() {
                Some(d) => self
                    .json(&format!("/v2/{repo}/blobs/{d}"))
                    .await
                    .unwrap_or(Value::Null),
                None => Value::Null,
            };
            by_digest.insert(
                digest.clone(),
                Image {
                    digest,
                    tags: vec![tag],
                    config,
                    media_type,
                },
            );
        }
        Ok(by_digest
            .into_values()
            .filter(|i| !i.digest.is_empty())
            .collect())
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect()
}

/// The registry, as the catalog source `registry`.
#[derive(Debug)]
pub struct RegistrySource {
    registry: Registry,
    host: String,
}

impl RegistrySource {
    /// `registry`, whose images are named `host/<repo>` (for example
    /// `registry.dev.test`).
    pub fn new(registry: Registry, host: impl Into<String>) -> Self {
        Self {
            registry,
            host: host.into(),
        }
    }
}

#[async_trait::async_trait]
impl Scanner for RegistrySource {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        for repo in self.registry.repositories().await? {
            let images = self.registry.images(&repo).await?;
            run.observe(model::repository(&self.host, &repo, &images))
                .await?;
            for img in &images {
                run.observe(model::image(&self.host, &repo, img)).await?;
            }
        }
        Ok(Vec::new())
    }
}
