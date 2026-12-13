//! The generated code is usable as the contract describes: messages encode
//! and decode, properties carry arbitrary JSON-like values, and both the
//! client and the server trait exist.

use catalog_proto::v1::{
    GetResourceRequest, OwnershipPath, PathStep, Resource, WhoOwnsResponse,
    catalog_service_client::CatalogServiceClient, catalog_service_server::CatalogService,
};
use prost::Message;
use prost_types::{Struct, Value, value::Kind};

fn string(s: &str) -> Value {
    Value {
        kind: Some(Kind::StringValue(s.into())),
    }
}

#[test]
fn resource_round_trips_with_struct_properties() {
    let properties = Struct {
        fields: [
            ("tier".to_owned(), string("critical")),
            (
                "replicas".to_owned(),
                Value {
                    kind: Some(Kind::NumberValue(3.0)),
                },
            ),
        ]
        .into(),
    };
    let resource = Resource {
        r#ref: "component:cart-service".into(),
        kind: "component".into(),
        identifier: "cart-service".into(),
        title: "Cart service".into(),
        properties: Some(properties),
        redacted: vec!["costCentre".into()],
        owners: vec!["team:payments".into()],
        version: 4,
        ..Default::default()
    };
    let decoded = Resource::decode(resource.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded, resource);
}

#[test]
fn hidden_path_steps_carry_no_ref() {
    let resp = WhoOwnsResponse {
        paths: vec![OwnershipPath {
            owner: "team:payments".into(),
            steps: vec![
                PathStep {
                    r#ref: "component:cart-service".into(),
                    ..Default::default()
                },
                PathStep {
                    hidden: true,
                    via: "partOf".into(),
                    ..Default::default()
                },
                PathStep {
                    r#ref: "team:payments".into(),
                    via: "ownedBy".into(),
                    ..Default::default()
                },
            ],
        }],
    };
    let decoded = WhoOwnsResponse::decode(resp.encode_to_vec().as_slice()).unwrap();
    assert!(decoded.paths[0].steps[1].r#ref.is_empty());
}

// Compile-time checks: the server trait and a transport-agnostic client exist.
#[allow(dead_code)]
fn server_trait_exists<T: CatalogService>() {}
#[allow(dead_code)]
fn client_exists<T>(c: CatalogServiceClient<T>) -> CatalogServiceClient<T> {
    let _ = GetResourceRequest::default();
    c
}
