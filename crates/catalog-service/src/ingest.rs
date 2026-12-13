//! `catalog.v1.IngestService`: the write API for feeders.

use std::collections::BTreeMap;
use std::sync::Arc;

use catalog_auth::Authenticator;
use catalog_core::{Error, Kind, Principal, Ref, SourceId};
use catalog_proto::v1 as pb;
use catalog_proto::v1::ingest_service_server::IngestService;
use catalog_store::{Observation, Retraction, RunId, RunMode, RunStatus, Store};
use chrono::{DateTime, Utc};
use tonic::{Request, Response, Status};

use crate::convert;
use crate::status::to_status;

/// Most observations and retractions accepted in one `Ingest` call.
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

/// A protobuf timestamp as chrono; `None` when unset.
fn time(t: Option<prost_types::Timestamp>) -> Result<Option<DateTime<Utc>>, Error> {
    t.map(|t| {
        u32::try_from(t.nanos)
            .ok()
            .and_then(|n| DateTime::from_timestamp(t.seconds, n))
            .ok_or_else(|| Error::invalid("observed_at is out of range"))
    })
    .transpose()
}

fn retraction(r: pb::Retraction) -> Result<Retraction, Error> {
    Ok(Retraction {
        reference: Ref::parse(&r.r#ref)?,
        reason: Some(r.reason).filter(|r| !r.is_empty()),
        observed_at: time(r.observed_at)?,
    })
}

/// A cursor update: the stream, and the value or `None` to clear it.
fn cursor(c: pb::Cursor) -> Result<(String, Option<String>), Error> {
    let valid = !c.stream.is_empty()
        && c.stream.len() <= 200
        && c.stream
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && c.stream
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || "._/-".contains(ch));
    if !valid {
        return Err(Error::invalid(format!(
            "stream {:?}: lowercase letters, digits and . _ / - only",
            c.stream
        )));
    }
    Ok((c.stream, Some(c.value).filter(|v| !v.is_empty())))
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
        observed_at: time(o.observed_at)?,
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
        let items = r.observations.len() + r.retractions.len();
        if items > MAX_BATCH || (items == 0 && r.cursors.is_empty()) {
            return Err(Status::invalid_argument(format!(
                "send 1 to {MAX_BATCH} observations and retractions, or only cursors"
            )));
        }
        let run = match r.run_id {
            0 => None,
            id => Some(run_id(id)?),
        };
        let named = |what: &'static str| {
            move |(i, e): (usize, Error)| Status::invalid_argument(format!("{what} {i}: {e}"))
        };
        let observations = r
            .observations
            .into_iter()
            .enumerate()
            .map(|(i, o)| observation(o).map_err(|e| (i, e)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(named("observation"))?;
        let retractions = r
            .retractions
            .into_iter()
            .enumerate()
            .map(|(i, x)| retraction(x).map_err(|e| (i, e)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(named("retraction"))?;
        let cursors = r
            .cursors
            .into_iter()
            .enumerate()
            .map(|(i, c)| cursor(c).map_err(|e| (i, e)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(named("cursor"))?;

        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let written = if observations.is_empty() {
            0
        } else {
            tx.ingest(run, &observations).await.map_err(to_status)?
        };
        let retracted = tx.retract_all(&retractions).await.map_err(to_status)?;
        for (stream, value) in &cursors {
            tx.set_cursor(stream, value.as_deref())
                .await
                .map_err(to_status)?;
        }
        tx.commit().await.map_err(to_status)?;
        Ok(Response::new(pb::IngestResponse {
            written: written as i32,
            retracted: retracted as i32,
        }))
    }

    async fn retract(
        &self,
        req: Request<pb::RetractRequest>,
    ) -> Result<Response<pb::RetractResponse>, Status> {
        let source = self.source(&req).await?;
        let r = req.into_inner();
        let r = retraction(pb::Retraction {
            r#ref: r.r#ref,
            reason: r.reason,
            observed_at: r.observed_at,
        })
        .map_err(to_status)?;
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let retracted = tx.retract(&r).await.map_err(to_status)?;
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
        tracing::info!(%source, run = run.0, status = ?s.status, seen = s.resources_seen,
                       changed = s.resources_changed, "run finished");
        Ok(Response::new(pb::FinishRunResponse {
            status: status(s.status).into(),
            resources_seen: s.resources_seen,
            resources_changed: s.resources_changed,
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

    async fn get_cursors(
        &self,
        req: Request<pb::GetCursorsRequest>,
    ) -> Result<Response<pb::GetCursorsResponse>, Status> {
        let source = self.source(&req).await?;
        let mut tx = self.store.write_as(&source).await.map_err(to_status)?;
        let cursors = tx.cursors().await.map_err(to_status)?;
        tx.commit().await.map_err(to_status)?;
        Ok(Response::new(pb::GetCursorsResponse {
            cursors: cursors
                .into_iter()
                .map(|c| pb::Cursor {
                    stream: c.stream,
                    value: c.value,
                    updated_at: Some(convert::timestamp(c.updated_at)),
                })
                .collect(),
        }))
    }
}
