//! OpenBao answers → catalog resources: pure functions.

use catalog_feeder::Observation;
use serde_json::{Value, json};

/// One `path "…" { capabilities = [...] }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The path, perhaps with `*` or `+`.
    pub path: String,
    /// What the policy allows there.
    pub capabilities: Vec<String>,
}

/// The rules of a policy in HCL. Only the shape OpenBao's own docs use:
/// `path "<p>" { capabilities = ["read", …] }`, one block per path.
pub fn rules(hcl: &str) -> Vec<Rule> {
    let mut out = Vec::new();
    let mut rest = hcl;
    while let Some(i) = rest.find("path") {
        rest = &rest[i + 4..];
        let Some(open) = rest.find('"') else { break };
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else { break };
        let path = after[..close].to_owned();
        let body_start = after[close..].find('{').map(|b| close + b + 1);
        let Some(start) = body_start else { break };
        let Some(len) = after[start..].find('}') else {
            break;
        };
        let body = &after[start..start + len];
        let capabilities = body
            .split_once("capabilities")
            .and_then(|(_, c)| {
                let l = c.find('[')?;
                let r = c[l..].find(']')? + l;
                Some(
                    c[l + 1..r]
                        .split(',')
                        .map(|s| s.trim().trim_matches('"').to_owned())
                        .filter(|s| !s.is_empty())
                        .collect(),
                )
            })
            .unwrap_or_default();
        out.push(Rule { path, capabilities });
        rest = &after[start + len..];
    }
    out
}

/// The `openbao_secret` a rule names exactly (`<mount>/data/<p>` or
/// `<mount>/metadata/<p>` on the KV v2 mount `kv_mount`).
pub fn granted_secret(kv_mount: &str, rule: &Rule) -> Option<String> {
    if rule.path.contains('*')
        || rule.path.contains('+')
        || rule.capabilities.iter().all(|c| c == "deny")
    {
        return None;
    }
    let p = rule.path.strip_prefix(kv_mount)?.strip_prefix('/')?;
    let p = p
        .strip_prefix("data/")
        .or_else(|| p.strip_prefix("metadata/"))?;
    (!p.is_empty()).then(|| format!("openbao_secret:{kv_mount}/{p}"))
}

/// A KV v2 secret, from its metadata (`GET <mount>/metadata/<path>`).
pub fn secret(kv_mount: &str, path: &str, meta: &Value) -> Observation {
    let d = &meta["data"];
    let versions = d["versions"].as_object().map_or(0, |v| v.len());
    let mut o = Observation::new("openbao_secret", format!("{kv_mount}/{path}"))
        .title(path)
        .property("mount", kv_mount)
        .property("currentVersion", d["current_version"].as_u64().unwrap_or(0))
        .property("versions", versions);
    for (key, field) in [("created", "created_time"), ("updated", "updated_time")] {
        if let Some(t) = d[field].as_str() {
            o = o.property(key, t);
        }
    }
    o
}

/// A policy, from its HCL.
pub fn policy(kv_mount: &str, name: &str, hcl: &str) -> Observation {
    let rules = rules(hcl);
    let mut grants: Vec<String> = rules
        .iter()
        .filter_map(|r| granted_secret(kv_mount, r))
        .collect();
    grants.sort();
    grants.dedup();
    let shown: Vec<Value> = rules
        .iter()
        .map(|r| json!({"path": r.path, "capabilities": r.capabilities}))
        .collect();
    Observation::new("openbao_policy", name)
        .title(name)
        .property("rules", shown)
        .link("grants", grants)
}

/// A Kubernetes auth role (`GET auth/<mount>/role/<name>`).
pub fn role(auth_mount: &str, cluster: &str, name: &str, body: &Value) -> Observation {
    let d = &body["data"];
    let list = |k: &str| -> Vec<String> {
        match &d[k] {
            Value::Array(a) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            Value::String(s) => s
                .split(',')
                .map(|x| x.trim().to_owned())
                .filter(|x| !x.is_empty())
                .collect(),
            _ => Vec::new(),
        }
    };
    let names = list("bound_service_account_names");
    let namespaces = list("bound_service_account_namespaces");
    let policies = list("token_policies");
    let accounts: Vec<String> = namespaces
        .iter()
        .filter(|ns| !ns.contains('*'))
        .flat_map(|ns| {
            names
                .iter()
                .filter(|n| !n.contains('*'))
                .map(move |n| format!("k8s_service_account:{cluster}/{ns}/{n}"))
        })
        .collect();
    Observation::new("openbao_role", format!("{auth_mount}/{name}"))
        .title(name)
        .property("boundServiceAccountNames", names)
        .property("boundServiceAccountNamespaces", namespaces)
        .property("audience", d["audience"].as_str().unwrap_or_default())
        .property("tokenTtl", d["token_ttl"].clone())
        .link(
            "policies",
            policies
                .iter()
                .filter(|p| p.as_str() != "default")
                .map(|p| format!("openbao_policy:{p}"))
                .collect::<Vec<_>>(),
        )
        .link("serviceAccounts", accounts)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HCL: &str = r#"
path "secret/data/postgres/apps/catalog" { capabilities = ["read"] }
path "secret/metadata/*" {
  capabilities = ["list", "read"]
}
path "sys/policies/acl/*" { capabilities = ["read", "list"] }
"#;

    #[test]
    fn parses_policies_and_links_exact_secrets_only() {
        let r = rules(HCL);
        assert_eq!(r.len(), 3);
        assert_eq!(r[1].path, "secret/metadata/*");
        assert_eq!(r[1].capabilities, ["list", "read"]);
        let o = policy("secret", "catalog", HCL).into_proto();
        assert_eq!(
            o.links["grants"].refs,
            ["openbao_secret:secret/postgres/apps/catalog"]
        );
    }

    #[test]
    fn roles_link_policies_and_service_accounts() {
        let body = serde_json::json!({"data": {
            "bound_service_account_names": ["catalog"],
            "bound_service_account_namespaces": ["catalog", "*"],
            "token_policies": ["catalog", "default"], "audience": "openbao", "token_ttl": 600}});
        let o = role("kubernetes", "kind-kind", "catalog", &body).into_proto();
        assert_eq!(o.links["policies"].refs, ["openbao_policy:catalog"]);
        assert_eq!(
            o.links["serviceAccounts"].refs,
            ["k8s_service_account:kind-kind/catalog/catalog"]
        );
    }

    #[test]
    fn secrets_carry_metadata_only() {
        let meta = serde_json::json!({"data": {"current_version": 3, "versions": {"1": {}, "2": {}, "3": {}},
            "updated_time": "2026-12-13T10:00:00Z"}});
        let o = secret("secret", "catalog/server", &meta);
        assert_eq!(o.reference(), "openbao_secret:secret/catalog/server");
        let p = catalog_client::json::from_struct(o.into_proto().properties.unwrap());
        assert_eq!(p["currentVersion"], 3);
        assert_eq!(p["versions"], 3);
    }
}
