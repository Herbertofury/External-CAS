// SPDX-License-Identifier: GPL-3.0-or-later
//! Reusable original-movie worker. The app owns its verified editor snapshot and
//! native actions; this module owns VM/GPU lifecycle and never writes game files.
use crate::*;
use external_cas_fidelity::{installed::SourcePin, localization::StringBank};
#[path = "selector_session.rs"]
mod selector_session;
#[path = "aspiration_identity.rs"]
pub mod aspiration_identity;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Finite native stack reserve for the interpreter worker. AS3 bytecode and
/// preload operation/time limits remain independent and unchanged.
const SOURCE_UI_WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;
/// Internal selected-document identity, never an original game service.
pub const STANDALONE_DOCUMENT_KEY: &str = "ExternalCAS.StandaloneDocument";

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedSimInfo {
    pub sim_id: u64,
    pub first_name: String,
    pub last_name: String,
    pub age: Option<u32>,
    pub gender: Option<u32>,
    pub species_type: Option<u32>,
    /// Only actually observed/source-qualified fields. Identity collisions fail.
    pub observed_fields: BTreeMap<String, HostValue>,
}
impl ObservedSimInfo {
    pub fn packet(&self) -> Result<HostValue, String> {
        if self.sim_id == 0 {
            return Err("Observed Sim identity is absent".into());
        }
        let mut p = self.observed_fields.clone();
        for (name, value) in [
            ("simId", HostValue::String(self.sim_id.to_string())),
            ("firstName", HostValue::String(self.first_name.clone())),
            ("lastName", HostValue::String(self.last_name.clone())),
        ] {
            if p.insert(name.into(), value).is_some() {
                return Err(format!("Observed Sim identity field {name} duplicated"));
            }
        }
        for (name, value) in [
            ("age", self.age),
            ("gender", self.gender),
            ("speciesType", self.species_type),
        ] {
            if let Some(value) = value {
                if p.insert(name.into(), HostValue::Number(f64::from(value)))
                    .is_some()
                {
                    return Err(format!("Observed Sim field {name} duplicated"));
                }
            }
        }
        Ok(HostValue::Object(p))
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditorSnapshot {
    pub revision: u64,
    pub ready: bool,
    pub sim: Option<ObservedSimInfo>,
    /// Current native editor facts used by original source menu predicates.
    pub menu_context: Option<menus::CriterionContext>,
    /// Source service packets already qualified by the native app/backend.
    pub service_replies: BTreeMap<String, HostValue>,
    /// Names whose actual native action implementation is currently available.
    pub action_services: BTreeSet<String>,
}
impl EditorSnapshot {
    pub fn reply(&self, name: &str) -> Result<Option<HostValue>, String> {
        if name == "CASGetSimInfo" {
            if let Some(sim) = &self.sim {
                return sim.packet().map(Some);
            }
        }
        if let Some(sim) = &self.sim {
            let observed = match name {
                "GetSimAge" => sim.age.map(f64::from),
                // Native204780 writes Signed32; retain its full bit semantics.
                "GetSimGender" => sim.gender.map(|value| f64::from(value as i32)),
                // Native204990 writes Unsigned32 without a domain default.
                "GetSimSpecies" => sim.species_type.map(f64::from),
                _ => None,
            };
            if let Some(value) = observed {
                return Ok(Some(HostValue::Number(value)));
            }
        }
        Ok(self.service_replies.get(name).cloned())
    }
    pub fn validate(&self) -> Result<(), String> {
        if let Some(marker) = self.service_replies.get(STANDALONE_DOCUMENT_KEY)
            && (self.sim.as_ref().is_none_or(|sim| sim.sim_id == 0
                || marker != &HostValue::String(sim.sim_id.to_string()))
                || ["GetFamilyInfo", "CASGetNumSimsInFamily", "CASGetMaxSimsInFamily"].iter()
                    .any(|service| self.service_replies.contains_key(*service)))
        {
            return Err("Standalone document ownership conflicts with the observed Sim or household data".into());
        }
        if self.sim.is_some() && self.service_replies.contains_key("CASGetSimInfo") {
            return Err("Observed Sim packet and explicit CASGetSimInfo reply conflict".into());
        }
        if self.sim.as_ref().and_then(|sim| sim.age).is_some()
            && self.service_replies.contains_key("GetSimAge")
        {
            return Err("Observed Sim age and explicit GetSimAge reply conflict".into());
        }
        if let Some(sim) = &self.sim {
            for (name, observed) in [
                ("GetSimGender", sim.gender),
                ("GetSimSpecies", sim.species_type),
            ] {
                if observed.is_some() && self.service_replies.contains_key(name) {
                    return Err(format!(
                        "Observed Sim field and explicit {name} reply conflict"
                    ));
                }
            }
            sim.packet()?;
        }
        let mut bytes = 0usize;
        for (name, value) in &self.service_replies {
            if self.action_services.contains(name) {
                return Err(format!(
                    "Service {name} cannot be both a read reply and a native action"
                ));
            }
            add_budget(&mut bytes, name.len())?;
            measure_value(value, 0, &mut bytes)?;
        }
        if self.service_replies.contains_key("GetAllSimTraitsInfo") {
            return Err("Parameter-dependent trait lists require the internal group table".into());
        }
        if let Some(pool) = self
            .service_replies
            .get(trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY)
        {
            trait_records::validate_pool(pool, self.sim.as_ref().map(|sim| sim.sim_id))?;
        }
        if let Some(table) = self.service_replies.get(bootstrap::TRAIT_DATA_RECORDS_KEY) {
            validate_trait_records(table)?;
        }
        for name in &self.action_services {
            add_budget(&mut bytes, name.len())?;
        }
        if let Some(sim) = &self.sim {
            measure_value(&sim.packet()?, 0, &mut bytes)?;
        }
        if let Some(context) = &self.menu_context {
            if context.available_packs.is_some() && context.authorized_asset_packs.is_some() {
                return Err("Native and authorized-asset pack policies conflict".into());
            }
            for name in context.booleans.keys() {
                add_budget(&mut bytes, name.len() + 1)?;
            }
            for packs in [&context.available_packs, &context.authorized_asset_packs]
                .into_iter()
                .flatten()
            {
                add_budget(
                    &mut bytes,
                    packs
                        .len()
                        .checked_mul(8)
                        .ok_or("Editor pack context extent overflow")?,
                )?;
            }
        }
        Ok(())
    }
}
const SNAPSHOT_BYTE_LIMIT: usize = 64 * 1024 * 1024;
fn add_budget(bytes: &mut usize, value: usize) -> Result<(), String> {
    *bytes = bytes
        .checked_add(value)
        .ok_or("Editor snapshot size overflow")?;
    if *bytes > SNAPSHOT_BYTE_LIMIT {
        return Err("Editor snapshot exceeds serialized byte budget".into());
    }
    Ok(())
}
fn measure_value(value: &HostValue, depth: usize, bytes: &mut usize) -> Result<(), String> {
    if depth > 64 {
        return Err("Editor snapshot exceeds nested value depth budget".into());
    }
    add_budget(bytes, 16)?;
    match value {
        HostValue::Avm2Handle(_) => {
            return Err(
                "A persistent editor snapshot cannot invent or retain source VM identities".into(),
            );
        }
        HostValue::Number(n) if !n.is_finite() => {
            return Err("Nonfinite editor service number".into());
        }
        HostValue::String(s) => add_budget(bytes, s.len())?,
        HostValue::List(v) => {
            for v in v {
                measure_value(v, depth + 1, bytes)?;
            }
        }
        HostValue::Object(v) => {
            for (k, v) in v {
                add_budget(bytes, k.len())?;
                measure_value(v, depth + 1, bytes)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn validate_next_snapshot(current: &EditorSnapshot, next: &EditorSnapshot) -> Result<(), String> {
    next.validate()?;
    if next.revision < current.revision || (next.revision == current.revision && next != current) {
        return Err("Stale or conflicting editor snapshot revision".into());
    }
    Ok(())
}
#[cfg(test)]
fn accept_snapshot(current: &mut EditorSnapshot, next: EditorSnapshot) -> Result<(), String> {
    validate_next_snapshot(current, &next)?;
    *current = next;
    Ok(())
}
fn validate_trait_records(table: &HostValue) -> Result<(), String> {
    let HostValue::Object(records) = table else {
        return Err("Observed trait DTO table is not an Object".into());
    };
    for (id, value) in records {
        let parsed = id
            .parse::<u64>()
            .map_err(|_| "Observed trait DTO ID is not UInt64 decimal")?;
        if parsed.to_string() != *id {
            return Err("Observed trait DTO ID is not canonical decimal".into());
        }
        match value {
            HostValue::Object(packet)
                if packet.get("id") == Some(&HostValue::String(id.clone())) => {}
            HostValue::Null => {}
            _ => {
                return Err(
                    "Observed trait DTO identity differs from its requested source ID".into(),
                );
            }
        }
    }
    Ok(())
}

fn trait_data_reply(
    snapshot: &EditorSnapshot,
    arguments: &[HostValue],
) -> Result<HostValue, String> {
    if !snapshot.ready {
        return Err("Verified trait data context is not ready".into());
    }
    let [HostValue::List(ids)] = arguments else {
        return Err("Original trait callback requires one Array of decimal ID Strings".into());
    };
    let Some(HostValue::Object(records)) = snapshot
        .service_replies
        .get(bootstrap::TRAIT_DATA_RECORDS_KEY)
    else {
        return Err("Verified source trait DTO table is not prepared".into());
    };
    // Actor publication validated this immutable table once. Do not scan the
    // entire installed trait catalog again for each source ID request.
    let mut result = Vec::with_capacity(ids.len());
    for id in ids {
        let HostValue::String(id) = id else {
            return Err("Original trait callback ID is not a String".into());
        };
        let parsed = id
            .parse::<u64>()
            .map_err(|_| "Original trait callback ID is not UInt64 decimal")?;
        let canonical = parsed.to_string();
        let record = records
            .get(&canonical)
            .ok_or_else(|| format!("Source trait DTO {canonical} is unobserved or unsupported"))?;
        if !matches!(record, HostValue::Null)
            && !matches!(record,HostValue::Object(packet)if packet.get("id")==Some(&HostValue::String(canonical)))
        {
            return Err("Source trait DTO identity differs".into());
        }
        result.push(record.clone());
    }
    Ok(HostValue::List(result))
}
fn missing_context(
    snapshot: &EditorSnapshot,
    required: &BTreeSet<String>,
    static_services: &BTreeSet<String>,
    menu: Option<&menus::CasMenuSnapshot>,
    occult_tracker: Option<&occults::OccultTrackerSnapshot>,
) -> Result<Vec<String>, String> {
    let mut missing = Vec::new();
    if !snapshot.ready {
        missing.push("verified editor context".into());
    }
    for name in required {
        if name == occults::SERVICE {
            let result = (|| {
                let menu = menu.ok_or("Original occult menu source absent")?;
                let tracker = occult_tracker.ok_or("Original occult tracker source absent")?;
                let context = snapshot.menu_context.as_ref().ok_or("Verified occult menu context absent")?;
                menu.available_occults(context, tracker).map(|_| ())
            })();
            if let Err(reason) = result { missing.push(format!("{name}: {reason}")); }
            continue;
        }
        if static_services.contains(name) {
            continue;
        }
        if let Some(menu) = menu {
            if menus::MENU_SERVICES.contains(&name.as_str()) {
                let result = snapshot
                    .menu_context
                    .as_ref()
                    .ok_or_else(|| "verified menu context unobserved".to_owned())
                    .and_then(|c| {
                        menu.reply(name, c)
                            .ok_or_else(|| "Source menu service selector differs".to_owned())?
                    });
                if let Err(reason) = result {
                    missing.push(format!("{name}: {reason}"));
                }
                continue;
            }
        }
        if snapshot.reply(name)?.is_none() {
            missing.push(name.clone());
        }
    }
    let mut providers = static_services.clone();
    if menu.is_some() {
        providers.extend(menus::MENU_SERVICES.map(str::to_owned));
        if occult_tracker.is_some() { providers.insert(occults::SERVICE.into()); }
    }
    for name in providers {
        if snapshot.reply(&name)?.is_some() || snapshot.action_services.contains(&name) {
            return Err(format!("Static and editor service {name} sources conflict"));
        }
    }
    Ok(missing)
}
#[derive(Clone, Debug, PartialEq)]
pub enum EditorAction {
    CameraArea(camera_areas::CameraAreaEvent),
    SetSimView {
        left: bool,
        button_down: bool,
    },
    Undo,
    Redo,
    SelectHouseholdMember { sim_id: u64 },
    /// App explicitly advertises this original service; raw arguments retained.
    Service,
}
#[derive(Clone, Debug)]
pub struct ActionRequest {
    pub snapshot_revision: u64,
    pub request_id: u64,
    pub action: EditorAction,
    pub original: HostRequest,
}
#[derive(Clone, Debug)]
pub struct FrameRequest {
    pub size: [u32; 2],
    pub dpi: f64,
    pub input: Vec<UiInput>,
    pub bindings: Vec<display_bindings::BindingPlacement>,
}
pub enum Command {
    Frame(FrameRequest),
    RefreshSimIcons(crate::skewer_event::SkewerRefresh),
    SendMessage { name: String, payload: HostValue },
    CallSource { name: String, args: Vec<HostValue> },
    CallRetained { id: u64, args: Vec<HostValue> },
}
pub enum ActorEvent {
    Progress(String),
    WaitingForEditor {
        revision: u64,
        missing: Vec<String>,
    },
    Frame {
        frame: UiFrame,
        status: RuntimeStatus,
        events: Vec<RuntimeEvent>,
        ticks: u64,
        pins: Vec<SourcePin>,
        bootstrap: bootstrap::BootstrapStatus,
        snapshot_revision: u64,
    },
    Action(ActionRequest),
    DisplayBinding(display_bindings::DisplayBindingRequest),
    InboundResult {
        operation: String,
        result: Result<HostValue, String>,
    },
    Failed(String),
}
#[derive(Clone, Debug)]
pub struct SourcedStaticReply {
    pub value: HostValue,
    /// Exact source observed by the app's projector, revalidated against the
    /// actor's own menu read before any source VM instruction is executed.
    pub source_pin: SourcePin,
}
fn merge_sourced_replies(
    replies: &mut BTreeMap<String, HostValue>,
    sourced: BTreeMap<String, SourcedStaticReply>,
    observed_menu_pin: Option<&SourcePin>,
) -> Result<(), String> {
    let mut bytes = 0;
    for (name, reply) in &sourced {
        if name != "CasGetSkinToneTypesData" {
            return Err(format!(
                "Sourced static service {name} has no qualified resource join"
            ));
        }
        if replies.contains_key(name) {
            return Err(format!(
                "Sourced static service {name} conflicts with an explicit reply"
            ));
        }
        let observed = observed_menu_pin
            .ok_or("Sourced static reply requires the actor's original menu source")?;
        external_cas_fidelity::installed::verify_pin_set(
            std::slice::from_ref(&reply.source_pin),
            std::slice::from_ref(observed),
        )
        .map_err(|error| format!("Sourced static service {name} pin changed: {error}"))?;
        add_budget(&mut bytes, name.len())?;
        add_budget(
            &mut bytes,
            reply.source_pin.provider_path.to_string_lossy().len(),
        )?;
        add_budget(&mut bytes, reply.source_pin.index_sha256.len())?;
        add_budget(&mut bytes, reply.source_pin.payload_sha256.len())?;
        measure_value(&reply.value, 0, &mut bytes)?;
    }
    // Preflight every packet and pin before publishing any of them.
    for (name, reply) in sourced {
        replies.insert(name, reply.value);
    }
    Ok(())
}
#[cfg(test)]
mod sourced_reply_tests {
    use super::*;
    fn pin() -> SourcePin {
        SourcePin {
            provider_path: "explicit-menu.package".into(),
            key: external_cas_assets::ResourceKey::new(0x545ac67a, 0x006ca304, 0x5e2c8d43e4f3df6c),
            ordinal: 3,
            index_sha256: "12".repeat(32),
            payload_sha256: "34".repeat(32),
        }
    }
    fn replies(pin: SourcePin, value: HostValue) -> BTreeMap<String, SourcedStaticReply> {
        BTreeMap::from([(
            "CasGetSkinToneTypesData".into(),
            SourcedStaticReply {
                value,
                source_pin: pin,
            },
        )])
    }
    #[test]
    fn sourced_reply_requires_actor_observed_exact_pin_and_has_no_partial_publication() {
        let observed = pin();
        let value = HostValue::List(vec![HostValue::Number(7.)]);
        let mut output = BTreeMap::new();
        merge_sourced_replies(&mut output, replies(pin(), value.clone()), Some(&observed)).unwrap();
        assert_eq!(output.get("CasGetSkinToneTypesData"), Some(&value));
        let unchanged = output.clone();
        assert!(
            merge_sourced_replies(&mut output, replies(pin(), value.clone()), Some(&observed))
                .is_err()
        );
        assert_eq!(output, unchanged);
        for changed in 0..5 {
            let mut other = pin();
            match changed {
                0 => other.provider_path = "different-menu.package".into(),
                1 => other.ordinal += 1,
                2 => other.key.instance_id += 1,
                3 => other.index_sha256 = "56".repeat(32),
                _ => other.payload_sha256 = "78".repeat(32),
            }
            let mut output = BTreeMap::new();
            assert!(
                merge_sourced_replies(&mut output, replies(other, value.clone()), Some(&observed))
                    .is_err()
            );
            assert!(output.is_empty());
        }
        assert!(merge_sourced_replies(&mut BTreeMap::new(), replies(pin(), value), None).is_err());
    }
    #[test]
    fn unknown_service_and_invalid_persistent_values_are_refused_before_vm() {
        let observed = pin();
        let unknown = BTreeMap::from([(
            "UnknownStaticService".into(),
            SourcedStaticReply {
                value: HostValue::Null,
                source_pin: pin(),
            },
        )]);
        assert!(merge_sourced_replies(&mut BTreeMap::new(), unknown, Some(&observed)).is_err());
        for invalid in [
            HostValue::Avm2Handle(7),
            HostValue::Number(f64::NAN),
            (0..66).fold(HostValue::Null, |v, _| HostValue::List(vec![v])),
        ] {
            let mut output = BTreeMap::new();
            assert!(
                merge_sourced_replies(&mut output, replies(pin(), invalid), Some(&observed))
                    .is_err()
            );
            assert!(output.is_empty());
        }
    }
}
pub struct HostConfig {
    pub provider: PathBuf,
    pub root: String,
    pub locale: String,
    pub string_providers: Vec<PathBuf>,
    /// Already selected locale/full-TGI winners from the authorized scope.
    /// When present, these retained bytes replace package-wide CLI reads.
    pub string_bank: Option<Arc<StringBank>>,
    pub expected_ui_pins: Option<Vec<SourcePin>>,
    /// Original movie selectors with user-selected installed providers.
    pub movie_overrides: Vec<SourcePin>,
    pub trope_global_provider: Option<PathBuf>,
    /// Explicit resolved winner of the exact installed CAS static menu TGI.
    pub menu_provider: Option<PathBuf>,
    /// Resolved canonical OccultTracker global source, not per-Sim visual tuning.
    pub occult_tracker_provider: Option<PathBuf>,
    pub preference_tuning: Option<preferences::PreferenceSnapshot>,
    pub static_images: Option<Arc<dyn StaticImageResolver>>,
    /// Read-only native appearance queries on the same immutable editor
    /// snapshot. No app worker request or live process is involved here.
    pub appearance_query: Option<fn(&EditorSnapshot,&HostRequest)->Option<HostReply>>,
    pub static_data_providers: BTreeMap<static_data::StaticDataKind, PathBuf>,
    pub trope_item_providers: Vec<PathBuf>,
    pub static_replies: BTreeMap<String, HostValue>,
    pub sourced_replies: BTreeMap<String, SourcedStaticReply>,
    /// No first frame until these native/source packets exist. Never invent data.
    pub required_before_first_frame: BTreeSet<String>,
    /// Qualification-only seam; production core pin/config stays caller-owned.
    pub configure_runtime:
        Option<Box<dyn FnOnce(&mut SourceUiRuntime) -> Result<(), String> + Send>>,
}
pub struct Actor {
    commands: mpsc::SyncSender<Command>,
    events: mpsc::Receiver<ActorEvent>,
    snapshot: Arc<RwLock<Arc<EditorSnapshot>>>,
    selector_session: Arc<selector_session::SelectorSession>,
    cancelled: Arc<AtomicBool>,
}
impl Drop for Actor {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
impl Actor {
    pub fn publish(&self, next: EditorSnapshot) -> Result<(), String> {
        let mut current = self
            .snapshot
            .write()
            .map_err(|_| "Editor snapshot lock failed")?;
        validate_next_snapshot(&current, &next)?;
        *current = Arc::new(next);
        Ok(())
    }
    pub fn try_send(&self, command: Command) -> Result<(), mpsc::TrySendError<Command>> {
        self.commands.try_send(command)
    }
    pub fn release_household_switch(&self, request_id: u64) {
        self.selector_session.release_switch(request_id);
    }
    pub fn try_recv(&self) -> Result<ActorEvent, mpsc::TryRecvError> {
        self.events.try_recv()
    }
    pub fn spawn(
        gpu: SharedGpu,
        mut config: HostConfig,
        initial: EditorSnapshot,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        initial.validate()?;
        let snapshot = Arc::new(RwLock::new(Arc::new(initial)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (commands, receive) = mpsc::sync_channel(1);
        let (send, events) = mpsc::channel();
        let shared = snapshot.clone();
        let cancel = cancelled.clone();
        let selector_session = Arc::new(selector_session::SelectorSession::default());
        let worker_selector_session = selector_session.clone();
        let active = Arc::new(RwLock::new(
            snapshot
                .read()
                .map_err(|_| "Editor snapshot lock failed")?
                .clone(),
        ));
        std::thread::Builder::new()
        .name("external-cas-source-ui".into())
        .stack_size(SOURCE_UI_WORKER_STACK_BYTES)
        .spawn(move || {
            eprintln!("[external-cas-source-ui] worker started; bounded native stack reserve {} bytes", SOURCE_UI_WORKER_STACK_BYTES);
            let emit = |event| {
                let result = send.send(event);
                wake();
                result
            };
            let result = (|| -> Result<(), String> {
                emit(ActorEvent::Progress(
                    "Reading original UI dependencies".into(),
                ))
                .map_err(|_| "Actor closed")?;
                let index = external_cas_assets::PackageIndex::open(&config.provider)
                    .map_err(|e| e.to_string())?;
                let aliases = locale_aliases(&config.locale)?;
                let bundle = crate::source::prepare_movie_bundle_with_overrides(
                    &index,
                    &config.root,
                    config.root == "UIContainer",
                    &aliases,
                    &config.movie_overrides,
                    config.expected_ui_pins.as_deref(),
                    &cancel,
                )?;
                eprintln!("[external-cas-source-ui] original movie dependency preparation complete");
                emit(ActorEvent::Progress("UI movie dependencies ready".into())).map_err(|_|"Actor closed")?;
                let strings = if let Some(bank) = config.string_bank.take() {
                    Arc::new(crate::localization::validate_source_bank(&bank, &config.locale, &cancel)?)
                } else {
                    let mut tables = Vec::new();
                    for path in &config.string_providers {
                        let i =
                            external_cas_assets::PackageIndex::open(path).map_err(|e| e.to_string())?;
                        tables.extend(StringBank::load(&i, &cancel)?.tables);
                    }
                    Arc::new(StringBank::from_tables(tables))
                };
                emit(ActorEvent::Progress("Localized text ready".into())).map_err(|_|"Actor closed")?;
                let default_pronouns = pronouns::DefaultPronounStrings::load(&strings);
                let mut pins = bundle.source_pins.clone();
                let selector_movies = crate::skewer_event::executing_providers(&bundle);
                pins.extend(strings.source_pins());
                let menu = if let Some(path) = &config.menu_provider {
                    let menu = Arc::new(menus::CasMenuSnapshot::load(path, &cancel)?);
                    pins.push(menu.pin.clone());
                    Some(menu)
                } else {
                    None
                };
                let occult_tracker = if let Some(path)=&config.occult_tracker_provider {
                    let observed=Arc::new(occults::OccultTrackerSnapshot::load(path,&cancel)?);
                    pins.push(observed.pin.clone());
                    Some(observed)
                } else {None};
                let mut static_replies = config.static_replies;
                let mut _preference_sources = None;
                if let Some(snapshot)=config.preference_tuning.take() {
                    if static_replies.contains_key(preferences::SERVICE){return Err("Original preference source and static reply conflict".into())}
                    let snapshot=preferences::PreferenceSnapshot::from_resources(snapshot.resources)?;
                    pins.extend(snapshot.source_pins());
                    static_replies.insert(preferences::SERVICE.into(),snapshot.payload.clone());
                    _preference_sources=Some(snapshot);
                }
                if occult_tracker.is_some() && static_replies.contains_key(occults::SERVICE) {
                    return Err("Original occult source and static reply conflict".into());
                }
                merge_sourced_replies(&mut static_replies, config.sourced_replies, menu.as_ref().map(|menu| &menu.pin))?;
                let mut _static_metadata_sources = Vec::new();
                let mut ages = None;
                let mut gender_tags = None;
                let mut outfit_tags = None;
                let mut tag_metadata = None;
                let mut tag_definitions = None;
                let mut tag_categories = None;
                for (kind, path) in &config.static_data_providers {
                    match kind {
                        static_data::StaticDataKind::GenderStrings => {
                            let observed = static_data::GenderStringsSnapshot::load(path, &cancel)?;
                            pins.push(observed.resource.pin.clone());
                            if static_replies
                                .insert(kind.service_name().into(), observed.payload)
                                .is_some()
                            {
                                return Err(format!(
                                    "Static {} providers conflict",
                                    kind.service_name()
                                ));
                            }
                            _static_metadata_sources.push(observed.resource);
                        }
                        static_data::StaticDataKind::Ages => {
                            let observed =
                                Arc::new(static_data::AgesSnapshot::load(path, &cancel)?);
                            pins.push(observed.resource.pin.clone());
                            ages = Some(observed);
                            if static_replies.contains_key(kind.service_name()) {
                                return Err("Static GetAgesData providers conflict".into());
                            }
                        }
                        static_data::StaticDataKind::GenderTags => {
                            let observed = Arc::new(tags::TagSnapshot::load(*kind, path, &cancel)?);
                            pins.push(observed.resource.pin.clone());
                            gender_tags = Some(observed);
                        }
                        static_data::StaticDataKind::OutfitTags => {
                            let observed = Arc::new(tags::TagSnapshot::load(*kind, path, &cancel)?);
                            pins.push(observed.resource.pin.clone());
                            outfit_tags = Some(observed);
                        }
                        static_data::StaticDataKind::TagMetadata => {
                            let observed =
                                Arc::new(tags::TagMetadataSnapshot::load(path, &cancel)?);
                            pins.push(observed.resource.pin.clone());
                            tag_metadata = Some(observed);
                        }
                        static_data::StaticDataKind::TagDefinitions => {
                            let observed=Arc::new(tag_definitions::TagDefinitionsSnapshot::load(path,&cancel)?);
                            pins.push(observed.resource.pin.clone());
                            tag_definitions=Some(observed);
                        }
                        static_data::StaticDataKind::TagCategories => {
                            tag_categories=Some(tag_categories::TagCategoriesSnapshot::load(path,&cancel)?);
                        }
                    }
                }
                // The native cache learns explicit category/tag pairs from
                // source declarations. Names and outfit mappings are not joins.
                if let (Some(categories),Some(genders))=(&mut tag_categories,&gender_tags) {
                    categories.observe_mapping(&genders.resource,&cancel)?;
                }
                let tag_categories=tag_categories.map(Arc::new);
                if let Some(categories)=&tag_categories {pins.extend(categories.pins.clone());}

                let _trope_sources = if let Some(path) = &config.trope_global_provider {
                    let loaded = static_data::TropesSnapshot::load(
                        path,
                        &config.trope_item_providers,
                        &cancel,
                    )?;
                    pins.extend(loaded.pins());
                    if static_replies
                        .insert("GetTropesTuning".into(), loaded.payload.clone())
                        .is_some()
                    {
                        return Err("Static GetTropesTuning sources conflict".into());
                    }
                    Some(loaded)
                } else {
                    None
                };
                let mut static_bytes = 0;
                for (name, value) in &static_replies {
                    add_budget(&mut static_bytes, name.len())?;
                    measure_value(value, 0, &mut static_bytes)?;
                }
                if menu.is_some()
                    && menus::MENU_SERVICES
                        .iter()
                        .any(|n| static_replies.contains_key(*n))
                {
                    return Err("Source menu provider and explicit static replies conflict".into());
                }
                if ["GenerateHash32", "GenerateHash64"].iter().any(|name| static_replies.contains_key(*name)) {
                    return Err("Original parameter-sensitive hash services conflict with fixed replies".into());
                }
                let mut source_services = static_replies.keys().cloned().collect::<BTreeSet<_>>();
                source_services.extend(["GenerateHash32".into(), "GenerateHash64".into()]);
                if default_pronouns.is_ok() {
                    source_services.insert("CASGetDefaultPronounStrings".into());
                }
                if menu.is_some() {
                    source_services.insert("GetVoicesDataForAgeSpecies".into());
                }
                let bind_tag_definitions=tag_definitions.is_some();
                if bind_tag_definitions {source_services.insert("ExternalCAS.TagDefinitions".into());}
                let bind_tag_categories=tag_categories.is_some();
                if bind_tag_categories {source_services.insert("ExternalCAS.TagCategories".into());}
                if ages.is_some() {
                    source_services.insert("GetAgesData".into());
                }
                for (name, available) in [
                    (
                        "GetGenderApproriateTagData",
                        gender_tags.is_some() && tag_metadata.is_some(),
                    ),
                    ("GetOutfitAppropriateTag", outfit_tags.is_some()),
                ] {
                    if available {
                        if static_replies.contains_key(name) {
                            return Err(format!("Static {name} providers conflict"));
                        }
                        source_services.insert(name.into());
                    }
                }
                let bindings=Arc::new(Mutex::new(display_bindings::BindingRegistry::default()));
                let manager=(config.root=="UIContainer").then(||Arc::new(Mutex::new(bootstrap::ManagerProgress::default())));
                let text_input_focus = Arc::new(crate::text_input_focus::TextInputFocus::for_movies(&selector_movies));
                let selector_session = worker_selector_session;
                let host = SnapshotHost {
                    manager:manager.clone(),
                    snapshot: active.clone(),
                    appearance_query: config.appearance_query,
                    strings,
                    default_pronouns,
                    text_input_focus: text_input_focus.clone(),
                    selector_session: selector_session.clone(),
                    static_replies,
                    menu: menu.clone(),
                    occult_tracker: occult_tracker.clone(),
                    occult_cas_library: occults::qualified_cas_library(&selector_movies),
                    ages,
                    gender_tags,
                    outfit_tags,
                    tag_metadata,
                    tag_definitions,
                    tag_categories,
                    bindings:bindings.clone(),
                    actions: send.clone(),
                    wake: wake.clone(),
                };
                eprintln!("[external-cas-source-ui] pinned static host metadata preparation complete");
                emit(ActorEvent::Progress("Host metadata ready".into())).map_err(|_|"Actor closed")?;
                let widget_probe_targets=if config.root=="UIContainer" {bootstrap::widget_probe_targets(&bundle)?}else{Vec::new()};
                let mut runtime = SourceUiRuntime::new_with_static_images(
                    gpu,
                    bundle,
                    Arc::new(host),
                    [1440, 900],
                    1.,
                    config.static_images.take(),
                    cancel.clone(),
                )?;
                if let Some(configure) = config.configure_runtime.take() {
                    configure(&mut runtime)?;
                }
                let mut bootstrap = bootstrap::BootstrapStatus::default();
                eprintln!("[external-cas-source-ui] original VM preload beginning");
                emit(ActorEvent::Progress(
                    "Preloading original definitions".into(),
                ))
                .map_err(|_| "Actor closed")?;
                while !cancel.load(Ordering::Relaxed) {
                    if runtime.preload() {
                        bootstrap.definitions_ready = true;
                        break;
                    }
                    std::thread::yield_now();
                }
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                bootstrap::bind_localization(&mut runtime)?;
                bootstrap.localization_bound = true;
                emit(ActorEvent::Progress("Original definitions ready".into()))
                    .map_err(|_| "Actor closed")?;
                eprintln!("[external-cas-source-ui] original VM preload and localization binding complete");
                if config.root != "UIContainer" {
                    runtime.construct_source_class("olympus.io.CommunicationManager", vec![])?;
                }
                let mut started = false;
                let mut ticks = 0;
                let mut source_root = None;
                let mut clock = Instant::now();
                let mut size = [1440, 900];
                let mut dpi = 1.;
                while !cancel.load(Ordering::Relaxed) {
                    let command = match receive.recv_timeout(Duration::from_millis(50)) {
                        Ok(v) => v,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    };
                    {
                        let s = shared.read().map_err(|_| "Editor snapshot lock failed")?;
                        let missing = missing_context(
                            &s,
                            &config.required_before_first_frame,
                            &source_services,
                            menu.as_deref(),
                            occult_tracker.as_deref(),
                        )?;
                        if !missing.is_empty() {
                            match &command {
                                Command::Frame(_) => {
                                    emit(ActorEvent::WaitingForEditor {
                                        revision: s.revision,
                                        missing,
                                    })
                                    .map_err(|_| "Actor closed")?;
                                }
                                _ => {
                                    emit(ActorEvent::InboundResult{operation:"source inbound command".into(),result:Err("Original source lifecycle is waiting for verified editor data".into())}).map_err(|_|"Actor closed")?;
                                }
                            }
                            continue;
                        }
                        if !started {
                            started = true;
                            clock = Instant::now();
                            eprintln!("[external-cas-source-ui] verified snapshot admitted; original movie frame execution beginning");
                        }
                    }
                    let accepted = shared
                        .read()
                        .map_err(|_| "Editor snapshot lock failed")?
                        .clone();
                    let frame_revision = accepted.revision;
                    *active
                        .write()
                        .map_err(|_| "Active editor snapshot lock failed")? = accepted;
                    match command {
                        Command::Frame(next) => {
                            if bind_tag_definitions && !bootstrap.tag_definitions_bound {
                                bootstrap::bind_tag_definitions(&mut runtime)?;
                                bootstrap.tag_definitions_bound=true;
                            }
                            if bind_tag_categories && !bootstrap.tag_categories_bound {
                                bootstrap::bind_tag_categories(&mut runtime)?;
                                bootstrap.tag_categories_bound=true;
                            }
                            if config.root == "UIContainer" && !bootstrap.trait_data_bound {
                                bootstrap::bind_trait_data(&mut runtime)?;
                                bootstrap.trait_data_bound = true;
                            }
                            if next.size != size || next.dpi != dpi {
                                runtime.resize(next.size, next.dpi)?;
                                size = next.size;
                                dpi = next.dpi;
                            }
                            for input in next.input {
                                if text_input_focus.accepts(&input) {
                                    runtime.input(input);
                                }
                            }
                            let now = Instant::now();
                            runtime.tick(now.duration_since(clock).min(Duration::from_millis(250)));
                            clock = now;
                            ticks += 1;
                            if ticks <= 3 {
                                eprintln!("[external-cas-source-ui] tick {ticks} completed; source bootstrap probe beginning");
                            }
                            if source_root.is_none() {
                                if let Ok(HostValue::Avm2Handle(root)) =
                                    runtime.retain_source_root()
                                {
                                    source_root = Some(root);
                                    bootstrap.source_root_ready = true;
                                }
                            }
                            if config.root == "UIContainer" {
                                if let Some(state)=&manager{
                                    bootstrap.manager=*state.lock().map_err(|_|"UI manager event lock unavailable")?;
                                }
                                if let Some(root) = source_root {
                                    match bootstrap::probe_container_loading(&mut runtime, root) {
                                        Ok(value) => bootstrap.game_state_loading = value,
                                        Err(error) if !bootstrap.errors.contains(&error) => {
                                            bootstrap.errors.push(error)
                                        }
                                        Err(_) => {}
                                    }
                                    if bootstrap.game_state_loading.is_some()
                                        && (bootstrap.widget_probe_tick==0 || ticks%16==0) {
                                        match bootstrap::probe_widget_loading(&mut runtime,&widget_probe_targets) {
                                            Ok(states)=>{
                                                let initialized=states.iter().filter(|state|state.initialized).count();
                                                let pending=states.iter().filter(|state|state.loading_or_queued).map(|state|state.name.as_str()).collect::<Vec<_>>();
                                                let uninitialized=states.iter().filter(|state|!state.on_demand&&!state.initialized).map(|state|state.name.as_str()).collect::<Vec<_>>();
                                                eprintln!("[external-cas-source-ui] original queue tick{ticks}: initialized{initialized}/{} loading_or_queued={pending:?} non_on_demand_uninitialized={uninitialized:?}",states.len());
                                                bootstrap.widget_loading=states;
                                                bootstrap.widget_probe_error=None;
                                            }
                                            Err(error)=>bootstrap.widget_probe_error=Some(error),
                                        }
                                        bootstrap.widget_probe_tick=ticks;
                                    }
                                }
                            }
                            if config.root != "UIContainer"
                                && !bootstrap.widget_initialized
                                && bootstrap.errors.is_empty()
                            {
                                match bootstrap::try_initialize_widget(&mut runtime, &config.root) {
                                    Ok(Some(_)) => bootstrap.widget_initialized = true,
                                    Ok(None) => {}
                                    Err(e) => bootstrap.errors.push(e),
                                }
                            }
                            if ticks <= 3 {
                                eprintln!("[external-cas-source-ui] tick {ticks} bootstrap probe completed; source rendering beginning");
                            }
                            let published_revision=shared.read().map_err(|_|"Editor snapshot lock failed")?.revision;
                            let backend=active.read().map_err(|_|"Active editor snapshot lock failed")?.action_services.contains("BindDisplayObject");
                            let (placements,mut binding_status)=bindings.lock().map_err(|_|"Source binding registry lock failed")?.prepare(next.bindings,frame_revision,published_revision,backend);
                            for (placement,operation) in placements {
                                let applied={let mut player=runtime.player.lock().map_err(|_|"Source player lock failed")?;display_bindings::apply_projection(&mut *player,size,&operation,placement.viewport_fraction)};
                                match applied {
                                    Ok(coordinates)=>binding_status.applied.push(display_bindings::BindingApplication{placement,coordinates}),
                                    Err(reason)=>binding_status.rejected.push(display_bindings::BindingRejection{placement,reason}),
                                }
                            }
                            binding_status.pending=binding_status.active.saturating_sub(binding_status.applied.len());
                            bootstrap.display_bindings=binding_status;
                            let frame = runtime.render()?;
                            if ticks <= 3 {
                                eprintln!("[external-cas-source-ui] tick {ticks} source rendering completed");
                            }
                            let revision = frame_revision;
                            emit(ActorEvent::Frame {
                                frame,
                                status: runtime.status(),
                                events: runtime.drain_events(),
                                ticks,
                                pins: {
                                    let mut observed = pins.clone();
                                    for pin in runtime.resolved_image_pins() {
                                        if !observed.contains(&pin) {
                                            observed.push(pin);
                                        }
                                    }
                                    observed
                                },
                                bootstrap: bootstrap.clone(),
                                snapshot_revision: revision,
                            })
                            .map_err(|_| "Actor closed")?;
                        }
                        Command::RefreshSimIcons(refresh) => {
                            let scope = refresh.scope;
                            let result = {
                                // Pin publication through native delivery. VM callbacks
                                // read the separate active snapshot, not this lock.
                                let published = shared.read().map_err(|_| "Editor snapshot lock failed")?;
                                if published.revision != frame_revision {
                                    Err("Original selector refresh lost its active editor revision".into())
                                } else {
                                    crate::skewer_event::deliver(refresh, &published, &selector_movies, |name, payload| {
                                        selector_session.begin(scope, &published, &payload)?;
                                        let result = runtime.send_message(name, payload);
                                        selector_session.finish(matches!(result, Ok(HostValue::Bool(true))))?;
                                        result
                                    })
                                }
                            };
                            emit(ActorEvent::InboundResult {
                                operation: crate::skewer_event::MESSAGE.into(),
                                result,
                            }).map_err(|_| "Actor closed")?;
                        }
                        Command::SendMessage { name, payload } => {
                            eprintln!("[external-cas-source-ui] original incoming message {name} beginning");
                            let result = if name == crate::skewer_event::MESSAGE {
                                Err("Original selector refresh requires a verified editor revision".into())
                            } else {
                                runtime.send_message(&name, payload)
                            };
                            eprintln!("[external-cas-source-ui] original incoming message {name} completed");
                            emit(ActorEvent::InboundResult {
                                operation: name,
                                result,
                            })
                            .map_err(|_| "Actor closed")?;
                        }
                        Command::CallSource { name, args } => {
                            let result = runtime.call_source(&name, args);
                            emit(ActorEvent::InboundResult {
                                operation: name,
                                result,
                            })
                            .map_err(|_| "Actor closed")?;
                        }
                        Command::CallRetained { id, args } => {
                            let result = runtime.call_retained_function(id, args);
                            emit(ActorEvent::InboundResult {
                                operation: format!("retained callback {id}"),
                                result,
                            })
                            .map_err(|_| "Actor closed")?;
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                let _ = emit(ActorEvent::Failed(error));
            }
        }).map_err(|error| format!("Original UI worker creation failed: {error}"))?;
        Ok(Self {
            commands,
            events,
            snapshot,
            selector_session,
            cancelled,
        })
    }
}
struct SnapshotHost {
    manager:Option<Arc<Mutex<bootstrap::ManagerProgress>>>,
    appearance_query: Option<fn(&EditorSnapshot,&HostRequest)->Option<HostReply>>,
    snapshot: Arc<RwLock<Arc<EditorSnapshot>>>,
    strings: Arc<StringBank>,
    default_pronouns: Result<pronouns::DefaultPronounStrings, String>,
    text_input_focus: Arc<crate::text_input_focus::TextInputFocus>,
    selector_session: Arc<selector_session::SelectorSession>,
    static_replies: BTreeMap<String, HostValue>,
    menu: Option<Arc<menus::CasMenuSnapshot>>,
    occult_tracker: Option<Arc<occults::OccultTrackerSnapshot>>,
    occult_cas_library: bool,
    ages: Option<Arc<static_data::AgesSnapshot>>,
    gender_tags: Option<Arc<tags::TagSnapshot>>,
    outfit_tags: Option<Arc<tags::TagSnapshot>>,
    tag_metadata: Option<Arc<tags::TagMetadataSnapshot>>,
    tag_definitions: Option<Arc<tag_definitions::TagDefinitionsSnapshot>>,
    tag_categories: Option<Arc<tag_categories::TagCategoriesSnapshot>>,
    bindings: Arc<Mutex<display_bindings::BindingRegistry>>,
    actions: mpsc::Sender<ActorEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
impl UiHost for SnapshotHost {
    fn call(&self, r: &HostRequest) -> HostReply {
        if r.name == STANDALONE_DOCUMENT_KEY {
            return HostReply::Unavailable("Working-document ownership is internal editor state".into());
        }
        if matches!(r.name.as_str(), "CasSelectSim" | "CasSelectOccultForm" | "CASCanDeleteNonBabySim" | "HideEquippedTraits" | "GetFamilyInfo")
            && let Ok(snapshot) = self.snapshot.read()
        {
            if let Some(sim_id) = self.selector_session.queue_switch(&snapshot, r) {
                if self.actions.send(ActorEvent::Action(ActionRequest {
                    snapshot_revision: snapshot.revision,
                    request_id: r.request_id,
                    action: EditorAction::SelectHouseholdMember { sim_id },
                    original: r.clone(),
                })).is_err() {
                    self.selector_session.release_switch(r.request_id);
                    return HostReply::Unavailable("Local household selection receiver closed".into());
                }
                (self.wake)();
                return HostReply::Value(HostValue::Bool(false));
            }
            if let Some(reply) = self.selector_session.reply(&snapshot, r) {
                return reply;
            }
        }
        if let Some(reply) = self.text_input_focus.reply(r) {
            return reply;
        }
        if matches!(r.name.as_str(),"NotifyUIManagerLoaded"|"GameStateLoadComplete")
            && let Some(manager)=&self.manager {
            return match manager.lock().map_err(|_|"UI manager event lock unavailable".to_string())
                .and_then(|mut state|state.observe(r)){
                Ok(())=>HostReply::Value(HostValue::Undefined),
                Err(e)=>HostReply::Unavailable(e),
            };
        }
        if let Some(query)=self.appearance_query
            && matches!(r.name.as_str(), "CASReady" | "CASPhysiqueValues" | "CasCheckForBodyType" |
                "CasGetPartTattooPaintLayerPresent" | "CasHasPartOrTattooPaintLayer" |
                "CasGetHairMatchingFlags" | "CasGetSimHeadHairColor" | "CasGetCurrSimOutfitSlot" |
                "CasGetPlannedOutfits" | "CasSelectPlannedOutfit" | "ExternalCAS.OriginalAppearanceState")
        {
            let Ok(snapshot)=self.snapshot.read() else {
                return HostReply::Unavailable("Native appearance snapshot is unavailable".into());
            };
            if let Some(reply)=query(&snapshot,r){return reply;}
        }
        if r.name=="ExternalCAS.OriginalAppearanceState"{
            return HostReply::Unavailable("Internal appearance data is not a movie service".into());
        }
        if r.bridge == HostBridge::CallGameService
            && matches!(r.name.as_str(), "GenerateHash32" | "GenerateHash64")
        {
            return hashes::reply(&r.name, r.payload());
        }
        let result = (|| -> Result<HostValue, String> {
            if let HostBridge::Other(bridge) = &r.bridge {
                if bridge == tag_categories::CATEGORY_FOR_TAG_BRIDGE {
                    return self
                        .tag_categories
                        .as_ref()
                        .ok_or("Original tag category source unavailable")?
                        .reply(bridge, &r.args);
                }
                if matches!(
                    bridge.as_str(),
                    tag_definitions::FOR_HASH_BRIDGE | tag_definitions::HASH_NAME_BRIDGE
                ) {
                    return self
                        .tag_definitions
                        .as_ref()
                        .ok_or("Original tag definitions source unavailable")?
                        .reply(bridge, &r.args);
                }
            }
            if r.bridge == HostBridge::Other(bootstrap::TRAIT_DATA_BRIDGE.into()) {
                let snapshot = self
                    .snapshot
                    .read()
                    .map_err(|_| "Editor snapshot lock failed")?;
                return trait_data_reply(&snapshot, &r.args);
            }
            if r.bridge == HostBridge::Other("ExternalCAS.GetLocalizedString".into()) {
                let Some(HostValue::Object(input)) = r.args.first() else {
                    return Err("Original LocKey was not projected".into());
                };
                let integer = |name: &str| -> Result<u32, String> {
                    match input.get(name) {
                        Some(HostValue::Number(v))
                            if v.is_finite()
                                && *v >= 0.
                                && *v <= u32::MAX as f64
                                && v.fract() == 0. =>
                        {
                            Ok(*v as u32)
                        }
                        _ => Err(format!("Original LocKey {name} is not u32")),
                    }
                };
                let tokens = match input.get("tokens") {
                    Some(HostValue::Null) | Some(HostValue::Undefined) | None => 0,
                    Some(HostValue::List(v)) => v.len(),
                    _ => return Err("Original LocKey tokens invalid".into()),
                };
                let hash=integer("hash")?;
                let flags=integer("flags")?;
                if flags!=0 || tokens>0 {
                    let args=match input.get("tokens"){Some(HostValue::List(v))=>v.as_slice(),_=>&[]};
                    let source=self.strings.lookup(hash)?;
                    let s=self.snapshot.read().map_err(|_|"Original selection unavailable")?;
                    if let Some(text)=crate::localization::editor_text(hash,source,flags,args,s.sim.as_ref().filter(|_|s.ready)) {
                        return Ok(HostValue::String(text));
                    }
                }
                let text=crate::localization::resolve_unformatted_text(&self.strings,hash,tokens,flags)
                    .or_else(|issue|{
                        if tokens!=0||flags!=0 {return Err(issue);}
                        let source=self.strings.lookup(hash)?;
                        if !source.starts_with("{T0."){return Err(issue);}
                        let snapshot=self.snapshot.read().map_err(|_|"Preference snapshot unavailable")?;
                        let Some(active)=snapshot.sim.as_ref().filter(|sim|snapshot.ready && sim.sim_id!=0 &&
                            sim.species_type==Some(1)) else {return Err(issue)};
                        let Some(HostValue::Object(traits))=snapshot.service_replies.get(bootstrap::TRAIT_DATA_RECORDS_KEY)
                            else {return Err(issue)};
                        // GetAllCASPreferenceItems sorts the original like
                        // descriptions with no arguments. Restrict this local
                        // per-Sim interpretation to the verified active list.
                        let matched=traits.values().any(|record|{
                            let HostValue::Object(row)=record else{return false};
                            matches!(row.get("type"),Some(HostValue::String(ty)) if ty=="22") &&
                            matches!(row.get("description"),Some(HostValue::Object(desc))
                                if desc.get("hash")==Some(&HostValue::Number(f64::from(hash))))
                        });
                        if !matched{return Err(issue);}
                        crate::localization::age_preference(source,active.age.ok_or("Selected age unavailable")?)
                    })
                    .map_err(|issue|format!("LocKey {hash:08X}, {tokens} tokens and flags {flags}. {issue}"))?;
                return Ok(HostValue::String(text.to_owned()));
            }
            if r.bridge != HostBridge::CallGameService {
                return Err("Original bridge has no qualified native binding".into());
            }
            if let Some(value) = self.static_replies.get(&r.name) {
                if r.name == preferences::SERVICE { preferences::validate_selector(r.payload())?; }
                if r.name == occults::SERVICE { return Err("Available-occult data requires original scoped source projection".into()); }
                if occults::TRACKER_SERVICES.contains(&r.name.as_str()) {
                    return Err("Original CAS occult tuning requires the pinned tracker and movie".into());
                }
                return Ok(value.clone());
            }
            if r.name == "CASGetDefaultPronounStrings" {
                return self
                    .default_pronouns
                    .as_ref()
                    .map(|value| value.packet())
                    .map_err(Clone::clone);
            }
            let s = self
                .snapshot
                .read()
                .map_err(|_| "Editor snapshot lock failed")?;
            if !s.ready {
                return Err("Verified native editor context is not ready".into());
            }
            if occults::TRACKER_SERVICES.contains(&r.name.as_str()) {
                if !self.occult_cas_library || s.service_replies.contains_key(&r.name) {
                    return Err("Original CAS occult selector has an unqualified or conflicting source".into());
                }
                let tracker = self.occult_tracker.as_ref().ok_or("Original occult tracker source absent")?;
                // The selected movie explicitly defines OCCULT_NONE as zero.
                // The verified tracker contains no such definition. Let
                // OccultStaticData apply its original unset constructor state.
                if r.name == occults::STATIC_SERVICE
                    && matches!(r.args.as_slice(), [HostValue::String(name), HostValue::Number(0.0), HostValue::Bool(false)] if name == occults::STATIC_SERVICE)
                    && s.sim.as_ref().is_some_and(|sim| {
                        sim.observed_fields.get("allOccultTypes") == Some(&HostValue::Number(1.0))
                            && sim.observed_fields.get("occultLayer") == Some(&HostValue::Number(0.0))
                    })
                    && tracker.name_hash(0).is_err()
                {
                    return Ok(HostValue::Null);
                }
                return tracker.cas_reply(r);
            }
            if r.name == occults::SERVICE {
                if s.service_replies.contains_key(occults::SERVICE) {
                    return Err("Original occult menu and explicit service reply conflict".into());
                }
                let id=s.sim.as_ref().ok_or("Verified occult Sim identity absent")?.sim_id;
                occults::validate_selector(r.payload(),id)?;
                let menu=self.menu.as_ref().ok_or("Original occult menu source absent")?;
                let tracker=self.occult_tracker.as_ref().ok_or("Original occult tracker source absent")?;
                let context=s.menu_context.as_ref().ok_or("Verified occult menu context absent")?;
                return menu.available_occults(context,tracker);
            }
            if r.name == "GetAgesData" {
                if let Some(ages) = &self.ages {
                    return ages.reply(r.payload());
                }
            }
            if r.name == "GetGenderApproriateTagData" {
                if let (Some(genders), Some(metadata)) = (&self.gender_tags, &self.tag_metadata) {
                    return tags::gender_reply(genders, metadata, &self.strings, r.payload());
                }
            }
            if r.name == "GetOutfitAppropriateTag" {
                if let Some(outfits) = &self.outfit_tags {
                    return tags::outfit_reply(outfits, r.payload());
                }
            }
            if let Some(menu) = &self.menu {
                if r.name == "GetVoicesDataForAgeSpecies" {
                    return voices::reply(menu, r.payload());
                }
                if menus::MENU_SERVICES.contains(&r.name.as_str()) {
                    let context = s
                        .menu_context
                        .as_ref()
                        .ok_or("Verified source menu context absent")?;
                    return menu
                        .reply(&r.name, context)
                        .ok_or("Source menu selector differs")?;
                }
            }
            if r.name == trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY {
                return Err(
                    "Available-trait table is internal editor state, not a callable source service"
                        .into(),
                );
            }
            if r.name == "GetAllSimTraitsInfo" {
                let pool = s
                    .service_replies
                    .get(trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY)
                    .ok_or("Qualified available-trait group table is not ready")?;
                let id = s
                    .sim
                    .as_ref()
                    .ok_or("Current Sim identity unobserved")?
                    .sim_id;
                return trait_records::reply_pool(pool, id, r.payload());
            }
            if r.name == "CASGetSimInfo" {
                match r.payload() {
                    None | Some(HostValue::Null) | Some(HostValue::Undefined) => {}
                    Some(HostValue::String(id))
                        if s.sim.as_ref().is_some_and(|sim| {
                            sim.sim_id.to_string() == *id
                                && sim.observed_fields.get("occultLayer")
                                    == Some(&HostValue::Number(0.))
                        }) => {}
                    _ => {
                        return Err(
                            "CASGetSimInfo requested an identity absent from the verified snapshot"
                                .into(),
                        );
                    }
                }
            }
            if matches!(
                r.name.as_str(),
                "GetSimAge" | "GetSimGender" | "GetSimSpecies"
            ) && !matches!(
                r.payload(),
                None | Some(HostValue::Null | HostValue::Undefined)
            ) {
                return Err("Current age/gender/species identity selector is not qualified by the observed Sim snapshot".into());
            }
            if let Some(value) = s.reply(&r.name)? {
                if matches!(r.name.as_str(),"CasGetPreferenceItemsForSim"|"CasGetEquippedPreferences"){
                    if !matches!(r.args.as_slice(),[HostValue::String(name),HostValue::Null,HostValue::Bool(false)] if name==&r.name)
                        || !matches!(&value,HostValue::List(_)) {
                        return Err("Original preference call is outside the selected Sim snapshot".into());
                    }
                    if r.name=="CasGetEquippedPreferences" {crate::equipped_traits::validate(&value)?;}
                }
                if r.name=="GetActiveSim" {
                    let expected=s.sim.as_ref().ok_or("No verified active Sim")?.sim_id.to_string();
                    if !matches!(r.args.as_slice(),[HostValue::String(name),HostValue::Null,HostValue::Bool(true)] if name==&r.name)
                        || !matches!(&value,HostValue::String(id) if id==&expected) {
                        return Err("The requested active Sim is outside the verified native selection".into());
                    }
                }
                if r.name=="CASGetNumSimsInFamily" {
                    if !matches!(r.args.as_slice(),
                        [HostValue::String(name), HostValue::Null | HostValue::Undefined, HostValue::Bool(false)]
                            if name == "CASGetNumSimsInFamily") ||
                        !matches!(&value,HostValue::Object(fields) if fields.len()==1 &&
                        matches!(fields.get("numSims"),Some(HostValue::Number(n)) if n.is_finite()&&*n>=1.&&n.fract()==0.)) {
                        return Err("Verified CAS family count is unavailable for this selector".into());
                    }
                }
                if matches!(
                    r.name.as_str(),
                    "CasGetGenderOptionsData" | "GetTraitGroups" | "CasGetEquippedTraits"
                ) && !matches!(
                    r.payload(),
                    None | Some(HostValue::Null | HostValue::Undefined)
                ) {
                    return Err(
                        "Current editor metadata query selector is not qualified for another editor context"
                            .into(),
                    );
                }
                if r.name == "CasGetEquippedTraits" {
                    crate::equipped_traits::validate(&value)?;
                }
                if r.name == "CasGetSimSceneObjectId"
                    && !matches!(
                        r.payload(),
                        None | Some(HostValue::Null | HostValue::Undefined)
                    )
                {
                    return Err(
                        "Scene-object query selector is not qualified for another Sim or object"
                            .into(),
                    );
                }
                if r.name == "CasGetSwatchColorSelectedWithModifier"
                    && !matches!(r.payload(),Some(HostValue::Number(n)) if n.is_finite() && *n==0.)
                {
                    return Err("Selected skin-swatch reply requires exact numeric swatch0; other swatches are unqualified".into());
                }
                if r.name == "GetFamilyInfo" {
                    match r.payload() {
                        None | Some(HostValue::Null) | Some(HostValue::Undefined) => {}
                        Some(HostValue::String(requested)) => {
                            let HostValue::Object(family) = &value else {
                                return Err("Observed household reply is not an Object".into());
                            };
                            if family.get("familyId") != Some(&HostValue::String(requested.clone()))
                            {
                                return Err("GetFamilyInfo requested an identity absent from the verified snapshot".into());
                            }
                        }
                        _ => return Err("GetFamilyInfo selector is unsupported".into()),
                    }
                }
                return Ok(value);
            }
            if !s.action_services.contains(&r.name) {
                return Err(format!(
                    "Original service {} has no qualified native binding",
                    r.name
                ));
            }
            if matches!(r.name.as_str(), "BindDisplayObject" | "UnbindDisplayObject") {
                let operation = display_bindings::parse(r)?;
                let request = display_bindings::DisplayBindingRequest {
                    snapshot_revision: s.revision,
                    request_id: r.request_id,
                    operation,
                    original: r.clone(),
                };
                self.bindings
                    .lock()
                    .map_err(|_| "Source binding registry lock failed")?
                    .admit(request.clone())?;
                self.actions
                    .send(ActorEvent::DisplayBinding(request))
                    .map_err(|_| "Native binding receiver closed")?;
                (self.wake)();
                return Ok(HostValue::Undefined);
            }
            let action = match r.name.as_str() {
                "CasRegisterUIArea" | "CasNotifyUIAreaVisible" |
                "CasClearCachedUIVisibilityMap" | "CasUIStageResized" => {
                    EditorAction::CameraArea(camera_areas::parse(r)?)
                }
                "SetSimView" => {
                    let Some(HostValue::Object(p)) = r.payload() else {
                        return Err("Original SetSimView payload is not an object".into());
                    };
                    let read = |n: &str| match p.get(n) {
                        Some(HostValue::Bool(v)) => Ok(*v),
                        _ => Err(format!("Original SetSimView {n} is not Boolean")),
                    };
                    EditorAction::SetSimView {
                        left: read("left")?,
                        button_down: read("button_down")?,
                    }
                }
                "CasNavigationUndo" | "CasNavigationRedo" => {
                    if r.asynchronous() != Some(true)
                        || !matches!(r.payload(), Some(HostValue::Null))
                    {
                        return Err("Original Undo/Redo request requires its Null payload and true asynchronous flag".into());
                    }
                    if r.name == "CasNavigationUndo" {
                        EditorAction::Undo
                    } else {
                        EditorAction::Redo
                    }
                }
                _ => EditorAction::Service,
            };
            self.actions
                .send(ActorEvent::Action(ActionRequest {
                    snapshot_revision: s.revision,
                    request_id: r.request_id,
                    action,
                    original: r.clone(),
                }))
                .map_err(|_| "Native action receiver closed")?;
            (self.wake)();
            // Queue admission only. Mutation completion is never fabricated;
            // app publishes a new snapshot and the source's inbound messages.
            Ok(HostValue::Undefined)
        })();
        match result {
            Ok(value) => HostReply::Value(value),
            Err(reason) => HostReply::Unavailable(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trait_batch_keeps_full_ids_order_duplicates_and_observed_absence() {
        let packet = |id: &str| {
            HostValue::Object(BTreeMap::from([(
                "id".into(),
                HostValue::String(id.into()),
            )]))
        };
        let large = u64::MAX.to_string();
        let mut s = snapshot();
        s.service_replies.insert(
            bootstrap::TRAIT_DATA_RECORDS_KEY.into(),
            HostValue::Object(BTreeMap::from([
                ("7".into(), packet("7")),
                (large.clone(), packet(&large)),
                ("11".into(), HostValue::Null),
            ])),
        );
        s.validate().unwrap();
        let args = vec![HostValue::List(vec![
            HostValue::String(large.clone()),
            HostValue::String("7".into()),
            HostValue::String(large.clone()),
            HostValue::String("11".into()),
        ])];
        assert_eq!(
            trait_data_reply(&s, &args).unwrap(),
            HostValue::List(vec![
                packet(&large),
                packet("7"),
                packet(&large),
                HostValue::Null
            ])
        );
        assert!(
            trait_data_reply(&s, &[HostValue::List(vec![HostValue::String("42".into())])]).is_err()
        );
        assert!(trait_data_reply(&s, &[HostValue::List(vec![HostValue::Number(7.)])]).is_err());
        assert!(trait_data_reply(&s, &[]).is_err());
        assert!(trait_data_reply(&s, &[HostValue::List(vec![]), HostValue::Null]).is_err());
        assert_eq!(
            trait_data_reply(&s, &[HostValue::List(vec![])]).unwrap(),
            HostValue::List(vec![])
        );
        s.service_replies.insert(
            bootstrap::TRAIT_DATA_RECORDS_KEY.into(),
            HostValue::Object(BTreeMap::from([("7".into(), packet("8"))])),
        );
        assert!(s.validate().is_err());
    }
    #[test]
    fn publishing_keeps_an_accepted_frame_snapshot_immutable_and_shared() {
        let (commands, _receive) = mpsc::sync_channel(1);
        let (_send, events) = mpsc::channel();
        let initial = Arc::new(snapshot());
        let actor = Actor {
            commands,
            events,
            snapshot: Arc::new(RwLock::new(initial.clone())),
            selector_session: Arc::default(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let active = actor.snapshot.read().unwrap().clone();
        assert!(Arc::ptr_eq(&initial, &active));
        let mut next = snapshot();
        next.revision += 1;
        next.sim.as_mut().unwrap().first_name = "New observation".into();
        actor.publish(next).unwrap();
        assert_eq!(active.revision, 7);
        assert_eq!(active.sim.as_ref().unwrap().first_name, "Observed");
        assert_eq!(actor.snapshot.read().unwrap().revision, 8);
        assert!(actor.publish(snapshot()).is_err());
    }
    fn sim() -> ObservedSimInfo {
        ObservedSimInfo {
            sim_id: u64::MAX,
            first_name: "Observed".into(),
            last_name: "Source".into(),
            age: Some(32),
            gender: Some(0x2000),
            species_type: None,
            observed_fields: BTreeMap::new(),
        }
    }
    fn snapshot() -> EditorSnapshot {
        EditorSnapshot {
            revision: 7,
            ready: true,
            sim: Some(sim()),
            ..Default::default()
        }
    }
    fn host(snapshot: EditorSnapshot) -> (SnapshotHost, mpsc::Receiver<ActorEvent>) {
        let (send, receive) = mpsc::channel();
        (
            SnapshotHost {
                manager:None,
                appearance_query:None,
                snapshot: Arc::new(RwLock::new(Arc::new(snapshot))),
                strings: Arc::new(StringBank::from_tables(Vec::new())),
                default_pronouns: Err("Own fixture has no default-pronoun source".into()),
                text_input_focus: Arc::default(),
                selector_session: Arc::default(),
                static_replies: BTreeMap::new(),
                menu: None,
                occult_tracker: None,
                occult_cas_library: false,
                ages: None,
                gender_tags: None,
                outfit_tags: None,
                tag_metadata: None,
                tag_definitions: None,
                tag_categories: None,
                bindings: Arc::new(Mutex::new(display_bindings::BindingRegistry::default())),
                actions: send,
                wake: Arc::new(|| {}),
            },
            receive,
        )
    }
    fn request(name: &str, payload: HostValue, asynchronous: bool) -> HostRequest {
        HostRequest {
            request_id: 31,
            bridge: HostBridge::CallGameService,
            name: name.into(),
            args: vec![
                HostValue::String(name.into()),
                payload,
                HostValue::Bool(asynchronous),
            ],
        }
    }

    #[test]
    fn original_family_count_requires_the_observed_synchronous_no_selector_call() {
        let mut selected = snapshot();
        let count = HostValue::Object([("numSims".into(), HostValue::Number(2.0))].into());
        selected.service_replies.insert("CASGetNumSimsInFamily".into(), count.clone());
        let (host, _) = host(selected);
        let synchronous = request("CASGetNumSimsInFamily", HostValue::Null, false);
        assert!(matches!(host.call(&synchronous), HostReply::Value(value) if value == count));
        let async_call = request("CASGetNumSimsInFamily", HostValue::Null, true);
        assert!(matches!(host.call(&async_call), HostReply::Unavailable(_)));
        let with_selector = request("CASGetNumSimsInFamily", HostValue::String("12".into()), false);
        assert!(matches!(host.call(&with_selector), HostReply::Unavailable(_)));
    }

    #[test]
    #[ignore = "requires the QA21 selected installed occult tracker"]
    fn installed_cas_occult_services_route_through_the_selected_source() {
        let path = std::env::var_os("EXTERNAL_CAS_OCCULT_TRACKER_PACKAGE")
            .expect("select the retained installed tracker provider");
        let (mut host, _) = host(snapshot());
        host.occult_tracker = Some(Arc::new(occults::OccultTrackerSnapshot::load(
            std::path::Path::new(&path), &AtomicBool::new(false),
        ).unwrap()));
        let age = request(occults::MIN_AGE_SERVICE, HostValue::Number(4.0), false);
        assert!(matches!(host.call(&age), HostReply::Unavailable(_)));
        host.occult_cas_library = true;
        assert!(matches!(host.call(&age), HostReply::Value(HostValue::Number(8.0))));
        let static_data = request(occults::STATIC_SERVICE, HostValue::Number(4.0), false);
        let HostReply::Value(HostValue::Object(value)) = host.call(&static_data) else {
            panic!("installed tracker did not reach the original static-data service");
        };
        assert_eq!(value.get("cas_can_delete_alternative_form"), Some(&HostValue::Bool(true)));
        let none = request(occults::MIN_AGE_SERVICE, HostValue::Number(0.0), false);
        assert!(matches!(host.call(&none), HostReply::Unavailable(_)));
        let no_static = request(occults::STATIC_SERVICE, HostValue::Number(0.0), false);
        assert!(matches!(host.call(&no_static), HostReply::Unavailable(_)));
        {
            let mut active = host.snapshot.write().unwrap();
            let sim = Arc::make_mut(&mut active).sim.as_mut().unwrap();
            sim.observed_fields.insert("allOccultTypes".into(), HostValue::Number(1.0));
            sim.observed_fields.insert("occultLayer".into(), HostValue::Number(0.0));
        }
        assert!(matches!(host.call(&no_static), HostReply::Value(HostValue::Null)));
        assert!(matches!(host.call(&none), HostReply::Unavailable(_)));
    }

    #[test]
    fn head_hair_query_routes_through_the_current_editor_snapshot() {
        let (mut host, events) = host(snapshot());
        host.appearance_query = Some(|snapshot, request| {
            assert_eq!(request.name, "CasGetSimHeadHairColor");
            assert_eq!(request.payload(), Some(&HostValue::Null));
            assert_eq!(request.asynchronous(), Some(true));
            Some(HostReply::Value(HostValue::Number(snapshot.revision as f64)))
        });
        let query = request("CasGetSimHeadHairColor", HostValue::Null, true);
        for revision in [11, 12] {
            let mut current = snapshot();
            current.revision = revision;
            *host.snapshot.write().unwrap() = Arc::new(current);
            assert!(matches!(
                host.call(&query),
                HostReply::Value(HostValue::Number(value)) if value == revision as f64
            ));
        }
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn source_camera_areas_follow_typed_actor_events_and_visibility() {
        use crate::camera_areas::{CameraAreaEvent, CameraAreaState, SERVICES};
        use external_cas_room::SourceUiCameraArea;
        let synchronous = |name, fields| {
            request(name, HostValue::Object(BTreeMap::from(fields)), false)
        };
        let register = synchronous("CasRegisterUIArea", [
            ("id".into(), HostValue::Number(1.)), ("deltaX".into(), HostValue::Number(260.)),
        ]);
        let (disabled, rejected) = host(snapshot());
        assert!(matches!(disabled.call(&register), HostReply::Unavailable(_)));
        assert!(rejected.try_recv().is_err());
        let mut declared = snapshot();
        declared.action_services.extend(SERVICES.map(str::to_owned));
        let (host, receive) = host(declared);
        let mut observed = CameraAreaState::default();
        let steps = [
            (register, CameraAreaEvent::Register { id: 1, delta_x: 260 }, None),
            (synchronous("CasNotifyUIAreaVisible", [
                ("id".into(), HostValue::Number(1.)), ("visible".into(), HostValue::Bool(true)),
            ]), CameraAreaEvent::Visibility { id: 1, visible: true }, Some(SourceUiCameraArea::Personality)),
            (request("CasUIStageResized", HostValue::Null, true),
             CameraAreaEvent::StageResized, Some(SourceUiCameraArea::Personality)),
            (request("CasClearCachedUIVisibilityMap", HostValue::Null, true),
             CameraAreaEvent::ClearVisibility, None),
        ];
        for (packet, expected, selected) in steps {
            assert!(matches!(host.call(&packet), HostReply::Value(HostValue::Undefined)));
            let ActorEvent::Action(action) = receive.try_recv().unwrap() else { panic!("expected camera area event") };
            assert_eq!(action.snapshot_revision, 7);
            assert_eq!(action.action, EditorAction::CameraArea(expected));
            observed.observe(expected).unwrap();
            assert_eq!(observed.active().unwrap(), selected);
        }
        let fractional = synchronous("CasRegisterUIArea", [
            ("id".into(), HostValue::Number(2.)), ("deltaX".into(), HostValue::Number(-250.5)),
        ]);
        assert!(matches!(host.call(&fractional), HostReply::Unavailable(_)));
        assert!(receive.try_recv().is_err());
        observed.observe(CameraAreaEvent::Visibility { id: 1, visible: true }).unwrap();
        observed.observe(CameraAreaEvent::Register { id: 2, delta_x: -250 }).unwrap();
        observed.observe(CameraAreaEvent::Visibility { id: 2, visible: true }).unwrap();
        assert!(observed.active().is_err());
        observed.observe(CameraAreaEvent::Visibility { id: 1, visible: false }).unwrap();
        assert_eq!(observed.active().unwrap(), Some(SourceUiCameraArea::ClothingCatalog));
    }
    #[test]
    fn exact_observed_identity_omits_unknown_fields_and_rejects_collisions() {
        let HostValue::Object(p) = sim().packet().unwrap() else {
            panic!()
        };
        assert_eq!(
            p.get("simId"),
            Some(&HostValue::String(u64::MAX.to_string()))
        );
        assert!(!p.contains_key("speciesType"));
        assert!(!p.contains_key("isPregnant"));
        let mut value = sim();
        value
            .observed_fields
            .insert("firstName".into(), HostValue::String("other".into()));
        assert!(value.packet().unwrap_err().contains("duplicated"));
    }
    #[test]
    fn snapshots_reject_handles_nonfinite_deep_values_and_read_action_conflicts() {
        let mut s = snapshot();
        s.service_replies.insert(
            "x".into(),
            HostValue::Object(BTreeMap::from([("deep".into(), HostValue::Avm2Handle(9))])),
        );
        assert!(s.validate().unwrap_err().contains("identities"));
        s.service_replies
            .insert("x".into(), HostValue::Number(f64::NAN));
        assert!(s.validate().unwrap_err().contains("Nonfinite"));
        let mut nested = HostValue::Null;
        for _ in 0..66 {
            nested = HostValue::List(vec![nested]);
        }
        s.service_replies.insert("x".into(), nested);
        assert!(s.validate().unwrap_err().contains("depth"));
        s.service_replies.insert("x".into(), HostValue::Null);
        s.action_services.insert("x".into());
        assert!(s.validate().unwrap_err().contains("both"));
    }
    #[test]
    fn snapshot_revisions_cannot_relabel_changed_content() {
        let mut current = snapshot();
        assert!(accept_snapshot(&mut current, snapshot()).is_ok());
        let mut stale = snapshot();
        stale.revision = 6;
        assert!(accept_snapshot(&mut current, stale).is_err());
        let mut changed = snapshot();
        changed.sim.as_mut().unwrap().first_name = "Changed".into();
        assert!(accept_snapshot(&mut current, changed.clone()).is_err());
        assert_eq!(current, snapshot());
        changed.revision = 8;
        accept_snapshot(&mut current, changed).unwrap();
        assert_eq!(current.revision, 8);
    }
    #[test]
    fn requested_other_sim_is_not_answered_with_current_sim() {
        let (h, _) = host(snapshot());
        assert!(matches!(
            h.call(&request("CASGetSimInfo", HostValue::Null, false)),
            HostReply::Value(HostValue::Object(_))
        ));
        assert!(matches!(
            h.call(&request(
                "CASGetSimInfo",
                HostValue::String(u64::MAX.to_string()),
                false
            )),
            HostReply::Unavailable(_)
        ));
        let mut base = snapshot();
        base.sim
            .as_mut()
            .unwrap()
            .observed_fields
            .insert("occultLayer".into(), HostValue::Number(0.));
        let (base_host, _) = host(base);
        assert!(matches!(
            base_host.call(&request(
                "CASGetSimInfo",
                HostValue::String(u64::MAX.to_string()),
                false
            )),
            HostReply::Value(HostValue::Object(_))
        ));
        assert!(matches!(
            h.call(&request(
                "CASGetSimInfo",
                HostValue::String("42".into()),
                false
            )),
            HostReply::Unavailable(_)
        ));
        assert!(matches!(
            h.call(&request("GetFamilyInfo", HostValue::Null, false)),
            HostReply::Unavailable(_)
        ));
    }
    #[test]
    fn observed_metadata_queries_reject_other_context_selectors() {
        for name in [
            "CasGetGenderOptionsData",
            "GetTraitGroups",
            "CasGetEquippedTraits",
        ] {
            let mut snapshot = snapshot();
            let value = if name == "CasGetEquippedTraits" {
                crate::equipped_traits::project(Some(&[u64::MAX, 7, u64::MAX])).unwrap()
            } else {
                HostValue::List(vec![])
            };
            snapshot.service_replies.insert(name.into(), value.clone());
            let (host, _) = host(snapshot);
            for payload in [HostValue::Null, HostValue::Undefined] {
                assert!(
                    matches!(host.call(&request(name,payload,false)),HostReply::Value(packet) if packet==value)
                );
            }
            let mut noargs = request(name, HostValue::Null, false);
            noargs.args.truncate(1);
            assert!(matches!(host.call(&noargs),HostReply::Value(packet) if packet==value));
            for payload in [
                HostValue::Number(0.),
                HostValue::String("7".into()),
                HostValue::Object(BTreeMap::new()),
            ] {
                assert!(matches!(
                    host.call(&request(name, payload, false)),
                    HostReply::Unavailable(_)
                ));
            }
        }
    }
    #[test]
    fn selected_skin_swatch_packet_never_answers_other_or_unobserved_swatches() {
        let mut snapshot = snapshot();
        let value = HostValue::Object(BTreeMap::from([(
            "dataID".into(),
            HostValue::String("own-observed-tone".into()),
        )]));
        snapshot.service_replies.insert(
            "CasGetSwatchColorSelectedWithModifier".into(),
            value.clone(),
        );
        let (host, _) = host(snapshot);
        assert!(
            matches!(host.call(&request("CasGetSwatchColorSelectedWithModifier",HostValue::Number(0.),false)),HostReply::Value(packet) if packet==value)
        );
        for bad in [
            HostValue::Null,
            HostValue::Undefined,
            HostValue::Number(1.),
            HostValue::Number(0.5),
            HostValue::Number(f64::NAN),
            HostValue::String("0".into()),
        ] {
            assert!(matches!(
                host.call(&request(
                    "CasGetSwatchColorSelectedWithModifier",
                    bad,
                    false
                )),
                HostReply::Unavailable(_)
            ));
        }
    }
    #[test]
    fn available_trait_queries_use_the_current_group_table_without_fallback_arrays() {
        let record = |id: &str| {
            HostValue::Object(BTreeMap::from([
                ("id".into(), HostValue::String(id.into())),
                ("type".into(), HostValue::String("0".into())),
                ("equipped".into(), HostValue::Bool(false)),
                ("conflictTraits".into(), HostValue::Undefined),
            ]))
        };
        let zero = HostValue::List(vec![record("7")]);
        let other = HostValue::List(vec![record("11")]);
        let pool = HostValue::Object(BTreeMap::from([
            ("simId".into(), HostValue::String(u64::MAX.to_string())),
            (
                "groups".into(),
                HostValue::Object(BTreeMap::from([
                    ("0".into(), zero.clone()),
                    ("4294967295".into(), other.clone()),
                ])),
            ),
        ]));
        let mut observed = snapshot();
        observed.service_replies.insert(
            trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY.into(),
            pool,
        );
        observed.validate().unwrap();
        assert!(
            observed
                .reply(trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY)
                .unwrap()
                .is_some()
        );
        let (host, _) = host(observed.clone());
        let query = |group: f64| {
            HostValue::Object(BTreeMap::from([
                ("groupId".into(), HostValue::Number(group)),
                ("simId".into(), HostValue::String(u64::MAX.to_string())),
            ]))
        };
        assert!(
            matches!(host.call(&request("GetAllSimTraitsInfo",query(0.),false)),HostReply::Value(value)if value==zero)
        );
        assert!(
            matches!(host.call(&request("GetAllSimTraitsInfo",query(-1.),false)),HostReply::Value(value)if value==other)
        );
        assert!(matches!(
            host.call(&request("GetAllSimTraitsInfo", query(753.), false)),
            HostReply::Unavailable(_)
        ));
        assert!(matches!(
            host.call(&request(
                trait_records::AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY,
                HostValue::Null,
                false
            )),
            HostReply::Unavailable(_)
        ));
        observed.sim.as_mut().unwrap().sim_id = 7;
        assert!(observed.validate().is_err());
        let mut direct = snapshot();
        direct
            .service_replies
            .insert("GetAllSimTraitsInfo".into(), zero);
        assert!(direct.validate().is_err());
    }
    #[test]
    fn gender_species_getters_keep_native_signedness_and_require_observation() {
        let mut observed = snapshot();
        observed.sim.as_mut().unwrap().species_type = Some(1);
        let (host, _) = host(observed.clone());
        for (name, expected) in [("GetSimGender", 8192.), ("GetSimSpecies", 1.)] {
            for selector in [HostValue::Null, HostValue::Undefined] {
                assert!(
                    matches!(host.call(&request(name,selector,false)),HostReply::Value(HostValue::Number(value)) if value==expected)
                );
            }
            let mut noargs = request(name, HostValue::Null, false);
            noargs.args.truncate(1);
            assert!(
                matches!(host.call(&noargs),HostReply::Value(HostValue::Number(value)) if value==expected)
            );
            for selector in [
                HostValue::String(u64::MAX.to_string()),
                HostValue::Number(0.),
            ] {
                assert!(matches!(
                    host.call(&request(name, selector, false)),
                    HostReply::Unavailable(_)
                ));
            }
            let mut collision = observed.clone();
            collision
                .service_replies
                .insert(name.into(), HostValue::Number(0.));
            assert!(collision.validate().is_err());
        }
        observed.sim.as_mut().unwrap().gender = Some(u32::MAX);
        observed.sim.as_mut().unwrap().species_type = Some(u32::MAX);
        assert_eq!(
            observed.reply("GetSimGender").unwrap(),
            Some(HostValue::Number(-1.))
        );
        assert_eq!(
            observed.reply("GetSimSpecies").unwrap(),
            Some(HostValue::Number(f64::from(u32::MAX)))
        );
        observed.sim.as_mut().unwrap().gender = None;
        observed.sim.as_mut().unwrap().species_type = None;
        assert_eq!(observed.reply("GetSimGender").unwrap(), None);
        assert_eq!(observed.reply("GetSimSpecies").unwrap(), None);
    }
    #[test]
    fn current_age_requires_observed_age_and_never_answers_an_identity_selector() {
        let (h, _) = host(snapshot());
        for payload in [HostValue::Null, HostValue::Undefined] {
            assert!(
                matches!(h.call(&request("GetSimAge", payload, false)),HostReply::Value(HostValue::Number(age)) if age == 32.)
            );
        }
        assert!(matches!(
            h.call(&request(
                "GetSimAge",
                HostValue::String(u64::MAX.to_string()),
                false
            )),
            HostReply::Unavailable(_)
        ));
        let mut unobserved = snapshot();
        unobserved.sim.as_mut().unwrap().age = None;
        let (h, _) = host(unobserved);
        assert!(matches!(
            h.call(&request("GetSimAge", HostValue::Null, false)),
            HostReply::Unavailable(_)
        ));
        let mut conflict = snapshot();
        conflict
            .service_replies
            .insert("GetSimAge".into(), HostValue::Number(64.));
        assert!(conflict.validate().is_err());
    }
    #[test]
    fn admitted_original_actions_keep_revision_arguments_and_no_success_fabrication() {
        let mut s = snapshot();
        s.action_services.insert("CasNavigationUndo".into());
        s.action_services.insert("SetSimView".into());
        let (h, rx) = host(s);
        assert!(matches!(
            h.call(&request("CasNavigationUndo", HostValue::Null, true)),
            HostReply::Value(HostValue::Undefined)
        ));
        let ActorEvent::Action(a) = rx.recv().unwrap() else {
            panic!()
        };
        assert_eq!(a.snapshot_revision, 7);
        assert_eq!(a.request_id, 31);
        assert_eq!(a.action, EditorAction::Undo);
        assert_eq!(a.original.asynchronous(), Some(true));
        assert!(matches!(
            h.call(&request("CasNavigationUndo", HostValue::Null, false)),
            HostReply::Unavailable(_)
        ));
        let payload = HostValue::Object(BTreeMap::from([
            ("left".into(), HostValue::Bool(true)),
            ("button_down".into(), HostValue::Bool(false)),
        ]));
        assert!(matches!(
            h.call(&request("SetSimView", payload, false)),
            HostReply::Value(HostValue::Undefined)
        ));
        let ActorEvent::Action(a) = rx.recv().unwrap() else {
            panic!()
        };
        assert_eq!(
            a.action,
            EditorAction::SetSimView {
                left: true,
                button_down: false
            }
        );
        assert!(matches!(
            h.call(&request("CasNavigationRedo", HostValue::Null, true)),
            HostReply::Unavailable(_)
        ));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn unavailable_context_and_conflicting_static_sources_are_visible() {
        let mut s = snapshot();
        s.ready = false;
        assert_eq!(
            missing_context(&s, &BTreeSet::new(), &BTreeSet::new(), None, None).unwrap(),
            ["verified editor context"]
        );
        let (h, _) = host(s);
        assert!(matches!(
            h.call(&request("CASGetSimInfo", HostValue::Null, false)),
            HostReply::Unavailable(_)
        ));
        assert!(
            missing_context(
                &snapshot(),
                &BTreeSet::new(),
                &BTreeSet::from(["CASGetSimInfo".into()]),
                None,
                None
            )
            .unwrap_err()
            .contains("conflict")
        );
        assert_eq!(
            missing_context(
                &snapshot(),
                &BTreeSet::from(["GetFamilyInfo".into()]),
                &BTreeSet::new(),
                None,
                None
            )
            .unwrap(),
            ["GetFamilyInfo"]
        );
    }
}
