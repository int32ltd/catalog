//! `catalog-feeder-registry`: an OCI registry into the catalog.
//!
//! Settings: those of every feeder ([`catalog_feeder::service::Settings`];
//! scans every 300 s by default), and:
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `REGISTRY_URL` | `http://zot.registry.svc:5000` | the registry's API |
//! | `REGISTRY_HOST` | `registry.dev.test` | the name images are pulled by |
//! | `REGISTRY_CREDENTIALS_PATH` | `registry/robots/pull` | OpenBao KV path with `username` and `password` (read-only) |

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use catalog_feeder::Runtime;
use catalog_feeder::service::{Settings, init_logging, shutdown_signal};
use catalog_feeder_registry::{Registry, RegistrySource};

#[tokio::main]
async fn main() -> ExitCode {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let settings = match Settings::from_vars("registry", 300, 30, var) {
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
            tracing::error!(error = %e, "catalog-feeder-registry stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(
    settings: Settings,
    var: &impl Fn(&str) -> Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let api = var("REGISTRY_URL").unwrap_or_else(|| "http://zot.registry.svc:5000".into());
    let host = var("REGISTRY_HOST").unwrap_or_else(|| "registry.dev.test".into());
    let path = var("REGISTRY_CREDENTIALS_PATH").unwrap_or_else(|| "registry/robots/pull".into());
    let started = settings.start().await?;
    let creds = started.bao.read(&path).await?;
    let key = |k: &str| {
        creds
            .get(k)
            .map(|v| v.expose().to_owned())
            .ok_or_else(|| format!("OpenBao secret/{path}: no key {k}"))
    };
    let registry = Registry::new(&api, key("username")?, key("password")?);
    tracing::info!(
        api,
        host,
        scan_secs = settings.scan_interval.as_secs(),
        "feeding the registry into the catalog"
    );
    Runtime::new(started.feeder)
        .scan_every(
            settings.scan_interval,
            Arc::new(RegistrySource::new(registry, host)),
        )
        .first_scan_within(Duration::from_secs(10))
        .run(shutdown_signal())
        .await;
    Ok(())
}
