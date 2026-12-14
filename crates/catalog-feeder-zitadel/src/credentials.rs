//! The feeder's ZITADEL service account, read from OpenBao: shared by every
//! feeder, so it lives in [`catalog_feeder::service`].

pub use catalog_feeder::service::{OpenBaoCredentials, token_endpoint};
