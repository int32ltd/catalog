//! Routes ↔ URLs. The paths are the reference's: `/o/{org}/…`, where `{org}`
//! is the organisation (today always the one the viewer is in, `default`).

/// A screen and its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Search, empty or with a query.
    Search {
        /// Organisation.
        org: String,
        /// Query text.
        q: String,
        /// Kind filter, empty for all.
        kind: String,
    },
    /// One resource's page.
    Resource {
        /// Organisation.
        org: String,
        /// The resource's kind.
        kind: String,
        /// Its identifier.
        identifier: String,
    },
    /// The relationship graph.
    Graph {
        /// Organisation.
        org: String,
        /// Refs to start from.
        focus: Vec<String>,
        /// Links to follow.
        depth: u32,
    },
}

/// The organisation used until organisations exist.
pub const DEFAULT_ORG: &str = "default";

/// Percent-encodes a path segment or query value.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The value of an ASCII hex digit.
pub(crate) fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes, with `+` as a space (form encoding).
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len()
                && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) =>
            {
                out.push(h * 16 + l);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| decode(v))
}

impl Route {
    /// The route for a path and query string (`?a=b`), defaulting to search.
    pub fn parse(path: &str, query: &str) -> Self {
        let parts: Vec<String> = path
            .trim_matches('/')
            .split('/')
            .filter(|p| !p.is_empty())
            .map(decode)
            .collect();
        let org = match parts.as_slice() {
            [o, org, ..] if o == "o" => org.clone(),
            _ => DEFAULT_ORG.to_owned(),
        };
        match parts.as_slice() {
            [o, _, r, kind, identifier] if o == "o" && r == "r" => Route::Resource {
                org,
                kind: kind.clone(),
                identifier: identifier.clone(),
            },
            [o, _, g] if o == "o" && g == "graph" => Route::Graph {
                org,
                focus: query_param(query, "focus")
                    .unwrap_or_default()
                    .split(',')
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                    .map(String::from)
                    .collect(),
                depth: query_param(query, "depth")
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(2)
                    .min(5),
            },
            _ => Route::Search {
                org,
                q: query_param(query, "q").unwrap_or_default(),
                kind: query_param(query, "kind").unwrap_or_default(),
            },
        }
    }

    /// The URL path and query for this route.
    pub fn href(&self) -> String {
        match self {
            Route::Search { org, q, kind } => {
                let mut s = format!("/o/{}/", encode(org));
                let mut params = Vec::new();
                if !q.is_empty() {
                    params.push(format!("q={}", encode(q)));
                }
                if !kind.is_empty() {
                    params.push(format!("kind={}", encode(kind)));
                }
                if !params.is_empty() {
                    s.push_str("search?");
                    s.push_str(&params.join("&"));
                }
                s
            }
            Route::Resource {
                org,
                kind,
                identifier,
            } => format!(
                "/o/{}/r/{}/{}",
                encode(org),
                encode(kind),
                encode(identifier)
            ),
            Route::Graph { org, focus, depth } => format!(
                "/o/{}/graph?focus={}&depth={depth}",
                encode(org),
                focus
                    .iter()
                    .map(|f| encode(f))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        }
    }

    /// The organisation the route is in.
    pub fn org(&self) -> &str {
        match self {
            Route::Search { org, .. } | Route::Resource { org, .. } | Route::Graph { org, .. } => {
                org
            }
        }
    }
}

/// The resource page route for a ref (`kind:identifier`).
pub fn resource(org: &str, r: &str) -> Route {
    let (kind, identifier) = r.split_once(':').unwrap_or(("", r));
    Route::Resource {
        org: org.to_owned(),
        kind: kind.to_owned(),
        identifier: identifier.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_round_trip() {
        let routes = [
            Route::Search {
                org: "acme".into(),
                q: "checkout db".into(),
                kind: "component".into(),
            },
            Route::Search {
                org: "acme".into(),
                q: String::new(),
                kind: String::new(),
            },
            Route::Resource {
                org: "acme".into(),
                kind: "identity_group".into(),
                identifier: "4007:admin".into(),
            },
            Route::Graph {
                org: "acme".into(),
                focus: vec!["team:payments".into(), "user:1".into()],
                depth: 3,
            },
        ];
        for r in routes {
            let href = r.href();
            let (path, query) = href.split_once('?').unwrap_or((&href, ""));
            assert_eq!(Route::parse(path, query), r, "{href}");
        }
    }

    #[test]
    fn unknown_paths_are_search_in_the_default_organisation() {
        assert_eq!(
            Route::parse("/", ""),
            Route::Search {
                org: DEFAULT_ORG.into(),
                q: String::new(),
                kind: String::new()
            }
        );
        assert_eq!(
            Route::parse("/o/acme/graph", "focus=a:b&depth=99").org(),
            "acme"
        );
        assert!(matches!(
            Route::parse("/o/acme/graph", "focus=a:b&depth=99"),
            Route::Graph { depth: 5, .. }
        ));
    }

    #[test]
    fn identifiers_with_odd_characters_survive() {
        let r = resource("default", "repository:acme/checkout service");
        assert_eq!(
            r.href(),
            "/o/default/r/repository/acme%2Fcheckout%20service"
        );
        let (p, q) = (r.href(), String::new());
        assert_eq!(Route::parse(&p, &q), r);
        assert_eq!(decode("a+b%2Fc"), "a b/c");
    }
}
