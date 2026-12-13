//! [`Feeder`] and [`Run`]: the run lifecycle with batching and retries, and
//! [`ChangeSet`] for changes from events.

use std::collections::BTreeMap;

use catalog_client::pb::{self, RunMode, RunStatus};
use catalog_client::{Client, TokenSource};
use tonic::transport::Channel;

use crate::FeedError;
use crate::observation::{Observation, Retraction};
use crate::retry::RetryPolicy;

/// Most observations and retractions the API accepts in one batch.
const MAX_BATCH: usize = 1000;

/// How a feeder batches and retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeederConfig {
    /// Observations per batch, 1 to 1000. Larger batches are fewer round
    /// trips; smaller ones hold locks for less time.
    pub batch_size: usize,
    /// Retries for transient failures.
    pub retry: RetryPolicy,
}

impl Default for FeederConfig {
    /// Batches of 500, default retries.
    fn default() -> Self {
        Self {
            batch_size: 500,
            retry: RetryPolicy::default(),
        }
    }
}

/// Changes learned from events (a webhook, a delta query, a watch), applied
/// together with [`Feeder::apply`].
///
/// Cursor updates are sent with the last batch, so the catalog never stores
/// a position ahead of what was written: a feeder that crashes resumes from
/// the last position whose changes were committed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChangeSet {
    observations: Vec<pb::Observation>,
    retractions: Vec<pb::Retraction>,
    cursors: Vec<pb::Cursor>,
}

impl ChangeSet {
    /// No changes yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// A resource as the source has it now.
    pub fn observe(mut self, o: Observation) -> Self {
        self.observations.push(o.into_proto());
        self
    }

    /// A resource the source no longer has.
    pub fn retract(mut self, r: Retraction) -> Self {
        self.retractions.push(r.into_proto());
        self
    }

    /// The position in `stream` these changes bring the feeder to.
    pub fn cursor(mut self, stream: impl Into<String>, value: impl Into<String>) -> Self {
        self.cursors.push(pb::Cursor {
            stream: stream.into(),
            value: value.into(),
            updated_at: None,
        });
        self
    }

    /// Forgets the position in `stream`, for example when the source no
    /// longer accepts it. The next full scan re-establishes it.
    pub fn clear_cursor(self, stream: impl Into<String>) -> Self {
        self.cursor(stream, "")
    }

    /// Whether there is nothing to send.
    pub fn is_empty(&self) -> bool {
        self.observations.is_empty() && self.retractions.is_empty() && self.cursors.is_empty()
    }

    /// How many observations it holds.
    pub fn observation_count(&self) -> usize {
        self.observations.len()
    }

    /// How many retractions it holds.
    pub fn retraction_count(&self) -> usize {
        self.retractions.len()
    }

    /// Whether it changes nothing in the catalog: no observations and no
    /// retractions. It may still move a cursor.
    pub fn has_no_changes(&self) -> bool {
        self.observations.is_empty() && self.retractions.is_empty()
    }
}

/// What [`Feeder::apply`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    /// Observations accepted (including ones ignored as older than what the
    /// catalog has).
    pub written: u64,
    /// Retractions that removed something.
    pub retracted: u64,
}

/// A connection to the catalog's ingestion API, as one source. The source
/// is whoever the token says the feeder is.
#[derive(Debug, Clone)]
pub struct Feeder {
    client: Client<Channel>,
    config: FeederConfig,
}

impl Feeder {
    /// Connects to `url` with tokens from `tokens` and default settings.
    pub async fn connect(
        url: impl Into<String>,
        tokens: impl TokenSource,
    ) -> Result<Self, FeedError> {
        Ok(Self::new(Client::connect(url, tokens).await?))
    }

    /// A feeder over an existing client.
    pub fn new(client: Client<Channel>) -> Self {
        Self {
            client,
            config: FeederConfig::default(),
        }
    }

    /// Changes the batching and retry settings. The batch size is clamped
    /// to 1–1000.
    pub fn with_config(mut self, mut config: FeederConfig) -> Self {
        config.batch_size = config.batch_size.clamp(1, MAX_BATCH);
        self.config = config;
        self
    }

    /// The underlying client.
    pub fn client(&self) -> &Client<Channel> {
        &self.client
    }

    /// Starts a full run: report everything; what isn't reported is marked
    /// stale when the run finishes.
    ///
    /// Only one full run per source runs at a time. If another replica's
    /// is running, this fails with `ALREADY_EXISTS`
    /// ([`FeedError::is_already_running`]): skip this scan.
    pub async fn full_run(&self) -> Result<Run, FeedError> {
        self.start(RunMode::Full).await
    }

    /// Starts a delta run: report changes only.
    pub async fn delta_run(&self) -> Result<Run, FeedError> {
        self.start(RunMode::Delta).await
    }

    async fn start(&self, mode: RunMode) -> Result<Run, FeedError> {
        // A retry after a lost response may leave an extra run running; the
        // catalog fails it once it has been idle for the source's timeout.
        let id = self
            .config
            .retry
            .run("StartRun", |_| self.client.start_run(mode))
            .await?;
        tracing::info!(run = id, ?mode, "run started");
        Ok(Run {
            feeder: self.clone(),
            id,
            buffer: Vec::with_capacity(self.config.batch_size),
            written: 0,
            open: true,
        })
    }

    /// The source's stored cursors, by stream: where to resume each change
    /// stream after a restart.
    pub async fn cursors(&self) -> Result<BTreeMap<String, String>, FeedError> {
        let cursors = self
            .config
            .retry
            .run("GetCursors", |_| self.client.cursors())
            .await?;
        Ok(cursors.into_iter().map(|c| (c.stream, c.value)).collect())
    }

    /// Applies changes from events outside any run, in batches. Cursor
    /// updates go with the last batch.
    pub async fn apply(&self, changes: ChangeSet) -> Result<Applied, FeedError> {
        if changes.is_empty() {
            return Ok(Applied::default());
        }
        let size = self.config.batch_size;
        let mut observations = changes.observations.into_iter().peekable();
        let mut retractions = changes.retractions.into_iter().peekable();
        let mut cursors = Some(changes.cursors);
        let mut applied = Applied::default();
        loop {
            let mut batch = pb::IngestRequest {
                observations: observations.by_ref().take(size).collect(),
                ..Default::default()
            };
            let room = size - batch.observations.len();
            batch.retractions = retractions.by_ref().take(room).collect();
            let last = observations.peek().is_none() && retractions.peek().is_none();
            if last {
                batch.cursors = cursors.take().unwrap_or_default();
            }
            let r = self.send(batch).await?;
            applied.written += u64::try_from(r.written).unwrap_or_default();
            applied.retracted += u64::try_from(r.retracted).unwrap_or_default();
            if last {
                return Ok(applied);
            }
        }
    }

    /// Writes observations outside any run, in batches: for changes pushed
    /// by webhooks. Shorthand for [`apply`](Self::apply) without retractions
    /// or cursors.
    pub async fn write(
        &self,
        observations: impl IntoIterator<Item = Observation>,
    ) -> Result<u64, FeedError> {
        let changes = observations
            .into_iter()
            .fold(ChangeSet::new(), ChangeSet::observe);
        Ok(self.apply(changes).await?.written)
    }

    /// The source no longer has a resource: it was deleted there. `false` if
    /// nothing changed (already gone, or older than the catalog's state).
    pub async fn retract(&self, retraction: Retraction) -> Result<bool, FeedError> {
        let r = retraction.into_proto();
        Ok(self
            .config
            .retry
            .run("Retract", |_| {
                self.client.retract(&r.r#ref, &r.reason, r.observed_at)
            })
            .await?)
    }

    /// Sends one batch, retrying transient failures. Resending is safe:
    /// every write is an upsert, and its timestamps make it order-safe.
    async fn send(&self, batch: pb::IngestRequest) -> Result<pb::IngestResponse, FeedError> {
        Ok(self
            .config
            .retry
            .run("Ingest", |_| self.client.ingest(batch.clone()))
            .await?)
    }
}

/// What a finished run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSummary {
    /// The run's id in the catalog.
    pub run_id: i64,
    /// Observations sent.
    pub written: u64,
    /// `Completed`, or `Held` if a full run saw much less than the last one
    /// and an operator has to look.
    pub status: RunStatus,
    /// Distinct resources the run reported.
    pub resources_seen: i32,
    /// Observations that changed something. For a source that also sends
    /// events, a full scan with many changes means events are being lost.
    pub resources_changed: i32,
}

/// An ingestion run in progress. Feed it with [`observe`](Self::observe),
/// then [`finish`](Self::finish) it, or [`abort`](Self::abort) it on error.
#[derive(Debug)]
pub struct Run {
    feeder: Feeder,
    id: i64,
    buffer: Vec<pb::Observation>,
    written: u64,
    open: bool,
}

impl Run {
    /// The run's id in the catalog.
    pub fn id(&self) -> i64 {
        self.id
    }

    /// Observations written so far (not counting the unsent buffer).
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Adds an observation. When the buffer fills, sends it and waits for
    /// the catalog to write it before returning.
    ///
    /// On error the batch was not written; [`abort`](Self::abort) the run.
    pub async fn observe(&mut self, observation: Observation) -> Result<(), FeedError> {
        self.buffer.push(observation.into_proto());
        if self.buffer.len() >= self.feeder.config.batch_size {
            self.flush().await?;
        }
        Ok(())
    }

    /// Sends whatever is buffered.
    pub async fn flush(&mut self) -> Result<(), FeedError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let observations = std::mem::replace(
            &mut self.buffer,
            Vec::with_capacity(self.feeder.config.batch_size),
        );
        let n = observations.len();
        let r = self
            .feeder
            .send(pb::IngestRequest {
                run_id: self.id,
                observations,
                ..Default::default()
            })
            .await?;
        self.written += u64::try_from(r.written).unwrap_or_default();
        tracing::debug!(
            run = self.id,
            batch = n,
            written = self.written,
            "batch written"
        );
        Ok(())
    }

    /// Sends the rest and finishes the run.
    pub async fn finish(mut self) -> Result<RunSummary, FeedError> {
        self.flush().await?;
        let (client, id) = (&self.feeder.client, self.id);
        let r = self
            .feeder
            .config
            .retry
            .run("FinishRun", |attempt| async move {
                match client.finish_run(id).await {
                    // A retry after a lost response finds the run already
                    // finished. Say so rather than report a failure.
                    Err(s) if attempt > 1 && s.code() == tonic::Code::FailedPrecondition => {
                        Err(tonic::Status::unknown(format!(
                            "run {id} finished, but the response was lost: check its status in the catalog"
                        )))
                    }
                    other => other,
                }
            })
            .await?;
        self.open = false;
        let summary = RunSummary {
            run_id: id,
            written: self.written,
            status: r.status(),
            resources_seen: r.resources_seen,
            resources_changed: r.resources_changed,
        };
        tracing::info!(
            run = id,
            written = summary.written,
            seen = summary.resources_seen,
            changed = summary.resources_changed,
            status = ?summary.status,
            "run finished"
        );
        Ok(summary)
    }

    /// Abandons the run: nothing is marked stale. Whatever was already
    /// written stays.
    pub async fn abort(mut self, reason: &str) -> Result<(), FeedError> {
        self.buffer.clear();
        let (client, id) = (&self.feeder.client, self.id);
        self.feeder
            .config
            .retry
            .run("AbortRun", |_| client.abort_run(id, reason))
            .await?;
        self.open = false;
        tracing::info!(run = id, reason, "run aborted");
        Ok(())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.open {
            tracing::warn!(
                run = self.id,
                unsent = self.buffer.len(),
                "run dropped without finish or abort: the catalog fails it once idle"
            );
        }
    }
}
