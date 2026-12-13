//! The catalog's read API, typed, over [`crate::grpc_web`].

use catalog_proto::v1::{
    ContextResource, GetContextRequest, GetContextResponse, GetResourceRequest,
    GetResourceResponse, Link, OwnershipPath, Resource, SearchResourcesRequest,
    SearchResourcesResponse, WhoOwnsRequest, WhoOwnsResponse,
};

use crate::grpc_web::{Status, unary};

const SERVICE: &str = "/catalog.v1.CatalogService/";

/// The organisation calls are about. Until organisations exist the server
/// ignores it; `default` means the viewer's own.
fn org(o: &str) -> Option<&str> {
    (o != crate::router::DEFAULT_ORG).then_some(o)
}

/// One resource.
pub async fn get(organisation: &str, r: &str) -> Result<Resource, Status> {
    let resp: GetResourceResponse = unary(
        &format!("{SERVICE}GetResource"),
        &GetResourceRequest {
            r#ref: r.to_owned(),
        },
        org(organisation),
    )
    .await?;
    resp.resource.ok_or_else(|| Status {
        code: Status::NOT_FOUND,
        message: r.to_owned(),
    })
}

/// Search by text and kind.
pub async fn search(organisation: &str, query: &str, kind: &str) -> Result<Vec<Resource>, Status> {
    let resp: SearchResourcesResponse = unary(
        &format!("{SERVICE}SearchResources"),
        &SearchResourcesRequest {
            query: query.to_owned(),
            kind: kind.to_owned(),
            limit: 50,
        },
        org(organisation),
    )
    .await?;
    Ok(resp.resources)
}

/// How ownership reaches a resource.
pub async fn who_owns(organisation: &str, r: &str) -> Result<Vec<OwnershipPath>, Status> {
    let resp: WhoOwnsResponse = unary(
        &format!("{SERVICE}WhoOwns"),
        &WhoOwnsRequest {
            r#ref: r.to_owned(),
        },
        org(organisation),
    )
    .await?;
    Ok(resp.paths)
}

/// The neighbourhood of `focus`: resources and the links between them.
pub async fn context(
    organisation: &str,
    focus: &[String],
    depth: u32,
    max: i32,
) -> Result<(Vec<ContextResource>, Vec<Link>, bool), Status> {
    let resp: GetContextResponse = unary(
        &format!("{SERVICE}GetContext"),
        &GetContextRequest {
            focus: focus.to_vec(),
            depth: Some(depth as i32),
            max_resources: max,
        },
        org(organisation),
    )
    .await?;
    Ok((resp.resources, resp.links, resp.truncated))
}
