//! [`Feeder`] and [`Run`]: the run lifecycle with batching and retries.

use catalog_client::pb::{self, RunMode, RunStatus};
use catalog_client::{Client, TokenSource};
use tonic::transport::Channel;

use crate::FeedError;
use crate::observation::Observation;
use crate::retry::RetryPolicy;

/// Most observations the API accepts in one batch.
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
    pub async fn full_run(&self) -> Result<Run, FeedError> {
        self.start(RunMode::Full).await
    }

    /// Starts a delta run: report changes only.
    pub async fn delta_run(&self) -> Result<Run, FeedError> {
        self.start(RunMode::Delta).await
    }

    async fn start(&self, mode: RunMode) -> Result<Run, FeedError> {
        // A retry after a lost response may leave an extra, empty run
        // running. It is harmless: runs only matter once finished.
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

    /// Writes observations outside any run, in batches: for changes pushed
    /// by webhooks or change feeds.
    pub async fn write(
        &self,
        observations: impl IntoIterator<Item = Observation>,
    ) -> Result<u64, FeedError> {
        let mut written = 0;
        let mut batch = Vec::with_capacity(self.config.batch_size);
        for o in observations {
            batch.push(o.into_proto());
            if batch.len() == self.config.batch_size {
                written += self.send(0, std::mem::take(&mut batch)).await?;
            }
        }
        if !batch.is_empty() {
            written += self.send(0, batch).await?;
        }
        Ok(written)
    }

    /// The source no longer sees `reference` (`kind:identifier`): it was
    /// deleted there. `false` if the catalog already knew.
    pub async fn retract(&self, reference: &str, reason: &str) -> Result<bool, FeedError> {
        Ok(self
            .config
            .retry
            .run("Retract", |_| self.client.retract(reference, reason))
            .await?)
    }

    /// Sends one batch, retrying transient failures. Resending is safe:
    /// every observation is an upsert.
    async fn send(&self, run_id: i64, batch: Vec<pb::Observation>) -> Result<u64, FeedError> {
        let written = self
            .config
            .retry
            .run("Ingest", |_| self.client.ingest(run_id, batch.clone()))
            .await?;
        Ok(u64::try_from(written).unwrap_or_default())
    }
}

/// What a finished run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSummary {
    /// The run's id in the catalog.
    pub run_id: i64,
    /// Observations written.
    pub written: u64,
    /// `Completed`, or `Held` if a full run saw much less than the last one
    /// and an operator has to look.
    pub status: RunStatus,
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
        let batch = std::mem::replace(
            &mut self.buffer,
            Vec::with_capacity(self.feeder.config.batch_size),
        );
        let n = batch.len();
        self.written += self.feeder.send(self.id, batch).await?;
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
        let status = self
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
        tracing::info!(run = id, written = self.written, ?status, "run finished");
        Ok(RunSummary {
            run_id: id,
            written: self.written,
            status,
        })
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
                "run dropped without finish or abort: it stays running in the catalog"
            );
        }
    }
}
