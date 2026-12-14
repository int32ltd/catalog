-- The kinds and sources of the platform feeders: Kubernetes, the OCI
-- registry, GitHub and OpenBao, and the ZITADEL feeder's projects and
-- clients. Safe to re-run: every definition is an upsert. Run after
-- zitadel.sql, as the database owner (see deploy/README.md).
--
-- Visibility is `org` for all of them: they describe infrastructure, and
-- none has a sensitive property (the OpenBao feeder records secret paths
-- and versions, never values). Where secret paths themselves are
-- sensitive, make `openbao_secret` `owner` and give the secrets owners.

set role catalog;

-- Kubernetes ------------------------------------------------------------------
select catalog.define_kind('{"identifier": "k8s_cluster", "title": "Kubernetes cluster", "visibility": "org",
  "description": "A Kubernetes cluster", "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "k8s_namespace", "title": "Kubernetes namespace", "visibility": "org",
  "links": {"cluster": {"target": "k8s_cluster"}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "k8s_service_account", "title": "Kubernetes service account", "visibility": "org",
  "links": {"namespace": {"target": "k8s_namespace"}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "k8s_workload", "title": "Kubernetes workload", "visibility": "org",
  "description": "A Deployment, StatefulSet or DaemonSet",
  "links": {"namespace": {"target": "k8s_namespace"},
            "serviceAccount": {"target": "k8s_service_account"},
            "images": {"target": "oci_image", "many": true}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "k8s_service", "title": "Kubernetes service", "visibility": "org",
  "links": {"namespace": {"target": "k8s_namespace"},
            "selects": {"target": "k8s_workload", "many": true}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "k8s_route", "title": "HTTP route", "visibility": "org",
  "description": "A Gateway API HTTPRoute: hostnames to services",
  "links": {"namespace": {"target": "k8s_namespace"},
            "backends": {"target": "k8s_service", "many": true}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "tls_certificate", "title": "TLS certificate", "visibility": "org",
  "description": "A cert-manager Certificate",
  "links": {"namespace": {"target": "k8s_namespace"}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "k8s_external_secret", "title": "External secret", "visibility": "org",
  "description": "An External Secrets Operator ExternalSecret: OpenBao paths synced into a Kubernetes Secret",
  "links": {"namespace": {"target": "k8s_namespace"},
            "reads": {"target": "openbao_secret", "many": true}}, "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "postgres_cluster", "title": "PostgreSQL cluster", "visibility": "org",
  "description": "A CloudNativePG Cluster",
  "links": {"namespace": {"target": "k8s_namespace"}}, "staleAfter": "2 days"}');

-- Registry --------------------------------------------------------------------
select catalog.define_kind('{"identifier": "git_repository", "title": "Git repository", "visibility": "org",
  "staleAfter": "2 days"}');
select catalog.define_kind('{"identifier": "oci_repository", "title": "Image repository", "visibility": "org",
  "staleAfter": "1 day"}');
select catalog.define_kind('{"identifier": "oci_image", "title": "Container image", "visibility": "org",
  "links": {"repository": {"target": "oci_repository"},
            "sourceRepository": {"target": "git_repository"}}, "staleAfter": "1 day"}');

-- OpenBao ---------------------------------------------------------------------
select catalog.define_kind('{"identifier": "openbao_secret", "title": "OpenBao secret", "visibility": "org",
  "description": "A KV v2 secret: its path and versions, never its value", "staleAfter": "1 day"}');
select catalog.define_kind('{"identifier": "openbao_policy", "title": "OpenBao policy", "visibility": "org",
  "links": {"grants": {"target": "openbao_secret", "many": true}}, "staleAfter": "1 day"}');
select catalog.define_kind('{"identifier": "openbao_role", "title": "OpenBao role", "visibility": "org",
  "description": "A Kubernetes auth role: which service accounts log in with which policies",
  "links": {"policies": {"target": "openbao_policy", "many": true},
            "serviceAccounts": {"target": "k8s_service_account", "many": true}}, "staleAfter": "1 day"}');

-- ZITADEL projects and clients --------------------------------------------------
select catalog.define_kind('{"identifier": "zitadel_project", "title": "ZITADEL project", "visibility": "org",
  "links": {"groups": {"target": "identity_group", "many": true}}, "staleAfter": "1 day"}');
select catalog.define_kind('{"identifier": "oidc_client", "title": "OIDC client", "visibility": "org",
  "description": "An application that signs people in or calls APIs with ZITADEL tokens",
  "links": {"project": {"target": "zitadel_project"}}, "staleAfter": "1 day"}');

-- Sources ---------------------------------------------------------------------
select catalog.define_source('{"identifier": "kubernetes", "connector": "kubernetes", "freshnessSlo": "1 minute",
  "fullScanInterval": "1 hour",
  "writes": {"kinds": ["k8s_cluster", "k8s_namespace", "k8s_service_account", "k8s_workload", "k8s_service",
                       "k8s_route", "tls_certificate", "k8s_external_secret", "postgres_cluster"]}}');
select catalog.define_source('{"identifier": "registry", "connector": "oci-registry", "freshnessSlo": "10 minutes",
  "fullScanInterval": "5 minutes",
  "writes": {"kinds": ["oci_repository", "oci_image"]}}');
select catalog.define_source('{"identifier": "github", "connector": "github", "freshnessSlo": "5 minutes",
  "fullScanInterval": "1 hour",
  "writes": {"kinds": ["git_repository"]}}');
select catalog.define_source('{"identifier": "openbao", "connector": "openbao", "freshnessSlo": "10 minutes",
  "fullScanInterval": "5 minutes",
  "writes": {"kinds": ["openbao_secret", "openbao_policy", "openbao_role"]}}');
select catalog.define_source('{"identifier": "zitadel", "connector": "zitadel", "freshnessSlo": "5 minutes",
  "writes": {"kinds": ["user", "identity_group", "zitadel_project", "oidc_client"],
             "ownsProperties": {"user": ["email"], "identity_group": ["provider", "objectId"]}}}');
