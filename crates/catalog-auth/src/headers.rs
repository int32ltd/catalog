//! Claims copied into headers by a gateway that has already verified the
//! token (Envoy Gateway's `claimToHeaders`).

use catalog_core::{Error, Principal};
use http::HeaderMap;

use crate::{Authenticator, SourceClients};

/// Trusts a header that a gateway sets from a verified token's `sub` claim.
///
/// Only safe when the server is reachable through that gateway alone, and the
/// gateway removes the header from incoming requests before setting it.
/// Prefer [`JwtAuthenticator`](crate::JwtAuthenticator).
#[derive(Debug, Clone)]
pub struct TrustedHeaders {
    subject_header: http::HeaderName,
    sources: SourceClients,
}

impl TrustedHeaders {
    /// Reads the subject from `subject_header`, for example `x-jwt-sub`.
    pub fn new(subject_header: &str, sources: SourceClients) -> Result<Self, Error> {
        let subject_header = http::HeaderName::try_from(subject_header)
            .map_err(|e| Error::invalid(format!("header name {subject_header:?}: {e}")))?;
        Ok(Self {
            subject_header,
            sources,
        })
    }
}

#[async_trait::async_trait]
impl Authenticator for TrustedHeaders {
    async fn authenticate(&self, headers: &HeaderMap) -> Result<Principal, Error> {
        let mut values = headers.get_all(&self.subject_header).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return Err(Error::Unauthenticated(format!(
                "expected exactly one {} header",
                self.subject_header
            )));
        };
        let subject = value
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Unauthenticated(format!("{} is empty", self.subject_header)))?;
        Ok(self.sources.principal(subject, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn needs_exactly_one_non_empty_subject() {
        let auth = TrustedHeaders::new("x-jwt-sub", SourceClients::none()).unwrap();
        let mut h = HeaderMap::new();
        assert!(auth.authenticate(&h).await.is_err());
        h.insert("x-jwt-sub", "".parse().unwrap());
        assert!(auth.authenticate(&h).await.is_err());
        h.insert("x-jwt-sub", "8e3f".parse().unwrap());
        assert_eq!(
            auth.authenticate(&h).await.unwrap(),
            Principal::User {
                subject: "8e3f".into()
            }
        );
        h.append("x-jwt-sub", "other".parse().unwrap());
        assert!(auth.authenticate(&h).await.is_err());
    }
}
