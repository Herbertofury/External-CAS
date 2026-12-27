// SPDX-License-Identifier: GPL-3.0-or-later
//! Private complete-room source memoization. A decoded recipe is unqualified
//! until its exact original source generation AND independent world token pass
//! fresh final owner guards. No game, Tray, Mods or native project is written.
use crate::prepared_disk::application_identity;
use external_cas_assets::{ResourceKey, source_token::SourceToken};
use external_cas_room::*;
use external_cas_scene::GameInstallScope;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::result::Result;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const VERSION: u32 = 1;
const APPLICATION_ID: i32 = 0x4543524d;
const MAGIC: &[u8; 8] = b"ECASRM01";
const MAX_ROW: usize = 128 * 1024 * 1024;
const MAX_META: usize = 8 * 1024 * 1024;
const MAX_RESOURCES: usize = 8192;
const MAX_ROWS: i64 = 4;
const MAX_DB_BYTES: i64 = 256 * 1024 * 1024;
const MAX_HEAP: usize = 256 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    application_sha256: [u8; 32],
    source_sha256: [u8; 32],
    scope_sha256: [u8; 32],
    request_sha256: [u8; 32],
    config_pins: Vec<(PathBuf, String)>,
    game_version: Option<String>,
    game_root: PathBuf,
    world_path: PathBuf,
    world_token: SourceToken,
    protected_roots: Vec<PathBuf>,
    codec_version: u32,
}
impl Binding {
    pub(crate) fn new(
        request: &RoomRequest,
        scope: &GameInstallScope,
        mut roots: Vec<PathBuf>,
        source_sha256: [u8; 32],
        world_token: SourceToken,
    ) -> Result<Self, String> {
        // Cache eligibility stays the application's existing default BASE role;
        // custom Mods/provider/definition/material/LOD requests retain cold load.
        let expected = RoomRequest::installed_base(request.game_root.clone());
        if request
            .game_root
            .canonicalize()
            .map_err(|e| e.to_string())?
            != scope.root
        {
            return Err("Room cache installation differs from source scope".into());
        }
        if format!("{request:?}") != format!("{expected:?}") {
            return Err("Room disk cache requires the exact default BASE request".into());
        }
        roots.insert(0, scope.root.clone());
        roots.push(request.world_path.clone());
        Ok(Self {
            application_sha256: application_identity()?,
            source_sha256,
            scope_sha256: hash(format!("{scope:?}").as_bytes()),
            request_sha256: hash(format!("{request:?}").as_bytes()),
            config_pins: scope
                .configs
                .iter()
                .map(|observation| (observation.path.clone(), observation.sha256.clone()))
                .collect(),
            game_version: scope.observed_game_version.clone(),
            game_root: request.game_root.clone(),
            world_path: request
                .world_path
                .canonicalize()
                .map_err(|e| e.to_string())?,
            world_token,
            protected_roots: roots,
            codec_version: VERSION,
        })
    }
    fn key(&self) -> Result<[u8; 32], String> {
        Ok(hash(&serde_json::to_vec(self).map_err(|e| e.to_string())?))
    }
}
pub(crate) fn path() -> Option<PathBuf> {
    if let Some(path) = crate::storage::portable_prepared("cas-room-v1.sqlite3") {
        return Some(path);
    }
    std::env::var_os("EXTERNAL_CAS_ROOM_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|root| PathBuf::from(root).join("ExternalCAS/Prepared/cas-room-v1.sqlite3"))
        })
}
fn hash(raw: &[u8]) -> [u8; 32] {
    Sha256::digest(raw).into()
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Room cache operation cancelled".into())
    } else {
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    provider_path: PathBuf,
    key: ResourceKey,
    ordinal: u32,
    index_sha256: String,
    payload_sha256: String,
}
impl From<&RoomSourcePin> for Pin {
    fn from(value: &RoomSourcePin) -> Self {
        Self {
            provider_path: value.provider_path.clone(),
            key: value.key,
            ordinal: value.ordinal,
            index_sha256: value.index_sha256.clone(),
            payload_sha256: value.payload_sha256.clone(),
        }
    }
}
impl Pin {
    fn restore(&self) -> RoomSourcePin {
        RoomSourcePin {
            provider_path: self.provider_path.clone(),
            key: self.key,
            ordinal: self.ordinal,
            index_sha256: self.index_sha256.clone(),
            payload_sha256: self.payload_sha256.clone(),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resource {
    pin: Pin,
    blob: usize,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Issue {
    stage: String,
    detail: String,
    required_for_parity: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    pin: Option<Pin>,
    provider_path: PathBuf,
    ordinal: u32,
    priority: Option<i32>,
    deleted: bool,
    read_error: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    key: ResourceKey,
    selected: Pin,
    rule: String,
    candidates: Vec<Candidate>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelRecipe {
    source: usize,
    selected_lod: usize,
    external_lods: Vec<usize>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MeshRecipe {
    object_index: usize,
    model_key: ResourceKey,
    source: usize,
    record_start: usize,
    record_end: usize,
    record_name: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnsupportedRecipe {
    source: usize,
    record_start: usize,
    record_end: usize,
    record_name: u32,
    reason: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordRecipe {
    class: String,
    instance: u64,
    source: usize,
    root_sha256: [u8; 32],
    resource_namespace: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogicalCandidate {
    source_pin: Pin,
    priority: Option<i32>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogicalDecision {
    class: String,
    instance: u64,
    selected: Pin,
    candidates: Vec<LogicalCandidate>,
    rule: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TuningRecipe {
    sources: Vec<usize>,
    cameras: Vec<RecordRecipe>,
    lighting: Vec<RecordRecipe>,
    other_records: Vec<RecordRecipe>,
    simdata: Vec<usize>,
    provider_decisions: Vec<Decision>,
    logical_decisions: Vec<LogicalDecision>,
    config_pins: Vec<(PathBuf, String)>,
    game_version: Option<String>,
    issues: Vec<Issue>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    binding: Binding,
    receipt_sha256: [u8; 32],
    resources: Vec<Resource>,
    world: usize,
    definitions: Vec<usize>,
    models: Vec<ModelRecipe>,
    meshes: Vec<MeshRecipe>,
    textures: Vec<usize>,
    opaque_camera_light: Vec<usize>,
    issues: Vec<Issue>,
    provider_decisions: Vec<Decision>,
    game_version: Option<String>,
    config_pins: Vec<(PathBuf, String)>,
    unsupported_meshes: Vec<UnsupportedRecipe>,
    tuning: TuningRecipe,
    notes: Vec<String>,
}
/// Contains the complete reconstructed source scene, never a cached image.
pub(crate) struct Decoded {
    pub scene: Arc<RoomScene>,
    pub tuning: Arc<CasTuningScene>,
    pub notes: Vec<String>,
    pub conservative_heap_bytes: usize,
}
pub(crate) struct Unqualified {
    binding: Binding,
    decoded: Decoded,
}
impl Unqualified {
    pub(crate) fn scene(&self) -> &RoomScene {
        &self.decoded.scene
    }
    pub(crate) fn qualify(
        self,
        current: &Binding,
        cancel: &AtomicBool,
        fresh_sources: impl FnOnce() -> Result<(), String>,
    ) -> Result<Decoded, String> {
        if &self.binding != current {
            return Err("Room cache source/scope/world/build binding changed".into());
        }
        check(cancel)?;
        fresh_sources()?;
        external_cas_assets::source_token::validate_all(
            &[(
                self.binding.world_path.clone(),
                self.binding.world_token.clone(),
            )],
            cancel,
            |_, _| {},
        )
        .map_err(|e| e.to_string())?;
        check(cancel)?;
        Ok(self.decoded)
    }
}
fn issues(values: &[RoomIssue]) -> Vec<Issue> {
    values
        .iter()
        .map(|v| Issue {
            stage: v.stage.clone(),
            detail: v.detail.clone(),
            required_for_parity: v.required_for_parity,
        })
        .collect()
}
fn decisions(values: &[RoomProviderDecision]) -> Vec<Decision> {
    values
        .iter()
        .map(|v| Decision {
            key: v.key,
            selected: Pin::from(&v.selected),
            rule: v.rule.clone(),
            candidates: v
                .candidates
                .iter()
                .map(|candidate| Candidate {
                    pin: candidate.pin.as_ref().map(Pin::from),
                    provider_path: candidate.provider_path.clone(),
                    ordinal: candidate.ordinal,
                    priority: candidate.priority,
                    deleted: candidate.deleted,
                    read_error: candidate.read_error.clone(),
                })
                .collect(),
        })
        .collect()
}
fn restore_issues(values: Vec<Issue>) -> Vec<RoomIssue> {
    values
        .into_iter()
        .map(|v| RoomIssue {
            stage: v.stage,
            detail: v.detail,
            required_for_parity: v.required_for_parity,
        })
        .collect()
}
fn restore_decisions(values: Vec<Decision>) -> Vec<RoomProviderDecision> {
    values
        .into_iter()
        .map(|v| RoomProviderDecision {
            key: v.key,
            selected: v.selected.restore(),
            rule: v.rule,
            candidates: v
                .candidates
                .into_iter()
                .map(|candidate| RoomProviderCandidate {
                    pin: candidate.pin.map(|p| p.restore()),
                    provider_path: candidate.provider_path,
                    ordinal: candidate.ordinal,
                    priority: candidate.priority,
                    deleted: candidate.deleted,
                    read_error: candidate.read_error,
                })
                .collect(),
        })
        .collect()
}
struct Collector {
    resources: Vec<Arc<RoomResource>>,
    pins: BTreeMap<Vec<u8>, usize>,
    bytes: usize,
}
impl Collector {
    fn add(&mut self, resource: &Arc<RoomResource>) -> Result<usize, String> {
        let identity = serde_json::to_vec(&Pin::from(&resource.pin)).map_err(|e| e.to_string())?;
        if let Some(&index) = self.pins.get(&identity) {
            if self.resources[index].bytes != resource.bytes {
                return Err("Room source pin has conflicting retained bytes".into());
            }
            return Ok(index);
        }
        if resource.pin.payload_sha256 != crate::hash_string(&hash(&resource.bytes))
            || resource.pin.index_sha256.len() != 64
            || !resource
                .pin
                .index_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
        {
            return Err("Room retained source hash is invalid".into());
        }
        self.bytes = self
            .bytes
            .checked_add(resource.bytes.len())
            .ok_or("Room raw resource extent overflow")?;
        if self.resources.len() >= MAX_RESOURCES || self.bytes > MAX_ROW {
            return Err("Room source table exceeds private cache budget".into());
        }
        let index = self.resources.len();
        self.resources.push(resource.clone());
        self.pins.insert(identity, index);
        Ok(index)
    }
    fn find(&self, pin: &RoomSourcePin) -> Result<usize, String> {
        self.pins
            .get(&serde_json::to_vec(&Pin::from(pin)).map_err(|e| e.to_string())?)
            .copied()
            .ok_or("Room source recipe references an unretained original".into())
    }
}
struct HashWriter(Sha256);
impl std::io::Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn serialized_hash(value: &impl Serialize) -> Result<[u8; 32], String> {
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, value).map_err(|e| e.to_string())?;
    Ok(writer.0.finalize().into())
}
#[derive(Serialize)]
struct MeshReceipt<'a> {
    object_index: usize,
    model_key: ResourceKey,
    model_pin: &'a RoomSourcePin,
    record: &'a MeshRecord,
    geometry: &'a MeshGeometry,
    material: &'a Material,
    parameter_material: &'a Option<Material>,
    skin: &'a Option<RoomSkin>,
    material_set: &'a Option<MaterialSet>,
    selected_material_reference: u32,
}
#[derive(Serialize)]
struct ModelReceipt<'a> {
    source: &'a RoomSourcePin,
    container: &'a Rcol,
    header: &'a Model,
    selected_lod: usize,
    external_lods: Vec<&'a RoomSourcePin>,
}
#[derive(Serialize)]
struct TextureReceipt<'a> {
    source: &'a RoomSourcePin,
    width: Option<u32>,
    height: Option<u32>,
    pixel_sha256: Option<[u8; 32]>,
    status: &'a str,
}
#[derive(Serialize)]
struct SceneReceipt<'a> {
    world: &'a RoomSourcePin,
    world_objects: &'a [WorldObject],
    definitions: Vec<(&'a RoomSourcePin, &'a ObjectDefinition)>,
    models: Vec<ModelReceipt<'a>>,
    meshes: Vec<MeshReceipt<'a>>,
    textures: Vec<TextureReceipt<'a>>,
    opaque_camera_light: Vec<&'a RoomSourcePin>,
    issues: &'a [RoomIssue],
    provider_decisions: &'a [RoomProviderDecision],
    game_version: &'a Option<String>,
    config_pins: &'a [(PathBuf, String)],
    unsupported_meshes: &'a [UnsupportedRoomMesh],
}
#[derive(Serialize)]
struct TuningReceipt<'a> {
    sources: Vec<&'a RoomSourcePin>,
    cameras: &'a [CameraTuning],
    lighting: &'a [LightingTuning],
    other_records: &'a [(RoomSourcePin, external_cas_character::ResolvedTuningRecord)],
    provider_decisions: &'a [RoomProviderDecision],
    config_pins: &'a [(PathBuf, String)],
    game_version: &'a Option<String>,
    issues: &'a [RoomIssue],
    simdata: Vec<(&'a RoomSourcePin, &'a DataDocument)>,
    logical_decisions: &'a [LogicalTuningDecision],
}
fn receipt(scene: &RoomScene, tuning: &CasTuningScene) -> Result<[u8; 32], String> {
    serialized_hash(&(
        SceneReceipt {
            world: &scene.world.pin,
            world_objects: &scene.world_objects,
            definitions: scene
                .definitions
                .iter()
                .map(|(source, definition)| (&source.pin, definition))
                .collect(),
            models: scene
                .models
                .iter()
                .map(|m| ModelReceipt {
                    source: &m.source.pin,
                    container: &m.container,
                    header: &m.header,
                    selected_lod: m.selected_lod,
                    external_lods: m.external_lods.iter().map(|s| &s.pin).collect(),
                })
                .collect(),
            meshes: scene
                .meshes
                .iter()
                .map(|m| MeshReceipt {
                    object_index: m.object_index,
                    model_key: m.model_key,
                    model_pin: &m.model_pin,
                    record: &m.record,
                    geometry: &m.geometry,
                    material: &m.material,
                    parameter_material: &m.parameter_material,
                    skin: &m.skin,
                    material_set: &m.material_set,
                    selected_material_reference: m.selected_material_reference,
                })
                .collect(),
            textures: scene
                .textures
                .iter()
                .map(|t| TextureReceipt {
                    source: &t.source.pin,
                    width: t.decoded.as_ref().map(|d| d.0),
                    height: t.decoded.as_ref().map(|d| d.1),
                    pixel_sha256: t.decoded.as_ref().map(|d| hash(&d.2)),
                    status: &t.status,
                })
                .collect(),
            opaque_camera_light: scene.opaque_camera_light.iter().map(|s| &s.pin).collect(),
            issues: &scene.issues,
            provider_decisions: &scene.provider_decisions,
            game_version: &scene.game_version,
            config_pins: &scene.config_pins,
            unsupported_meshes: &scene.unsupported_meshes,
        },
        TuningReceipt {
            sources: tuning.sources.iter().map(|s| &s.pin).collect(),
            cameras: &tuning.cameras,
            lighting: &tuning.lighting,
            other_records: &tuning.other_records,
            provider_decisions: &tuning.provider_decisions,
            config_pins: &tuning.config_pins,
            game_version: &tuning.game_version,
            issues: &tuning.issues,
            simdata: tuning
                .simdata
                .iter()
                .map(|d| (&d.source.pin, &d.document))
                .collect(),
            logical_decisions: &tuning.logical_decisions,
        },
    ))
}
fn capture(
    binding: &Binding,
    scene: &RoomScene,
    tuning: &CasTuningScene,
    notes: &[String],
) -> Result<(Metadata, Vec<Arc<RoomResource>>), String> {
    if scene.meshes.is_empty()
        || tuning.cameras.is_empty()
        || tuning.lighting.is_empty()
        || scene.config_pins != tuning.config_pins
        || scene.game_version != tuning.game_version
        || scene.config_pins != binding.config_pins
        || scene.game_version != binding.game_version
        || scene.world.pin.provider_path
            != RoomRequest::installed_base(binding.game_root.clone()).world_path
        || scene.world.pin.key.type_id != 0x810a102d
    {
        return Err("Complete room/camera/lighting snapshot unavailable".into());
    }
    let mut collector = Collector {
        resources: Vec::new(),
        pins: BTreeMap::new(),
        bytes: 0,
    };
    let world = collector.add(&scene.world)?;
    let definitions = scene
        .definitions
        .iter()
        .map(|(s, _)| collector.add(s))
        .collect::<Result<Vec<_>, _>>()?;
    let models = scene
        .models
        .iter()
        .map(|m| {
            Ok(ModelRecipe {
                source: collector.add(&m.source)?,
                selected_lod: m.selected_lod,
                external_lods: m
                    .external_lods
                    .iter()
                    .map(|s| collector.add(s))
                    .collect::<Result<Vec<_>, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let textures = scene
        .textures
        .iter()
        .map(|t| collector.add(&t.source))
        .collect::<Result<Vec<_>, _>>()?;
    let opaque_camera_light = scene
        .opaque_camera_light
        .iter()
        .map(|s| collector.add(s))
        .collect::<Result<Vec<_>, _>>()?;
    let sources = tuning
        .sources
        .iter()
        .map(|s| collector.add(s))
        .collect::<Result<Vec<_>, _>>()?;
    let simdata = tuning
        .simdata
        .iter()
        .map(|d| collector.add(&d.source))
        .collect::<Result<Vec<_>, _>>()?;
    let meshes = scene
        .meshes
        .iter()
        .map(|m| {
            Ok(MeshRecipe {
                object_index: m.object_index,
                model_key: m.model_key,
                source: collector.find(&m.model_pin)?,
                record_start: m.record.extent.start,
                record_end: m.record.extent.end,
                record_name: m.record.name,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let unsupported_meshes = scene
        .unsupported_meshes
        .iter()
        .map(|m| {
            Ok(UnsupportedRecipe {
                source: collector.find(&m.model_pin)?,
                record_start: m.record.extent.start,
                record_end: m.record.extent.end,
                record_name: m.record.name,
                reason: m.reason.clone(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let record = |class: &str,
                  instance: u64,
                  pin: &RoomSourcePin,
                  root: &external_cas_character::ResolvedTuningNode,
                  namespace: &str|
     -> Result<RecordRecipe, String> {
        Ok(RecordRecipe {
            class: class.into(),
            instance,
            source: collector.find(pin)?,
            root_sha256: serialized_hash(root)?,
            resource_namespace: namespace.into(),
        })
    };
    let cameras = tuning
        .cameras
        .iter()
        .map(|c| {
            record(
                "Client_CASCameraTuning",
                c.instance,
                &c.source_pin,
                &c.source_record,
                &c.resource_namespace,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let lighting = tuning
        .lighting
        .iter()
        .map(|c| {
            record(
                "Client_CASLightingTuning",
                c.instance,
                &c.source_pin,
                &c.source_record,
                &c.resource_namespace,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let other_records = tuning
        .other_records
        .iter()
        .map(|(pin, r)| record(&r.class, r.instance, pin, &r.root, &r.resource_namespace))
        .collect::<Result<Vec<_>, _>>()?;
    let receipt_sha256 = receipt(scene, tuning)?;
    let tuning = TuningRecipe {
        sources,
        cameras,
        lighting,
        other_records,
        simdata,
        provider_decisions: decisions(&tuning.provider_decisions),
        logical_decisions: tuning
            .logical_decisions
            .iter()
            .map(|v| LogicalDecision {
                class: v.class.clone(),
                instance: v.instance,
                selected: Pin::from(&v.selected),
                candidates: v
                    .candidates
                    .iter()
                    .map(|c| LogicalCandidate {
                        source_pin: Pin::from(&c.source_pin),
                        priority: c.priority,
                    })
                    .collect(),
                rule: v.rule.clone(),
            })
            .collect(),
        config_pins: tuning.config_pins.clone(),
        game_version: tuning.game_version.clone(),
        issues: issues(&tuning.issues),
    };
    let metadata = Metadata {
        binding: binding.clone(),
        receipt_sha256,
        resources: collector
            .resources
            .iter()
            .enumerate()
            .map(|(index, s)| Resource {
                pin: Pin::from(&s.pin),
                blob: index,
            })
            .collect(),
        world,
        definitions,
        models,
        meshes,
        textures,
        opaque_camera_light,
        issues: issues(&scene.issues),
        provider_decisions: decisions(&scene.provider_decisions),
        game_version: scene.game_version.clone(),
        config_pins: scene.config_pins.clone(),
        unsupported_meshes,
        tuning,
        notes: notes.to_vec(),
    };
    Ok((metadata, collector.resources))
}
pub(crate) fn encode(
    binding: &Binding,
    scene: &RoomScene,
    tuning: &CasTuningScene,
    notes: &[String],
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    check(cancel)?;
    let (mut metadata, resources) = capture(binding, scene, tuning, notes)?;
    let mut blobs = Vec::<&[u8]>::new();
    let mut by_hash = BTreeMap::<[u8; 32], Vec<usize>>::new();
    for (row, source) in metadata.resources.iter_mut().zip(&resources) {
        check(cancel)?;
        let sha = hash(&source.bytes);
        let existing = by_hash
            .get(&sha)
            .into_iter()
            .flatten()
            .copied()
            .find(|&index| blobs[index] == source.bytes.as_slice());
        row.blob = if let Some(index) = existing {
            index
        } else {
            let index = blobs.len();
            blobs.push(&source.bytes);
            by_hash.entry(sha).or_default().push(index);
            index
        };
    }
    let json = serde_json::to_vec(&metadata).map_err(|e| e.to_string())?;
    if json.len() > MAX_META {
        return Err("Room cache metadata byte budget".into());
    }
    let bytes = 56usize
        .checked_add(json.len())
        .and_then(|n| {
            blobs
                .iter()
                .try_fold(n, |sum, blob| sum.checked_add(8)?.checked_add(blob.len()))
        })
        .ok_or("Room cache encoded extent overflow")?;
    if bytes > MAX_ROW {
        return Err("Room cache raw row budget".into());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(bytes)
        .map_err(|_| "Room cache encoder allocation")?;
    out.extend(MAGIC);
    out.extend(VERSION.to_le_bytes());
    out.extend(binding.key()?);
    out.extend((json.len() as u64).to_le_bytes());
    out.extend((blobs.len() as u32).to_le_bytes());
    out.extend(json);
    for blob in blobs {
        check(cancel)?;
        out.extend((blob.len() as u64).to_le_bytes());
        out.extend(blob)
    }
    // Validate every typed field and actual pixel/geometry receipt while still
    // on the background writer, before any durable cache row is committed.
    decode(binding, &out, cancel)?;
    Ok(out)
}
struct Reader<'a> {
    raw: &'a [u8],
    at: usize,
    owned: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).ok_or("Room cache offset overflow")?;
        let out = self.raw.get(self.at..end).ok_or("Room cache truncated")?;
        self.at = end;
        Ok(out)
    }
    fn u64(&mut self) -> Result<usize, String> {
        usize::try_from(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
            .map_err(|_| "Room cache extent overflow".into())
    }
    fn charge(&mut self, n: usize) -> Result<(), String> {
        self.owned = self
            .owned
            .checked_add(n)
            .ok_or("Room cache allocation overflow")?;
        if self.owned > MAX_HEAP {
            return Err("Room cache reconstructed heap budget".into());
        }
        Ok(())
    }
}
fn get_resource(
    resources: &[Arc<RoomResource>],
    index: usize,
) -> Result<Arc<RoomResource>, String> {
    resources
        .get(index)
        .cloned()
        .ok_or("Room cache resource reference outside table".into())
}
fn read_metadata<'a>(
    binding: &Binding,
    raw: &'a [u8],
    cancel: &AtomicBool,
) -> Result<(Metadata, Vec<Arc<RoomResource>>, Reader<'a>), String> {
    check(cancel)?;
    if raw.len() > MAX_ROW || binding.codec_version != VERSION {
        return Err("Room cache row/version budget".into());
    }
    let mut r = Reader {
        raw,
        at: 0,
        owned: raw.len(),
    };
    if r.take(8)? != MAGIC
        || u32::from_le_bytes(r.take(4)?.try_into().unwrap()) != VERSION
        || r.take(32)? != binding.key()?
    {
        return Err("Room cache format/source/build binding differs".into());
    }
    let json_len = r.u64()?;
    let blob_count = u32::from_le_bytes(r.take(4)?.try_into().unwrap()) as usize;
    if json_len > MAX_META || blob_count > MAX_RESOURCES {
        return Err("Room cache metadata/blob count budget".into());
    }
    // Fixed-shape metadata has no arbitrary recursive values. This allowance
    // bounds Vec/string expansion before Deserialize, not after allocation.
    r.charge(
        json_len
            .checked_mul(24)
            .ok_or("Room metadata allocation overflow")?,
    )?;
    let metadata: Metadata =
        serde_json::from_slice(r.take(json_len)?).map_err(|e| e.to_string())?;
    if metadata.binding != *binding
        || metadata.resources.len() > MAX_RESOURCES
        || metadata.models.len() > 4096
        || metadata.meshes.len() > 4096
        || metadata.definitions.len() > 4096
        || metadata.textures.len() > 256
        || metadata.unsupported_meshes.len() > 4096
        || metadata.tuning.cameras.len() > 256
        || metadata.tuning.lighting.len() > 256
        || metadata.tuning.other_records.len() > 4096
    {
        return Err("Room cache recipe count/binding budget".into());
    }
    let mut blobs = Vec::with_capacity(blob_count);
    for _ in 0..blob_count {
        check(cancel)?;
        let n = r.u64()?;
        if n > MAX_ROW {
            return Err("Room cache blob extent budget".into());
        }
        blobs.push(r.take(n)?)
    }
    if r.at != raw.len() {
        return Err("Room cache trailing bytes".into());
    }
    let mut resources = Vec::with_capacity(metadata.resources.len());
    for resource in &metadata.resources {
        check(cancel)?;
        let raw = blobs
            .get(resource.blob)
            .ok_or("Room cache blob reference outside table")?;
        if resource.pin.payload_sha256 != crate::hash_string(&hash(raw))
            || resource.pin.index_sha256.len() != 64
            || !resource
                .pin
                .index_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
        {
            return Err("Room cache original resource hash differs".into());
        }
        r.charge(raw.len() + 256)?;
        resources.push(Arc::new(RoomResource {
            pin: resource.pin.restore(),
            bytes: raw.to_vec(),
        }));
    }
    Ok((metadata, resources, r))
}
fn container(
    index: usize,
    resources: &[Arc<RoomResource>],
    cache: &mut BTreeMap<usize, Arc<Rcol>>,
    budget: &mut Reader<'_>,
) -> Result<Arc<Rcol>, String> {
    if let Some(value) = cache.get(&index) {
        return Ok(value.clone());
    }
    let source = get_resource(resources, index)?;
    let word = |at: usize| -> Result<usize, String> {
        Ok(u32::from_le_bytes(
            source
                .bytes
                .get(at..at + 4)
                .ok_or("Room cached RCOL header truncated")?
                .try_into()
                .unwrap(),
        ) as usize)
    };
    let external = word(12)?;
    let internal = word(16)?;
    if external > 8192 || internal > 8192 {
        return Err("Room cached RCOL chunk count budget".into());
    }
    budget.charge(
        source
            .bytes
            .len()
            .saturating_mul(6)
            .saturating_add((external + internal).saturating_mul(256)),
    )?;
    let value = Arc::new(Rcol::parse(&source.bytes)?);
    cache.insert(index, value.clone());
    Ok(value)
}
fn mesh_record(
    index: usize,
    start: usize,
    end: usize,
    name: u32,
    resources: &[Arc<RoomResource>],
    containers: &mut BTreeMap<usize, Arc<Rcol>>,
    mlods: &mut BTreeMap<(usize, usize), Arc<ModelLodChunk>>,
    budget: &mut Reader<'_>,
) -> Result<MeshRecord, String> {
    let source = get_resource(resources, index)?;
    let rcol = container(index, resources, containers, budget)?;
    let mut matched = None;
    for chunk in &rcol.chunks {
        if &chunk.tag != b"MLOD" {
            continue;
        }
        let key = (index, chunk.extent.start);
        if !mlods.contains_key(&key) {
            let count = u32::from_le_bytes(
                source
                    .bytes
                    .get(chunk.extent.start + 8..chunk.extent.start + 12)
                    .ok_or("Room cached MLOD count truncated")?
                    .try_into()
                    .unwrap(),
            ) as usize;
            if count > 4096 {
                return Err("Room cached MLOD record count budget".into());
            }
            budget.charge(
                count
                    .saturating_mul(512)
                    .saturating_add(source.bytes.len().saturating_mul(2)),
            )?;
            mlods.insert(key, Arc::new(parse_mlod(&source.bytes, chunk)?));
        }
        for record in &mlods[&key].meshes {
            if record.extent.start == start && record.extent.end == end && record.name == name {
                if matched.is_some() {
                    return Err("Room cached mesh source extent ambiguous".into());
                }
                budget.charge(
                    record
                        .joint_references
                        .len()
                        .saturating_mul(4)
                        .saturating_add(512),
                )?;
                matched = Some(record.clone());
            }
        }
    }
    matched.ok_or("Room cached mesh record is absent in original bytes".into())
}
fn restore_tuning(
    recipe: TuningRecipe,
    resources: &[Arc<RoomResource>],
    budget: &mut Reader<'_>,
    cancel: &AtomicBool,
) -> Result<CasTuningScene, String> {
    let mut simdata = Vec::new();
    for index in recipe.simdata {
        check(cancel)?;
        let source = get_resource(resources, index)?;
        let (document, charge) = parse_simdata_with_budget_and_usage(
            &source.bytes,
            cancel,
            MAX_HEAP.saturating_sub(budget.owned),
        )?;
        budget.charge(charge)?;
        simdata.push(CasDataResource { source, document });
    }
    let sources = recipe
        .sources
        .iter()
        .map(|&index| get_resource(resources, index))
        .collect::<Result<Vec<_>, _>>()?;
    let mut records =
        BTreeMap::<(usize, String, u64), external_cas_character::ResolvedTuningRecord>::new();
    for (&index, source) in recipe.sources.iter().zip(&sources) {
        check(cancel)?;
        let classes = &[
            "Client_CASCameraTuning",
            "Client_CASLightingTuning",
            "Client_CASTuning",
        ];
        let (inspected, charge) = if source.pin.key.type_id == 0x62e94d38 {
            external_cas_character::inspect_combined_classes_with_budget(
                &source.bytes,
                classes,
                cancel,
                MAX_HEAP.saturating_sub(budget.owned),
            )
        } else {
            external_cas_character::inspect_tuning_classes_with_budget(
                &source.bytes,
                classes,
                cancel,
                MAX_HEAP.saturating_sub(budget.owned),
            )
        }
        .map_err(|e| e.to_string())?;
        budget.charge(charge)?;
        for record in inspected.records {
            budget.charge(record.class.len().saturating_add(256))?;
            let key = (index, record.class.clone(), record.instance);
            if records.insert(key, record).is_some() {
                return Err("Room cached tuning source contains ambiguous selected records".into());
            }
        }
    }
    let mut take = |row: RecordRecipe| -> Result<
        (external_cas_character::ResolvedTuningRecord, RoomSourcePin),
        String,
    > {
        let record = records
            .remove(&(row.source, row.class.clone(), row.instance))
            .ok_or("Room cached tuning record absent from original source")?;
        if record.resource_namespace != row.resource_namespace
            || serialized_hash(&record.root)? != row.root_sha256
        {
            return Err("Room cached tuning record differs from original source".into());
        }
        let source = get_resource(resources, row.source)?;
        Ok((record, source.pin.clone()))
    };
    let data_for = |group: u32, instance: u64| -> Result<Option<&CasDataResource>, String> {
        let mut matches = simdata
            .iter()
            .filter(|data| data.source.pin.key == ResourceKey::new(0x545ac67a, group, instance));
        let value = matches.next();
        if matches.next().is_some() {
            return Err("Room cached SimData partner is ambiguous".into());
        }
        Ok(value)
    };
    let mut cameras = Vec::new();
    for row in recipe.cameras {
        check(cancel)?;
        let (record, pin) = take(row)?;
        budget.charge(serialized_node_bound(&record.root)?)?;
        let data = data_for(0x005adec7, record.instance)?;
        cameras.push(reconstruct_camera_record(record, pin, data)?);
    }
    let mut lighting = Vec::new();
    for row in recipe.lighting {
        check(cancel)?;
        let (record, pin) = take(row)?;
        budget.charge(serialized_node_bound(&record.root)?)?;
        let data = data_for(0x000a3610, record.instance)?;
        lighting.push(reconstruct_lighting_record(record, pin, data)?);
    }
    let mut other_records = Vec::new();
    for row in recipe.other_records {
        check(cancel)?;
        let (record, pin) = take(row)?;
        other_records.push((pin, record));
    }
    if cameras.is_empty() || lighting.is_empty() {
        return Err("Room cached camera/lighting snapshot is incomplete".into());
    }
    Ok(CasTuningScene {
        sources,
        cameras,
        lighting,
        other_records,
        provider_decisions: restore_decisions(recipe.provider_decisions),
        config_pins: recipe.config_pins,
        game_version: recipe.game_version,
        issues: restore_issues(recipe.issues),
        simdata,
        logical_decisions: recipe
            .logical_decisions
            .into_iter()
            .map(|v| LogicalTuningDecision {
                class: v.class,
                instance: v.instance,
                selected: v.selected.restore(),
                candidates: v
                    .candidates
                    .into_iter()
                    .map(|c| LogicalTuningCandidate {
                        source_pin: c.source_pin.restore(),
                        priority: c.priority,
                    })
                    .collect(),
                rule: v.rule,
            })
            .collect(),
    })
}
fn serialized_node_bound(
    node: &external_cas_character::ResolvedTuningNode,
) -> Result<usize, String> {
    // Reconstructed camera/light scalar/vector containers are bounded by the
    // original selected tree already charged by the budgeted parser. Reserve a
    // second generous allowance before these typed conversion allocations.
    fn visit(
        node: &external_cas_character::ResolvedTuningNode,
        depth: usize,
        nodes: &mut usize,
    ) -> Result<usize, String> {
        *nodes += 1;
        if depth > 64 || *nodes > 100000 {
            return Err("Room tuning conversion node budget".into());
        }
        let mut bytes = 1024usize
            .saturating_add(node.tag.len())
            .saturating_add(node.text.len().saturating_mul(4));
        for (k, v) in &node.attrs {
            bytes = bytes
                .saturating_add(k.len())
                .saturating_add(v.len().saturating_mul(4))
                .saturating_add(256)
        }
        for child in &node.children {
            bytes = bytes.saturating_add(visit(child, depth + 1, nodes)?)
        }
        Ok(bytes)
    }
    visit(node, 0, &mut 0)
}
pub(crate) fn decode(
    binding: &Binding,
    raw: &[u8],
    cancel: &AtomicBool,
) -> Result<Unqualified, String> {
    let (metadata, resources, mut budget) = read_metadata(binding, raw, cancel)?;
    let request = RoomRequest::installed_base(binding.game_root.clone());
    if hash(format!("{request:?}").as_bytes()) != binding.request_sha256 {
        return Err("Room cached BASE request fingerprint differs".into());
    }
    let world = get_resource(&resources, metadata.world)?;
    budget.charge(world.bytes.len().saturating_mul(24))?;
    let world_data = parse_world_data(&world.bytes)?;
    if world_data.objects.len() > 4096 {
        return Err("Room cached world object count budget".into());
    }
    let mut definitions = Vec::new();
    for index in metadata.definitions {
        check(cancel)?;
        let source = get_resource(&resources, index)?;
        budget.charge(source.bytes.len().saturating_mul(8).saturating_add(256))?;
        let definition = parse_object_definition(&source.bytes)?;
        definitions.push((source, definition));
    }
    let mut containers = BTreeMap::new();
    let mut mlods = BTreeMap::new();
    let mut models = Vec::new();
    for row in metadata.models {
        check(cancel)?;
        let source = get_resource(&resources, row.source)?;
        let rcol = container(row.source, &resources, &mut containers, &mut budget)?;
        let headers = rcol
            .chunks
            .iter()
            .filter(|chunk| &chunk.tag == b"MODL")
            .collect::<Vec<_>>();
        if headers.len() != 1 {
            return Err("Room cached model envelope is ambiguous".into());
        }
        budget.charge(source.bytes.len().saturating_mul(4))?;
        let header = parse_model(&source.bytes, &rcol, headers[0])?;
        if header
            .lods
            .get(row.selected_lod)
            .is_none_or(|lod| lod.id != request.lod_id)
        {
            return Err("Room cached selected LOD changed".into());
        }
        let external_lods = row
            .external_lods
            .into_iter()
            .map(|index| get_resource(&resources, index))
            .collect::<Result<Vec<_>, _>>()?;
        models.push(RoomModel {
            source,
            container: rcol.as_ref().clone(),
            header,
            selected_lod: row.selected_lod,
            external_lods,
        });
    }
    let mut meshes = Vec::new();
    let mut vertices = 0usize;
    let mut triangles = 0usize;
    for row in metadata.meshes {
        check(cancel)?;
        let object = world_data
            .objects
            .get(row.object_index)
            .ok_or("Room cached mesh object disappeared")?;
        let mut definition: Option<(&str, &ObjectDefinition)> = None;
        if let Some(instance) = object.definition_instance {
            for (source, value) in &definitions {
                if source.pin.key.instance_id == instance {
                    if definition
                        .as_ref()
                        .is_some_and(|(pin, _)| *pin != source.pin.payload_sha256.as_str())
                    {
                        return Err("Room cached object definition is ambiguous".into());
                    }
                    definition = Some((source.pin.payload_sha256.as_str(), value));
                }
            }
            if definition.is_none() {
                return Err("Room cached object definition is absent".into());
            }
        }
        if object.model_key.is_some_and(|key| key != row.model_key)
            || object.model_key.is_none()
                && !definition.is_some_and(|(_, d)| {
                    d.models().is_some_and(|keys| keys.contains(&row.model_key))
                })
            || !models
                .iter()
                .any(|model| model.source.pin.key == row.model_key)
        {
            return Err("Room cached mesh model is not linked by original world/definition".into());
        }
        let null_rig = definition
            .and_then(|(_, d)| d.links.get(&0xe206ae4f))
            .is_some_and(|keys| !keys.is_empty() && keys.iter().all(|key| key.is_empty()));
        let record = mesh_record(
            row.source,
            row.record_start,
            row.record_end,
            row.record_name,
            &resources,
            &mut containers,
            &mut mlods,
            &mut budget,
        )?;
        if record.vertex_count < 0 || record.primitive_count < 0 {
            return Err("Room cached mesh negative extent".into());
        }
        budget.charge(
            (record.vertex_count as usize)
                .saturating_mul(768)
                .saturating_add((record.primitive_count as usize).saturating_mul(12))
                .saturating_add(
                    get_resource(&resources, row.source)?
                        .bytes
                        .len()
                        .saturating_mul(2),
                ),
        )?;
        let source = get_resource(&resources, row.source)?;
        let rcol = container(row.source, &resources, &mut containers, &mut budget)?;
        let mesh = reconstruct_room_mesh(
            &request,
            &source,
            &rcol,
            row.object_index,
            row.model_key,
            &record,
            null_rig,
            request.max_vertices.saturating_sub(vertices),
            request.max_triangles.saturating_sub(triangles),
            cancel,
        )?;
        vertices += mesh.geometry.source_vertices.len();
        triangles += mesh.geometry.indices.len() / 3;
        meshes.push(mesh);
    }
    let mut textures = Vec::new();
    for index in metadata.textures {
        check(cancel)?;
        let source = get_resource(&resources, index)?;
        let mut pixels = 0usize;
        if source.bytes.len() >= 128 && source.bytes.get(..4) == Some(b"DDS ") {
            let w = u32::from_le_bytes(source.bytes[16..20].try_into().unwrap()) as usize;
            let h = u32::from_le_bytes(source.bytes[12..16].try_into().unwrap()) as usize;
            if w <= 8192 && h <= 8192 {
                pixels = w
                    .checked_mul(h)
                    .and_then(|v| v.checked_mul(4))
                    .ok_or("Room cached texture extent overflow")?;
            }
        }
        budget.charge(
            pixels
                .saturating_mul(3)
                .saturating_add(source.bytes.len().saturating_mul(3)),
        )?;
        let (decoded, status) = match decode_room_texture(&source.bytes) {
            Ok((width, height, rgba, status)) => (Some((width, height, rgba)), status),
            Err(error) => (None, error),
        };
        textures.push(RoomTexture {
            source,
            decoded,
            status,
        });
    }
    let mut unsupported_meshes = Vec::new();
    for row in metadata.unsupported_meshes {
        let record = mesh_record(
            row.source,
            row.record_start,
            row.record_end,
            row.record_name,
            &resources,
            &mut containers,
            &mut mlods,
            &mut budget,
        )?;
        unsupported_meshes.push(UnsupportedRoomMesh {
            model_pin: get_resource(&resources, row.source)?.pin.clone(),
            record,
            reason: row.reason,
        });
    }
    let opaque_camera_light = metadata
        .opaque_camera_light
        .into_iter()
        .map(|index| get_resource(&resources, index))
        .collect::<Result<Vec<_>, _>>()?;
    let scene = RoomScene {
        world,
        world_objects: world_data.objects,
        definitions,
        models,
        meshes,
        textures,
        opaque_camera_light,
        issues: restore_issues(metadata.issues),
        provider_decisions: restore_decisions(metadata.provider_decisions),
        game_version: metadata.game_version,
        config_pins: metadata.config_pins,
        unsupported_meshes,
    };
    let tuning = restore_tuning(metadata.tuning, &resources, &mut budget, cancel)?;
    check(cancel)?;
    if receipt(&scene, &tuning)? != metadata.receipt_sha256 {
        return Err(
            "Room reconstructed source/geometry/pixels/tuning/unknown receipt differs".into(),
        );
    }
    Ok(Unqualified {
        binding: binding.clone(),
        decoded: Decoded {
            scene: Arc::new(scene),
            tuning: Arc::new(tuning),
            notes: metadata.notes,
            conservative_heap_bytes: budget.owned,
        },
    })
}

fn schema(connection: &Connection) -> Result<(), String> {
    let application: i32 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let version: i32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if application != APPLICATION_ID || version != VERSION as i32 {
        return Err("CAS room cache application/schema unsupported".into());
    }
    let objects: Vec<(String, String)> = connection
        .prepare("SELECT type,name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
        .map_err(|e| e.to_string())?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if objects != vec![("table".into(), "cas_room".into())] {
        return Err("CAS room cache schema objects differ".into());
    }
    let columns: Vec<(String, String, i32, i32)> = connection
        .prepare("PRAGMA table_xinfo(cas_room)")
        .map_err(|e| e.to_string())?
        .query_map([], |row| {
            Ok((row.get(1)?, row.get(2)?, row.get(3)?, row.get(5)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if columns
        != vec![
            ("key".into(), "BLOB".into(), 1, 1),
            ("created_ms".into(), "INTEGER".into(), 1, 0),
            ("payload".into(), "BLOB".into(), 1, 0),
            ("digest".into(), "BLOB".into(), 1, 0),
        ]
    {
        return Err("CAS room cache columns differ".into());
    }
    Ok(())
}
pub(crate) fn load(
    path: &Path,
    binding: &Binding,
    cancel: &AtomicBool,
) -> Result<Option<Unqualified>, String> {
    check(cancel)?;
    if !path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "trusted_schema", false)
        .map_err(|e| e.to_string())?;
    schema(&connection)?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|e| e.to_string())?;
    let key = binding.key()?;
    let lengths:Option<(i64,i64,String,String)>=transaction.query_row("SELECT length(payload),length(digest),typeof(payload),typeof(digest) FROM cas_room WHERE key=?1",[key.as_slice()],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional().map_err(|e|e.to_string())?;
    let Some((length, digest_length, payload_type, digest_type)) = lengths else {
        return Ok(None);
    };
    if length < 24
        || length > MAX_ROW as i64
        || digest_length != 32
        || payload_type != "blob"
        || digest_type != "blob"
    {
        return Err("CAS room stored row length/type exceeds budget".into());
    }
    let (payload, digest): (Vec<u8>, Vec<u8>) = transaction
        .query_row(
            "SELECT payload,digest FROM cas_room WHERE key=?1",
            [key.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    check(cancel)?;
    if payload.len() != length as usize || digest.as_slice() != hash(&payload) {
        return Err("CAS room stored row digest differs".into());
    }
    decode(binding, &payload, cancel).map(Some)
}
pub(crate) fn put(
    path: &Path,
    binding: &Binding,
    payload: &[u8],
    cancel: &AtomicBool,
) -> Result<(), String> {
    put_with_hook(path, binding, payload, cancel, || {})
}
fn put_with_hook(
    path: &Path,
    binding: &Binding,
    payload: &[u8],
    cancel: &AtomicBool,
    before_commit: impl FnOnce(),
) -> Result<(), String> {
    check(cancel)?;
    if payload.len() > MAX_ROW {
        return Err("CAS room row write budget".into());
    }
    safe_write_path(path, binding)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?
    }
    safe_write_path(path, binding)?;
    let created = match std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => {
            drop(file);
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error.to_string()),
    };
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "trusted_schema", false)
        .map_err(|e| e.to_string())?;
    if !created {
        schema(&connection)?
    } else {
        connection.execute_batch(&format!("BEGIN IMMEDIATE;PRAGMA application_id={APPLICATION_ID};PRAGMA user_version={VERSION};CREATE TABLE cas_room(key BLOB PRIMARY KEY NOT NULL,created_ms INTEGER NOT NULL,payload BLOB NOT NULL,digest BLOB NOT NULL) WITHOUT ROWID;COMMIT;")).map_err(|e|e.to_string())?;
    }
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|e| e.to_string())?;
    let page_size: i64 = connection
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if page_size <= 0 {
        return Err("CAS room database page size differs".into());
    }
    connection
        .pragma_update(
            None,
            "max_page_count",
            (MAX_DB_BYTES + 8 * 1024 * 1024) / page_size,
        )
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "journal_size_limit", MAX_ROW as i64 + 65536)
        .map_err(|e| e.to_string())?;
    let transaction = connection.transaction().map_err(|e| e.to_string())?;
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis(),
    )
    .map_err(|e| e.to_string())?;
    let key = binding.key()?;
    // Free owned rows before allocating the replacement so steady-state DB
    // pages can be reused. The old row/evictions survive any rolled-back write.
    transaction
        .execute("DELETE FROM cas_room WHERE key=?1", [key.as_slice()])
        .map_err(|e| e.to_string())?;
    loop {
        check(cancel)?;
        let (count, bytes): (i64, i64) = transaction
            .query_row(
                "SELECT count(*),coalesce(sum(length(payload)),0) FROM cas_room",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        if count < MAX_ROWS && bytes.saturating_add(payload.len() as i64) <= MAX_DB_BYTES {
            break;
        }
        transaction.execute("DELETE FROM cas_room WHERE key=(SELECT key FROM cas_room ORDER BY created_ms,key LIMIT 1)",[]).map_err(|e|e.to_string())?;
    }
    transaction
        .execute(
            "INSERT INTO cas_room(key,created_ms,payload,digest) VALUES(?1,?2,?3,?4)",
            params![key.as_slice(), now, payload, hash(payload).as_slice()],
        )
        .map_err(|e| e.to_string())?;
    before_commit();
    check(cancel)?;
    transaction.commit().map_err(|e| e.to_string())?;
    Ok(())
}
fn resolved_new_path(path: &Path) -> Result<PathBuf, String> {
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
        || (!path.is_absolute()
            && path
                .components()
                .any(|part| matches!(part, std::path::Component::Prefix(_))))
    {
        return Err("CAS room cache path has ambiguous parent/drive-relative components".into());
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let mut parent = absolute.as_path();
    let mut suffix = Vec::new();
    while !parent.exists() {
        suffix.push(
            parent
                .file_name()
                .ok_or("CAS room cache path extent")?
                .to_os_string(),
        );
        parent = parent.parent().ok_or("CAS room cache path parent")?;
    }
    let mut resolved = parent.canonicalize().map_err(|e| e.to_string())?;
    for piece in suffix.into_iter().rev() {
        resolved.push(piece);
    }
    Ok(resolved)
}
fn safe_write_path(path: &Path, binding: &Binding) -> Result<(), String> {
    if !path.extension().is_some_and(|value| {
        value.eq_ignore_ascii_case("sqlite3") || value.eq_ignore_ascii_case("db")
    }) {
        return Err("CAS room cache path is not a private database".into());
    }
    let resolved = resolved_new_path(path)?;
    for root in &binding.protected_roots {
        let root = resolved_new_path(root)?;
        if resolved.starts_with(root) {
            return Err(
                "CAS room cache cannot write inside installed game or selected asset roots".into(),
            );
        }
    }
    Ok(())
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Status {
    pub phase: String,
    pub bytes: usize,
    pub elapsed_ms: f64,
    pub issue: Option<String>,
}
/// Start only after source/world validation AND accepted viewport GPU upload.
/// Source trees are immutable Arc-shared; the UI never serializes or deepclones.
pub(crate) struct Publisher {
    cancel: Arc<AtomicBool>,
    status: Arc<std::sync::Mutex<Status>>,
}
impl Publisher {
    pub(crate) fn start(
        path: PathBuf,
        binding: Binding,
        scene: Arc<RoomScene>,
        tuning: Arc<CasTuningScene>,
        notes: Vec<String>,
        repaint: Option<eframe::egui::Context>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let status = Arc::new(std::sync::Mutex::new(Status {
            phase: "queued".into(),
            ..Status::default()
        }));
        let worker_cancel = cancel.clone();
        let worker_status = status.clone();
        let started = std::thread::Builder::new()
            .name("external-cas-room-write".into())
            .spawn(move || {
                let start = Instant::now();
                if let Ok(mut value) = worker_status.lock() {
                    value.phase = "encoding".into()
                }
                let result =
                    encode(&binding, &scene, &tuning, &notes, &worker_cancel).and_then(|bytes| {
                        check(&worker_cancel)?;
                        if let Ok(mut value) = worker_status.lock() {
                            value.phase = "writing".into();
                            value.bytes = bytes.len()
                        }
                        put(&path, &binding, &bytes, &worker_cancel).map(|()| bytes.len())
                    });
                if let Ok(mut value) = worker_status.lock() {
                    value.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
                    match result {
                        Ok(bytes) => {
                            value.phase = "complete".into();
                            value.bytes = bytes;
                        }
                        Err(error) => {
                            value.phase = if worker_cancel.load(Ordering::Relaxed) {
                                "cancelled"
                            } else {
                                "unavailable"
                            }
                            .into();
                            value.issue = Some(error)
                        }
                    }
                }
                if let Some(context) = repaint {
                    context.request_repaint()
                }
            });
        if let Err(error) = started {
            if let Ok(mut value) = status.lock() {
                value.phase = "unavailable".into();
                value.issue = Some(format!("Room cache worker could not start: {error}"))
            }
        }
        Self { cancel, status }
    }
    pub(crate) fn snapshot(&self) -> Option<Status> {
        self.status.try_lock().ok().map(|value| value.clone())
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn own_root() -> PathBuf {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target-fixtures")
            .join(format!(
                "room-disk-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }
    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
    fn chunk(tag: &[u8; 4], raw: &[u8]) -> Vec<u8> {
        [tag.as_slice(), &(raw.len() as u32).to_le_bytes(), raw].concat()
    }
    fn source(key: ResourceKey, bytes: Vec<u8>, provider: &Path) -> Arc<RoomResource> {
        Arc::new(RoomResource {
            pin: RoomSourcePin {
                provider_path: provider.to_path_buf(),
                key,
                ordinal: 0,
                index_sha256: "11".repeat(32),
                payload_sha256: crate::hash_string(&hash(&bytes)),
            },
            bytes,
        })
    }
    fn fixture() -> (Binding, RoomScene, CasTuningScene, Vec<String>) {
        let root = own_root();
        let game = root.join("OwnGame");
        let request = RoomRequest::installed_base(&game);
        std::fs::create_dir_all(request.world_path.parent().unwrap()).unwrap();
        let model_key = ResourceKey::new(0x01661233, 0, 7);
        let mut fields = chunk(b"ID  ", &7u64.to_le_bytes());
        let mut key = model_key.instance_id.to_le_bytes().to_vec();
        key.extend(model_key.type_id.to_le_bytes());
        key.extend(model_key.group_id.to_le_bytes());
        fields.extend(chunk(b"MODL", &key));
        fields.extend(chunk(b"POS ", &words(&[0x80000000, 0, 0])));
        fields.extend(chunk(b"ROT ", &words(&[0, 0, 0, 1f32.to_bits()])));
        fields.extend(chunk(b"SCAL", &1f32.to_le_bytes()));
        fields.extend(chunk(b"FUTR", &[0, 9, 255]));
        let world_raw = chunk(b"OMGS", &chunk(b"OMGR", &chunk(b"OBJ ", &fields)));
        std::fs::write(&request.world_path, &world_raw).unwrap();
        let world = source(
            ResourceKey::new(0x810a102d, 0, 1),
            world_raw,
            &request.world_path,
        );
        let objects = parse_world_data(&world.bytes).unwrap().objects;
        let mut modl = b"MODL".to_vec();
        modl.extend(words(&[0x100, 1]));
        modl.extend(words(&[
            0,
            0x80000000,
            0,
            1f32.to_bits(),
            1f32.to_bits(),
            1f32.to_bits(),
        ]));
        modl.extend(words(&[2, 0, 0, 0, 1f32.to_bits()]));
        let mut mlod = b"MLOD".to_vec();
        mlod.extend(words(&[1, 1, 48, 7, 6, 3, 4, 5, 3, 0, 0, 0, 0, 3, 1]));
        let mut vrtf = b"VRTF".to_vec();
        vrtf.extend(words(&[1, 16, 3, 0]));
        vrtf.extend([0, 0, 7, 0, 1, 0, 8, 8, 2, 0, 6, 12]);
        let mut vbuf = b"VBUF".to_vec();
        vbuf.extend(words(&[1, 0, 0]));
        for x in [0i16, 780, 1560] {
            for v in [x, 0, 0, 780] {
                vbuf.extend(v.to_le_bytes())
            }
            vbuf.extend([127, 255, 127, 0, 0, 0, 0, 0]);
        }
        let mut ibuf = b"IBUF".to_vec();
        ibuf.extend(words(&[1, 1, 0]));
        for index in [0i16, 1, 1] {
            ibuf.extend(index.to_le_bytes())
        }
        let mut matd = b"MATD".to_vec();
        matd.extend(words(&[0x103, 0, SHADER_FULL_BRIGHT, 16, 0, 0]));
        matd.extend(b"MTRL");
        matd.extend(words(&[0, 0, 0]));
        matd.extend([0xff, 0xa1]);
        let chunks = vec![modl, mlod, vrtf, vbuf, ibuf, matd];
        let table = 20 + chunks.len() * 24;
        let mut raw = words(&[3, 6, 0, 0, 6]);
        for i in 0..chunks.len() {
            raw.extend((i as u64 + 1).to_le_bytes());
            raw.extend(words(&[0x1234, 0]));
        }
        let mut at = table;
        for chunk in &chunks {
            raw.extend(words(&[at as u32, chunk.len() as u32]));
            at += chunk.len()
        }
        for chunk in chunks {
            raw.extend(chunk)
        }
        let model = source(model_key, raw, &game.join("Data/Client/own.package"));
        let rcol = Rcol::parse(&model.bytes).unwrap();
        let header = parse_model(&model.bytes, &rcol, &rcol.chunks[0]).unwrap();
        let record = parse_mlod(&model.bytes, &rcol.chunks[1])
            .unwrap()
            .meshes
            .remove(0);
        let mesh = reconstruct_room_mesh(
            &request,
            &model,
            &rcol,
            0,
            model_key,
            &record,
            false,
            100,
            100,
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut dds = vec![0; 132];
        dds[..4].copy_from_slice(b"DDS ");
        for (at, value) in [
            (4, 124u32),
            (8, 8),
            (12, 1),
            (16, 1),
            (20, 4),
            (76, 32),
            (80, 0x41),
            (88, 32),
            (92, 0x00ff0000),
            (96, 0x0000ff00),
            (100, 0x000000ff),
            (104, 0xff000000),
        ] {
            dds[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes())
        }
        dds[128..132].copy_from_slice(&[7, 13, 23, 101]);
        let texture = source(
            ResourceKey::new(0x00b2d882, 0, 9),
            dds,
            &game.join("Data/Client/own.package"),
        );
        let (w, h, pixels, status) = decode_room_texture(&texture.bytes).unwrap();
        let xml=br#"<combined><g/><R n="original"><I c="Client_CASCameraTuning" s="42" n="OwnCamera"><L n="Cameras"><U><E n="CameraRegion">CameraDefault</E><U n="CameraTarget"><T n="x">-0.0</T><T n="y">1</T><T n="z">2</T></U><T n="FOV">35</T><T n="Distance">2</T><T n="OrbitalRotation">0</T><T n="Pitch">-0.25</T></U></L><T n="UnknownFuture">unchanged</T></I><I c="Client_CASLightingTuning" s="43" n="Default"><T n="UnknownFuture">preserved</T></I></R></combined>"#;
        let tuning_source = source(
            ResourceKey::new(0x62e94d38, 0, 10),
            xml.to_vec(),
            &game.join("Data/Simulation/own.package"),
        );
        let inspected = external_cas_character::inspect_combined_classes(
            xml,
            &["Client_CASCameraTuning", "Client_CASLightingTuning"],
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut records = inspected.records.into_iter();
        let camera =
            reconstruct_camera_record(records.next().unwrap(), tuning_source.pin.clone(), None)
                .unwrap();
        let lighting =
            reconstruct_lighting_record(records.next().unwrap(), tuning_source.pin.clone(), None)
                .unwrap();
        let scene = RoomScene {
            world,
            world_objects: objects,
            definitions: Vec::new(),
            models: vec![RoomModel {
                source: model,
                container: rcol,
                header,
                selected_lod: 0,
                external_lods: Vec::new(),
            }],
            meshes: vec![mesh],
            textures: vec![RoomTexture {
                source: texture,
                decoded: Some((w, h, pixels)),
                status,
            }],
            opaque_camera_light: Vec::new(),
            issues: vec![RoomIssue {
                stage: "own-fixture".into(),
                detail: "future bytes preserved".into(),
                required_for_parity: true,
            }],
            provider_decisions: Vec::new(),
            game_version: None,
            config_pins: Vec::new(),
            unsupported_meshes: Vec::new(),
        };
        let tuning = CasTuningScene {
            sources: vec![tuning_source],
            cameras: vec![camera],
            lighting: vec![lighting],
            other_records: Vec::new(),
            provider_decisions: Vec::new(),
            config_pins: Vec::new(),
            game_version: None,
            issues: Vec::new(),
            simdata: Vec::new(),
            logical_decisions: Vec::new(),
        };
        let world_token = external_cas_assets::source_token::observe(
            &request.world_path,
            &AtomicBool::new(false),
        )
        .unwrap();
        let binding = Binding {
            application_sha256: [1; 32],
            source_sha256: [2; 32],
            scope_sha256: [3; 32],
            request_sha256: hash(format!("{request:?}").as_bytes()),
            config_pins: Vec::new(),
            game_version: None,
            game_root: game.clone(),
            world_path: request.world_path.canonicalize().unwrap(),
            world_token,
            protected_roots: vec![game],
            codec_version: VERSION,
        };
        (
            binding,
            scene,
            tuning,
            vec!["own-source fixture only".into()],
        )
    }
    #[test]
    fn complete_raw_room_roundtrip_preserves_geometry_pixels_unknowns_and_tuning_bits() {
        let (binding, scene, tuning, notes) = fixture();
        let cancel = AtomicBool::new(false);
        let bytes = encode(&binding, &scene, &tuning, &notes, &cancel).unwrap();
        let decoded = decode(&binding, &bytes, &cancel).unwrap();
        assert_eq!(
            receipt(&scene, &tuning).unwrap(),
            receipt(&decoded.decoded.scene, &decoded.decoded.tuning).unwrap()
        );
        assert_eq!(decoded.decoded.notes, notes);
        assert_eq!(decoded.decoded.scene.world.bytes, scene.world.bytes);
        assert_eq!(
            decoded.decoded.scene.world_objects[0]
                .position_bits
                .unwrap()[0],
            0x80000000
        );
        assert_eq!(
            decoded.decoded.tuning.cameras[0].cameras[0].camera.target[0].bits,
            0x80000000
        );
        assert_eq!(
            decoded.decoded.scene.textures[0]
                .decoded
                .as_ref()
                .unwrap()
                .2,
            vec![23, 13, 7, 101]
        );
        let result = decoded.qualify(&binding, &cancel, || Ok(())).unwrap();
        assert_eq!(result.scene.meshes[0].geometry.indices, vec![0, 1, 2]);
    }
    #[test]
    fn malformed_partial_future_and_changed_scope_cache_never_restore() {
        let (binding, scene, tuning, notes) = fixture();
        let cancel = AtomicBool::new(false);
        let bytes = encode(&binding, &scene, &tuning, &notes, &cancel).unwrap();
        for end in [0, 8, 12, 44, 55, bytes.len() - 1] {
            assert!(decode(&binding, &bytes[..end], &cancel).is_err())
        }
        let mut future = bytes.clone();
        future[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert!(decode(&binding, &future, &cancel).is_err());
        let mut wrong = binding.clone();
        wrong.source_sha256[0] ^= 1;
        assert!(decode(&wrong, &bytes, &cancel).is_err());
        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(decode(&binding, &bad, &cancel).is_err());
        assert!(decode(&binding, &bytes, &AtomicBool::new(true)).is_err());
        assert!(
            decode(&binding, &bytes, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, || Err("source changed".into()))
                .is_err()
        );
    }
    #[test]
    fn world_pending_writer_and_restored_timestamp_change_refuse_admission() {
        let (binding, scene, tuning, notes) = fixture();
        let cancel = AtomicBool::new(false);
        let bytes = encode(&binding, &scene, &tuning, &notes, &cancel).unwrap();
        let writer = std::fs::File::options()
            .write(true)
            .open(&binding.world_path)
            .unwrap();
        assert!(
            decode(&binding, &bytes, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, || Ok(()))
                .is_err()
        );
        drop(writer);
        let time = std::fs::metadata(&binding.world_path)
            .unwrap()
            .modified()
            .unwrap();
        let mut raw = std::fs::read(&binding.world_path).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        std::fs::write(&binding.world_path, raw).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&binding.world_path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(time))
            .unwrap();
        assert!(
            decode(&binding, &bytes, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, || Ok(()))
                .is_err()
        );
    }
    #[test]
    fn private_sqlite_commit_is_atomic_bounded_and_preserves_unowned_or_future_files() {
        let (binding, scene, tuning, notes) = fixture();
        let cancel = AtomicBool::new(false);
        let bytes = encode(&binding, &scene, &tuning, &notes, &cancel).unwrap();
        let path = own_root().join("own-room.sqlite3");
        assert!(load(&path, &binding, &cancel).unwrap().is_none());
        put(&path, &binding, &bytes, &cancel).unwrap();
        assert!(load(&path, &binding, &cancel).unwrap().is_some());
        let stop = AtomicBool::new(false);
        assert!(
            put_with_hook(&path, &binding, &bytes, &stop, || stop
                .store(true, Ordering::Relaxed))
            .is_err()
        );
        assert!(load(&path, &binding, &cancel).unwrap().is_some());
        let connection = Connection::open(&path).unwrap();
        connection.pragma_update(None, "user_version", 2).unwrap();
        assert!(put(&path, &binding, &bytes, &cancel).is_err());
        let unowned = own_root().join("own-existing.sqlite3");
        std::fs::write(&unowned, b"private original user content").unwrap();
        assert!(put(&unowned, &binding, &bytes, &cancel).is_err());
        assert_eq!(
            std::fs::read(unowned).unwrap(),
            b"private original user content"
        );
        assert!(safe_write_path(&binding.game_root.join("bad.sqlite3"), &binding).is_err());
        assert!(safe_write_path(Path::new("a/../bad.sqlite3"), &binding).is_err());
    }
    #[test]
    #[ignore = "Requires explicit private schema5 catalog/report and authorized installed room; source reads only"]
    fn actual_original_room_complete_codec_and_world_guard() {
        let game = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_ROOM_GAME_ROOT").expect("explicit authorized game"),
        );
        let db = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_ROOM_CATALOG")
                .expect("explicit private schema5 copy"),
        );
        let output = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_ROOM_DISK_OUTPUT")
                .expect("explicit new private output"),
        );
        let connection =
            Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            5
        );
        drop(connection);
        std::fs::create_dir(&output).unwrap();
        let cancel = AtomicBool::new(false);
        let scope = GameInstallScope::discover(&game).unwrap();
        let cache = external_cas_catalog_cache::CatalogCache::open(db).unwrap();
        let catalog = cache
            .try_load_resource_catalog(&scope.package_paths(), &cancel, |_| {})
            .unwrap()
            .unwrap();
        let request = RoomRequest::installed_base(game);
        let world_token =
            external_cas_assets::source_token::observe(&request.world_path, &cancel).unwrap();
        let source_id = catalog
            .authenticated_source_identity_cancellable(&cancel)
            .unwrap()
            .unwrap();
        let binding = Binding::new(&request, &scope, Vec::new(), source_id, world_token).unwrap();
        let config_tokens = scope
            .configs
            .iter()
            .chain(scope.version_observation.iter())
            .map(|o| {
                (
                    o.path.clone(),
                    external_cas_assets::source_token::observe(&o.path, &cancel).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let context = BaseRoomCatalogs::from_source(&request, &scope, &catalog, &cancel)
            .unwrap()
            .unwrap();
        let start = Instant::now();
        let scene = context.load_scene(&request, &cancel, |_| {}).unwrap();
        let cold_scene_ms = start.elapsed().as_secs_f64() * 1000.;
        let start = Instant::now();
        let tuning = context.load_tuning(&request, &cancel, |_| {}).unwrap();
        let cold_tuning_ms = start.elapsed().as_secs_f64() * 1000.;
        context.validate_lookup_identity(&cancel).unwrap();
        scope.revalidate().unwrap();
        catalog.validate_cached_sources(&cancel).unwrap();
        external_cas_assets::source_token::validate_all(&config_tokens, &cancel, |_, _| {})
            .unwrap();
        external_cas_assets::source_token::validate_all(
            &[(binding.world_path.clone(), binding.world_token.clone())],
            &cancel,
            |_, _| {},
        )
        .unwrap();
        let start = Instant::now();
        let payload = encode(&binding, &scene, &tuning, &[], &cancel).unwrap();
        let encode_ms = start.elapsed().as_secs_f64() * 1000.;
        let path = output.join("own-room.sqlite3");
        put(&path, &binding, &payload, &cancel).unwrap();
        let start = Instant::now();
        let candidate = load(&path, &binding, &cancel).unwrap().unwrap();
        let disk_decode_ms = start.elapsed().as_secs_f64() * 1000.;
        let start = Instant::now();
        let decoded = candidate
            .qualify(&binding, &cancel, || {
                scope.revalidate().map_err(|e| e.to_string())?;
                catalog
                    .validate_cached_sources(&cancel)
                    .map_err(|e| e.to_string())?;
                external_cas_assets::source_token::validate_all(&config_tokens, &cancel, |_, _| {})
                    .map_err(|e| e.to_string())?;
                Ok(())
            })
            .unwrap();
        let fresh_guard_ms = start.elapsed().as_secs_f64() * 1000.;
        assert_eq!(
            receipt(&scene, &tuning).unwrap(),
            receipt(&decoded.scene, &decoded.tuning).unwrap()
        );
        let (metadata, originals) = capture(&binding, &scene, &tuning, &[]).unwrap();
        for original in originals {
            let pin = &original.pin;
            let found = metadata.resources.iter().any(|r| {
                r.pin.provider_path == pin.provider_path
                    && r.pin.key == pin.key
                    && r.pin.ordinal == pin.ordinal
                    && r.pin.index_sha256 == pin.index_sha256
                    && r.pin.payload_sha256 == pin.payload_sha256
            });
            assert!(found);
        }
        let report = serde_json::json!({"kind":"actual-original-room-component-not-app-startup","meshes":scene.meshes.len(),"textures":scene.textures.len(),"cameras":tuning.cameras.len(),"lighting":tuning.lighting.len(),"unsupported_meshes_preserved":scene.unsupported_meshes.len(),"raw_resources":metadata.resources.len(),"payload_bytes":payload.len(),"cold_scene_ms":cold_scene_ms,"cold_tuning_ms":cold_tuning_ms,"encode_with_reconstruction_ms":encode_ms,"disk_decode_ms":disk_decode_ms,"fresh_guard_ms":fresh_guard_ms,"conservative_heap_bytes":decoded.conservative_heap_bytes,"full_geometry_pixels_floatbits_unknowns_and_provider_receipt_equal":true,"original_world_token":binding.world_token,"original_source_identity":crate::hash_string(&source_id)});
        std::fs::write(
            output.join("report.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        )
        .unwrap();
    }
}
