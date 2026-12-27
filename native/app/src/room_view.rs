//! Actual installed CAS room, loaded on a worker and uploaded by the viewport.
use crate::viewport::{RoomPart, RoomVertex, Viewport};
use eframe::egui;
use external_cas_room::{GeometryProjection, RoomRequest, RoomScene};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};
enum Message {
    Progress(String),
    Ready(Result<PreparedRoom, String>),
}
struct PreparedRoom {
    scene: Arc<RoomScene>,
    tuning: Option<Arc<external_cas_room::CasTuningScene>>,
    disk_binding:Option<crate::room_disk::Binding>,
    parts: Vec<RoomPart>,
    notes: Vec<String>,
    timings: RoomTimings,
}
#[derive(Clone, Default, serde::Serialize)]
pub struct RoomTimings {
    pub scene_load_ms: f64,
    pub scene_progress_intervals_ms: BTreeMap<String, f64>,
    pub mesh_projection_ms: f64,
    pub camera_lighting_tuning_ms: f64,
    pub tuning_progress_intervals_ms: BTreeMap<String, f64>,
    pub worker_total_ms: f64,
    pub source_context_reused: bool,
    pub source_context_ms: f64,
    pub final_context_validation_ms: f64,
    pub ui_upload_cpu_ms: f64,
    pub ready_after_request_ms: f64,
    pub disk_cache_reused:bool,
    pub disk_cache_load_ms:f64,
    pub disk_source_guard_ms:f64,
    pub disk_cache_heap_bytes:usize,
    pub disk_cache_issue:Option<String>,
}
pub struct RoomState {
    pub selection: crate::room_selection::RoomSelection,
    pub loading: bool,
    pub source: Option<Arc<RoomScene>>,
    pub tuning: Option<Arc<external_cas_room::CasTuningScene>>,
    pub active_lighting: Option<u64>,
    pub status: String,
    pub issues: Vec<String>,
    pub requested_root: Option<PathBuf>,
    receiver: Option<mpsc::Receiver<Message>>,
    cancel: Arc<AtomicBool>,
    pub timings: Option<RoomTimings>,
    requested_at: Option<Instant>,
    worker_started: bool,
    disk_publisher:Option<crate::room_disk::Publisher>,
    repaint:Option<egui::Context>,
}
fn validate_room_commit(
    world_path: &std::path::Path,
    world_token: external_cas_assets::source_token::SourceToken,
    cancel: &AtomicBool,
    lookup_identity: impl FnOnce() -> Result<(), String>,
    source_epoch: impl FnOnce() -> Result<(), String>,
    before_validation: impl FnOnce(),
) -> Result<(), String> {
    before_validation();
    if cancel.load(Ordering::Relaxed) {
        return Err("Superseded room source".into());
    }
    lookup_identity()?;
    source_epoch()?;
    external_cas_assets::source_token::validate_all(
        &[(world_path.to_path_buf(), world_token)],
        cancel,
        |_, _| {},
    )
    .map_err(|error| error.to_string())?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Superseded room source".into());
    }
    Ok(())
}
impl Default for RoomState {
    fn default() -> Self {
        Self {
            selection: Default::default(),
            loading: false,
            source: None,
            tuning: None,
            active_lighting: None,
            status: "Choose an installed game source for the native CAS room".into(),
            issues: Vec::new(),
            requested_root: None,
            receiver: None,
            cancel: Arc::new(AtomicBool::new(false)),
            timings: None,
            requested_at: None,
            worker_started: false,
            disk_publisher:None,repaint:None,
        }
    }
}
/// The native CASNavigation arrows attach to b__ROOT__. Their symmetric
/// offsets cancel at the midpoint, and their Y lock is independent of the
/// actor's elevation. Archived Personality and Clothing captures therefore
/// supply two horizontal observations of the same root at distinct camera
/// pans. The pinned room's floor, sampled from the installed receiver mesh,
/// is y=0 in its render basis. This solves a fixed placement for that room
/// without altering the runtime camera or estimating from actor pixels.
fn measured_adult_actor_root(
    profile: external_cas_scene::cas_camera::SourceCasCameraProfile,
) -> Result<[f32; 3], String> {
    use external_cas_room::SourceUiCameraArea::{ClothingCatalog, Personality};
    use external_cas_scene::cas_camera::{SourceCasCameraProjection, source_cas_camera_frame};

    // native-camera-pan-qualification-20261226.json
    // SHA-256 1915b6f611374aadd2b692e643cc558f7e7e24c90a21b1d68171ba803adce696
    let [width, height] = [2560., 1385.];
    let [personality_midpoint, clothing_midpoint] = [1405.93, 1149.60];
    let personality_pixels = f64::from(Personality.registration().1) * 0.5;
    let clothing_pixels = f64::from(ClothingCatalog.registration().1) * 0.5;
    let frame = source_cas_camera_frame(profile, SourceCasCameraProjection {
        aspect_ratio: (width / height) as f32,
        near_clip: 1.,
        far_clip: 2.,
    })?;
    let focus_distance = f64::from(profile.distance);
    let depth = (personality_pixels - clothing_pixels) * focus_distance
        / (personality_midpoint - clothing_midpoint);
    let neutral_x = personality_midpoint - personality_pixels * focus_distance / depth;
    let view_x = (neutral_x / width - 0.5) * f64::from(frame.horizontal_span) * depth;
    let right = frame.right.map(f64::from);
    let backward = frame.backward.map(f64::from);
    let dot_eye = |axis: [f64; 3]| {
        axis.into_iter().zip(frame.eye).map(|(a, b)| a * f64::from(b)).sum::<f64>()
    };
    let right_projection = dot_eye(right) + view_x;
    let backward_projection = dot_eye(backward) - depth;
    let determinant = right[0] * backward[2] - right[2] * backward[0];
    if !determinant.is_finite() || determinant.abs() < 1e-8 {
        return Err("Measured CAS actor root requires a nondegenerate floor projection".into());
    }
    let x = (right_projection * backward[2] - right[2] * backward_projection) / determinant;
    let z = (right[0] * backward_projection - right_projection * backward[0]) / determinant;
    let root = [x as f32, 0., z as f32];
    if root.iter().any(|component| !component.is_finite()) {
        return Err("Measured CAS actor root is nonfinite".into());
    }
    Ok(root)
}

impl RoomState {
    /// Selects a unique source context and keeps the original default region,
    /// provider pins, and shared room render basis available to diagnostics.
    pub(crate) fn default_source_profile(
        &self,
        age: Option<u32>,
        species: Option<u32>,
    ) -> Result<external_cas_room::ResolvedRoomCamera<'_>, String> {
        self.source_camera_profile(age, species, external_cas_room::DEFAULT_CAMERA_REGION_ID, None)
            .and_then(|selected| {
                if selected.region.region != "CameraDefault" {
                    return Err("Default CAS camera region does not have its resolved source name".into());
                }
                Ok(selected)
            })
    }

    /// The caller supplies an exact native region and, when supported by
    /// observed controller state, a pose override. Room-relative coordinates
    /// do not establish the separate native Sim actor placement.
    pub(crate) fn source_camera_profile(
        &self,
        age: Option<u32>,
        species: Option<u32>,
        region_id: i64,
        pose_id: Option<i64>,
    ) -> Result<external_cas_room::ResolvedRoomCamera<'_>, String> {
        let selected = self.source_camera_context(age, species)?;
        let origin = self.source.as_ref().ok_or("Explicit room camera origin is unavailable")?.render_origin()?;
        selected.resolve_profile(region_id, pose_id, origin)
    }

    pub fn default_source_camera(
        &self,
        age: Option<u32>,
        species: Option<u32>,
    ) -> Result<crate::viewport::Camera, String> {
        let diagnostic_actor_root = std::env::var_os("EXTERNAL_CAS_DIAGNOSTIC_ACTOR_ROOT")
            .is_some_and(|value| value == "1");
        self.source_camera_with_diagnostic_actor_root(age, species, diagnostic_actor_root)
    }

    pub(crate) fn source_camera_with_diagnostic_actor_root(
        &self,
        age: Option<u32>,
        species: Option<u32>,
        diagnostic_actor_root: bool,
    ) -> Result<crate::viewport::Camera, String> {
        let selected = self.default_source_profile(age, species)?;
        let mut camera = crate::viewport::Camera::from_source_profile(selected.profile)?;
        if diagnostic_actor_root
            && age == Some(16)
            && species == Some(1)
            && selected.xml_pin.payload_sha256 == "86a08d40d1f8bc648334c2691b31ee636e1cf17d1bddc19c1a66fa94456e0f55"
            && selected.simdata_pin.payload_sha256 == "63df1d8281aef007c01a6909442fe8b58c2140e1aec39a24c68057d359dbca94"
            && self.source.as_ref().is_some_and(|scene| {
                scene.world.pin.payload_sha256 == "8d106e60823b287aff02261f6ae0a69ae34514f890f20be7d08899ab430137fd"
                    && scene.meshes.iter().any(|mesh| {
                        mesh.object_index == selected.origin.object_index
                            && mesh.model_pin.payload_sha256 == "b0cd5225e28fa903a25eb80cd99656f6a8f816851f9b16e6b1d905619c0605b9"
                    })
            })
        {
            camera.source_actor_root = Some(measured_adult_actor_root(selected.profile)?);
        }
        Ok(camera)
    }

    fn source_camera_context(
        &self,
        age: Option<u32>,
        species: Option<u32>,
    ) -> Result<&external_cas_room::CameraTuning, String> {
        let tuning = self
            .tuning
            .as_ref()
            .ok_or("Original camera tuning is not ready")?;
        let age = match age {
            Some(128) => "INFANT",
            Some(2) => "TODDLER",
            Some(4) => "CHILD",
            Some(8) => "TEEN",
            Some(16) => "YOUNGADULT",
            Some(32) => "ADULT",
            Some(64) => "ELDER",
            _ => return Err("Native age has no qualified camera token".into()),
        };
        let species = match species {
            Some(1) => "HUMAN",
            Some(2) => "DOG",
            Some(3) => "CAT",
            Some(4) => "SMALLDOG",
            Some(5) => "FOX",
            Some(6) => "HORSE",
            _ => return Err("Native species has no qualified camera token".into()),
        };
        external_cas_room::select_camera(&tuning.cameras, age, species, None, None)
    }
    pub(crate) fn disk_cache_status(&self)->Option<crate::room_disk::Status>{self.disk_publisher.as_ref().and_then(|publisher|publisher.snapshot()).or_else(||self.timings.as_ref().filter(|timings|timings.disk_cache_reused).map(|timings|crate::room_disk::Status{phase:"reused".into(),bytes:0,elapsed_ms:timings.disk_cache_load_ms+timings.disk_source_guard_ms,issue:None}))}
    fn reset_request(&mut self, root: PathBuf) {
        self.disk_publisher=None;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.requested_root = Some(root.clone());
        self.loading = true;
        self.timings = None;
        self.requested_at = Some(Instant::now());
        self.source = None;
        self.tuning = None;
        self.active_lighting = None;
        self.issues.clear();
        self.status = "Reading the installed CAS world and original room model…".into();
        self.receiver = None;
    }
    pub fn defer_until_sources(&mut self, root: PathBuf) {
        self.reset_request(root);
        self.worker_started = false;
        self.status = "Waiting for validated installed room sources…".into();
    }
    pub fn worker_started(&self) -> bool {
        self.worker_started
    }
    pub fn load(&mut self, root: PathBuf, ctx: &egui::Context) {
        self.start(root, None, ctx);
    }
    pub(crate) fn load_with_sources(
        &mut self,
        root: PathBuf,
        sources: Arc<crate::character_view::Sources>,
        ctx: &egui::Context,
    ) {
        self.start(root, Some(sources), ctx);
    }
    fn start(
        &mut self,
        root: PathBuf,
        sources: Option<Arc<crate::character_view::Sources>>,
        ctx: &egui::Context,
    ) {
        let deferred_start = self
            .requested_root
            .as_ref()
            .filter(|previous| crate::same_provider_path(previous, &root))
            .and_then(|_| {
                (!self.worker_started)
                    .then_some(self.requested_at)
                    .flatten()
            });
        self.reset_request(root.clone());
        if deferred_start.is_some() {
            self.requested_at = deferred_start;
        }
        self.worker_started = true;
        self.repaint=Some(ctx.clone());
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        let cancel = self.cancel.clone();
        let wake = ctx.clone();
        let failed = tx.clone();
        let selection = self.selection.clone();
        if let Err(error)=std::thread::Builder::new().name("external-cas-room".into()).spawn(move || {
            let started=Instant::now();
            let result = (|| {
                let mut timings=RoomTimings::default();
                let mut request = RoomRequest::installed_base(root);
                request.mods = selection.request()?;
                let mut disk_binding=None;
                // Base-only caches cannot establish the winning custom provider.
                let eligible=sources.as_ref().filter(|sources|request.mods.is_none() && sources.room_context_eligible());
                let world_token=eligible.map(|_|external_cas_assets::source_token::observe(&request.world_path,&cancel).map_err(|error|error.to_string())).transpose()?;
                if let(Some(sources),Some(world_token))=(eligible,world_token.as_ref()){
                    if let Some(identity)=sources.catalog.authenticated_source_identity_cancellable(&cancel).map_err(|error|error.to_string())?{
                        match crate::room_disk::Binding::new(&request,&sources.scope,sources.ui_cache_roots(),identity,world_token.clone()){
                            Ok(binding)=>{
                                if let Some(path)=crate::room_disk::path(){
                                    let loading=Instant::now();let cached=crate::room_disk::load(&path,&binding,&cancel);timings.disk_cache_load_ms=loading.elapsed().as_secs_f64()*1000.;
                                    match cached{
                                        Ok(Some(candidate))=>{
                                            let _=tx.send(Message::Progress("Restoring original room geometry, textures, camera and lighting…".into()));wake.request_repaint();
                                            let projection=Instant::now();let(parts,notes)=project_room(candidate.scene(),&cancel)?;timings.mesh_projection_ms=projection.elapsed().as_secs_f64()*1000.;
                                            let guard=Instant::now();let restored=candidate.qualify(&binding,&cancel,||sources.validate_room_sources(&cancel))?;timings.disk_source_guard_ms=guard.elapsed().as_secs_f64()*1000.;timings.final_context_validation_ms=timings.disk_source_guard_ms;timings.disk_cache_reused=true;timings.disk_cache_heap_bytes=restored.conservative_heap_bytes;timings.source_context_reused=true;timings.worker_total_ms=started.elapsed().as_secs_f64()*1000.;
                                            return Ok(PreparedRoom{scene:restored.scene,tuning:Some(restored.tuning),disk_binding:None,parts,notes,timings})
                                        }
                                        Ok(None)=>{}
                                        Err(error)=>{if cancel.load(Ordering::Relaxed){return Err(error)}timings.disk_cache_issue=Some(error);}
                                    }
                                }
                                disk_binding=Some(binding);
                            }
                            Err(error)=>timings.disk_cache_issue=Some(error),
                        }
                    }
                }
                let context_started=Instant::now();
                let context=if let Some(sources)=eligible{
                    external_cas_room::BaseRoomCatalogs::from_source(&request,&sources.scope,&sources.catalog,&cancel)?
                }else{None};
                if context.is_none(){disk_binding=None;}
                timings.source_context_reused=context.is_some();timings.source_context_ms=context_started.elapsed().as_secs_f64()*1000.;
                let stage=Instant::now();let mut previous=Instant::now();let mut active="initial".to_owned();
                let scene_progress=|progress:external_cas_room::RoomProgress| {
                    *timings.scene_progress_intervals_ms.entry(active.clone()).or_default()+=previous.elapsed().as_secs_f64()*1000.;previous=Instant::now();active=progress.stage.to_owned();
                    let _ = tx.send(Message::Progress(progress.detail));
                    wake.request_repaint();
                };
                let scene=if let Some(context)=&context{context.load_scene(&request,&cancel,scene_progress)}else{external_cas_room::load(&request,&cancel,scene_progress)}?;
                *timings.scene_progress_intervals_ms.entry(active).or_default()+=previous.elapsed().as_secs_f64()*1000.;timings.scene_load_ms=stage.elapsed().as_secs_f64()*1000.;
                let stage=Instant::now();
                let(parts,mut notes)=project_room(&scene,&cancel)?;
                timings.mesh_projection_ms=stage.elapsed().as_secs_f64()*1000.;
                let stage=Instant::now();let mut previous=Instant::now();let mut active="initial".to_owned();
                let tuning_progress=|p:external_cas_room::RoomProgress| {
                    *timings.tuning_progress_intervals_ms.entry(active.clone()).or_default()+=previous.elapsed().as_secs_f64()*1000.;previous=Instant::now();active=p.stage.to_owned();
                    let _ = tx.send(Message::Progress(format!(
                        "Reading installed CAS camera and lighting · {}",
                        p.stage
                    )));
                    wake.request_repaint();
                };
                let tuning = match if let Some(context)=&context{context.load_tuning(&request,&cancel,tuning_progress)}else{external_cas_room::load_cas_tuning(&request,&cancel,tuning_progress)} {
                    Ok(tuning) => Some(tuning),
                    Err(error) => {
                        notes.push(format!(
                            "Installed CAS camera/lighting tuning unavailable: {error}"
                        ));
                        None
                    }
                };
                *timings.tuning_progress_intervals_ms.entry(active).or_default()+=previous.elapsed().as_secs_f64()*1000.;timings.camera_lighting_tuning_ms=stage.elapsed().as_secs_f64()*1000.;timings.worker_total_ms=started.elapsed().as_secs_f64()*1000.;
                if context.is_some(){
                    let final_check=Instant::now();let sources=sources.as_ref().ok_or("Room immutable source owner absent")?;
                    validate_room_commit(&request.world_path,world_token.ok_or("Room world source token absent")?,&cancel,||context.as_ref().ok_or("Room immutable source context absent")?.validate_lookup_identity(&cancel),||sources.validate_room_sources(&cancel),||{})?;
                    timings.final_context_validation_ms=final_check.elapsed().as_secs_f64()*1000.;
                }
                if cancel.load(Ordering::Relaxed){return Err("Superseded room source".into())}timings.worker_total_ms=started.elapsed().as_secs_f64()*1000.;
                Ok(PreparedRoom {
                    scene:Arc::new(scene),
                    tuning:tuning.map(Arc::new),
                    disk_binding,
                    parts,
                    notes,
                    timings,
                })
            })();
            let _ = tx.send(Message::Ready(result));
            wake.request_repaint();
        }){let _=failed.send(Message::Ready(Err(format!("Installed room worker could not start: {error}"))));ctx.request_repaint();}
    }
    pub fn poll(&mut self, viewport: &mut Viewport) {
        loop {
            let message = match self.receiver.as_ref().map(|rx| rx.try_recv()) {
                Some(Ok(message)) => message,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.loading = false;
                    self.receiver = None;
                    self.status = "Installed room worker stopped".into();
                    self.issues
                        .push("The room worker disconnected before publication".into());
                    break;
                }
                _ => break,
            };
            match message {
                Message::Progress(message) => self.status = message,
                Message::Ready(result) => {
                    self.loading = false;
                    self.receiver = None;
                    match result {
                        Ok(mut room) => {
                            let upload = Instant::now();
                            match viewport.set_room(room.parts) {
                                Ok(()) => {
                                    let publication=match(room.disk_binding.take(),crate::room_disk::path(),room.tuning.as_ref()){(Some(binding),Some(path),Some(tuning))=>Some((path,binding,room.scene.clone(),tuning.clone(),room.notes.clone())),_=>None};
                                    self.status = format!(
                                        "Original CAS room · {} meshes · {} textures",
                                        room.scene.meshes.len(),
                                        room.scene.textures.len()
                                    );
                                    if self.selection.root.is_some() {
                                        let count = self.selection.provider_count(&room.scene);
                                        self.status.push_str(&format!(" · {count} override resources"));
                                        if count == 0 && !self.selection.packages.is_empty() {
                                            room.notes.push("No selected package won a room resource. Check its version and load priority.".into());
                                        }
                                    }
                                    self.source = Some(room.scene);
                                    self.tuning = room.tuning;
                                    self.issues = room.notes;
                                    room.timings.ui_upload_cpu_ms =
                                        upload.elapsed().as_secs_f64() * 1000.;
                                    room.timings.ready_after_request_ms =
                                        self.requested_at.map_or(0., |started| {
                                            started.elapsed().as_secs_f64() * 1000.
                                        });
                                    self.timings = Some(room.timings);
                                    if let Some(tuning) = &self.tuning {
                                        let lights = tuning
                                            .lighting
                                            .iter()
                                            .filter(|l| l.name == "Default")
                                            .collect::<Vec<_>>();
                                        if let [light] = lights.as_slice() {
                                            match viewport.set_installed_lighting(light) {
                                                Ok(()) => {
                                                    self.active_lighting = Some(light.instance);
                                                    self.issues.push("Original CAS light values loaded; direction, material response and shadow equations require shader/game comparison".into());
                                                }
                                                Err(error) => self.issues.push(error),
                                            }
                                        }
                                    }
                                    // No cache I/O or deep scene cloning occurs
                                    // on this event loop. The worker starts only
                                    // after the exact room upload was accepted.
                                    if let Some((path,binding,scene,tuning,notes))=publication{self.disk_publisher=Some(crate::room_disk::Publisher::start(path,binding,scene,tuning,notes,self.repaint.clone()));}
                                }
                                Err(error) => self.issues.push(error),
                            }
                        }
                        Err(error) => {
                            self.status = "Installed CAS room could not be loaded".into();
                            self.issues.push(error);
                        }
                    }
                }
            }
        }
    }
}
impl Drop for RoomState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
pub fn installation_from_ui(provider: &std::path::Path) -> Option<PathBuf> {
    let client = provider.parent()?;
    let data = client.parent()?;
    if !client
        .file_name()?
        .to_string_lossy()
        .eq_ignore_ascii_case("Client")
        || !data
            .file_name()?
            .to_string_lossy()
            .eq_ignore_ascii_case("Data")
    {
        return None;
    }
    data.parent().map(std::path::Path::to_path_buf)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_room_publishes_requested_root_without_starting_a_worker() {
        let mut room = RoomState::default();
        let root = PathBuf::from("own-room-source");
        room.defer_until_sources(root.clone());
        assert!(room.loading);
        assert_eq!(room.requested_root, Some(root));
        assert!(!room.worker_started());
        assert!(room.receiver.is_none() && room.source.is_none() && room.tuning.is_none());
        assert!(room.requested_at.is_some());
    }
    #[test]
    #[ignore = "requires explicit private installed game root, authenticated catalog and report path"]
    fn actual_base_context_preserves_eager_room_tuning_sources_and_pixels() {
        use sha2::{Digest, Sha256};
        let root = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_ROOM_GAME_ROOT")
                .expect("select authorized installed root"),
        );
        let db = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_ROOM_CATALOG")
                .expect("select private authenticated catalog"),
        );
        let output = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_ROOM_CONTEXT_REPORT")
                .expect("select private report"),
        );
        let cancel = AtomicBool::new(false);
        let scope = external_cas_scene::GameInstallScope::discover(&root).unwrap();
        let cache = external_cas_catalog_cache::CatalogCache::open(&db).unwrap();
        let catalog = cache
            .try_load_resource_catalog(&scope.package_paths(), &cancel, |_| {})
            .unwrap()
            .expect("source generation must match actual full inventory");
        let mut request = external_cas_room::RoomRequest::installed_base(root);
        let original_world = request.world_path.clone();
        let original_world_sha =
            external_cas_tray::sha256(&std::fs::read(&original_world).unwrap());
        let copied_world = output.parent().unwrap().join("CAS_GCW.world");
        assert!(!copied_world.exists());
        std::fs::copy(&original_world, &copied_world).unwrap();
        request.world_path = copied_world;
        let world_token =
            external_cas_assets::source_token::observe(&request.world_path, &cancel).unwrap();
        let context =
            external_cas_room::BaseRoomCatalogs::from_source(&request, &scope, &catalog, &cancel)
                .unwrap()
                .expect("authenticated subset view required");
        fn summary(
            scene: &external_cas_room::RoomScene,
            tuning: &external_cas_room::CasTuningScene,
        ) -> serde_json::Value {
            let sources = |values: Vec<&external_cas_room::RoomResource>| {
                values.into_iter().map(|source|serde_json::json!({"pin":source.pin,"bytes_sha256":external_cas_tray::sha256(&source.bytes)})).collect::<Vec<_>>()
            };
            let meshes=scene.meshes.iter().map(|mesh|{let mut digest=Sha256::new();for vertex in mesh.render_vertices(external_cas_room::GeometryProjection::SourceMatdParameterCandidate).unwrap(){for value in vertex.position.into_iter().chain(vertex.normal).chain(vertex.uv0){digest.update(value.to_bits().to_le_bytes());}digest.update([vertex.source_color.is_some()as u8]);digest.update(vertex.source_color.unwrap_or_default());}for index in &mesh.geometry.indices{digest.update(index.to_le_bytes());}serde_json::json!({"object_index":mesh.object_index,"model_key":mesh.model_key,"model_pin":mesh.model_pin,"material_reference":mesh.selected_material_reference,"render_vertices_indices_sha256":crate::hash_string(&digest.finalize()),"parameters":format!("{:?}",mesh.parameters().unwrap())})}).collect::<Vec<_>>();
            let textures=scene.textures.iter().map(|texture|serde_json::json!({"pin":texture.source.pin,"status":texture.status,"pixels":texture.decoded.as_ref().map(|(width,height,rgba)|serde_json::json!({"width":width,"height":height,"rgba_sha256":external_cas_tray::sha256(rgba)}))})).collect::<Vec<_>>();
            serde_json::json!({"world":sources(vec![&scene.world]),"objects":scene.world_objects,"definitions":sources(scene.definitions.iter().map(|(source,_)|source.as_ref()).collect()),"models":sources(scene.models.iter().flat_map(|model|std::iter::once(model.source.as_ref()).chain(model.external_lods.iter().map(AsRef::as_ref))).collect()),"opaque":sources(scene.opaque_camera_light.iter().map(AsRef::as_ref).collect()),"meshes":meshes,"textures":textures,"provider_decisions":scene.provider_decisions,"issues":scene.issues,"config_pins":scene.config_pins,"game_version":scene.game_version,"unsupported_meshes":scene.unsupported_meshes,"tuning_sources":sources(tuning.sources.iter().map(AsRef::as_ref).collect()),"cameras":tuning.cameras,"lighting":tuning.lighting,"other_records":tuning.other_records,"tuning_provider_decisions":tuning.provider_decisions,"logical_decisions":tuning.logical_decisions,"simdata":tuning.simdata.iter().map(|source|serde_json::json!({"pin":source.source.pin,"document":source.document})).collect::<Vec<_>>(),"tuning_issues":tuning.issues,"tuning_config_pins":tuning.config_pins,"tuning_game_version":tuning.game_version})
        }
        let start = Instant::now();
        let eager_scene = external_cas_room::load(&request, &cancel, |_| {}).unwrap();
        let eager_tuning = external_cas_room::load_cas_tuning(&request, &cancel, |_| {}).unwrap();
        let eager_ms = start.elapsed().as_secs_f64() * 1000.;
        let eager = summary(&eager_scene, &eager_tuning);
        let start = Instant::now();
        let view_scene = context.load_scene(&request, &cancel, |_| {}).unwrap();
        let view_tuning = context.load_tuning(&request, &cancel, |_| {}).unwrap();
        let view_ms = start.elapsed().as_secs_f64() * 1000.;
        let view = summary(&view_scene, &view_tuning);
        validate_room_commit(
            &request.world_path,
            world_token.clone(),
            &cancel,
            || context.validate_lookup_identity(&cancel),
            || {
                catalog
                    .validate_cached_sources(&cancel)
                    .map_err(|error| error.to_string())
            },
            || {},
        )
        .unwrap();
        let writer = std::cell::RefCell::new(None);
        let pending_writer = validate_room_commit(
            &request.world_path,
            world_token.clone(),
            &cancel,
            || context.validate_lookup_identity(&cancel),
            || {
                catalog
                    .validate_cached_sources(&cancel)
                    .map_err(|error| error.to_string())
            },
            || {
                *writer.borrow_mut() = Some(
                    std::fs::File::options()
                        .write(true)
                        .open(&request.world_path)
                        .unwrap(),
                );
            },
        );
        assert!(pending_writer.is_err());
        drop(writer.into_inner());
        let stamp = std::fs::metadata(&request.world_path)
            .unwrap()
            .modified()
            .unwrap();
        let late_change = validate_room_commit(
            &request.world_path,
            world_token,
            &cancel,
            || context.validate_lookup_identity(&cancel),
            || {
                catalog
                    .validate_cached_sources(&cancel)
                    .map_err(|error| error.to_string())
            },
            || {
                let mut bytes = std::fs::read(&request.world_path).unwrap();
                bytes[0] ^= 1;
                std::fs::write(&request.world_path, bytes).unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&request.world_path)
                    .unwrap()
                    .set_times(std::fs::FileTimes::new().set_modified(stamp))
                    .unwrap();
            },
        );
        assert!(late_change.is_err());
        assert_eq!(
            external_cas_tray::sha256(&std::fs::read(&original_world).unwrap()),
            original_world_sha
        );
        let equal = eager == view;
        let report = serde_json::json!({"scope":"actual installed BASE room+camera+lighting, direct production core paths; component measurement only","actual_eager_and_view_results_equal":equal,"late_world_writer_after_meshes_refused":pending_writer.is_err(),"late_world_rewrite_after_meshes_refused":late_change.is_err(),"original_world_sha256":original_world_sha,"original_world_unchanged":true,"eager_component_ms":eager_ms,"view_component_ms":view_ms,"parent_packages":catalog.packages.len(),"meshes":view_scene.meshes.len(),"textures":view_scene.textures.len(),"camera_contexts":view_tuning.cameras.len(),"lighting_records":view_tuning.lighting.len(),"eager":eager,"view":view,"game_contacted":false,"actual_app_startup_claim":false});
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(output, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        assert!(
            equal,
            "base-only catalog reuse changed actual source, geometry, pixels, camera or lighting"
        );
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "requires an explicitly selected own disposable NTFS fixture root"]
    fn world_token_is_required_because_package_census_does_not_include_world_files() {
        let base = std::env::var_os("EXTERNAL_CAS_TEST_OWN_EPOCH_ROOT")
            .expect("select own disposable fixture root");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = PathBuf::from(base).join(format!("room-world-{unique}"));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("Own.package");
        let mut raw = vec![0; 100];
        raw[..4].copy_from_slice(b"DBPF");
        raw[4..8].copy_from_slice(&2u32.to_le_bytes());
        raw[8..12].copy_from_slice(&1u32.to_le_bytes());
        raw[44..48].copy_from_slice(&4u32.to_le_bytes());
        raw[64..68].copy_from_slice(&96u32.to_le_bytes());
        std::fs::write(&path, raw).unwrap();
        let world = root.join("Own.world");
        std::fs::write(&world, b"own world A").unwrap();
        let cancel = AtomicBool::new(false);
        let catalog =
            external_cas_assets::Catalog::scan_roots(&[path.clone()], &cancel, |_| {}).unwrap();
        assert!(catalog.issues.is_empty());
        let mut cache =
            external_cas_catalog_cache::CatalogCache::open(&root.join("catalog.sqlite3")).unwrap();
        cache
            .publish_resource_catalog(&catalog, &cancel, |_| {})
            .unwrap();
        let catalog = cache
            .try_load_resource_catalog(&[path], &cancel, |_| {})
            .unwrap()
            .unwrap();
        let token = external_cas_assets::source_token::observe(&world, &cancel).unwrap();
        let stamp = std::fs::metadata(&world).unwrap().modified().unwrap();
        std::fs::write(&world, b"own world B").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&world)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(stamp))
            .unwrap();
        catalog.validate_cached_sources(&cancel).unwrap();
        assert!(
            external_cas_assets::source_token::validate_all(&[(world, token)], &cancel, |_, _| {})
                .is_err(),
            "a .world rewrite with restored mtime must be refused independently of .package validation"
        );
    }
}

pub(crate) fn project_room(scene:&RoomScene,cancel:&AtomicBool)->Result<(Vec<RoomPart>,Vec<String>),String>{
                let origin = scene.render_origin()?.position;
                let mut parts = Vec::new();
                let mut notes = scene
                    .issues
                    .iter()
                    .map(|issue| format!("{}: {}", issue.stage, issue.detail))
                    .collect::<Vec<_>>();
                for mesh in &scene.meshes {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Superseded room source".into());
                    }
                    let parameters = mesh.parameters()?;
                    if parameters.shader == external_cas_room::SHADER_PHONG_ALPHA {
                        // Retain its geometry, texture and MATD in RoomScene.
                        // A generic source-over draw replaces the backdrop
                        // with these colored floor planes. The native PhongAlpha
                        // feature and inherited blend/depth states are separate.
                        notes.push(format!(
                            "Source PhongAlpha room plane retained. Native shader and inherited states remain unqualified (alpha threshold {:?}).",
                            parameters.alpha_mask_threshold,
                        ));
                        continue;
                    }
                    if parameters.shader != external_cas_room::SHADER_FULL_BRIGHT {
                        return Err(format!(
                            "Unsupported room shader {:08X}; original material retained",
                            parameters.shader
                        ));
                    }
                    let key = parameters
                        .diffuse_map
                        .ok_or("Native room diffuse map is absent")?;
                    let texture = scene
                        .textures
                        .iter()
                        .find(|texture| texture.source.pin.key == key)
                        .ok_or("Native room diffuse texture was not resolved")?;
                    let (width, height, rgba) = texture
                        .decoded
                        .as_ref()
                        .ok_or("Native room texture cannot be decoded")?;
                    let world = scene
                        .world_objects
                        .get(mesh.object_index)
                        .ok_or("Room object index is stale")?
                        .matrix_relative_to(origin)?;
                    let vertices = mesh
                        .render_vertices(GeometryProjection::SourceMatdParameterCandidate)?
                        .into_iter()
                        .map(|vertex| {
                            let p = vertex.position;
                            let n = vertex.normal;
                            RoomVertex {
                                position: std::array::from_fn(|row| {
                                    world[row] * p[0]
                                        + world[4 + row] * p[1]
                                        + world[8 + row] * p[2]
                                        + world[12 + row]
                                }),
                                normal: std::array::from_fn(|row| {
                                    world[row] * n[0]
                                        + world[4 + row] * n[1]
                                        + world[8 + row] * n[2]
                                }),
                                uv: vertex.uv0,
                                color: vertex
                                    .source_color
                                    .unwrap_or([255; 4])
                                    .map(|v| v as f32 / 255.),
                            }
                        })
                        .collect();
                    let tint = parameters
                        .diffuse
                        .as_ref()
                        .and_then(|v| <[f32; 4]>::try_from(v.as_slice()).ok())
                        .ok_or("Native room diffuse multiplier unavailable")?;
                    let transparency = parameters
                        .transparency
                        .as_ref()
                        .and_then(|v| v.first())
                        .copied()
                        .ok_or("Native room opacity unavailable")?;
                    parts.push(RoomPart {
                        vertices,
                        indices: mesh.geometry.indices.clone(),
                        rgba: rgba.clone(),
                        texture_size: [*width, *height],
                        tint: [tint[0], tint[1], tint[2], tint[3] * transparency],
                    });
                }

    Ok((parts,notes))
}
