//! Original source movies on a native worker. Only observed draft data and
//! supported actions cross the versioned editor boundary.
#[path = "source_input.rs"]
mod source_input;
use eframe::{egui, egui_wgpu::RenderState};
use external_cas_source_ui::{actor::*, *};

pub(crate) fn read_movie_overrides(file:&std::path::Path,digest:&str)
    -> Result<Vec<external_cas_fidelity::installed::SourcePin>,String>
{
    use std::io::Read;
    if digest.len()!=64 || !digest.bytes().all(|x|x.is_ascii_hexdigit()){
        return Err("Expected a complete SHA-256 for the reviewed movie selection".into());
    }
    crate::storage::reject_linked_recovery_path(file)?;
    let source=std::fs::File::open(file).map_err(|e|e.to_string())?;
    let meta=source.metadata().map_err(|e|e.to_string())?;
    if !meta.is_file() || !(1..=262144).contains(&meta.len()){
        return Err("Movie selection must be a bounded JSON file".into());
    }
    let mut raw=Vec::new();
    source.take(meta.len()+1).read_to_end(&mut raw).map_err(|e|e.to_string())?;
    if raw.len() as u64!=meta.len() || !external_cas_tray::sha256(&raw).eq_ignore_ascii_case(digest){
        return Err("The reviewed movie selection changed before startup".into());
    }
    let pins:Vec<external_cas_fidelity::installed::SourcePin>=serde_json::from_slice(&raw).map_err(|e|e.to_string())?;
    if pins.is_empty() || pins.len()>128 {return Err("Choose 1 to 128 original movie or atlas selections".into());}
    for pin in &pins {
        if !pin.provider_path.is_absolute() || !matches!(
            pin.key.type_id, external_cas_fidelity::installed::GFX_TYPE | external_cas_fidelity::installed::DDS_TYPE
        ) {
            return Err("Movie selections require exact local GFX or supplemental DDS provider pins".into());
        }
        crate::storage::reject_linked_recovery_path(&pin.provider_path)?;
    }
    Ok(pins)
}
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq)]
struct EditorKey {
    files: Vec<String>,
    save_source: Option<external_cas_tray::saves::SaveDraftSource>,
    save_roster_source: Option<external_cas_tray::saves::SaveDraftSource>,
    native_slot_owner: Option<(u64, String)>,
    revision: Option<u64>,
    slot: Option<usize>,
    busy: bool,
    image_generation: u64,
    scene_id: Option<u64>,
}
struct SourceProviders {
    menu: PathBuf,
    packs: crate::pack_capabilities::Registry,
    trope_global: PathBuf,
    occult_tracker: PathBuf,
    trope_items: Vec<PathBuf>,
    metadata: BTreeMap<static_data::StaticDataKind, PathBuf>,
    skin_tone: crate::skin_tone_ui::SkinToneSnapshot,
    traits: Arc<crate::available_traits::TraitRegistrySnapshot>,
    trait_cache: serde_json::Value,
    trait_publisher: Option<crate::trait_registry_disk::Publisher>,
    setup_ms: f64,
    strings: crate::ui_strings::ScopedStrings,
    preferences: crate::preference_sources::Loaded,
    preference_items: Result<crate::preference_items::Selection,String>,
}
fn trait_sources(
    sources:&crate::character_view::Sources,
    policy:&external_cas_scene::ScopePolicy<'_>,
    cancel:&AtomicBool,
    progress:&(dyn Fn(String)+Sync),
)->Result<(Arc<crate::available_traits::TraitRegistrySnapshot>,serde_json::Value,Option<crate::trait_registry_disk::Publisher>),String>{
    let check=||if cancel.load(Ordering::Relaxed){Err("Original interface source setup cancelled".to_owned())}else{Ok(())};
    let trait_start=Instant::now();
    let mut trait_cache=serde_json::json!({"reused":false,"lookup_ms":0.,"fresh_validation_ms":0.,"issue":null});
    let binding=sources.catalog.authenticated_source_identity_cancellable(cancel)
        .map_err(|error|error.to_string())?
        .map(|identity|crate::trait_registry_disk::Binding::new(&sources.scope,sources.ui_cache_roots(),identity))
        .transpose();
    let binding=match binding {Ok(value)=>value,Err(error)=>{trait_cache["issue"]=serde_json::json!(error);None}};
    let cache_path=crate::trait_registry_disk::path();
    let mut restored=None;
    if let (Some(binding),Some(path))=(&binding,&cache_path) {
        progress("Checking saved original trait controlsâ€¦".into());
        let lookup=Instant::now();
        let candidate=crate::trait_registry_disk::load(path,binding,cancel);
        trait_cache["lookup_ms"]=serde_json::json!(lookup.elapsed().as_secs_f64()*1000.);
        match candidate {
            Ok(Some(candidate))=>{
                let validation=Instant::now();
                let result=candidate.qualify(binding,cancel,|candidate|{
                    crate::trait_registry_disk::verify_inventory(candidate,&sources.catalog,&policy,cancel)?;
                    sources.validate_ui_sources(cancel)
                });
                trait_cache["fresh_validation_ms"]=serde_json::json!(validation.elapsed().as_secs_f64()*1000.);
                match result {
                    Ok(snapshot)=>{restored=Some(snapshot);trait_cache["reused"]=serde_json::json!(true);},
                    Err(error)=>trait_cache["issue"]=serde_json::json!(error),
                }
            },
            Ok(None)=>{},
            Err(error)=>trait_cache["issue"]=serde_json::json!(error),
        }
    }
    check()?;
    let traits=Arc::new(match restored {
        Some(snapshot)=>snapshot,
        None=>crate::available_traits::load(&sources.catalog,&policy,cancel,|phase| {
            progress(format!("Reading original trait controls Â· {} / {} definitions",phase.completed,phase.keys));
        })?,
    });
    traits.personality_ids()?;
    check()?;
    if trait_cache["reused"]==false && sources.room_context_eligible() {
        sources.validate_ui_sources(cancel)?;
    }
    trait_cache["total_ms"]=serde_json::json!(trait_start.elapsed().as_secs_f64()*1000.);
    let trait_publisher=if trait_cache["reused"]==false {
        binding.zip(cache_path).map(|(binding,path)|crate::trait_registry_disk::Publisher::start(path,binding,traits.clone(),None))
    }else{None};
    Ok((traits,trait_cache,trait_publisher))
}
fn source_providers(
    sources: &crate::character_view::Sources,
    cancel: &AtomicBool,
    locale: &str,
    progress: &(dyn Fn(String)+Sync),
) -> Result<SourceProviders, String> {
    let setup_start=Instant::now();
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err("Original interface source setup cancelled".to_owned())
        } else {
            Ok(())
        }
    };
    check()?;
    let policy = sources
        .scope
        .prepare(&sources.catalog)
        .map_err(|e| e.to_string())?;
    let mut validated = BTreeSet::new();
    let mut provider = |key| -> Result<PathBuf, String> {
        check()?;
        let decision = policy.resolve_key(key);
        let selected = decision.selected.ok_or_else(|| {
            format!(
                "Original interface resource {key:?} is unresolved: {:?}",
                decision.state
            )
        })?;
        let (index, entry) = sources
            .catalog
            .provider(selected)
            .ok_or("Original interface resource provider disappeared")?;
        if entry.key != key || entry.deleted() {
            return Err("Original interface source key changed/deleted".into());
        }
        // This compares the current index and stamp with the exact Catalog
        // observation; the actor subsequently pins every decoded payload.
        if validated.insert(index.path.clone()) {
            let _reader = index
                .reader_cancellable(cancel)
                .map_err(|e| e.to_string())?;
        }
        Ok(index.path.clone())
    };
    let menu = provider(external_cas_assets::ResourceKey::new(
        0x545ac67a,
        0x006ca304,
        0x5e2c8d43e4f3df6c,
    ))?;
    let occult_tracker=provider(external_cas_assets::ResourceKey::new(0x545ac67a,0x006ca304,0xd2b64e8966cd6be0))?;
    let metadata = static_data::StaticDataKind::ALL
        .into_iter()
        .map(|kind| Ok((kind, provider(kind.resource_key())?)))
        .collect::<Result<_, String>>()?;
    let trope_key =
        external_cas_assets::ResourceKey::new(0x545ac67a, 0x006ca304, 0x4846c741c3a04482);
    let trope_global = provider(trope_key)?;
    let selected = policy
        .resolve_key(trope_key)
        .selected
        .ok_or("Original trope global provider changed")?;
    let (index, entry) = sources
        .catalog
        .provider(selected)
        .ok_or("Original trope global provider absent")?;
    let mut reader = index
        .reader_cancellable(cancel)
        .map_err(|e| e.to_string())?;
    let raw = reader
        .read_resource_cancellable(
            entry,
            external_cas_assets::ReadLimits {
                max_resource_bytes: 16 * 1024 * 1024,
            },
            cancel,
        )
        .map_err(|e| e.to_string())?;
    let document = external_cas_room::parse_simdata(&raw, cancel)?;
    let [(_, root)] = document.instances.as_slice() else {
        return Err("Original trope global instance absent/ambiguous".into());
    };
    use external_cas_room::DataValue as D;
    if !matches!(root,D::Object{schema,..} if schema=="relationships.global_relationship_tuning.TropeGlobalTuning")
    {
        return Err("Original trope global schema differs".into());
    }
    let mut trope_items = BTreeSet::new();
    for name in ["TROPES", "ROMANCE_TROPES"] {
        let Some(D::Vector(ids)) = root.field(name)? else {
            return Err(format!("Original {name} references absent"));
        };
        for value in ids {
            let D::Unsigned64(id) = value else {
                return Err("Original trope ID representation differs".into());
            };
            trope_items.insert(provider(external_cas_assets::ResourceKey::new(
                0x545ac67a, 0x004dfb84, *id,
            ))?);
        }
    }
    check()?;
    // Independent immutable metadata work shares one source generation. All
    // workers finish off the UI thread before the final common source guard.
    let (packs,skin_tone,strings,preferences,(traits,trait_cache,trait_publisher))=std::thread::scope(|thread|->Result<_,String>{
        let trait_job=std::thread::Builder::new().name("external-cas-ui-traits".into())
            .spawn_scoped(thread,||trait_sources(sources,&policy,cancel,progress))
            .map_err(|error|format!("Trait source worker could not start: {error}"))?;
        let string_job=std::thread::Builder::new().name("external-cas-ui-text".into())
            .spawn_scoped(thread,||crate::ui_strings::load(&sources.catalog,&policy,locale,cancel,|phase|{
                progress(format!("Reading original text · {} / {} tables",phase.completed,phase.keys));
            })).map_err(|error|format!("Text source worker could not start: {error}"))?;
        let packs=crate::pack_capabilities::resolve(&sources.scope,&sources.catalog,cancel);
        let skin_tone=crate::skin_tone_ui::load_scoped(&sources.catalog,&policy,cancel);
        let preferences=crate::preference_sources::load(&sources.catalog,&policy,cancel);
        let traits=trait_job.join().map_err(|_|"Trait source worker stopped unexpectedly")?;
        let strings=string_job.join().map_err(|_|"Text source worker stopped unexpectedly")?;
        Ok((packs,skin_tone?,strings?,preferences?,traits?))
    })?;
    check()?;
    // Resolve actual item and Trait providers on the same worker and
    // generation as the groups. Never scan an installation from a VM call.
    let preference_items=crate::preference_items::load(
        &sources.catalog,&policy,&preferences.snapshot,&traits,cancel);
    check()?;
    // The catalog's explicit original package list cannot discover a newly
    // configured game provider. Re-enumerate the original scope after every
    // job, then check its package/configuration tokens and change fences.
    sources.scope.revalidate().map_err(|error|error.to_string())?;
    if sources.room_context_eligible(){sources.validate_ui_sources(cancel)?;}
    Ok(SourceProviders {
        menu,
        packs,
        metadata,
        trope_global,
        occult_tracker,
        trope_items: trope_items.into_iter().collect(),
        skin_tone,
        traits,
        trait_cache,
        trait_publisher,
        setup_ms: setup_start.elapsed().as_secs_f64()*1000.,
        strings,
        preferences,
        preference_items,
    })
}
/// Keep the calling convention for failed services. Names, token contents,
/// identifiers and arbitrary object/array payloads never enter this report.
fn missing_request_shape(request:&HostRequest)->serde_json::Value {
    let kinds=request.args.iter().take(8).map(|arg|match arg{
        HostValue::Bool(_)=>"boolean",
        HostValue::Number(_)=>"number",
        HostValue::String(_)=>"string",
        HostValue::Null=>"null",
        HostValue::Undefined=>"undefined",
        HostValue::List(_)=>"list",
        HostValue::Object(_)=>"object",
        _=>"opaque",
    }).collect::<Vec<_>>();
    let bridge=match &request.bridge{
        HostBridge::ObjectSendMessage=>"ObjectSendMessage",
        HostBridge::SendGameMessage=>"SendGameMessage",
        HostBridge::CallGameService=>"CallGameService",
        HostBridge::Other(_)=>"external",
    };
    let flags=if request.name=="ExternalCAS.GetLocalizedString" {
        request.args.iter().find_map(|value|{
            let HostValue::Object(properties)=value else {return None};
            match properties.get("flags") {
                Some(HostValue::Number(v)) if v.is_finite()&&v.fract()==0.&&*v>=0.&&*v<=u32::MAX as f64 => Some(*v as u32),
                _=>None
            }
        })
    }else{None};
    serde_json::json!({"bridge":bridge,"arity":request.args.len(),"kinds":kinds,
                       "asynchronous":request.asynchronous(),"localization_flags":flags})
}

fn verified_preference(
    snapshot: &EditorSnapshot,
    character: Option<&crate::character_view::Receipt>,
) -> Option<u32> {
    let character = character?;
    if !snapshot.ready || snapshot.sim.as_ref()?.sim_id != character.identity.sim_id {
        return None;
    }
    character.body_profile.clothing_preference
}
fn current_outfit_slot_packet(outfits:&[external_cas_tray::OutfitAppearance],selected:Option<usize>,current_category:Option<u32>,current_index:Option<u32>)->Result<HostValue,String>{
    let outfit=if let Some(index)=selected {
        outfits.get(index).ok_or("Selected native outfit index is absent")?
    }else{
        let category=current_category.ok_or("Native current outfit category is absent")?;
        let index=current_index.ok_or("Native current outfit index is absent")? as usize;
        let mut candidates=outfits.iter().filter(|outfit|outfit.category==Some(category)&&outfit.category_index==index);
        let outfit=candidates.next().ok_or("Native current outfit is absent")?;
        if candidates.next().is_some(){return Err("Native current outfit is ambiguous".into());}
        outfit
    };
    let category=outfit.category.ok_or("Selected native outfit has no category")? as i32;
    let index=u8::try_from(outfit.category_index).map_err(|_|"Selected category-relative outfit index exceeds the native map range")?;
    Ok(HostValue::Object(BTreeMap::from([
        ("outfit_type".into(),HostValue::Number(f64::from(category))),
        ("outfit_index".into(),HostValue::Number(f64::from(index))),
    ])))
}
fn diagnostic_value(value: &HostValue) -> serde_json::Value {
    use serde_json::json;
    match value {
        HostValue::Undefined => json!({"kind":"undefined"}),
        HostValue::Null => json!({"kind":"null"}),
        HostValue::Bool(v) => json!({"kind":"bool","value":v}),
        HostValue::Number(v) => json!({"kind":"number","value":v}),
        HostValue::String(v) => json!({"kind":"string","value":v}),
        HostValue::List(v) => {
            json!({"kind":"list","value":v.iter().map(diagnostic_value).collect::<Vec<_>>()})
        }
        HostValue::Object(v) => {
            json!({"kind":"object","value":v.iter().map(|(k,v)|(k.clone(),diagnostic_value(v))).collect::<serde_json::Map<_,_>>()})
        }
        HostValue::Avm2Handle(_) => json!({"kind":"unsupported-vm-identity"}),
    }
}
/// An actual app-owned scene registry entry. Its ID never refers to a running
/// game object; original controls use it only to resolve this rendered scene.
struct SceneBinding {
    identity: crate::character_view::Identity,
    id: u64,
    rig_sha256: [u8; 32],
    bones: BTreeMap<String, usize>,
    globals: Vec<external_cas_animation::Matrix4>,
}
pub struct State {
    render: RenderState,
    actor: Option<Actor>,
    config: Arc<dyn Fn() -> HostConfig + Send + Sync>,
    source_locale: String,
    gpu: SharedGpu,
    wake: Arc<dyn Fn() + Send + Sync>,
    sources: Option<Arc<crate::character_view::Sources>>,
    source_receiver: Option<mpsc::Receiver<Result<SourceProviders, String>>>,
    source_cancel: Arc<AtomicBool>,
    provider_report: serde_json::Value,
    source_progress: Arc<RwLock<String>>,
    trait_registry: Option<Arc<crate::available_traits::TraitRegistrySnapshot>>,
    preference_items:Option<crate::preference_items::Selection>,
    preference_issue:Option<String>,
    trait_cache: serde_json::Value,
    trait_publisher: Option<crate::trait_registry_disk::Publisher>,
    phase_start: Instant,
    source_setup_ms: Option<f64>,
    actor_phases: Vec<(String,f64)>,
    first_source_frame_ms: Option<f64>,
    packs: Option<crate::pack_capabilities::Registry>,
    snapshot_dumped: bool,
    editor_key: Option<EditorKey>,
    editor_snapshot: EditorSnapshot,
    actions: Vec<ActionRequest>,
    camera_areas: external_cas_source_ui::camera_areas::CameraAreaState,
    selector_ready_revision: Option<u64>,
    portrait_pending: Option<skewer_event::SkewerRefresh>,
    portrait_attempt: Option<u64>,
    portrait_in_flight: Option<u64>,
    portrait_result: Option<Result<(),String>>,
    portrait_resolved: u32,
    portrait_completed: u32,
    scene: Option<SceneBinding>,
    next_scene_id: u64,
    display_bindings: BTreeMap<u64, display_bindings::DisplayBindingRequest>,
    binding_issues: BTreeSet<String>,
    binding_identity_mismatches: Vec<serde_json::Value>,
    binding_waiting_for_pointer: usize,
    pending_updates: VecDeque<(String, HostValue)>,
    source_ready: bool,
    images: Arc<crate::static_icons::ScopeProxy>,
    portrait: Option<Arc<crate::hub::source_portrait::Portrait>>,
    pending_input: Vec<UiInput>,
    keyboard: source_input::Keyboard,
    release_input: Vec<UiInput>,
    texture: Option<egui::TextureId>,
    frame: Option<UiFrame>,
    in_flight: bool,
    pub loading: bool,
    pub status: String,
    pub error: Option<String>,
    report: serde_json::Value,
    ticks: u64,
}
impl State {
    pub fn start(
        render: RenderState,
        ctx: egui::Context,
        provider: PathBuf,
        root: String,
        locale: String,
        string_provider: PathBuf,
        movie_overrides: Vec<external_cas_fidelity::installed::SourcePin>,
    ) -> Self {
        let gpu = SharedGpu {
            instance: render.instance.clone(),
            adapter: render.adapter.clone(),
            device: render.device.clone(),
            queue: render.queue.clone(),
            target_format: wgpu::TextureFormat::Rgba8Unorm,
        };
        let images = Arc::new(crate::static_icons::ScopeProxy::default());
        let host_images = images.clone();
        let source_locale=locale.clone();
        let config = Arc::new(move || HostConfig {
            provider: provider.clone(),
            root: root.clone(),
            locale: locale.clone(),
            string_providers: vec![string_provider.clone()],
            string_bank: None,
            expected_ui_pins: None,
            movie_overrides: movie_overrides.clone(),
            trope_global_provider: None,
            occult_tracker_provider: None,
            preference_tuning: None,
            trope_item_providers: vec![],
            menu_provider: None,
            static_images: Some(host_images.clone()),
            appearance_query: Some(crate::original_appearance::reply),
            static_data_providers: Default::default(),
            static_replies: BTreeMap::from([
                ("GetGameState".into(), HostValue::Number(983016380.)),
                (
                    "IsGameClient".into(),
                    bootstrap::original_pc_client_context(),
                ),
                ("CasGetCASEditMode".into(), HostValue::Number(0.)),
                // These are facts of the external application's current
                // workflow/capabilities, independent of any EA account state.
                ("CasIsFullEditingEnabled".into(), HostValue::Bool(true)),
                ("GetIsGalleryDisabled".into(), HostValue::Bool(true)),
                // External CAS has no timed-product-trial subsystem. This is
                // this editor's known runtime state, not an EA account query.
                ("GetRunningTrialsProductIds".into(), HostValue::List(vec![])),
            ]),
            sourced_replies: BTreeMap::new(),
            required_before_first_frame: [
                "CASGetSimInfo".into(),
                bootstrap::TRAIT_DATA_RECORDS_KEY.into(),
                trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY.into(),
            ]
            .into_iter()
            .collect(),
            configure_runtime: if root == "UIContainer" {
                Some(Box::new(|runtime| {
                    runtime.configure_player(|player| {
                        player.set_source_gfx_early_class_publication(true);
                        player.set_source_gfx_soft_public_reads(true);
                        player.set_source_gfx_drop_excess_as3_args(true);
                        player.set_source_gfx_loader_content_detach(true);
                        player.set_source_gfx_missing_label_no_scene(true);
                        player.set_source_gfx_missing_initial_visibility(true);
                        player.set_source_gfx_max_call_depth(Some(128))?;
                        Ok(())
                    })
                }))
            } else {
                None
            },
        });
        let initial = EditorSnapshot::default();
        Self {
            render,
            actor: None,
            error: None,
            config,
            source_locale,
            gpu,
            wake: Arc::new(move || ctx.request_repaint()),
            sources: None,
            source_receiver: None,
            source_cancel: Arc::new(AtomicBool::new(false)),
            provider_report: serde_json::json!({}),
            source_progress: Arc::new(RwLock::new(String::new())),
            trait_registry: None,
            preference_items:None,
            preference_issue:None,
            trait_cache: serde_json::json!({}),
            trait_publisher: None,
            phase_start: Instant::now(),
            source_setup_ms: None,
            actor_phases: vec![],
            first_source_frame_ms: None,
            packs: None,
            snapshot_dumped: false,
            editor_key: None,
            editor_snapshot: initial,
            actions: vec![],
            camera_areas: Default::default(),
            selector_ready_revision: None,
            portrait_pending: None,
            portrait_attempt: None,
            portrait_in_flight: None,
            portrait_result: None,
            portrait_resolved: 0,
            portrait_completed: 0,
            scene: None,
            next_scene_id: 1,
            display_bindings: BTreeMap::new(),
            binding_issues: BTreeSet::new(),
            binding_identity_mismatches: Vec::new(),
            binding_waiting_for_pointer: 0,
            pending_updates: VecDeque::new(),
            source_ready: false,
            images,
            portrait: None,
            pending_input: vec![],
            keyboard: Default::default(),
            release_input: vec![],
            texture: None,
            frame: None,
            in_flight: false,
            loading: true,
            status: "Waiting for the verified Sim resource scopeâ€¦".into(),
            report: serde_json::json!({}),
            ticks: 0,
        }
    }
    pub fn update_scene(&mut self, identity: Option<&crate::character_view::Identity>,
        rig: Option<&external_cas_animation::Rig>, globals: &[external_cas_animation::Matrix4])
    {
        let valid = identity.zip(rig).filter(|(_, rig)| !rig.bones.is_empty()
            && rig.bones.len() == globals.len()
            && globals.iter().all(|matrix| matrix.validate_affine().is_ok()));
        let Some((identity, rig)) = valid else {
            self.scene = None;
            self.display_bindings.clear();
            return;
        };
        if let Some(scene) = self.scene.as_mut().filter(|scene| scene.identity == *identity && scene.rig_sha256 == rig.sha256) {
            scene.globals.clone_from_slice(globals);
            return;
        }
        let bones = rig.bones.iter().enumerate().map(|(index,bone)| (bone.name.clone(),index)).collect::<BTreeMap<_,_>>();
        if bones.len() != rig.bones.len() || bones.contains_key("") { self.scene=None; self.display_bindings.clear(); return; }
        let Some(next) = self.next_scene_id.checked_add(1) else { self.scene=None; return; };
        let id=self.next_scene_id;
        self.next_scene_id=next;
        self.scene=Some(SceneBinding {identity:identity.clone(),id,rig_sha256:rig.sha256,bones,globals:globals.to_vec()});
        self.display_bindings.clear();
    }
    pub(crate) fn accept_portrait(&mut self, portrait:crate::hub::source_portrait::Portrait) {
        self.portrait=Some(Arc::new(portrait));
        self.bind_portrait();
    }
    fn plan_portrait(&mut self, draft:Option<&external_cas_tray::ProjectDraft>, save_roster:Option<&external_cas_tray::ProjectDraft>) {
        let revision=self.editor_snapshot.revision;
        if self.portrait_attempt==Some(revision) || self.portrait_in_flight.is_some()
            || !self.editor_snapshot.ready || !self.source_ready || self.selector_ready_revision.is_none() {return}
        if self.editor_snapshot.action_services.contains("CasSelectSim") {
            let Some(draft) = draft else { return };
            let (Some(scene), Some(sim)) = (&self.scene, &self.editor_snapshot.sim) else { return };
            let Some(HostValue::Object(appearance)) = self.editor_snapshot.service_replies.get(crate::original_appearance::SNAPSHOT_KEY)
                else { return };
            if scene.identity.sim_id != sim.sim_id || scene.identity.revision != draft.revision()
                || scene.identity.form.is_some() || scene.identity.preview_color.is_some()
                || appearance.get("simRevision") != Some(&HostValue::String(scene.identity.native_sha256.clone()))
            {
                return;
            }
            self.portrait_attempt = Some(revision);
            match crate::household_ui::working_household_refresh(&self.editor_snapshot, draft, save_roster) {
                Ok(request) => self.portrait_pending = Some(request),
                Err(reason) => self.portrait_result = Some(Err(reason)),
            }
            return;
        }
        if self.portrait.is_none() || self.images.portraits.current()!=Some(revision) {return}
        let Some(draft)=draft.filter(|draft|draft.live_source().is_some() || draft.snapshot_source().is_some()) else{return};
        let Some(portrait)=self.portrait.as_ref() else{return};
        if portrait.identity.revision!=draft.revision(){return}
        self.portrait_attempt=Some(revision);
        // The selected record is a single working document. No claims about
        // the remote household, capacity, or related Sims leave this scope.
        const HUMAN:i32=1;
        match crate::household_ui::standalone_portrait_refresh(&self.editor_snapshot,draft,
            revision,HUMAN,&portrait.identity.native_sha256) {
            Ok(request)=>self.portrait_pending=Some(request),
            Err(reason)=>self.portrait_result=Some(Err(reason)),
        }
    }
    fn bind_portrait(&mut self) {
        self.images.portraits.clear();
        if !self.editor_snapshot.ready || !self.images.ready() {return}
        let (Some(portrait),Some(sim),Some(scene))=(&self.portrait,&self.editor_snapshot.sim,&self.scene)else{return};
        if portrait.identity!=scene.identity || portrait.identity.sim_id!=sim.sim_id
            || portrait.identity.form.is_some() || portrait.identity.preview_color.is_some()
            || sim.observed_fields.get("occultLayer")!=Some(&HostValue::Number(0.)) {return}
        let Some(HostValue::Object(packet))=self.editor_snapshot.service_replies.get(crate::original_appearance::SNAPSHOT_KEY) else{return};
        if packet.get("simRevision")!=Some(&HostValue::String(portrait.identity.native_sha256.clone())) {return}
        if let Err(reason)=self.images.portraits.bind(portrait.clone(),self.editor_snapshot.revision){
            self.binding_issues.insert(reason);
        }
    }
    pub fn update_editor(
        &mut self,
        draft: Option<&external_cas_tray::ProjectDraft>,
        save_roster: Option<&external_cas_tray::ProjectDraft>,
        slot: Option<usize>,
        busy: bool,
        character: Option<&crate::character_view::Receipt>,
    ) {
        let key = EditorKey {
            files: draft
                .map(|d| d.documents().iter().map(|f| f.sha256.clone()).collect())
                .unwrap_or_default(),
            save_source: draft.and_then(|draft| draft.save_source()).cloned(),
            save_roster_source: save_roster.and_then(|draft| draft.save_source()).cloned(),
            native_slot_owner: draft.and_then(|draft| slot.and_then(|slot| draft.slot_at(slot)))
                .map(|slot| (slot.sim_id, slot.native_sim_sha256.clone())),
            revision: draft.map(|d| d.revision()),
            slot,
            busy,
            image_generation: self.images.generation(),
            scene_id: self.scene.as_ref().map(|scene|scene.id),
        };
        if self.editor_key.as_ref() == Some(&key) {
            self.plan_portrait(draft, save_roster);
            return;
        }
        self.portrait_pending=None;
        self.portrait_result=None;
        self.portrait_attempt=None;
        self.images.portraits.clear();
        let result = (|| -> Result<EditorSnapshot, String> {
            let mut snapshot = EditorSnapshot {
                revision: self
                    .editor_snapshot
                    .revision
                    .checked_add(1)
                    .ok_or("Editor UI revision exhausted")?,
                ..Default::default()
            };
            if let Some(draft) = draft {
                let household = draft
                    .documents()
                    .iter()
                    .find_map(|d| match &d.summary {
                        external_cas_tray::DocumentSummary::Household(h) => Some(h),
                        _ => None,
                    });
                let slots = draft.slots().map_err(|e| e.to_string())?;
                let index = slot
                    .and_then(|s| slots.get(s))
                    .map(|s| s.sim_index)
                    .unwrap_or(0);
                // A standalone capture can supply UI metadata without
                // impersonating the game's active household or its history.
                let standalone = draft.standalone_metadata().map_err(|e|e.to_string())?;
                let native = draft.appearance().map_err(|e| e.to_string())?.into_iter()
                    .find(|member| member.sim_index == index).ok_or("Selected native appearance is absent")?;
                let saved = draft.save_source().map(|_| crate::household_ui::saved_member_metadata(draft, &native)).transpose()?;
                let metadata = match (household, standalone.as_ref(), saved.as_ref(), index) {
                    (Some(h), None, None, i) => h.sims.get(i).ok_or("Selected native Sim metadata is absent")?,
                    (None, Some(sim), None, 0) | (None, None, Some(sim), _) => sim,
                    _ => return Err("Selected draft has no unique verified native Sim".into()),
                };
                let sim_id = metadata
                    .sim_id
                    .ok_or("Selected native Sim identity is absent")?;
                if native.sim_id != sim_id {
                    return Err("Draft Sim identity and appearance disagree".into());
                }
                let mut observed_fields = BTreeMap::new();
                if let Some(id) = metadata.household_id {
                    observed_fields.insert("householdId".into(), HostValue::String(id.to_string()));
                }
                if let Some(occult) = native.occult_types {
                    observed_fields.insert(
                        "allOccultTypes".into(),
                        HostValue::Number(f64::from(occult)),
                    );
                }
                let verified_character = character.filter(|c| {
                    c.identity.sim_id == native.sim_id
                        && (c.identity.native_sha256 == native.base.native.sha256
                            || c.identity.preview_color.as_ref().is_some_and(|p| {
                                p.slot.sim_id == native.sim_id
                                    && p.slot.native_sim_sha256 == native.base.native.sha256
                            }))
                        && c.identity.revision == draft.revision()
                });
                if let Some(character) = verified_character {
                    let current = &native.base.native;
                    if let Ok(Some(aspiration)) = external_cas_source_ui::actor::aspiration_identity::primary_aspiration(
                        &current.bytes,
                        &current.sha256,
                        current.fields.iter().map(|field| (field.number, field.wire, field.payload_range.clone())),
                    ) {
                        observed_fields.insert("aspiration".into(), aspiration);
                    }
                    if let Some(scene) = self.scene.as_ref().filter(|scene| scene.identity == character.identity) {
                        snapshot.service_replies.insert("CasGetSimSceneObjectId".into(), HostValue::String(scene.id.to_string()));
                        snapshot.action_services.extend(["BindDisplayObject".into(),"UnbindDisplayObject".into()]);
                    }
                    if let Some((document,_pin)) = character.body_profile.document.as_ref()
                        .zip(character.body_profile.selected_pin.as_ref())
                        .filter(|(_,pin)| character.source_pins.iter().any(|source| source.key == pin.key
                            && source.provider_path == pin.provider_path && source.ordinal == pin.ordinal
                            && source.index_sha256 == pin.index_sha256 && source.payload_sha256 == pin.payload_sha256))
                    {
                        // The selected native body's pinned source owns these
                        // options. No extra discovery or authored UI defaults.
                        if let Ok(packet)=gender_options::project(document) {
                            snapshot.service_replies.insert("CasGetGenderOptionsData".into(),packet);
                        }
                    }
                    // Imported-editor working traits are the complete observed
                    // selected native Sim vector, including unknown/nonpersonality IDs.
                    // This does not claim a running-game tracker or override.
                    if let Ok(packet)=equipped_traits::project(character.traits.native_ids.as_deref()) {
                        snapshot.service_replies.insert("CasGetEquippedTraits".into(),packet);
                    }
                    if let (Some(registry),Some(packs),Some(groups),Some(working),Some(age),Some(gender),Some(species),Some(occults)) = (
                        self.trait_registry.as_ref(),self.packs.as_ref(),
                        character.sim_info_ui.supporting_resources.iter().find(|resource|resource.pin.key==crate::trait_groups_ui::KEY.to_string()),
                        character.traits.native_ids.as_deref(),native.age,native.gender,native.extended_species,native.occult_types)
                    {
                        // External CAS owns this imported working context; no
                        // running game's tracker/override/account is inferred.
                        let packet=crate::trait_catalog_ui::packet(registry,groups,sim_id,
                            crate::trait_catalog_ui::EligibilityContext{age_gender:age|gender,species,occult_flags:occults},working,packs)
                            .map_err(|error|format!("Original trait controls cannot be projected: {error}"))?;
                        snapshot.service_replies.insert(trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY.into(),packet);
                    }
                    if let Some(resource)=character.sim_info_ui.supporting_resources.iter().find(|resource|resource.pin.key==crate::trait_groups_ui::KEY.to_string()) {
                        if character.source_pins.iter().any(|pin|pin.key==resource.pin.key
                            && pin.provider_path==resource.pin.provider_path && pin.ordinal==resource.pin.ordinal
                            && pin.index_sha256==resource.pin.index_sha256 && pin.payload_sha256==resource.pin.payload_sha256)
                        {
                            if let Ok(packet)=crate::trait_groups_ui::project(&resource.document,&resource.original_bytes,&AtomicBool::new(false)) {
                                snapshot.service_replies.insert(crate::trait_groups_ui::SERVICE.into(),packet);
                            }
                        }
                    }
                    for (name, value) in &character.sim_info_ui.additional_fields {
                        if let Some(previous) = observed_fields.insert(name.clone(), value.clone())
                        {
                            if previous != *value {
                                return Err(format!(
                                    "Verified Sim UI projections conflict on {name}"
                                ));
                            }
                        }
                    }
                }
                let selected_form = verified_character.and_then(|c| c.selected_form.as_ref());
                if let (Some(character),Some(form))=(verified_character,selected_form) {
                    let appearance=if form.alternate {
                        form.occult_form_index.and_then(|index|native.occult_forms.get(index))
                    }else{Some(&native.base)};
                    if let Some(appearance)=appearance {
                        use external_cas_tray::saves::SaveFormSelector;
                        let selector=match character.identity.form {
                            Some(index) if appearance.occult_form_index==Some(index) && form.alternate=>
                                SaveFormSelector::Occult{index,occult_type:appearance.occult_type},
                            None if !form.alternate=>SaveFormSelector::Base,
                            _=>return Err("Rendered and selected native forms do not agree".into()),
                        };
                        let outfit_index = character.identity.outfit_index.or(appearance.current_outfit_match);
                        let mut packet=crate::original_appearance::project(
                            &native,&selector,outfit_index,observed_fields.get("physiqueValues"))?;
                        if let Some(hair) = &character.sim_info_ui.head_hair_source {
                            // The typed resource was produced and pinned by the
                            // character worker. A changed tab, preview or outfit
                            // leaves the answer unavailable for this snapshot.
                            if hair.verify_receipt(character).is_ok() {
                                let _ = crate::original_appearance::attach_head_hair_color(&mut packet, &hair.color);
                            }
                        }
                        snapshot.service_replies.insert(crate::original_appearance::SNAPSHOT_KEY.into(),packet);
                        if let Some(swatch) = character.sim_info_ui.selected_skin_swatch.as_ref()
                            .filter(|swatch| swatch.sim_id == native.sim_id
                                && swatch.native_form_sha256 == appearance.native.sha256
                                && character.source_pins.iter().any(|pin| pin.key == swatch.pin.key
                                    && pin.provider_path == swatch.pin.provider_path && pin.ordinal == swatch.pin.ordinal
                                    && pin.index_sha256 == swatch.pin.index_sha256 && pin.payload_sha256 == swatch.pin.payload_sha256))
                        {
                            snapshot.service_replies.insert(crate::selected_swatch_ui::SERVICE_NAME.into(), swatch.payload.clone());
                        }
                        if let Ok(packet)=current_outfit_slot_packet(&appearance.outfits,character.identity.outfit_index,
                            native.current_outfit_category,native.current_outfit_index) {
                            snapshot.service_replies.insert("CasGetCurrSimOutfitSlot".into(),packet);
                        }
                    }
                }
                if let Some(form) = selected_form {
                    observed_fields.insert(
                        "occultLayer".into(),
                        HostValue::Number(if form.alternate { 1. } else { 0. }),
                    );
                }
                snapshot.sim = Some(ObservedSimInfo {
                    sim_id,
                    first_name: metadata.first_name.clone(),
                    last_name: metadata.last_name.clone(),
                    age: native.age,
                    gender: native.gender,
                    species_type: native.extended_species,
                    observed_fields,
                });
                snapshot.menu_context = Some(menus::CriterionContext {
                    age_gender: native
                        .age
                        .zip(native.gender)
                        .map(|(age, gender)| age | gender),
                    species: native.extended_species.and_then(|v| i32::try_from(v).ok()),
                    occult_flags: native.occult_types,
                    authorized_asset_packs: self
                        .packs
                        .as_ref()
                        .filter(|p| p.indexed_scope_complete)
                        .map(|p| p.authorized_asset_pack_ids.clone()),
                    active_occult_form: selected_form.and_then(|form| {
                        menus::active_occult_form(
                            Some(form.alternate),
                            form.native_alternate_available,
                            form.occult_type,
                        )
                        .ok()
                    }),
                    booleans: BTreeMap::from([
                        ("is_new_sim".into(), false),
                        ("is_mannequin".into(), false),
                        ("is_full_edit_mode".into(), true),
                    ]),
                    ..Default::default()
                });
                snapshot.ready = !busy
                    && verified_character.is_some()
                    && self.actor.is_some()
                    && self.images.ready()
                    && self.error.is_none();
                if snapshot.ready {
                    let family=crate::household_ui::original_household_replies(&snapshot,draft,&native)?;
                    snapshot.service_replies.extend(family);
                    if let Some(roster) = save_roster
                        && let Ok((_, count)) = crate::household_ui::working_save_count(roster, draft, &native)
                    {
                        snapshot.service_replies.insert("CASGetNumSimsInFamily".into(), count);
                    }
                    if matches!(snapshot.service_replies.get("CASGetNumSimsInFamily"),
                        Some(HostValue::Object(count)) if matches!(count.get("numSims"), Some(HostValue::Number(size)) if *size >= 2.0))
                    {
                        snapshot.action_services.insert("CasSelectSim".into());
                    }
                    snapshot.action_services.extend(external_cas_source_ui::camera_areas::SERVICES.map(str::to_owned));
                }
                if !busy && draft.can_undo() {
                    snapshot.action_services.insert("CasNavigationUndo".into());
                }
                if !busy && draft.can_redo() {
                    snapshot.action_services.insert("CasNavigationRedo".into());
                }
            }
            if snapshot.ready {
                if let Some(character) = character {
                    let mut records=character.sim_info_ui.trait_records.clone();
                    if let (Some(items),Some(context),Some(working),Some(packs))=
                        (self.preference_items.as_ref(),snapshot.menu_context.as_ref(),
                         character.traits.native_ids.as_deref(),self.packs.as_ref()) &&
                        packs.indexed_scope_complete &&
                        let (Some(age_gender),Some(species),Some(occult_flags))=
                            (context.age_gender,context.species,context.occult_flags) {
                        let selected=crate::trait_catalog_ui::EligibilityContext{
                            age_gender,species:u32::try_from(species).map_err(|_|"Invalid native species")?,occult_flags};
                        let (available,equipped)=items.project(selected,working,&mut records)?;
                        snapshot.service_replies.insert(crate::preference_items::AVAILABLE.into(),available);
                        snapshot.service_replies.insert(crate::preference_items::EQUIPPED.into(),equipped);
                    }
                    snapshot.service_replies.insert(bootstrap::TRAIT_DATA_RECORDS_KEY.into(),HostValue::Object(records));
                }
            }
            if snapshot.ready {
                if let Some(packet) = character.and_then(|c| c.cheat_sheet.packet.as_ref()) {
                    snapshot
                        .service_replies
                        .insert("GetCheatSheetTuning".into(), packet.clone());
                }
            }
            // A partial household card cannot populate the original
            // HouseholdData fields. Avoid coercing missing values to defaults.
            if let Some(preference) = verified_preference(&snapshot, character) {
                snapshot.service_replies.insert(
                    "GetSimClothingGenderPreference".into(),
                    HostValue::Number(f64::from(preference)),
                );
            }
            if snapshot.ready && snapshot.service_replies.contains_key(trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY) && !self.snapshot_dumped {
                if let Some(path) = std::env::var_os("EXTERNAL_CAS_UI_SNAPSHOT_PATH") {
                    use std::io::Write;
                    let path = PathBuf::from(path);
                    let menu=snapshot.menu_context.as_ref().map(|c|serde_json::json!({
                        "age_gender":c.age_gender,"species":c.species,"occult_flags":c.occult_flags,
                        "active_occult_form":c.active_occult_form,"booleans":c.booleans,"available_packs":c.available_packs,"authorized_asset_packs":c.authorized_asset_packs
                    }));
                    let data = serde_json::json!({"private":true,"revision":snapshot.revision,"ready":snapshot.ready,
                        "sim":snapshot.sim.as_ref().map(|s|s.packet().map(|p|diagnostic_value(&p))).transpose()?,
                        "menu_context":menu,"service_replies":snapshot.service_replies.iter().map(|(k,v)|(k.clone(),diagnostic_value(v))).collect::<serde_json::Map<_,_>>(),
                        "action_services":snapshot.action_services,"providers":self.provider_report});
                    let result = (|| -> Result<(), String> {
                        if !path.is_absolute() {
                            return Err("Diagnostic snapshot path must be absolute".into());
                        }
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(path)
                            .map_err(|e| e.to_string())?;
                        file.write_all(
                            &serde_json::to_vec_pretty(&data).map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())
                    })();
                    if let Err(error) = result {
                        eprintln!("Original UI private snapshot diagnostic failed: {error}");
                    }
                }
                self.snapshot_dumped = true;
            }
            if let Some(actor) = &self.actor {
                actor.publish(snapshot.clone())?;
            }
            Ok(snapshot)
        })();
        match result {
            Ok(snapshot) => {
                self.pending_input.clear();
                self.keyboard.release(&mut self.release_input);
                self.frame = None;
                if let Some(id) = self.texture.take() {
                    self.render.renderer.write().free_texture(&id);
                }
                self.pending_updates.clear();
                if let Some(sim) = &snapshot.sim {
                    match sim.packet() {
                        Ok(packet) => self
                            .pending_updates
                            .push_back(("CASSetSimInfo".into(), packet)),
                        Err(error) => {
                            self.error = Some(error);
                            return;
                        }
                    }
                }
                if snapshot.ready && snapshot.service_replies.get("CasGetCurrSimOutfitSlot")
                    != self.editor_snapshot.service_replies.get("CasGetCurrSimOutfitSlot") {
                    if let Some(HostValue::Object(slot))=snapshot.service_replies.get("CasGetCurrSimOutfitSlot") {
                        if let Some(HostValue::Number(category))=slot.get("outfit_type") {
                            // Original OnSetSimOutfitInfo consumes the category
                            // Int directly, including same-Sim outfit switches.
                            self.pending_updates.push_back(("CASSetSimOutfitInfo".into(),HostValue::Number(*category)));
                        }
                    }
                }
                for (message, service) in [
                    ("CasUndoEnabled", "CasNavigationUndo"),
                    ("CasRedoEnabled", "CasNavigationRedo"),
                ] {
                    self.pending_updates.push_back((
                        message.into(),
                        HostValue::Bool(
                            snapshot.ready && snapshot.action_services.contains(service),
                        ),
                    ));
                }
                self.editor_snapshot = snapshot;
                self.editor_key = Some(key);
                self.bind_portrait();
            }
            Err(error) => {
                self.error = Some(format!(
                    "Original UI editor data failed validation: {error}"
                ))
            }
        }
    }
    pub fn take_actions(&mut self) -> Vec<ActionRequest> {
        std::mem::take(&mut self.actions)
    }
    pub fn update_sources(&mut self, source: Option<Arc<crate::character_view::Sources>>) {
        let unchanged = match (&self.sources, &source) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if unchanged {
            return;
        }
        self.source_cancel.store(true, Ordering::Relaxed);
        self.source_receiver = None;
        self.actor = None;
        self.portrait_pending=None;
        self.portrait_attempt=None;
        self.portrait_in_flight=None;
        self.portrait_result=None;
        self.portrait_resolved=0;
        self.portrait_completed=0;
        self.portrait=None;
        self.images.portraits.clear();
        self.sources = source.clone();
        self.source_ready = false;
        self.in_flight = false;
        self.loading = true;
        self.pending_input.clear();
        self.keyboard.release(&mut self.release_input);
        self.pending_updates.clear();
        self.actions.clear();
        self.camera_areas=Default::default();
        self.selector_ready_revision=None;
        self.display_bindings.clear();
        self.binding_issues.clear();
        self.binding_identity_mismatches.clear();
        self.binding_waiting_for_pointer = 0;
        self.frame = None;
        if let Some(id) = self.texture.take() {
            self.render.renderer.write().free_texture(&id);
        }
        self.editor_key = None;
        self.error = None;
        self.ticks = 0;
        self.report = serde_json::json!({});
        self.packs = None;
        self.trait_registry = None;
        self.preference_items=None;
        self.preference_issue=None;
        self.trait_cache=serde_json::json!({});
        self.trait_publisher=None;
        self.phase_start=Instant::now();
        self.source_setup_ms=None;
        self.actor_phases.clear();
        self.first_source_frame_ms=None;
        if let Ok(mut progress)=self.source_progress.write(){progress.clear();}
        if let Err(error) = self
            .images
            .set(source.clone().map(|s| s as Arc<dyn StaticImageResolver>))
        {
            self.error = Some(error);
            return;
        }
        let Some(source) = source else {
            self.status = "Waiting for the verified Sim resource scopeâ€¦".into();
            return;
        };
        self.status = "Resolving original CAS menus and metadataâ€¦".into();
        self.source_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.source_cancel.clone();
        let wake = self.wake.clone();
        let (tx, rx) = mpsc::channel();
        let progress=self.source_progress.clone();
        let locale=self.source_locale.clone();
        self.source_receiver = Some(rx);
        if let Err(error) = std::thread::Builder::new()
            .name("external-cas-ui-sources".into())
            .spawn(move || {
                let result = source_providers(&source, &cancel, &locale, &|message| {
                    if let Ok(mut current)=progress.write(){*current=message;}
                    wake();
                });
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(result);
                    wake();
                }
            })
        {
            self.source_receiver = None;
            self.error = Some(format!(
                "Original interface source worker could not start: {error}"
            ));
            self.loading = false;
        }
    }
    fn poll_source_setup(&mut self) {
        let result = match self.source_receiver.as_ref().map(|r| r.try_recv()) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err("Original interface source worker disconnected".into())
            }
            _ => {
                if let Ok(progress)=self.source_progress.read(){if !progress.is_empty(){self.status=progress.clone();}}
                return;
            },
        };
        self.source_receiver = None;
        let providers = match result {
            Ok(providers) => providers,
            Err(error) => {
                self.error = Some(error);
                self.loading = false;
                return;
            }
        };
        self.packs = Some(providers.packs);
        self.trait_registry = Some(providers.traits);
        match providers.preference_items {
            Ok(items)=>{self.preference_items=Some(items);self.preference_issue=None;},
            Err(reason)=>{self.preference_items=None;self.preference_issue=Some(reason);},
        }
        self.trait_cache=providers.trait_cache;
        self.trait_publisher=providers.trait_publisher;
        self.source_setup_ms=Some(providers.setup_ms);
        let mut config = (self.config)();
        config.menu_provider = Some(providers.menu);
        config.trope_global_provider = Some(providers.trope_global);
        config.occult_tracker_provider=Some(providers.occult_tracker);
        config.trope_item_providers = providers.trope_items;
        config.static_data_providers = providers.metadata;
        config.string_bank=Some(providers.strings.bank);
        config.preference_tuning=Some(providers.preferences.snapshot);
        let skin_tone=providers.skin_tone;
        config.sourced_replies.insert(crate::skin_tone_ui::SERVICE_NAME.into(),SourcedStaticReply {
            value:skin_tone.payload,
            source_pin:external_cas_fidelity::installed::SourcePin {
                key:crate::skin_tone_ui::RESOURCE_KEY,provider_path:skin_tone.pin.provider_path,
                ordinal:skin_tone.pin.ordinal,index_sha256:skin_tone.pin.index_sha256,payload_sha256:skin_tone.pin.payload_sha256,
            },
        });
        self.provider_report = serde_json::json!({"provider":config.provider,"root":config.root,"locale":config.locale,"scoped_strings":providers.strings.receipt,"preferences":providers.preferences.receipt,
            "preference_items":self.preference_items.as_ref().map(|items|items.receipt()),"preference_issue":self.preference_issue,
            "strings":config.string_providers,"menu":config.menu_provider,"trope_global":config.trope_global_provider,"occult_tracker":config.occult_tracker_provider,
            "trope_items":config.trope_item_providers,"metadata":config.static_data_providers.iter().map(|(kind,path)|serde_json::json!({"kind":format!("{kind:?}"),"path":path})).collect::<Vec<_>>(),
            "static_replies":config.static_replies.iter().map(|(k,v)|(k.clone(),diagnostic_value(v))).collect::<serde_json::Map<_,_>>()});

        match Actor::spawn(
            self.gpu.clone(),
            config,
            self.editor_snapshot.clone(),
            self.wake.clone(),
        ) {
            Ok(actor) => {
                self.camera_areas=Default::default();
                self.selector_ready_revision=None;
                self.actor = Some(actor);
                self.actor_phases.push(("worker_started".into(),self.phase_start.elapsed().as_secs_f64()*1000.));
                self.editor_key = None;
                self.status = "Preparing the original CAS interfaceâ€¦".into();
            }
            Err(error) => {
                self.error = Some(error);
                self.loading = false;
            }
        }
    }
    fn binding_placements(
        &mut self,
        viewport: &crate::viewport::Viewport,
        pointer: Option<[f64; 2]>,
    ) -> Vec<display_bindings::BindingPlacement> {
        use crate::scene_binding_check::{BindingAnchor, SCENE_ID_MISMATCH, resolve_binding_anchor};
        use display_bindings::DisplayBindingOperation;
        self.binding_identity_mismatches.clear();
        self.binding_waiting_for_pointer = 0;
        let scene = self.scene.as_ref();
        let scene_id = scene.map(|scene| scene.id.to_string());
        let mut placements=Vec::with_capacity(self.display_bindings.len());
        for request in self.display_bindings.values() {
            if request.snapshot_revision > self.editor_snapshot.revision {continue;}
            let DisplayBindingOperation::Bind {display_object,object_id,attach_point,world_offset,view_offset,screen_offset,..}=&request.operation else {continue;};
            let projection = match resolve_binding_anchor(&request.operation, scene_id.as_deref(), pointer) {
                Ok(BindingAnchor::Mouse { viewport_fraction: Some(at), .. }) => Ok(Some(at)),
                Ok(BindingAnchor::Mouse { viewport_fraction: None, .. }) => {
                    self.binding_waiting_for_pointer += 1;
                    continue;
                }
                Ok(BindingAnchor::Scene { attach_point, view_offset }) => (|| {
                    let scene = scene.ok_or(SCENE_ID_MISMATCH)?;
                    let anchor = if let Some(name) = attach_point {
                        let index = *scene.bones.get(name).ok_or_else(|| format!("Original binding bone {name} is absent from this actual rig"))?;
                        scene.globals[index].transform_point([0.; 3])
                    } else {
                        [0.; 3]
                    };
                    let world = viewport.model_world(anchor);
                    if view_offset == [0.; 3] { viewport.project_world(world) }
                    else { viewport.project_world_with_view_offset(world, view_offset) }
                })(),
                Err(reason) => {
                    if reason == SCENE_ID_MISMATCH && self.binding_identity_mismatches.len() < 16 {
                        let bounded = |value: &Option<String>| value.as_ref().map(|text| text.chars().take(128).collect::<String>());
                        self.binding_identity_mismatches.push(serde_json::json!({
                            "request_id": request.request_id,
                            "request_revision": request.snapshot_revision,
                            "display_object": display_object,
                            "scene_id": scene_id,
                            "object_id": bounded(object_id),
                            "attach_point": bounded(attach_point),
                            "world_offset": world_offset,
                            "view_offset": view_offset,
                            "screen_offset": screen_offset,
                        }));
                    }
                    Err(reason)
                }
            };
            match projection {
                Ok(Some(viewport_fraction))=>placements.push(display_bindings::BindingPlacement {request_id:request.request_id,
                    snapshot_revision:self.editor_snapshot.revision,display_object:*display_object,viewport_fraction}),
                Ok(None)=>{if self.binding_issues.len()<64 {self.binding_issues.insert("Original binding anchor is behind the current camera".into());}},
                Err(issue)=>{if self.binding_issues.len()<64 {self.binding_issues.insert(issue);}},
            }
        }
        placements
    }
    pub fn observe_area(&mut self, event: external_cas_source_ui::camera_areas::CameraAreaEvent) -> Result<(), String> {
        self.camera_areas.observe(event)
    }
    pub fn accepts(&self, request: &ActionRequest) -> bool {
        self.editor_snapshot.ready
            && request.snapshot_revision == self.editor_snapshot.revision
            && self
                .editor_snapshot
                .action_services
                .contains(&request.original.name)
    }
    pub fn release_household_switch(&self, request_id: u64) {
        if let Some(actor) = &self.actor {
            actor.release_household_switch(request_id);
        }
    }
    fn send_pending_update(&mut self) {
        if !self.source_ready || self.in_flight {
            return;
        }
        let Some((name, payload)) = self.pending_updates.pop_front() else {
            if let (Some(actor),Some(refresh))=(&self.actor,self.portrait_pending.take()){
                let revision=refresh.revision;
                if self.images.portraits.current()!=Some(revision) || self.editor_snapshot.revision!=revision {
                    self.portrait_result=Some(Err("Portrait selection changed before delivery".into()));
                    return;
                }
                match actor.try_send(Command::RefreshSimIcons(refresh)) {
                    Ok(())=>self.portrait_in_flight=Some(revision),
                    Err(mpsc::TrySendError::Full(Command::RefreshSimIcons(held)))=>self.portrait_pending=Some(held),
                    Err(mpsc::TrySendError::Disconnected(_))=>self.error=Some("Original interface actor stopped".into()),
                    Err(mpsc::TrySendError::Full(_))=>unreachable!(),
                }
            }
            return;
        };
        let command = Command::SendMessage { name, payload };
        match self.actor.as_ref().map(|a| a.try_send(command)) {
            Some(Ok(())) => {}
            Some(Err(mpsc::TrySendError::Full(Command::SendMessage { name, payload }))) => {
                self.pending_updates.push_front((name, payload))
            }
            Some(Err(mpsc::TrySendError::Disconnected(_))) => {
                self.error = Some("Original interface actor stopped".into())
            }
            Some(Err(mpsc::TrySendError::Full(_))) => unreachable!(),
            None => {}
        }
    }
    pub fn report(&self) -> serde_json::Value {
        let traits=self.trait_registry.as_ref().map(|registry|serde_json::json!({
            "unique_keys":registry.unique_keys,"provider_locators":registry.provider_locators,
            "personality_traits":registry.records.iter().filter(|row|row.state==crate::available_traits::TraitState::Personality).count(),
            "source_qualified":registry.source_qualified,"classification_complete":registry.classification_complete,
            "full_coverage":registry.full_coverage,"retained_raw_bytes":registry.retained_raw_bytes,
            "retained_bytes_conservative":registry.retained_bytes_conservative,"memory_budget":registry.memory_budget,
            "issues":registry.issues}));
        serde_json::json!({"status":self.status,"error":self.error,"actor_thread":true,"ticks":self.ticks,"runtime":self.report,"snapshot_revision":self.editor_snapshot.revision,"observed_sim_present":self.editor_snapshot.sim.is_some(),"supported_actions":self.editor_snapshot.action_services,"authorized_asset_pack_registry":self.packs,"trait_registry":traits,"trait_registry_cache":self.trait_cache,"trait_registry_publication":self.trait_publisher.as_ref().and_then(|publisher|publisher.snapshot()),"trait_pool_ready":self.editor_snapshot.service_replies.contains_key(trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY),"startup_timings":{"source_setup_ms":self.source_setup_ms,"actor_phase_ms_since_source_request":self.actor_phases,"first_source_frame_ms_since_source_request":self.first_source_frame_ms},"scene_bound_controls":self.display_bindings.len(),"scene_binding_issues":self.binding_issues,"scene_binding_identity_mismatches":self.binding_identity_mismatches,"scene_binding_waiting_for_pointer":self.binding_waiting_for_pointer,"scene_id":self.scene.as_ref().map(|scene|scene.id.to_string()),"full_ui_qualified":false})
    }
    pub fn capture_ready(&self) -> bool {
        self.error.is_some() || (!self.loading && self.ticks >= 120)
    }
    pub fn failed(&self) -> bool {
        self.error.is_some()
            || self.report["vm_errors"].as_u64().unwrap_or(0) > 0
            || self.report["unqualified_frame_policies"].as_u64().unwrap_or(0) > 0
            || self.report["unqualified_initial_visibility_policies"].as_u64().unwrap_or(0) > 0
            || self.report["unbound_services"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
            || self.report["lifecycle_errors"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
    }
    fn poll(&mut self) {
        self.poll_source_setup();
        while let Some(Ok(message)) = self.actor.as_ref().map(|a| a.try_recv()) {
            match message {
                ActorEvent::Progress(status) => {
                    if self.actor_phases.len()<32 {self.actor_phases.push((status.clone(),self.phase_start.elapsed().as_secs_f64()*1000.));}
                    self.status=status;
                },
                ActorEvent::Failed(error) => {
                    self.error = Some(error);
                    self.loading = false;
                    self.in_flight = false;
                }
                ActorEvent::WaitingForEditor { revision, missing } => {
                    self.status = format!(
                        "Original interface waiting for verified editor data: {}",
                        missing.join(", ")
                    );
                    self.report["waiting_snapshot_revision"] = serde_json::json!(revision);
                    self.in_flight = false;
                    self.frame = None;
                    if let Some(id) = self.texture.take() {
                        self.render.renderer.write().free_texture(&id);
                    }
                }
                ActorEvent::DisplayBinding(request) => {
                    if request.snapshot_revision == self.editor_snapshot.revision && self.editor_snapshot.ready {
                        let handle=request.operation.display_object();
                        match request.operation {
                            display_bindings::DisplayBindingOperation::Unbind {..}=>{self.display_bindings.remove(&handle);},
                            _ if self.display_bindings.len()<256 || self.display_bindings.contains_key(&handle)=>{self.display_bindings.insert(handle,request);},
                            _=>{self.error=Some("Original scene-bound controls exceeded their budget".into());},
                        }
                    }
                }
                ActorEvent::Action(request) => {
                    if self.actions.len() >= 256 {
                        self.error =
                            Some("Original interface action backlog exceeded its budget".into());
                    } else {
                        self.actions.push(request);
                    }
                }
                ActorEvent::InboundResult { operation, result } => {
                    if operation==skewer_event::MESSAGE {
                        if self.portrait_in_flight.take()!=Some(self.editor_snapshot.revision) {continue}
                        self.portrait_result=Some(result.as_ref().map(|_|()).map_err(Clone::clone));
                    }
                    if let Err(error) = result {
                        let mut errors = self.report["lifecycle_errors"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        if errors.len() < 32 {
                            errors.push(serde_json::json!(format!("{operation}: {error}")));
                        }
                        self.report["lifecycle_errors"] = serde_json::json!(errors);
                    }
                }
                ActorEvent::Frame {
                    frame,
                    status,
                    events,
                    ticks,
                    pins,
                    bootstrap,
                    snapshot_revision,
                } => {
                    self.source_ready = bootstrap.source_root_ready;
                    if snapshot_revision != self.editor_snapshot.revision {
                        self.in_flight = false;
                        continue;
                    }
                    let mut renderer = self.render.renderer.write();
                    if let Some(id) = self.texture {
                        renderer.update_egui_texture_from_wgpu_texture(
                            &self.render.device,
                            &frame.view,
                            wgpu::FilterMode::Linear,
                            id,
                        );
                    } else {
                        self.texture = Some(renderer.register_native_texture(
                            &self.render.device,
                            &frame.view,
                            wgpu::FilterMode::Linear,
                        ));
                    }
                    self.frame = Some(frame);
                    if self.first_source_frame_ms.is_none(){self.first_source_frame_ms=Some(self.phase_start.elapsed().as_secs_f64()*1000.);}
                    self.loading = false;
                    self.in_flight = false;
                    self.ticks = ticks;
                    self.source_ready = bootstrap.source_root_ready;
                    let mut errors = self.report["recent_vm_errors"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    errors.extend(events.iter().filter_map(|e| match e {
                        RuntimeEvent::VmError(s) => Some(serde_json::json!(s)),
                        _ => None,
                    }));
                    if errors.len() > 32 {
                        errors.drain(..errors.len() - 32);
                    }
                    let mut frame_policies=self.report["frame_policy_events"].as_array().cloned().unwrap_or_default();
                    for event in &events {
                        if let RuntimeEvent::Warning(message)=event {
                            if message.starts_with("SOURCE_GFX_UNQUALIFIED_MISSING_LABEL_FRAME_POLICY ") && frame_policies.len()<32 {
                                frame_policies.push(serde_json::json!(message));
                            }
                        }
                    }
                    let mut unavailable = self.report["unavailable_requests"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    for event in &events {
                        if let RuntimeEvent::HostCall {
                            request,
                            reply: HostReply::Unavailable(reason),
                        } = event
                        {
                            if unavailable.len()>=128 {break;}
                            let item = serde_json::json!({"service":request.name,"reason":reason,
                                                         "signature":missing_request_shape(request)});
                            if !unavailable.contains(&item) {
                                unavailable.push(item);
                            }
                        }
                    }
                    let mut denied=self.report.get("image_refusals").and_then(|x|x.as_array()).cloned().unwrap_or_default();
                    let mut lifecycle = self.report["lifecycle_errors"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    for error in &bootstrap.errors {
                        if lifecycle.len() < 32
                            && !lifecycle.iter().any(|e| e.as_str() == Some(error))
                        {
                            lifecycle.push(serde_json::json!(error));
                        }
                    }
                    self.report = serde_json::json!({"vm_errors":status.vm_errors,"unqualified_frame_policies":status.unqualified_frame_policies,"unqualified_initial_visibility_policies":status.unqualified_initial_visibility_policies,"unbound_services":status.unbound_services,"events_dropped":status.events_dropped,"recent_vm_errors":errors,"unavailable_requests":unavailable,"source_pins":pins,"complete_gfx_support":status.complete_gfx_support,"lifecycle_errors":lifecycle,"widget_initialize_completed":bootstrap.widget_initialized,"game_state_loading":bootstrap.game_state_loading,"source_root_ready":bootstrap.source_root_ready,"full_source_manager_lifecycle_completed":false,"frame_snapshot_revision":snapshot_revision});
                    self.report["frame_policy_events"]=serde_json::json!(frame_policies);
                    self.report["preference_item_issue"]=serde_json::json!(self.preference_issue);
                    if let Some(items)=self.preference_items.as_ref(){
                        self.report["preference_items"]=items.summary();
                    }
                    for event in &events {
                        match event {
                            RuntimeEvent::ImageResolved{request:ImageRequest::Portrait(_),..}=>
                                self.portrait_resolved=self.portrait_resolved.saturating_add(1),
                            RuntimeEvent::ImageCompletion{request:ImageRequest::Portrait(_),result:Ok(())}=>
                                self.portrait_completed=self.portrait_completed.saturating_add(1),
                            _=>{}
                        }
                        if let RuntimeEvent::Denied(reason)=event {
                            if reason.starts_with("static image ") && denied.len()<32 {
                                let item=serde_json::json!(reason.chars().take(256).collect::<String>());
                                if !denied.contains(&item){denied.push(item);}
                            }
                        }
                    }
                    self.report["image_refusals"]=serde_json::json!(denied);
                    self.report["portrait_delivery"]=serde_json::json!({
                        "attempted_revision":self.portrait_attempt,
                        "in_flight":self.portrait_in_flight,
                        "acknowledged":self.portrait_result.as_ref().map(Result::is_ok),
                        "reason":self.portrait_result.as_ref().and_then(|r|r.as_ref().err()),
                        "resolved":self.portrait_resolved,"completed":self.portrait_completed
                    });
                    self.report["image_loading"]=serde_json::json!({
                        "current_portrait_revision":self.images.portraits.current(),
                        "resolved":status.image_resolved_count,"decoded_uploaded":status.image_decoded_uploaded_count,
                        "handlers_failed":status.image_handlers_failed_count,"finishload_ok":status.image_finishload_ok_count,
                        "finishload_failed":status.image_finishload_failed_count,"pending_correlations":status.image_pending_correlations,
                        "pending_finishload_callbacks":status.image_pending_finishload_callbacks,
                    });
                    self.report["widget_loading"]=serde_json::json!(bootstrap.widget_loading.iter().map(|widget|serde_json::json!({
                        "name":widget.name,"on_demand":widget.on_demand,"initialized":widget.initialized,
                        "loading_or_queued":widget.loading_or_queued,"visible":widget.visible,
                    })).collect::<Vec<_>>());
                    self.report["widget_probe_tick"]=serde_json::json!(bootstrap.widget_probe_tick);
                    self.report["widget_probe_error"]=serde_json::json!(bootstrap.widget_probe_error);
                    self.report["manager_ready_request"]=serde_json::json!(bootstrap.manager.announced);
                    self.report["manager_load_complete_request"]=serde_json::json!(bootstrap.manager.completed);
                    self.report["required_widgets_initialized"]=serde_json::json!(
                        bootstrap.widget_loading.iter().filter(|w|!w.on_demand && w.initialized).count());
                    self.report["full_source_manager_lifecycle_completed"]=serde_json::json!(
                        bootstrap.container_loaded() && status.vm_errors==0 && status.events_dropped==0);
        // CASReady is the CASSimSelector notification. The original
        // widget manager has a separate, observable completion condition.
        if events.iter().any(|event| matches!(event,RuntimeEvent::HostCall{
            request,reply:HostReply::Value(HostValue::Undefined)
        } if request.name==crate::original_appearance::READY_NOTIFICATION)) {
            self.selector_ready_revision=Some(snapshot_revision);
        }
        self.report["sim_selector_ready_at_revision"]=serde_json::json!(self.selector_ready_revision);
        self.report["display_bindings"]=serde_json::json!({"active":bootstrap.display_bindings.active,
                        "pending":bootstrap.display_bindings.pending,"batch_error":bootstrap.display_bindings.batch_error,
                        "applied":bootstrap.display_bindings.applied.iter().map(|entry|serde_json::json!({
                            "request_id":entry.placement.request_id,"snapshot_revision":entry.placement.snapshot_revision,
                            "display_object":entry.placement.display_object,"viewport_fraction":entry.placement.viewport_fraction,
                            "stage_position":entry.coordinates.stage_position,"local_position":entry.coordinates.local_position,
                        })).collect::<Vec<_>>(),
                        "rejected":bootstrap.display_bindings.rejected.iter().map(|entry|serde_json::json!({
                            "request_id":entry.placement.request_id,"display_object":entry.placement.display_object,"reason":entry.reason,
                        })).collect::<Vec<_>>(),
                    });
                    self.status = format!(
                        "Original movie running Â· {} VM errors Â· {} unbound services",
                        status.vm_errors,
                        status.unbound_services.len()
                    );
                }
            }
        }
    }
    pub fn surface(&mut self, ui: &mut egui::Ui, viewport: &mut crate::viewport::Viewport) {
        self.poll();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let scale = ui.ctx().pixels_per_point();
                let size = [
                    (rect.width() * scale).max(1.) as u32,
                    (rect.height() * scale).max(1.) as u32,
                ];
                viewport.framing_offset = 0.;
                // Never carry over a different movie's area or apply a
                // speculative shift when several areas compete.
                viewport.source_area = if self.actor.is_some() && self.editor_snapshot.ready {
                    match self.camera_areas.active() {
                        Ok(area) => area,
                        Err(reason) => {
                            self.binding_issues.insert(reason);
                            None
                        }
                    }
                } else { None };
                if let Err(error) = viewport.render(size) {
                    self.error = Some(format!("Original interface viewport failed: {error}"));
                }
                ui.painter().image(
                    viewport.texture_id,
                    rect,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    egui::Color32::WHITE,
                );
                if let Some(id) = self.texture {
                    ui.painter().image(
                        id,
                        rect,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                        egui::Color32::WHITE,
                    );
                }
                for event in ui.input(|i| {
                    if self.editor_snapshot.ready && self.texture.is_some() {
                        i.events.clone()
                    } else {
                        vec![]
                    }
                }) {
                    let point = |p: egui::Pos2| {
                        (
                            ((p.x - rect.left()) * scale) as f64,
                            ((p.y - rect.top()) * scale) as f64,
                        )
                    };
                    match event {
                        egui::Event::PointerMoved(p) => {
                            let (x, y) = point(p);
                            self.pending_input.push(UiInput::MouseMove { x, y });
                        }
                        egui::Event::PointerGone => self.pending_input.push(UiInput::MouseLeave),
                        egui::Event::MouseWheel { unit, delta, .. } => {
                            self.pending_input.push(UiInput::MouseWheel {
                                delta: match unit {
                                    egui::MouseWheelUnit::Point => {
                                        MouseWheelDelta::Pixels(delta.y as f64 * scale as f64)
                                    }
                                    egui::MouseWheelUnit::Line => {
                                        MouseWheelDelta::Lines(delta.y as f64)
                                    }
                                    egui::MouseWheelUnit::Page => {
                                        MouseWheelDelta::Pixels(delta.y as f64 * size[1] as f64)
                                    }
                                },
                            })
                        }
                        egui::Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            ..
                        } => {
                            let button = match button {
                                egui::PointerButton::Primary => MouseButton::Left,
                                egui::PointerButton::Secondary => MouseButton::Right,
                                egui::PointerButton::Middle => MouseButton::Middle,
                                _ => continue,
                            };
                            let (x, y) = point(pos);
                            self.pending_input.push(if pressed {
                                UiInput::MouseDown {
                                    x,
                                    y,
                                    button,
                                    index: None,
                                }
                            } else {
                                UiInput::MouseUp { x, y, button }
                            });
                        }
                        event => self.keyboard.event(&event, &mut self.pending_input),
                    }
                }
                if self.pending_input.len() > 4096 {
                    self.error =
                        Some("Original interface input backlog exceeded its budget".into());
                    self.actor = None;
                }
                self.send_pending_update();
                if !self.in_flight
                    && self.error.is_none()
                    && self.actor.is_some()
                    && (!self.source_ready || (self.pending_updates.is_empty() && self.portrait_pending.is_none()))
                {
                    let command = Command::Frame(FrameRequest {
                        size,
                        dpi: scale as f64,
                        bindings: self.binding_placements(
                            viewport,
                            crate::scene_binding_check::pointer_fraction(rect, ui.input(|input| input.pointer.hover_pos())),
                        ),
                        input: if self.editor_snapshot.ready {
                            let mut input = std::mem::take(&mut self.release_input);
                            input.append(&mut self.pending_input);
                            input
                        } else {
                            vec![]
                        },
                    });
                    match self.actor.as_ref().expect("active actor").try_send(command) {
                        Ok(()) => self.in_flight = true,
                        Err(mpsc::TrySendError::Full(Command::Frame(frame))) => {
                            self.pending_input = frame.input;
                        }
                        Err(mpsc::TrySendError::Full(_)) => unreachable!(),
                        Err(mpsc::TrySendError::Disconnected(_)) => {
                            self.error = Some("Original interface actor stopped".into());
                            self.loading = false;
                        }
                    }
                }
            });
        let controls_failed=self.error.is_some() || self.report["vm_errors"].as_u64().unwrap_or(0)>0;
        let mut retry=false;
        if controls_failed {
            egui::Window::new("Controls could not finish loading")
                .default_pos([12., 75.]).resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label("The Sim is preserved. Reload the controls to try again.");
                    retry=ui.button("Reload controls").clicked();
                    ui.collapsing("Details",|ui| {
                        ui.label(&self.status);
                        if let Some(error)=&self.error {ui.label(error);}
                        if let Some(errors)=self.report["recent_vm_errors"].as_array() {
                            for error in errors {if let Some(error)=error.as_str(){ui.label(error);}}
                        }
                    });
                });
        } else if self.loading || self.report["game_state_loading"]!=serde_json::Value::Bool(false) {
            egui::Area::new(egui::Id::new("cas-control-loading"))
                .anchor(egui::Align2::LEFT_BOTTOM,[18.,-18.])
                .show(ui.ctx(),|ui| {
                    egui::Frame::popup(ui.style()).show(ui,|ui| {
                        ui.horizontal(|ui|{ui.spinner();ui.label("Preparing controlsâ€¦");});
                    });
                });
        }
        if retry {
            let sources=self.sources.take();
            self.update_sources(sources);
        }
        if self.error.is_none() {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.source_cancel.store(true, Ordering::Relaxed);
        if let Some(id) = self.texture {
            self.render.renderer.write().free_texture(&id);
        }
    }
}

#[cfg(test)]
mod current_outfit_tests {
    use super::*;
    fn outfit(global:usize,category:Option<u32>,within:usize)->external_cas_tray::OutfitAppearance{
        external_cas_tray::OutfitAppearance{outfit_index:global,outfit_id:100+global as u64,category,category_index:within,parts:vec![],
            native:external_cas_tray::NativeMessage{bytes:vec![],sha256:external_cas_tray::sha256(&[]),fields:vec![]}}
    }
    #[test]
    fn selected_global_outfit_projects_its_real_category_relative_slot(){
        let outfits=[outfit(0,Some(0),0),outfit(1,Some(3),0),outfit(2,Some(3),1)];
        let packet=current_outfit_slot_packet(&outfits,Some(2),Some(0),Some(0)).unwrap();
        assert_eq!(packet,HostValue::Object(BTreeMap::from([
            ("outfit_type".into(),HostValue::Number(3.)),("outfit_index".into(),HostValue::Number(1.)),
        ])));
        assert_eq!(packet,current_outfit_slot_packet(&outfits,None,Some(3),Some(1)).unwrap());
        assert!(current_outfit_slot_packet(&outfits,Some(9),Some(0),Some(0)).is_err());
    }
    #[test]
    fn unknown_ambiguous_and_unrepresentable_outfits_do_not_become_zero(){
        let outfits=[outfit(0,Some(3),0),outfit(1,Some(3),0)];
        assert!(current_outfit_slot_packet(&outfits,None,None,None).is_err());
        assert!(current_outfit_slot_packet(&outfits,None,Some(3),Some(0)).is_err());
        assert!(current_outfit_slot_packet(&[outfit(0,None,0)],Some(0),None,None).is_err());
        assert!(current_outfit_slot_packet(&[outfit(0,Some(3),256)],Some(0),None,None).is_err());
        assert_eq!(current_outfit_slot_packet(&[outfit(0,Some(u32::MAX),255)],Some(0),None,None).unwrap(),
            HostValue::Object(BTreeMap::from([("outfit_type".into(),HostValue::Number(-1.)),("outfit_index".into(),HostValue::Number(255.))])));
    }
}
