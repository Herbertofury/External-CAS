//! Whole native Sim preparation. Package IO, deformation and atlas assembly stay
//! off the UI thread; a replaced request can never publish into another Sim.
use crate::{library::SourcePin, viewport};
use eframe::egui;
use external_cas_assets::{Catalog, Geometry};
use external_cas_character::{CharacterOptions, MeshVisibility, PartSelection};
use external_cas_scene::{FormSelection, GameInstallScope};
use external_cas_tray::{ProjectDraft, SimAppearance};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub sim_id: u64,
    pub native_sha256: String,
    pub revision: u64,
    pub form: Option<usize>,
    pub outfit_index: Option<usize>,
    pub game_root: PathBuf,
    pub roots: Vec<PathBuf>,
    pub diagnostic_packages: Vec<PathBuf>,
    #[serde(default)]
    pub preview_color: Option<ColorPreview>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ColorPreview {
    pub slot: external_cas_tray::OutfitSlot,
    pub expected: Option<u64>,
    pub value: u64,
}
#[derive(Clone)]
pub struct Request {
    pub identity: Identity,
    pub native: SimAppearance,
    pub household: Option<crate::household_ui::ObservedHousehold>,
    pub expected_pins: Option<Vec<SourcePin>>,
}
impl Request {
    pub fn from_draft(
        draft: &ProjectDraft,
        sim_id: Option<u64>,
        form: Option<usize>,
        outfit_index: Option<usize>,
        game_root: PathBuf,
        roots: Vec<PathBuf>,
        diagnostic_packages: Vec<PathBuf>,
        preview_color: Option<ColorPreview>,
    ) -> Result<Self, String> {
        let mut staged;
        let render_draft = if let Some(preview) = &preview_color {
            staged = draft.clone();
            staged
                .apply_color_shift(
                    draft.revision(),
                    &preview.slot,
                    preview.expected,
                    preview.value,
                    if preview.expected.is_some() {
                        external_cas_tray::MissingColorShiftPolicy::RequireExisting
                    } else {
                        external_cas_tray::MissingColorShiftPolicy::MaterializeNeutralOthers
                    },
                )
                .map_err(|e| e.to_string())?;
            &staged
        } else {
            draft
        };
        let members = render_draft
            .appearance()
            .map_err(|e| e.to_string())?;
        let native = members.iter()
            .find(|sim| sim_id.is_none_or(|id| sim.sim_id == id))
            .cloned()
            .ok_or("Selected Sim is absent from this draft")?;
        // A save stores native SimData, not a Tray household with metadata.
        // Keep that boundary separate rather than inventing Tray identity.
        let household = if render_draft.save_source().is_some() || render_draft.live_source().is_some() || render_draft.snapshot_source().is_some() {
            None
        } else {
            Some(crate::household_ui::ObservedHousehold::from_draft(render_draft, members)?)
        };
        Ok(Self {
            identity: Identity {
                sim_id: native.sim_id,
                native_sha256: native.base.native.sha256.clone(),
                revision: draft.revision(),
                form,
                outfit_index,
                game_root,
                roots,
                diagnostic_packages,
                preview_color,
            },
            native,
            household,
            expected_pins: None,
        })
    }
}
pub(crate) struct Sources {
    game_root: PathBuf,
    roots: Vec<PathBuf>,
    diagnostic_packages: Vec<PathBuf>,
    pub(crate) scope: GameInstallScope,
    pub(crate) catalog: Catalog,
    disk_cache_hit: bool,
    disk_cache_issue: Option<String>,
    publication_path: Option<PathBuf>,
    icons:crate::static_icons::IconCache,
    source_epoch: Option<SourceEpoch>,
    source_epoch_issue: Option<String>,
}
struct SourceEpoch {
    watch: external_cas_assets::source_watch::ChangeEpoch,
    configuration: Vec<(PathBuf,external_cas_assets::source_token::SourceToken)>,
}
fn arm_source_watch(identity:&Identity,cancel:&AtomicBool)->Result<external_cas_assets::source_watch::ChangeEpoch,String>{
    let mut roots=vec![identity.game_root.clone()];roots.extend(identity.roots.clone());roots.extend(identity.diagnostic_packages.clone());
    external_cas_assets::source_watch::ChangeEpoch::arm(&roots,cancel).map_err(|error|error.to_string())
}
fn observe_source_epoch(watch:external_cas_assets::source_watch::ChangeEpoch,scope:&GameInstallScope,cancel:&AtomicBool)->Result<SourceEpoch,String>{
    let mut configuration=Vec::new();let mut seen=std::collections::BTreeSet::new();
    for observation in scope.configs.iter().chain(scope.version_observation.iter()){
        if seen.insert(observation.path.clone()){
            configuration.push((observation.path.clone(),external_cas_assets::source_token::observe(&observation.path,cancel).map_err(|error|error.to_string())?));
        }
    }
    watch.unchanged(cancel).map_err(|error|error.to_string())?;Ok(SourceEpoch{watch,configuration})
}
fn validate_epoch_tokens(sources:&Sources,cancel:&AtomicBool)->Result<(),String>{
    // Eager catalogs have no complete journal-token census. They keep the
    // ordinary full byte/hash path until a persistent generation is loaded.
    if sources.catalog.persisted_revision().is_none(){return Err("Memory source reuse has no authenticated complete package generation".into())}
    let epoch=sources.source_epoch.as_ref().ok_or_else(||sources.source_epoch_issue.clone().unwrap_or_else(||"Source change fence is unavailable".into()))?;
    sources.catalog.validate_cached_sources(cancel).map_err(|error|error.to_string())?;
    external_cas_assets::source_token::validate_all(&epoch.configuration,cancel,|_,_|{}).map_err(|error|error.to_string())?;Ok(())
}
fn validate_source_epoch(sources:&Sources,cancel:&AtomicBool)->Result<(),String>{
    let epoch=sources.source_epoch.as_ref().ok_or("Source change fence unavailable")?;
    epoch.watch.unchanged(cancel).map_err(|error|error.to_string())?;
    validate_epoch_tokens(sources,cancel)?;
    epoch.watch.unchanged(cancel).map_err(|error|error.to_string())?;Ok(())
}
enum EpochQualification {Unavailable,Qualified,Dirty(String)}
fn qualify_source_epoch(sources:&Sources,cancel:&AtomicBool)->Result<EpochQualification,String>{
    let Some(epoch)=&sources.source_epoch else{return Ok(EpochQualification::Unavailable)};
    if let Err(error)=epoch.watch.unchanged(cancel){if cancel.load(Ordering::Relaxed){return Err(error.to_string())}return Ok(EpochQualification::Dirty(error.to_string()))}
    if sources.catalog.persisted_revision().is_none(){external_cas_assets::source_token::validate_all(&epoch.configuration,cancel,|_,_|{}).map_err(|error|error.to_string())?;return Ok(EpochQualification::Unavailable)}
    validate_epoch_tokens(sources,cancel)?;
    if let Err(error)=epoch.watch.unchanged(cancel){if cancel.load(Ordering::Relaxed){return Err(error.to_string())}return Ok(EpochQualification::Dirty(error.to_string()))}Ok(EpochQualification::Qualified)
}
impl Sources {
    /// Exact explicitly authorized CC and diagnostic paths. The private cache
    /// writer also protects scope.root; these paths must not be broadened.
    pub(crate) fn ui_cache_roots(&self)->Vec<PathBuf>{let mut roots=self.roots.clone();roots.extend(self.diagnostic_packages.clone());roots}
    /// UI metadata becomes usable only behind the same complete package,
    /// configuration/version token, membership and writer checks as scenes.
    pub(crate) fn validate_ui_sources(&self,cancel:&AtomicBool)->Result<(),String>{validate_source_epoch(self,cancel)}
    pub(crate) fn room_context_eligible(&self)->bool{self.catalog.persisted_revision().is_some()&&self.source_epoch.is_some()}
    pub(crate) fn validate_room_sources(&self,cancel:&AtomicBool)->Result<(),String>{validate_source_epoch(self,cancel)}
    fn matches(&self, identity: &Identity) -> bool {
        self.game_root == identity.game_root
            && self.roots == identity.roots
            && self.diagnostic_packages == identity.diagnostic_packages
    }
}
impl external_cas_source_ui::StaticImageResolver for Sources {
    fn resolve(&self,instance:u64,cancel:&AtomicBool)->Result<external_cas_source_ui::ResolvedStaticImage,String> {
        crate::static_icons::resolve(&self.scope,&self.catalog,&self.icons,&self.roots,instance,cancel)
    }
}
#[derive(Clone, Default, serde::Serialize)]
pub struct PreparationTimings {
    pub source_cache_reused: bool,
    pub prepared_cache_reused: bool,
    pub prepared_cache_lookup_ms: f64,
    pub prepared_cache_store_ms: f64,
    pub prepared_disk_reused: bool,
    pub prepared_disk_load_ms: f64,
    pub prepared_disk_issue: Option<String>,
    pub source_epoch_reused: bool,
    pub source_epoch_validation_ms: f64,
    pub source_epoch_qualification_ms: f64,
    pub source_epoch_revalidation_ms: f64,
    pub source_epoch_issue: Option<String>,
    pub saved_source_validation_ms: f64,
    pub source_context_ms: f64,
    pub scope_discovery_ms: f64,
    pub package_index_scan_ms: f64,
    pub scope_policy_ms: f64,
    pub assembly_ms: f64,
    /// Wall intervals attributed to the latest native assembly progress stage.
    pub assembly_progress_intervals_ms: std::collections::BTreeMap<&'static str, f64>,
    pub trait_metadata_ms: f64,
    pub body_profile_metadata_ms: f64,
    pub household_ui_ms: f64,
    pub sim_info_ui_ms: f64,
    pub cheat_sheet_ms: f64,
    pub deformation_ms: f64,
    pub reference_atlas_ms: f64,
    pub idle_and_rig_ms: f64,
    pub mesh_and_receipts_ms: f64,
    pub final_source_validation_ms: f64,
    pub final_scope_revalidation_ms: f64,
    pub final_pinned_resources_ms: f64,
    pub worker_total_ms: f64,
}
#[derive(Clone, serde::Serialize)]
pub struct Receipt {
    pub identity: Identity,
    pub packages: usize,
    pub resources: u64,
    pub meshes: usize,
    pub vertices: usize,
    pub triangles: usize,
    pub source_pins: Vec<SourcePin>,
    pub gates: Vec<String>,
    pub atlas_issues: Vec<String>,
    pub deformation_issues: Vec<String>,
    pub native_qualified: bool,
    pub lighting_tuning_instance: Option<u64>,
    pub age: Option<u32>,
    pub species: Option<u32>,
    pub selected_form: Option<SelectedFormSummary>,
    pub traits: crate::trait_metadata::TraitSnapshot,
    pub body_profile: BodyProfileSummary,
    pub household_ui: crate::household_ui::HouseholdSnapshot,
    pub sim_info_ui: crate::sim_info_ui::SimInfoSnapshot,
    pub cheat_sheet: crate::cheat_sheet::CheatSheetSnapshot,
    pub idle_selector_trace: Vec<String>,
    pub idle_issues: Vec<String>,
    pub idle_name: Option<String>,
    pub preparation_timings: PreparationTimings,
    pub preparation_scheduling: PreparationScheduling,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct SelectedFormSummary {
    pub alternate: bool,
    pub occult_form_index: Option<usize>,
    pub occult_type: Option<u32>,
    pub native_alternate_available: Option<bool>,
}
#[derive(Clone, serde::Serialize, Default)]
pub struct BodyProfileSummary {
    pub selected_instance_name: Option<String>,
    pub selected_pin: Option<SourcePin>,
    pub original_bytes: Option<Vec<u8>>,
    pub document: Option<external_cas_room::DataDocument>,
    pub clothing_preference: Option<u32>,
    pub native_physique_weights: Option<[f32; 9]>,
    pub physique_max_weights: Option<[f32; 4]>,
    pub source_pins: Vec<SourcePin>,
    pub issues: Vec<String>,
}
#[derive(Clone, Default, serde::Serialize)]
pub struct PreparationScheduling {
    pub requests_started: u64,
    pub requests_cancelled: u64,
    pub requests_replaced_while_loading: u64,
    pub requests_reusing_sources: u64,
    pub source_contexts_received: u64,
    pub results_received: u64,
    pub current_sources_received_after_ms: Option<f64>,
    pub current_result_received_after_ms: Option<f64>,
}
pub struct PreparedCharacter {
    pub parts: Vec<viewport::MeshPart>,
    pub geometries: Vec<Geometry>,
    pub rig: external_cas_animation::Rig,
    pub idle: Option<external_cas_animation::Clip>,
    pub receipt: Receipt,
    pub elapsed: Duration,
    sources: Arc<Sources>,
    disk_binding: Option<crate::prepared_disk::Binding>,
    disk_candidate: Option<crate::prepared_disk::Candidate>,
    disk_admission: Option<Arc<CachedPrepared>>,
}
enum Message {
    Progress(String),
    Sources(Arc<Sources>),
    Ready(Result<PreparedCharacter, String>),
}
pub struct CharacterState {
    pub loading: bool,
    pub requested: Option<Identity>,
    pub receipt: Option<Receipt>,
    pub status: String,
    receiver: Option<mpsc::Receiver<Message>>,
    cancel: Arc<AtomicBool>,
    cache: Option<Arc<Sources>>,
    scheduling: PreparationScheduling,
    request_started: Option<Instant>,
    prepared_cache: Arc<Mutex<PreparedCache>>,
    publication: Option<crate::source_catalog::Publication>,
    publication_sources: Option<std::sync::Weak<Sources>>,
    publication_repaint: Option<egui::Context>,
    prepared_publication: Option<crate::prepared_disk::Publisher>,
}
impl Default for CharacterState {
    fn default() -> Self {
        Self {
            loading: false,
            requested: None,
            receipt: None,
            status: String::new(),
            receiver: None,
            cancel: Arc::new(AtomicBool::new(false)),
            cache: None,
            scheduling: PreparationScheduling::default(),
            request_started: None,
            prepared_cache: Default::default(),
            publication: None,
            publication_sources: None,
            publication_repaint: None,
            prepared_publication: None,
        }
    }
}
impl CharacterState {
    fn cancel_other_scope_publication(&mut self,identity:Option<&Identity>) {
        let wanted=identity.is_some_and(|identity|self.publication_sources.as_ref().and_then(std::sync::Weak::upgrade)
            .is_some_and(|sources|sources.matches(identity)));
        if !wanted { self.publication=None;self.publication_sources=None; }
    }
    pub(crate) fn source_catalog_status(&self)->Option<crate::source_catalog::Status> {
        let sources=self.cache.as_ref()?;
        Some(crate::source_catalog::Status {
            load_timings_ms: sources.catalog.progress.timings_ms.clone(),
            persisted_hit:sources.disk_cache_hit,
            packages:sources.catalog.packages.len(),
            resources:sources.catalog.progress.resources,
            hydrated_packages:sources.catalog.packages.iter().filter(|p|p.entries.is_hydrated()).count(),
            issue:sources.disk_cache_issue.clone(),
            publication:self.publication.as_ref().map(|job|job.snapshot()),
        })
    }
    pub(crate) fn prepared_disk_status(&self)->Option<crate::prepared_disk::Status>{self.prepared_publication.as_ref()?.snapshot()}
    pub(crate) fn source_ui_scope(&self) -> Option<Arc<Sources>> {
        let identity = self.requested.as_ref()?;
        self.cache.as_ref().filter(|sources| sources.matches(identity)).cloned()
    }
    pub fn stop(&mut self) {
        if self.loading {
            self.scheduling.requests_cancelled += 1;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.receiver = None;
        self.loading = false;
        self.requested = None;
        self.receipt = None;
        self.request_started = None;
    }
    pub fn load(&mut self, request: Request, ctx: &egui::Context) {
        self.cancel_other_scope_publication(Some(&request.identity));
        self.publication_repaint=Some(ctx.clone());
        if self.loading {
            self.scheduling.requests_replaced_while_loading += 1;
        }
        self.stop();
        self.scheduling.requests_started += 1;
        self.scheduling.current_sources_received_after_ms = None;
        self.scheduling.current_result_received_after_ms = None;
        self.request_started = Some(Instant::now());
        self.cancel = Arc::new(AtomicBool::new(false));
        self.requested = Some(request.identity.clone());
        self.loading = true;
        self.status = "Reading this Sim’s native appearance…".into();
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        let cache = self.cache.clone().filter(|old| old.matches(&request.identity));
        if cache.is_some() {
            self.scheduling.requests_reusing_sources += 1;
        }
        let cancel = self.cancel.clone();
        let wake = ctx.clone();
        let spawn_failure = tx.clone();
        let prepared_cache=self.prepared_cache.clone();
        if let Err(error) = std::thread::Builder::new().name("external-cas-character".into()).spawn(move || {
            let mut failed_sources=cache.clone();
            let mut result = prepare_cached(request, cache, &prepared_cache, &cancel, |message| {
                let _ = tx.send(Message::Progress(message));
                wake.request_repaint();
            }, |sources| {
                failed_sources=Some(sources.clone());
                let _ = tx.send(Message::Sources(sources));
                wake.request_repaint();
            });
            if result.is_err() && !cancel.load(Ordering::Relaxed) {
                if let Some(sources)=failed_sources {
                    if let Err(error)=crate::source_catalog::invalidate_failed_cache(&sources,&cancel) {
                        if let Err(message)=&mut result { message.push_str(&format!(" Resource cache recovery: {error}")); }
                    }
                }
            }
            let _ = tx.send(Message::Ready(result));
            wake.request_repaint();
        }) {
            let _ = spawn_failure.send(Message::Ready(Err(format!("Native Sim worker could not start: {error}"))));
            ctx.request_repaint();
        }
    }
    pub fn poll(&mut self) -> Option<Result<PreparedCharacter, String>> {
        loop {
            match self.receiver.as_ref().map(|rx| rx.try_recv()) {
                Some(Ok(Message::Progress(message))) => self.status = message,
                Some(Ok(Message::Sources(sources))) => {
                    self.scheduling.source_contexts_received += 1;
                    self.scheduling.current_sources_received_after_ms = self.request_started.map(|start| start.elapsed().as_secs_f64() * 1000.);
                    self.cache = Some(sources);
                }
                Some(Ok(Message::Ready(mut result))) => {
                    self.loading = false;
                    self.receiver = None;
                    self.scheduling.results_received += 1;
                    self.scheduling.current_result_received_after_ms = self.request_started.map(|start| start.elapsed().as_secs_f64() * 1000.);
                    if let Ok(prepared) = &mut result {
                        self.cache = Some(prepared.sources.clone());
                        prepared.receipt.preparation_scheduling = self.scheduling.clone();
                        if let Some(candidate)=prepared.disk_candidate.take(){
                            if self.prepared_publication.is_none(){if let Some(path)=crate::prepared_disk::path(){self.prepared_publication=Some(crate::prepared_disk::Publisher::start(path,self.publication_repaint.clone()));}}
                            if let Some(publisher)=&self.prepared_publication{publisher.enqueue(candidate);}
                        }
                        // Durable millions-of-row setup starts only after an
                        // accepted usable result. It never delays Sim Ready.
                        if let Some(path)=&prepared.sources.publication_path {
                            let same=self.publication_sources.as_ref().and_then(std::sync::Weak::upgrade)
                                .is_some_and(|previous|Arc::ptr_eq(&previous,&prepared.sources));
                            if !same {
                                self.publication=None;
                                self.publication_sources=Some(Arc::downgrade(&prepared.sources));
                                self.publication=Some(crate::source_catalog::Publication::start(path.clone(),prepared.sources.clone(),self.publication_repaint.clone()));
                            }
                        }
                    } else {
                        // A candidate Sources event may precede an assembly
                        // failure. Never retain a poisoned/stale generation.
                        self.cache=None;
                        let requested=self.requested.clone();
                        self.cancel_other_scope_publication(requested.as_ref());
                    }
                    return Some(result);
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.loading = false;
                    self.receiver = None;
                    self.cache=None;
                    let requested=self.requested.clone();
                    self.cancel_other_scope_publication(requested.as_ref());
                    return Some(Err(
                        "Native Sim worker disconnected before publication".into()
                    ));
                }
                _ => return None,
            }
        }
    }
}
impl Drop for CharacterState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreparedKey { identity: Identity, household_sha256: [u8;32] }
impl PreparedKey {
    fn observe(request:&Request,cancel:&AtomicBool)->Result<Self,String>{
        use sha2::{Digest,Sha256};
        struct HashWriter<'a>{hash:Sha256,cancel:&'a AtomicBool}
        impl std::io::Write for HashWriter<'_>{
            fn write(&mut self,bytes:&[u8])->std::io::Result<usize>{
                // write_all retries Interrupted forever. Cancellation is a
                // terminal write failure, including while a buffer flushes.
                if self.cancel.load(Ordering::Relaxed){return Err(std::io::Error::other("Superseded native Sim preparation"))}
                self.hash.update(bytes);Ok(bytes.len())
            }
            fn flush(&mut self)->std::io::Result<()>{Ok(())}
        }
        let writer=HashWriter{hash:Sha256::new(),cancel};
        let mut writer=std::io::BufWriter::with_capacity(64*1024,writer);
        // Include every observed document byte, metadata field, sibling Sim,
        // and selected appearance. Revisions/selected hashes alone do not
        // distinguish different imported households or preserved unknowns.
        serde_json::to_writer(&mut writer,&(&request.native,&request.household)).map_err(|error|error.to_string())?;
        use std::io::Write;
        writer.flush().map_err(|error|error.to_string())?;
        Ok(Self{identity:request.identity.clone(),household_sha256:writer.into_inner().map_err(|error|error.to_string())?.hash.finalize().into()})
    }
}
struct CachedPrepared { key:PreparedKey, prepared:PreparedCharacter, charged_bytes:usize, epoch_qualified:bool }
#[derive(Default)]
struct PreparedCache { entries:std::collections::VecDeque<Arc<CachedPrepared>>, charged_bytes:usize, hits:u64, misses:u64 }
#[derive(serde::Serialize)]
pub(crate) struct PreparedCacheStatus { entries:usize,charged_bytes:usize,budget_bytes:usize,hits:u64,misses:u64,epoch_qualified_entries:usize }
const PREPARED_CACHE_BYTES:usize=256*1024*1024;
impl PreparedCache {
    fn find(&mut self,key:&PreparedKey,sources:&Arc<Sources>)->Option<Arc<CachedPrepared>>{
        if let Some(index)=self.entries.iter().position(|entry|entry.key==*key&&Arc::ptr_eq(&entry.prepared.sources,sources)){
            let entry=self.entries.remove(index)?;self.entries.push_back(entry.clone());Some(entry)
        }else{self.misses+=1;None}
    }
    fn insert(&mut self,entry:impl Into<Arc<CachedPrepared>>){
        let entry=entry.into();
        if entry.charged_bytes>PREPARED_CACHE_BYTES/2{return}
        while self.entries.len()>=2||self.charged_bytes.saturating_add(entry.charged_bytes)>PREPARED_CACHE_BYTES{
            let Some(old)=self.entries.pop_front()else{break};self.charged_bytes=self.charged_bytes.saturating_sub(old.charged_bytes);
        }
        self.charged_bytes=self.charged_bytes.saturating_add(entry.charged_bytes);self.entries.push_back(entry);
    }
    fn clear(&mut self){self.entries.clear();self.charged_bytes=0;}
}
impl CharacterState {
    pub(crate) fn prepared_cache_status(&self)->Option<PreparedCacheStatus>{
        let cache=self.prepared_cache.try_lock().ok()?;
        Some(PreparedCacheStatus{entries:cache.entries.len(),charged_bytes:cache.charged_bytes,budget_bytes:PREPARED_CACHE_BYTES,hits:cache.hits,misses:cache.misses,epoch_qualified_entries:cache.entries.iter().filter(|entry|entry.epoch_qualified).count()})
    }
}
fn copy_prepared(prepared:&PreparedCharacter)->PreparedCharacter{
    PreparedCharacter{
        parts:prepared.parts.iter().map(|part|viewport::MeshPart{vertices:part.vertices.clone(),indices:part.indices.clone(),rgba:part.rgba.clone(),texture_size:part.texture_size,normal_map:part.normal_map.clone(),ambient_map:part.ambient_map.clone()}).collect(),
        geometries:prepared.geometries.clone(),rig:prepared.rig.clone(),idle:prepared.idle.clone(),receipt:prepared.receipt.clone(),elapsed:prepared.elapsed,sources:prepared.sources.clone(),
        disk_binding:prepared.disk_binding.clone(),disk_candidate:None,disk_admission:None,
    }
}
fn prepared_disk_binding(sources:&Sources,key:&PreparedKey,cancel:&AtomicBool)->Result<Option<crate::prepared_disk::Binding>,String>{
    use sha2::{Digest,Sha256};
    let Some(epoch)=&sources.source_epoch else{return Ok(None)};
    // Both digests describe the original immutable observations. Never relabel
    // a prepared snapshot using newly observed source state at write time.
    if epoch.watch.unchanged(cancel).is_err(){if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}return Ok(None)}
    let Some(catalog)=sources.catalog.authenticated_source_identity_cancellable(cancel).map_err(|error|error.to_string())? else{return Ok(None)};
    let mut digest=Sha256::new();digest.update(b"ExternalCAS prepared sources v1\0");digest.update(catalog);
    digest.update(serde_json::to_vec(&epoch.configuration).map_err(|error|error.to_string())?);
    crate::prepared_disk::Binding::new(key.identity.clone(),key.household_sha256,digest.finalize().into()).map(Some)
}
fn prepared_bytes(prepared:&PreparedCharacter)->Option<usize>{
    use std::mem::size_of;
    let mut bytes=size_of::<CachedPrepared>();
    let mut add=|size:usize|->Option<()>{bytes=bytes.checked_add(size)?;Some(())};
    // Charge shared atlases once PER entry, even when entries share an Arc.
    // Mesh buffers and retained original/decoded GEOM buffers are all counted.
    let mut atlases=std::collections::BTreeSet::new();
    for part in &prepared.parts{add(part.vertices.capacity().checked_mul(size_of::<viewport::Vertex>())?)?;add(part.indices.capacity().checked_mul(4)?)?;if atlases.insert(Arc::as_ptr(&part.rgba)as *const u8 as usize){add(part.rgba.len())?;}}
    for normal in prepared.parts.iter().filter_map(|part| part.normal_map.as_ref()) {
        if atlases.insert(normal.rgba.as_ptr() as usize) { add(normal.rgba.len())?; }
    }
    for ambient in prepared.parts.iter().filter_map(|part| part.ambient_map.as_ref()) {
        if atlases.insert(ambient.rgba.as_ptr() as usize) { add(ambient.rgba.len())?; }
        add(ambient.packed_uv1.capacity().checked_mul(size_of::<[i16; 2]>())?)?;
    }
    for geometry in &prepared.geometries{
        add(size_of::<Geometry>())?;add(geometry.vertices.capacity().checked_mul(size_of::<external_cas_assets::geom::Vertex>())?)?;add(geometry.indices.capacity().checked_mul(4)?)?;add(geometry.original.capacity())?;add(geometry.material.capacity())?;
        for vertex in &geometry.vertices{add(vertex.uvs.capacity().checked_mul(size_of::<[f32;2]>())?)?;}
        for size in [geometry.bone_palette.capacity(),geometry.unparsed_vertex_usages.capacity()]{add(size.checked_mul(4)?)?;}
        add(geometry.references.capacity().checked_mul(size_of::<external_cas_assets::ResourceKey>())?)?;
        if let Some(stitches)=&geometry.uv_stitches{add(stitches.capacity().checked_mul(size_of::<external_cas_assets::geom::UvStitch>())?)?;for stitch in stitches{add(stitch.coordinates.capacity().checked_mul(8)?)?;}}
        if let Some(stitches)=&geometry.seam_stitches{add(stitches.capacity().checked_mul(size_of::<external_cas_assets::geom::SeamStitch>())?)?;}
    }
    add(prepared.rig.original.capacity())?;add(prepared.rig.trailing.capacity())?;add(prepared.rig.bones.capacity().checked_mul(size_of::<external_cas_animation::Bone>())?)?;
    for bone in &prepared.rig.bones{add(bone.name.capacity())?;add(bone.name_bytes.capacity())?;}
    for chain in &prepared.rig.chains{add(size_of::<external_cas_animation::IkChain>())?;add(chain.indices.capacity().checked_mul(4)?)?;}
    if let Some(clip)=&prepared.idle{
        add(clip.original.capacity())?;add(clip.trailing.capacity())?;
        if let Some(metadata)=&clip.metadata{
            add(metadata.name.capacity())?;add(metadata.rig_namespace.capacity())?;add(metadata.namespaces.capacity().checked_mul(size_of::<String>())?)?;for name in &metadata.namespaces{add(name.capacity())?;}
            add(metadata.ik_slots.capacity().checked_mul(size_of::<external_cas_animation::IkSlot>())?)?;for slot in &metadata.ik_slots{add(slot.target_object.capacity())?;add(slot.target_joint.capacity())?;}
            add(metadata.events.capacity().checked_mul(size_of::<external_cas_animation::ClipEvent>())?)?;for event in &metadata.events{add(event.payload.capacity())?;}
        }
        if let Some(codec)=&clip.codec{add(codec.name.capacity())?;add(codec.source_asset_name.capacity())?;add(codec.channels.capacity().checked_mul(size_of::<external_cas_animation::Channel>())?)?;add(codec.palette.capacity().checked_mul(4)?)?;for channel in &codec.channels{add(channel.frames.capacity().checked_mul(size_of::<external_cas_animation::Frame>())?)?;for frame in &channel.frames{add(frame.encoded.capacity())?;if let Some(values)=&frame.values{add(values.capacity().checked_mul(4)?)?;}}}}
    }
    // Conservative allowance for nested retained metadata, strings, JSON,
    // source documents and small rig/clip headers, above measured buffers.
    if let Some(hair) = &prepared.receipt.sim_info_ui.head_hair_source {
        add(hair.original_bytes.len())?;
    }
    add(serde_json::to_vec(&prepared.receipt).ok()?.len().checked_mul(8)?)?;
    Some(bytes)
}
fn revalidate_prepared_membership(sources:&Sources,cancel:&AtomicBool)->Result<(),String>{
    if sources.catalog.persisted_revision().is_some(){return sources.catalog.validate_cached_sources(cancel).map_err(|error|error.to_string())}
    if !sources.catalog.issues.is_empty(){return Err("A source inventory issue prevents prepared Sim reuse".into())}
    let mut expected=if sources.diagnostic_packages.is_empty(){sources.scope.package_paths().into_iter().collect::<std::collections::BTreeSet<_>>()}else{std::collections::BTreeSet::new()};
    let mut pending=sources.roots.clone();if !sources.diagnostic_packages.is_empty(){pending.extend(sources.diagnostic_packages.iter().cloned());}
    let mut seen=std::collections::BTreeSet::new();
    while let Some(path)=pending.pop(){
        if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}
        let path=path.canonicalize().map_err(|error|format!("Prepared Sim inventory changed: {error}"))?;if !seen.insert(path.clone()){continue}
        let metadata=std::fs::metadata(&path).map_err(|error|error.to_string())?;
        if metadata.is_file(){if path.extension().is_some_and(|ext|ext.eq_ignore_ascii_case("package")){expected.insert(path);}continue}
        if !metadata.is_dir(){return Err("Prepared Sim inventory contains a nonregular source".into())}
        for item in std::fs::read_dir(&path).map_err(|error|error.to_string())?{let item=item.map_err(|error|error.to_string())?;if !item.file_type().map_err(|error|error.to_string())?.is_symlink(){pending.push(item.path());}}
    }
    let observed=sources.catalog.packages.iter().map(|package|package.path.clone()).collect::<std::collections::BTreeSet<_>>();
    if expected!=observed{return Err("Prepared Sim package membership changed; draft preserved".into())}Ok(())
}
fn reuse_prepared(request:&Request,entry:&CachedPrepared,cancel:&AtomicBool,mut progress:impl FnMut(String),mut source_ready:impl FnMut(Arc<Sources>))->Result<PreparedCharacter,String>{
    let start=Instant::now();let sources=&entry.prepared.sources;
    progress("Revalidating this Sim’s prepared appearance…".into());
    let policy_start=Instant::now();let policy=sources.scope.prepare(&sources.catalog).map_err(|error|error.to_string())?;
    let choices=std::collections::BTreeMap::new();let options=CharacterOptions::default();
    let mut resolver=external_cas_character::ResourceResolver::new(&sources.catalog,Some(&policy),&choices,options.read_limits,options.max_resource_bytes,cancel);
    let mut candidate_pins=Vec::new();
    for pin in &entry.prepared.receipt.source_pins{
        if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}
        let key=pin.key.parse().map_err(|error:external_cas_assets::Error|error.to_string())?;let resolution=policy.resolve_key(key);
        let provider=if let Some(provider)=resolution.selected{provider}else{
            // The ordinary character resolver also qualifies byte-identical
            // highest-priority ties. Reuse that exact production decision,
            // including fresh reads of every compared provider; no arbitrary
            // tied provider or cached digest is treated as a winner.
            let observation=resolver.get(key);let provider=observation.selected.ok_or_else(||format!("Prepared Sim source {key} unresolved: {}",observation.error.as_deref().unwrap_or("no qualified provider")))?;
            if observation.payload_sha256.as_ref().map(|value|crate::hash_string(value)).as_deref()!=Some(pin.payload_sha256.as_str()){return Err(format!("Prepared Sim source payload changed for {key}; draft preserved"))}
            for candidate in &observation.candidates{if let Some(payload)=&candidate.payload_sha256{pin_provider(&sources.catalog,key,candidate.provider,&crate::hash_string(payload),&mut candidate_pins)?;}}
            provider
        };
        let(index,resource)=sources.catalog.provider(provider).ok_or("Prepared Sim source disappeared")?;
        if resource.key!=key||resource.deleted()||resource.ordinal!=pin.ordinal||!crate::same_provider_path(&index.path,&pin.provider_path)||crate::hash_string(&index.index_sha256)!=pin.index_sha256{return Err(format!("Prepared Sim source winner changed for {key}; draft preserved"))}
    }
    let scope_policy_ms=policy_start.elapsed().as_secs_f64()*1000.;
    let pins_start=Instant::now();
    if let Some(expected)=&request.expected_pins{crate::library::verify_source_pins_in_catalog(expected,&sources.catalog,cancel).map_err(|error|format!("Saved Sim appearance sources changed; draft preserved: {error}"))?;crate::library::verify_expected_source_resolution(expected,&entry.prepared.receipt.source_pins,cancel)?;}
    let saved_source_validation_ms=pins_start.elapsed().as_secs_f64()*1000.;
    source_ready(sources.clone());
    let mut prepared=copy_prepared(&entry.prepared);
    let validation=Instant::now();let scope_start=Instant::now();sources.scope.revalidate().map_err(|error|error.to_string())?;let final_scope_revalidation_ms=scope_start.elapsed().as_secs_f64()*1000.;
    let pins_start=Instant::now();let mut validation_pins=prepared.receipt.source_pins.clone();validation_pins.extend(candidate_pins);crate::library::verify_source_pins_in_catalog(&validation_pins,&sources.catalog,cancel)?;revalidate_prepared_membership(sources,cancel)?;
    // Package membership/configuration can change while payloads are checked.
    sources.scope.revalidate().map_err(|error|error.to_string())?;
    if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}
    let final_pinned_resources_ms=pins_start.elapsed().as_secs_f64()*1000.;
    prepared.receipt.identity=request.identity.clone();prepared.receipt.preparation_scheduling=Default::default();
    prepared.receipt.preparation_timings=PreparationTimings{source_cache_reused:true,prepared_cache_reused:true,saved_source_validation_ms,scope_policy_ms,source_context_ms:scope_policy_ms,final_scope_revalidation_ms,final_pinned_resources_ms,final_source_validation_ms:validation.elapsed().as_secs_f64()*1000.,worker_total_ms:start.elapsed().as_secs_f64()*1000.,..Default::default()};prepared.elapsed=start.elapsed();Ok(prepared)
}
fn reuse_prepared_epoch(request:&Request,entry:&CachedPrepared,cancel:&AtomicBool,mut source_ready:impl FnMut(Arc<Sources>))->Result<Option<PreparedCharacter>,String>{
    if !entry.epoch_qualified{return Ok(None)}
    let start=Instant::now();let sources=&entry.prepared.sources;let Some(epoch)=&sources.source_epoch else{return Ok(None)};
    if let Err(error)=epoch.watch.unchanged(cancel){if cancel.load(Ordering::Relaxed){return Err(error.to_string())}return Ok(None)}
    // Exact immutable-source pins are compared without consulting SQL for new
    // data. The complete package census and short deny-write token leases
    // below authenticate the already verified memory, including tied/lower
    // providers, configurations and version observation. No payload is reread.
    let expected_start=Instant::now();if let Some(expected)=&request.expected_pins{crate::library::verify_expected_source_resolution(expected,&entry.prepared.receipt.source_pins,cancel)?;}let saved_source_validation_ms=expected_start.elapsed().as_secs_f64()*1000.;
    let mut prepared=copy_prepared(&entry.prepared);source_ready(sources.clone());
    let validation=Instant::now();validate_source_epoch(sources,cancel).map_err(|error|format!("Prepared Sim source epoch no longer authenticates its snapshot; draft preserved: {error}"))?;let source_epoch_validation_ms=validation.elapsed().as_secs_f64()*1000.;
    prepared.receipt.identity=request.identity.clone();prepared.receipt.preparation_scheduling=Default::default();prepared.receipt.preparation_timings=PreparationTimings{source_cache_reused:true,prepared_cache_reused:true,source_epoch_reused:true,saved_source_validation_ms,source_epoch_validation_ms,final_source_validation_ms:source_epoch_validation_ms,worker_total_ms:start.elapsed().as_secs_f64()*1000.,..Default::default()};prepared.elapsed=start.elapsed();Ok(Some(prepared))
}
fn reuse_prepared_disk(request:&Request,sources:Arc<Sources>,binding:crate::prepared_disk::Binding,decoded:crate::prepared_disk::Decoded,cancel:&AtomicBool,mut source_ready:impl FnMut(Arc<Sources>))->Result<PreparedCharacter,String>{
    reuse_prepared_disk_with_hook(request,sources,binding,decoded,cancel,&mut source_ready,||{})
}
fn reuse_prepared_disk_with_hook(request:&Request,sources:Arc<Sources>,binding:crate::prepared_disk::Binding,decoded:crate::prepared_disk::Decoded,cancel:&AtomicBool,mut source_ready:impl FnMut(Arc<Sources>),before_validation:impl FnOnce())->Result<PreparedCharacter,String>{
    let start=Instant::now();
    if binding.identity!=request.identity||decoded.receipt.identity!=request.identity{return Err("Stored prepared Sim request identity differs; draft preserved".into())}
    if let Some(expected)=&request.expected_pins{crate::library::verify_expected_source_resolution(expected,&decoded.receipt.source_pins,cancel)?;}
    source_ready(sources.clone());
    let mut prepared=PreparedCharacter{parts:decoded.parts,geometries:decoded.geometry,rig:decoded.rig,idle:decoded.idle,receipt:decoded.receipt,elapsed:start.elapsed(),sources: sources.clone(),disk_binding:Some(binding),disk_candidate:None,disk_admission:None};
    // Build the optional immutable memory copy before the one mandatory fresh
    // validation. Admission only moves its Arc after all race/writer guards.
    let store=Instant::now();let mut admission=None;
    if sources.catalog.issues.is_empty(){if let Some(charged_bytes)=prepared_bytes(&prepared).filter(|bytes|*bytes<=PREPARED_CACHE_BYTES/2){admission=Some(CachedPrepared{key:PreparedKey::observe(request,cancel)?,prepared:copy_prepared(&prepared),charged_bytes,epoch_qualified:false});}}
    let prepared_cache_store_ms=store.elapsed().as_secs_f64()*1000.;
    before_validation();
    let validation=Instant::now();validate_source_epoch(&sources,cancel).map_err(|error|format!("Stored prepared Sim sources no longer authenticate their snapshot; draft preserved: {error}"))?;
    let validation_ms=validation.elapsed().as_secs_f64()*1000.;
    if let Some(mut entry)=admission{entry.epoch_qualified=true;prepared.disk_admission=Some(Arc::new(entry));}
    prepared.receipt.preparation_timings=PreparationTimings{prepared_disk_reused:true,prepared_cache_store_ms,source_epoch_reused:true,source_epoch_validation_ms:validation_ms,final_source_validation_ms:validation_ms,worker_total_ms:start.elapsed().as_secs_f64()*1000.,..Default::default()};
    if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}
    prepared.elapsed=start.elapsed();Ok(prepared)
}
fn revalidate_dirty_epoch_snapshot(request:&Request,entry:&CachedPrepared,cancel:&AtomicBool,progress:impl FnMut(String),source_ready:impl FnMut(Arc<Sources>))->Result<(),String>{
    let _checked=reuse_prepared(request,entry,cancel,progress,source_ready)?;
    if let Some(epoch)=&entry.prepared.sources.source_epoch{external_cas_assets::source_token::validate_all(&epoch.configuration,cancel,|_,_|{}).map_err(|error|error.to_string())?;}Ok(())
}
fn prepare_cached(request:Request,sources:Option<Arc<Sources>>,cache:&Mutex<PreparedCache>,cancel:&AtomicBool,mut progress:impl FnMut(String),mut source_ready:impl FnMut(Arc<Sources>))->Result<PreparedCharacter,String>{
    let start=Instant::now();let key=PreparedKey::observe(&request,cancel)?;let key_ms=start.elapsed().as_secs_f64()*1000.;
    let old=sources.as_ref().and_then(|sources|cache.lock().ok()?.find(&key,sources));
    let guarded_request=old.is_none().then(||request.clone());
    let result=if let Some(entry)=old{(||{let prepared=match reuse_prepared_epoch(&request,&entry,cancel,&mut source_ready)?{Some(prepared)=>prepared,None=>reuse_prepared(&request,&entry,cancel,&mut progress,&mut source_ready)?};if let Ok(mut cache)=cache.lock(){cache.hits+=1}Ok(prepared)})()}
    else{prepare(request,sources,cancel,&mut progress,&mut source_ready)};
    let mut prepared=match result{Ok(prepared)=>prepared,Err(error)=>{if let Ok(mut cache)=cache.lock(){cache.clear()}return Err(error)}};
    prepared.receipt.preparation_timings.prepared_cache_lookup_ms=key_ms;
    if prepared.receipt.preparation_timings.prepared_disk_reused{
        if let Some(entry)=prepared.disk_admission.take(){if !cancel.load(Ordering::Relaxed){if let Ok(mut cache)=cache.lock(){cache.insert(entry)}}}
    }else if !prepared.receipt.preparation_timings.prepared_cache_reused&&prepared.sources.catalog.issues.is_empty()&&!cancel.load(Ordering::Relaxed){
        let store=Instant::now();
        if let Some(charged_bytes)=prepared_bytes(&prepared).filter(|bytes|*bytes<=PREPARED_CACHE_BYTES/2){
            let mut entry=CachedPrepared{key,prepared:copy_prepared(&prepared),charged_bytes,epoch_qualified:false};let qualification=Instant::now();
            match qualify_source_epoch(&prepared.sources,cancel)?{
                EpochQualification::Qualified=>entry.epoch_qualified=true,
                EpochQualification::Unavailable=>{},
                EpochQualification::Dirty(issue)=>{
                    // The optional invalidation fence can observe unrelated
                    // ancestor activity. Authenticate the exact snapshot once
                    // through all ordinary guards before keeping it usable;
                    // actual data/config changes or writer denials still fail.
                    let validation=Instant::now();let guarded=guarded_request.as_ref().ok_or("Cold source revalidation request absent")?;
                    revalidate_dirty_epoch_snapshot(guarded,&entry,cancel,&mut progress,&mut source_ready)?;
                    prepared.receipt.preparation_timings.source_epoch_revalidation_ms=validation.elapsed().as_secs_f64()*1000.;prepared.receipt.preparation_timings.source_epoch_issue=Some(format!("Optional memory reuse disabled after dirty fence; full snapshot revalidation passed: {issue}"));
                }
            }
            prepared.receipt.preparation_timings.source_epoch_qualification_ms=qualification.elapsed().as_secs_f64()*1000.;
            let entry=Arc::new(entry);
            if entry.epoch_qualified&&!prepared.receipt.preparation_timings.prepared_disk_reused{
                if let Some(binding)=prepared.disk_binding.clone(){let snapshot=entry.clone();prepared.disk_candidate=Some(crate::prepared_disk::Candidate::new(binding,move|binding,cancel|crate::prepared_disk::encode(binding,&snapshot.prepared.parts,&snapshot.prepared.geometries,&snapshot.prepared.rig,snapshot.prepared.idle.as_ref(),&snapshot.prepared.receipt,cancel)));}
            }
            if !cancel.load(Ordering::Relaxed){if let Ok(mut cache)=cache.lock(){cache.insert(entry)}}
        }
        prepared.receipt.preparation_timings.prepared_cache_store_ms=store.elapsed().as_secs_f64()*1000.;
    }
    if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}
    prepared.elapsed=start.elapsed();prepared.receipt.preparation_timings.worker_total_ms=start.elapsed().as_secs_f64()*1000.;Ok(prepared)
}

fn prepare(
    request: Request,
    cache: Option<Arc<Sources>>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
    mut source_ready: impl FnMut(Arc<Sources>),
) -> Result<PreparedCharacter, String> {
    let start = Instant::now();
    let key=PreparedKey::observe(&request,cancel)?;
    let identity = request.identity.clone();
    let stage = Instant::now();
    let source_cache_reused = cache.is_some();
    let mut scope_discovery_ms = 0.;
    let mut package_index_scan_ms = 0.;
    let sources = if let Some(cache) = cache {
        // scope.prepare below always revalidates before any cached source use.
        cache
    } else {
        progress("Reading installed resource priorities…".into());
        let watch=arm_source_watch(&identity,cancel);
        if cancel.load(Ordering::Relaxed){return Err("Superseded native Sim preparation".into())}
        let discovery_start = Instant::now();
        let scope = GameInstallScope::discover(&identity.game_root).map_err(|e| e.to_string())?;
        let (source_epoch,source_epoch_issue)=match watch.and_then(|watch|observe_source_epoch(watch,&scope,cancel)){Ok(epoch)=>(Some(epoch),None),Err(issue)=>(None,Some(issue))};
        scope_discovery_ms = discovery_start.elapsed().as_secs_f64() * 1000.;
        let mut roots = if identity.diagnostic_packages.is_empty() {
            scope.package_paths()
        } else {
            identity.diagnostic_packages.clone()
        };
        roots.extend(identity.roots.iter().cloned());
        let index_start = Instant::now();
        let loaded = crate::source_catalog::load(&roots,crate::storage::worker_catalog(),cancel,&mut progress)?;
        package_index_scan_ms = index_start.elapsed().as_secs_f64() * 1000.;
        Arc::new(Sources {
            game_root: identity.game_root.clone(),
            roots: identity.roots.clone(),
            diagnostic_packages: identity.diagnostic_packages.clone(),
            scope,
            catalog:loaded.catalog,
            disk_cache_hit:loaded.cache_hit,
            disk_cache_issue:loaded.cache_issue,
            publication_path:loaded.publication_path,
            icons:Default::default(),
            source_epoch,
            source_epoch_issue,
        })
    };
    let context_before_disk_ms=stage.elapsed().as_secs_f64()*1000.;let disk_stage=Instant::now();let mut prepared_disk_issue=None;
    let disk_binding=match prepared_disk_binding(&sources,&key,cancel){Ok(binding)=>binding,Err(error)=>{if cancel.load(Ordering::Relaxed){return Err(error)}prepared_disk_issue=Some(error);None}};
    if let (Some(binding),Some(path))=(&disk_binding,crate::prepared_disk::path()){
        progress("Checking this Sim’s private prepared scene…".into());
        match crate::prepared_disk::load(&path,binding,cancel){
            Ok(Some(decoded))=>{
                let disk_load_ms=disk_stage.elapsed().as_secs_f64()*1000.;
                let mut prepared=reuse_prepared_disk(&request,sources,binding.clone(),decoded,cancel,&mut source_ready)?;
                let timing=&mut prepared.receipt.preparation_timings;timing.source_cache_reused=source_cache_reused;timing.prepared_disk_load_ms=disk_load_ms;timing.source_context_ms=context_before_disk_ms;timing.scope_discovery_ms=scope_discovery_ms;timing.package_index_scan_ms=package_index_scan_ms;timing.worker_total_ms=start.elapsed().as_secs_f64()*1000.;prepared.elapsed=start.elapsed();
                return Ok(prepared);
            },
            Ok(None)=>{},
            Err(error)=>{if cancel.load(Ordering::Relaxed){return Err(error)}prepared_disk_issue=Some(format!("Private prepared scene skipped; rebuilding from installed sources: {error}"));},
        }
    }
    let prepared_disk_load_ms=disk_stage.elapsed().as_secs_f64()*1000.;
    let policy_start = Instant::now();
    let policy = sources
        .scope
        .prepare(&sources.catalog)
        .map_err(|e| e.to_string())?;
    let scope_policy_ms = policy_start.elapsed().as_secs_f64() * 1000.;
    let options = CharacterOptions {
        scene: external_cas_scene::SceneOptions {
            form: identity.form.map(FormSelection::OccultIndex).unwrap_or(
                if identity.outfit_index.is_some() {
                    FormSelection::Base
                } else {
                    FormSelection::Current
                },
            ),
            outfit_index: identity.outfit_index,
            ..Default::default()
        },
        ..Default::default()
    };
    let source_context_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    // Reopened source pins are checked before assembling or publishing a Sim.
    // The just-scanned indexes already describe the selected source scope; each
    // reader still freshly checks index bytes, locators, payloads and file stamps.
    if let Some(expected) = &request.expected_pins {
        crate::library::verify_source_pins_in_catalog(expected, &sources.catalog, cancel)
            .map_err(|e|format!("Saved Sim appearance sources changed; draft preserved. Select View full Sim explicitly to inspect current installed sources. {e}"))?;
    }
    let saved_source_validation_ms = stage.elapsed().as_secs_f64() * 1000.;
    if cancel.load(Ordering::Relaxed) {
        return Err("Native Sim preparation cancelled".into());
    }
    // Publish only immutable, scope-validated sources. The UI may preload its
    // original assets while native assembly continues; no character is ready yet.
    source_ready(sources.clone());
    let stage = Instant::now();
    let stage_name = |stage| match stage {
        external_cas_character::Stage::Scene => "scene",
        external_cas_character::Stage::Parts => "parts",
        external_cas_character::Stage::Meshes => "meshes",
        external_cas_character::Stage::Materials => "materials",
        external_cas_character::Stage::Tuning => "tuning",
        external_cas_character::Stage::Morphs => "morphs",
        external_cas_character::Stage::Finalize => "finalize",
    };
    let mut assembly_progress_intervals_ms = std::collections::BTreeMap::new();
    let mut assembly_stage = "scene";
    let mut assembly_interval = Instant::now();
    let plan = external_cas_character::assemble_character_with_progress(
        &request.native,
        &sources.catalog,
        Some(&policy),
        &options,
        cancel,
        |p| {
            let next_stage = stage_name(p.stage);
            if next_stage != assembly_stage {
                *assembly_progress_intervals_ms.entry(assembly_stage).or_insert(0.) += assembly_interval.elapsed().as_secs_f64() * 1000.;
                assembly_stage = next_stage;
                assembly_interval = Instant::now();
            }
            progress(p.detail);
        },
    )
    .map_err(|e| e.to_string())?;
    *assembly_progress_intervals_ms.entry(assembly_stage).or_insert(0.) += assembly_interval.elapsed().as_secs_f64() * 1000.;
    let assembly_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let (native_traits, trait_view_issue) = match plan.native.native_traits() {
        Ok(observed) => (observed, None),
        Err(issue) => (None, Some(format!("Native persisted trait view failed: {issue}"))),
    };
    let mut traits = crate::trait_metadata::classify_scoped(
        native_traits.as_ref().map(|tracker| tracker.ids.as_slice()),
        &sources.catalog, &policy, cancel,
    )?;
    if let Some(issue) = trait_view_issue { traits.issues.push(issue); }
    let trait_metadata_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let household_ui = if let Some(household) = &request.household {
        crate::household_ui::build(household, &sources.catalog, &policy, Some((&plan.native, &traits)), cancel)?
    } else { crate::household_ui::HouseholdSnapshot::unobserved() };
    let household_ui_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let body_profile = resolve_body_profile(&plan, &sources.catalog, &policy,
        native_traits.as_ref().map(|tracker| tracker.ids.as_slice()), cancel)?;
    let body_profile_metadata_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let sim_info_ui = crate::sim_info_ui::build(&plan, &traits, &household_ui, &body_profile, &sources.catalog, &policy, cancel)?;
    let sim_info_ui_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let cheat_sheet = crate::cheat_sheet::build(&sources.catalog, &policy, cancel)?;
    let cheat_sheet_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let deformation = external_cas_character::build_reference_deformation(
        &plan,
        &Default::default(),
        cancel,
        |p| progress(p.detail),
    )
    .map_err(|e| e.to_string())?;
    let deformation_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let atlas = external_cas_material::character_atlas::build_reference_atlas(
        &plan,
        &sources.catalog,
        Some(&policy),
        cancel,
        &mut progress,
    )?;
    let reference_atlas_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    progress("Resolving the installed CAS stand/idle state machine…".into());
    let idle = external_cas_character::resolve_cas_stand_idle(
        &plan,
        &sources.catalog,
        Some(&policy),
        cancel,
    );
    let mut rig = external_cas_animation::Rig::parse(
        plan.scene
            .rig_payload
            .as_deref()
            .ok_or("Actual native rig is unresolved")?,
    )
    .map_err(|e| e.to_string())?;
    if let Some(adjusted) = &deformation.rig {
        if rig.bones.len() != adjusted.bones.len() {
            return Err("Deformed rig topology differs from the original rig".into());
        }
        for (bone, native) in rig.bones.iter_mut().zip(&adjusted.bones) {
            if bone.hash != native.hash || bone.parent_index != native.parent_index {
                return Err("Deformed rig identity changed".into());
            }
            bone.position = native.position;
            bone.orientation = native.orientation;
            bone.scale = native.scale;
        }
    }
    let idle_and_rig_ms = stage.elapsed().as_secs_f64() * 1000.;
    let stage = Instant::now();
    let mut parts = Vec::new();
    let mut geometries = Vec::new();
    let mut source_pins = Vec::new();
    let mut normal_planes = std::collections::BTreeMap::new();
    let mut normal_budget = 64 * 1024 * 1024;
    let mut gates = plan
        .gates
        .iter()
        .map(|g| format!("{:?}: {}: {}", g.code, g.source, g.detail))
        .collect::<Vec<_>>();
    let ambient = external_cas_material::native_globals::resolve_native_ambient(
        &plan, &sources.catalog, Some(&policy), cancel,
    ).and_then(|input| {
        let source = input.image.source.clone();
        let raw = source.bytes.as_deref().ok_or("Installed ambient texture payload absent")?;
        let plane = external_cas_material::texture::decode_dst5_mip_chain(raw, 2 * 1024 * 1024)?;
        Ok((source, plane.size, plane.levels, Arc::<[u8]>::from(plane.rgba)))
    });
    if let Err(issue) = &ambient {
        gates.push(format!("Installed CAS ambient preview: {issue}"));
    }
    let shared_rgba: Arc<[u8]> = atlas.image.rgba.into();
    for (pi, part) in plan.parts.iter().enumerate() {
        if let Some(source) = &part.source {
            pin(source, &mut source_pins)?;
        }
        if matches!(
            part.reference_selection,
            PartSelection::ExcludedByReference { .. }
        ) {
            continue;
        }
        for (mi, mesh) in part.meshes.iter().enumerate() {
            pin(&mesh.source, &mut source_pins)?;
            if matches!(mesh.visibility, MeshVisibility::HiddenByRegion { .. }) {
                continue;
            }
            let geometry = mesh
                .morphed_rest
                .as_ref()
                .or_else(|| {
                    deformation
                        .meshes
                        .iter()
                        .find(|m| m.part_index == pi && m.mesh_index == mi)
                        .map(|m| &m.geometry)
                })
                .or(mesh.native_rest.as_ref());
            let Some(geometry) = geometry else {
                gates.push(format!("Mesh {} cannot be rendered", mesh.key));
                continue;
            };
            if cancel.load(Ordering::Relaxed) {
                return Err("Superseded native Sim preparation".into());
            }
            let normal_map = (|| -> Result<Option<viewport::PreviewNormal>, String> {
                use external_cas_material::geom_material::{decode_preview_normal, preview_normal_binding};
                let (Some(native_geom), Some(casp)) = (&mesh.native_rest, &part.casp) else {
                    return Ok(None);
                };
                let Some(binding) = preview_normal_binding(native_geom, casp, plan.native.extended_species)? else {
                    return Ok(None);
                };
                if geometry.vertices.iter().any(|vertex| vertex.tangent.is_none_or(|t| !t.into_iter().all(f32::is_finite))) {
                    return Err("GEOM tangent stream incomplete".into());
                }
                let source = part.materials.iter()
                    .find(|material| material.role == "normal" && material.declared_key == binding.key)
                    .and_then(|material| material.selected.as_ref())
                    .filter(|source| source.key == binding.key)
                    .ok_or("Declared full-TGI normal map unresolved")?;
                let plane = normal_planes.entry(binding.key).or_insert_with(|| {
                    decode_preview_normal(source.clone(), normal_budget, cancel).map(|pixels| {
                        normal_budget -= pixels.rgba.len() as u64;
                        ([pixels.width, pixels.height], Arc::<[u8]>::from(pixels.rgba))
                    })
                });
                let (size, rgba) = plane.as_ref().map_err(Clone::clone)?;
                let normal = viewport::PreviewNormal {
                    size: *size, rgba: rgba.clone(), uv_transform: binding.uv_transform, scale: binding.scale,
                };
                normal.validate(8192)?;
                pin(source, &mut source_pins)?;
                Ok(Some(normal))
            })().unwrap_or_else(|issue| {
                gates.push(format!("Mesh {} normal preview: {issue}", mesh.key));
                None
            });
            let ambient_map = ambient.as_ref().ok().and_then(|(_, size, levels, rgba)| {
                use external_cas_material::shader::{SIMSKIN_CAS, cas_family_alias_for_source};
                if cas_family_alias_for_source(geometry.shader) != Some(SIMSKIN_CAS) {
                    return None;
                }
                let packed = geometry.vertices.iter().map(|vertex| {
                    let uv = vertex.uvs.get(1).copied().ok_or("Authored GEOM UV1 absent")?;
                    external_cas_assets::gpu_vertex::pack_initial_uv(uv, 1).map_err(|error| error.to_string())
                }).collect::<Result<Vec<_>, String>>();
                match packed {
                    Ok(packed_uv1) => Some(viewport::PreviewAmbient {
                        size: *size, levels: *levels, rgba: rgba.clone(), packed_uv1,
                    }),
                    Err(issue) => {
                        gates.push(format!("Mesh {} ambient UV1: {issue}", mesh.key));
                        None
                    }
                }
            });
            // Identity skinning is replaced on the UI thread by the original
            // GEOM palette hashes through bind_scene, before any rendered frame.
            parts.push(viewport::MeshPart {
                vertices: geometry
                    .vertices
                    .iter()
                    .map(|v| viewport::Vertex {
                        position: v.position,
                        normal: v.normal,
                        uv: v.uv,
                        joints: [0; 4],
                        weights: [1., 0., 0., 0.],
                        tangent: v.tangent.filter(|t| t.iter().all(|x| x.is_finite())).unwrap_or_default(),
                    })
                    .collect(),
                indices: geometry.indices.clone(),
                rgba: shared_rgba.clone(),
                texture_size: [atlas.image.width, atlas.image.height],
                normal_map,
                ambient_map,
            });
            geometries.push((**geometry).clone());
        }
    }
    if parts.iter().any(|part| part.ambient_map.is_some())
        && let Ok((source, _, _, _)) = &ambient
    {
        pin(source, &mut source_pins)?;
    }
    for source in &atlas.source_pins {
        pin(source, &mut source_pins)?;
    }
    for source in &plan.tuning {
        pin(&source.source, &mut source_pins)?;
    }
    if let Ok(idle) = &idle {
        pin(&idle.asm_source, &mut source_pins)?;
        pin(&idle.source, &mut source_pins)?;
        if let Some(source) = &idle.declared_rig_source {
            pin(source, &mut source_pins)?;
        }
    }
    if let Some(morph) = &plan.morph {
        for resource in morph
            .link_resources
            .iter()
            .chain(morph.operations.iter().map(|op| &op.resource))
        {
            if let Some((provider, raw)) = resource.selected.zip(resource.raw.as_ref()) {
                pin_provider(
                    &sources.catalog,
                    resource.key,
                    provider,
                    &external_cas_tray::sha256(raw),
                    &mut source_pins,
                )?;
            }
        }
    }
    if let Some((provider, raw)) = plan
        .scene
        .rig
        .as_ref()
        .and_then(|r| r.selected.as_ref())
        .zip(plan.scene.rig_payload.as_ref())
    {
        pin_provider(
            &sources.catalog,
            provider.key,
            provider.provider,
            &external_cas_tray::sha256(raw),
            &mut source_pins,
        )?;
    }
    if parts.is_empty() {
        return Err("This Sim has no resolved renderable native geometry".into());
    }
    let mesh_and_receipts_ms = stage.elapsed().as_secs_f64() * 1000.;
    for pin in traits.resources.iter().map(|resource| &resource.pin).chain(body_profile.source_pins.iter()).chain(household_ui.source_pins.iter()).chain(sim_info_ui.source_pins.iter()).chain(cheat_sheet.source_pins.iter()) {
        if let Some(previous) = source_pins.iter().find(|p| p.key == pin.key && p.provider_path == pin.provider_path && p.ordinal == pin.ordinal) {
            if previous.index_sha256 != pin.index_sha256 || previous.payload_sha256 != pin.payload_sha256 {
                return Err(format!("Trait metadata source changed during Sim preparation: {}", pin.key));
            }
        } else {
            source_pins.push(pin.clone());
        }
    }
    let stage = Instant::now();
    sources.scope.revalidate().map_err(|e| e.to_string())?;
    let final_scope_revalidation_ms = stage.elapsed().as_secs_f64() * 1000.;
    let pins_start = Instant::now();
    crate::library::verify_source_pins_in_catalog(&source_pins, &sources.catalog, cancel)?;
    if let Some(expected) = &request.expected_pins {
        crate::library::verify_expected_source_resolution(expected, &source_pins, cancel)?;
    }
    sources.catalog.validate_cached_sources(cancel).map_err(|error| error.to_string())?;
    let final_pinned_resources_ms = pins_start.elapsed().as_secs_f64() * 1000.;
    let final_source_validation_ms = stage.elapsed().as_secs_f64() * 1000.;
    let selected_form = match &plan.scene.resolved_form {
        Some(FormSelection::Base) => Some(SelectedFormSummary {
            alternate: false,
            occult_form_index: None,
            occult_type: plan.native.base.occult_type,
            native_alternate_available: plan.native.occult_form_available,
        }),
        Some(FormSelection::OccultIndex(index)) => plan.native.occult_forms.get(*index).map(|form| SelectedFormSummary {
            alternate: true,
            occult_form_index: Some(*index),
            occult_type: form.occult_type,
            native_alternate_available: plan.native.occult_form_available,
        }),
        // "Current" is an unresolved request, never an asserted selected form.
        Some(FormSelection::Current) | None => None,
    };
    let receipt = Receipt {
        identity,
        packages: sources.catalog.packages.len(),
        resources: sources.catalog.progress.resources,
        meshes: parts.len(),
        vertices: geometries.iter().map(|g| g.vertices.len()).sum(),
        triangles: geometries.iter().map(|g| g.indices.len() / 3).sum(),
        source_pins,
        gates,
        atlas_issues: atlas.issues,
        deformation_issues: deformation.issues,
        native_qualified: false,
        lighting_tuning_instance: plan
            .scene
            .tone
            .as_ref()
            .and_then(|p| p.parsed.as_ref())
            .and_then(|t| t.tuning_instance),
        age: plan.native.age,
        species: plan.native.extended_species,
        selected_form,
        traits,
        body_profile,
        household_ui,
        sim_info_ui,
        cheat_sheet,
        idle_selector_trace: idle
            .as_ref()
            .map(|i| i.selector_trace.clone())
            .unwrap_or_default(),
        idle_issues: idle
            .as_ref()
            .map(|i| i.issues.clone())
            .unwrap_or_else(|e| vec![e.clone()]),
        idle_name: idle.as_ref().ok().map(|i| i.clip.name().to_owned()),
        preparation_timings: PreparationTimings {
            source_cache_reused,
            prepared_cache_reused: false,
            prepared_cache_lookup_ms: 0.,
            prepared_cache_store_ms: 0.,
            prepared_disk_reused: false,
            prepared_disk_load_ms,
            prepared_disk_issue,
            source_epoch_reused: false,
            source_epoch_validation_ms: 0.,
            source_epoch_qualification_ms: 0.,
            source_epoch_revalidation_ms: 0.,
            source_epoch_issue: None,
            saved_source_validation_ms,
            source_context_ms,
            scope_discovery_ms,
            package_index_scan_ms,
            scope_policy_ms,
            assembly_ms,
            assembly_progress_intervals_ms,
            trait_metadata_ms,
            body_profile_metadata_ms,
            household_ui_ms,
            sim_info_ui_ms,
            cheat_sheet_ms,
            deformation_ms,
            reference_atlas_ms,
            idle_and_rig_ms,
            mesh_and_receipts_ms,
            final_source_validation_ms,
            final_scope_revalidation_ms,
            final_pinned_resources_ms,
            worker_total_ms: start.elapsed().as_secs_f64() * 1000.,
        },
        preparation_scheduling: PreparationScheduling::default(),
    };
    Ok(PreparedCharacter {
        parts,
        geometries,
        rig,
        idle: idle.ok().map(|i| i.clip),
        receipt,
        elapsed: start.elapsed(),
        sources,
        disk_binding,
        disk_candidate:None,
        disk_admission:None,
    })
}
fn resolve_body_profile<'a>(
    plan: &external_cas_character::CharacterPlan, catalog: &'a Catalog,
    policy: &external_cas_scene::ScopePolicy<'a>, native_traits: Option<&[u64]>, cancel: &AtomicBool,
) -> Result<BodyProfileSummary, String> {
    let mut summary = BodyProfileSummary::default();
    if !policy.coverage.unindexed_paths.is_empty() || policy.coverage.unqualified_config_directives != 0 {
        summary.issues.push("Configured game source inventory is incomplete or contains unqualified directives; selected body profile withheld".into());
        return Ok(summary);
    }
    let resolution = match external_cas_material::native_physique_source::resolve_native_physique_texture_plan(plan, catalog, Some(policy), cancel) {
        Ok(resolution) => resolution,
        Err(error) => {
            if cancel.load(Ordering::Relaxed) { return Err(error); }
            summary.issues.push(error);
            return Ok(summary);
        }
    };
    for source in &resolution.source_pins { pin(source, &mut summary.source_pins)?; }
    summary.issues = resolution.issues;
    if let Some(selected) = resolution.selected {
        summary.native_physique_weights = Some(selected.weights.original_weights);
        summary.physique_max_weights = Some(selected.tuning.max_weights);
        let tuning = selected.tuning;
        let mut selected_pins = Vec::new();
        pin(&tuning.source, &mut selected_pins)?;
        let [selected_pin] = selected_pins.as_slice() else {
            summary.issues.push("Selected body profile has no unique source pin".into());
            return Ok(summary);
        };
        summary.selected_pin = Some(selected_pin.clone());
        summary.original_bytes = tuning.source.bytes.as_ref().map(|bytes| bytes.to_vec());
        summary.document = Some(tuning.document.as_ref().clone());
        summary.selected_instance_name = Some(tuning.instance_name.clone());
        let source_pin = external_cas_fidelity::installed::SourcePin {
            key: tuning.source.key, provider_path: selected_pin.provider_path.clone(), ordinal: selected_pin.ordinal,
            index_sha256: selected_pin.index_sha256.clone(), payload_sha256: selected_pin.payload_sha256.clone(),
        };
        let age_gender = plan.native.age.zip(plan.native.gender).map(|(age, gender)| age | gender);
        match external_cas_source_ui::static_data::ClothingPreferencePolicy::from_selected_document(
            &tuning.document, &tuning.instance_name, source_pin,
        ).and_then(|policy| policy.evaluate(age_gender, native_traits)) {
            Ok(preference) => summary.clothing_preference = Some(preference),
            Err(error) => summary.issues.push(error),
        }
    }
    Ok(summary)
}
fn pin_provider(
    catalog: &Catalog,
    key: external_cas_assets::ResourceKey,
    provider: external_cas_assets::scan::Provider,
    payload: &str,
    pins: &mut Vec<SourcePin>,
) -> Result<(), String> {
    let (package, entry) = catalog
        .provider(provider)
        .ok_or("Selected source provider no longer exists")?;
    if entry.key != key {
        return Err("Selected source key changed".into());
    }
    let pin = SourcePin {
        key: key.to_string(),
        provider_path: package.path.clone(),
        ordinal: u32::try_from(provider.entry_index).map_err(|e| e.to_string())?,
        index_sha256: crate::hash_string(&package.index_sha256),
        payload_sha256: payload.into(),
    };
    if !pins.iter().any(|p| {
        p.key == pin.key && p.provider_path == pin.provider_path && p.ordinal == pin.ordinal
    }) {
        pins.push(pin);
    }
    Ok(())
}
fn pin(
    source: &external_cas_character::ResourceObservation,
    pins: &mut Vec<SourcePin>,
) -> Result<(), String> {
    let Some(selected) = source.selected else {
        return Ok(());
    };
    let provider = source
        .candidates
        .iter()
        .find(|p| p.provider == selected)
        .ok_or("Selected source receipt absent")?;
    let Some(payload) = source.payload_sha256 else {
        return Ok(());
    };
    let pin = SourcePin {
        key: source.key.to_string(),
        provider_path: provider.package_path.clone(),
        ordinal: u32::try_from(selected.entry_index).map_err(|e| e.to_string())?,
        index_sha256: crate::hash_string(&provider.index_sha256),
        payload_sha256: crate::hash_string(&payload),
    };
    if !pins.iter().any(|p| {
        p.key == pin.key && p.provider_path == pin.provider_path && p.ordinal == pin.ordinal
    }) {
        pins.push(pin);
    }
    Ok(())
}
#[cfg(test)]
mod source_publication_tests {
    use super::*;

    #[test]
    #[ignore = "requires explicit private real-app receipt and project fixture"]
    fn changed_reopened_sources_never_publish_to_ui() {
        let receipt = std::env::var_os("EXTERNAL_CAS_TEST_SOURCE_RECEIPT").expect("select a private receipt");
        let project = std::env::var_os("EXTERNAL_CAS_TEST_PROJECT").expect("select a disposable private project");
        let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
        let identity: Identity = serde_json::from_value(receipt["native_character"]["identity"].clone()).unwrap();
        let mut pins: Vec<SourcePin> = serde_json::from_value(receipt["native_character"]["source_pins"].clone()).unwrap();
        assert!(!pins.is_empty());
        let project = external_cas_tray::reopen_project(std::path::Path::new(&project)).unwrap();
        let draft = ProjectDraft::from_project(&project).unwrap();
        let native = draft.appearance().unwrap().into_iter().find(|sim| sim.sim_id == identity.sim_id).unwrap();
        pins[0].payload_sha256 = "00".repeat(32);
        let request = Request { identity, native, household: None, expected_pins: Some(pins) };
        let mut published = false;
        let result = prepare(request, None, &AtomicBool::new(false), |_| {}, |_| published = true);
        let error = match result {
            Ok(_) => panic!("changed saved source fingerprint was accepted"),
            Err(error) => error,
        };
        assert!(error.contains("Saved Sim appearance sources changed; draft preserved"), "{error}");
        assert!(!published, "a changed restored source scope must not reach the UI worker");
    }
}

#[cfg(test)]
mod prepared_cache_tests {
    use super::*;
    fn own_native(id:u64)->SimAppearance{
        serde_json::from_value(serde_json::json!({"sim_index":0,"sim_id":id,"base":{"outfits":[],"native":{"bytes":[8,7],"sha256":external_cas_tray::sha256(&[8,7]),"fields":[]}},"occult_forms":[]})).unwrap()
    }
    fn request()->Request{
        let native=own_native(7);let household=crate::household_ui::ObservedHousehold{
            summary:external_cas_tray::HouseholdSummary{version:1,account_id:9,family_id:Some(11),family_name:"Own fixture".into(),last_played_sim_id:None,sims:vec![],payload_range:0..0,suffix_range:0..0,embedded_images:None,warnings:vec![]},
            members:vec![native.clone(),own_native(8)],metadata:vec![],household_filename:"own.householdbinary".into(),raw_documents:vec![crate::household_ui::RawDocument{filename:"own.raw".into(),sha256:external_cas_tray::sha256(&[1,2,3]),bytes:vec![1,2,3]}],
        };
        Request{identity:Identity{sim_id:7,native_sha256:native.base.native.sha256.clone(),revision:0,form:None,outfit_index:Some(0),game_root:"own.source".into(),roots:vec![],diagnostic_packages:vec![],preview_color:None},native,household:Some(household),expected_pins:None}
    }
    fn own_package(payload:&[u8])->Vec<u8>{
        let mut bytes=vec![0;96];bytes[..4].copy_from_slice(b"DBPF");bytes[4..8].copy_from_slice(&2u32.to_le_bytes());bytes[8..12].copy_from_slice(&1u32.to_le_bytes());bytes[36..40].copy_from_slice(&1u32.to_le_bytes());bytes.extend(payload);let at=bytes.len()as u32;let mut index=vec![];
        for word in [0,0x00b2d882,0,0,7,96,0x80000000|payload.len()as u32,payload.len()as u32]{index.extend(word.to_le_bytes());}index.extend(0u16.to_le_bytes());index.extend(1u16.to_le_bytes());bytes[44..48].copy_from_slice(&(index.len()as u32).to_le_bytes());bytes[64..68].copy_from_slice(&at.to_le_bytes());bytes.extend(index);bytes
    }
    fn fixture()->(Request,PreparedCharacter,PathBuf){
        let unique=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();fixture_at(std::env::temp_dir().join(format!("external-cas-prepared-cache-{}-{unique}",std::process::id())))
    }
    fn fixture_at(root:PathBuf)->(Request,PreparedCharacter,PathBuf){
        let client=root.join("Data/Client");let simulation=root.join("Data/Simulation");let cc=root.join("CC");std::fs::create_dir_all(&client).unwrap();std::fs::create_dir_all(&simulation).unwrap();std::fs::create_dir_all(&cc).unwrap();std::fs::write(client.join("Resource.cfg"),"Priority 100\nPackedFile Base.package\n").unwrap();std::fs::write(simulation.join("Resource.cfg"),"").unwrap();let source=client.join("Base.package");std::fs::write(&source,own_package(b"own payload A")).unwrap();
        let scope=GameInstallScope::discover(&root).unwrap();let mut roots=scope.package_paths();roots.push(cc.clone());let cancel=AtomicBool::new(false);let catalog=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap();let key=external_cas_assets::ResourceKey::new(0x00b2d882,0,7);let policy=scope.prepare(&catalog).unwrap();let provider=policy.resolve_key(key).selected.unwrap();let(index,entry)=catalog.provider(provider).unwrap();let payload=index.read_resource(entry,Default::default()).unwrap();let pin=SourcePin{key:key.to_string(),provider_path:index.path.clone(),ordinal:entry.ordinal,index_sha256:crate::hash_string(&index.index_sha256),payload_sha256:external_cas_tray::sha256(&payload)};drop(policy);
        let mut request=request();request.identity.game_root=root.clone();request.identity.roots=vec![cc.clone()];let sources=Arc::new(Sources{game_root:root,roots:vec![cc],diagnostic_packages:vec![],scope,catalog,icons:Default::default(),disk_cache_hit:false,disk_cache_issue:None,publication_path:None,source_epoch:None,source_epoch_issue:None});
        let receipt=Receipt{identity:request.identity.clone(),packages:1,resources:1,meshes:0,vertices:0,triangles:0,source_pins:vec![pin],gates:vec![],atlas_issues:vec![],deformation_issues:vec![],native_qualified:false,lighting_tuning_instance:None,age:None,species:None,selected_form:None,
            traits:crate::trait_metadata::TraitSnapshot{native_ids:None,rows:vec![],resources:vec![],projection:None,issues:vec![]},body_profile:Default::default(),household_ui:crate::household_ui::HouseholdSnapshot::unobserved(),sim_info_ui:crate::sim_info_ui::SimInfoSnapshot{sim_id:7,native_sha256:request.identity.native_sha256.clone(),additional_fields:BTreeMap::new(),additional_fields_json:serde_json::json!({}),trait_records:BTreeMap::new(),trait_records_json:serde_json::json!({}),source_pins:vec![],supporting_resources:vec![],selected_skin_swatch:None,head_hair_source:None,issues:vec![],unqualified_fields:vec![]},cheat_sheet:Default::default(),idle_selector_trace:vec![],idle_issues:vec![],idle_name:None,preparation_timings:Default::default(),preparation_scheduling:Default::default()};
        let rig=external_cas_animation::Rig{version:3,minor_version:1,bones:vec![],chains:vec![],trailing:vec![],original:vec![],sha256:[0;32],limitations:vec![]};(request,PreparedCharacter{parts:vec![],geometries:vec![],rig,idle:None,receipt,elapsed:Duration::ZERO,sources,disk_binding:None,disk_candidate:None,disk_admission:None},source)
    }
    use std::collections::BTreeMap;
    #[test]
    fn household_cache_identity_includes_siblings_unknown_document_bytes_and_exact_selection(){
        let original=request();let cancel=AtomicBool::new(false);let key=PreparedKey::observe(&original,&cancel).unwrap();assert_eq!(key,PreparedKey::observe(&original.clone(),&cancel).unwrap());
        let mut sibling=original.clone();sibling.household.as_mut().unwrap().members[1].base.native.bytes.push(99);assert_eq!(sibling.identity,original.identity);assert_ne!(key,PreparedKey::observe(&sibling,&cancel).unwrap());
        let mut unknown=original.clone();unknown.household.as_mut().unwrap().raw_documents[0].bytes.push(99);assert_ne!(key,PreparedKey::observe(&unknown,&cancel).unwrap());
        let mut metadata=original.clone();metadata.household.as_mut().unwrap().summary.family_name.push('x');assert_ne!(key,PreparedKey::observe(&metadata,&cancel).unwrap());
        let mut outfit=original.clone();outfit.identity.outfit_index=Some(1);assert_ne!(key,PreparedKey::observe(&outfit,&cancel).unwrap());
        assert!(PreparedKey::observe(&original,&AtomicBool::new(true)).is_err());
        let state=CharacterState::default();let _held=state.prepared_cache.lock().unwrap();assert!(state.prepared_cache_status().is_none());
    }
    #[test]
    fn prepared_reuse_revalidates_payloads_expected_pins_and_new_package_membership(){
        let(request,prepared,source)=fixture();let key=PreparedKey::observe(&request,&AtomicBool::new(false)).unwrap();let entry=CachedPrepared{key:key.clone(),charged_bytes:prepared_bytes(&prepared).unwrap(),prepared,epoch_qualified:false};let native_before=request.native.base.native.bytes.clone();let mut published=false;
        let same=reuse_prepared(&request,&entry,&AtomicBool::new(false),|_|{},|_|published=true).unwrap();assert!(published&&same.receipt.preparation_timings.prepared_cache_reused);assert_eq!(serde_json::to_value(&same.receipt.source_pins).unwrap(),serde_json::to_value(&entry.prepared.receipt.source_pins).unwrap());
        let mut stale=request.clone();let mut pins=entry.prepared.receipt.source_pins.clone();pins[0].payload_sha256="00".repeat(32);stale.expected_pins=Some(pins);let mut early=false;assert!(reuse_prepared(&stale,&entry,&AtomicBool::new(false),|_|{},|_|early=true).is_err());assert!(!early);
        let metadata=std::fs::metadata(&source).unwrap();let stamp=metadata.modified().unwrap();std::fs::write(&source,own_package(b"own payload B")).unwrap();std::fs::File::options().write(true).open(&source).unwrap().set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();
        let cache=Mutex::new(PreparedCache::default());let sources=entry.prepared.sources.clone();cache.lock().unwrap().insert(entry);assert!(prepare_cached(request.clone(),Some(sources),&cache,&AtomicBool::new(false),|_|{},|_|{}).is_err());assert!(cache.lock().unwrap().entries.is_empty());assert_eq!(request.native.base.native.bytes,native_before);
        let(request,prepared,_)=fixture();let entry=CachedPrepared{key:PreparedKey::observe(&request,&AtomicBool::new(false)).unwrap(),charged_bytes:1,prepared,epoch_qualified:false};std::fs::write(request.identity.roots[0].join("New.package"),own_package(b"new independently observed source")).unwrap();assert!(reuse_prepared(&request,&entry,&AtomicBool::new(false),|_|{},|_|{}).is_err());assert_eq!(request.native.base.native.bytes,native_before);
    }
    #[test]
    fn bounded_cache_counts_shared_atlas_once_and_evicts_by_bytes_and_lru(){
        let(request,mut prepared,_)=fixture();let base=prepared_bytes(&prepared).unwrap();let pixels:Arc<[u8]>=vec![0;1024*1024].into();for _ in 0..2{prepared.parts.push(viewport::MeshPart{vertices:vec![],indices:vec![],rgba:pixels.clone(),texture_size:[512,512],normal_map:None,ambient_map:None});}assert_eq!(prepared_bytes(&prepared).unwrap()-base,1024*1024);
        let mut cache=PreparedCache::default();let sources=prepared.sources.clone();let key=PreparedKey::observe(&request,&AtomicBool::new(false)).unwrap();let entry=|id:u64,bytes:usize|{let mut key=key.clone();key.identity.sim_id=id;CachedPrepared{key,prepared:copy_prepared(&prepared),charged_bytes:bytes,epoch_qualified:false}};
        cache.insert(entry(1,PREPARED_CACHE_BYTES/2));cache.insert(entry(2,PREPARED_CACHE_BYTES/2));let mut one=key.clone();one.identity.sim_id=1;assert!(cache.find(&one,&sources).is_some());cache.insert(entry(3,PREPARED_CACHE_BYTES/2));assert_eq!(cache.entries.len(),2);assert_eq!(cache.charged_bytes,PREPARED_CACHE_BYTES);assert_eq!(cache.entries[0].key.identity.sim_id,1);assert_eq!(cache.entries[1].key.identity.sim_id,3);cache.insert(entry(4,PREPARED_CACHE_BYTES/2+1));assert_eq!(cache.entries.len(),2);
    }
    #[test]
    fn byte_identical_priority_ties_reuse_only_after_fresh_comparison_and_late_peer_guard(){
        let(request,mut prepared,base)=fixture();let client=base.parent().unwrap();std::fs::write(client.join("Peer.package"),own_package(b"own payload A")).unwrap();std::fs::write(client.join("Resource.cfg"),"Priority 100\nPackedFile *.package\n").unwrap();
        let cancel=AtomicBool::new(false);let scope=GameInstallScope::discover(&request.identity.game_root).unwrap();let mut roots=scope.package_paths();roots.extend(request.identity.roots.clone());let catalog=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap();let policy=scope.prepare(&catalog).unwrap();let key=external_cas_assets::ResourceKey::new(0x00b2d882,0,7);let resolution=policy.resolve_key(key);assert_eq!(resolution.state,external_cas_scene::EffectiveState::TiedHighestPriority);assert!(resolution.selected.is_none());
        let choices=BTreeMap::new();let mut resolver=external_cas_character::ResourceResolver::new(&catalog,Some(&policy),&choices,Default::default(),1024*1024,&cancel);let observation=resolver.get(key);assert!(observation.error.is_none());let selected=observation.selected.unwrap();let peer=resolution.candidates.iter().find(|candidate|candidate.provider!=selected).unwrap().package_path.clone().unwrap();let mut pins=vec![];pin(&observation,&mut pins).unwrap();drop(resolver);drop(policy);
        prepared.receipt.source_pins=pins;prepared.sources=Arc::new(Sources{game_root:request.identity.game_root.clone(),roots:request.identity.roots.clone(),diagnostic_packages:vec![],scope,catalog,icons:Default::default(),disk_cache_hit:false,disk_cache_issue:None,publication_path:None,source_epoch:None,source_epoch_issue:None});let entry=CachedPrepared{key:PreparedKey::observe(&request,&cancel).unwrap(),charged_bytes:1,prepared,epoch_qualified:false};
        let same=reuse_prepared(&request,&entry,&cancel,|_|{},|_|{}).unwrap();assert!(same.receipt.preparation_timings.prepared_cache_reused);
        let stamp=std::fs::metadata(&peer).unwrap().modified().unwrap();let mut compared=false;let result=reuse_prepared(&request,&entry,&cancel,|_|{},|_|{compared=true;std::fs::write(&peer,own_package(b"own payload B")).unwrap();std::fs::File::options().write(true).open(&peer).unwrap().set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();});assert!(compared&&result.is_err(),"a peer changed after identical-byte resolution must not reach Ready");
    }
    #[cfg(windows)]
    fn epoch_fixture(case:&str)->(Request,CachedPrepared){
        let selected=std::env::var_os("EXTERNAL_CAS_TEST_OWN_EPOCH_ROOT").expect("select own disposable NTFS fixture root");let unique=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();let root=PathBuf::from(selected).join(format!("{case}-{unique}"));let(request,mut prepared,base)=fixture_at(root.join("game"));let client=base.parent().unwrap();
        for name in ["Lower.package","Higher.package"]{std::fs::write(client.join(name),own_package(b"own payload A")).unwrap();}std::fs::write(client.join("Resource.cfg"),"Priority 10\nPackedFile Lower.package\nPriority 100\nPackedFile Base.package\nPriority 200\nPackedFile Higher.package\nPriority 300\nPackedFile New*.package\n").unwrap();let bin=request.identity.game_root.join("Game/Bin");std::fs::create_dir_all(&bin).unwrap();std::fs::write(bin.join("Default.ini"),"[Version]\ngameversion=1.2.3.4\n").unwrap();
        let cancel=AtomicBool::new(false);let scope=GameInstallScope::discover(&request.identity.game_root).unwrap();let mut roots=scope.package_paths();roots.extend(request.identity.roots.clone());let catalog=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap();let db=root.join("catalog/cache.sqlite3");let mut cache=external_cas_catalog_cache::CatalogCache::open(&db).unwrap();cache.publish_resource_catalog(&catalog,&cancel,|_|{}).unwrap();let catalog=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        let policy=scope.prepare(&catalog).unwrap();let key=external_cas_assets::ResourceKey::new(0x00b2d882,0,7);let provider=policy.resolve_key(key).selected.unwrap();let(index,entry)=catalog.provider(provider).unwrap();let payload=index.read_resource(entry,Default::default()).unwrap();prepared.receipt.source_pins=vec![SourcePin{key:key.to_string(),provider_path:index.path.clone(),ordinal:entry.ordinal,index_sha256:crate::hash_string(&index.index_sha256),payload_sha256:external_cas_tray::sha256(&payload)}];drop(policy);
        let watch=arm_source_watch(&request.identity,&cancel).unwrap();let source_epoch=observe_source_epoch(watch,&scope,&cancel).unwrap();prepared.sources=Arc::new(Sources{game_root:request.identity.game_root.clone(),roots:request.identity.roots.clone(),diagnostic_packages:vec![],scope,catalog,icons:Default::default(),disk_cache_hit:true,disk_cache_issue:None,publication_path:None,source_epoch:Some(source_epoch),source_epoch_issue:None});
        let mut entry=CachedPrepared{key:PreparedKey::observe(&request,&cancel).unwrap(),charged_bytes:1,prepared,epoch_qualified:false};entry.prepared=reuse_prepared(&request,&entry,&cancel,|_|{},|_|{}).unwrap();entry.epoch_qualified=matches!(qualify_source_epoch(&entry.prepared.sources,&cancel).unwrap(),EpochQualification::Qualified);assert!(entry.epoch_qualified);(request,entry)
    }
    #[cfg(windows)]
    fn disk_fixture(case:&str)->(Request,Arc<Sources>,crate::prepared_disk::Binding,PathBuf){
        let(request,mut entry)=epoch_fixture(case);let cancel=AtomicBool::new(false);
        let mut raw=Vec::new();for v in [3u32,1,1]{raw.extend(v.to_le_bytes())}for v in [0f32,0.,0.,0.,0.,0.,1.,1.,1.,1.]{raw.extend(v.to_bits().to_le_bytes())}raw.extend(4u32.to_le_bytes());raw.extend(b"bone");raw.extend(0i32.to_le_bytes());raw.extend((-1i32).to_le_bytes());raw.extend(7u32.to_le_bytes());raw.extend(0x23u32.to_le_bytes());raw.extend(0u32.to_le_bytes());raw.extend([0xaa,0xbb]);entry.prepared.rig=external_cas_animation::Rig::parse(&raw).unwrap();
        let binding=prepared_disk_binding(&entry.prepared.sources,&entry.key,&cancel).unwrap().unwrap();let raw=crate::prepared_disk::encode(&binding,&entry.prepared.parts,&entry.prepared.geometries,&entry.prepared.rig,None,&entry.prepared.receipt,&cancel).unwrap();
        let unique=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();let path=std::env::temp_dir().join(format!("external-cas-prepared-epoch-{}-{unique}",std::process::id())).join("scene.sqlite3");crate::prepared_disk::put(&path,&binding,&raw,&cancel).unwrap();(request,entry.prepared.sources,binding,path)
    }
    #[test]
    #[cfg(windows)]
    #[ignore="requires explicit own disposable NTFS epoch root and isolated --test-threads=1"]
    fn authenticated_disk_scene_refuses_writers_changed_providers_and_post_decode_mutation(){
        use std::io::{Read,Write,Seek};let cancel=AtomicBool::new(false);
        let(request,old,binding,path)=disk_fixture("disk-relaunch");let native_before=request.native.base.native.bytes.clone();let watch=arm_source_watch(&request.identity,&cancel).unwrap();let scope=GameInstallScope::discover(&request.identity.game_root).unwrap();let mut roots=scope.package_paths();roots.extend(request.identity.roots.clone());let db=request.identity.game_root.parent().unwrap().join("catalog/cache.sqlite3");let cache=external_cas_catalog_cache::CatalogCache::open(&db).unwrap();let catalog=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();let source_epoch=observe_source_epoch(watch,&scope,&cancel).unwrap();let fresh=Arc::new(Sources{game_root:request.identity.game_root.clone(),roots:request.identity.roots.clone(),diagnostic_packages:vec![],scope,catalog,icons:Default::default(),disk_cache_hit:true,disk_cache_issue:None,publication_path:None,source_epoch:Some(source_epoch),source_epoch_issue:None});assert!(!Arc::ptr_eq(&old,&fresh));let next=prepared_disk_binding(&fresh,&PreparedKey::observe(&request,&cancel).unwrap(),&cancel).unwrap().unwrap();assert_eq!(binding,next);drop(old);
        let decoded=crate::prepared_disk::load(&path,&next,&cancel).unwrap().unwrap();let expected=decoded.receipt.source_pins.clone();let mut same=request.clone();same.expected_pins=Some(expected.clone());let ready=reuse_prepared_disk(&same,fresh,next,decoded,&cancel,|_|{}).unwrap();assert!(ready.receipt.preparation_timings.prepared_disk_reused&&ready.receipt.preparation_timings.source_epoch_reused);assert_eq!(serde_json::to_value(expected).unwrap(),serde_json::to_value(&ready.receipt.source_pins).unwrap());assert_eq!(request.native.base.native.bytes,native_before);assert_eq!(ready.rig.trailing,vec![0xaa,0xbb]);
        for name in ["Data/Client/Higher.package","Data/Client/Base.package","Data/Client/Lower.package","Data/Client/Resource.cfg","Game/Bin/Default.ini"]{
            let(request,sources,binding,path)=disk_fixture("disk-pending-writer");let decoded=crate::prepared_disk::load(&path,&binding,&cancel).unwrap().unwrap();let source=request.identity.game_root.join(name);let stamp=std::fs::metadata(&source).unwrap().modified().unwrap();let mut writer=std::fs::File::options().read(true).write(true).open(&source).unwrap();let mut byte=[0];writer.read_exact(&mut byte).unwrap();writer.rewind().unwrap();writer.write_all(&[byte[0]^1]).unwrap();writer.set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();assert!(reuse_prepared_disk(&request,sources,binding,decoded,&cancel,|_|{}).is_err(),"disk scene accepted pending writer {name}");drop(writer);
        }
        for kind in ["new-provider","config","payload","version","post-decode","post-clone"]{
            let(request,sources,binding,path)=disk_fixture(kind);let decoded=crate::prepared_disk::load(&path,&binding,&cancel).unwrap().unwrap();let client=request.identity.game_root.join("Data/Client");
            let mutate=||{if kind=="new-provider"{std::fs::write(client.join("NewOverride.package"),own_package(b"new higher provider")).unwrap();}else{let target=match kind{"config"=>client.join("Resource.cfg"),"version"=>request.identity.game_root.join("Game/Bin/Default.ini"),_=>client.join("Higher.package")};let stamp=std::fs::metadata(&target).unwrap().modified().unwrap();let mut raw=std::fs::read(&target).unwrap();raw[0]^=1;std::fs::write(&target,raw).unwrap();std::fs::File::options().write(true).open(&target).unwrap().set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();}};
            let result=if kind=="post-clone"{reuse_prepared_disk_with_hook(&request,sources,binding,decoded,&cancel,|_|{},mutate)}else if kind=="post-decode"{reuse_prepared_disk(&request,sources,binding,decoded,&cancel,|_|mutate())}else{mutate();reuse_prepared_disk(&request,sources,binding,decoded,&cancel,|_|{})};assert!(result.is_err(),"changed {kind} became disk Ready");
        }
    }
    #[test]
    #[cfg(windows)]
    #[ignore="requires explicit own disposable NTFS epoch root and isolated --test-threads=1"]
    fn authenticated_memory_epoch_refuses_pending_writers_changes_and_post_clone_mutations(){
        use std::io::{Read,Write,Seek};let cancel=AtomicBool::new(false);let(request,entry)=epoch_fixture("unchanged");let result=reuse_prepared_epoch(&request,&entry,&cancel,|_|{}).unwrap().unwrap();assert!(result.receipt.preparation_timings.source_epoch_reused);assert_eq!(serde_json::to_value(&result.receipt.source_pins).unwrap(),serde_json::to_value(&entry.prepared.receipt.source_pins).unwrap());
        for name in ["Data/Client/Higher.package","Data/Client/Base.package","Data/Client/Lower.package","Data/Client/Resource.cfg","Game/Bin/Default.ini"]{
            let(request,entry)=epoch_fixture("pending-writer");let path=request.identity.game_root.join(name);let stamp=std::fs::metadata(&path).unwrap().modified().unwrap();let mut writer=std::fs::File::options().read(true).write(true).open(&path).unwrap();let mut byte=[0];writer.read_exact(&mut byte).unwrap();writer.rewind().unwrap();writer.write_all(&[byte[0]^1]).unwrap();writer.set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();
            assert!(validate_epoch_tokens(&entry.prepared.sources,&cancel).is_err(),"an existing unflushed writer must refuse snapshot reuse: {name}");assert!(!matches!(reuse_prepared_epoch(&request,&entry,&cancel,|_|{}),Ok(Some(_))),"pending writer became editable Ready: {name}");drop(writer);
        }
        for kind in ["new-provider","config","payload","version","reparse","post-clone"]{
            let(request,entry)=epoch_fixture(kind);let client=request.identity.game_root.join("Data/Client");
            if kind=="post-clone"{
                let mut touched=false;let result=reuse_prepared_epoch(&request,&entry,&cancel,|_|{touched=true;let path=client.join("Higher.package");let stamp=std::fs::metadata(&path).unwrap().modified().unwrap();std::fs::write(&path,own_package(b"own payload B")).unwrap();std::fs::File::options().write(true).open(&path).unwrap().set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();});assert!(touched&&result.is_err());continue
            }
            if kind=="reparse"{
                use std::os::windows::process::CommandExt;
                // Both targets are new own-fixture paths. Preserve the whole
                // original directory; no deletion or installed path is used.
                let root=request.identity.game_root.canonicalize().unwrap();assert!(client.canonicalize().unwrap().starts_with(&root));let preserved=client.with_file_name("Client-preserved");assert!(preserved.parent().unwrap().canonicalize().unwrap().starts_with(&root));std::fs::rename(&client,&preserved).unwrap();
                let result=std::process::Command::new("cmd").args(["/d","/c","mklink","/J"]).arg(&client).arg(&preserved).creation_flags(0x0800_0000).output().unwrap();assert!(result.status.success(),"own-fixture junction creation failed: {}",String::from_utf8_lossy(&result.stderr));
            }
            else if kind=="new-provider"{std::fs::write(client.join("NewOverride.package"),own_package(b"new higher provider")).unwrap();}
            else{let path=match kind{"config"=>client.join("Resource.cfg"),"version"=>request.identity.game_root.join("Game/Bin/Default.ini"),_=>client.join("Higher.package")};let stamp=std::fs::metadata(&path).unwrap().modified().unwrap();let mut raw=std::fs::read(&path).unwrap();raw[0]^=1;std::fs::write(&path,raw).unwrap();std::fs::File::options().write(true).open(&path).unwrap().set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();}
            assert!(!matches!(reuse_prepared_epoch(&request,&entry,&cancel,|_|{}),Ok(Some(_))),"changed {kind} became editable Ready");
        }
        let(request,entry)=epoch_fixture("irrelevant-event");std::fs::write(request.identity.game_root.join("unrelated-own.log"),b"own fixture event unrelated to source formats").unwrap();
        for _ in 0..100{if entry.prepared.sources.source_epoch.as_ref().unwrap().watch.unchanged(&cancel).is_err(){break}std::thread::sleep(Duration::from_millis(1));}
        assert!(matches!(qualify_source_epoch(&entry.prepared.sources,&cancel).unwrap(),EpochQualification::Dirty(_)));revalidate_dirty_epoch_snapshot(&request,&entry,&cancel,|_|{},|_|{}).unwrap();
        let cfg=request.identity.game_root.join("Data/Client/Resource.cfg");let writer=std::fs::File::options().write(true).open(cfg).unwrap();assert!(revalidate_dirty_epoch_snapshot(&request,&entry,&cancel,|_|{},|_|{}).is_err());drop(writer);
    }
}
