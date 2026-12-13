//! Resource refs (`kind:identifier`), kind ids and source ids.

use std::fmt;
use std::str::FromStr;

use crate::Error;

/// A kind id, such as `component` or `identity_group`.
///
/// Lower-case ASCII letters, digits and underscores, starting with a letter:
/// the `catalog.kind.id` check.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Kind(String);

impl Kind {
    /// Kind `user`: people, the only kind a viewer can be.
    pub const USER: &str = "user";
    /// Kind `team`: the only kind that owns resources.
    pub const TEAM: &str = "team";

    /// Validates `s` as a kind id.
    pub fn new(s: impl Into<String>) -> Result<Self, Error> {
        let s = s.into();
        if is_kind(&s) {
            Ok(Self(s))
        } else {
            Err(Error::invalid(format!(
                "kind {s:?}: use lower-case letters, digits and _, starting with a letter"
            )))
        }
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Kind {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::new(s)
    }
}

fn is_kind(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A resource ref: `<kind>:<identifier>`, such as `component:cart-service`.
///
/// The kind is a valid [`Kind`]; the identifier is any non-empty text,
/// including further colons (`team:platform:sre` has identifier
/// `platform:sre`). This is how the database builds `catalog.resource.ref`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ref {
    full: String,
    colon: usize,
}

impl Ref {
    /// Builds a ref from its parts.
    pub fn new(kind: &Kind, identifier: &str) -> Result<Self, Error> {
        if identifier.is_empty() {
            return Err(Error::invalid(format!(
                "ref {kind}: the identifier is empty"
            )));
        }
        Ok(Self {
            full: format!("{kind}:{identifier}"),
            colon: kind.as_str().len(),
        })
    }

    /// Parses `kind:identifier`.
    pub fn parse(s: &str) -> Result<Self, Error> {
        let Some((kind, identifier)) = s.split_once(':') else {
            return Err(Error::invalid(format!(
                "ref {s:?}: expected <kind>:<identifier>"
            )));
        };
        if !is_kind(kind) {
            return Err(Error::invalid(format!(
                "ref {s:?}: kind {kind:?} must be lower-case letters, digits and _, starting with a letter"
            )));
        }
        if identifier.is_empty() {
            return Err(Error::invalid(format!(
                "ref {s:?}: the identifier is empty"
            )));
        }
        Ok(Self {
            full: s.to_owned(),
            colon: kind.len(),
        })
    }

    /// The kind part.
    pub fn kind(&self) -> &str {
        &self.full[..self.colon]
    }

    /// The identifier part.
    pub fn identifier(&self) -> &str {
        &self.full[self.colon + 1..]
    }

    /// The whole ref.
    pub fn as_str(&self) -> &str {
        &self.full
    }

    /// Whether this is a `kind` ref.
    pub fn is_kind(&self, kind: &str) -> bool {
        self.kind() == kind
    }
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.full)
    }
}

impl FromStr for Ref {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse(s)
    }
}

impl AsRef<str> for Ref {
    fn as_ref(&self) -> &str {
        &self.full
    }
}

/// A source id, such as `entra-id` or `git-config`: the system a fact came
/// from. Lower-case letters, digits and hyphens, starting with a letter: the
/// `catalog.source.id` check.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(String);

impl SourceId {
    /// Validates `s` as a source id.
    pub fn new(s: impl Into<String>) -> Result<Self, Error> {
        let s = s.into();
        let mut chars = s.chars();
        let ok = chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if ok {
            Ok(Self(s))
        } else {
            Err(Error::invalid(format!(
                "source {s:?}: use lower-case letters, digits and -, starting with a letter"
            )))
        }
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SourceId {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kind_and_identifier() {
        let r = Ref::parse("component:cart-service").unwrap();
        assert_eq!(r.kind(), "component");
        assert_eq!(r.identifier(), "cart-service");
        assert_eq!(r.to_string(), "component:cart-service");
    }

    #[test]
    fn identifier_may_contain_colons() {
        let r: Ref = "team:platform:sre".parse().unwrap();
        assert_eq!(r.kind(), "team");
        assert_eq!(r.identifier(), "platform:sre");
    }

    #[test]
    fn new_round_trips_with_parse() {
        let k = Kind::new("identity_group").unwrap();
        let r = Ref::new(&k, "eng-search").unwrap();
        assert_eq!(r, Ref::parse("identity_group:eng-search").unwrap());
        assert_eq!(r.kind(), "identity_group");
    }

    #[test]
    fn rejects_malformed_refs() {
        for bad in [
            "",
            "cart-service",
            ":x",
            "component:",
            "Component:x",
            "1kind:x",
            "my-kind:x",
        ] {
            assert!(
                matches!(Ref::parse(bad), Err(Error::InvalidArgument(_))),
                "{bad:?} should be rejected"
            );
        }
        assert!(Ref::new(&Kind::new("user").unwrap(), "").is_err());
    }

    #[test]
    fn validates_kinds_and_sources() {
        assert!(Kind::new("scorecard_2").is_ok());
        assert!(Kind::new("score-card").is_err());
        assert!(Kind::new("").is_err());
        assert!(SourceId::new("entra-id").is_ok());
        assert!(SourceId::new("entra_id").is_err());
        assert!(SourceId::new("-x").is_err());
    }
}
