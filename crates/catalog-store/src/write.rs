//! The write path for feeders: [`SourceTx`] and what it writes.

use std::collections::BTreeMap;
use std::fmt;

use catalog_core::{Error, Kind, Ref, SourceId};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::types::Json;
use sqlx::{Postgres, Transaction};

use crate::error::write as werr;

/// Whether a run reports everything (`Full`, mark-and-sweep at the end) or
/// only changes (`Delta`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Everything the source has; the rest is marked stale at the end.
    Full,
    /// Changes only; nothing is marked stale.
    Delta,
}

impl RunMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Delta => "delta",
        }
    }
}

/// Where a run ended up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// Still accepting observations.
    Running,
    /// Finished; for a full run, unseen resources were marked stale.
    Completed,
    /// Saw far fewer resources than the last completed full run: held for a
    /// person to review, nothing marked stale.
    Held,
    /// Abandoned by the source.
    Failed,
}

impl RunStatus {
    fn parse(s: &str) -> Result<Self, Error> {
        match s {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "held" => Ok(Self::Held),
            "failed" => Ok(Self::Failed),
            other => Err(Error::Internal(format!("unknown run status {other:?}"))),
        }
    }
}

/// What a source currently says about one resource.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// The resource's kind.
    pub kind: Kind,
    /// Unique within the kind.
    pub identifier: String,
    /// Display title; `None` keeps the current one.
    pub title: Option<String>,
    /// A patch of this source's properties; `null` removes a key.
    pub properties: Map<String, Value>,
    /// Per link name, this source's targets become exactly these refs.
    pub links: BTreeMap<String, Vec<Ref>>,
    /// The resource's id in the source system.
    pub external_id: Option<String>,
    /// When the source's state was read. `None`: the transaction's start.
    pub observed_at: Option<DateTime<Utc>>,
}

impl Observation {
    /// An observation of `kind:identifier` with nothing else said.
    pub fn new(kind: Kind, identifier: impl Into<String>) -> Self {
        Self {
            kind,
            identifier: identifier.into(),
            title: None,
            properties: Map::new(),
            links: BTreeMap::new(),
            external_id: None,
            observed_at: None,
        }
    }
}

/// The source no longer has a resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retraction {
    /// The resource.
    pub reference: Ref,
    /// Why, for the change log.
    pub reason: Option<String>,
    /// When the source confirmed it was gone. `None`: the transaction's start.
    pub observed_at: Option<DateTime<Utc>>,
}

/// A stored position in one of a source's change streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// The stream's name.
    pub stream: String,
    /// The position.
    pub value: String,
    /// When it was last set.
    pub updated_at: DateTime<Utc>,
}

/// A finished run's outcome and counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSummary {
    /// `Completed` or `Held`.
    pub status: RunStatus,
    /// Distinct resources the run reported.
    pub resources_seen: i32,
    /// Observations in the run that changed something.
    pub resources_changed: i32,
}

/// One run id, as the database numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RunId(pub i64);

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A read-write transaction writing as one source, running as the ingest
/// role. Obtained from [`Store::write_as`](crate::Store::write_as).
///
/// Every write names the transaction's source; there is no way to write as
/// another. Runs are checked to belong to that source before they are used.
pub struct SourceTx {
    tx: Transaction<'static, Postgres>,
    source: SourceId,
}

impl fmt::Debug for SourceTx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceTx")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl SourceTx {
    pub(crate) fn new(tx: Transaction<'static, Postgres>, source: SourceId) -> Self {
        Self { tx, source }
    }

    /// The source this transaction writes as.
    pub fn source(&self) -> &SourceId {
        &self.source
    }

    /// Starts a run.
    pub async fn start_run(&mut self, mode: RunMode) -> Result<RunId, Error> {
        sqlx::query_scalar("select catalog.start_run($1, $2)")
            .bind(self.source.as_str())
            .bind(mode.as_str())
            .fetch_one(&mut *self.tx)
            .await
            .map(RunId)
            .map_err(werr)
    }

    /// Checks that `run` is this source's and still running, and keeps it
    /// from finishing until this transaction ends.
    async fn claim_run(&mut self, run: RunId) -> Result<(), Error> {
        sqlx::query("select 1 from catalog.claim_run($1, $2)")
            .bind(run.0)
            .bind(self.source.as_str())
            .execute(&mut *self.tx)
            .await
            .map(|_| ())
            .map_err(werr)
    }

    /// Writes `observations` in order, in `run` if given. All or nothing: on
    /// error, the transaction is unusable and must be dropped. The error
    /// names the failing observation's index.
    pub async fn ingest(
        &mut self,
        run: Option<RunId>,
        observations: &[Observation],
    ) -> Result<usize, Error> {
        if let Some(run) = run {
            self.claim_run(run).await?;
        }
        for (i, o) in observations.iter().enumerate() {
            self.ingest_one(run, o)
                .await
                .map_err(|e| at_kind("observation", i, e))?;
        }
        Ok(observations.len())
    }

    async fn ingest_one(&mut self, run: Option<RunId>, o: &Observation) -> Result<(), Error> {
        if o.identifier.is_empty() {
            return Err(Error::invalid("identifier is empty"));
        }
        let links: Map<String, Value> = o
            .links
            .iter()
            .map(|(name, refs)| {
                let refs = refs.iter().map(|r| Value::String(r.to_string())).collect();
                (name.clone(), Value::Array(refs))
            })
            .collect();
        sqlx::query(
            "select catalog.ingest(p_source => $1, p_kind => $2, p_identifier => $3, p_title => $4,
                                   p_properties => $5, p_links => $6, p_external_id => $7, p_run_id => $8,
                                   p_observed_at => $9)",
        )
        .bind(self.source.as_str())
        .bind(o.kind.as_str())
        .bind(&o.identifier)
        .bind(o.title.as_deref().filter(|t| !t.is_empty()))
        .bind(Json(&o.properties))
        .bind(Json(&links))
        .bind(o.external_id.as_deref().filter(|x| !x.is_empty()))
        .bind(run.map(|r| r.0))
        .bind(o.observed_at)
        .execute(&mut *self.tx)
        .await
        .map(|_| ())
        .map_err(werr)
    }

    /// The source no longer has the resource. `false` if nothing was
    /// removed: it was already gone, this source never had it, or the
    /// retraction is older than the source's last observation of it.
    pub async fn retract(&mut self, r: &Retraction) -> Result<bool, Error> {
        sqlx::query_scalar(
            "select catalog.retract(p_source => $1, p_ref => $2, p_reason => $3, p_observed_at => $4)",
        )
        .bind(self.source.as_str())
        .bind(r.reference.as_str())
        .bind(r.reason.as_deref().filter(|r| !r.is_empty()))
        .bind(r.observed_at)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(werr)
    }

    /// Retracts in order; the count that removed something. The error names
    /// the failing retraction's index.
    pub async fn retract_all(&mut self, retractions: &[Retraction]) -> Result<usize, Error> {
        let mut n = 0;
        for (i, r) in retractions.iter().enumerate() {
            if self
                .retract(r)
                .await
                .map_err(|e| at_kind("retraction", i, e))?
            {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Stores a cursor, or clears it with `None`. It commits with whatever
    /// else this transaction writes.
    pub async fn set_cursor(&mut self, stream: &str, value: Option<&str>) -> Result<(), Error> {
        sqlx::query("select catalog.set_cursor($1, $2, $3)")
            .bind(self.source.as_str())
            .bind(stream)
            .bind(value)
            .execute(&mut *self.tx)
            .await
            .map(|_| ())
            .map_err(werr)
    }

    /// This source's stored cursors.
    pub async fn cursors(&mut self) -> Result<Vec<Cursor>, Error> {
        let rows: Vec<(String, String, DateTime<Utc>)> =
            sqlx::query_as("select stream, value, updated_at from catalog.source_cursors($1)")
                .bind(self.source.as_str())
                .fetch_all(&mut *self.tx)
                .await
                .map_err(werr)?;
        Ok(rows
            .into_iter()
            .map(|(stream, value, updated_at)| Cursor {
                stream,
                value,
                updated_at,
            })
            .collect())
    }

    /// Finishes `run`: completed (full runs mark what they didn't see as
    /// stale) or held.
    pub async fn finish_run(&mut self, run: RunId) -> Result<RunSummary, Error> {
        let (status, resources_seen, resources_changed): (String, i32, i32) = sqlx::query_as(
            "select status::text, resources_seen, resources_changed
               from catalog.finish_source_run($1, $2)",
        )
        .bind(run.0)
        .bind(self.source.as_str())
        .fetch_one(&mut *self.tx)
        .await
        .map_err(werr)?;
        Ok(RunSummary {
            status: RunStatus::parse(&status)?,
            resources_seen,
            resources_changed,
        })
    }

    /// Abandons `run` without marking anything stale.
    pub async fn fail_run(&mut self, run: RunId, note: Option<&str>) -> Result<(), Error> {
        sqlx::query("select catalog.fail_run($1, $2, $3)")
            .bind(run.0)
            .bind(self.source.as_str())
            .bind(note.filter(|n| !n.is_empty()))
            .execute(&mut *self.tx)
            .await
            .map(|_| ())
            .map_err(werr)
    }

    /// Commits everything written in this transaction.
    pub async fn commit(self) -> Result<(), Error> {
        self.tx.commit().await.map_err(crate::error::db)
    }
}

/// Prefixes an error's message with the item it came from, such as
/// "observation 3".
fn at_kind(what: &str, i: usize, e: Error) -> Error {
    let p = |m: String| format!("{what} {i}: {m}");
    match e {
        Error::InvalidArgument(m) => Error::InvalidArgument(p(m)),
        Error::PermissionDenied(m) => Error::PermissionDenied(p(m)),
        Error::NotFound(m) => Error::NotFound(p(m)),
        Error::FailedPrecondition(m) => Error::FailedPrecondition(p(m)),
        other => other,
    }
}
