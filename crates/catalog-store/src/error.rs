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
