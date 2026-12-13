//! CatalogService handlers against the seeded database, called directly
//! (no network). Callers name themselves in an `x-test-caller` header, which
//! a test authenticator turns into the principal a verified token would give.

use std::sync::Arc;

use catalog_auth::Authenticator;
use catalog_core::{Error, Principal, SourceId};
use catalog_proto::v1 as pb;
use catalog_proto::v1::catalog_service_server::CatalogService;
use catalog_service::CatalogApi;
use catalog_store::{Store, StoreConfig};
use prost_types::value::Kind;
use tonic::{Code, Request};

const CAROL: &str = "carol";
const ALICE: &str = "alice";
const FEEDER: &str = "feeder";

/// Stands in for token verification. Maps caller names to what a verified
/// token would carry: the seed's Entra ID object ids (which are not valid
/// header values, hence the indirection), or a feeder.
struct TestAuth;

#[async_trait::async_trait]
impl Authenticator for TestAuth {
    async fn authenticate(&self, headers: &http::HeaderMap) -> Result<Principal, Error> {
        let caller = headers
            .get("x-test-caller")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Error::Unauthenticated("no caller".into()))?;
        let subject = match caller {
            "carol" => "8e3f…c33",
            "alice" => "0b1e…a11",
            "feeder" => {
                return Ok(Principal::Source {
                    source: SourceId::new("github").unwrap(),
                    client_id: "github-feeder".into(),
                });
            }
            other => other,
        };
        Ok(Principal::User {
            subject: subject.into(),
        })
    }
}

async fn api() -> Option<CatalogApi> {
    let db = catalog_test_db::seeded().await?;
    let store = Store::from_pool(
        db.pool(4).await,
        StoreConfig::new(SourceId::new("entra-id").unwrap()),
    )
    .await
    .unwrap();
    Some(CatalogApi::new(store, Arc::new(TestAuth)))
}

/// `msg` sent by `caller`.
fn from<T>(caller: &str, msg: T) -> Request<T> {
    let mut r = Request::new(msg);
    r.metadata_mut()
        .insert("x-test-caller", caller.parse().unwrap());
    r
}

fn get(r: &str) -> pb::GetResourceRequest {
    pb::GetResourceRequest { r#ref: r.into() }
}

#[tokio::test]
async fn get_returns_a_redacted_typed_resource() {
    let Some(api) = api().await else { return };
    let res = api
        .get_resource(from(CAROL, get("component:checkout-service")))
        .await
        .unwrap()
        .into_inner()
        .resource
        .unwrap();
    assert_eq!(
        (res.kind.as_str(), res.identifier.as_str()),
        ("component", "checkout-service")
    );
    assert_eq!(res.r#ref, "component:checkout-service");
    assert!(!res.sensitive_visible);
    assert_eq!(res.redacted, ["oncallRota", "monthlyCost"]);
    let props = res.properties.unwrap();
    assert!(!props.fields.contains_key("monthlyCost"));
    assert!(matches!(
        props.fields["tier"].kind,
        Some(Kind::StringValue(_))
    ));
    assert!(res.owners.contains(&"team:payments".to_owned()));
    assert!(res.created_at.is_some() && res.updated_at.is_some());
    assert!(res.freshness.values().all(|f| f.last_seen_at.is_some()));
}

#[tokio::test]
async fn hidden_and_missing_resources_are_both_not_found() {
    let Some(api) = api().await else { return };
    let hidden = api
        .get_resource(from(CAROL, get("aws_rds_instance:prod-4711/checkout-db")))
        .await
        .unwrap_err();
    let missing = api
        .get_resource(from(CAROL, get("component:does-not-exist")))
        .await
        .unwrap_err();
    assert_eq!(hidden.code(), Code::NotFound);
    assert_eq!(missing.code(), Code::NotFound);
    let owners = api
        .who_owns(from(
            CAROL,
            pb::WhoOwnsRequest {
                r#ref: "aws_rds_instance:prod-4711/checkout-db".into(),
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(owners.code(), Code::NotFound);
}

#[tokio::test]
async fn callers_must_be_known_people() {
    let Some(api) = api().await else { return };
    let anonymous = api
        .get_resource(Request::new(get("component:checkout-service")))
        .await
        .unwrap_err();
    assert_eq!(anonymous.code(), Code::Unauthenticated);
    let stranger = api
        .get_resource(from(
            "not-in-the-catalog",
            get("component:checkout-service"),
        ))
        .await
        .unwrap_err();
    assert_eq!(stranger.code(), Code::PermissionDenied);
    let feeder = api
        .get_resource(from(FEEDER, get("component:checkout-service")))
        .await
        .unwrap_err();
    assert_eq!(feeder.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn malformed_requests_are_invalid_arguments() {
    let Some(api) = api().await else { return };
    let bad = [
        api.get_resource(from(CAROL, get("no-colon")))
            .await
            .unwrap_err(),
        api.search_resources(from(
            CAROL,
            pb::SearchResourcesRequest {
                query: " ".into(),
                ..Default::default()
            },
        ))
        .await
        .unwrap_err(),
        api.search_resources(from(
            CAROL,
            pb::SearchResourcesRequest {
                query: "x".into(),
                limit: 101,
                ..Default::default()
            },
        ))
        .await
        .unwrap_err(),
        api.search_resources(from(
            CAROL,
            pb::SearchResourcesRequest {
                query: "x".into(),
                kind: "Bad-Kind".into(),
                ..Default::default()
            },
        ))
        .await
        .unwrap_err(),
        api.get_context(from(CAROL, pb::GetContextRequest::default()))
            .await
            .unwrap_err(),
        api.get_context(from(
            CAROL,
            pb::GetContextRequest {
                focus: vec!["component:checkout-service".into()],
                depth: Some(6),
                ..Default::default()
            },
        ))
        .await
        .unwrap_err(),
        api.get_context(from(
            CAROL,
            pb::GetContextRequest {
                focus: vec!["component:checkout-service".into()],
                max_resources: 501,
                ..Default::default()
            },
        ))
        .await
        .unwrap_err(),
    ];
    for s in bad {
        assert_eq!(s.code(), Code::InvalidArgument, "{s:?}");
    }
}

#[tokio::test]
async fn search_defaults_its_limit() {
    let Some(api) = api().await else { return };
    let found = api
        .search_resources(from(
            CAROL,
            pb::SearchResourcesRequest {
                query: "checkout".into(),
                ..Default::default()
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .resources;
    assert!(
        found
            .iter()
            .any(|r| r.r#ref == "component:checkout-service")
    );
    assert!(found.len() <= 20);
}

#[tokio::test]
async fn ownership_paths_mark_hidden_steps() {
    let Some(api) = api().await else { return };
    let asked = "aws_rds_instance:prod-4711/checkout-db";
    let paths = api
        .who_owns(from(
            ALICE,
            pb::WhoOwnsRequest {
                r#ref: asked.into(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .paths;
    assert!(!paths.is_empty());
    for p in paths {
        assert_eq!(p.steps[0].r#ref, asked);
        assert!(p.steps[0].via.is_empty());
        assert_eq!(p.steps.last().unwrap().r#ref, p.owner);
        for s in &p.steps {
            assert_eq!(s.hidden, s.r#ref.is_empty());
        }
    }
}

#[tokio::test]
async fn context_depth_defaults_to_two_and_zero_means_focus_only() {
    let Some(api) = api().await else { return };
    let ask = |depth| {
        from(
            ALICE,
            pb::GetContextRequest {
                focus: vec!["component:checkout-service".into()],
                depth,
                max_resources: 0,
            },
        )
    };
    let default = api.get_context(ask(None)).await.unwrap().into_inner();
    let two = api.get_context(ask(Some(2))).await.unwrap().into_inner();
    assert_eq!(default, two);
    assert!(default.resources.iter().any(|c| c.depth == 2));
    let zero = api.get_context(ask(Some(0))).await.unwrap().into_inner();
    assert_eq!(zero.resources.len(), 1);
    assert!(zero.links.is_empty());
}
