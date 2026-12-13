//! [`Client`]: the generated clients plus credentials on every call.

use std::sync::Arc;

use bytes::Bytes;
use catalog_proto::v1 as pb;
use catalog_proto::v1::catalog_service_client::CatalogServiceClient;
use catalog_proto::v1::ingest_service_client::IngestServiceClient;
use http_body::Body;
use tonic::metadata::{AsciiMetadataKey, AsciiMetadataValue};
use tonic::{Request, Status};

use crate::token::TokenSource;

type StdError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// A catalog API client over the tonic service `T` (a `Channel` natively, a
/// gRPC-Web client in the browser).
///
/// Every call carries `authorization: Bearer <token>` from the token source,
/// plus any fixed headers added with [`with_header`](Self::with_header).
/// Cloning is cheap and shares the connection.
#[derive(Clone)]
pub struct Client<T> {
    channel: T,
    tokens: Arc<dyn TokenSource>,
    headers: Vec<(AsciiMetadataKey, AsciiMetadataValue)>,
}

impl<T> std::fmt::Debug for Client<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

#[cfg(feature = "transport")]
impl Client<tonic::transport::Channel> {
    /// Connects to `url` (`https://catalog.example` or `http://…` for
    /// plain HTTP/2 inside a cluster). HTTPS trusts the system's roots, or
    /// the file named by `SSL_CERT_FILE`.
    pub async fn connect(
        url: impl Into<String>,
        tokens: impl TokenSource,
    ) -> Result<Self, tonic::transport::Error> {
        let url = url.into();
        let mut endpoint = tonic::transport::Endpoint::from_shared(url.clone())?;
        if url.starts_with("https://") {
            endpoint = endpoint
                .tls_config(tonic::transport::ClientTlsConfig::new().with_native_roots())?;
        }
        Ok(Self::new(endpoint.connect().await?, tokens))
    }
}

impl<T> Client<T>
where
    T: tonic::client::GrpcService<tonic::body::Body> + Clone,
    T::Error: Into<StdError>,
    T::ResponseBody: Body<Data = Bytes> + Send + 'static,
    <T::ResponseBody as Body>::Error: Into<StdError> + Send,
{
    /// A client over an existing channel or service.
    pub fn new(channel: T, tokens: impl TokenSource) -> Self {
        Self {
            channel,
            tokens: Arc::new(tokens),
            headers: Vec::new(),
        }
    }

    /// Sends `name: value` with every call, for example a header a gateway
    /// expects. Fails if either isn't valid ASCII metadata.
    pub fn with_header(mut self, name: &str, value: &str) -> Result<Self, Status> {
        let key = name
            .parse::<AsciiMetadataKey>()
            .map_err(|_| Status::invalid_argument(format!("header name {name:?}")))?;
        let value = value
            .parse::<AsciiMetadataValue>()
            .map_err(|_| Status::invalid_argument(format!("header {name}: value is not ASCII")))?;
        self.headers.push((key, value));
        Ok(self)
    }

    /// `msg` with this client's credentials and headers.
    pub async fn request<M>(&self, msg: M) -> Result<Request<M>, Status> {
        let mut req = Request::new(msg);
        if let Some(token) = self.tokens.token().await? {
            let value = format!("Bearer {token}")
                .parse()
                .map_err(|_| Status::unauthenticated("the token is not valid header text"))?;
            req.metadata_mut().insert("authorization", value);
        }
        for (k, v) in &self.headers {
            req.metadata_mut().insert(k.clone(), v.clone());
        }
        Ok(req)
    }

    /// The generated read client, for calls this wrapper doesn't cover.
    /// Add credentials with [`request`](Self::request).
    pub fn catalog(&self) -> CatalogServiceClient<T> {
        CatalogServiceClient::new(self.channel.clone())
    }

    /// The generated ingestion client.
    pub fn ingestion(&self) -> IngestServiceClient<T> {
        IngestServiceClient::new(self.channel.clone())
    }

    /// One resource by ref.
    pub async fn get_resource(&self, reference: &str) -> Result<pb::Resource, Status> {
        let req = self
            .request(pb::GetResourceRequest {
                r#ref: reference.into(),
            })
            .await?;
        self.catalog()
            .get_resource(req)
            .await?
            .into_inner()
            .resource
            .ok_or_else(|| Status::internal("response without a resource"))
    }

    /// Full-text search; `limit` 0 for the server's default.
    pub async fn search(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: i32,
    ) -> Result<Vec<pb::Resource>, Status> {
        let req = self
            .request(pb::SearchResourcesRequest {
                query: query.into(),
                kind: kind.unwrap_or_default().into(),
                limit,
            })
            .await?;
        Ok(self
            .catalog()
            .search_resources(req)
            .await?
            .into_inner()
            .resources)
    }

    /// Who owns a resource, with the paths that prove it.
    pub async fn who_owns(&self, reference: &str) -> Result<Vec<pb::OwnershipPath>, Status> {
        let req = self
            .request(pb::WhoOwnsRequest {
                r#ref: reference.into(),
            })
            .await?;
        Ok(self.catalog().who_owns(req).await?.into_inner().paths)
    }

    /// The neighbourhood of `focus`.
    pub async fn context(
        &self,
        focus: &[&str],
        depth: Option<i32>,
        max_resources: i32,
    ) -> Result<pb::GetContextResponse, Status> {
        let req = self
            .request(pb::GetContextRequest {
                focus: focus.iter().map(|s| s.to_string()).collect(),
                depth,
                max_resources,
            })
            .await?;
        Ok(self.catalog().get_context(req).await?.into_inner())
    }

    /// Starts an ingestion run for the caller's source.
    pub async fn start_run(&self, mode: pb::RunMode) -> Result<i64, Status> {
        let req = self
            .request(pb::StartRunRequest { mode: mode.into() })
            .await?;
        Ok(self.ingestion().start_run(req).await?.into_inner().run_id)
    }

    /// Writes one batch: observations, retractions and cursor updates in one
    /// transaction. `run_id` 0 for writes outside a run.
    pub async fn ingest(&self, batch: pb::IngestRequest) -> Result<pb::IngestResponse, Status> {
        let req = self.request(batch).await?;
        Ok(self.ingestion().ingest(req).await?.into_inner())
    }

    /// The caller's source no longer has `reference`, as of `observed_at`
    /// (`None`: when the server handles it).
    pub async fn retract(
        &self,
        reference: &str,
        reason: &str,
        observed_at: Option<prost_types::Timestamp>,
    ) -> Result<bool, Status> {
        let req = self
            .request(pb::RetractRequest {
                r#ref: reference.into(),
                reason: reason.into(),
                observed_at,
            })
            .await?;
        Ok(self.ingestion().retract(req).await?.into_inner().retracted)
    }

    /// Finishes a run: its status and counts.
    pub async fn finish_run(&self, run_id: i64) -> Result<pb::FinishRunResponse, Status> {
        let req = self.request(pb::FinishRunRequest { run_id }).await?;
        Ok(self.ingestion().finish_run(req).await?.into_inner())
    }

    /// The caller's source's stored cursors.
    pub async fn cursors(&self) -> Result<Vec<pb::Cursor>, Status> {
        let req = self.request(pb::GetCursorsRequest {}).await?;
        Ok(self
            .ingestion()
            .get_cursors(req)
            .await?
            .into_inner()
            .cursors)
    }

    /// Abandons a run.
    pub async fn abort_run(&self, run_id: i64, reason: &str) -> Result<(), Status> {
        let req = self
            .request(pb::AbortRunRequest {
                run_id,
                reason: reason.into(),
            })
            .await?;
        self.ingestion().abort_run(req).await?;
        Ok(())
    }
}
