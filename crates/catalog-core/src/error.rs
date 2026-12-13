//! Errors every layer agrees on. Each variant maps to one gRPC status code.

/// What went wrong, in terms a caller can act on.
///
/// There is deliberately no "forbidden resource" variant: a resource the
/// viewer may not see is [`Error::NotFound`], so the API never confirms that
/// it exists.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The request is malformed: a bad ref, an out-of-range limit.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// No such resource, or one the viewer may not see.
    #[error("not found: {0}")]
    NotFound(String),
    /// No credentials, or credentials that failed verification.
    #[error("unauthenticated: {0}")]
    Unauthenticated(String),
    /// Valid credentials for a principal that may not make this call, such
    /// as a token whose subject is not a known user.
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// The request is valid but the state it needs is gone, such as writing
    /// to a run that already finished. Retrying won't help.
    #[error("failed precondition: {0}")]
    FailedPrecondition(String),
    /// What the request would create is already there, such as a second
    /// full run of a source while one is running.
    #[error("already exists: {0}")]
    AlreadyExists(String),
    /// The write lost a race (version mismatch, concurrent change); retrying
    /// after re-reading may succeed.
    #[error("conflict: {0}")]
    Conflict(String),
    /// A dependency (the database, the key set) is unreachable; safe to retry.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// A bug or an unexpected state. The message is for logs, not callers.
    #[error("internal error: {0}")]
    Internal(String),
}

/// `Result` with [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Shorthand for [`Error::InvalidArgument`].
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidArgument(msg.into())
    }

    /// Whether the same request may succeed if sent again unchanged.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}
