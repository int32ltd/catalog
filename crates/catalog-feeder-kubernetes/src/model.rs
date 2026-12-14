//! Kubernetes objects → catalog resources: pure functions, no I/O.
//!
//! Every ref starts with the cluster name, so several clusters can feed one
//! catalog: `k8s_workload:kind-kind/catalog/deployment/catalog`.

use std::collections::BTreeMap;

use catalog_feeder::Observation;
use serde_json::{Value, json};

/// One kind of object the feeder lists and watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stream {
    /// The cursor's stream name, for example `deployments`.
    pub name: &'static str,
    /// The cluster-wide collection path.
    pub path: &'static str,
    /// Whether the objects are workloads (services select them).
    pub workload: bool,
}

/// Everything watched. A stream whose API the cluster doesn't serve (a CRD
/// that isn't installed) is skipped.
pub const STREAMS: &[Stream] = &[
    Stream {
        name: "namespaces",
        path: "/api/v1/namespaces",
        workload: false,
    },
    Stream {
        name: "deployments",
        path: "/apis/apps/v1/deployments",
        workload: true,
    },
    Stream {
        name: "statefulsets",
        path: "/apis/apps/v1/statefulsets",
        workload: true,
    },
    Stream {
        name: "daemonsets",
        path: "/apis/apps/v1/daemonsets",
        workload: true,
    },
    Stream {
        name: "services",
        path: "/api/v1/services",
        workload: false,
    },
    Stream {
        name: "serviceaccounts",
        path: "/api/v1/serviceaccounts",
        workload: false,
    },
    Stream {
        name: "httproutes",
        path: "/apis/gateway.networking.k8s.io/v1/httproutes",
        workload: false,
    },
    Stream {
        name: "certificates",
        path: "/apis/cert-manager.io/v1/certificates",
        workload: false,
    },
    Stream {
        name: "externalsecrets",
        path: "/apis/external-secrets.io/v1/externalsecrets",
        workload: false,
    },
    Stream {
        name: "postgresclusters",
        path: "/apis/postgresql.cnpg.io/v1/clusters",
        workload: false,
    },
];

/// The stream called `name`.
pub fn stream(name: &str) -> Option<&'static Stream> {
    STREAMS.iter().find(|s| s.name == name)
}

/// `metadata.namespace` and `metadata.name`.
pub fn key(obj: &Value) -> (String, String) {
    let m = &obj["metadata"];
    (
        str_of(&m["namespace"]).to_owned(),
        str_of(&m["name"]).to_owned(),
    )
}

fn str_of(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// The object without what the catalog never needs, to keep the cache
/// small: managed fields, annotations (they can hold whole manifests), and
/// for ExternalSecrets the template, which may embed secret formats.
pub fn trim(mut obj: Value) -> Value {
    if let Some(m) = obj["metadata"].as_object_mut() {
        m.remove("managedFields");
        m.remove("annotations");
    }
    if let Some(t) = obj["spec"]["target"].as_object_mut() {
        t.remove("template");
    }
    obj
}

/// The catalog ref of `obj` from `stream`.
pub fn reference(cluster: &str, stream: &Stream, obj: &Value) -> String {
    let (ns, name) = key(obj);
    match stream.name {
        "namespaces" => format!("k8s_namespace:{cluster}/{name}"),
        "deployments" => format!("k8s_workload:{cluster}/{ns}/deployment/{name}"),
        "statefulsets" => format!("k8s_workload:{cluster}/{ns}/statefulset/{name}"),
        "daemonsets" => format!("k8s_workload:{cluster}/{ns}/daemonset/{name}"),
        "services" => format!("k8s_service:{cluster}/{ns}/{name}"),
        "serviceaccounts" => format!("k8s_service_account:{cluster}/{ns}/{name}"),
        "httproutes" => format!("k8s_route:{cluster}/{ns}/{name}"),
        "certificates" => format!("tls_certificate:{cluster}/{ns}/{name}"),
        "externalsecrets" => format!("k8s_external_secret:{cluster}/{ns}/{name}"),
        "postgresclusters" => format!("postgres_cluster:{cluster}/{ns}/{name}"),
        other => format!("k8s_object:{cluster}/{other}/{ns}/{name}"),
    }
}

fn split(r: &str) -> (&str, &str) {
    r.split_once(':').unwrap_or(("", r))
}

/// The cluster itself.
pub fn cluster(cluster: &str, version: &Value) -> Observation {
    Observation::new("k8s_cluster", cluster)
        .title(cluster)
        .property("version", str_of(&version["gitVersion"]))
        .property("platform", str_of(&version["platform"]))
}

/// What the catalog records about `obj`. `workloads_in` gives the cached
/// workloads of a namespace, for the services that select them.
pub fn describe(
    cluster: &str,
    stream: &Stream,
    obj: &Value,
    workloads_in: &dyn Fn(&str) -> Vec<(&'static Stream, Value)>,
) -> Observation {
    let (ns, name) = key(obj);
    let r = reference(cluster, stream, obj);
    let (kind, identifier) = split(&r);
    let namespace = format!("k8s_namespace:{cluster}/{ns}");
    let spec = &obj["spec"];
    let status = &obj["status"];
    let o = Observation::new(kind, identifier)
        .title(name.clone())
        .external_id(str_of(&obj["metadata"]["uid"]));
    let o = if let Some(created) = obj["metadata"]["creationTimestamp"].as_str() {
        o.property("created", created)
    } else {
        o
    };
    match stream.name {
        "namespaces" => o
            .property("phase", str_of(&status["phase"]))
            .property("labels", labels(&obj["metadata"]["labels"]))
            .link("cluster", [format!("k8s_cluster:{cluster}")]),
        "deployments" | "statefulsets" | "daemonsets" => {
            let pod = &spec["template"]["spec"];
            let images: Vec<String> = containers(pod)
                .iter()
                .filter_map(|c| c["image"].as_str().map(str::to_owned))
                .collect();
            let pinned: Vec<String> = images
                .iter()
                .filter(|i| i.contains("@sha256:"))
                .map(|i| format!("oci_image:{i}"))
                .collect();
            let sa = pod["serviceAccountName"].as_str().unwrap_or("default");
            let desired = if stream.name == "daemonsets" {
                status["desiredNumberScheduled"].as_u64().unwrap_or(0)
            } else {
                spec["replicas"].as_u64().unwrap_or(1)
            };
            let ready = if stream.name == "daemonsets" {
                status["numberReady"].as_u64().unwrap_or(0)
            } else {
                status["readyReplicas"].as_u64().unwrap_or(0)
            };
            o.property("workloadKind", str_of(&obj["kind"]))
                .property("replicas", desired)
                .property("readyReplicas", ready)
                .property("images", images)
                .property("labels", labels(&obj["metadata"]["labels"]))
                .link("namespace", [namespace])
                .link(
                    "serviceAccount",
                    [format!("k8s_service_account:{cluster}/{ns}/{sa}")],
                )
                .link("images", pinned)
        }
        "services" => {
            let ports: Vec<String> = spec["ports"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    format!(
                        "{}/{}",
                        p["port"].as_u64().unwrap_or(0),
                        p["protocol"].as_str().unwrap_or("TCP")
                    )
                })
                .collect();
            let selector = spec["selector"].as_object().cloned().unwrap_or_default();
            let selects: Vec<String> = if selector.is_empty() {
                Vec::new()
            } else {
                workloads_in(&ns)
                    .into_iter()
                    .filter(|(_, w)| {
                        let l = &w["spec"]["template"]["metadata"]["labels"];
                        selector.iter().all(|(k, v)| l.get(k) == Some(v))
                    })
                    .map(|(s, w)| reference(cluster, s, &w))
                    .collect()
            };
            o.property("type", str_of(&spec["type"]))
                .property("ports", ports)
                .property("selector", Value::Object(selector))
                .link("namespace", [namespace])
                .link("selects", selects)
        }
        "serviceaccounts" => o.link("namespace", [namespace]),
        "httproutes" => {
            let hostnames: Vec<String> = spec["hostnames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| h.as_str().map(str::to_owned))
                .collect();
            let urls: Vec<String> = hostnames.iter().map(|h| format!("https://{h}")).collect();
            let mut backends: Vec<String> = spec["rules"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|r| r["backendRefs"].as_array().cloned().unwrap_or_default())
                .filter(|b| b["kind"].as_str().unwrap_or("Service") == "Service")
                .map(|b| {
                    let bns = b["namespace"].as_str().unwrap_or(&ns);
                    format!("k8s_service:{cluster}/{bns}/{}", str_of(&b["name"]))
                })
                .collect();
            backends.sort();
            backends.dedup();
            let gateways: Vec<String> = spec["parentRefs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    format!(
                        "{}/{}",
                        p["namespace"].as_str().unwrap_or(&ns),
                        str_of(&p["name"])
                    )
                })
                .collect();
            let title = hostnames.first().cloned().unwrap_or(name);
            o.title(title)
                .property("hostnames", hostnames)
                .property("urls", urls)
                .property("gateways", gateways)
                .link("namespace", [namespace])
                .link("backends", backends)
        }
        "certificates" => o
            .property("dnsNames", spec["dnsNames"].clone())
            .property(
                "issuer",
                format!(
                    "{}/{}",
                    str_of(&spec["issuerRef"]["kind"]),
                    str_of(&spec["issuerRef"]["name"])
                ),
            )
            .property("notAfter", status["notAfter"].clone())
            .property("renewalTime", status["renewalTime"].clone())
            .property("ready", condition(status, "Ready"))
            .link("namespace", [namespace]),
        "externalsecrets" => {
            let mut keys: Vec<String> = spec["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d["remoteRef"]["key"].as_str().map(str::to_owned))
                .chain(
                    spec["dataFrom"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|d| d["extract"]["key"].as_str().map(str::to_owned)),
                )
                .collect();
            keys.sort();
            keys.dedup();
            let reads: Vec<String> = keys
                .iter()
                .map(|k| format!("openbao_secret:secret/{}", k.trim_matches('/')))
                .collect();
            o.property(
                "store",
                format!(
                    "{}/{}",
                    str_of(&spec["secretStoreRef"]["kind"]),
                    str_of(&spec["secretStoreRef"]["name"])
                ),
            )
            .property(
                "targetSecret",
                spec["target"]["name"].as_str().unwrap_or(&name),
            )
            .property("refreshInterval", str_of(&spec["refreshInterval"]))
            .property("ready", condition(status, "Ready"))
            .link("namespace", [namespace])
            .link("reads", reads)
        }
        "postgresclusters" => o
            .property("instances", spec["instances"].as_u64().unwrap_or(0))
            .property(
                "readyInstances",
                status["readyInstances"].as_u64().unwrap_or(0),
            )
            .property("phase", str_of(&status["phase"]))
            .property("image", str_of(&status["image"]))
            .link("namespace", [namespace]),
        _ => o.link("namespace", [namespace]),
    }
}

fn containers(pod: &Value) -> Vec<Value> {
    ["initContainers", "containers"]
        .iter()
        .flat_map(|k| pod[*k].as_array().cloned().unwrap_or_default())
        .collect()
}

fn labels(v: &Value) -> Value {
    let m: BTreeMap<String, Value> = v
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    json!(m)
}

/// Whether condition `ty` is `True`.
fn condition(status: &Value, ty: &str) -> bool {
    status["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["type"] == ty && c["status"] == "True")
}

#[cfg(test)]
mod tests {
    use catalog_feeder::Observation;
    use serde_json::json;

    use super::*;

    fn props(o: &Observation) -> serde_json::Value {
        let p = o.clone().into_proto();
        serde_json::Value::Object(catalog_client::json::from_struct(p.properties.unwrap()))
    }

    fn links(o: &Observation, name: &str) -> Vec<String> {
        o.clone()
            .into_proto()
            .links
            .get(name)
            .map(|t| t.refs.clone())
            .unwrap_or_default()
    }

    fn deployment() -> Value {
        json!({
            "kind": "Deployment",
            "metadata": {"namespace": "catalog", "name": "catalog", "uid": "u1",
                         "labels": {"app": "catalog"}, "managedFields": [{}], "annotations": {"a": "b"}},
            "spec": {"replicas": 1, "template": {
                "metadata": {"labels": {"app": "catalog", "tier": "api"}},
                "spec": {"serviceAccountName": "catalog", "containers": [
                    {"image": "registry.dev.test/catalog@sha256:abc"},
                    {"image": "docker.io/library/busybox:1"}]}}},
            "status": {"readyReplicas": 1}
        })
    }

    #[test]
    fn workloads_link_their_namespace_account_and_pinned_images() {
        let s = stream("deployments").unwrap();
        let o = describe("kind-kind", s, &deployment(), &|_| Vec::new());
        assert_eq!(
            o.reference(),
            "k8s_workload:kind-kind/catalog/deployment/catalog"
        );
        assert_eq!(links(&o, "namespace"), ["k8s_namespace:kind-kind/catalog"]);
        assert_eq!(
            links(&o, "serviceAccount"),
            ["k8s_service_account:kind-kind/catalog/catalog"]
        );
        assert_eq!(
            links(&o, "images"),
            ["oci_image:registry.dev.test/catalog@sha256:abc"]
        );
        let p = props(&o);
        assert_eq!(p["replicas"], 1);
        assert_eq!(p["readyReplicas"], 1);
        assert_eq!(p["images"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn services_select_workloads_by_their_pod_labels() {
        let svc = json!({"metadata": {"namespace": "catalog", "name": "catalog"},
                         "spec": {"type": "ClusterIP", "selector": {"app": "catalog"},
                                  "ports": [{"port": 8080, "protocol": "TCP"}]}});
        let other = json!({"metadata": {"namespace": "catalog", "name": "feeder"},
            "spec": {"template": {"metadata": {"labels": {"app": "feeder"}}}}});
        let s = stream("services").unwrap();
        let dep = stream("deployments").unwrap();
        let o = describe("c", s, &svc, &|ns| {
            assert_eq!(ns, "catalog");
            vec![(dep, deployment()), (dep, other.clone())]
        });
        assert_eq!(
            links(&o, "selects"),
            ["k8s_workload:c/catalog/deployment/catalog"]
        );
        assert_eq!(props(&o)["ports"], json!(["8080/TCP"]));
    }

    #[test]
    fn routes_name_their_hosts_and_backends() {
        let route = json!({"metadata": {"namespace": "catalog", "name": "catalog"},
            "spec": {"hostnames": ["catalog.dev.test"],
                     "parentRefs": [{"name": "eg", "namespace": "gateway"}],
                     "rules": [{"backendRefs": [{"name": "catalog", "port": 8080}]},
                               {"backendRefs": [{"name": "catalog", "port": 8080}]}]}});
        let o = describe("c", stream("httproutes").unwrap(), &route, &|_| Vec::new());
        assert_eq!(links(&o, "backends"), ["k8s_service:c/catalog/catalog"]);
        let p = props(&o);
        assert_eq!(p["urls"], json!(["https://catalog.dev.test"]));
        assert_eq!(p["gateways"], json!(["gateway/eg"]));
        assert_eq!(o.clone().into_proto().title, "catalog.dev.test");
    }

    #[test]
    fn external_secrets_point_at_openbao_paths_and_drop_templates() {
        let es = trim(
            json!({"metadata": {"namespace": "catalog", "name": "registry-pull"},
            "spec": {"secretStoreRef": {"kind": "ClusterSecretStore", "name": "openbao"},
                     "dataFrom": [{"extract": {"key": "registry/robots/pull"}}],
                     "target": {"name": "registry-pull", "template": {"data": {"x": "{{ .password }}"}}}},
            "status": {"conditions": [{"type": "Ready", "status": "True"}]}}),
        );
        assert!(es["spec"]["target"].get("template").is_none());
        let o = describe("c", stream("externalsecrets").unwrap(), &es, &|_| {
            Vec::new()
        });
        assert_eq!(
            links(&o, "reads"),
            ["openbao_secret:secret/registry/robots/pull"]
        );
        assert_eq!(props(&o)["ready"], true);
    }

    #[test]
    fn trimming_drops_managed_fields_and_annotations() {
        let d = trim(deployment());
        assert!(d["metadata"].get("managedFields").is_none());
        assert!(d["metadata"].get("annotations").is_none());
        assert_eq!(key(&d), ("catalog".into(), "catalog".into()));
    }
}
