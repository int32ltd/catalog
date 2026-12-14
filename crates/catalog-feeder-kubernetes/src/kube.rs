//! A small Kubernetes API client: list (paged) and watch, with the pod's
//! ServiceAccount token, which is read for every request because the
//! kubelet rotates it.

use std::time::Duration;

use serde_json::Value;

/// Why a call failed.
#[derive(Debug)]
pub enum Error {
    /// The API doesn't serve this path (a CRD that isn't installed).
    NotServed,
    /// The watch position is too old (`410 Gone`): list again.
    Gone,
    /// Anything else.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotServed => write!(f, "not served"),
            Self::Gone => write!(f, "resource version too old"),
            Self::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

/// One watch event.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Created or changed: the whole object.
    Applied(Value),
    /// Deleted: the object as it was.
    Deleted(Value),
    /// A bookmark: only the position moved.
    Bookmark,
}

/// The API server, as the pod's ServiceAccount.
#[derive(Debug, Clone)]
pub struct Kube {
    base: String,
    token_path: String,
    http: reqwest::Client,
}

/// Where a pod finds the API server's CA and its token.
pub const SA_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

impl Kube {
    /// The in-cluster API server (`https://kubernetes.default.svc`), trusting
    /// the CA at `ca_path` and authenticating with the token at
    /// `token_path`.
    pub fn new(base: &str, ca_path: &str, token_path: &str) -> Result<Self, Error> {
        let ca = std::fs::read(ca_path).map_err(|e| Error::Other(format!("{ca_path}: {e}")))?;
        let cert = reqwest::Certificate::from_pem(&ca)
            .map_err(|e| Error::Other(format!("{ca_path}: {e}")))?;
        let http = reqwest::Client::builder()
            .add_root_certificate(cert)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| Error::Other(e.to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            token_path: token_path.to_owned(),
            http,
        })
    }

    async fn get(&self, path_and_query: &str) -> Result<reqwest::Response, Error> {
        let token = tokio::fs::read_to_string(&self.token_path)
            .await
            .map_err(|e| Error::Other(format!("{}: {e}", self.token_path)))?;
        let resp = self
            .http
            .get(format!("{}{path_and_query}", self.base))
            .bearer_auth(token.trim())
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        match resp.status().as_u16() {
            200 => Ok(resp),
            404 => Err(Error::NotServed),
            410 => Err(Error::Gone),
            s => {
                let body = resp.text().await.unwrap_or_default();
                Err(Error::Other(format!(
                    "GET {path_and_query}: HTTP {s}: {body}"
                )))
            }
        }
    }

    /// `GET /version`.
    pub async fn version(&self) -> Result<Value, Error> {
        self.get("/version")
            .await?
            .json()
            .await
            .map_err(|e| Error::Other(e.to_string()))
    }

    /// Every object at `path`, and the list's resource version (where a
    /// watch starts).
    pub async fn list(&self, path: &str) -> Result<(Vec<Value>, String), Error> {
        let mut items = Vec::new();
        let mut cont = String::new();
        loop {
            let mut q = format!("{path}?limit=500");
            if !cont.is_empty() {
                q.push_str("&continue=");
                q.push_str(&cont);
            }
            let page: Value = self
                .get(&q)
                .await?
                .json()
                .await
                .map_err(|e| Error::Other(e.to_string()))?;
            items.extend(page["items"].as_array().cloned().unwrap_or_default());
            cont = page["metadata"]["continue"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if cont.is_empty() {
                let rv = page["metadata"]["resourceVersion"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                return Ok((items, rv));
            }
        }
    }

    /// Watches `path` from `resource_version` and returns what arrived:
    /// waits up to `wait` for the first event, then collects more until the
    /// stream has been quiet for `settle` (or `max` events), so a burst is
    /// written as one batch. Also returns the position reached.
    pub async fn watch(
        &self,
        path: &str,
        resource_version: &str,
        wait: Duration,
        settle: Duration,
        max: usize,
    ) -> Result<(Vec<Event>, String), Error> {
        let q = format!(
            "{path}?watch=1&allowWatchBookmarks=true&resourceVersion={resource_version}&timeoutSeconds={}",
            wait.as_secs().max(1)
        );
        let mut resp = self.get(&q).await?;
        let mut events = Vec::new();
        let mut rv = resource_version.to_owned();
        let mut buf: Vec<u8> = Vec::new();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let limit = if events.is_empty() {
                deadline.saturating_duration_since(tokio::time::Instant::now())
            } else {
                settle
            };
            let chunk = match tokio::time::timeout(limit, resp.chunk()).await {
                Err(_) => break, // quiet long enough
                Ok(Err(e)) => return Err(Error::Other(e.to_string())),
                Ok(Ok(None)) => break, // the server ended the watch
                Ok(Ok(Some(c))) => c,
            };
            buf.extend_from_slice(&chunk);
            while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let Ok(ev) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                if let Some(event) = parse_event(&ev)? {
                    let at = &ev["object"]["metadata"]["resourceVersion"];
                    if let Some(at) = at.as_str() {
                        at.clone_into(&mut rv);
                    }
                    if event != Event::Bookmark {
                        events.push(event);
                    }
                }
            }
            if events.len() >= max {
                break;
            }
        }
        Ok((events, rv))
    }
}

/// One line of a watch stream.
pub fn parse_event(ev: &Value) -> Result<Option<Event>, Error> {
    let obj = ev["object"].clone();
    match ev["type"].as_str() {
        Some("ADDED" | "MODIFIED") => Ok(Some(Event::Applied(obj))),
        Some("DELETED") => Ok(Some(Event::Deleted(obj))),
        Some("BOOKMARK") => Ok(Some(Event::Bookmark)),
        Some("ERROR") if obj["code"] == 410 => Err(Error::Gone),
        Some("ERROR") => Err(Error::Other(format!(
            "watch error: {}",
            obj["message"].as_str().unwrap_or_default()
        ))),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn watch_lines_become_events() {
        let added = json!({"type": "ADDED", "object": {"metadata": {"name": "a"}}});
        assert!(matches!(
            parse_event(&added).unwrap(),
            Some(Event::Applied(_))
        ));
        let gone = json!({"type": "ERROR", "object": {"code": 410, "message": "too old"}});
        assert!(matches!(parse_event(&gone), Err(Error::Gone)));
        let mark = json!({"type": "BOOKMARK", "object": {"metadata": {"resourceVersion": "9"}}});
        assert_eq!(parse_event(&mark).unwrap(), Some(Event::Bookmark));
    }
}
