//! The catalog API server binary: reads the environment (and OpenBao, when
//! configured), binds, serves until SIGTERM or Ctrl-C. Everything else is in
//! the library.

use catalog_server::config::Config;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        tracing::error!(error = %e, "catalog-server stopped");
        eprintln!("catalog-server: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), catalog_server::BoxError> {
    // Secrets from OpenBao (when configured) go straight into the
    // configuration, never into the environment.
    let from_bao = catalog_server::secrets::from_openbao(|k| std::env::var(k).ok()).await?;
    let config = Config::from_vars(|k| from_bao.get(k).cloned().or_else(|| std::env::var(k).ok()))?;
    catalog_server::init_logging(config.json_logs);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    catalog_server::serve(config, listener, catalog_server::shutdown_signal()).await
}
