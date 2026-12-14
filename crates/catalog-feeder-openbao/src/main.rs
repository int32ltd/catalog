//! `catalog-feeder-openbao`: OpenBao's metadata into the catalog.
//!
//! Settings: those of every feeder ([`catalog_feeder::service::Settings`];
//! scans every 300 s by default), and:
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `CLUSTER_NAME` | required | the Kubernetes cluster the auth roles' ServiceAccounts are in, as the Kubernetes feeder names it |
//! | `OPENBAO_KV_MOUNT` | `secret` | the KV v2 mount to list |
//! | `OPENBAO_K8S_AUTH_MOUNT` | `kubernetes` | the Kubernetes auth mount |

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use catalog_feeder::Runtime;
use catalog_feeder::service::{Settings, init_logging, shutdown_signal};
use catalog_feeder_openbao::OpenBaoSource;

#[tokio::main]
async fn main() -> ExitCode {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let settings = match Settings::from_vars("openbao", 300, 30, var) {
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
            tracing::error!(error = %e, "catalog-feeder-openbao stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(
    settings: Settings,
    var: &impl Fn(&str) -> Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let cluster = var("CLUSTER_NAME").ok_or("CLUSTER_NAME is required")?;
    let kv = var("OPENBAO_KV_MOUNT").unwrap_or_else(|| "secret".into());
    let auth = var("OPENBAO_K8S_AUTH_MOUNT").unwrap_or_else(|| "kubernetes".into());
    let started = settings.start().await?;
    tracing::info!(
        kv,
        auth,
        cluster,
        "feeding OpenBao metadata into the catalog"
    );
    let source = OpenBaoSource::new(started.bao.clone(), &kv, &auth, &cluster);
    Runtime::new(started.feeder)
        .scan_every(settings.scan_interval, Arc::new(source))
        .first_scan_within(Duration::from_secs(10))
        .run(shutdown_signal())
        .await;
    Ok(())
}
