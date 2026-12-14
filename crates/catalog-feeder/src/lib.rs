//! Feeder SDK: ingestion run lifecycle, batching, retries and back-pressure
//! for standalone data feeders.
//!
//! A feeder reads one system (GitHub, a cloud account, a cluster) and tells
//! the catalog what it sees. With this crate it only has to produce
//! [`Observation`]s:
//!
//! ```no_run
//! # async fn feed() -> Result<(), catalog_feeder::FeedError> {
//! use catalog_feeder::{ClientCredentials, Feeder, Observation};
//!
//! let tokens = ClientCredentials::discover(
//!     "https://auth.example", "github-feeder", "…", Some("openid".into()),
//! ).await?;
//! let feeder = Feeder::connect("https://catalog.example", tokens).await?;
//!
//! let mut run = feeder.full_run().await?;
//! for repo in ["checkout-service", "cart-service"] {
//!     run.observe(
//!         Observation::new("component", repo)
//!             .title(repo)
//!             .property("language", "go")
//!             .link("owner", ["team:payments"]),
//!     )
//!     .await?;
//! }
//! let summary = run.finish().await?;
//! println!("{} written, {:?}", summary.written, summary.status);
//! # Ok(()) }
//! ```
//!
//! What the SDK does for you:
//!
//! - **Runs.** A full run ([`Feeder::full_run`]) reports everything the
//!   source has; when it finishes, what it didn't report is marked stale,
//!   unless it saw suspiciously little, in which case the catalog holds the
//!   run for review ([`RunStatus::Held`]). A delta run reports changes only.
//! - **Batching and back-pressure.** [`Run::observe`] buffers and sends a
//!   batch when the buffer is full, waiting for it to be written before
//!   returning, so a fast producer is slowed to the catalog's pace and memory
//!   stays bounded.
//! - **Events.** Changes from webhooks, delta queries and watches go through
//!   [`Feeder::apply`] as a [`ChangeSet`]: observations, retractions, and
//!   the stream position they bring the feeder to. The catalog stores the
//!   position with the changes ([`Feeder::cursors`] reads it back), so a
//!   feeder keeps no state of its own.
//! - **Ordering.** Observations and retractions are timestamped when created;
//!   the catalog ignores ones older than what it has, so a late webhook can't
//!   overwrite a newer scan, and a scan can't undo a webhook it raced with.
//! - **One process, every mode.** [`Runtime`] runs a scheduled full scan
//!   ([`Scanner`]), incremental pulls ([`Poller`]) and a webhook receiver
//!   ([`WebhookHandler`], signatures checked by a [`Verifier`] such as
//!   [`HmacSha256::github`]) side by side. A poller whose cursor expired
//!   triggers a full scan.
//! - **Retries.** Batches are upserts, so sending one twice is harmless:
//!   transient failures (`UNAVAILABLE`, `DEADLINE_EXCEEDED`,
//!   `RESOURCE_EXHAUSTED`, `ABORTED`) are retried with exponential backoff.
//!   Anything else is a bug in the feeder or its data, and is returned.
//!
//! Only one full run per source runs at a time: replicas can all try the
//! scheduled scan, and the ones that lose get
//! [`FeedError::is_already_running`]. Drop a [`Run`] without
//! [`finish`](Run::finish) or [`abort`](Run::abort) and the catalog fails it
//! once it has been idle for the source's timeout; call [`Run::abort`] on
//! errors you handle.

mod observation;
mod retry;
mod run;
mod runtime;
#[cfg(feature = "service")]
pub mod service;
pub mod webhook;

pub use catalog_client::{Client, ClientCredentials, NoToken, StaticToken, TokenSource};
pub use observation::{Observation, Retraction};
pub use retry::RetryPolicy;
pub use run::{Applied, ChangeSet, Feeder, FeederConfig, Run, RunSummary};
pub use runtime::{Poll, Poller, Runtime, Scanner};
pub use webhook::{Delivery, HmacSha256, Verifier, WebhookHandler};

/// Where a finished run ended up.
pub use catalog_client::pb::RunStatus;

/// Why a feed failed: the final gRPC status after any retries.
#[derive(Debug)]
pub struct FeedError(pub tonic::Status);

impl FeedError {
    /// The gRPC status.
    pub fn status(&self) -> &tonic::Status {
        &self.0
    }

    /// Whether a full run couldn't start because another (from another
    /// replica, say) is running. Skip the scan rather than fail.
    pub fn is_already_running(&self) -> bool {
        self.0.code() == tonic::Code::AlreadyExists
    }
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.0.code(), self.0.message())
    }
}

impl std::error::Error for FeedError {}

impl From<tonic::Status> for FeedError {
    fn from(s: tonic::Status) -> Self {
        Self(s)
    }
}

impl From<tonic::transport::Error> for FeedError {
    fn from(e: tonic::transport::Error) -> Self {
        Self(tonic::Status::unavailable(format!("connecting: {e}")))
    }
}
