//! [`catalog_core::Error`] to [`tonic::Status`].

use catalog_core::Error;
use tonic::{Code, Status};

/// The gRPC status for an error. Internal details are logged, not returned:
/// the caller gets a generic message.
pub fn to_status(e: Error) -> Status {
    match e {
        Error::InvalidArgument(m) => Status::invalid_argument(m),
        Error::NotFound(m) => Status::not_found(m),
        Error::Unauthenticated(m) => Status::unauthenticated(m),
        Error::PermissionDenied(m) => Status::permission_denied(m),
        Error::FailedPrecondition(m) => Status::failed_precondition(m),
        Error::AlreadyExists(m) => Status::already_exists(m),
        Error::Conflict(m) => Status::aborted(m),
        Error::Unavailable(m) => {
            tracing::warn!(error = %m, "unavailable");
            Status::new(Code::Unavailable, "temporarily unavailable; retry")
        }
        Error::Internal(m) => {
            tracing::error!(error = %m, "internal error");
            Status::internal("internal error")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_details_stay_in_the_logs() {
        let s = to_status(Error::Internal("password=hunter2 at db.internal".into()));
        assert_eq!(s.code(), Code::Internal);
        assert!(!s.message().contains("hunter2"));
        assert_eq!(
            to_status(Error::NotFound("x".into())).code(),
            Code::NotFound
        );
        assert_eq!(to_status(Error::Conflict("x".into())).code(), Code::Aborted);
        assert_eq!(
            to_status(Error::Unavailable("x".into())).code(),
            Code::Unavailable
        );
    }
}
