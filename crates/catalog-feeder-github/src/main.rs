//! `catalog-feeder-github`: a GitHub organisation's or person's repositories
//! into the catalog.
//!
//! Settings: those of every feeder ([`catalog_feeder::service::Settings`];
//! events are polled every 120 s by default, to stay within GitHub's limit
//! for unauthenticated requests), and:
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `GITHUB_OWNER` | required | the organisation or person whose repositories to feed (`GITHUB_ORG` also works) |
//! | `GITHUB_API` | `https://api.github.com` | the API |
//!
//! A token, if any, is key `github_token` of the feeder's OpenBao
//! credentials; without one, public repositories only.

use std::process::ExitCode;
use std::sync::Arc;

use catalog_feeder::Runtime;
use catalog_feeder::service::{Settings, init_logging, shutdown_signal};
use catalog_feeder_github::{GitHub, GitHubSource};

#[tokio::main]
async fn main() -> ExitCode {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let settings = match Settings::from_vars("github", 3600, 120, var) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("configuration: {e}");
            return ExitCode::from(2);
        }
    };
    init_logging(settings.json_logs);
    match run(settings, &var).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "catalog-feeder-github stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(
    settings: Settings,
    var: &impl Fn(&str) -> Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let org = var("GITHUB_OWNER")
        .or_else(|| var("GITHUB_ORG"))
        .ok_or("GITHUB_OWNER is required")?;
    let api = var("GITHUB_API").unwrap_or_else(|| "https://api.github.com".into());
    let started = settings.start().await?;
    let token = started
        .bao
        .read(&settings.openbao_credentials_path)
        .await?
        .get("github_token")
        .map(|t| t.expose().to_owned());
    tracing::info!(
        org,
        authenticated = token.is_some(),
        "feeding GitHub into the catalog"
    );
    let source = Arc::new(GitHubSource::new(GitHub::new(&api, token), org));
    Runtime::new(started.feeder)
        .scan_every(settings.scan_interval, source.clone())
        .poll_every(settings.poll_interval, source)
        .run(shutdown_signal())
        .await;
    Ok(())
}
