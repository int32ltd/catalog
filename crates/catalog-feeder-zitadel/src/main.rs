//! The ZITADEL feeder: `catalog-feeder-zitadel`, configured by environment
//! variables (see [`catalog_feeder_zitadel::Config`]); its credentials come
//! from OpenBao.

use std::process::ExitCode;
use std::sync::Arc;

use catalog_feeder::Runtime;
use catalog_feeder::service::{Settings, init_logging, shutdown_signal};
use catalog_feeder_zitadel::{Config, OpenBaoCredentials, Zitadel, ZitadelSource};

#[tokio::main]
async fn main() -> ExitCode {
    let config = match Config::from_vars(|k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("configuration: {e}");
            return ExitCode::from(2);
        }
    };
    init_logging(config.json_logs);
    match run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "catalog-feeder-zitadel stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let settings = Settings {
        name: "zitadel".into(),
        catalog_url: config.catalog_url.clone(),
        issuer: config.issuer.clone(),
        catalog_project_id: config.catalog_project_id.clone(),
        openbao_addr: config.openbao_addr.clone(),
        openbao_role: config.openbao_role.clone(),
        openbao_credentials_path: config.openbao_credentials_path.clone(),
        openbao_jwt_path: config.openbao_jwt_path.clone(),
        scan_interval: config.scan_interval,
        poll_interval: config.poll_interval,
        json_logs: config.json_logs,
    };
    let started = settings.start().await?;
    // The same service account reads ZITADEL's API, with another audience.
    let zitadel_tokens = OpenBaoCredentials::new(
        started.bao.clone(),
        &config.openbao_credentials_path,
        &started.token_url,
        Config::zitadel_scope(),
    );
    zitadel_tokens.load().await?;
    let source = Arc::new(ZitadelSource::new(Zitadel::new(
        &config.issuer,
        zitadel_tokens,
    )));
    tracing::info!(
        catalog = config.catalog_url,
        issuer = config.issuer,
        scan_secs = config.scan_interval.as_secs(),
        poll_secs = config.poll_interval.as_secs(),
        "feeding ZITADEL into the catalog"
    );
    Runtime::new(started.feeder)
        .scan_every(config.scan_interval, source.clone())
        .poll_every(config.poll_interval, source)
        .run(shutdown_signal())
        .await;
    Ok(())
}
