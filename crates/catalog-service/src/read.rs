//! `catalog.v1.CatalogService`: the read API.

use std::sync::Arc;

use catalog_auth::Authenticator;
use catalog_core::{Error, Kind, Principal, Ref, Viewer};
use catalog_proto::v1 as pb;
use catalog_proto::v1::catalog_service_server::CatalogService;
use catalog_store::Store;
use tonic::{Request, Response, Status};

use crate::convert;
use crate::status::to_status;

const SEARCH_DEFAULT: u32 = 20;
const SEARCH_MAX: u32 = 100;
const DEPTH_DEFAULT: u32 = 2;
const DEPTH_MAX: u32 = 5;
const CONTEXT_DEFAULT: u32 = 60;
const CONTEXT_MAX: u32 = 500;
const FOCUS_MAX: usize = 50;

/// The read API over a [`Store`], authenticating with an [`Authenticator`].
#[derive(Clone)]
pub struct CatalogApi {
    store: Store,
    auth: Arc<dyn Authenticator>,
}

impl std::fmt::Debug for CatalogApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogApi").finish_non_exhaustive()
    }
}

impl CatalogApi {
    /// The API over `store`, trusting `auth` to identify callers.
    pub fn new(store: Store, auth: Arc<dyn Authenticator>) -> Self {
        Self { store, auth }
    }

    /// Authenticates the request and finds the user it reads as.
    async fn viewer<T>(&self, req: &Request<T>) -> Result<Viewer, Error> {
        let headers = req.metadata().clone().into_headers();
        match self.auth.authenticate(&headers).await? {
            Principal::User { subject } => self.store.viewer_for_subject(&subject).await,
            Principal::Source { source, .. } => Err(Error::PermissionDenied(format!(
                "source {source} writes through ingestion; it cannot read as a user"
            ))),
        }
    }
}

fn parse_ref(field: &str, s: &str) -> Result<Ref, Error> {
    Ref::parse(s).map_err(|e| Error::invalid(format!("{field}: {e}")))
}

/// 0 means the default; otherwise 1..=max.
fn limit(field: &str, given: i32, default: u32, max: u32) -> Result<u32, Error> {
    match u32::try_from(given) {
        Ok(0) => Ok(default),
        Ok(n) if n <= max => Ok(n),
        _ => Err(Error::invalid(format!(
            "{field} {given}: must be 0 (default {default}) to {max}"
        ))),
    }
}

#[tonic::async_trait]
impl CatalogService for CatalogApi {
    async fn get_resource(
        &self,
        req: Request<pb::GetResourceRequest>,
    ) -> Result<Response<pb::GetResourceResponse>, Status> {
        let viewer = self.viewer(&req).await.map_err(to_status)?;
        let reference = parse_ref("ref", &req.get_ref().r#ref).map_err(to_status)?;
        let mut tx = self.store.read(&viewer).await.map_err(to_status)?;
        let found = tx.get(&reference).await.map_err(to_status)?;
        tx.finish().await.map_err(to_status)?;
        let resource = found.ok_or_else(|| Status::not_found(format!("{reference} not found")))?;
        Ok(Response::new(pb::GetResourceResponse {
            resource: Some(convert::resource(resource)),
        }))
    }

    async fn search_resources(
        &self,
        req: Request<pb::SearchResourcesRequest>,
    ) -> Result<Response<pb::SearchResourcesResponse>, Status> {
        let viewer = self.viewer(&req).await.map_err(to_status)?;
        let r = req.get_ref();
        if r.query.trim().is_empty() {
            return Err(Status::invalid_argument("query is empty"));
        }
        let kind = match r.kind.as_str() {
            "" => None,
            k => Some(Kind::new(k).map_err(to_status)?),
        };
        let n = limit("limit", r.limit, SEARCH_DEFAULT, SEARCH_MAX).map_err(to_status)?;
        let mut tx = self.store.read(&viewer).await.map_err(to_status)?;
        let found = tx
            .search(&r.query, kind.as_ref(), n)
            .await
            .map_err(to_status)?;
        tx.finish().await.map_err(to_status)?;
        Ok(Response::new(pb::SearchResourcesResponse {
            resources: found.into_iter().map(convert::resource).collect(),
        }))
    }

    async fn who_owns(
        &self,
        req: Request<pb::WhoOwnsRequest>,
    ) -> Result<Response<pb::WhoOwnsResponse>, Status> {
        let viewer = self.viewer(&req).await.map_err(to_status)?;
        let reference = parse_ref("ref", &req.get_ref().r#ref).map_err(to_status)?;
        let mut tx = self.store.read(&viewer).await.map_err(to_status)?;
        let paths = tx.who_owns(&reference).await.map_err(to_status)?;
        tx.finish().await.map_err(to_status)?;
        let paths = paths.ok_or_else(|| Status::not_found(format!("{reference} not found")))?;
        Ok(Response::new(pb::WhoOwnsResponse {
            paths: paths.into_iter().map(convert::path).collect(),
        }))
    }

    async fn get_context(
        &self,
        req: Request<pb::GetContextRequest>,
    ) -> Result<Response<pb::GetContextResponse>, Status> {
        let viewer = self.viewer(&req).await.map_err(to_status)?;
        let r = req.get_ref();
        if r.focus.is_empty() || r.focus.len() > FOCUS_MAX {
            return Err(Status::invalid_argument(format!(
                "focus: give 1 to {FOCUS_MAX} refs"
            )));
        }
        let focus = r
            .focus
            .iter()
            .map(|f| parse_ref("focus", f))
            .collect::<Result<Vec<_>, _>>()
            .map_err(to_status)?;
        let depth = match r.depth {
            None => DEPTH_DEFAULT,
            Some(d) => u32::try_from(d)
                .ok()
                .filter(|d| *d <= DEPTH_MAX)
                .ok_or_else(|| {
                    Status::invalid_argument(format!("depth {d}: must be 0 to {DEPTH_MAX}"))
                })?,
        };
        let max = limit(
            "max_resources",
            r.max_resources,
            CONTEXT_DEFAULT,
            CONTEXT_MAX,
        )
        .map_err(to_status)?;
        let mut tx = self.store.read(&viewer).await.map_err(to_status)?;
        let hood = tx.context(&focus, depth, max).await.map_err(to_status)?;
        tx.finish().await.map_err(to_status)?;
        Ok(Response::new(pb::GetContextResponse {
            resources: hood
                .resources
                .into_iter()
                .map(|c| pb::ContextResource {
                    resource: Some(convert::resource(c.resource)),
                    depth: c.depth as i32,
                })
                .collect(),
            links: hood.links.into_iter().map(convert::link).collect(),
            truncated: hood.truncated,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_means_default_and_the_maximum_is_enforced() {
        assert_eq!(limit("limit", 0, 20, 100).unwrap(), 20);
        assert_eq!(limit("limit", 100, 20, 100).unwrap(), 100);
        assert!(limit("limit", 101, 20, 100).is_err());
        assert!(limit("limit", -1, 20, 100).is_err());
    }
}
