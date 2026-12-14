//! The GitHub client, the scan and the events poll.

use std::collections::BTreeSet;

use catalog_feeder::{ChangeSet, FeedError, Poll, Poller, Retraction, Run, Scanner};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::model;

fn unavailable(e: impl std::fmt::Display) -> FeedError {
    FeedError(tonic::Status::unavailable(format!("github: {e}")))
}

/// GitHub's REST API, anonymously or with a token.
pub struct GitHub {
    api: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl std::fmt::Debug for GitHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHub")
            .field("api", &self.api)
            .field("token", &self.token.as_ref().map(|_| "…"))
            .finish_non_exhaustive()
    }
}

/// An answer: the body, or `NotModified` / `NotFound`.
enum Answer {
    Body(Value, Option<String>, Option<String>),
    NotModified,
    NotFound,
}

impl GitHub {
    /// The API at `api` (`https://api.github.com`).
    pub fn new(api: &str, token: Option<String>) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
            token,
            http: reqwest::Client::new(),
        }
    }

    async fn get(&self, url: &str, etag: Option<&str>) -> Result<Answer, FeedError> {
        let url = if url.starts_with("http") {
            url.to_owned()
        } else {
            format!("{}{url}", self.api)
        };
        let mut req = self
            .http
            .get(&url)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "catalog-feeder-github");
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        if let Some(e) = etag {
            req = req.header("if-none-match", e);
        }
        let resp = req.send().await.map_err(unavailable)?;
        let header = |k: &str| {
            resp.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        match resp.status().as_u16() {
            200 => {
                let (etag, link) = (header("etag"), header("link"));
                let body = resp.json().await.map_err(unavailable)?;
                Ok(Answer::Body(body, etag, link))
            }
            304 => Ok(Answer::NotModified),
            404 | 410 | 451 => Ok(Answer::NotFound),
            s => {
                let reset = header("x-ratelimit-reset").unwrap_or_default();
                Err(unavailable(format!(
                    "GET {url}: HTTP {s} (rate limit resets at {reset})"
                )))
            }
        }
    }

    /// Every repository of `org`.
    pub async fn repositories(&self, org: &str) -> Result<Vec<Value>, FeedError> {
        let mut out = Vec::new();
        let mut next = Some(format!("/orgs/{org}/repos?per_page=100&type=all"));
        while let Some(url) = next.take() {
            match self.get(&url, None).await? {
                Answer::Body(v, _, link) => {
                    out.extend(v.as_array().cloned().unwrap_or_default());
                    next = link.as_deref().and_then(next_link);
                }
                Answer::NotFound => {
                    return Err(unavailable(format!("organisation {org} not found")));
                }
                Answer::NotModified => {}
            }
        }
        Ok(out)
    }

    /// One repository, or `None` if it is gone.
    pub async fn repository(&self, full_name: &str) -> Result<Option<Value>, FeedError> {
        match self.get(&format!("/repos/{full_name}"), None).await? {
            Answer::Body(v, _, _) => Ok(Some(v)),
            _ => Ok(None),
        }
    }
}

/// The `rel="next"` URL of a `Link` header.
fn next_link(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, rel) = part.split_once(';')?;
        rel.contains("rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

/// One organisation, as the catalog source `github`.
#[derive(Debug)]
pub struct GitHubSource {
    github: GitHub,
    org: String,
    etag: Mutex<Option<String>>,
}

impl GitHubSource {
    /// The repositories of `org`.
    pub fn new(github: GitHub, org: impl Into<String>) -> Self {
        Self {
            github,
            org: org.into(),
            etag: Mutex::new(None),
        }
    }
}

#[async_trait::async_trait]
impl Scanner for GitHubSource {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        for repo in self.github.repositories(&self.org).await? {
            run.observe(model::repository(&repo)).await?;
        }
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl Poller for GitHubSource {
    fn stream(&self) -> &str {
        "events"
    }

    async fn poll(&self, cursor: Option<String>) -> Result<Poll, FeedError> {
        let url = format!("/orgs/{}/events?per_page=100", self.org);
        let mut etag = self.etag.lock().await;
        let events = match self.github.get(&url, etag.as_deref()).await? {
            Answer::NotModified => return Ok(Poll::Changes(ChangeSet::new())),
            Answer::NotFound => {
                return Err(unavailable(format!("organisation {} not found", self.org)));
            }
            Answer::Body(v, tag, _) => {
                *etag = tag;
                v.as_array().cloned().unwrap_or_default()
            }
        };
        let Some(newest) = model::newest(&events) else {
            return Ok(Poll::Changes(ChangeSet::new()));
        };
        let since: Option<u64> = cursor.and_then(|c| c.parse().ok());
        let Some(since) = since else {
            // No cursor yet: start from now; the scan covers what is there.
            return Ok(Poll::Changes(
                ChangeSet::new().cursor("events", newest.to_string()),
            ));
        };
        let repos: BTreeSet<String> = events
            .iter()
            .filter(|e| model::id(e).is_some_and(|id| id > since))
            .filter_map(model::repository_of)
            .collect();
        let mut changes = ChangeSet::new();
        for full in repos {
            changes = match self.github.repository(&full).await? {
                Some(repo) => changes.observe(model::repository(&repo)),
                None => changes
                    .retract(Retraction::new(model::reference(&full)).reason("gone from GitHub")),
            };
        }
        if newest > since {
            changes = changes.cursor("events", newest.to_string());
        }
        Ok(Poll::Changes(changes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_next_link() {
        let link = r#"<https://api.github.com/orgs/x/repos?page=2>; rel="next", <https://api.github.com/orgs/x/repos?page=5>; rel="last""#;
        assert_eq!(
            next_link(link).as_deref(),
            Some("https://api.github.com/orgs/x/repos?page=2")
        );
        assert_eq!(next_link(r#"<https://a>; rel="prev""#), None);
    }
}
