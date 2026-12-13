//! Who is calling ([`Principal`]) and on whose behalf data is read
//! ([`Viewer`]).

use crate::{Error, Kind, Ref, SourceId};

/// An authenticated caller, as an `Authenticator` reports it: proven by a
/// token, not yet matched to catalog data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// A person, identified by the token's `sub` claim. The store matches it
    /// to the `external_id` of a `user` resource to get the [`Viewer`].
    User {
        /// The identity provider's subject: stable, unlike an email.
        subject: String,
    },
    /// A feeder writing as a catalog source, from a client-credentials token.
    Source {
        /// The source it writes as.
        source: SourceId,
        /// The token's client id, for audit.
        client_id: String,
    },
}

/// The user a request reads as: the value of `catalog.viewer` in the
/// request's transaction. Always a `user` ref.
///
/// A `Viewer` is evidence that the caller was authenticated and matched to a
/// user; the store's read path only accepts one of these, so no query can run
/// without a viewer set.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Viewer(Ref);

impl Viewer {
    /// A viewer for `user`, which must be a `user:` ref.
    pub fn new(user: Ref) -> Result<Self, Error> {
        if user.is_kind(Kind::USER) {
            Ok(Self(user))
        } else {
            Err(Error::invalid(format!(
                "viewer {user}: only a user: ref can be a viewer"
            )))
        }
    }

    /// The user's ref.
    pub fn user(&self) -> &Ref {
        &self.0
    }

    /// The ref as the string `catalog.viewer` is set to.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_users_can_be_viewers() {
        let carol = Ref::parse("user:carol").unwrap();
        assert_eq!(Viewer::new(carol).unwrap().as_str(), "user:carol");
        let team = Ref::parse("team:search").unwrap();
        assert!(matches!(Viewer::new(team), Err(Error::InvalidArgument(_))));
    }
}
