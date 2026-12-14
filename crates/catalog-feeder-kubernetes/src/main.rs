//! `catalog-feeder-kubernetes`: the cluster it runs in, into the catalog.
//!
//! Settings: those of every feeder ([`catalog_feeder::service::Settings`];
//! polls are watches, so `POLL_INTERVAL_SECS` defaults to 1), and:
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `CLUSTER_NAME` | required | the cluster's name in the catalog, for example `kind-kind` |
//! | `KUBE_API` | `https://kubernetes.default.svc` | the API server |
//! | `WATCH_SECS` | 50 | how long a watch waits for a change before it is renewed |

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use catalog_feeder::Runtime;
use catalog_feeder::service::{Settings, init_logging, secs, shutdown_signal};
use catalog_feeder_kubernetes::kube::SA_DIR;
use catalog_feeder_kubernetes::{Kube, KubeSource};

#[tokio::main]
async fn main() -> ExitCode {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let settings = match Settings::from_vars("kubernetes", 3600, 1, var) {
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
            tracing::error!(error = %e, "catalog-feeder-kubernetes stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(
    settings: Settings,
    var: &impl Fn(&str) -> Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let cluster = var("CLUSTER_NAME").ok_or("CLUSTER_NAME is required")?;
    let api = var("KUBE_API").unwrap_or_else(|| "https://kubernetes.default.svc".into());
    let watch_wait: Duration = secs(var, "WATCH_SECS", 50)?;
    let kube = Kube::new(
        &api,
        &format!("{SA_DIR}/ca.crt"),
        &format!("{SA_DIR}/token"),
    )?;
    let started = settings.start().await?;
    let mut source = KubeSource::new(kube, &cluster);
    source.watch_wait = watch_wait;
    let source = Arc::new(source);
    tracing::info!(
        cluster,
        api,
        scan_secs = settings.scan_interval.as_secs(),
        "feeding Kubernetes into the catalog"
    );
    let mut runtime = Runtime::new(started.feeder)
        .scan_every(settings.scan_interval, source.clone())
        .first_scan_within(Duration::from_secs(5));
    for watch in source.watches() {
        runtime = runtime.poll_every(settings.poll_interval, watch);
    }
    runtime.run(shutdown_signal()).await;
    Ok(())
}
