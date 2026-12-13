//! The read path: [`ViewerTx`] and the rows it returns.

use std::collections::{BTreeMap, HashMap};

use catalog_core::{Error, Kind, Ref, Viewer};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::types::Json;
use sqlx::{Postgres, Transaction};

use crate::error::db;

/// The columns of `api.resource`, in the order [`ResourceRow`] reads them.
const RESOURCE_COLUMNS: &str = "ref, title, properties, redacted, sensitive_visible, \
     effective_owners, provenance, freshness, unmatched, version, created_at, updated_at";

/// A resource as the viewer may see it: one row of `api.resource`.
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    /// `kind:identifier`.
    pub reference: Ref,
    /// Display title.
    pub title: String,
    /// Merged properties, without the sensitive ones the viewer may not read.
    pub properties: Map<String, Value>,
    /// Sensitive properties the resource has that were left out.
    pub redacted: Vec<String>,
    /// Whether the viewer sees sensitive properties.
    pub sensitive_visible: bool,
    /// Effective owners: team refs.
    pub owners: Vec<Ref>,
    /// Property name → source whose value was applied.
    pub provenance: BTreeMap<String, String>,
    /// Source id → when it last reported the resource.
    pub freshness: BTreeMap<String, Freshness>,
    /// A placeholder no source has reported yet.
    pub unmatched: bool,
    /// Increases on every change.
    pub version: i64,
    /// When the catalog first saw it.
    pub created_at: DateTime<Utc>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
}

/// One source's view of a resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freshness {
    /// When the source last reported the resource.
    pub last_seen_at: DateTime<Utc>,
    /// The source's last full sync did not report it.
    pub stale: bool,
}

/// A link between two resources the viewer can see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Where it starts.
    pub from: Ref,
    /// Its name, such as `ownedBy`.
    pub name: String,
    /// Where it points.
    pub to: Ref,
}

/// How ownership reaches a resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnershipPath {
    /// The owning team.
    pub owner: Ref,
    /// From the resource asked about (first) to the owner (last).
    pub steps: Vec<PathStep>,
}

/// One resource on an ownership path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStep {
    /// `None` when the viewer may not see this resource.
    pub reference: Option<Ref>,
    /// The link followed to get here; `None` for the first step.
    pub via: Option<String>,
}

/// A neighbourhood returned by [`ViewerTx::context`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceContext {
    /// Nearest first, then by ref.
    pub resources: Vec<ContextResource>,
    /// Links between returned resources.
    pub links: Vec<Link>,
    /// More resources were in reach than the limit allowed.
    pub truncated: bool,
}

/// A resource in a neighbourhood, with its distance from the focus.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextResource {
    /// The resource.
    pub resource: Resource,
    /// Links from the nearest focus resource.
    pub depth: u32,
}

#[derive(sqlx::FromRow)]
struct ResourceRow {
    #[sqlx(rename = "ref")]
    reference: String,
    title: String,
    properties: Json<Map<String, Value>>,
    redacted: Vec<String>,
    sensitive_visible: bool,
    effective_owners: Vec<String>,
    provenance: Json<Map<String, Value>>,
    freshness: Option<Json<Map<String, Value>>>,
    unmatched: bool,
    version: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl TryFrom<ResourceRow> for Resource {
    type Error = Error;

    fn try_from(row: ResourceRow) -> Result<Self, Error> {
        let provenance = row
            .provenance
            .0
            .into_iter()
            .map(|(k, v)| match v {
                Value::String(s) => (k, s),
                other => (k, other.to_string()),
            })
            .collect();
        let freshness = row
            .freshness
            .map(|f| f.0)
            .unwrap_or_default()
            .into_iter()
            .map(|(source, v)| Ok((source, freshness(&v)?)))
            .collect::<Result<_, Error>>()?;
        Ok(Self {
            reference: parse_ref(&row.reference)?,
            title: row.title,
            properties: row.properties.0,
            redacted: row.redacted,
            sensitive_visible: row.sensitive_visible,
            owners: row
                .effective_owners
                .iter()
                .map(|o| parse_ref(o))
                .collect::<Result<_, _>>()?,
            provenance,
            freshness,
            unmatched: row.unmatched,
            version: row.version,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// `{"lastSeenAt": "<timestamptz as JSON>", "stale": bool}`, as `api.resource`
/// builds it.
fn freshness(v: &Value) -> Result<Freshness, Error> {
    let last_seen = v
        .get("lastSeenAt")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Internal(format!("freshness without lastSeenAt: {v}")))?;
    let last_seen_at = DateTime::parse_from_rfc3339(last_seen)
        .map_err(|e| Error::Internal(format!("freshness lastSeenAt {last_seen:?}: {e}")))?
        .with_timezone(&Utc);
    Ok(Freshness {
        last_seen_at,
        stale: v.get("stale").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// A ref the database produced; malformed means a bug, not bad input.
fn parse_ref(s: &str) -> Result<Ref, Error> {
    Ref::parse(s).map_err(|e| Error::Internal(format!("the database returned {e}")))
}

/// A read-only transaction running as one viewer. Obtained from
/// [`Store::read`](crate::Store::read).
///
/// Every query sees the same snapshot, and only what the viewer may see: the
/// methods call the `api` views and functions, which filter by
/// `catalog.viewer`.
pub struct ViewerTx {
    tx: Transaction<'static, Postgres>,
    viewer: Viewer,
}

impl std::fmt::Debug for ViewerTx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerTx")
            .field("viewer", &self.viewer)
            .finish_non_exhaustive()
    }
}

impl ViewerTx {
    pub(crate) fn new(tx: Transaction<'static, Postgres>, viewer: Viewer) -> Self {
        Self { tx, viewer }
    }

    /// Who this transaction reads as.
    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }

    /// One resource, or `None` if it doesn't exist or the viewer may not see
    /// it (the two are deliberately indistinguishable).
    pub async fn get(&mut self, reference: &Ref) -> Result<Option<Resource>, Error> {
        let sql = format!("select {RESOURCE_COLUMNS} from api.get($1)");
        let row: Option<ResourceRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(reference.as_str())
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(db)?;
        row.map(Resource::try_from).transpose()
    }

    /// Full-text search over identifiers and titles, best match first.
    /// `limit` must be 1 to 100.
    pub async fn search(
        &mut self,
        query: &str,
        kind: Option<&Kind>,
        limit: u32,
    ) -> Result<Vec<Resource>, Error> {
        if !(1..=100).contains(&limit) {
            return Err(Error::invalid(format!("limit {limit}: must be 1 to 100")));
        }
        let sql = format!("select {RESOURCE_COLUMNS} from api.search($1, $2, $3)");
        let rows: Vec<ResourceRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(query)
            .bind(kind.map(Kind::as_str))
            .bind(limit as i32)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)?;
        rows.into_iter().map(Resource::try_from).collect()
    }

    /// Who owns a resource, one entry per (owner, path). `None` when the
    /// resource doesn't exist or isn't visible; an empty list when it is
    /// visible but unowned.
    pub async fn who_owns(&mut self, reference: &Ref) -> Result<Option<Vec<OwnershipPath>>, Error> {
        let visible: bool =
            sqlx::query_scalar("select exists (select 1 from api.resource where ref = $1)")
                .bind(reference.as_str())
                .fetch_one(&mut *self.tx)
                .await
                .map_err(db)?;
        if !visible {
            return Ok(None);
        }
        let rows: Vec<(String, Vec<Option<String>>, Vec<String>)> =
            sqlx::query_as("select owner, refs, links from api.who_owns_paths($1)")
                .bind(reference.as_str())
                .fetch_all(&mut *self.tx)
                .await
                .map_err(db)?;
        rows.into_iter()
            .map(|(owner, refs, links)| {
                if links.len() + 1 != refs.len() {
                    return Err(Error::Internal(format!(
                        "ownership path to {owner}: {} refs but {} links",
                        refs.len(),
                        links.len()
                    )));
                }
                let steps = refs
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        Ok(PathStep {
                            reference: r.as_deref().map(parse_ref).transpose()?,
                            via: i.checked_sub(1).map(|j| links[j].clone()),
                        })
                    })
                    .collect::<Result<_, Error>>()?;
                Ok(OwnershipPath {
                    owner: parse_ref(&owner)?,
                    steps,
                })
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    /// The neighbourhood of `focus`: resources up to `depth` links away (0 to
    /// 5), at most `max_resources` of them (1 to 500), nearest first, and the
    /// links between them. Focus refs the viewer can't see are ignored.
    pub async fn context(
        &mut self,
        focus: &[Ref],
        depth: u32,
        max_resources: u32,
    ) -> Result<ResourceContext, Error> {
        if depth > 5 {
            return Err(Error::invalid(format!("depth {depth}: must be 0 to 5")));
        }
        if !(1..=500).contains(&max_resources) {
            return Err(Error::invalid(format!(
                "max_resources {max_resources}: must be 1 to 500"
            )));
        }
        let focus: Vec<&str> = focus.iter().map(Ref::as_str).collect();
        let Json(hood): Json<Value> = sqlx::query_scalar("select api.context($1, $2, $3)")
            .bind(&focus)
            .bind(depth as i32)
            .bind(max_resources as i32)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db)?;

        let picked: Vec<(String, u32)> = hood["resources"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|r| {
                let reference = r["ref"].as_str();
                let depth = r["depth"].as_u64().and_then(|d| u32::try_from(d).ok());
                reference
                    .zip(depth)
                    .map(|(s, d)| (s.to_owned(), d))
                    .ok_or_else(|| Error::Internal(format!("api.context resource: {r}")))
            })
            .collect::<Result<_, _>>()?;
        let refs: Vec<&str> = picked.iter().map(|(r, _)| r.as_str()).collect();

        // Full rows for the picked refs, from the same snapshot.
        let sql = format!("select {RESOURCE_COLUMNS} from api.resource where ref = any($1)");
        let rows: Vec<ResourceRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(&refs)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db)?;
        let mut by_ref: HashMap<String, Resource> = rows
            .into_iter()
            .map(|row| Resource::try_from(row).map(|r| (r.reference.to_string(), r)))
            .collect::<Result<_, _>>()?;
        let resources = picked
            .into_iter()
            .filter_map(|(r, depth)| {
                by_ref
                    .remove(&r)
                    .map(|resource| ContextResource { resource, depth })
            })
            .collect();

        let links = hood["links"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(
                |l| match (l["from"].as_str(), l["link"].as_str(), l["to"].as_str()) {
                    (Some(from), Some(name), Some(to)) => Ok(Link {
                        from: parse_ref(from)?,
                        name: name.to_owned(),
                        to: parse_ref(to)?,
                    }),
                    _ => Err(Error::Internal(format!("api.context link: {l}"))),
                },
            )
            .collect::<Result<_, _>>()?;

        Ok(ResourceContext {
            resources,
            links,
            truncated: hood["truncated"].as_bool().unwrap_or(false),
        })
    }

    /// Ends the transaction.
    pub async fn finish(self) -> Result<(), Error> {
        self.tx.commit().await.map_err(db)
    }
}
