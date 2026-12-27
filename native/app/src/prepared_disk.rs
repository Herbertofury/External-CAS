// SPDX-License-Identifier: GPL-3.0-or-later
//! Private, disposable prepared-scene memoization. It never authorizes source
//! reuse: the character worker authenticates the exact source binding before
//! returning an editable result. No installed asset or native project is written.
use crate::{
    character_view::{
        BodyProfileSummary, Identity, PreparationScheduling, PreparationTimings, Receipt,
        SelectedFormSummary,
    },
    viewport,
};
use external_cas_animation::{Clip, FrameLayout, Rig};
use external_cas_assets::{Geometry, geom};
use external_cas_source_ui::HostValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAGIC: &[u8; 8] = b"ECASSCN1";
// The typed swatch changes the row codec. Reuse the bounded database and
// let its existing eviction retire earlier rows with different codec keys.
const VERSION: u32 = 5;
const DATABASE_VERSION: i32 = 1;
const APPLICATION_ID: i32 = 0x45435343;
const MAX_ROW: usize = 128 * 1024 * 1024;
const MAX_META: usize = 8 * 1024 * 1024;
const MAX_BLOBS: usize = 8192;
const MAX_ROWS: i64 = 8;
const MAX_DB_BYTES: i64 = 512 * 1024 * 1024;
const MAX_VERTICES: usize = 2_000_000;
const MAX_INDICES: usize = 12_000_000;
const MAX_DECODED: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub identity: Identity,
    pub household_sha256: [u8; 32],
    pub application_sha256: [u8; 32],
    pub source_sha256: [u8; 32],
    pub codec_version: u32,
}
impl Binding {
    pub(crate) fn new(
        identity: Identity,
        household_sha256: [u8; 32],
        source_sha256: [u8; 32],
    ) -> Result<Self, String> {
        Ok(Self {
            identity,
            household_sha256,
            application_sha256: application_identity()?,
            source_sha256,
            codec_version: VERSION,
        })
    }
    fn key(&self) -> Result<[u8; 32], String> {
        Ok(Sha256::digest(serde_json::to_vec(self).map_err(|e| e.to_string())?).into())
    }
}
pub(crate) fn application_identity() -> Result<[u8; 32], String> {
    static ID: OnceLock<Result<[u8; 32], String>> = OnceLock::new();
    ID.get_or_init(|| {
        use std::io::Read;
        let mut file = std::fs::File::open(std::env::current_exe().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 256 * 1024];
        loop {
            let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        Ok(hash.finalize().into())
    })
    .clone()
}
pub(crate) fn path() -> Option<PathBuf> {
    if let Some(path) = crate::storage::portable_prepared("prepared-scenes-v1.sqlite3") {
        return Some(path);
    }
    std::env::var_os("EXTERNAL_CAS_PREPARED_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|base| {
                PathBuf::from(base).join("ExternalCAS/Prepared/prepared-scenes-v1.sqlite3")
            })
        })
}
type Encoder = Box<dyn FnOnce(&Binding, &AtomicBool) -> Result<Vec<u8>, String> + Send + Sync>;
pub(crate) struct Candidate {
    binding: Binding,
    encode: Encoder,
}
impl Candidate {
    pub(crate) fn new(
        binding: Binding,
        encode: impl FnOnce(&Binding, &AtomicBool) -> Result<Vec<u8>, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            binding,
            encode: Box::new(encode),
        }
    }
}
#[derive(Clone, Default, Serialize)]
pub(crate) struct Status {
    pub phase: String,
    pub written: u64,
    pub skipped: u64,
    pub bytes: usize,
    pub elapsed_ms: f64,
    pub issue: Option<String>,
}
/// One active encode and at most one queued snapshot. All file/codec work stays
/// off the event loop; shutdown only requests cancellation, never joins.
pub(crate) struct Publisher {
    sender: std::sync::mpsc::SyncSender<Candidate>,
    cancel: Arc<AtomicBool>,
    status: Arc<std::sync::Mutex<Status>>,
}
impl Publisher {
    pub(crate) fn start(path: PathBuf, repaint: Option<eframe::egui::Context>) -> Self {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Candidate>(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let status = Arc::new(std::sync::Mutex::new(Status::default()));
        let worker_cancel = cancel.clone();
        let worker_status = status.clone();
        let spawn = std::thread::Builder::new()
            .name("external-cas-prepared-write".into())
            .spawn(move || {
                while !worker_cancel.load(Ordering::Relaxed) {
                    let candidate = match receiver.recv_timeout(Duration::from_millis(100)) {
                        Ok(candidate) => candidate,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    };
                    let start = std::time::Instant::now();
                    if let Ok(mut status) = worker_status.lock() {
                        status.phase = "encoding".into();
                        status.issue = None;
                    }
                    let result =
                        (candidate.encode)(&candidate.binding, &worker_cancel).and_then(|bytes| {
                            check(&worker_cancel)?;
                            if let Ok(mut status) = worker_status.lock() {
                                status.phase = "writing".into();
                                status.bytes = bytes.len();
                            }
                            put(&path, &candidate.binding, &bytes, &worker_cancel)
                                .map(|()| bytes.len())
                        });
                    if let Ok(mut status) = worker_status.lock() {
                        status.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
                        match result {
                            Ok(bytes) => {
                                status.phase = "complete".into();
                                status.written += 1;
                                status.bytes = bytes;
                            }
                            Err(error) => {
                                status.phase = if worker_cancel.load(Ordering::Relaxed) {
                                    "cancelled"
                                } else {
                                    "unavailable"
                                }
                                .into();
                                status.issue = Some(error);
                            }
                        }
                    }
                    if let Some(context) = &repaint {
                        context.request_repaint();
                    }
                }
            });
        if let Err(error) = spawn {
            if let Ok(mut status) = status.lock() {
                status.phase = "unavailable".into();
                status.issue = Some(format!("Prepared cache worker could not start: {error}"));
            }
        }
        Self {
            sender,
            cancel,
            status,
        }
    }
    pub(crate) fn enqueue(&self, candidate: Candidate) {
        if self.sender.try_send(candidate).is_err() {
            if let Ok(mut status) = self.status.try_lock() {
                status.skipped += 1;
            }
        }
    }
    pub(crate) fn snapshot(&self) -> Option<Status> {
        self.status.try_lock().ok().map(|status| status.clone())
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Prepared scene operation cancelled".into())
    } else {
        Ok(())
    }
}
fn hash(raw: &[u8]) -> [u8; 32] {
    Sha256::digest(raw).into()
}
fn field<'a>(value: &'a serde_json::Value, name: &str) -> Result<&'a serde_json::Value, String> {
    value
        .get(name)
        .ok_or_else(|| format!("Prepared metadata field {name} absent"))
}
fn get<T: DeserializeOwned>(value: &serde_json::Value, name: &str) -> Result<T, String> {
    serde_json::from_value(field(value, name)?.clone())
        .map_err(|e| format!("Prepared metadata {name}: {e}"))
}
fn object(value: serde_json::Value) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    value
        .as_object()
        .cloned()
        .ok_or("Prepared metadata object differs".into())
}

/// Explicit literal DTO preserves Undefined and all floating-point bit patterns.
/// VM identities can never cross app launches.
#[derive(Serialize, Deserialize)]
enum Literal {
    Undefined,
    Null,
    Bool(bool),
    Number(u64),
    String(String),
    List(Vec<Literal>),
    Object(BTreeMap<String, Literal>),
}
impl Literal {
    fn observe(value: &HostValue, depth: usize, nodes: &mut usize) -> Result<Self, String> {
        *nodes += 1;
        if depth > 32 || *nodes > 100_000 {
            return Err("Prepared UI literal budget exceeded".into());
        }
        Ok(match value {
            HostValue::Undefined => Self::Undefined,
            HostValue::Null => Self::Null,
            HostValue::Bool(v) => Self::Bool(*v),
            HostValue::Number(v) => Self::Number(v.to_bits()),
            HostValue::String(v) => {
                if v.len() > 1024 * 1024 {
                    return Err("Prepared UI string budget exceeded".into());
                }
                Self::String(v.clone())
            }
            HostValue::List(values) => Self::List(
                values
                    .iter()
                    .map(|v| Self::observe(v, depth + 1, nodes))
                    .collect::<Result<_, _>>()?,
            ),
            HostValue::Object(fields) => Self::Object(
                fields
                    .iter()
                    .map(|(key, value)| Ok((key.clone(), Self::observe(value, depth + 1, nodes)?)))
                    .collect::<Result<_, String>>()?,
            ),
            HostValue::Avm2Handle(_) => {
                return Err("Prepared scenes cannot persist VM handles".into());
            }
        })
    }
    fn restore(self, depth: usize, nodes: &mut usize) -> Result<HostValue, String> {
        *nodes += 1;
        if depth > 32 || *nodes > 100_000 {
            return Err("Prepared UI literal budget exceeded".into());
        }
        Ok(match self {
            Self::Undefined => HostValue::Undefined,
            Self::Null => HostValue::Null,
            Self::Bool(v) => HostValue::Bool(v),
            Self::Number(v) => HostValue::Number(f64::from_bits(v)),
            Self::String(v) => {
                if v.len() > 1024 * 1024 {
                    return Err("Prepared UI string budget exceeded".into());
                }
                HostValue::String(v)
            }
            Self::List(values) => HostValue::List(
                values
                    .into_iter()
                    .map(|v| v.restore(depth + 1, nodes))
                    .collect::<Result<_, _>>()?,
            ),
            Self::Object(fields) => HostValue::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| Ok((key, value.restore(depth + 1, nodes)?)))
                    .collect::<Result<_, String>>()?,
            ),
        })
    }
}
fn literal(value: &HostValue) -> Result<serde_json::Value, String> {
    serde_json::to_value(Literal::observe(value, 0, &mut 0)?).map_err(|e| e.to_string())
}
fn restore_literal(value: serde_json::Value) -> Result<HostValue, String> {
    serde_json::from_value::<Literal>(value)
        .map_err(|e| e.to_string())?
        .restore(0, &mut 0)
}

struct Blobs {
    data: Vec<Vec<u8>>,
    hashes: BTreeMap<[u8; 32], Vec<usize>>,
    shared: BTreeMap<(usize, usize), usize>,
    bytes: usize,
}
impl Blobs {
    fn new() -> Self {
        Self {
            data: vec![],
            hashes: BTreeMap::new(),
            shared: BTreeMap::new(),
            bytes: 0,
        }
    }
    fn add(&mut self, raw: &[u8]) -> Result<usize, String> {
        if raw.len() > MAX_ROW {
            return Err("Prepared binary buffer exceeds budget".into());
        }
        let digest = hash(raw);
        if let Some(ids) = self.hashes.get(&digest) {
            if let Some(id) = ids.iter().copied().find(|id| self.data[*id] == raw) {
                return Ok(id);
            }
        }
        if self.data.len() >= MAX_BLOBS {
            return Err("Prepared binary buffer count exceeds budget".into());
        }
        self.bytes = self
            .bytes
            .checked_add(raw.len())
            .ok_or("Prepared binary size overflow")?;
        if self.bytes > MAX_ROW {
            return Err("Prepared scene exceeds row budget".into());
        }
        let id = self.data.len();
        self.data.push(raw.to_vec());
        self.hashes.entry(digest).or_default().push(id);
        Ok(id)
    }
    fn shared(&mut self, raw: &Arc<[u8]>) -> Result<usize, String> {
        let key = (Arc::as_ptr(raw) as *const u8 as usize, raw.len());
        if let Some(id) = self.shared.get(&key) {
            return Ok(*id);
        }
        let id = self.add(raw)?;
        self.shared.insert(key, id);
        Ok(id)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    vertices: usize,
    indices: usize,
    rgba: usize,
    size: [u32; 2],
    normal_map: Option<NormalPlane>,
    ambient_map: Option<AmbientPlane>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NormalPlane {
    rgba: usize,
    size: [u32; 2],
    uv_transform: [u32; 4],
    scale: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AmbientPlane {
    rgba: usize,
    packed_uv1: usize,
    size: [u32; 2],
    levels: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Geo {
    original: usize,
    vertices: usize,
    uvs: usize,
    indices: usize,
    bones: usize,
    material: usize,
    usages: usize,
    version: u32,
    palette_error: Option<String>,
    shader: u32,
    merge_group: u32,
    sort_order: u32,
    references: Vec<(u32, u32, u64)>,
    uv_stitches: Option<Vec<(u32, Vec<[u32; 2]>)>>,
    seam_stitches: Option<Vec<(u32, u16)>>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RigData {
    original: usize,
    transforms: Vec<(u32, i32, [u32; 3], [u32; 4], [u32; 3])>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipData {
    original: usize,
    explicit_layout: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    binding: Binding,
    parts: Vec<Part>,
    geometry: Vec<Geo>,
    rig: RigData,
    idle: Option<ClipData>,
    receipt: serde_json::Value,
}

fn words(words: impl IntoIterator<Item = u32>) -> Vec<u8> {
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}
fn geo_vertices(vertices: &[geom::Vertex]) -> Result<(Vec<u8>, Vec<u8>), String> {
    if vertices.len() > MAX_VERTICES {
        return Err("Prepared GEOM vertex budget".into());
    }
    let mut output = Vec::with_capacity(vertices.len() * 92);
    let mut uvs = Vec::new();
    for v in vertices {
        for value in v.position.into_iter().chain(v.normal).chain(v.uv) {
            output.extend(value.to_bits().to_le_bytes())
        }
        for value in v.joints {
            output.extend(value.to_le_bytes())
        }
        for value in v.weights {
            output.extend(value.to_bits().to_le_bytes())
        }
        output.extend(v.raw_weights);
        output.push(v.has_skin as u8);
        let flags = (v.vertex_id.is_some() as u8)
            | ((v.tag.is_some() as u8) << 1)
            | ((v.tangent.is_some() as u8) << 2);
        output.push(flags);
        output.extend([0; 2]);
        output.extend(v.vertex_id.unwrap_or_default().to_le_bytes());
        output.extend(v.tag.unwrap_or_default().to_le_bytes());
        for value in v.tangent.unwrap_or_default() {
            output.extend(value.to_bits().to_le_bytes())
        }
        output.extend(
            u32::try_from(uvs.len() / 8)
                .map_err(|_| "Prepared UV extent")?
                .to_le_bytes(),
        );
        output.extend(
            u32::try_from(v.uvs.len())
                .map_err(|_| "Prepared UV count")?
                .to_le_bytes(),
        );
        for uv in &v.uvs {
            for value in uv {
                uvs.extend(value.to_bits().to_le_bytes())
            }
        }
    }
    Ok((output, uvs))
}
fn encode_geo(value: &Geometry, blobs: &mut Blobs) -> Result<Geo, String> {
    let (vertices, uvs) = geo_vertices(&value.vertices)?;
    Ok(Geo {
        original: blobs.add(&value.original)?,
        vertices: blobs.add(&vertices)?,
        uvs: blobs.add(&uvs)?,
        indices: blobs.add(&words(value.indices.iter().copied()))?,
        bones: blobs.add(&words(value.bone_palette.iter().copied()))?,
        material: blobs.add(&value.material)?,
        usages: blobs.add(&words(value.unparsed_vertex_usages.iter().copied()))?,
        version: value.version,
        palette_error: value.palette_error.clone(),
        shader: value.shader,
        merge_group: value.merge_group,
        sort_order: value.sort_order,
        references: value
            .references
            .iter()
            .map(|key| (key.type_id, key.group_id, key.instance_id))
            .collect(),
        uv_stitches: value.uv_stitches.as_ref().map(|values| {
            values
                .iter()
                .map(|v| {
                    (
                        v.vertex_index,
                        v.coordinates
                            .iter()
                            .map(|uv| uv.map(f32::to_bits))
                            .collect(),
                    )
                })
                .collect()
        }),
        seam_stitches: value.seam_stitches.as_ref().map(|values| {
            values
                .iter()
                .map(|v| (v.vertex_index, v.vertex_id))
                .collect()
        }),
    })
}
fn raw_resource(
    pin: &crate::library::SourcePin,
    raw: &[u8],
    parsed: bool,
    blobs: &mut Blobs,
) -> Result<serde_json::Value, String> {
    if crate::hash_string(&hash(raw)) != pin.payload_sha256 {
        return Err("Prepared retained source payload changed".into());
    }
    Ok(serde_json::json!({"pin":pin,"raw":blobs.add(raw)?,"parsed":parsed}))
}
fn encode_traits(
    value: &crate::trait_metadata::TraitSnapshot,
    blobs: &mut Blobs,
) -> Result<serde_json::Value, String> {
    let resources = value
        .resources
        .iter()
        .map(|resource| {
            let mut value = object(raw_resource(
                &resource.pin,
                &resource.original_bytes,
                resource.document.is_some(),
                blobs,
            )?)?;
            value.insert("trait_type".into(), serde_json::json!(resource.trait_type));
            value.insert("issue".into(), serde_json::json!(resource.issue));
            Ok(serde_json::Value::Object(value))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(
        serde_json::json!({"native_ids":value.native_ids,"rows":value.rows,"projection":value.projection,"issues":value.issues,"resources":resources}),
    )
}
fn encode_receipt(receipt: &Receipt, blobs: &mut Blobs) -> Result<serde_json::Value, String> {
    let traits = encode_traits(&receipt.traits, blobs)?;
    let body = &receipt.body_profile;
    let body = serde_json::json!({"selected_instance_name":body.selected_instance_name,"selected_pin":body.selected_pin,"raw":body.original_bytes.as_ref().map(|bytes|blobs.add(bytes)).transpose()?,"parsed":body.document.is_some(),"clothing_preference":body.clothing_preference,"weight_bits":body.native_physique_weights.map(|v|v.map(f32::to_bits)),"max_bits":body.physique_max_weights.map(|v|v.map(f32::to_bits)),"source_pins":body.source_pins,"issues":body.issues});
    let family = &receipt.household_ui;
    let members=family.member_traits.iter().map(|member|Ok(serde_json::json!({"sim_id":member.sim_id,"native_sha256":member.native_sha256,"traits":encode_traits(&member.traits,blobs)?}))).collect::<Result<Vec<_>,String>>()?;
    let documents=family.raw_documents.iter().map(|doc|{if crate::hash_string(&hash(&doc.bytes))!=doc.sha256{return Err("Prepared native document bytes changed".into())}Ok(serde_json::json!({"filename":doc.filename,"sha256":doc.sha256,"raw":blobs.add(&doc.bytes)?}))}).collect::<Result<Vec<_>,String>>()?;
    let family = serde_json::json!({"packet":family.packet.as_ref().map(literal).transpose()?,"issues":family.issues,"summary":family.summary,"family_binding":family.family_binding,"member_traits":members,"source_pins":family.source_pins,"raw_documents":documents});
    let sim = &receipt.sim_info_ui;
    let resources = sim
        .supporting_resources
        .iter()
        .map(|resource| raw_resource(&resource.pin, &resource.original_bytes, true, blobs))
        .collect::<Result<Vec<_>, _>>()?;
    let selected_skin_swatch=sim.selected_skin_swatch.as_ref().map(|swatch|->Result<serde_json::Value,String>{
        if external_cas_tray::sha256(&swatch.original_bytes)!=swatch.pin.payload_sha256{return Err("Prepared selected skin source digest differs".into())}
        Ok(serde_json::json!({"sim_id":swatch.sim_id,"native_form_sha256":swatch.native_form_sha256,"pin":swatch.pin,"raw":blobs.add(&swatch.original_bytes)?,"modifier_bits":swatch.value_range_modifier_bits,"payload":literal(&swatch.payload)?,"issues":swatch.issues}))
    }).transpose()?;
    let head_hair_source = sim
        .head_hair_source
        .as_ref()
        .map(|hair| -> Result<_, String> {
            hair.verify_receipt(receipt)?;
            let mut retained =
                object(raw_resource(&hair.pin, &hair.original_bytes, false, blobs)?)?;
            retained.insert(
                "color".into(),
                serde_json::to_value(&hair.color).map_err(|error| error.to_string())?,
            );
            Ok(serde_json::Value::Object(retained))
        })
        .transpose()?;
    let sim = serde_json::json!({"sim_id":sim.sim_id,"native_sha256":sim.native_sha256,"additional_fields":literal(&HostValue::Object(sim.additional_fields.clone()))?,"trait_records":literal(&HostValue::Object(sim.trait_records.clone()))?,"source_pins":sim.source_pins,"resources":resources,"selected_skin_swatch":selected_skin_swatch,"head_hair_source":head_hair_source,"issues":sim.issues,"unqualified_fields":sim.unqualified_fields});
    let cheat = &receipt.cheat_sheet;
    let cheat = serde_json::json!({"packet":cheat.packet.as_ref().map(literal).transpose()?,"source_pins":cheat.source_pins,"raw":cheat.original_bytes.as_ref().map(|raw|blobs.add(raw)).transpose()?,"parsed":cheat.document.is_some(),"issues":cheat.issues});
    Ok(
        serde_json::json!({"identity":receipt.identity,"packages":receipt.packages,"resources":receipt.resources,"meshes":receipt.meshes,"vertices":receipt.vertices,"triangles":receipt.triangles,"source_pins":receipt.source_pins,"gates":receipt.gates,"atlas_issues":receipt.atlas_issues,"deformation_issues":receipt.deformation_issues,"native_qualified":receipt.native_qualified,"lighting_tuning_instance":receipt.lighting_tuning_instance,"age":receipt.age,"species":receipt.species,"selected_form":receipt.selected_form,"traits":traits,"body":body,"household":family,"sim_info":sim,"cheat_sheet":cheat,"idle_selector_trace":receipt.idle_selector_trace,"idle_issues":receipt.idle_issues,"idle_name":receipt.idle_name}),
    )
}
pub(crate) fn encode(
    binding: &Binding,
    parts: &[viewport::MeshPart],
    geometry: &[Geometry],
    rig: &Rig,
    idle: Option<&Clip>,
    receipt: &Receipt,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    check(cancel)?;
    if !cfg!(target_endian = "little") {
        return Err("Prepared scene byte order unsupported".into());
    }
    if binding.codec_version != VERSION || binding.identity != receipt.identity {
        return Err("Prepared binding identity differs".into());
    }
    let mut blobs = Blobs::new();
    let parts = parts
        .iter()
        .map(|part| {
            check(cancel)?;
            Ok(Part {
                vertices: blobs.add(bytemuck::cast_slice(&part.vertices))?,
                indices: blobs.add(&words(part.indices.iter().copied()))?,
                rgba: blobs.shared(&part.rgba)?,
                size: part.texture_size,
                normal_map: part.normal_map.as_ref().map(|plane| {
                    plane.validate(8192)?;
                    Ok::<_, String>(NormalPlane {
                        rgba: blobs.shared(&plane.rgba)?,
                        size: plane.size,
                        uv_transform: plane.uv_transform.map(f32::to_bits),
                        scale: plane.scale.to_bits(),
                    })
                }).transpose()?,
                ambient_map: part.ambient_map.as_ref().map(|plane| {
                    plane.validate(part.vertices.len(), 8192)?;
                    Ok::<_, String>(AmbientPlane {
                        rgba: blobs.shared(&plane.rgba)?,
                        packed_uv1: blobs.add(bytemuck::cast_slice(&plane.packed_uv1))?,
                        size: plane.size,
                        levels: plane.levels,
                    })
                }).transpose()?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let geometry = geometry
        .iter()
        .map(|value| {
            check(cancel)?;
            encode_geo(value, &mut blobs)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let rig = RigData {
        original: blobs.add(&rig.original)?,
        transforms: rig
            .bones
            .iter()
            .map(|bone| {
                (
                    bone.hash,
                    bone.parent_index,
                    bone.position.map(f32::to_bits),
                    bone.orientation.map(f32::to_bits),
                    bone.scale.map(f32::to_bits),
                )
            })
            .collect(),
    };
    let idle = idle
        .map(|clip| -> Result<ClipData, String> {
            Ok(ClipData {
                original: blobs.add(&clip.original)?,
                explicit_layout: clip
                    .codec
                    .as_ref()
                    .is_some_and(|codec| codec.layout == FrameLayout::StudioExplicit),
            })
        })
        .transpose()?;
    let metadata = Metadata {
        binding: binding.clone(),
        parts,
        geometry,
        rig,
        idle,
        receipt: encode_receipt(receipt, &mut blobs)?,
    };
    let metadata = serde_json::to_vec(&metadata).map_err(|e| e.to_string())?;
    if metadata.len() > MAX_META {
        return Err("Prepared metadata exceeds budget".into());
    }
    let mut output = Vec::new();
    output.extend(MAGIC);
    output.extend(VERSION.to_le_bytes());
    output.extend((metadata.len() as u32).to_le_bytes());
    output.extend((blobs.data.len() as u32).to_le_bytes());
    output.extend((std::mem::size_of::<viewport::Vertex>() as u32).to_le_bytes());
    output.extend(metadata);
    for blob in blobs.data {
        check(cancel)?;
        output.extend((blob.len() as u64).to_le_bytes());
        output.extend(blob);
        if output.len() > MAX_ROW {
            return Err("Prepared scene exceeds row budget".into());
        }
    }
    Ok(output)
}

struct Read<'a> {
    raw: &'a [u8],
    at: usize,
}
impl<'a> Read<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).ok_or("Prepared extent overflow")?;
        let bytes = self
            .raw
            .get(self.at..end)
            .ok_or("Prepared data truncated")?;
        self.at = end;
        Ok(bytes)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }
}
fn blob<'a>(blobs: &'a [&[u8]], id: usize) -> Result<&'a [u8], String> {
    blobs
        .get(id)
        .copied()
        .ok_or("Prepared binary reference outside table".into())
}
fn preflight(metadata: &Metadata, blobs: &[&[u8]], meta_bytes: usize) -> Result<(), String> {
    let mut bytes = 0usize;
    let mut charge = |n: usize| -> Result<(), String> {
        bytes = bytes
            .checked_add(n)
            .ok_or("Prepared decoded allocation overflow")?;
        if bytes > MAX_DECODED {
            return Err("Prepared decoded allocation budget exceeded".into());
        }
        Ok(())
    };
    charge(
        meta_bytes
            .checked_mul(8)
            .ok_or("Prepared metadata allocation overflow")?,
    )?;
    let mut atlases = std::collections::BTreeSet::new();
    for part in &metadata.parts {
        charge(blob(blobs, part.vertices)?.len())?;
        charge(blob(blobs, part.indices)?.len())?;
        if atlases.insert(part.rgba) {
            charge(blob(blobs, part.rgba)?.len())?;
        }
        if let Some(plane) = &part.normal_map {
            if atlases.insert(plane.rgba) {
                charge(blob(blobs, plane.rgba)?.len())?;
            }
        }
        if let Some(plane) = &part.ambient_map {
            if atlases.insert(plane.rgba) {
                charge(blob(blobs, plane.rgba)?.len())?;
            }
            charge(blob(blobs, plane.packed_uv1)?.len())?;
        }
    }
    for value in &metadata.geometry {
        let raw = blob(blobs, value.vertices)?;
        if raw.len() % 92 != 0 {
            return Err("Prepared GEOM vertex extent".into());
        }
        charge(
            (raw.len() / 92)
                .checked_mul(std::mem::size_of::<geom::Vertex>())
                .ok_or("Prepared GEOM allocation overflow")?,
        )?;
        for chunk in raw.chunks_exact(92) {
            let count = u32::from_le_bytes(chunk[88..92].try_into().unwrap()) as usize;
            if count > 64 {
                return Err("Prepared vertex UV count budget".into());
            }
            charge(count * 8)?;
        }
        for id in [
            value.original,
            value.indices,
            value.bones,
            value.material,
            value.usages,
        ] {
            charge(blob(blobs, id)?.len())?;
        }
    }
    charge(
        blob(blobs, metadata.rig.original)?
            .len()
            .checked_mul(8)
            .ok_or("Prepared rig allocation overflow")?,
    )?;
    if let Some(clip) = &metadata.idle {
        charge(
            blob(blobs, clip.original)?
                .len()
                .checked_mul(32)
                .ok_or("Prepared clip allocation overflow")?,
        )?;
    }
    fn receipt(
        value: &serde_json::Value,
        blobs: &[&[u8]],
        charge: &mut impl FnMut(usize) -> Result<(), String>,
    ) -> Result<(), String> {
        match value {
            serde_json::Value::Object(fields) => {
                if let Some(id) = fields.get("raw").and_then(serde_json::Value::as_u64) {
                    let id = usize::try_from(id).map_err(|_| "Prepared retained source extent")?;
                    charge(
                        blob(blobs, id)?
                            .len()
                            .checked_mul(8)
                            .ok_or("Prepared document allocation overflow")?,
                    )?;
                }
                for v in fields.values() {
                    receipt(v, blobs, charge)?;
                }
            }
            serde_json::Value::Array(values) => {
                for v in values {
                    receipt(v, blobs, charge)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    receipt(&metadata.receipt, blobs, &mut charge)
}
fn u32s(raw: &[u8], max: usize) -> Result<Vec<u32>, String> {
    if raw.len() % 4 != 0 || raw.len() / 4 > max {
        return Err("Prepared integer buffer extent".into());
    }
    Ok(raw
        .chunks_exact(4)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
        .collect())
}
fn decode_geo(value: Geo, blobs: &[&[u8]]) -> Result<Geometry, String> {
    let raw = blob(blobs, value.vertices)?;
    if raw.len() % 92 != 0 || raw.len() / 92 > MAX_VERTICES {
        return Err("Prepared GEOM vertex extent".into());
    }
    let uv = blob(blobs, value.uvs)?;
    if uv.len() % 8 != 0 {
        return Err("Prepared GEOM UV extent".into());
    }
    let mut vertices = Vec::with_capacity(raw.len() / 92);
    for chunk in raw.chunks_exact(92) {
        let mut r = Read { raw: chunk, at: 0 };
        let position = [r.f32()?, r.f32()?, r.f32()?];
        let normal = [r.f32()?, r.f32()?, r.f32()?];
        let tex = [r.f32()?, r.f32()?];
        let joints = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];
        let weights = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
        let raw_weights = r.take(4)?.try_into().unwrap();
        let has_skin = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err("Prepared skin boolean differs".into()),
        };
        let flags = r.u8()?;
        if flags & !7 != 0 || r.take(2)? != [0, 0] {
            return Err("Prepared vertex flags differ".into());
        }
        let id = r.u32()? as i32;
        let tag = r.u32()?;
        let tangent = [r.f32()?, r.f32()?, r.f32()?];
        let start = r.u32()? as usize;
        let count = r.u32()? as usize;
        if count > 64 {
            return Err("Prepared vertex UV count budget".into());
        }
        let offset = start.checked_mul(8).ok_or("Prepared UV overflow")?;
        let end = offset
            .checked_add(count * 8)
            .ok_or("Prepared UV overflow")?;
        let source = uv
            .get(offset..end)
            .ok_or("Prepared UV range outside buffer")?;
        let uvs = source
            .chunks_exact(8)
            .map(|v| {
                [
                    f32::from_bits(u32::from_le_bytes(v[..4].try_into().unwrap())),
                    f32::from_bits(u32::from_le_bytes(v[4..].try_into().unwrap())),
                ]
            })
            .collect();
        vertices.push(geom::Vertex {
            position,
            normal,
            uv: tex,
            joints,
            weights,
            raw_weights,
            uvs,
            has_skin,
            vertex_id: (flags & 1 != 0).then_some(id),
            tag: (flags & 2 != 0).then_some(tag),
            tangent: (flags & 4 != 0).then_some(tangent),
        });
    }
    let indices = u32s(blob(blobs, value.indices)?, MAX_INDICES)?;
    if indices
        .iter()
        .any(|index| *index as usize >= vertices.len())
    {
        return Err("Prepared GEOM index outside vertices".into());
    }
    Ok(Geometry {
        original: blob(blobs, value.original)?.to_vec(),
        version: value.version,
        vertices,
        indices,
        bone_palette: u32s(blob(blobs, value.bones)?, 65536)?,
        palette_error: value.palette_error,
        shader: value.shader,
        merge_group: value.merge_group,
        sort_order: value.sort_order,
        references: value
            .references
            .into_iter()
            .map(|(t, g, i)| external_cas_assets::ResourceKey::new(t, g, i))
            .collect(),
        material: blob(blobs, value.material)?.to_vec(),
        unparsed_vertex_usages: u32s(blob(blobs, value.usages)?, 65536)?,
        uv_stitches: value.uv_stitches.map(|values| {
            values
                .into_iter()
                .map(|(vertex_index, coordinates)| geom::UvStitch {
                    vertex_index,
                    coordinates: coordinates
                        .into_iter()
                        .map(|value| value.map(f32::from_bits))
                        .collect(),
                })
                .collect()
        }),
        seam_stitches: value.seam_stitches.map(|values| {
            values
                .into_iter()
                .map(|(vertex_index, vertex_id)| geom::SeamStitch {
                    vertex_index,
                    vertex_id,
                })
                .collect()
        }),
    })
}
fn restore_resource(
    value: &serde_json::Value,
    blobs: &[&[u8]],
    cancel: &AtomicBool,
) -> Result<
    (
        crate::library::SourcePin,
        Vec<u8>,
        Option<external_cas_room::DataDocument>,
    ),
    String,
> {
    let pin: crate::library::SourcePin = get(value, "pin")?;
    let raw = blob(blobs, get(value, "raw")?)?.to_vec();
    if crate::hash_string(&hash(&raw)) != pin.payload_sha256 {
        return Err("Prepared retained source digest differs".into());
    }
    let document = if get::<bool>(value, "parsed")? {
        Some(external_cas_room::parse_simdata(&raw, cancel)?)
    } else {
        None
    };
    Ok((pin, raw, document))
}
fn restore_traits(
    value: &serde_json::Value,
    blobs: &[&[u8]],
    cancel: &AtomicBool,
) -> Result<crate::trait_metadata::TraitSnapshot, String> {
    let values = field(value, "resources")?
        .as_array()
        .ok_or("Prepared trait resources differ")?;
    if values.len() > 4096 {
        return Err("Prepared trait resource budget".into());
    }
    let mut resources = Vec::new();
    for value in values {
        let (pin, original_bytes, document) = restore_resource(value, blobs, cancel)?;
        resources.push(crate::trait_metadata::TraitResource {
            pin,
            original_bytes,
            document,
            trait_type: get(value, "trait_type")?,
            issue: get(value, "issue")?,
        });
    }
    let values = field(value, "rows")?
        .as_array()
        .ok_or("Prepared trait rows differ")?;
    if values.len() > 4096 {
        return Err("Prepared trait row budget".into());
    }
    let rows = values
        .iter()
        .map(|value| {
            Ok(crate::trait_metadata::TraitRow {
                id: get(value, "id")?,
                resource_index: get(value, "resource_index")?,
                trait_type: get(value, "trait_type")?,
                issue: get(value, "issue")?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if rows.iter().any(|row| {
        row.resource_index
            .is_some_and(|index| index >= resources.len())
    }) {
        return Err("Prepared trait row reference differs".into());
    }
    let projection = if field(value, "projection")?.is_null() {
        None
    } else {
        let v = field(value, "projection")?;
        Some(crate::trait_metadata::TraitProjection {
            personality_ids: get(v, "personality_ids")?,
            bonus_trait_ids: get(v, "bonus_trait_ids")?,
            ghost_trait_ids: get(v, "ghost_trait_ids")?,
            preference_like_ids: get(v, "preference_like_ids")?,
            preference_dislike_ids: get(v, "preference_dislike_ids")?,
            other_ids: get(v, "other_ids")?,
        })
    };
    Ok(crate::trait_metadata::TraitSnapshot {
        native_ids: get(value, "native_ids")?,
        rows,
        resources,
        projection,
        issues: get(value, "issues")?,
    })
}
fn optional_packet(value: &serde_json::Value, name: &str) -> Result<Option<HostValue>, String> {
    let value = field(value, name)?;
    if value.is_null() {
        Ok(None)
    } else {
        restore_literal(value.clone()).map(Some)
    }
}
fn packet_map(value: serde_json::Value) -> Result<BTreeMap<String, HostValue>, String> {
    match restore_literal(value)? {
        HostValue::Object(map) => Ok(map),
        _ => Err("Prepared UI table is not an object".into()),
    }
}
fn restore_receipt(
    value: &serde_json::Value,
    blobs: &[&[u8]],
    cancel: &AtomicBool,
) -> Result<Receipt, String> {
    let traits = restore_traits(field(value, "traits")?, blobs, cancel)?;
    let body = field(value, "body")?;
    let original_bytes = get::<Option<usize>>(body, "raw")?
        .map(|id| blob(blobs, id).map(Vec::from))
        .transpose()?;
    let document = if get::<bool>(body, "parsed")? {
        Some(external_cas_room::parse_simdata(
            original_bytes
                .as_deref()
                .ok_or("Prepared body source absent")?,
            cancel,
        )?)
    } else {
        None
    };
    let body_profile = BodyProfileSummary {
        selected_instance_name: get(body, "selected_instance_name")?,
        selected_pin: get(body, "selected_pin")?,
        original_bytes,
        document,
        clothing_preference: get(body, "clothing_preference")?,
        native_physique_weights: get::<Option<[u32; 9]>>(body, "weight_bits")?
            .map(|v| v.map(f32::from_bits)),
        physique_max_weights: get::<Option<[u32; 4]>>(body, "max_bits")?
            .map(|v| v.map(f32::from_bits)),
        source_pins: get(body, "source_pins")?,
        issues: get(body, "issues")?,
    };
    if let (Some(pin), Some(raw)) = (&body_profile.selected_pin, &body_profile.original_bytes) {
        if crate::hash_string(&hash(raw)) != pin.payload_sha256 {
            return Err("Prepared body source digest differs".into());
        }
    }
    let family = field(value, "household")?;
    let members = field(family, "member_traits")?
        .as_array()
        .ok_or("Prepared household members differ")?;
    if members.len() > 64 {
        return Err("Prepared household member budget".into());
    }
    let member_traits = members
        .iter()
        .map(|v| {
            Ok(crate::household_ui::MemberTraits {
                sim_id: get(v, "sim_id")?,
                native_sha256: get(v, "native_sha256")?,
                traits: restore_traits(field(v, "traits")?, blobs, cancel)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let documents = field(family, "raw_documents")?
        .as_array()
        .ok_or("Prepared native documents differ")?;
    let raw_documents = documents
        .iter()
        .map(|v| {
            let bytes = blob(blobs, get(v, "raw")?)?.to_vec();
            let sha256: String = get(v, "sha256")?;
            if crate::hash_string(&hash(&bytes)) != sha256 {
                return Err("Prepared native document digest differs".into());
            }
            Ok(crate::household_ui::RawDocument {
                filename: get(v, "filename")?,
                sha256,
                bytes,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let binding = field(family, "family_binding")?;
    let family_binding = if binding.is_null() {
        None
    } else {
        Some(crate::household_ui::FamilyBinding {
            imported_current_family_id: get(binding, "imported_current_family_id")?,
            tray_template_family_id: get(binding, "tray_template_family_id")?,
            tray_instance_id: get(binding, "tray_instance_id")?,
            policy: get(binding, "policy")?,
            namespace_note: get(binding, "namespace_note")?,
        })
    };
    let household_ui = crate::household_ui::HouseholdSnapshot {
        packet: optional_packet(family, "packet")?,
        issues: get(family, "issues")?,
        summary: get(family, "summary")?,
        family_binding,
        member_traits,
        source_pins: get(family, "source_pins")?,
        raw_documents,
    };
    let sim = field(value, "sim_info")?;
    let additional_fields = packet_map(field(sim, "additional_fields")?.clone())?;
    let trait_records = packet_map(field(sim, "trait_records")?.clone())?;
    let supporting_resources = field(sim, "resources")?
        .as_array()
        .ok_or("Prepared UI sources differ")?
        .iter()
        .map(|v| {
            let (pin, original_bytes, document) = restore_resource(v, blobs, cancel)?;
            Ok(crate::sim_info_ui::UiSourceResource {
                pin,
                original_bytes,
                document: document.ok_or("Prepared UI document absent")?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let skin = field(sim, "selected_skin_swatch")?;
    let selected_skin_swatch = if skin.is_null() {
        None
    } else {
        let raw = blob(blobs, get(skin, "raw")?)?.to_vec();
        let modifier = f32::from_bits(get(skin, "modifier_bits")?);
        let mut swatch = crate::selected_swatch_ui::SelectedSkinSwatch::from_source(
            get(skin, "sim_id")?,
            get(skin, "native_form_sha256")?,
            get(skin, "pin")?,
            raw,
            Some(modifier),
            cancel,
        )?;
        if literal(&swatch.payload)? != *field(skin, "payload")? {
            return Err("Prepared selected skin source projection differs".into());
        }
        swatch.issues = get(skin, "issues")?;
        Some(swatch)
    };
    let hair = field(sim, "head_hair_source")?;
    let head_hair_source = if hair.is_null() {
        None
    } else {
        Some(crate::original_appearance::HeadHairSource::from_retained(
            get(hair, "color")?,
            get(hair, "pin")?,
            Arc::from(blob(blobs, get(hair, "raw")?)?),
        )?)
    };
    let sim_info_ui = crate::sim_info_ui::SimInfoSnapshot {
        sim_id: get(sim, "sim_id")?,
        native_sha256: get(sim, "native_sha256")?,
        additional_fields_json: crate::sim_info_ui::json(&HostValue::Object(
            additional_fields.clone(),
        )),
        trait_records_json: crate::sim_info_ui::json(&HostValue::Object(trait_records.clone())),
        additional_fields,
        trait_records,
        source_pins: get(sim, "source_pins")?,
        supporting_resources,
        selected_skin_swatch,
        head_hair_source,
        issues: get(sim, "issues")?,
        unqualified_fields: get(sim, "unqualified_fields")?,
    };
    let cheat = field(value, "cheat_sheet")?;
    let packet = optional_packet(cheat, "packet")?;
    let original_bytes = get::<Option<usize>>(cheat, "raw")?
        .map(|id| blob(blobs, id).map(Vec::from))
        .transpose()?;
    let document = if get::<bool>(cheat, "parsed")? {
        Some(external_cas_room::parse_simdata(
            original_bytes
                .as_deref()
                .ok_or("Prepared keyboard source absent")?,
            cancel,
        )?)
    } else {
        None
    };
    let cheat_sheet = crate::cheat_sheet::CheatSheetSnapshot {
        packet_json: packet
            .as_ref()
            .map(crate::sim_info_ui::json)
            .unwrap_or_default(),
        packet,
        source_pins: get(cheat, "source_pins")?,
        original_bytes,
        document,
        issues: get(cheat, "issues")?,
    };
    let selected = field(value, "selected_form")?;
    let selected_form = if selected.is_null() {
        None
    } else {
        Some(SelectedFormSummary {
            alternate: get(selected, "alternate")?,
            occult_form_index: get(selected, "occult_form_index")?,
            occult_type: get(selected, "occult_type")?,
            native_alternate_available: get(selected, "native_alternate_available")?,
        })
    };
    Ok(Receipt {
        identity: get(value, "identity")?,
        packages: get(value, "packages")?,
        resources: get(value, "resources")?,
        meshes: get(value, "meshes")?,
        vertices: get(value, "vertices")?,
        triangles: get(value, "triangles")?,
        source_pins: get(value, "source_pins")?,
        gates: get(value, "gates")?,
        atlas_issues: get(value, "atlas_issues")?,
        deformation_issues: get(value, "deformation_issues")?,
        native_qualified: get(value, "native_qualified")?,
        lighting_tuning_instance: get(value, "lighting_tuning_instance")?,
        age: get(value, "age")?,
        species: get(value, "species")?,
        selected_form,
        traits,
        body_profile,
        household_ui,
        sim_info_ui,
        cheat_sheet,
        idle_selector_trace: get(value, "idle_selector_trace")?,
        idle_issues: get(value, "idle_issues")?,
        idle_name: get(value, "idle_name")?,
        preparation_timings: PreparationTimings::default(),
        preparation_scheduling: PreparationScheduling::default(),
    })
}

pub(crate) struct Decoded {
    pub parts: Vec<viewport::MeshPart>,
    pub geometry: Vec<Geometry>,
    pub rig: Rig,
    pub idle: Option<Clip>,
    pub receipt: Receipt,
}
pub(crate) fn decode(
    expected: &Binding,
    raw: &[u8],
    cancel: &AtomicBool,
) -> Result<Decoded, String> {
    check(cancel)?;
    if !cfg!(target_endian = "little") {
        return Err("Prepared scene byte order unsupported".into());
    }
    if raw.len() > MAX_ROW {
        return Err("Prepared row exceeds budget".into());
    }
    let mut r = Read { raw, at: 0 };
    if r.take(8)? != MAGIC || r.u32()? != VERSION {
        return Err("Prepared scene format unsupported".into());
    }
    let meta = r.u32()? as usize;
    let count = r.u32()? as usize;
    if meta > MAX_META
        || count > MAX_BLOBS
        || r.u32()? as usize != std::mem::size_of::<viewport::Vertex>()
    {
        return Err("Prepared scene layout/budget differs".into());
    }
    let metadata: Metadata = serde_json::from_slice(r.take(meta)?).map_err(|e| e.to_string())?;
    if metadata.binding != *expected || metadata.binding.codec_version != VERSION {
        return Err("Prepared scene source/application/household identity differs".into());
    }
    let mut blobs = Vec::with_capacity(count);
    for _ in 0..count {
        check(cancel)?;
        let size = usize::try_from(r.u64()?).map_err(|_| "Prepared blob extent")?;
        blobs.push(r.take(size)?);
    }
    if r.at != raw.len() {
        return Err("Prepared trailing bytes".into());
    }
    preflight(&metadata, &blobs, meta)?;
    if metadata.parts.len() > 512 || metadata.geometry.len() != metadata.parts.len() {
        return Err("Prepared mesh count/layout differs".into());
    }
    let mut atlas = BTreeMap::new();
    let mut parts = Vec::new();
    let mut vertices = 0usize;
    let mut indices = 0usize;
    for part in metadata.parts {
        check(cancel)?;
        let raw = blob(&blobs, part.vertices)?;
        let stride = std::mem::size_of::<viewport::Vertex>();
        if raw.len() % stride != 0 {
            return Err("Prepared render vertex extent".into());
        }
        vertices = vertices
            .checked_add(raw.len() / stride)
            .ok_or("Prepared vertex overflow")?;
        if vertices > MAX_VERTICES {
            return Err("Prepared render vertex budget".into());
        }
        let values = raw
            .chunks_exact(stride)
            .map(bytemuck::pod_read_unaligned)
            .collect::<Vec<viewport::Vertex>>();
        if values.iter().any(|v| {
            v.position
                .iter()
                .chain(v.normal.iter())
                .chain(v.uv.iter())
                .chain(v.weights.iter())
                .chain(v.tangent.iter())
                .any(|v| !v.is_finite())
        }) {
            return Err("Prepared render vertex is nonfinite".into());
        }
        let faces = u32s(blob(&blobs, part.indices)?, MAX_INDICES)?;
        indices = indices
            .checked_add(faces.len())
            .ok_or("Prepared index overflow")?;
        if indices > MAX_INDICES
            || faces.len() % 3 != 0
            || faces.iter().any(|index| *index as usize >= values.len())
        {
            return Err("Prepared render indices differ".into());
        }
        let pixel_bytes = usize::try_from(part.size[0])
            .ok()
            .and_then(|w| w.checked_mul(part.size[1] as usize))
            .and_then(|n| n.checked_mul(4))
            .ok_or("Prepared atlas extent overflow")?;
        if part.size.contains(&0)
            || part.size.iter().any(|v| *v > 8192)
            || blob(&blobs, part.rgba)?.len() != pixel_bytes
        {
            return Err("Prepared atlas extent differs".into());
        }
        let mut shared_plane = |id| -> Result<Arc<[u8]>, String> {
            if let Some(bytes) = atlas.get(&id) {
                return Ok(Arc::clone(bytes));
            }
            let bytes: Arc<[u8]> = blob(&blobs, id)?.into();
            atlas.insert(id, bytes.clone());
            Ok(bytes)
        };
        let rgba = shared_plane(part.rgba)?;
        let normal_map = part.normal_map.as_ref().map(|plane| {
            let normal = viewport::PreviewNormal {
                rgba: shared_plane(plane.rgba)?, size: plane.size,
                uv_transform: plane.uv_transform.map(f32::from_bits),
                scale: f32::from_bits(plane.scale),
            };
            normal.validate(8192)?;
            Ok::<_, String>(normal)
        }).transpose()?;
        let ambient_map = part.ambient_map.as_ref().map(|plane| {
            let uv_bytes = blob(&blobs, plane.packed_uv1)?;
            if uv_bytes.len() != values.len() * std::mem::size_of::<[i16; 2]>() {
                return Err("Prepared packed ambient UV1 extent differs".into());
            }
            let ambient = viewport::PreviewAmbient {
                rgba: shared_plane(plane.rgba)?,
                size: plane.size,
                levels: plane.levels,
                packed_uv1: uv_bytes.chunks_exact(4).map(bytemuck::pod_read_unaligned).collect(),
            };
            ambient.validate(values.len(), 8192)?;
            Ok::<_, String>(ambient)
        }).transpose()?;
        parts.push(viewport::MeshPart {
            vertices: values,
            indices: faces,
            rgba,
            texture_size: part.size,
            normal_map,
            ambient_map,
        });
    }
    let geometry = metadata
        .geometry
        .into_iter()
        .map(|value| decode_geo(value, &blobs))
        .collect::<Result<Vec<_>, _>>()?;
    let rig_raw = blob(&blobs, metadata.rig.original)?;
    let mut rig = Rig::parse(rig_raw).map_err(|e| e.to_string())?;
    if metadata.rig.transforms.len() != rig.bones.len() || rig.bones.len() > 4096 {
        return Err("Prepared rig topology differs".into());
    }
    for (bone, (hash, parent, position, orientation, scale)) in
        rig.bones.iter_mut().zip(metadata.rig.transforms)
    {
        if bone.hash != hash || bone.parent_index != parent {
            return Err("Prepared rig identity differs".into());
        }
        bone.position = position.map(f32::from_bits);
        bone.orientation = orientation.map(f32::from_bits);
        bone.scale = scale.map(f32::from_bits);
        if bone
            .position
            .iter()
            .chain(bone.orientation.iter())
            .chain(bone.scale.iter())
            .any(|v| !v.is_finite())
        {
            return Err("Prepared rig transform nonfinite".into());
        }
    }
    let idle = metadata
        .idle
        .map(|clip| {
            Clip::parse(
                blob(&blobs, clip.original)?,
                if clip.explicit_layout {
                    FrameLayout::StudioExplicit
                } else {
                    FrameLayout::Conservative
                },
            )
            .map_err(|e| e.to_string())
        })
        .transpose()?;
    let receipt = restore_receipt(&metadata.receipt, &blobs, cancel)?;
    if receipt.identity != expected.identity
        || receipt.meshes != parts.len()
        || receipt.vertices != vertices
        || receipt.triangles != indices / 3
        || geometry.iter().map(|g| g.vertices.len()).sum::<usize>() != vertices
        || receipt.sim_info_ui.sim_id != receipt.identity.sim_id
        || receipt.sim_info_ui.native_sha256 != receipt.identity.native_sha256
        || receipt
            .sim_info_ui
            .selected_skin_swatch
            .as_ref()
            .is_some_and(|skin| skin.sim_id != receipt.identity.sim_id)
    {
        return Err("Prepared receipt geometry/identity differs".into());
    }
    if let Some(hair) = &receipt.sim_info_ui.head_hair_source {
        hair.verify_receipt(&receipt)?;
    }
    Ok(Decoded {
        parts,
        geometry,
        rig,
        idle,
        receipt,
    })
}

fn schema(connection: &Connection) -> Result<(), String> {
    let application: i32 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let version: i32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if application != APPLICATION_ID || version != DATABASE_VERSION {
        return Err("Prepared cache application/schema unsupported".into());
    }
    let objects: Vec<(String, String)> = connection
        .prepare("SELECT type,name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
        .map_err(|e| e.to_string())?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if objects != vec![("table".into(), "prepared_scene".into())] {
        return Err("Prepared cache schema objects differ".into());
    }
    let columns: Vec<(String, String, i32, i32)> = connection
        .prepare("PRAGMA table_xinfo(prepared_scene)")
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
        return Err("Prepared cache columns differ".into());
    }
    Ok(())
}
pub(crate) fn load(
    path: &Path,
    binding: &Binding,
    cancel: &AtomicBool,
) -> Result<Option<Decoded>, String> {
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
    let lengths:Option<(i64,i64,String,String)>=transaction.query_row("SELECT length(payload),length(digest),typeof(payload),typeof(digest) FROM prepared_scene WHERE key=?1",[key.as_slice()],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional().map_err(|e|e.to_string())?;
    let Some((length, digest_length, payload_type, digest_type)) = lengths else {
        return Ok(None);
    };
    if length < 24
        || length > MAX_ROW as i64
        || digest_length != 32
        || payload_type != "blob"
        || digest_type != "blob"
    {
        return Err("Prepared stored row length/type exceeds budget".into());
    }
    let (payload, digest): (Vec<u8>, Vec<u8>) = transaction
        .query_row(
            "SELECT payload,digest FROM prepared_scene WHERE key=?1",
            [key.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    check(cancel)?;
    if payload.len() != length as usize || digest.as_slice() != hash(&payload) {
        return Err("Prepared stored row digest differs".into());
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
        return Err("Prepared row write budget".into());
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
        connection.execute_batch(&format!("BEGIN IMMEDIATE;PRAGMA application_id={APPLICATION_ID};PRAGMA user_version={DATABASE_VERSION};CREATE TABLE prepared_scene(key BLOB PRIMARY KEY NOT NULL,created_ms INTEGER NOT NULL,payload BLOB NOT NULL,digest BLOB NOT NULL) WITHOUT ROWID;COMMIT;")).map_err(|e|e.to_string())?;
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
        return Err("Prepared database page size differs".into());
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
        .execute("DELETE FROM prepared_scene WHERE key=?1", [key.as_slice()])
        .map_err(|e| e.to_string())?;
    loop {
        check(cancel)?;
        let (count, bytes): (i64, i64) = transaction
            .query_row(
                "SELECT count(*),coalesce(sum(length(payload)),0) FROM prepared_scene",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        if count < MAX_ROWS && bytes.saturating_add(payload.len() as i64) <= MAX_DB_BYTES {
            break;
        }
        transaction.execute("DELETE FROM prepared_scene WHERE key=(SELECT key FROM prepared_scene ORDER BY created_ms,key LIMIT 1)",[]).map_err(|e|e.to_string())?;
    }
    transaction
        .execute(
            "INSERT INTO prepared_scene(key,created_ms,payload,digest) VALUES(?1,?2,?3,?4)",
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
        return Err("Prepared cache path has ambiguous parent/drive-relative components".into());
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
                .ok_or("Prepared cache path extent")?
                .to_os_string(),
        );
        parent = parent.parent().ok_or("Prepared cache path parent")?;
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
        return Err("Prepared cache path is not a private database".into());
    }
    let resolved = resolved_new_path(path)?;
    for root in std::iter::once(&binding.identity.game_root)
        .chain(&binding.identity.roots)
        .chain(&binding.identity.diagnostic_packages)
    {
        let root = resolved_new_path(root)?;
        if resolved.starts_with(root) {
            return Err(
                "Prepared cache cannot write inside installed game or selected asset roots".into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) use tests::check_head_hair_roundtrip;

#[cfg(test)]
mod tests {
    use super::*;
    pub(crate) fn check_head_hair_roundtrip(
        source: crate::original_appearance::HeadHairSource,
        identity: Identity,
    ) -> crate::original_appearance::HeadHairSource {
        let (mut binding, mut scene) = fixture();
        binding.identity = identity.clone();
        let receipt = &mut scene.receipt;
        receipt.identity = identity;
        receipt.selected_form = Some(crate::character_view::SelectedFormSummary {
            alternate: false,
            occult_form_index: None,
            occult_type: None,
            native_alternate_available: None,
        });
        receipt.sim_info_ui.sim_id = receipt.identity.sim_id;
        receipt.sim_info_ui.native_sha256 = receipt.identity.native_sha256.clone();
        receipt.sim_info_ui.selected_skin_swatch = None;
        receipt.sim_info_ui.source_pins = vec![source.pin.clone()];
        receipt.source_pins = vec![source.pin.clone()];
        receipt.sim_info_ui.head_hair_source = Some(source.clone());
        let bytes = encoded(&binding, &scene);
        let decoded = decode(&binding, &bytes, &AtomicBool::new(false)).unwrap();
        let recovered = decoded.receipt.sim_info_ui.head_hair_source.unwrap();
        assert_eq!(recovered.color, source.color);
        assert_eq!(&*recovered.original_bytes, &*source.original_bytes);
        let mut wrong_outfit = binding.clone();
        wrong_outfit.identity.outfit_index = wrong_outfit.identity.outfit_index.map(|i| i + 1);
        assert!(decode(&wrong_outfit, &bytes, &AtomicBool::new(false)).is_err());
        assert!(source.verify_receipt(&scene.receipt).is_ok());
        scene.receipt.source_pins.clear();
        assert!(source.verify_receipt(&scene.receipt).is_err());
        recovered
    }
    fn fixture() -> (Binding, Decoded) {
        let identity = Identity {
            sim_id: 7,
            native_sha256: "11".repeat(32),
            revision: 2,
            form: None,
            outfit_index: Some(0),
            game_root: "own.source.root".into(),
            roots: vec![],
            diagnostic_packages: vec![],
            preview_color: None,
        };
        let binding = Binding {
            identity: identity.clone(),
            household_sha256: [1; 32],
            application_sha256: [2; 32],
            source_sha256: [3; 32],
            codec_version: VERSION,
        };
        let mut raw = Vec::new();
        for v in [3u32, 1, 1] {
            raw.extend(v.to_le_bytes())
        }
        for v in [0f32, 0., 0., 0., 0., 0., 1., 1., 1., 1.] {
            raw.extend(v.to_bits().to_le_bytes())
        }
        raw.extend(4u32.to_le_bytes());
        raw.extend(b"bone");
        raw.extend(0i32.to_le_bytes());
        raw.extend((-1i32).to_le_bytes());
        raw.extend(7u32.to_le_bytes());
        raw.extend(0x23u32.to_le_bytes());
        raw.extend(0u32.to_le_bytes());
        raw.extend([0xaa, 0xbb, 0xcc]);
        let mut rig = Rig::parse(&raw).unwrap();
        rig.bones[0].position = [1.25, -0., -2.];
        let vertices = vec![
            viewport::Vertex {
                position: [0., 0., 0.],
                normal: [0., 0., 1.],
                uv: [0., 0.],
                joints: [0; 4],
                weights: [1., 0., 0., 0.],
                tangent: [1., 0., 0.],
            },
            viewport::Vertex {
                position: [1., 0., 0.],
                normal: [0., 0., 1.],
                uv: [1., 0.],
                joints: [0; 4],
                weights: [1., 0., 0., 0.],
                tangent: [1., 0., 0.],
            },
            viewport::Vertex {
                position: [0., 1., 0.],
                normal: [0., 0., 1.],
                uv: [0., 1.],
                joints: [0; 4],
                weights: [1., 0., 0., 0.],
                tangent: [1., 0., 0.],
            },
        ];
        let geometry = Geometry {
            version: 15,
            vertices: vertices
                .iter()
                .map(|v| geom::Vertex {
                    position: v.position,
                    normal: v.normal,
                    uv: v.uv,
                    joints: v.joints,
                    weights: v.weights,
                    raw_weights: [255, 0, 0, 0],
                    uvs: vec![v.uv, [0.25, -0.]],
                    has_skin: true,
                    vertex_id: Some(-3),
                    tag: Some(9),
                    tangent: Some([1., 0., 0.]),
                })
                .collect(),
            indices: vec![0, 1, 2],
            bone_palette: vec![7],
            palette_error: None,
            shader: 17,
            merge_group: 19,
            sort_order: 21,
            references: vec![external_cas_assets::ResourceKey::new(1, 2, u64::MAX)],
            material: vec![1, 2, 3],
            unparsed_vertex_usages: vec![99],
            uv_stitches: Some(vec![geom::UvStitch {
                vertex_index: 0,
                coordinates: vec![[0.2, 0.3]],
            }]),
            seam_stitches: Some(vec![geom::SeamStitch {
                vertex_index: 1,
                vertex_id: 15,
            }]),
            original: b"own fixture opaque original GEOM bytes retained".to_vec(),
        };
        let packet = HostValue::Object(BTreeMap::from([
            ("unknown".into(), HostValue::Undefined),
            ("full64".into(), HostValue::String(u64::MAX.to_string())),
            (
                "nan_bits".into(),
                HostValue::Number(f64::from_bits(0x7ff8_0000_0000_0042)),
            ),
        ]));
        let mut household = crate::household_ui::HouseholdSnapshot::unobserved();
        household.packet = Some(packet.clone());
        household.raw_documents = vec![crate::household_ui::RawDocument {
            filename: "own.unknown".into(),
            sha256: crate::hash_string(&hash(&[3, 4, 5])),
            bytes: vec![3, 4, 5],
        }];
        let mut skin_raw = 11u32.to_le_bytes().to_vec();
        skin_raw.push(0);
        skin_raw.extend(0u32.to_le_bytes());
        skin_raw.extend([0; 8]);
        skin_raw.extend(0u32.to_le_bytes());
        skin_raw.push(0);
        skin_raw.extend(0f32.to_le_bytes());
        skin_raw.extend(0u64.to_le_bytes());
        skin_raw.extend(u16::MAX.to_le_bytes());
        for value in [-0.25f32, 0.75, 0.001] {
            skin_raw.extend(value.to_le_bytes());
        }
        skin_raw.extend([0x12, 0x34, 0x56]);
        let skin_pin = crate::library::SourcePin {
            key: external_cas_assets::ResourceKey::new(external_cas_scene::TONE, 0, u64::MAX)
                .to_string(),
            provider_path: "own-TONE-fixture.package".into(),
            ordinal: 0,
            index_sha256: "11".repeat(32),
            payload_sha256: external_cas_tray::sha256(&skin_raw),
        };
        let skin = crate::selected_swatch_ui::SelectedSkinSwatch::from_source(
            7,
            identity.native_sha256.clone(),
            skin_pin.clone(),
            skin_raw,
            Some(-0.),
            &AtomicBool::new(false),
        )
        .unwrap();
        let sim = crate::sim_info_ui::SimInfoSnapshot {
            sim_id: 7,
            native_sha256: identity.native_sha256.clone(),
            additional_fields: BTreeMap::from([("literal".into(), packet.clone())]),
            additional_fields_json: serde_json::json!({}),
            trait_records: BTreeMap::new(),
            trait_records_json: serde_json::json!({}),
            source_pins: vec![skin_pin],
            supporting_resources: vec![],
            selected_skin_swatch: Some(skin),
            head_hair_source: None,
            issues: vec!["own unsupported metadata retained".into()],
            unqualified_fields: vec!["unknown".into()],
        };
        let receipt = Receipt {
            identity,
            packages: 1,
            resources: 1,
            meshes: 1,
            vertices: 3,
            triangles: 1,
            source_pins: vec![],
            gates: vec!["own gate".into()],
            atlas_issues: vec![],
            deformation_issues: vec![],
            native_qualified: false,
            lighting_tuning_instance: None,
            age: Some(32),
            species: Some(1),
            selected_form: Some(SelectedFormSummary {
                alternate: false,
                occult_form_index: None,
                occult_type: Some(1),
                native_alternate_available: Some(false),
            }),
            traits: crate::trait_metadata::TraitSnapshot {
                native_ids: None,
                rows: vec![],
                resources: vec![],
                projection: None,
                issues: vec!["unobserved".into()],
            },
            body_profile: BodyProfileSummary {
                native_physique_weights: Some([0.1; 9]),
                physique_max_weights: Some([0.75; 4]),
                ..Default::default()
            },
            household_ui: household,
            sim_info_ui: sim,
            cheat_sheet: crate::cheat_sheet::CheatSheetSnapshot {
                packet: Some(packet),
                ..Default::default()
            },
            idle_selector_trace: vec!["own sequence metadata".into()],
            idle_issues: vec![],
            idle_name: None,
            preparation_timings: Default::default(),
            preparation_scheduling: Default::default(),
        };
        (
            binding,
            Decoded {
                parts: vec![viewport::MeshPart {
                    vertices,
                    indices: vec![0, 1, 2],
                    rgba: vec![1, 2, 3, 4].into(),
                    texture_size: [1, 1],
                    normal_map: Some(viewport::PreviewNormal {
                        rgba: vec![11, 45, 156, 91].into(),
                        size: [1, 1],
                        uv_transform: [-0., 0.5, 1., 2.],
                        scale: 0.75,
                    }),
                    ambient_map: Some(viewport::PreviewAmbient {
                        rgba: (0..20u8).collect::<Vec<_>>().into(),
                        size: [2, 2],
                        levels: 2,
                        packed_uv1: vec![[-16384, 16383], [0, 32767], [32767, -32768]],
                    }),
                }],
                geometry: vec![geometry],
                rig,
                idle: None,
                receipt,
            },
        )
    }
    fn encoded(binding: &Binding, scene: &Decoded) -> Vec<u8> {
        encode(
            binding,
            &scene.parts,
            &scene.geometry,
            &scene.rig,
            scene.idle.as_ref(),
            &scene.receipt,
            &AtomicBool::new(false),
        )
        .unwrap()
    }
    fn own_db(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "external-cas-prepared-disk-{label}-{}-{unique}",
                std::process::id()
            ))
            .join("cache.sqlite3")
    }
    #[test]
    fn binary_scene_roundtrip_preserves_real_buffers_rig_edits_unknowns_and_literal_bits() {
        let (binding, scene) = fixture();
        let raw = encoded(&binding, &scene);
        let decoded = decode(&binding, &raw, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&scene.parts[0].vertices),
            bytemuck::cast_slice::<_, u8>(&decoded.parts[0].vertices)
        );
        assert_eq!(scene.parts[0].rgba, decoded.parts[0].rgba);
        let source = scene.parts[0].normal_map.as_ref().unwrap();
        let restored = decoded.parts[0].normal_map.as_ref().unwrap();
        assert_eq!(source.rgba, restored.rgba);
        assert_eq!(source.size, restored.size);
        assert_eq!(source.uv_transform.map(f32::to_bits), restored.uv_transform.map(f32::to_bits));
        assert_eq!(source.scale.to_bits(), restored.scale.to_bits());
        let source_ambient = scene.parts[0].ambient_map.as_ref().unwrap();
        let restored_ambient = decoded.parts[0].ambient_map.as_ref().unwrap();
        assert_eq!(source_ambient.rgba, restored_ambient.rgba);
        assert_eq!(source_ambient.size, restored_ambient.size);
        assert_eq!(source_ambient.levels, restored_ambient.levels);
        assert_eq!(source_ambient.packed_uv1, restored_ambient.packed_uv1);
        assert_eq!(scene.geometry[0].original, decoded.geometry[0].original);
        assert_eq!(
            geo_vertices(&scene.geometry[0].vertices).unwrap(),
            geo_vertices(&decoded.geometry[0].vertices).unwrap()
        );
        assert_eq!(scene.rig.original, decoded.rig.original);
        assert_eq!(
            scene.rig.bones[0].position.map(f32::to_bits),
            decoded.rig.bones[0].position.map(f32::to_bits)
        );
        assert_eq!(scene.rig.trailing, decoded.rig.trailing);
        assert_eq!(
            scene.receipt.household_ui.raw_documents[0].bytes,
            decoded.receipt.household_ui.raw_documents[0].bytes
        );
        let HostValue::Object(packet) = decoded.receipt.cheat_sheet.packet.unwrap() else {
            panic!()
        };
        assert_eq!(packet["unknown"], HostValue::Undefined);
        let HostValue::Number(value) = packet["nan_bits"] else {
            panic!()
        };
        assert_eq!(value.to_bits(), 0x7ff8_0000_0000_0042);
        assert_eq!(packet["full64"], HostValue::String(u64::MAX.to_string()));
        let skin = decoded.receipt.sim_info_ui.selected_skin_swatch.unwrap();
        let original = scene
            .receipt
            .sim_info_ui
            .selected_skin_swatch
            .as_ref()
            .unwrap();
        assert_eq!(skin.original_bytes, original.original_bytes);
        assert_eq!(skin.value_range_modifier_bits, (-0f32).to_bits());
        assert_eq!(
            literal(&skin.payload).unwrap(),
            literal(&original.payload).unwrap()
        );
        assert_eq!(skin.pin.payload_sha256, original.pin.payload_sha256);
        assert_eq!(skin.payload_json["dataID"], u64::MAX.to_string());
    }
    #[test]
    fn truncated_future_layout_mismatched_context_and_cancelled_codec_are_refused() {
        let (binding, scene) = fixture();
        let raw = encoded(&binding, &scene);
        for n in [0, 7, 23, raw.len() / 2, raw.len() - 1] {
            assert!(decode(&binding, &raw[..n], &AtomicBool::new(false)).is_err())
        }
        let mut future = raw.clone();
        future[8..12].copy_from_slice(&999u32.to_le_bytes());
        assert!(decode(&binding, &future, &AtomicBool::new(false)).is_err());
        let mut other = binding.clone();
        other.household_sha256[0] ^= 1;
        assert!(decode(&other, &raw, &AtomicBool::new(false)).is_err());
        other = binding.clone();
        other.application_sha256[0] ^= 1;
        assert!(decode(&other, &raw, &AtomicBool::new(false)).is_err());
        other = binding.clone();
        other.source_sha256[0] ^= 1;
        assert!(decode(&other, &raw, &AtomicBool::new(false)).is_err());
        assert!(decode(&binding, &raw, &AtomicBool::new(true)).is_err());
        let mut nested = HostValue::Null;
        for _ in 0..34 {
            nested = HostValue::List(vec![nested])
        }
        assert!(literal(&nested).is_err());
        let oversized = Literal::String("x".repeat(1024 * 1024 + 1));
        assert!(oversized.restore(0, &mut 0).is_err());
    }
    #[test]
    fn repeated_blob_references_cannot_multiply_unbounded_decoded_memory() {
        let (binding, scene) = fixture();
        let raw = encoded(&binding, &scene);
        let mut reader = Read { raw: &raw, at: 12 };
        let meta_len = reader.u32().unwrap() as usize;
        let count = reader.u32().unwrap() as usize;
        reader.u32().unwrap();
        let mut metadata: serde_json::Value =
            serde_json::from_slice(reader.take(meta_len).unwrap()).unwrap();
        let mut blobs = Vec::new();
        for _ in 0..count {
            let n = reader.u64().unwrap() as usize;
            blobs.push(reader.take(n).unwrap().to_vec());
        }
        let id = blobs.len();
        blobs.push(vec![0; 4 * 1024 * 1024]);
        let mut geometry = metadata["geometry"][0].clone();
        geometry["original"] = serde_json::json!(id);
        metadata["geometry"] = serde_json::Value::Array(vec![geometry; 100]);
        let metadata = serde_json::to_vec(&metadata).unwrap();
        let mut malicious = Vec::new();
        malicious.extend(MAGIC);
        malicious.extend(VERSION.to_le_bytes());
        malicious.extend((metadata.len() as u32).to_le_bytes());
        malicious.extend((blobs.len() as u32).to_le_bytes());
        malicious.extend((std::mem::size_of::<viewport::Vertex>() as u32).to_le_bytes());
        malicious.extend(metadata);
        for blob in blobs {
            malicious.extend((blob.len() as u64).to_le_bytes());
            malicious.extend(blob);
        }
        let error = decode(&binding, &malicious, &AtomicBool::new(false))
            .err()
            .unwrap();
        assert!(error.contains("decoded allocation budget"), "{error}");
    }
    #[test]
    fn background_publication_is_bounded_cancellable_and_never_joins_the_caller() {
        let path = own_db("publisher-cancel");
        let (binding, _) = fixture();
        let publisher = Publisher::start(path.clone(), None);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let caller = std::thread::current().id();
        publisher.enqueue(Candidate::new(binding.clone(), move |_, cancel| {
            assert_ne!(caller, std::thread::current().id());
            started_tx.send(()).unwrap();
            while !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            done_tx.send(()).unwrap();
            Err("own cancellation".into())
        }));
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let queued = Arc::new(AtomicBool::new(false));
        let a = queued.clone();
        publisher.enqueue(Candidate::new(binding.clone(), move |_, _| {
            a.store(true, Ordering::Relaxed);
            Ok(vec![])
        }));
        let b = queued.clone();
        publisher.enqueue(Candidate::new(binding, move |_, _| {
            b.store(true, Ordering::Relaxed);
            Ok(vec![])
        }));
        assert_eq!(publisher.snapshot().unwrap().skipped, 1);
        let start = std::time::Instant::now();
        drop(publisher);
        assert!(start.elapsed() < Duration::from_millis(100));
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!queued.load(Ordering::Relaxed));
        assert!(!path.exists());
    }
    #[test]
    fn separate_database_is_atomic_bounded_and_refuses_corruption_future_and_unowned_files() {
        let (binding, scene) = fixture();
        let raw = encoded(&binding, &scene);
        let path = own_db("atomic");
        let cancel = AtomicBool::new(false);
        put(&path, &binding, &raw, &cancel).unwrap();
        let first = load(&path, &binding, &cancel).unwrap().unwrap();
        assert_eq!(first.parts[0].rgba, scene.parts[0].rgba);
        assert!(
            put_with_hook(
                &path,
                &binding,
                b"cancelled invalid replacement",
                &cancel,
                || cancel.store(true, Ordering::Relaxed)
            )
            .is_err()
        );
        cancel.store(false, Ordering::Relaxed);
        assert!(load(&path, &binding, &cancel).unwrap().is_some());
        for i in 0..12 {
            let mut key = binding.clone();
            key.identity.sim_id = 100 + i;
            let mut receipt = scene.receipt.clone();
            receipt.identity = key.identity.clone();
            receipt.sim_info_ui.sim_id = key.identity.sim_id;
            if let Some(skin) = &mut receipt.sim_info_ui.selected_skin_swatch {
                skin.sim_id = key.identity.sim_id;
            }
            let payload = encode(
                &key,
                &scene.parts,
                &scene.geometry,
                &scene.rig,
                None,
                &receipt,
                &cancel,
            )
            .unwrap();
            put(&path, &key, &payload, &cancel).unwrap();
            assert!(load(&path, &key, &cancel).unwrap().is_some());
        }
        let connection = Connection::open(&path).unwrap();
        let count: i64 = connection
            .query_row("SELECT count(*) FROM prepared_scene", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, MAX_ROWS);
        connection
            .execute("UPDATE prepared_scene SET digest=zeroblob(32)", [])
            .unwrap();
        let mut key = binding.clone();
        key.identity.sim_id = 111;
        assert!(
            load(&path, &key, &cancel)
                .err()
                .unwrap()
                .contains("digest differs")
        );
        connection
            .execute("UPDATE prepared_scene SET payload=x'000102'", [])
            .unwrap();
        assert!(load(&path, &key, &cancel).is_err());
        connection.pragma_update(None, "user_version", 999).unwrap();
        assert!(put(&path, &binding, &raw, &cancel).is_err());
        drop(connection);
        let unowned = own_db("unowned");
        std::fs::create_dir_all(unowned.parent().unwrap()).unwrap();
        let c = Connection::open(&unowned).unwrap();
        c.execute("CREATE TABLE user_data(value TEXT)", []).unwrap();
        c.execute("INSERT INTO user_data VALUES('preserved')", [])
            .unwrap();
        drop(c);
        assert!(put(&unowned, &binding, &raw, &cancel).is_err());
        let c = Connection::open(&unowned).unwrap();
        assert_eq!(
            c.query_row("SELECT value FROM user_data", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "preserved"
        );
        assert!(
            safe_write_path(&PathBuf::from("own.source.root/cache.sqlite3"), &binding).is_err()
        );
        assert!(
            safe_write_path(
                &PathBuf::from("own-private/new/../../own.source.root/cache.sqlite3"),
                &binding
            )
            .is_err()
        );
        #[cfg(windows)]
        assert!(resolved_new_path(std::path::Path::new("C:relative-cache.db")).is_err());
    }
}
