//! The real server on a local port: health, native gRPC, gRPC-Web over
//! HTTP/1.1, and a clean shutdown.

use std::time::Duration;

use catalog_proto::v1 as pb;
use catalog_proto::v1::catalog_service_client::CatalogServiceClient;
use catalog_server::config::Config;
use prost::Message;
use tonic::Code;
use tonic::transport::Channel;
use tonic_health::pb::HealthCheckRequest;
use tonic_health::pb::health_check_response::ServingStatus;
use tonic_health::pb::health_client::HealthClient;

/// The subject the gateway would forward for Carol. The seed's Entra ID
/// object ids aren't valid header values, so the test gives her an ASCII one.
const CAROL: &str = "carol-subject";

#[tokio::test]
async fn serves_grpc_and_grpc_web_until_shut_down() {
    let Some(db) = catalog_test_db::seeded().await else {
        return;
    };
    let owner_url = std::env::var("CATALOG_TEST_DATABASE_URL").unwrap();
    let (base, _) = owner_url.rsplit_once('/').unwrap();
    let database_url = format!("{base}/{}", db.name);

    let pool = db.pool(1).await;
    sqlx::query("select catalog.ingest('entra-id', 'user', 'carol', p_external_id => $1)")
        .bind(CAROL)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let config = Config::from_vars(|k| match k {
        "DATABASE_URL" => Some(database_url.clone()),
        "CATALOG_AUTH" => Some("trusted-header".into()),
        "CATALOG_TRUSTED_SUBJECT_HEADER" => Some("x-test-subject".into()),
        "CATALOG_MIGRATE" => Some("true".into()), // already migrated: must be a no-op
        _ => None,
    })
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(catalog_server::serve(config, listener, async {
        let _ = stopped.await;
    }));

    // Health: SERVING once the database has been checked.
    let channel = Channel::from_shared(url.clone()).unwrap().connect_lazy();
    let mut health = HealthClient::new(channel.clone());
    let service = "catalog.v1.CatalogService".to_owned();
    let mut status = None;
    for _ in 0..50 {
        if let Ok(r) = health
            .check(HealthCheckRequest {
                service: service.clone(),
            })
            .await
        {
            status = Some(r.into_inner().status());
            if status == Some(ServingStatus::Serving) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status, Some(ServingStatus::Serving));

    // Native gRPC.
    let mut client = CatalogServiceClient::new(channel);
    let mut req = tonic::Request::new(pb::GetResourceRequest {
        r#ref: "component:checkout-service".into(),
    });
    req.metadata_mut()
        .insert("x-test-subject", CAROL.parse().unwrap());
    let res = client
        .get_resource(req)
        .await
        .unwrap()
        .into_inner()
        .resource
        .unwrap();
    assert_eq!(res.redacted, ["oncallRota", "monthlyCost"]);

    let anonymous = client
        .get_resource(pb::GetResourceRequest {
            r#ref: "component:checkout-service".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(anonymous.code(), Code::Unauthenticated);

    // gRPC-Web over HTTP/1.1, as a browser sends it: a length-prefixed
    // message in, data and trailer frames out.
    let msg = pb::GetResourceRequest {
        r#ref: "component:checkout-service".into(),
    }
    .encode_to_vec();
    let mut body = vec![0u8];
    body.extend_from_slice(&(msg.len() as u32).to_be_bytes());
    body.extend_from_slice(&msg);
    let http1 = reqwest::Client::builder().http1_only().build().unwrap();
    let resp = http1
        .post(format!("{url}/catalog.v1.CatalogService/GetResource"))
        .header("content-type", "application/grpc-web+proto")
        .header("x-grpc-web", "1")
        .header("x-test-subject", CAROL)
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.version(), reqwest::Version::HTTP_11);
    let bytes = resp.bytes().await.unwrap();
    assert_eq!(bytes[0], 0, "first frame is data");
    let len = u32::from_be_bytes(bytes[1..5].try_into().unwrap()) as usize;
    let decoded = pb::GetResourceResponse::decode(&bytes[5..5 + len]).unwrap();
    assert_eq!(
        decoded.resource.unwrap().r#ref,
        "component:checkout-service"
    );
    let trailers = String::from_utf8_lossy(&bytes[5 + len + 5..]);
    assert_eq!(bytes[5 + len], 0x80, "then the trailer frame");
    assert!(trailers.contains("grpc-status:0"), "{trailers}");

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("shut down in time")
        .unwrap()
        .unwrap();
}
