//! Feeds a GitHub organisation's or person's repositories into the
//! catalog, as the source `github`.
//!
//! It writes `git_repository:github.com/<owner>/<name>` (lowercased), with
//! description, visibility, default branch, language, topics, whether it is
//! archived, when it was last pushed, and its URL. Images built from a
//! repository link to it from the registry's side (`sourceRepository`).
//!
//! How it stays current: the owner's (public) events are polled (with an ETag,
//! so an unchanged answer costs nothing), and a repository an event mentions
//! is read again: written if it exists, retracted if GitHub says it is gone.
//! An hourly full scan is the safety net. Without a token it reads public
//! repositories only, within GitHub's limit of 60 unauthenticated requests
//! an hour; with key `github_token` in its OpenBao credentials it reads
//! what the token may.

pub mod model;
pub mod source;

pub use source::{GitHub, GitHubSource};
