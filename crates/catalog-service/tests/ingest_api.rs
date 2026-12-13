//! IngestService handlers against the seeded database, called directly.
//! `x-test-caller: feeder` is the github source; any other caller is a person.

use std::sync::Arc;

use catalog_auth::Authenticator;
use catalog_core::{Error, Principal, SourceId};
use catalog_proto::v1 as pb;
use catalog_proto::v1::catalog_service_server::CatalogService;
use catalog_proto::v1::ingest_service_server::IngestService;
use catalog_service::{CatalogApi, IngestApi};
use catalog_store::{Store, StoreConfig};
use prost_types::value::Kind;
use tonic::{Code, Request};

struct TestAuth;

#[async_trait::async_trait]
impl Authenticator for TestAuth {
    async fn authenticate(&self, headers: &http::HeaderMap) -> Result<Principal, Error> {
        match headers.get("x-test-caller").and_then(|v| v.to_str().ok()) {
            Some("feeder") => Ok(Principal::Source {
                source: SourceId::new("github").unwrap(),
                client_id: "github-feeder".into(),
            }),
            Some("carol") => Ok(Principal::User {
                subject: "8e3f…c33".into(),
            }),
            Some(other) => Ok(Principal::User {
                subject: other.into(),
            }),
            None => Err(Error::Unauthenticated("no caller".into())),
        }
    }
}

async fn apis() -> Option<(IngestApi, CatalogApi)> {
    let db = catalog_test_db::seeded().await?;
    let store = Store::from_pool(
        db.pool(4).await,
        StoreConfig::new(SourceId::new("entra-id").unwrap()),
    )
    .await
    .unwrap();
    let auth: Arc<dyn Authenticator> = Arc::new(TestAuth);
    Some((
        IngestApi::new(store.clone(), auth.clone()),
        CatalogApi::new(store, auth),
    ))
}

fn from<T>(caller: &str, msg: T) -> Request<T> {
    let mut r = Request::new(msg);
    r.metadata_mut()
        .insert("x-test-caller", caller.parse().unwrap());
    r
}

fn value(kind: Kind) -> prost_types::Value {
    prost_types::Value { kind: Some(kind) }
}

fn component(id: &str) -> pb::Observation {
    pb::Observation {
        kind: "component".into(),
        identifier: id.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_feeder_runs_a_full_sync_and_people_see_the_result() {
    let Some((ingest, read)) = apis().await else {
        return;
    };
    let run = ingest
        .start_run(from(
            "feeder",
            pb::StartRunRequest {
                mode: pb::RunMode::Full.into(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .run_id;

    let mut o = component("ranking-service");
    o.title = "Ranking Service".into();
    o.properties = Some(prost_types::Struct {
        fields: [
            (
                "language".to_owned(),
                value(Kind::StringValue("rust".into())),
            ),
            ("tier".to_owned(), value(Kind::StringValue("tier-2".into()))),
        ]
        .into(),
    });
    o.links.insert(
        "owner".into(),
        pb::Targets {
            refs: vec!["team:search".into()],
        },
    );
    let written = ingest
        .ingest(from(
            "feeder",
            pb::IngestRequest {
                run_id: run,
                observations: vec![o],
                ..Default::default()
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .written;
    assert_eq!(written, 1);

    let finished = ingest
        .finish_run(from("feeder", pb::FinishRunRequest { run_id: run }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(finished.status(), pb::RunStatus::Completed);

    let got = read
        .get_resource(from(
            "carol",
            pb::GetResourceRequest {
                r#ref: "component:ranking-service".into(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .resource
        .unwrap();
    assert_eq!(got.title, "Ranking Service");
    assert_eq!(got.owners, ["team:search"]);
    assert_eq!(got.provenance["language"], "github");
    // Everything else github had and this run didn't report is now stale.
    let checkout = read
        .get_resource(from(
            "carol",
            pb::GetResourceRequest {
                r#ref: "component:checkout-service".into(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .resource
        .unwrap();
    assert!(checkout.freshness["github"].stale);
}

#[tokio::test]
async fn people_cannot_ingest() {
    let Some((ingest, _)) = apis().await else {
        return;
    };
    let err = ingest
        .ingest(from(
            "carol",
            pb::IngestRequest {
                run_id: 0,
                observations: vec![component("x")],
                ..Default::default()
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::PermissionDenied);
    let err = ingest
        .start_run(Request::new(pb::StartRunRequest::default()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn bad_batches_name_the_observation() {
    let Some((ingest, _)) = apis().await else {
        return;
    };
    let send = |observations| {
        ingest.ingest(from(
            "feeder",
            pb::IngestRequest {
                run_id: 0,
                observations,
                ..Default::default()
            },
        ))
    };

    assert_eq!(
        send(vec![]).await.unwrap_err().code(),
        Code::InvalidArgument
    );
    assert_eq!(
        send(vec![component("x"); 1001]).await.unwrap_err().code(),
        Code::InvalidArgument
    );

    let mut bad_kind = component("x");
    bad_kind.kind = "Not A Kind".into();
    let err = send(vec![component("a"), component("b"), bad_kind])
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument);
    assert!(
        err.message().starts_with("observation 2:"),
        "{}",
        err.message()
    );

    let mut bad_link = component("x");
    bad_link.links.insert(
        "owner".into(),
        pb::Targets {
            refs: vec!["no-colon".into()],
        },
    );
    let err = send(vec![bad_link]).await.unwrap_err();
    assert!(err.message().contains("links.owner"), "{}", err.message());

    // Valid in shape, refused by the database: github may not write users.
    let user = pb::Observation {
        kind: "user".into(),
        identifier: "mallory".into(),
        ..Default::default()
    };
    let err = send(vec![component("fine"), user]).await.unwrap_err();
    assert_eq!(err.code(), Code::PermissionDenied);
    assert!(
        err.message().starts_with("observation 1:"),
        "{}",
        err.message()
    );
}

#[tokio::test]
async fn an_aborted_run_takes_no_more_writes() {
    let Some((ingest, _)) = apis().await else {
        return;
    };
    let run = ingest
        .start_run(from(
            "feeder",
            pb::StartRunRequest {
                mode: pb::RunMode::Delta.into(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .run_id;
    ingest
        .abort_run(from(
            "feeder",
            pb::AbortRunRequest {
                run_id: run,
                reason: "GitHub API rate limit".into(),
            },
        ))
        .await
        .unwrap();
    let err = ingest
        .ingest(from(
            "feeder",
            pb::IngestRequest {
                run_id: run,
                observations: vec![component("late")],
                ..Default::default()
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::FailedPrecondition);
    let err = ingest
        .finish_run(from("feeder", pb::FinishRunRequest { run_id: 999_999 }))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::NotFound);
}

#[tokio::test]
async fn retract_reports_whether_anything_changed() {
    let Some((ingest, _)) = apis().await else {
        return;
    };
    let ask = || {
        from(
            "feeder",
            pb::RetractRequest {
                r#ref: "repository:github/acme/checkout-service".into(),
                reason: "archived".into(),
                observed_at: None,
            },
        )
    };
    assert!(ingest.retract(ask()).await.unwrap().into_inner().retracted);
    assert!(!ingest.retract(ask()).await.unwrap().into_inner().retracted);
}

#[tokio::test]
async fn a_batch_carries_retractions_and_cursors_atomically() {
    let Some((ingest, _)) = apis().await else {
        return;
    };
    let batch = |observations, retractions, cursor: &str| {
        from(
            "feeder",
            pb::IngestRequest {
                run_id: 0,
                observations,
                retractions,
                cursors: vec![pb::Cursor {
                    stream: "events".into(),
                    value: cursor.into(),
                    updated_at: None,
                }],
            },
        )
    };
    let gone = |r: &str| pb::Retraction {
        r#ref: r.into(),
        reason: "deleted".into(),
        observed_at: None,
    };
    let stored = || async {
        ingest
            .get_cursors(from("feeder", pb::GetCursorsRequest {}))
            .await
            .unwrap()
            .into_inner()
            .cursors
            .into_iter()
            .map(|c| c.value)
            .collect::<Vec<_>>()
    };

    // One bad retraction: nothing in the batch is applied, cursor included.
    let err = ingest
        .ingest(batch(vec![component("kept")], vec![gone("not a ref")], "7"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument);
    assert!(
        err.message().starts_with("retraction 0:"),
        "{}",
        err.message()
    );
    assert!(stored().await.is_empty());

    let r = ingest
        .ingest(batch(
            vec![component("kept")],
            vec![gone("repository:github/acme/checkout-service")],
            "8",
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((r.written, r.retracted), (1, 1));
    assert_eq!(stored().await, ["8"]);

    // Cursors alone: a delta query that found nothing still moves on.
    ingest.ingest(batch(vec![], vec![], "9")).await.unwrap();
    assert_eq!(stored().await, ["9"]);
    // An empty value clears it.
    ingest.ingest(batch(vec![], vec![], "")).await.unwrap();
    assert!(stored().await.is_empty());
}

#[tokio::test]
async fn a_second_full_run_is_already_exists_and_finish_reports_counts() {
    let Some((ingest, _)) = apis().await else {
        return;
    };
    let full = || {
        from(
            "feeder",
            pb::StartRunRequest {
                mode: pb::RunMode::Full.into(),
            },
        )
    };
    let run = ingest.start_run(full()).await.unwrap().into_inner().run_id;
    assert_eq!(
        ingest.start_run(full()).await.unwrap_err().code(),
        Code::AlreadyExists
    );
    // checkout-service unchanged (github already says exactly this), and a
    // new component: seen 2, changed 1.
    let mut same = component("checkout-service");
    same.title = "Checkout Service".into();
    ingest
        .ingest(from(
            "feeder",
            pb::IngestRequest {
                run_id: run,
                observations: vec![same, component("brand-new")],
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    let done = ingest
        .finish_run(from("feeder", pb::FinishRunRequest { run_id: run }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((done.resources_seen, done.resources_changed), (2, 1));
}
