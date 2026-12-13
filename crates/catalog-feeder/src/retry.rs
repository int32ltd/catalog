//! Retrying transient failures with exponential backoff.

use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tonic::{Code, Status};

/// How often, and how patiently, to retry transient failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts in all, the first included. 1 disables retries.
    pub max_attempts: u32,
    /// Wait before the first retry; doubled after each, with jitter.
    pub initial_backoff: Duration,
    /// Longest wait between attempts.
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    /// 6 attempts, from 250 ms up to 15 s apart: about half a minute of
    /// patience, enough to ride out a rolling restart of the API.
    fn default() -> Self {
        Self {
            max_attempts: 6,
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(15),
        }
    }
}

/// Failures where the same call may succeed if sent again.
pub(crate) fn transient(code: Code) -> bool {
    matches!(
        code,
        Code::Unavailable | Code::DeadlineExceeded | Code::ResourceExhausted | Code::Aborted
    )
}

impl RetryPolicy {
    /// Calls `f` until it succeeds, fails with a non-transient status, or
    /// runs out of attempts. `what` names the call in logs.
    pub(crate) async fn run<T, F, Fut>(&self, what: &str, mut f: F) -> Result<T, Status>
    where
        F: FnMut(u32) -> Fut,
        Fut: Future<Output = Result<T, Status>>,
    {
        let mut backoff = self.initial_backoff;
        let mut attempt = 1;
        loop {
            match f(attempt).await {
                Err(s) if transient(s.code()) && attempt < self.max_attempts => {
                    let wait = jitter(backoff);
                    tracing::warn!(
                        call = what,
                        attempt,
                        code = ?s.code(),
                        message = s.message(),
                        wait_ms = wait.as_millis() as u64,
                        "transient failure, retrying"
                    );
                    tokio::time::sleep(wait).await;
                    backoff = (backoff * 2).min(self.max_backoff);
                    attempt += 1;
                }
                other => return other,
            }
        }
    }
}

/// Between half and all of `d`, so feeders restarted together don't retry
/// in lockstep.
pub(crate) fn jitter(d: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.subsec_nanos())
        .unwrap_or_default();
    let fraction = 0.5 + f64::from(nanos % 1000) / 2000.0;
    d.mul_f64(fraction)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn fast(max_attempts: u32) -> RetryPolicy {
        RetryPolicy {
            max_attempts,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
        }
    }

    #[tokio::test]
    async fn retries_transient_failures_until_success() {
        let calls = AtomicU32::new(0);
        let r = fast(5)
            .run("t", |_| async {
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => Err(Status::unavailable("restarting")),
                    _ => Ok(7),
                }
            })
            .await;
        assert_eq!(r.unwrap(), 7);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn gives_up_after_max_attempts() {
        let calls = AtomicU32::new(0);
        let r: Result<(), _> = fast(3)
            .run("t", |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(Status::deadline_exceeded("slow"))
            })
            .await;
        assert_eq!(r.unwrap_err().code(), Code::DeadlineExceeded);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn does_not_retry_errors_in_the_request() {
        let calls = AtomicU32::new(0);
        let r: Result<(), _> = fast(5)
            .run("t", |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(Status::invalid_argument("observation 0: bad kind"))
            })
            .await;
        assert_eq!(r.unwrap_err().code(), Code::InvalidArgument);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn jitter_stays_within_half_to_whole() {
        let d = Duration::from_millis(1000);
        let j = jitter(d);
        assert!(j >= d / 2 && j <= d, "{j:?}");
    }
}
