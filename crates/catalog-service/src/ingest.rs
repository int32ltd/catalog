//! `catalog.v1.IngestService`: the write API for feeders.

use std::collections::BTreeMap;
use std::sync::Arc;

use catalog_auth::Authenticator;
use catalog_core::{Error, Kind, Principal, Ref, SourceId};
use catalog_proto::v1 as pb;
use catalog_proto::v1::ingest_service_server::IngestService;
use catalog_store::{Observation, RunId, RunMode, RunStatus, Store};
use tonic::{Request, Response, Status};

use crate::convert;
use crate::status::to_status;

/// Most observations accepted in one `Ingest` call.
pub const MAX_BATCH: usize = 1000;

/// The ingestion API over a [`Store`]. Only feeders (principals that are a
/// source) may call it, and every write is made as their source.
#[derive(Clone)]
pub struct IngestApi {
    store: Store,
    auth: Arc<dyn Authenticator>,
}

impl std::fmt::Debug for IngestApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IngestApi").finish_non_exhaustive()
    }
}

impl IngestApi {
    /// The ingestion API over `store`, trusting `auth` to identify callers.
    pub fn new(store: Store, auth: Arc<dyn Authenticator>) -> Self {
        Self { store, auth }
    }

    async fn source<T>(&self, req: &Request<T>) -> Result<SourceId, Status> {
        let headers = req.metadata().clone().into_headers();
        match self.auth.authenticate(&headers).await.map_err(to_status)? {
            Principal::Source { source, client_id } => {
                tracing::debug!(%source, client_id, "feeder");
                Ok(source)
            }
            Principal::User { .. } => Err(Status::permission_denied(
                "ingestion is for feeders: the token's subject is not registered as a source",
            )),
        }
    }
}

fn run_id(id: i64) -> Result<RunId, Status> {
    if id > 0 {
        Ok(RunId(id))
    } else {
        Err(Status::invalid_argument("run_id must be positive"))
    }
}

fn status(s: RunStatus) -> pb::RunStatus {
    match s {
        RunStatus::Running => pb::RunStatus::Running,
        RunStatus::Completed => pb::RunStatus::Completed,
        RunStatus::Held => pb::RunStatus::Held,
        RunStatus::Failed => pb::RunStatus::Failed,
    }
}

/// A protobuf observation as the store's, or why not.
fn observation(o: pb::Observation) -> Result<Observation, Error> {
    let kind = Kind::new(o.kind)?;
    if o.identifier.is_empty() {
        return Err(Error::invalid("identifier is empty"));
    }
    let properties = match o.properties {
        None => serde_json::Map::new(),
        Some(s) => convert::json_map(s)
            .ok_or_else(|| Error::invalid("properties: numbers must be finite"))?,
    };
    let links = o
        .links
        .into_iter()
        .map(|(name, t)| {
            let refs = t
                .refs
                .iter()
                .map(|r| Ref::parse(r).map_err(|e| Error::invalid(format!("links.{name}: {e}"))))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((name, refs))
        })
        .collect::<Result<BTreeMap<_, _>, Error>>()?;
    Ok(Observation {
        kind,
        identifier: o.identifier,
        title: Some(o.title).filter(|t| !t.is_empty()),
        properties,
        links,
        external_id: Some(o.external_id).filter(|x| !x.is_empty()),
    })
}

#[tonic::async_trait]
impl IngestService for IngestApi {
    async fn start_run(
        &self,
        req: Request<pb::StartRunRequest>,
    ) -> Result<Response<pb::StartRunResponse>, Status> {
        let source = self.source(&req).await?;
        let mode = match req.get_ref().mode() {
            pb::RunMode::Unspecified | pb::RunMode::Full => RunMode::Full,
            pb::RunMode::Delta => RunMode::Delta,
        };
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let run = tx.start_run(mode).await.map_err(to_status)?;
        tx.commit().await.map_err(to_status)?;
        tracing::info!(%source, run = run.0, ?mode, "run started");
        Ok(Response::new(pb::StartRunResponse { run_id: run.0 }))
    }

    async fn ingest(
        &self,
        req: Request<pb::IngestRequest>,
    ) -> Result<Response<pb::IngestResponse>, Status> {
        let source = self.source(&req).await?;
        let r = req.into_inner();
        if r.observations.is_empty() || r.observations.len() > MAX_BATCH {
            return Err(Status::invalid_argument(format!(
                "send 1 to {MAX_BATCH} observations per call"
            )));
        }
        let run = match r.run_id {
            0 => None,
            id => Some(run_id(id)?),
        };
        let observations = r
            .observations
            .into_iter()
            .enumerate()
            .map(|(i, o)| {
                observation(o)
                    .map_err(|e| Status::invalid_argument(format!("observation {i}: {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let written = tx.ingest(run, &observations).await.map_err(to_status)?;
        tx.commit().await.map_err(to_status)?;
        Ok(Response::new(pb::IngestResponse {
            written: written as i32,
        }))
    }

    async fn retract(
        &self,
        req: Request<pb::RetractRequest>,
    ) -> Result<Response<pb::RetractResponse>, Status> {
        let source = self.source(&req).await?;
        let r = req.get_ref();
        let reference = Ref::parse(&r.r#ref).map_err(to_status)?;
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let retracted = tx
            .retract(&reference, Some(&r.reason))
            .await
            .map_err(to_status)?;
        tx.commit().await.map_err(to_status)?;
        Ok(Response::new(pb::RetractResponse { retracted }))
    }

    async fn finish_run(
        &self,
        req: Request<pb::FinishRunRequest>,
    ) -> Result<Response<pb::FinishRunResponse>, Status> {
        let source = self.source(&req).await?;
        let run = run_id(req.get_ref().run_id)?;
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let s = tx.finish_run(run).await.map_err(to_status)?;
        tx.commit().await.map_err(to_status)?;
        tracing::info!(%source, run = run.0, status = ?s, "run finished");
        Ok(Response::new(pb::FinishRunResponse {
            status: status(s).into(),
        }))
    }

    async fn abort_run(
        &self,
        req: Request<pb::AbortRunRequest>,
    ) -> Result<Response<pb::AbortRunResponse>, Status> {
        let source = self.source(&req).await?;
        let r = req.get_ref();
        let run = run_id(r.run_id)?;
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        tx.fail_run(run, Some(&r.reason)).await.map_err(to_status)?;
        tx.commit().await.map_err(to_status)?;
        tracing::info!(%source, run = run.0, "run aborted");
        Ok(Response::new(pb::AbortRunResponse {}))
    }
}
