//! The parts of ZITADEL's API the feeder reads, as JSON over HTTP.
//!
//! - Users: `POST /v2/users` (user service v2).
//! - Project role grants: `POST /zitadel.authorization.v2.AuthorizationService/ListAuthorizations`
//!   (Connect JSON).
//! - Events: `POST /admin/v1/events/_search` (admin API v1); the only way
//!   to ask what changed since a point in time.

use std::sync::Arc;

use catalog_client::TokenSource;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use tonic::Status;

/// Page size for list calls.
const PAGE: u64 = 500;

/// A ZITADEL user, as the user service returns it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    /// The id: the `sub` of the user's tokens.
    pub user_id: String,
    /// `USER_STATE_ACTIVE`, `USER_STATE_INACTIVE`, …
    #[serde(default)]
    pub state: String,
    /// The username, unique within the organization.
    #[serde(default)]
    pub username: String,
    /// The login name people type, unique in the instance.
    #[serde(default)]
    pub preferred_login_name: String,
    /// Set for people.
    #[serde(default)]
    pub human: Option<Human>,
    /// Set for service accounts.
    #[serde(default)]
    pub machine: Option<Machine>,
}

/// A person's details.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Human {
    /// Names.
    #[serde(default)]
    pub profile: Profile,
    /// The email address.
    #[serde(default)]
    pub email: Option<Email>,
}

/// A person's names.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    /// How the person is shown.
    #[serde(default)]
    pub display_name: String,
}

/// An email address.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Email {
    /// The address.
    #[serde(default)]
    pub email: String,
}

/// A service account's details.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    /// Its name.
    #[serde(default)]
    pub name: String,
}

impl User {
    /// Active users are in the catalog; deactivated and deleted ones are
    /// not, so they lose their group memberships at once. Locked (too many
    /// failed logins) and initial (not yet set up) users stay.
    pub fn is_present(&self) -> bool {
        !matches!(
            self.state.as_str(),
            "USER_STATE_INACTIVE" | "USER_STATE_DELETED"
        )
    }
}

/// A user's roles in a project.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Authorization {
    /// `STATE_ACTIVE` or `STATE_INACTIVE`.
    #[serde(default)]
    pub state: String,
    /// The user.
    pub user: AuthorizedUser,
    /// The project.
    pub project: Project,
    /// The roles granted.
    #[serde(default)]
    pub roles: Vec<Role>,
}

/// The user an authorization is for.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizedUser {
    /// The user's id.
    pub id: String,
}

/// A project.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Its id.
    pub id: String,
    /// Its name.
    #[serde(default)]
    pub name: String,
}

/// A project role.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Role {
    /// The role key, as in the `groups` claim.
    pub key: String,
}

/// One event, reduced to what the feeder uses: which aggregate changed, and
/// when.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// `user` or `usergrant`.
    pub aggregate_type: String,
    /// The user's or grant's id.
    pub aggregate_id: String,
    /// When it happened.
    pub created: DateTime<Utc>,
}

/// ZITADEL's API, authenticated with tokens from a [`TokenSource`].
#[derive(Clone)]
pub struct Zitadel {
    base: String,
    http: reqwest::Client,
    tokens: Arc<dyn TokenSource>,
}

impl std::fmt::Debug for Zitadel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Zitadel")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

fn unavailable(what: &str, e: impl std::fmt::Display) -> Status {
    Status::unavailable(format!("zitadel {what}: {e}"))
}

impl Zitadel {
    /// The API at `base` (the issuer URL, for example
    /// `https://auth.dev.test`).
    pub fn new(base: impl Into<String>, tokens: impl TokenSource) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("HTTP client"),
            tokens: Arc::new(tokens),
        }
    }

    async fn post(
        &self,
        path: &str,
        body: serde_json::Value,
        connect: bool,
    ) -> Result<serde_json::Value, Status> {
        let mut req = self.http.post(format!("{}{path}", self.base)).json(&body);
        if let Some(token) = self.tokens.token().await? {
            req = req.bearer_auth(token);
        }
        if connect {
            req = req.header("Connect-Protocol-Version", "1");
        }
        let resp = req.send().await.map_err(|e| unavailable(path, e))?;
        let status = resp.status();
        if status.is_success() {
            return resp.json().await.map_err(|e| unavailable(path, e));
        }
        let detail = resp.text().await.unwrap_or_default();
        let detail = detail.chars().take(300).collect::<String>();
        Err(match status.as_u16() {
            401 => Status::unauthenticated(format!("zitadel {path}: {detail}")),
            403 => Status::permission_denied(format!(
                "zitadel {path}: the feeder's service account lacks a permission: {detail}"
            )),
            404 => Status::not_found(format!("zitadel {path}: {detail}")),
            429 | 500.. => unavailable(path, format!("{status}: {detail}")),
            _ => Status::failed_precondition(format!("zitadel {path}: {status}: {detail}")),
        })
    }

    /// Every user in the instance.
    pub async fn users(&self) -> Result<Vec<User>, Status> {
        let mut out = Vec::new();
        loop {
            let page = self
                .post(
                    "/v2/users",
                    json!({"query": {"offset": out.len() as u64, "limit": PAGE, "asc": true}}),
                    false,
                )
                .await?;
            let result: Vec<User> = serde_json::from_value(page["result"].clone())
                .map_err(|e| Status::internal(format!("zitadel /v2/users: {e}")))?;
            let total = total(&page["details"]["totalResult"]);
            let n = result.len();
            out.extend(result);
            if n == 0 || out.len() as u64 >= total {
                return Ok(out);
            }
        }
    }

    /// Every project role grant in the instance.
    pub async fn authorizations(&self) -> Result<Vec<Authorization>, Status> {
        const PATH: &str = "/zitadel.authorization.v2.AuthorizationService/ListAuthorizations";
        let mut out = Vec::new();
        loop {
            let page = self
                .post(
                    PATH,
                    json!({"pagination": {"offset": out.len() as u64, "limit": PAGE, "asc": true}}),
                    true,
                )
                .await?;
            let result: Vec<Authorization> =
                serde_json::from_value(page.get("authorizations").cloned().unwrap_or(json!([])))
                    .map_err(|e| Status::internal(format!("zitadel {PATH}: {e}")))?;
            let total = total(&page["pagination"]["totalResult"]);
            let n = result.len();
            out.extend(result);
            if n == 0 || out.len() as u64 >= total {
                return Ok(out);
            }
        }
    }

    /// Up to `limit` events on users and user grants from `from` on,
    /// oldest first. `from` is inclusive, so the last event of the previous
    /// call comes back; that is harmless, since events only say what to
    /// re-read.
    pub async fn events_since(
        &self,
        from: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<Event>, Status> {
        const PATH: &str = "/admin/v1/events/_search";
        let page = self
            .post(
                PATH,
                json!({
                    "limit": limit,
                    "asc": true,
                    "aggregateTypes": ["user", "usergrant", "project"],
                    "from": from.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                }),
                false,
            )
            .await?;
        let events = page["events"].as_array().cloned().unwrap_or_default();
        events
            .iter()
            .map(|e| {
                let created = e["creationDate"]
                    .as_str()
                    .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
                    .ok_or_else(|| {
                        Status::internal(format!("zitadel {PATH}: event without a creationDate"))
                    })?;
                Ok(Event {
                    aggregate_type: e["aggregate"]["type"]["type"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    aggregate_id: e["aggregate"]["id"].as_str().unwrap_or_default().to_owned(),
                    created: created.with_timezone(&Utc),
                })
            })
            .collect()
    }
}

impl Zitadel {
    async fn post_in_org(
        &self,
        path: &str,
        org: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, Status> {
        let mut req = self
            .http
            .post(format!("{}{path}", self.base))
            .header("x-zitadel-orgid", org)
            .json(&body);
        if let Some(token) = self.tokens.token().await? {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await.map_err(|e| unavailable(path, e))?;
        let status = resp.status();
        if status.is_success() {
            return resp.json().await.map_err(|e| unavailable(path, e));
        }
        let detail: String = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        Err(match status.as_u16() {
            401 => Status::unauthenticated(format!("zitadel {path}: {detail}")),
            403 => Status::permission_denied(format!("zitadel {path}: {detail}")),
            429 | 500.. => unavailable(path, format!("{status}: {detail}")),
            _ => Status::failed_precondition(format!("zitadel {path}: {status}: {detail}")),
        })
    }

    /// Every project in the instance, with its organisation, roles and
    /// applications (management API v1, one organisation at a time).
    pub async fn projects(&self) -> Result<Vec<ProjectInfo>, Status> {
        let orgs = self
            .post(
                "/admin/v1/orgs/_search",
                json!({"query": {"limit": PAGE}}),
                false,
            )
            .await?;
        let mut out = Vec::new();
        for org in orgs["result"].as_array().into_iter().flatten() {
            let org_id = org["id"].as_str().unwrap_or_default();
            let org_name = org["name"].as_str().unwrap_or_default();
            let projects = self
                .post_in_org(
                    "/management/v1/projects/_search",
                    org_id,
                    json!({"query": {"limit": PAGE}}),
                )
                .await?;
            for p in projects["result"].as_array().into_iter().flatten() {
                let id = p["id"].as_str().unwrap_or_default().to_owned();
                let apps = self
                    .post_in_org(
                        &format!("/management/v1/projects/{id}/apps/_search"),
                        org_id,
                        json!({"query": {"limit": PAGE}}),
                    )
                    .await?;
                let roles = self
                    .post_in_org(
                        &format!("/management/v1/projects/{id}/roles/_search"),
                        org_id,
                        json!({"query": {"limit": PAGE}}),
                    )
                    .await?;
                out.push(ProjectInfo {
                    id,
                    name: p["name"].as_str().unwrap_or_default().to_owned(),
                    state: p["state"].as_str().unwrap_or_default().to_owned(),
                    org: org_name.to_owned(),
                    roles: roles["result"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r["key"].as_str().map(str::to_owned))
                        .collect(),
                    apps: apps["result"].as_array().cloned().unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }
}

/// A project, with what the feeder records about it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectInfo {
    /// The project id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// `PROJECT_STATE_ACTIVE`, …
    pub state: String,
    /// The name of the organisation it belongs to.
    pub org: String,
    /// Its role keys.
    pub roles: Vec<String>,
    /// Its applications, as the management API returns them.
    pub apps: Vec<serde_json::Value>,
}

/// A protobuf JSON uint64: a string, or a number.
fn total(v: &serde_json::Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}
