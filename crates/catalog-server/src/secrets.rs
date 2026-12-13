//! Settings from OpenBao instead of the environment.
//!
//! When `CATALOG_OPENBAO_ADDR` is set, the server logs in to OpenBao with
//! Kubernetes auth and reads its secrets into memory. They are handed to
//! [`Config::from_vars`](crate::config::Config::from_vars) under the same
//! names as the environment variables they replace, so the rest of the
//! configuration doesn't care where they came from. They are never put in
//! the process environment.
//!
//! | Setting | From | Key(s) |
//! |---|---|---|
//! | `DATABASE_URL` | `CATALOG_OPENBAO_DATABASE_PATH` (default `postgres/apps/catalog`) | `uri` |
//! | `CATALOG_JWT_ISSUER` | `CATALOG_OPENBAO_OIDC_PATH` (default `zitadel/apps/catalog`) | `issuer` |
//! | `CATALOG_JWT_AUDIENCES` | the same | `project_id`, `client_id` |
//! | `CATALOG_SOURCE_CLIENTS` | `CATALOG_OPENBAO_SETTINGS_PATH` (default `catalog/server`), optional | `source_clients` |
//! | `CATALOG_PROJECT_ID` | the OIDC path | `project_id` |
//! | `CATALOG_SESSION_KEY` | the settings path, when `CATALOG_PUBLIC_URL` is set | `session_key` |
//! | `CATALOG_UI_CLIENT_ID`, `CATALOG_UI_CLIENT_SECRET` | `CATALOG_OPENBAO_UI_OIDC_PATH` (default `catalog/ui-oidc`), when `CATALOG_PUBLIC_URL` is set | `client_id`, `client_secret` |
//!
//! An empty path skips that read. Values from OpenBao take precedence over
//! the environment.

use std::collections::HashMap;

use catalog_openbao::{Error as BaoError, OpenBao};

use crate::BoxError;

/// The settings OpenBao supplies, or none when `CATALOG_OPENBAO_ADDR` is
/// unset.
pub async fn from_openbao(
    var: impl Fn(&str) -> Option<String>,
) -> Result<HashMap<String, String>, BoxError> {
    let get = |k: &str| var(k).filter(|v| !v.trim().is_empty());
    let mut out = HashMap::new();
    let Some(addr) = get("CATALOG_OPENBAO_ADDR") else {
        return Ok(out);
    };
    let role = get("CATALOG_OPENBAO_ROLE").unwrap_or_else(|| "catalog".into());
    let mut bao = OpenBao::kubernetes(addr, role);
    if let Some(path) = get("CATALOG_OPENBAO_JWT_PATH") {
        bao = bao.with_jwt_path(path);
    }
    let path = |k: &str, default: &str| var(k).unwrap_or_else(|| default.to_owned());

    let db = path("CATALOG_OPENBAO_DATABASE_PATH", "postgres/apps/catalog");
    if !db.is_empty() {
        let s = bao.read(&db).await?;
        let uri = s
            .get("uri")
            .ok_or_else(|| format!("openbao {db}: no key uri"))?;
        out.insert("DATABASE_URL".into(), uri.expose().to_owned());
    }

    let jwt = !matches!(get("CATALOG_AUTH").as_deref(), Some("trusted-header"));
    let oidc = path("CATALOG_OPENBAO_OIDC_PATH", "zitadel/apps/catalog");
    if jwt && !oidc.is_empty() {
        let s = bao.read(&oidc).await?;
        let key = |k: &str| {
            s.get(k)
                .map(|v| v.expose().to_owned())
                .ok_or_else(|| format!("openbao {oidc}: no key {k}"))
        };
        out.insert("CATALOG_JWT_ISSUER".into(), key("issuer")?);
        out.insert(
            "CATALOG_JWT_AUDIENCES".into(),
            format!("{},{}", key("project_id")?, key("client_id")?),
        );
        out.insert("CATALOG_PROJECT_ID".into(), key("project_id")?);
    }

    let settings = path("CATALOG_OPENBAO_SETTINGS_PATH", "catalog/server");
    if !settings.is_empty() {
        match bao.read(&settings).await {
            Ok(s) => {
                if let Some(v) = s.get("source_clients") {
                    out.insert("CATALOG_SOURCE_CLIENTS".into(), v.expose().to_owned());
                }
                if let Some(v) = s.get("session_key") {
                    out.insert("CATALOG_SESSION_KEY".into(), v.expose().to_owned());
                }
            }
            Err(BaoError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let ui = path("CATALOG_OPENBAO_UI_OIDC_PATH", "catalog/ui-oidc");
    if get("CATALOG_PUBLIC_URL").is_some() && !ui.is_empty() {
        let s = bao.read(&ui).await?;
        for (k, name) in [
            ("client_id", "CATALOG_UI_CLIENT_ID"),
            ("client_secret", "CATALOG_UI_CLIENT_SECRET"),
        ] {
            let v = s
                .get(k)
                .ok_or_else(|| format!("openbao {ui}: no key {k}"))?;
            out.insert(name.into(), v.expose().to_owned());
        }
    }
    Ok(out)
}
