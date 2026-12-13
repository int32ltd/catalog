//! Feeds ZITADEL users and project role grants into the catalog: an events
//! poll for speed, a full scan as the safety net.
//!
//! What it writes, as the catalog source `zitadel`:
//!
//! - **`user:<zitadel user id>`** for every active user, people and service
//!   accounts alike: the display name as title, the email (lowercased) as a
//!   property, and the id as external id, which is what the API matches
//!   token subjects against (`CATALOG_IDENTITY_SOURCE=zitadel`).
//! - **`identity_group:<project id>:<role>`** for every granted project role,
//!   with the active users holding it as `members`: the same strings as the
//!   `groups` claim in ZITADEL tokens, so a team can be `backedBy` one.
//!
//! How it keeps them current: it polls ZITADEL's events for users and user
//! grants, and when anything changed, re-reads users and grants and writes
//! what is now true (events say *what* to re-read, never what the state is).
//! A deactivated or deleted user is retracted, so their memberships go with
//! the next poll. An hourly full scan catches anything the events missed.
//! ZITADEL's event webhooks (Actions v2) are planned on top of the poll, not
//! instead of it: they aren't retried (see `docs/decisions.md`).
//!
//! Its ZITADEL service account's credentials are read from OpenBao with
//! Kubernetes auth (see [`credentials`]); no secret is configured through
//! the environment.

pub mod api;
pub mod config;
pub mod credentials;
pub mod source;

pub use api::Zitadel;
pub use config::Config;
pub use credentials::OpenBaoCredentials;
pub use source::ZitadelSource;
