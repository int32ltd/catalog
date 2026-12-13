//! The ZITADEL feeder: `catalog-feeder-zitadel`, configured by environment
//! variables (see [`catalog_feeder_zitadel::Config`]); its credentials come
//! from OpenBao.

use std::process::ExitCode;
use std::sync::Arc;

use catalog_feeder::{Feeder, Runtime};
use catalog_feeder_zitadel::credentials::token_endpoint;
use catalog_feeder_zitadel::{Config, OpenBaoCredentials, Zitadel, ZitadelSource};
use catalog_openbao::OpenBao;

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
    let mut bao = OpenBao::kubernetes(&config.openbao_addr, &config.openbao_role);
    if let Some(path) = &config.openbao_jwt_path {
        bao = bao.with_jwt_path(path);
    }
    let bao = Arc::new(bao);
    let token_url = token_endpoint(&config.issuer).await?;
    let project_id = match &config.catalog_project_id {
        Some(id) => id.clone(),
        None => bao
            .read(&config.openbao_credentials_path)
            .await?
            .get("catalog_project_id")
            .map(|v| v.expose().to_owned())
            .ok_or_else(|| {
                format!(
                    "set CATALOG_PROJECT_ID, or key catalog_project_id in OpenBao secret/{}",
                    config.openbao_credentials_path
                )
            })?,
    };
    let credentials = |scope: String| {
        OpenBaoCredentials::new(
            bao.clone(),
            &config.openbao_credentials_path,
            &token_url,
            scope,
        )
    };
    let catalog_tokens = credentials(Config::catalog_scope(&project_id));
    let zitadel_tokens = credentials(Config::zitadel_scope());
    // Fail at start-up on a wrong role, policy or path.
    catalog_tokens.load().await?;
    zitadel_tokens.load().await?;

    let feeder = Feeder::connect(config.catalog_url.clone(), catalog_tokens).await?;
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
    Runtime::new(feeder)
        .scan_every(config.scan_interval, source.clone())
        .poll_every(config.poll_interval, source)
        .run(shutdown_signal())
        .await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
}

fn init_logging(json: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt = tracing_subscriber::fmt().with_env_filter(filter);
    if json {
        fmt.json().init();
    } else {
        fmt.init();
    }
}
