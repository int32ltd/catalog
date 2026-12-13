//! Request authentication: turns a request's credentials into a principal (verified JWT, trusted gateway headers, later in-process OIDC).
//!
//! An [`Authenticator`] looks at a request's headers and returns the
//! [`Principal`] that made it. It does not decide what the principal may see;
//! the store does that once the principal is matched to a viewer.
//!
//! - [`JwtAuthenticator`] verifies a bearer token against the identity
//!   provider's published keys. This is the default: a pod reached without
//!   going through the gateway still cannot be given a forged identity.
//! - [`TrustedHeaders`] reads claims a gateway has already verified and
//!   copied into headers. Use it only where nothing but the gateway can reach
//!   the server.

mod headers;
mod jwt;

use std::collections::HashMap;

use catalog_core::{Error, Principal, SourceId};
pub use headers::TrustedHeaders;
use http::HeaderMap;
pub use jwt::{IdToken, JwtAuthenticator, JwtConfig};

/// Turns request headers into the principal that sent them.
#[async_trait::async_trait]
pub trait Authenticator: Send + Sync + 'static {
    /// [`Error::Unauthenticated`] when credentials are missing or invalid,
    /// [`Error::Unavailable`] when they can't be checked right now (for
    /// example, the provider's keys can't be fetched).
    async fn authenticate(&self, headers: &HeaderMap) -> Result<Principal, Error>;
}

/// Which token subjects are feeders writing as a source, rather than people.
///
/// A feeder authenticates with client credentials; its token's subject is
/// the machine identity the provider issued it. Every subject not listed here
/// is a person.
#[derive(Debug, Clone, Default)]
pub struct SourceClients(HashMap<String, SourceId>);

impl SourceClients {
    /// No feeders: every subject is a person.
    pub fn none() -> Self {
        Self::default()
    }

    /// Registers `subject` as writing for `source`.
    pub fn with(mut self, subject: impl Into<String>, source: SourceId) -> Self {
        self.0.insert(subject.into(), source);
        self
    }

    /// Parses `subject=source,subject=source`, the form used in configuration.
    pub fn parse(s: &str) -> Result<Self, Error> {
        let mut out = Self::none();
        for pair in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (subject, source) = pair.split_once('=').ok_or_else(|| {
                Error::invalid(format!("source client {pair:?}: expected subject=source"))
            })?;
            out = out.with(subject.trim(), SourceId::new(source.trim())?);
        }
        Ok(out)
    }

    /// The principal for a verified subject.
    pub fn principal(&self, subject: &str, client_id: Option<&str>) -> Principal {
        match self.0.get(subject) {
            Some(source) => Principal::Source {
                source: source.clone(),
                client_id: client_id.unwrap_or(subject).to_owned(),
            },
            None => Principal::User {
                subject: subject.to_owned(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_are_people_unless_registered_as_sources() {
        let clients = SourceClients::parse(" 3141=github , 2718=entra-id").unwrap();
        assert_eq!(
            clients.principal("3141", Some("feeder-github")),
            Principal::Source {
                source: SourceId::new("github").unwrap(),
                client_id: "feeder-github".into()
            }
        );
        assert_eq!(
            clients.principal("8e3f", None),
            Principal::User {
                subject: "8e3f".into()
            }
        );
        assert!(SourceClients::parse("3141").is_err());
        assert!(SourceClients::parse("3141=Not_A_Source").is_err());
        assert!(SourceClients::parse("").unwrap().0.is_empty());
    }
}
