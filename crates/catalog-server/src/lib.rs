//! The catalog API server: configuration, listeners, middleware, health and shutdown.
//!
//! One port serves gRPC (HTTP/2) and gRPC-Web (HTTP/1.1 and HTTP/2), plus the
//! standard gRPC health and reflection services. With `CATALOG_PUBLIC_URL`
//! set it also signs people in for the UI and serves the UI ([`web`]). TLS is
//! the gateway's. The binary (`main.rs`) only reads the environment, binds
//! and waits for a signal.

pub mod config;
pub mod secrets;
pub mod web;

use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use catalog_auth::{Authenticator, JwtAuthenticator, JwtConfig, TrustedHeaders};
use catalog_proto::v1::catalog_service_server::CatalogServiceServer;
use catalog_proto::v1::ingest_service_server::IngestServiceServer;
use catalog_service::{CatalogApi, IngestApi};
use catalog_store::{Store, StoreConfig};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio::net::TcpListener;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic_health::server::HealthReporter;

use crate::config::{AuthMode, Config};

/// Any start-up or serving error.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Connects to the database (migrating first if configured), sets up
/// authentication, and serves on `listener` until `shutdown` resolves.
pub async fn serve(
    config: Config,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<(), BoxError> {
    let mut db = PgConnectOptions::from_str(&config.database_url)?;
    if let Some(ca) = &config.database_ca_file {
        db = db.ssl_mode(PgSslMode::VerifyFull).ssl_root_cert(ca);
    }
    if config.migrate {
        // Through a one-connection pool: the migrator's future over a bare
        // connection is not Send, so the server couldn't be spawned.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(db.clone())
            .await?;
        catalog_store::MIGRATOR.run(&pool).await?;
        pool.close().await;
        tracing::info!("migrations applied");
    }
    let mut store_config = StoreConfig::new(config.identity_source.clone());
    store_config.statement_timeout = config.statement_timeout;
    store_config.max_connections = config.max_connections;
    let store = Store::connect(db, store_config).await?;
    tracing::info!(api_role = store.api_role(), "database ready");

    let mut jwt_auth: Option<Arc<JwtAuthenticator>> = None;
    let auth: Arc<dyn Authenticator> = match &config.auth {
        AuthMode::Jwt {
            issuer,
            audiences,
            jwks_url,
        } => {
            let mut c = JwtConfig::new(issuer.clone(), audiences.clone());
            c.jwks_url = jwks_url.clone();
            c.sources = config.source_clients.clone();
            let jwt = Arc::new(JwtAuthenticator::new(c)?);
            let keys = jwt.prefetch().await?;
            tracing::info!(issuer, keys, "verifying bearer tokens");
            jwt_auth = Some(jwt.clone());
            jwt
        }
        AuthMode::TrustedHeader { header } => {
            tracing::warn!(
                header,
                "trusting a gateway-set subject header: only the gateway may reach this server"
            );
            Arc::new(TrustedHeaders::new(header, config.source_clients.clone())?)
        }
    };

    let (health, health_service) = tonic_health::server::health_reporter();
    let watcher = tokio::spawn(watch_database(store.clone(), health));

    let reflection = tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(catalog_proto::FILE_DESCRIPTOR_SET)
        .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET)
        .build_v1()?;

    let api = tonic::service::Routes::new(health_service)
        .add_service(reflection)
        .add_service(CatalogServiceServer::new(CatalogApi::new(
            store.clone(),
            auth.clone(),
        )))
        .add_service(IngestServiceServer::new(IngestApi::new(
            store.clone(),
            auth,
        )))
        .prepare()
        .into_axum_router()
        // gRPC-Web from browsers may arrive over HTTP/1.1. Only on the gRPC
        // routes: the layer refuses any other HTTP/1.1 request, which would
        // include the UI's pages and sign-in.
        .layer(tonic_web::GrpcWebLayer::new());

    let mut cleaner = None;
    let app = match (&config.web, &config.auth, jwt_auth) {
        (Some(web), AuthMode::Jwt { issuer, .. }, Some(jwt)) => {
            let web = web::Web::new(web.clone(), issuer, jwt, store.pool().clone()).await?;
            tracing::info!(
                public_url = web.public_url(),
                ui = web::assets::embedded(),
                "signing people in for the UI"
            );
            cleaner = Some(tokio::spawn(web.clone().clean_forever()));
            web::router(web, api)
        }
        _ => api,
    };

    tracing::info!(listen = %listener.local_addr()?, "serving gRPC and gRPC-Web");
    let served = Server::builder()
        .accept_http1(true)
        .add_routes(tonic::service::Routes::from(app))
        .serve_with_incoming_shutdown(TcpIncoming::from(listener), shutdown)
        .await;

    if let Some(c) = cleaner {
        c.abort();
    }
    watcher.abort();
    store.pool().close().await;
    served?;
    tracing::info!("stopped");
    Ok(())
}

/// Reports `catalog.v1.CatalogService` SERVING while the database answers and
/// NOT_SERVING while it doesn't, so the readiness probe takes the pod out of
/// rotation instead of failing requests. The overall status (`""`, the
/// liveness probe) stays SERVING: a database outage is not a reason to
/// restart the process.
async fn watch_database(store: Store, health: HealthReporter) {
    let mut up = None;
    loop {
        let ok = sqlx::query("select 1").execute(store.pool()).await.is_ok();
        if up != Some(ok) {
            if ok {
                health
                    .set_serving::<CatalogServiceServer<CatalogApi>>()
                    .await;
                health.set_serving::<IngestServiceServer<IngestApi>>().await;
                tracing::info!("database reachable: serving");
            } else {
                health
                    .set_not_serving::<CatalogServiceServer<CatalogApi>>()
                    .await;
                health
                    .set_not_serving::<IngestServiceServer<IngestApi>>()
                    .await;
                tracing::warn!("database unreachable: not serving");
            }
            up = Some(ok);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Resolves on SIGTERM (Kubernetes) or Ctrl-C.
pub async fn shutdown_signal() {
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
    tracing::info!("shutting down: finishing in-flight requests");
}

/// Logs to stderr, filtered by `RUST_LOG` (default `info`); JSON lines when
/// `json`.
pub fn init_logging(json: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt = tracing_subscriber::fmt().with_env_filter(filter);
    if json {
        fmt.json().init();
    } else {
        fmt.init();
    }
}
