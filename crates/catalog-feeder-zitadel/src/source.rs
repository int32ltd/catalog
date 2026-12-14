//! ZITADEL as a catalog source: what it says about users and groups, and
//! how the feeder keeps that current.

use std::collections::{BTreeMap, BTreeSet};

use catalog_feeder::{ChangeSet, FeedError, Observation, Poll, Poller, Retraction, Run, Scanner};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::{Authorization, ProjectInfo, User, Zitadel};

/// The stream the poller's cursor is stored under.
pub const STREAM: &str = "events";

/// Most events read per poll; the rest come with the next one.
const EVENTS_PER_POLL: u32 = 1000;

/// The poller's position, stored in the catalog as the cursor's value.
///
/// Besides where to read events from, it holds the groups written last
/// time, so that a role nobody holds any more can be retracted: ZITADEL's
/// listings only show roles that are granted, and the feeder keeps no state
/// of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// Read events from here on (inclusive).
    pub from: DateTime<Utc>,
    /// The group identifiers written last.
    pub groups: BTreeSet<String>,
}

impl Cursor {
    fn encode(&self) -> String {
        serde_json::to_string(self).expect("a cursor serialises")
    }

    fn decode(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }
}

/// A user's ref: `user:<zitadel user id>`.
///
/// The id, not the login name, because a deletion event carries only the
/// id: retracting needs the ref without asking ZITADEL about a user that no
/// longer exists.
pub fn user_ref(user_id: &str) -> String {
    format!("user:{user_id}")
}

/// A project role as an identity group: `<project id>:<role>`, the same
/// string as in the `groups` claim of the user's tokens.
pub fn group_id(project_id: &str, role: &str) -> String {
    format!("{project_id}:{role}")
}

/// A user as an observation.
pub fn user(u: &User) -> Observation {
    let title = u
        .human
        .as_ref()
        .map(|h| h.profile.display_name.clone())
        .or_else(|| u.machine.as_ref().map(|m| m.name.clone()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            if u.preferred_login_name.is_empty() {
                u.username.clone()
            } else {
                u.preferred_login_name.clone()
            }
        });
    let mut o = Observation::new("user", &u.user_id)
        .title(title)
        .external_id(&u.user_id);
    if let Some(email) = u
        .human
        .as_ref()
        .and_then(|h| h.email.as_ref())
        .filter(|e| !e.email.is_empty())
    {
        o = o.property("email", email.email.to_lowercase());
    }
    o
}

/// One identity group per granted project role, with the present users who
/// hold it as members.
pub fn groups(users: &[User], authorizations: &[Authorization]) -> BTreeMap<String, Observation> {
    let present: BTreeSet<&str> = users
        .iter()
        .filter(|u| u.is_present())
        .map(|u| u.user_id.as_str())
        .collect();
    let mut members: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    for a in authorizations {
        if a.state == "STATE_INACTIVE" {
            continue;
        }
        for role in &a.roles {
            let id = group_id(&a.project.id, &role.key);
            let title = if a.project.name.is_empty() {
                id.clone()
            } else {
                format!("{}: {}", a.project.name, role.key)
            };
            let entry = members
                .entry(id)
                .or_insert_with(|| (title, BTreeSet::new()));
            if present.contains(a.user.id.as_str()) {
                entry.1.insert(user_ref(&a.user.id));
            }
        }
    }
    members
        .into_iter()
        .map(|(id, (title, refs))| {
            let o = Observation::new("identity_group", &id)
                .title(title)
                .property("provider", "zitadel")
                .property("objectId", id.as_str())
                .external_id(&id)
                .link("members", refs);
            (id, o)
        })
        .collect()
}

/// `zitadel_project:<id>`, linked to the groups of its roles that are
/// granted (`granted`: every `identity_group` identifier written).
pub fn project(p: &ProjectInfo, granted: &BTreeSet<String>) -> Observation {
    let groups: Vec<String> = p
        .roles
        .iter()
        .map(|r| group_id(&p.id, r))
        .filter(|g| granted.contains(g))
        .map(|g| format!("identity_group:{g}"))
        .collect();
    Observation::new("zitadel_project", &p.id)
        .title(&p.name)
        .property("organisation", p.org.as_str())
        .property("state", p.state.as_str())
        .property("roles", p.roles.clone())
        .link("groups", groups)
}

/// `oidc_client:<client id>` for each application of `p` that has one.
pub fn clients(p: &ProjectInfo) -> Vec<Observation> {
    p.apps
        .iter()
        .filter_map(|a| {
            let (config, kind) = if a["oidcConfig"].is_object() {
                (&a["oidcConfig"], "oidc")
            } else if a["apiConfig"].is_object() {
                (&a["apiConfig"], "api")
            } else {
                return None;
            };
            let client_id = config["clientId"].as_str()?;
            let list = |k: &str| -> Vec<String> {
                config[k]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            };
            let s = |k: &str| config[k].as_str().unwrap_or_default().to_owned();
            Some(
                Observation::new("oidc_client", client_id)
                    .title(a["name"].as_str().unwrap_or(client_id))
                    .external_id(a["id"].as_str().unwrap_or_default())
                    .property("protocol", kind)
                    .property("state", a["state"].as_str().unwrap_or_default())
                    .property("appType", s("appType"))
                    .property("authMethod", s("authMethodType"))
                    .property("accessTokenType", s("accessTokenType"))
                    .property("grantTypes", list("grantTypes"))
                    .property("redirectUris", list("redirectUris"))
                    .property("postLogoutRedirectUris", list("postLogoutRedirectUris"))
                    .link("project", [format!("zitadel_project:{}", p.id)]),
            )
        })
        .collect()
}

/// ZITADEL as a [`Scanner`] and [`Poller`] for the feeder runtime.
#[derive(Debug, Clone)]
pub struct ZitadelSource {
    api: Zitadel,
}

impl ZitadelSource {
    /// The source over `api`.
    pub fn new(api: Zitadel) -> Self {
        Self { api }
    }

    /// Projects and their clients. Best effort: if the service account may
    /// not read them, users and groups are still fed.
    async fn projects(&self, granted: &BTreeSet<String>) -> Vec<Observation> {
        match self.api.projects().await {
            Ok(projects) => projects
                .iter()
                .flat_map(|p| std::iter::once(project(p, granted)).chain(clients(p)))
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "could not read ZITADEL projects; skipping them");
                Vec::new()
            }
        }
    }

    async fn read(&self) -> Result<(Vec<User>, Vec<Authorization>), FeedError> {
        let users = self.api.users().await?;
        let authorizations = self.api.authorizations().await?;
        Ok((users, authorizations))
    }
}

#[async_trait::async_trait]
impl Scanner for ZitadelSource {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        // Events from before the listing are covered by it; read events
        // from here on.
        let started = Utc::now();
        let (users, authorizations) = self.read().await?;
        for u in users.iter().filter(|u| u.is_present()) {
            run.observe(user(u)).await?;
        }
        let groups = groups(&users, &authorizations);
        let ids: BTreeSet<String> = groups.keys().cloned().collect();
        for (_, g) in groups {
            run.observe(g).await?;
        }
        for o in self.projects(&ids).await {
            run.observe(o).await?;
        }
        let cursor = Cursor {
            from: started,
            groups: ids,
        };
        Ok(vec![(STREAM.to_owned(), cursor.encode())])
    }
}

#[async_trait::async_trait]
impl Poller for ZitadelSource {
    fn stream(&self) -> &str {
        STREAM
    }

    async fn poll(&self, cursor: Option<String>) -> Result<Poll, FeedError> {
        let Some(cursor) = cursor.as_deref().and_then(Cursor::decode) else {
            return Ok(Poll::CursorExpired);
        };
        let events = self.api.events_since(cursor.from, EVENTS_PER_POLL).await?;
        tracing::trace!(from = %cursor.from, events = events.len(), "read ZITADEL events");
        let Some(last) = events.iter().map(|e| e.created).max() else {
            return Ok(Poll::Changes(ChangeSet::new()));
        };
        tracing::debug!(
            events = events.len(),
            from = %cursor.from,
            to = %last,
            "ZITADEL events since the cursor; re-reading users and grants"
        );
        let changed_users: BTreeSet<&str> = events
            .iter()
            .filter(|e| e.aggregate_type == "user")
            .map(|e| e.aggregate_id.as_str())
            .collect();

        // The events say what changed; current state says what it is now.
        let (users, authorizations) = self.read().await?;
        let by_id: BTreeMap<&str, &User> = users.iter().map(|u| (u.user_id.as_str(), u)).collect();
        let mut changes = ChangeSet::new();
        for id in changed_users {
            changes = match by_id.get(id) {
                Some(u) if u.is_present() => changes.observe(user(u)),
                Some(_) => {
                    changes.retract(Retraction::new(user_ref(id)).reason("deactivated in ZITADEL"))
                }
                None => changes.retract(Retraction::new(user_ref(id)).reason("deleted in ZITADEL")),
            };
        }
        // A user's change can change group membership too (deactivation),
        // so groups are rewritten after any event; writes that change
        // nothing are cheap and don't reach the change log.
        let groups = groups(&users, &authorizations);
        let ids: BTreeSet<String> = groups.keys().cloned().collect();
        for (_, g) in groups {
            changes = changes.observe(g);
        }
        if events.iter().any(|e| e.aggregate_type == "project") {
            for o in self.projects(&ids).await {
                changes = changes.observe(o);
            }
        }
        for gone in cursor.groups.difference(&ids) {
            changes = changes.retract(
                Retraction::new(format!("identity_group:{gone}"))
                    .reason("no one holds this role any more"),
            );
        }
        let next = Cursor {
            from: last,
            groups: ids,
        };
        Ok(Poll::Changes(changes.cursor(STREAM, next.encode())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{AuthorizedUser, Email, Human, Profile, Project, Role};

    fn person(id: &str, name: &str, state: &str) -> User {
        User {
            user_id: id.into(),
            state: state.into(),
            username: name.to_lowercase(),
            preferred_login_name: format!("{}@dev.example", name.to_lowercase()),
            human: Some(Human {
                profile: Profile {
                    display_name: name.into(),
                },
                email: Some(Email {
                    email: format!("{name}@Example.com"),
                }),
            }),
            machine: None,
        }
    }

    fn grant(user: &str, project: &str, roles: &[&str]) -> Authorization {
        Authorization {
            state: "STATE_ACTIVE".into(),
            user: AuthorizedUser { id: user.into() },
            project: Project {
                id: project.into(),
                name: "Catalog".into(),
            },
            roles: roles.iter().map(|r| Role { key: (*r).into() }).collect(),
        }
    }

    #[test]
    fn projects_link_granted_groups_and_clients_link_projects() {
        let p = ProjectInfo {
            id: "300".into(),
            name: "catalog".into(),
            state: "PROJECT_STATE_ACTIVE".into(),
            org: "dev".into(),
            roles: vec!["admin".into(), "reader".into()],
            apps: vec![
                serde_json::json!({"id": "a1", "name": "catalog-ui", "state": "APP_STATE_ACTIVE",
                "oidcConfig": {"clientId": "c1", "appType": "OIDC_APP_TYPE_WEB",
                               "redirectUris": ["https://catalog.dev.test/auth/callback"]}}),
                serde_json::json!({"id": "a2", "name": "saml"}),
            ],
        };
        let granted: BTreeSet<String> = [group_id("300", "admin")].into();
        let o = project(&p, &granted).into_proto();
        assert_eq!(o.links["groups"].refs, ["identity_group:300:admin"]);
        let c = clients(&p);
        assert_eq!(c.len(), 1);
        let c = c[0].clone().into_proto();
        assert_eq!(
            (c.kind.as_str(), c.identifier.as_str()),
            ("oidc_client", "c1")
        );
        assert_eq!(c.links["project"].refs, ["zitadel_project:300"]);
    }

    #[test]
    fn users_are_keyed_by_id_with_lowercased_email() {
        let p = user(&person("100", "Carol", "USER_STATE_ACTIVE")).into_proto();
        assert_eq!((p.kind.as_str(), p.identifier.as_str()), ("user", "100"));
        assert_eq!(p.title, "Carol");
        assert_eq!(p.external_id, "100");
        let props = catalog_client::json::from_struct(p.properties.unwrap());
        assert_eq!(props["email"], "carol@example.com");
    }

    #[test]
    fn groups_hold_only_present_users() {
        let users = [
            person("1", "Alice", "USER_STATE_ACTIVE"),
            person("2", "Bob", "USER_STATE_INACTIVE"),
        ];
        let grants = [
            grant("1", "p9", &["admin", "reader"]),
            grant("2", "p9", &["admin"]),
        ];
        let g = groups(&users, &grants);
        assert_eq!(g.keys().collect::<Vec<_>>(), ["p9:admin", "p9:reader"]);
        let admin = g["p9:admin"].clone().into_proto();
        assert_eq!(admin.links["members"].refs, ["user:1"]);
        assert_eq!(admin.title, "Catalog: admin");
    }

    #[test]
    fn cursors_round_trip_and_garbage_is_expired() {
        let c = Cursor {
            from: Utc::now(),
            groups: ["p:a".to_owned()].into(),
        };
        assert_eq!(Cursor::decode(&c.encode()), Some(c));
        assert_eq!(Cursor::decode("not json"), None);
    }
}
