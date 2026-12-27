// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent resource discovery for the actual native character pipeline.
//! First setup remains a background scan; durable locator publication starts
//! only after a usable Sim has been prepared and never delays that result.
use crate::character_view::Sources;
use external_cas_assets::Catalog;
use external_cas_catalog_cache::CatalogCache;
use std::{path::PathBuf, sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}}, time::{Duration,Instant}};

pub(crate) struct Loaded {
    pub catalog: Catalog,
    pub cache_hit: bool,
    pub publication_path: Option<PathBuf>,
    pub cache_issue: Option<String>,
}

pub(crate) fn load(roots:&[PathBuf],path:Option<PathBuf>,cancel:&AtomicBool,mut progress:impl FnMut(String))->Result<Loaded,String> {
    let load_start=Instant::now();
    if cancel.load(Ordering::Relaxed) { return Err("Resource discovery cancelled".into()); }
    let mut issue=None;
    let mut publication_path=None;
    if let Some(path)=path {
        progress("Validating saved resource discovery…".into());
        let open_start=Instant::now();
        match CatalogCache::open(&path) {
            Ok(cache)=> {
                let open_ms=open_start.elapsed().as_secs_f64()*1000.;
                let mut last=Instant::now();
                match cache.try_load_resource_catalog(roots,cancel,|p| {
                    if last.elapsed()>=Duration::from_millis(100) {
                        let stage=if p.phase=="source_tokens" {"Validating installed sources"} else {"Reading saved resource inventory"};
                        progress(format!("{stage} · {} packages · {} resources",p.packages,p.resources));
                        last=Instant::now();
                    }
                }) {
                    Ok(Some(mut catalog))=>{
                        catalog.progress.timings_ms.insert("catalog_db_open",open_ms);
                        catalog.progress.timings_ms.insert("source_catalog_load_total",load_start.elapsed().as_secs_f64()*1000.);
                        return Ok(Loaded {catalog,cache_hit:true,publication_path:None,cache_issue:None});
                    },
                    Ok(None)=>publication_path=Some(path),
                    Err(external_cas_catalog_cache::Error::Cancelled)=>return Err("Native Sim preparation cancelled".into()),
                    // One safe fallback. A denied/unsupported cache query is
                    // not immediately retried by the background publisher.
                    Err(error)=>issue=Some(error.to_string()),
                }
            }
            Err(error)=>issue=Some(error.to_string()),
        }
    }
    if let Some(error)=&issue { progress(format!("Resource cache unavailable; reading current installed sources · {error}")); }
    let mut last=Instant::now();
    let catalog=Catalog::scan_roots(roots,cancel,|p| {
        if last.elapsed()>=Duration::from_millis(100) {
            progress(format!("Indexing Sim sources · {} packages · {} resources",p.packages,p.resources));
            last=Instant::now();
        }
    }).map_err(|error|error.to_string())?;
    Ok(Loaded {catalog,cache_hit:false,publication_path,cache_issue:issue})
}

#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize)]
#[serde(rename_all="snake_case")]
pub(crate) enum Phase { Building, Ready, Cancelled, Failed }
#[derive(Clone,Debug,serde::Serialize)]
pub(crate) struct PublicationSnapshot {
    pub phase: Phase,
    pub packages: usize,
    pub total_packages: usize,
    pub resources: u64,
    pub total_resources: u64,
    pub elapsed_ms: f64,
    pub issue: Option<String>,
}
#[derive(Clone,Debug,serde::Serialize)]
pub(crate) struct Status {
    pub load_timings_ms: std::collections::BTreeMap<&'static str,f64>,
    pub persisted_hit: bool,
    pub packages: usize,
    pub resources: u64,
    pub hydrated_packages: usize,
    pub issue: Option<String>,
    pub publication: Option<PublicationSnapshot>,
}
pub(crate) struct Publication {
    cancel: Arc<AtomicBool>,
    snapshot: Arc<Mutex<PublicationSnapshot>>,
}
/// Run on the preparation worker's failed-result path. A genuine sticky cache
/// fault should cause one fresh scan next time, rather than poison all retries.
/// Existing rows and the user's source files remain untouched.
pub(crate) fn invalidate_failed_cache(sources:&Sources,cancel:&AtomicBool)->Result<(),String> {
    if sources.catalog.cached_error().is_none() { return Ok(()); }
    let Some(revision)=sources.catalog.persisted_revision() else { return Ok(()); };
    if let Some(path)=crate::storage::worker_catalog() {
        let mut cache=CatalogCache::open(path).map_err(|error|error.to_string())?;
        cache.invalidate_resource_catalog(revision,cancel).map_err(|error|error.to_string())?;
    }
    Ok(())
}
impl Publication {
    /// Call after Ready; the caller retains this guard for the app lifetime.
    /// Dropping it requests cancellation without blocking the UI on a join.
    pub fn start(path:PathBuf,sources:Arc<Sources>,repaint:Option<eframe::egui::Context>)->Self {
        let cancel=Arc::new(AtomicBool::new(false));
        let snapshot=Arc::new(Mutex::new(PublicationSnapshot {
            phase:Phase::Building,packages:0,total_packages:sources.catalog.packages.len(),resources:0,
            total_resources:sources.catalog.progress.resources,elapsed_ms:0.,issue:None,
        }));
        let worker_cancel=cancel.clone();let worker_snapshot=snapshot.clone();let worker_path=path.clone();
        let spawned=std::thread::Builder::new().name("resource-discovery-cache".into()).spawn(move || {
            let start=Instant::now();
            let mut last_repaint=Instant::now();
            let result=(||->Result<(),String>{
                sources.scope.revalidate().map_err(|e|e.to_string())?;
                if worker_cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
                let mut cache=CatalogCache::open(&worker_path).map_err(|e|e.to_string())?;
                cache.publish_resource_catalog(&sources.catalog,&worker_cancel,|progress| {
                    if let Ok(mut state)=worker_snapshot.lock() {
                        state.packages=progress.packages;state.resources=progress.resources;state.elapsed_ms=start.elapsed().as_secs_f64()*1000.;
                    }
                    if last_repaint.elapsed()>=Duration::from_millis(100) {
                        if let Some(context)=&repaint { context.request_repaint(); }
                        last_repaint=Instant::now();
                    }
                }).map_err(|e|e.to_string())?;
                sources.scope.revalidate().map_err(|e|e.to_string())?;
                Ok(())
            })();
            if let Ok(mut state)=worker_snapshot.lock() {
                state.elapsed_ms=start.elapsed().as_secs_f64()*1000.;
                match result {
                    Ok(())=>state.phase=Phase::Ready,
                    Err(_) if worker_cancel.load(Ordering::Relaxed)=>state.phase=Phase::Cancelled,
                    Err(error)=>{state.phase=Phase::Failed;state.issue=Some(error);}
                }
            }
            if let Some(context)=&repaint { context.request_repaint(); }
        });
        if let Err(error)=spawned { if let Ok(mut state)=snapshot.lock() { state.phase=Phase::Failed;state.issue=Some(error.to_string()); } }
        Self {cancel,snapshot}
    }
    pub fn snapshot(&self)->PublicationSnapshot {
        self.snapshot.lock().unwrap_or_else(|poisoned|poisoned.into_inner()).clone()
    }
}
impl Drop for Publication {
    fn drop(&mut self) { self.cancel.store(true,Ordering::Relaxed); }
}
