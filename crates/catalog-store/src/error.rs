//! Database errors, translated to [`catalog_core::Error`].

use catalog_core::Error;

/// SQLSTATE `57014`: the statement was cancelled, here by `statement_timeout`.
const QUERY_CANCELED: &str = "57014";
/// SQLSTATE class `08`: connection exceptions.
const CONNECTION_CLASS: &str = "08";
/// SQLSTATE `25P03`: `idle_in_transaction_session_timeout` ended the session.
const IDLE_IN_TRANSACTION_TIMEOUT: &str = "25P03";

/// Maps a sqlx error to the error callers see. Anything that may succeed on
/// retry is [`Error::Unavailable`]; the rest is [`Error::Internal`], whose
/// message is for logs.
pub(crate) fn db(e: sqlx::Error) -> Error {
    match &e {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            Error::Unavailable(e.to_string())
        }
        sqlx::Error::Database(d) => match d.code().as_deref() {
            Some(QUERY_CANCELED) => Error::Unavailable("the query took too long".into()),
            Some(IDLE_IN_TRANSACTION_TIMEOUT) => Error::Unavailable(e.to_string()),
            Some(c) if c.starts_with(CONNECTION_CLASS) => Error::Unavailable(e.to_string()),
            _ => Error::Internal(e.to_string()),
        },
        _ => Error::Internal(e.to_string()),
    }
}

/// Maps errors from the write path. The write functions raise errors whose
/// messages are written for the feeder ("source github may not write kind
/// user", "unknown kind x", link validation), so those messages are returned.
/// Anything else goes through [`db`].
pub(crate) fn write(e: sqlx::Error) -> Error {
    if let sqlx::Error::Database(d) = &e {
        let msg = d.message().to_owned();
        match d.code().as_deref() {
            // insufficient_privilege: a kind the source may not write.
            Some("42501") => return Error::PermissionDenied(msg),
            // no_data_found: claim_run, for a missing run or another source's.
            Some("P0002") => return Error::NotFound(msg),
            // object_not_in_prerequisite_state: the run is no longer running.
            Some("55000") => return Error::FailedPrecondition(msg),
            // object_in_use: a full run of the source is already running.
            Some("55006") => return Error::AlreadyExists(msg),
            // raise_exception (unknown kind or source, a run finish_run can't
            // finish), check_violation (link rules), invalid input.
            Some("P0001" | "23514" | "23502" | "22P02" | "22023") => {
                return Error::InvalidArgument(msg);
            }
            // Lost a race with another writer: the same call may succeed.
            Some("40001" | "40P01") => return Error::Unavailable(msg),
            _ => {}
        }
    }
    db(e)
}
