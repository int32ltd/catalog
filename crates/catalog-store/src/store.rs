//! The connection pool and the settings every request transaction starts with.

use std::time::Duration;

use catalog_core::{Error, Ref, SourceId, Viewer};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::error::db;
use crate::read::ViewerTx;
use crate::write::SourceTx;

/// How the store connects and what limits each request runs under.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// The role reads run as. `None` derives `<login role>_api`, the
    /// convention the migrations grant to.
    pub api_role: Option<String>,
    /// The role feeders' writes run as. `None` derives `<login role>_ingest`.
    pub ingest_role: Option<String>,
    /// The source whose external ids are token subjects, for example
    /// `entra-id`. See [`Store::viewer_for_subject`].
    pub identity_source: SourceId,
    /// Longest a single read statement may run (`statement_timeout`).
    pub statement_timeout: Duration,
    /// Longest a single write statement may run. Writes can recompute
    /// ownership for a subtree, so they get more time than reads.
    pub write_statement_timeout: Duration,
    /// Longest a request transaction may sit idle between statements
    /// (`idle_in_transaction_session_timeout`). Protects the outbox horizon
    /// from a stalled request holding a snapshot open.
    pub idle_in_transaction_timeout: Duration,
    /// Pool size.
    pub max_connections: u32,
    /// Longest a request waits for a free connection.
    pub acquire_timeout: Duration,
}

impl StoreConfig {
    /// Defaults for an interactive API: 5 s reads, 30 s writes, 10 s idle,
    /// 10 connections, 3 s to acquire one.
    pub fn new(identity_source: SourceId) -> Self {
        Self {
            api_role: None,
            ingest_role: None,
            identity_source,
            statement_timeout: Duration::from_secs(5),
            write_statement_timeout: Duration::from_secs(30),
            idle_in_transaction_timeout: Duration::from_secs(10),
            max_connections: 10,
            acquire_timeout: Duration::from_secs(3),
        }
    }
}

/// The catalog database, as the API server uses it.
#[derive(Debug, Clone)]
pub struct Store {
    pool: PgPool,
    api_role: String,
    ingest_role: String,
    identity_source: SourceId,
    statement_timeout_ms: String,
    write_timeout_ms: String,
    idle_timeout_ms: String,
}

impl Store {
    /// Connects as the database owner (or another login that may `SET ROLE`
    /// to the API and ingest roles) and checks that it can.
    pub async fn connect(options: PgConnectOptions, config: StoreConfig) -> Result<Self, Error> {
        let pool = PgPoolOptions::new()
            .max_connections(config.max_connections)
            .acquire_timeout(config.acquire_timeout)
            .connect_with(options)
            .await
            .map_err(db)?;
        Self::from_pool(pool, config).await
    }

    /// Wraps an existing pool, checking that its login may `SET ROLE` to the
    /// API and ingest roles.
    pub async fn from_pool(pool: PgPool, config: StoreConfig) -> Result<Self, Error> {
        let login: String = sqlx::query_scalar("select current_user::text")
            .fetch_one(&pool)
            .await
            .map_err(db)?;
        let api_role = config.api_role.unwrap_or_else(|| format!("{login}_api"));
        let ingest_role = config
            .ingest_role
            .unwrap_or_else(|| format!("{login}_ingest"));
        for role in [&api_role, &ingest_role] {
            may_set_role(&pool, role).await?;
        }
        Ok(Self {
            pool,
            api_role,
            ingest_role,
            identity_source: config.identity_source,
            statement_timeout_ms: config.statement_timeout.as_millis().to_string(),
            write_timeout_ms: config.write_statement_timeout.as_millis().to_string(),
            idle_timeout_ms: config.idle_in_transaction_timeout.as_millis().to_string(),
        })
    }

    /// The role reads run as.
    pub fn api_role(&self) -> &str {
        &self.api_role
    }

    /// The role writes run as.
    pub fn ingest_role(&self) -> &str {
        &self.ingest_role
    }

    /// The pool, for health checks and shutdown.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Opens a read-only transaction as `viewer`.
    ///
    /// The transaction is `repeatable read`, so every statement in one
    /// request sees the same snapshot. Dropping it without
    /// [`ViewerTx::finish`] rolls it back, which for a read is the same.
    pub async fn read(&self, viewer: &Viewer) -> Result<ViewerTx, Error> {
        let mut tx = self
            .pool
            .begin_with("begin isolation level repeatable read, read only")
            .await
            .map_err(db)?;
        self.scope(
            &mut tx,
            &self.api_role,
            viewer.as_str(),
            &self.statement_timeout_ms,
        )
        .await?;
        Ok(ViewerTx::new(tx, viewer.clone()))
    }

    /// Opens a transaction that writes as `source`, running as the ingest
    /// role. Each call to the ingestion API is one of these; commit it with
    /// [`SourceTx::commit`], or drop it to roll back.
    pub async fn write_as(&self, source: &SourceId) -> Result<SourceTx, Error> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        self.scope(&mut tx, &self.ingest_role, "", &self.write_timeout_ms)
            .await?;
        Ok(SourceTx::new(tx, source.clone()))
    }

    /// The user a verified token's subject belongs to: the `user` resource
    /// whose external id from the identity source is `subject`.
    ///
    /// [`Error::PermissionDenied`] when there is none (the token is valid but
    /// the person is not in the catalog) or more than one.
    pub async fn viewer_for_subject(&self, subject: &str) -> Result<Viewer, Error> {
        let mut tx = self.pool.begin_with("begin read only").await.map_err(db)?;
        self.scope(&mut tx, &self.api_role, "", &self.statement_timeout_ms)
            .await?;
        let refs: Vec<String> = sqlx::query_scalar("select api.user_for_subject($1, $2)")
            .bind(self.identity_source.as_str())
            .bind(subject)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        tx.rollback().await.map_err(db)?;
        match refs.as_slice() {
            [one] => Viewer::new(Ref::parse(one)?),
            [] => Err(Error::PermissionDenied(
                "the token's subject is not a known user".into(),
            )),
            _ => Err(Error::PermissionDenied(
                "the token's subject matches more than one user".into(),
            )),
        }
    }

    /// Switches the transaction to `role` and sets the viewer and the time
    /// limits, all transaction-local (`set_config(..., true)` is `set local`).
    async fn scope(
        &self,
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        role: &str,
        viewer: &str,
        statement_timeout_ms: &str,
    ) -> Result<(), Error> {
        sqlx::query(
            "select set_config('role', $1, true),
                    set_config('catalog.viewer', $2, true),
                    set_config('statement_timeout', $3, true),
                    set_config('idle_in_transaction_session_timeout', $4, true)",
        )
        .bind(role)
        .bind(viewer)
        .bind(statement_timeout_ms)
        .bind(&self.idle_timeout_ms)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        Ok(())
    }
}

/// Checks that the pool's login may `SET ROLE` to `role`.
async fn may_set_role(pool: &PgPool, role: &str) -> Result<(), Error> {
    let may_set: Option<bool> = sqlx::query_scalar(
        "select pg_has_role(current_user, r.oid, 'SET') from pg_roles r where r.rolname = $1",
    )
    .bind(role)
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    match may_set {
        Some(true) => Ok(()),
        Some(false) => Err(Error::Internal(format!(
            "the login role may not SET ROLE {role}: grant it WITH SET TRUE"
        ))),
        None => Err(Error::Internal(format!("role {role} does not exist"))),
    }
}
