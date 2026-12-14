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

    /// Where an account's repositories and events are: `/orgs/<name>` for an
    /// organisation, `/users/<name>` for a person (`GET /users/<name>`
    /// answers for both, with its `type`).
    pub async fn account(&self, name: &str) -> Result<Account, FeedError> {
        match self.get(&format!("/users/{name}"), None).await? {
            Answer::Body(v, _, _) => Ok(if v["type"] == "Organization" {
                Account {
                    base: format!("/orgs/{name}"),
                    repo_filter: "all",
                    events: "events",
                }
            } else {
                Account {
                    base: format!("/users/{name}"),
                    repo_filter: "owner",
                    events: "events/public",
                }
            }),
            _ => Err(unavailable(format!("account {name} not found"))),
        }
    }

    /// Every repository of `account`.
    pub async fn repositories(&self, account: &Account) -> Result<Vec<Value>, FeedError> {
        let mut out = Vec::new();
        let mut next = Some(format!(
            "{}/repos?per_page=100&type={}",
            account.base, account.repo_filter
        ));
        while let Some(url) = next.take() {
            match self.get(&url, None).await? {
                Answer::Body(v, _, link) => {
                    out.extend(v.as_array().cloned().unwrap_or_default());
                    next = link.as_deref().and_then(next_link);
                }
                Answer::NotFound => {
                    return Err(unavailable(format!("{} not found", account.base)));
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

/// An organisation's or a person's API paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// `/orgs/<name>` or `/users/<name>`.
    pub base: String,
    /// The `type` filter for repositories: all of an organisation's, the
    /// ones a person owns.
    pub repo_filter: &'static str,
    /// The events path under `base`.
    pub events: &'static str,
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

/// One organisation or person, as the catalog source `github`.
#[derive(Debug)]
pub struct GitHubSource {
    github: GitHub,
    owner: String,
    account: Mutex<Option<Account>>,
    etag: Mutex<Option<String>>,
}

impl GitHubSource {
    /// The repositories of `owner`, an organisation or a person.
    pub fn new(github: GitHub, owner: impl Into<String>) -> Self {
        Self {
            github,
            owner: owner.into(),
            account: Mutex::new(None),
            etag: Mutex::new(None),
        }
    }

    /// The owner's paths, looked up once.
    async fn account(&self) -> Result<Account, FeedError> {
        let mut cached = self.account.lock().await;
        if let Some(a) = cached.as_ref() {
            return Ok(a.clone());
        }
        let a = self.github.account(&self.owner).await?;
        *cached = Some(a.clone());
        Ok(a)
    }
}

#[async_trait::async_trait]
impl Scanner for GitHubSource {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        let account = self.account().await?;
        for repo in self.github.repositories(&account).await? {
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
        let account = self.account().await?;
        let url = format!("{}/{}?per_page=100", account.base, account.events);
        let mut etag = self.etag.lock().await;
        let events = match self.github.get(&url, etag.as_deref()).await? {
            Answer::NotModified => return Ok(Poll::Changes(ChangeSet::new())),
            Answer::NotFound => {
                return Err(unavailable(format!("{url} not found")));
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
