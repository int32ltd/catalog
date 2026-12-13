//! [`Runtime`]: one process that scans, polls and receives webhooks for a
//! source, as the service catalog's "Feeder modes" describe.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};

use crate::FeedError;
use crate::retry::jitter;
use crate::run::{ChangeSet, Feeder, Run};
use crate::webhook::{Verifier, WebhookHandler, router};

/// Lists everything the source has: the full scan behind every other mode.
#[async_trait::async_trait]
pub trait Scanner: Send + Sync + 'static {
    /// Reports every resource with [`Run::observe`]. Returns the cursors the
    /// scan established, as `(stream, value)`, for sources whose listing
    /// also yields a starting point for incremental pulls (an Entra ID delta
    /// link, a Kubernetes list's `resourceVersion`). They are stored once
    /// the run finishes.
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError>;
}

/// What an incremental pull found.
#[derive(Debug, Clone, PartialEq)]
pub enum Poll {
    /// Changes since the cursor, including the new cursor
    /// ([`ChangeSet::cursor`]).
    Changes(ChangeSet),
    /// The source no longer accepts the cursor (an expired delta token,
    /// `410 Gone`). The runtime clears it and starts a full scan, which
    /// establishes a new one.
    CursorExpired,
}

/// Asks the source what changed since a cursor: a delta query, an events
/// API.
#[async_trait::async_trait]
pub trait Poller: Send + Sync + 'static {
    /// The stream this poller's cursor is stored under, for example
    /// `users`.
    fn stream(&self) -> &str;

    /// Changes since `cursor` (`None`: no cursor stored yet; poll from now,
    /// or return [`Poll::CursorExpired`] to have a full scan set one).
    async fn poll(&self, cursor: Option<String>) -> Result<Poll, FeedError>;
}

/// One object can be both the scanner and a poller (they usually share a
/// client for the source): wrap it in an `Arc` and pass clones.
#[async_trait::async_trait]
impl<T: Scanner + ?Sized> Scanner for Arc<T> {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        (**self).scan(run).await
    }
}

#[async_trait::async_trait]
impl<T: Poller + ?Sized> Poller for Arc<T> {
    fn stream(&self) -> &str {
        (**self).stream()
    }

    async fn poll(&self, cursor: Option<String>) -> Result<Poll, FeedError> {
        (**self).poll(cursor).await
    }
}

/// One process per source instance: a scheduled full scan, incremental
/// pulls, and a webhook receiver, any combination.
///
/// Run several replicas freely. Only one full scan per source runs at a
/// time (the others skip theirs), writes are idempotent and ordered by
/// when they were read, and cursors live in the catalog, so replicas need
/// no coordination of their own. Pollers on several replicas do duplicate
/// work, harmlessly; run them on one if the source's rate limit matters.
pub struct Runtime {
    feeder: Feeder,
    scan: Option<(Duration, Arc<dyn Scanner>)>,
    polls: Vec<(Duration, Arc<dyn Poller>)>,
    webhooks: Option<(TcpListener, axum::Router)>,
    first_scan_delay: Duration,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("scan_every", &self.scan.as_ref().map(|s| s.0))
            .field("pollers", &self.polls.len())
            .field("webhooks", &self.webhooks.is_some())
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// A runtime for `feeder` with nothing to do yet.
    pub fn new(feeder: Feeder) -> Self {
        Self {
            feeder,
            scan: None,
            polls: Vec::new(),
            webhooks: None,
            first_scan_delay: Duration::from_secs(30),
        }
    }

    /// Scans in full every `interval` (with jitter), and once soon after
    /// start-up.
    pub fn scan_every(mut self, interval: Duration, scanner: impl Scanner) -> Self {
        self.scan = Some((interval, Arc::new(scanner)));
        self
    }

    /// Pulls changes every `interval`.
    pub fn poll_every(mut self, interval: Duration, poller: impl Poller) -> Self {
        self.polls.push((interval, Arc::new(poller)));
        self
    }

    /// Receives webhooks on `listener` (see [`router`] for the routes and
    /// answers).
    pub fn webhooks(
        mut self,
        listener: TcpListener,
        verifier: impl Verifier,
        handler: impl WebhookHandler,
    ) -> Self {
        let app = router(self.feeder.clone(), verifier, handler);
        self.webhooks = Some((listener, app));
        self
    }

    /// The longest wait before the first scan; the actual wait is random
    /// below it, so replicas started together don't race. Default 30 s.
    pub fn first_scan_within(mut self, delay: Duration) -> Self {
        self.first_scan_delay = delay;
        self
    }

    /// Runs until `shutdown` completes. A scan in progress is aborted, so it
    /// marks nothing stale.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send + 'static) {
        let (stop_tx, stop) = watch::channel(false);
        let scan_now = Arc::new(Notify::new());
        // Scans completed (or abandoned) so far, for pollers waiting on one.
        let (scans_tx, scans) = watch::channel(0_u64);
        let has_scanner = self.scan.is_some();
        let mut tasks = tokio::task::JoinSet::new();

        if let Some((interval, scanner)) = self.scan {
            let (feeder, stop, now) = (self.feeder.clone(), stop.clone(), scan_now.clone());
            let first = jitter_below(self.first_scan_delay);
            tasks.spawn(scan_loop(
                feeder, scanner, interval, first, now, scans_tx, stop,
            ));
        }
        for (interval, poller) in self.polls {
            let scans = has_scanner.then(|| (scan_now.clone(), scans.clone()));
            tasks.spawn(poll_loop(
                self.feeder.clone(),
                poller,
                interval,
                scans,
                stop.clone(),
            ));
        }
        if let Some((listener, app)) = self.webhooks {
            let mut stop = stop.clone();
            tasks.spawn(async move {
                let served = axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = stop.wait_for(|s| *s).await;
                    })
                    .await;
                if let Err(e) = served {
                    tracing::error!(error = %e, "webhook receiver stopped");
                }
            });
        }

        shutdown.await;
        tracing::info!("shutting down");
        let _ = stop_tx.send(true);
        while tasks.join_next().await.is_some() {}
    }
}

/// A random duration below `d`.
fn jitter_below(d: Duration) -> Duration {
    jitter(d * 2).saturating_sub(d)
}

async fn sleep_or_stop(d: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        () = tokio::time::sleep(d) => false,
        _ = stop.wait_for(|s| *s) => true,
    }
}

async fn scan_loop(
    feeder: Feeder,
    scanner: Arc<dyn Scanner>,
    interval: Duration,
    first: Duration,
    now: Arc<Notify>,
    scans: watch::Sender<u64>,
    mut stop: watch::Receiver<bool>,
) {
    let mut wait = first;
    loop {
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = now.notified() => tracing::info!("full scan requested"),
            _ = stop.wait_for(|s| *s) => return,
        }
        let run = match feeder.full_run().await {
            Ok(run) => run,
            Err(e) if e.is_already_running() => {
                tracing::debug!("another replica is scanning; skipping");
                wait = jitter(interval);
                continue;
            }
            Err(e) => {
                tracing::error!(error = %e, "could not start a full scan");
                wait = jitter(interval / 10).max(Duration::from_secs(1));
                continue;
            }
        };
        scan_once(&feeder, scanner.as_ref(), run, &mut stop).await;
        scans.send_modify(|n| *n += 1);
        wait = jitter(interval);
    }
}

async fn scan_once(
    feeder: &Feeder,
    scanner: &dyn Scanner,
    mut run: Run,
    stop: &mut watch::Receiver<bool>,
) {
    let outcome = tokio::select! {
        r = scanner.scan(&mut run) => Some(r),
        _ = stop.wait_for(|s| *s) => None,
    };
    let cursors = match outcome {
        None => {
            let _ = run.abort("feeder shutting down").await;
            return;
        }
        Some(Err(e)) => {
            tracing::error!(error = %e, run = run.id(), "full scan failed");
            let _ = run.abort(&format!("scan failed: {e}")).await;
            return;
        }
        Some(Ok(cursors)) => cursors,
    };
    match run.finish().await {
        Ok(s) => {
            tracing::info!(run = s.run_id, status = ?s.status, seen = s.resources_seen,
                           changed = s.resources_changed, "full scan finished");
        }
        Err(e) => {
            tracing::error!(error = %e, "finishing the full scan failed");
            return;
        }
    }
    if !cursors.is_empty() {
        let set = cursors
            .into_iter()
            .fold(ChangeSet::new(), |c, (stream, value)| {
                c.cursor(stream, value)
            });
        if let Err(e) = feeder.apply(set).await {
            tracing::error!(error = %e, "storing the scan's cursors failed");
        }
    }
}

/// A poller's wait for a full scan it asked for.
enum Waiting {
    /// Not waiting.
    No,
    /// Asked when `scans` was at this count; polling resumes once it moves.
    Since(u64),
    /// A scan finished without setting this stream's cursor. Asking again
    /// would scan in a loop, so wait for a cursor to appear (the next
    /// scheduled scan, or a fixed scanner).
    GaveUp,
}

async fn poll_loop(
    feeder: Feeder,
    poller: Arc<dyn Poller>,
    interval: Duration,
    scans: Option<(Arc<Notify>, watch::Receiver<u64>)>,
    mut stop: watch::Receiver<bool>,
) {
    let stream = poller.stream().to_owned();
    let mut waiting = Waiting::No;
    loop {
        if let Err(e) = poll_once(
            &feeder,
            poller.as_ref(),
            &stream,
            scans.as_ref(),
            &mut waiting,
        )
        .await
        {
            tracing::warn!(error = %e, stream, "poll failed");
        }
        if sleep_or_stop(interval, &mut stop).await {
            return;
        }
    }
}

async fn poll_once(
    feeder: &Feeder,
    poller: &dyn Poller,
    stream: &str,
    scans: Option<&(Arc<Notify>, watch::Receiver<u64>)>,
    waiting: &mut Waiting,
) -> Result<(), FeedError> {
    // Read from the catalog every time, so replicas and restarts pick up
    // where the last committed batch left off.
    let cursor = feeder.cursors().await?.remove(stream);
    match (&*waiting, scans, &cursor) {
        (Waiting::Since(at), Some((_, done)), None) => {
            if *done.borrow() == *at {
                return Ok(()); // the scan hasn't finished yet
            }
            tracing::warn!(
                stream,
                "the full scan set no cursor for this stream; waiting for one"
            );
            *waiting = Waiting::GaveUp;
            return Ok(());
        }
        (Waiting::GaveUp, _, None) => return Ok(()),
        _ => *waiting = Waiting::No,
    }
    match poller.poll(cursor.clone()).await? {
        Poll::Changes(changes) if changes.has_no_changes() => {
            // Nothing new: the common case, so only at trace level. A moved
            // cursor is still stored.
            let moved = !changes.is_empty();
            if moved {
                feeder.apply(changes).await?;
            }
            tracing::trace!(stream, cursor_moved = moved, "polled: nothing new");
        }
        Poll::Changes(changes) => {
            let observed = changes.observation_count();
            let retractions = changes.retraction_count();
            let applied = feeder.apply(changes).await?;
            tracing::info!(
                stream,
                observed,
                written = applied.written,
                retractions,
                retracted = applied.retracted,
                "polled: changes applied"
            );
        }
        Poll::CursorExpired => {
            if cursor.is_some() {
                tracing::warn!(stream, "cursor no longer accepted: clearing it");
                feeder.apply(ChangeSet::new().clear_cursor(stream)).await?;
            }
            match scans {
                Some((now, done)) => {
                    tracing::info!(stream, "asking for a full scan to set a cursor");
                    *waiting = Waiting::Since(*done.borrow());
                    now.notify_one();
                }
                None => tracing::warn!(
                    stream,
                    "no cursor and no scanner: the poller must start from now"
                ),
            }
        }
    }
    Ok(())
}
