//! GitHub answers → catalog resources: pure functions.

use catalog_feeder::Observation;
use serde_json::Value;

/// `git_repository:github.com/<owner>/<name>`, lowercased like the
/// registry's `sourceRepository` links.
pub fn reference(full_name: &str) -> String {
    format!("git_repository:github.com/{}", full_name.to_lowercase())
}

/// What the catalog records about a repository (`GET /repos/{o}/{r}` or an
/// item of `GET /orgs/{o}/repos`).
pub fn repository(repo: &Value) -> Observation {
    let full = repo["full_name"].as_str().unwrap_or_default();
    let r = reference(full);
    let (_, identifier) = r.split_once(':').unwrap_or(("", &r));
    let s = |k: &str| repo[k].as_str().unwrap_or_default().to_owned();
    let topics: Vec<String> = repo["topics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_owned))
        .collect();
    Observation::new("git_repository", identifier)
        .title(full)
        .external_id(s("node_id"))
        .property("description", s("description"))
        .property("visibility", s("visibility"))
        .property("defaultBranch", s("default_branch"))
        .property("language", s("language"))
        .property("topics", topics)
        .property("archived", repo["archived"].as_bool().unwrap_or(false))
        .property("pushedAt", s("pushed_at"))
        .property("url", s("html_url"))
}

/// The repositories an event is about, if it is one that can change what
/// the catalog records (`full_name`s).
pub fn repository_of(event: &Value) -> Option<String> {
    let relevant = matches!(
        event["type"].as_str(),
        Some(
            "CreateEvent"
                | "DeleteEvent"
                | "PushEvent"
                | "PublicEvent"
                | "RepositoryEvent"
                | "ReleaseEvent"
                | "MemberEvent"
        )
    );
    relevant
        .then(|| event["repo"]["name"].as_str().map(str::to_owned))
        .flatten()
}

/// The newest event id (GitHub's ids grow over time).
pub fn newest(events: &[Value]) -> Option<u64> {
    events.iter().filter_map(id).max()
}

/// An event's id as a number.
pub fn id(event: &Value) -> Option<u64> {
    event["id"].as_str().and_then(|s| s.parse().ok())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn repositories_are_lowercased_refs() {
        let o = repository(&json!({"full_name": "int32ltd/Catalog", "node_id": "R_1",
            "visibility": "public", "default_branch": "main", "topics": ["rust"],
            "html_url": "https://github.com/int32ltd/Catalog"}));
        assert_eq!(o.reference(), "git_repository:github.com/int32ltd/catalog");
        let p = o.into_proto();
        assert_eq!(p.title, "int32ltd/Catalog");
        assert_eq!(p.external_id, "R_1");
    }

    #[test]
    fn only_some_events_matter() {
        let push = json!({"id": "42", "type": "PushEvent", "repo": {"name": "int32ltd/catalog"}});
        let star = json!({"id": "43", "type": "WatchEvent", "repo": {"name": "int32ltd/catalog"}});
        assert_eq!(repository_of(&push).as_deref(), Some("int32ltd/catalog"));
        assert_eq!(repository_of(&star), None);
        assert_eq!(newest(&[push, star]), Some(43));
    }
}
