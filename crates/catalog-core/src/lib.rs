//! Domain types shared by server, clients and feeders: refs, principals, viewers, errors. No I/O; builds for WebAssembly.
//!
//! The rules here mirror the database's checks (`migrations/0002_schema.sql`),
//! so a malformed value is rejected before it costs a round trip, with an
//! error that names the problem.

mod error;
mod principal;
mod reference;

pub use error::{Error, Result};
pub use principal::{Principal, Viewer};
pub use reference::{Kind, Ref, SourceId};
