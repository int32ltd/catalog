//! The feeder's two halves: a full scan that lists every stream, and one
//! watch per stream that writes changes as they happen.
//!
//! A cache of the listed objects lets a service's `selects` link be worked
//! out from the workloads in its namespace, and be redone when a workload
//! changes. A fresh process has no cache, so its watches ask for a full
//! scan before they start: a scan of a cluster is a handful of list calls.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use catalog_feeder::{ChangeSet, FeedError, Poll, Poller, Retraction, Run, Scanner};
use serde_json::Value;

use crate::kube::{Error as KubeError, Event, Kube};
use crate::model::{self, STREAMS, Stream};

type Objects = BTreeMap<(String, String), Value>;

/// The listed objects, per stream.
#[derive(Debug, Default)]
struct Cache(HashMap<&'static str, Objects>);

impl Cache {
    fn workloads_in(&self, ns: &str) -> Vec<(&'static Stream, Value)> {
        STREAMS
            .iter()
            .filter(|s| s.workload)
            .flat_map(|s| {
                self.0
                    .get(s.name)
                    .into_iter()
                    .flat_map(|objs| objs.iter())
                    .filter(move |((n, _), _)| n == ns)
                    .map(move |(_, o)| (s, o.clone()))
            })
            .collect()
    }

    fn services_in(&self, ns: &str) -> Vec<Value> {
        self.0
            .get("services")
            .into_iter()
            .flat_map(|objs| objs.iter())
            .filter(|((n, _), _)| n == ns)
            .map(|(_, o)| o.clone())
            .collect()
    }
}

/// One cluster, as the catalog source `kubernetes`.
pub struct KubeSource {
    kube: Kube,
    cluster: String,
    cache: Mutex<Cache>,
    primed: AtomicBool,
    not_served: Mutex<HashSet<&'static str>>,
    /// How long a watch waits for the first event.
    pub watch_wait: Duration,
}

impl std::fmt::Debug for KubeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KubeSource")
            .field("cluster", &self.cluster)
            .finish_non_exhaustive()
    }
}

fn unavailable(e: impl std::fmt::Display) -> FeedError {
    FeedError(tonic::Status::unavailable(format!("kubernetes: {e}")))
}

impl KubeSource {
    /// The cluster behind `kube`, named `cluster` in the catalog.
    pub fn new(kube: Kube, cluster: impl Into<String>) -> Self {
        Self {
            kube,
            cluster: cluster.into(),
            cache: Mutex::new(Cache::default()),
            primed: AtomicBool::new(false),
            not_served: Mutex::new(HashSet::new()),
            watch_wait: Duration::from_secs(50),
        }
    }

    /// One watch per stream, to hand to the runtime as pollers.
    pub fn watches(self: &Arc<Self>) -> Vec<Watch> {
        STREAMS
            .iter()
            .map(|s| Watch {
                source: self.clone(),
                stream: s,
            })
            .collect()
    }

    fn describe(&self, cache: &Cache, stream: &Stream, obj: &Value) -> catalog_feeder::Observation {
        model::describe(&self.cluster, stream, obj, &|ns| cache.workloads_in(ns))
    }

    /// Turns watch events into catalog changes, updating the cache.
    fn apply(&self, stream: &'static Stream, events: Vec<Event>) -> ChangeSet {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut changes = ChangeSet::new();
        let mut touched_ns = HashSet::new();
        for event in events {
            match event {
                Event::Applied(obj) => {
                    let obj = model::trim(obj);
                    let key = model::key(&obj);
                    touched_ns.insert(key.0.clone());
                    cache
                        .0
                        .entry(stream.name)
                        .or_default()
                        .insert(key, obj.clone());
                    changes = changes.observe(self.describe(&cache, stream, &obj));
                }
                Event::Deleted(obj) => {
                    let key = model::key(&obj);
                    touched_ns.insert(key.0.clone());
                    cache.0.entry(stream.name).or_default().remove(&key);
                    changes = changes.retract(
                        Retraction::new(model::reference(&self.cluster, stream, &obj))
                            .reason("deleted in Kubernetes"),
                    );
                }
                Event::Bookmark => {}
            }
        }
        // A workload that came, went or changed its labels may change which
        // services select it.
        if stream.workload {
            let services = model::stream("services").expect("services is a stream");
            for ns in touched_ns {
                for svc in cache.services_in(&ns) {
                    changes = changes.observe(self.describe(&cache, services, &svc));
                }
            }
        }
        changes
    }
}

#[async_trait::async_trait]
impl Scanner for KubeSource {
    async fn scan(&self, run: &mut Run) -> Result<Vec<(String, String)>, FeedError> {
        let version = self.kube.version().await.map_err(unavailable)?;
        run.observe(model::cluster(&self.cluster, &version)).await?;
        let mut fresh = Cache::default();
        let mut cursors = Vec::new();
        let mut not_served = HashSet::new();
        for stream in STREAMS {
            match self.kube.list(stream.path).await {
                Ok((items, rv)) => {
                    let objs = fresh.0.entry(stream.name).or_default();
                    for obj in items {
                        let obj = model::trim(obj);
                        objs.insert(model::key(&obj), obj);
                    }
                    cursors.push((stream.name.to_owned(), rv));
                }
                Err(KubeError::NotServed) => {
                    tracing::info!(stream = stream.name, "not served by this cluster; skipping");
                    not_served.insert(stream.name);
                }
                Err(e) => return Err(unavailable(format!("listing {}: {e}", stream.name))),
            }
        }
        let observations: Vec<_> = STREAMS
            .iter()
            .flat_map(|s| {
                fresh
                    .0
                    .get(s.name)
                    .into_iter()
                    .flat_map(|objs| objs.values())
                    .map(|o| self.describe(&fresh, s, o))
                    .collect::<Vec<_>>()
            })
            .collect();
        for o in observations {
            run.observe(o).await?;
        }
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
        *self.not_served.lock().unwrap_or_else(|e| e.into_inner()) = not_served;
        self.primed.store(true, Ordering::SeqCst);
        Ok(cursors)
    }
}

/// The watch of one stream, as a poller: each poll holds the watch open
/// until changes arrive (or `watch_wait` passes) and returns them with the
/// new position.
#[derive(Debug)]
pub struct Watch {
    source: Arc<KubeSource>,
    stream: &'static Stream,
}

#[async_trait::async_trait]
impl Poller for Watch {
    fn stream(&self) -> &str {
        self.stream.name
    }

    async fn poll(&self, cursor: Option<String>) -> Result<Poll, FeedError> {
        let src = &self.source;
        if !src.primed.load(Ordering::SeqCst) {
            // No cache yet (a fresh process): a scan fills it and sets
            // every stream's position.
            return Ok(Poll::CursorExpired);
        }
        if src
            .not_served
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(self.stream.name)
        {
            tokio::time::sleep(src.watch_wait).await;
            return Ok(Poll::Changes(ChangeSet::new()));
        }
        let Some(rv) = cursor else {
            return Ok(Poll::CursorExpired);
        };
        let watched = src
            .kube
            .watch(
                self.stream.path,
                &rv,
                src.watch_wait,
                Duration::from_secs(1),
                500,
            )
            .await;
        let (events, at) = match watched {
            Ok(x) => x,
            Err(KubeError::Gone) => return Ok(Poll::CursorExpired),
            Err(KubeError::NotServed) => {
                src.not_served
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(self.stream.name);
                return Ok(Poll::Changes(ChangeSet::new()));
            }
            Err(e) => return Err(unavailable(format!("watching {}: {e}", self.stream.name))),
        };
        let changes = src.apply(self.stream, events);
        Ok(Poll::Changes(if at == rv {
            changes
        } else {
            changes.cursor(self.stream.name, at)
        }))
    }
}
