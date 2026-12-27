//! Offline DBPF save inspection and revision-checked, lossless new-copy editing.

use super::appearance::parse_sim_appearance;
use super::{
    fields, invalid, number, sha256, text, unique, varint, Field, MissingColorShiftPolicy,
    OutfitSlot, ProjectDraft, Result, SimAppearance, TrayError,
};
use external_cas_assets::dbpf::{IndexSnapshot, PackageIndex, ReadLimits, ResourceEntry};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const SAVE_GAME_DATA: u32 = 0x0000_000d;
pub const SAVE_API_VERSION: u32 = 1;
const DBPF_HEADER_SIZE: u64 = 96;
const INDEX_LEGACY_OFFSET: usize = 40;
const INDEX_HOLE_FIELDS: Range<usize> = 48..60;
const INDEX_OFFSET: usize = 64;
const STORAGE_ZLIB: u16 = 0x5a42;
const STORAGE_REFPACK: u16 = 0xffff;

/// Stable native 64-bit identifier. JSON uses a string to avoid rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SaveId(pub u64);

impl fmt::Display for SaveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:016x}", self.0)
    }
}

impl FromStr for SaveId {
    type Err = TrayError;

    fn from_str(value: &str) -> Result<Self> {
        value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
            .map_or_else(|| value.parse(), |hex| u64::from_str_radix(hex, 16))
            .map(Self)
            .map_err(|_| invalid("Expected a decimal or 0x-prefixed unsigned 64-bit identifier"))
    }
}

impl Serialize for SaveId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SaveId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlot {
    pub id: Option<SaveId>,
    pub title: String,
    pub active_household_id: Option<SaveId>,
    pub timestamp: Option<String>,
    pub compatibility_version: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveHousehold {
    pub id: SaveId,
    pub name: String,
    pub home_zone_id: Option<SaveId>,
    /// Stored member order, including IDs whose Sim data is unavailable.
    pub sim_ids: Vec<SaveId>,
    /// SHA-256 of the native HouseholdData message.
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSim {
    pub id: SaveId,
    pub household_id: Option<SaveId>,
    pub first_name: String,
    pub last_name: String,
    pub gender: Option<u32>,
    pub age: Option<u32>,
    pub extended_species: Option<u32>,
    /// SHA-256 of the native SimData message, including unrecognized fields.
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSummary {
    pub schema_version: u32,
    /// SHA-256 of the complete DBPF file, including unrelated resources.
    pub revision: String,
    pub save_data_revision: String,
    pub save_data_resource: String,
    pub file_size: u64,
    pub resource_count: usize,
    pub slot: Option<SaveSlot>,
    pub households: Vec<SaveHousehold>,
    pub sims: Vec<SaveSim>,
}

/// Native Sim identity selection for an independent editor tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveSelection {
    Sim(SaveId),
    Household(SaveId),
    Sims(Vec<SaveId>),
    All,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveDraftSource {
    pub path: PathBuf,
    pub revision: String,
    pub household_id: Option<SaveId>,
    pub sim_ids: Vec<SaveId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavePart {
    pub part_index: usize,
    pub cas_part_id: SaveId,
    pub body_type: u32,
    pub color_shift: Option<SaveId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveOutfit {
    pub id: SaveId,
    pub category: Option<u32>,
    pub category_index: usize,
    pub revision: String,
    pub parts: Vec<SavePart>,
    pub layer_ids: Option<Vec<u32>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SaveFormSelector {
    Base,
    Occult {
        index: usize,
        occult_type: Option<u32>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SaveForm {
    pub selector: SaveFormSelector,
    pub revision: String,
    pub skin_tone: Option<SaveId>,
    pub skin_tone_value_shift: Option<f32>,
    pub physique: Option<String>,
    pub facial: Option<SaveFacial>,
    pub genetics: Option<SaveGenetics>,
    pub current_outfit_match: Option<usize>,
    pub outfits: Vec<SaveOutfit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SaveSimDetail {
    pub sim: SaveSim,
    pub occult_types: Option<u32>,
    pub current_occult_types: Option<u32>,
    pub occult_form_available: Option<bool>,
    pub current_outfit_category: Option<u32>,
    pub current_outfit_index: Option<u32>,
    pub trait_ids: Option<Vec<SaveId>>,
    pub custom_texture_id: Option<SaveId>,
    pub base: SaveForm,
    pub occult_forms: Vec<SaveForm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SaveModifier {
    pub key: Option<SaveId>,
    pub amount: Option<f32>,
}

impl From<super::AppearanceModifier> for SaveModifier {
    fn from(value: super::AppearanceModifier) -> Self {
        Self {
            key: value.key.map(SaveId),
            amount: value.amount,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SaveFacial {
    pub revision: String,
    pub sculpts: Vec<SaveId>,
    pub face_modifiers: Vec<SaveModifier>,
    pub body_modifiers: Vec<SaveModifier>,
    pub aged_face_modifiers: Vec<SaveModifier>,
    pub aged_body_modifiers: Vec<SaveModifier>,
}

impl From<super::FacialCustomization> for SaveFacial {
    fn from(value: super::FacialCustomization) -> Self {
        Self {
            revision: value.native.sha256,
            sculpts: value.sculpts.into_iter().map(SaveId).collect(),
            face_modifiers: value.face_modifiers.into_iter().map(Into::into).collect(),
            body_modifiers: value.body_modifiers.into_iter().map(Into::into).collect(),
            aged_face_modifiers: value
                .aged_face_modifiers
                .into_iter()
                .map(Into::into)
                .collect(),
            aged_body_modifiers: value
                .aged_body_modifiers
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveGeneticPart {
    pub id: SaveId,
    pub body_type: u32,
    pub color_shift: Option<SaveId>,
    pub object_id: Option<SaveId>,
    pub layer_id: Option<u32>,
}

impl From<super::GeneticPart> for SaveGeneticPart {
    fn from(value: super::GeneticPart) -> Self {
        Self {
            id: SaveId(value.id),
            body_type: value.body_type,
            color_shift: value.color_shift.map(SaveId),
            object_id: value.object_id.map(SaveId),
            layer_id: value.layer_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SaveGenetics {
    pub revision: String,
    pub physique: Option<String>,
    pub facial: Option<SaveFacial>,
    pub parts: Vec<SaveGeneticPart>,
    pub growth_parts: Vec<SaveGeneticPart>,
}

impl From<super::GeneticAppearance> for SaveGenetics {
    fn from(value: super::GeneticAppearance) -> Self {
        Self {
            revision: value.native.sha256,
            physique: value.physique,
            facial: value.facial.map(Into::into),
            parts: value.parts.into_iter().map(Into::into).collect(),
            growth_parts: value.growth_parts.into_iter().map(Into::into).collect(),
        }
    }
}

impl TryFrom<super::AppearanceForm> for SaveForm {
    type Error = TrayError;

    fn try_from(form: super::AppearanceForm) -> Result<Self> {
        Ok(Self {
            selector: match form.occult_form_index {
                Some(index) => SaveFormSelector::Occult {
                    index,
                    occult_type: form.occult_type,
                },
                None => SaveFormSelector::Base,
            },
            revision: form.native.sha256,
            skin_tone: form.skin_tone.map(SaveId),
            skin_tone_value_shift: form.skin_tone_value_shift,
            physique: form.physique,
            facial: form.facial.map(Into::into),
            genetics: form.genetics.map(Into::into),
            current_outfit_match: form.current_outfit_match,
            outfits: form
                .outfits
                .into_iter()
                .map(|outfit| {
                    let layer_ids = outfit.native_layer_ids()?.map(|layers| layers.values);
                    Ok(SaveOutfit {
                        id: SaveId(outfit.outfit_id),
                        category: outfit.category,
                        category_index: outfit.category_index,
                        revision: outfit.native.sha256,
                        parts: outfit
                            .parts
                            .into_iter()
                            .map(|part| SavePart {
                                part_index: part.part_index,
                                cas_part_id: SaveId(part.cas_part_id),
                                body_type: part.body_type,
                                color_shift: part.color_shift.map(SaveId),
                            })
                            .collect(),
                        layer_ids,
                    })
                })
                .collect::<Result<_>>()?,
        })
    }
}

#[derive(Debug)]
struct SimLocation {
    index: usize,
    value_range: Range<usize>,
}

/// Read-only snapshot. All mutating methods publish a newly named file.
#[derive(Debug)]
pub struct SaveDocument {
    source: PathBuf,
    index: PackageIndex,
    resource: ResourceEntry,
    payload: Vec<u8>,
    summary: SaveSummary,
    sim_locations: BTreeMap<SaveId, SimLocation>,
}

impl SaveDocument {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || is_reparse(&metadata) {
            return Err(invalid("Expected a regular save file"));
        }
        let source = fs::canonicalize(path)?;
        let index = PackageIndex::open(&source).map_err(dbpf_error)?;
        let entries = index.entries.validated().map_err(dbpf_error)?;
        let resource_count = entries.len();
        let mut candidates = entries
            .iter()
            .filter(|entry| entry.key.type_id == SAVE_GAME_DATA && !entry.deleted());
        let resource = candidates
            .next()
            .ok_or_else(|| invalid("DBPF has no live SaveGameData resource"))?
            .clone();
        if candidates.next().is_some() {
            return Err(invalid(
                "DBPF includes multiple live SaveGameData resources",
            ));
        }
        let mut reader = index.reader().map_err(dbpf_error)?;
        let revision = reader
            .package_sha256(&AtomicBool::new(false))
            .map_err(dbpf_error)?;
        let payload = reader
            .read_resource(&resource, ReadLimits::default())
            .map_err(dbpf_error)?;
        drop(reader);
        let parsed = parse_save_payload(&payload)?;
        let summary = SaveSummary {
            schema_version: SAVE_API_VERSION,
            revision: digest_hex(&revision),
            save_data_revision: sha256(&payload),
            save_data_resource: resource.key.to_string(),
            file_size: index.file_size,
            resource_count,
            slot: parsed.slot,
            households: parsed.households,
            sims: parsed.sims,
        };
        Ok(Self {
            source,
            index,
            resource,
            payload,
            summary,
            sim_locations: parsed.sim_locations,
        })
    }

    pub fn summary(&self) -> &SaveSummary {
        &self.summary
    }

    pub fn native_save_data(&self) -> &[u8] {
        &self.payload
    }

    /// SaveGameData field 1 is a uint32 save GUID. The native DBPF identity
    /// also binds the same GUID as the group-zero SaveGameData instance.
    pub fn native_guid(&self) -> Result<SaveId> {
        let guid = number(&fields(&self.payload)?, 1, 0)?
            .filter(|&value| value > 0 && value <= u32::MAX as u64)
            .ok_or_else(|| invalid("Native SaveGameData GUID is absent or invalid"))?;
        if self.resource.key.group_id != 0 || self.resource.key.instance_id != guid {
            return Err(invalid("Native save payload GUID and DBPF identity disagree"));
        }
        Ok(SaveId(guid))
    }

    pub fn native_sim(&self, id: SaveId) -> Result<&[u8]> {
        let location = self.sim_location(id)?;
        Ok(&self.payload[location.value_range.clone()])
    }

    /// Import exact selected SimData messages into the same draft editor used for Tray.
    pub fn import_draft(&self, selection: SaveSelection) -> Result<ProjectDraft> {
        let (household_id, sim_ids) = match selection {
            SaveSelection::Sim(id) => (None, vec![id]),
            SaveSelection::Sims(ids) => (None, ids),
            SaveSelection::All => (None, self.summary.sims.iter().map(|sim| sim.id).collect()),
            SaveSelection::Household(id) => {
                let household = self
                    .summary
                    .households
                    .iter()
                    .find(|household| household.id == id)
                    .ok_or_else(|| invalid(format!("No saved household with ID {id}")))?;
                (Some(id), household.sim_ids.clone())
            }
        };
        if sim_ids.is_empty() {
            return Err(invalid(
                "The selected scope has no native Sim records to edit",
            ));
        }
        let mut seen = BTreeSet::new();
        let native = sim_ids
            .iter()
            .map(|id| {
                if !seen.insert(*id) {
                    return Err(invalid(format!(
                        "Sim {id} is listed more than once in the selection"
                    )));
                }
                Ok((*id, self.native_sim(*id)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let source = SaveDraftSource {
            path: self.source.clone(),
            revision: self.summary.revision.clone(),
            household_id,
            sim_ids,
        };
        ProjectDraft::from_save(source, native)
    }

    pub fn appearance(&self, id: SaveId) -> Result<SimAppearance> {
        let location = self.sim_location(id)?;
        parse_sim_appearance(location.index, &self.payload[location.value_range.clone()])
    }

    pub fn sim(&self, id: SaveId) -> Result<SaveSimDetail> {
        let sim = self.summary.sims[self.sim_location(id)?.index].clone();
        let appearance = self.appearance(id)?;
        Ok(SaveSimDetail {
            sim,
            occult_types: appearance.occult_types,
            current_occult_types: appearance.current_occult_types,
            occult_form_available: appearance.occult_form_available,
            current_outfit_category: appearance.current_outfit_category,
            current_outfit_index: appearance.current_outfit_index,
            trait_ids: appearance
                .native_traits()?
                .map(|traits| traits.ids.into_iter().map(SaveId).collect()),
            custom_texture_id: appearance.custom_texture.map(SaveId),
            base: appearance.base.try_into()?,
            occult_forms: appearance
                .occult_forms
                .into_iter()
                .map(TryInto::try_into)
                .collect::<Result<_>>()?,
        })
    }

    pub fn search(&self, query: &str) -> SaveSearch<'_> {
        let query = query.trim().to_lowercase();
        let id = query.parse::<SaveId>().ok();
        let households: Vec<_> = self
            .summary
            .households
            .iter()
            .filter(|household| {
                household.name.to_lowercase().contains(&query) || id == Some(household.id)
            })
            .collect();
        let matching_households: BTreeSet<_> =
            households.iter().map(|household| household.id).collect();
        let matching_members: BTreeSet<_> = households
            .iter()
            .flat_map(|household| household.sim_ids.iter().copied())
            .collect();
        let sims = self
            .summary
            .sims
            .iter()
            .filter(|sim| {
                id == Some(sim.id)
                    || matching_members.contains(&sim.id)
                    || sim
                        .household_id
                        .is_some_and(|id| matching_households.contains(&id))
                    || format!("{} {}", sim.first_name, sim.last_name)
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        SaveSearch {
            revision: &self.summary.revision,
            households,
            sims,
        }
    }

    /// Validate the modeled native scopes. Opaque resources and fields remain available as bytes.
    pub fn validate(&self) -> SaveValidation {
        let mut issues = Vec::new();
        let mut outfit_count = 0;
        let mut occult_form_count = 0;
        for sim in &self.summary.sims {
            match self.appearance(sim.id).and_then(|appearance| {
                appearance.native_traits()?;
                for form in std::iter::once(&appearance.base).chain(&appearance.occult_forms) {
                    for outfit in &form.outfits {
                        outfit.native_layer_ids()?;
                    }
                }
                Ok(appearance)
            }) {
                Ok(appearance) => {
                    occult_form_count += appearance.occult_forms.len();
                    outfit_count += appearance.base.outfits.len()
                        + appearance
                            .occult_forms
                            .iter()
                            .map(|form| form.outfits.len())
                            .sum::<usize>();
                }
                Err(error) => issues.push(SaveValidationIssue {
                    sim_id: sim.id,
                    error: error.to_string(),
                }),
            }
        }
        let missing_member_records = self
            .summary
            .households
            .iter()
            .flat_map(|household| &household.sim_ids)
            .filter(|id| !self.sim_locations.contains_key(id))
            .count();
        SaveValidation {
            revision: self.summary.revision.clone(),
            valid: issues.is_empty(),
            resource_count: self.summary.resource_count,
            household_count: self.summary.households.len(),
            sim_count: self.summary.sims.len(),
            occult_form_count,
            outfit_count,
            missing_member_records,
            issues,
        }
    }

    pub fn compare(&self, after: &Self) -> SaveComparison {
        let before = &self.summary;
        let after = &after.summary;
        SaveComparison {
            before_revision: before.revision.clone(),
            after_revision: after.revision.clone(),
            slot_changed: before.slot != after.slot,
            save_data_changed: before.save_data_revision != after.save_data_revision,
            households: compare_revisions(
                before
                    .households
                    .iter()
                    .map(|v| (v.id, v.revision.as_str())),
                after.households.iter().map(|v| (v.id, v.revision.as_str())),
            ),
            sims: compare_revisions(
                before.sims.iter().map(|v| (v.id, v.revision.as_str())),
                after.sims.iter().map(|v| (v.id, v.revision.as_str())),
            ),
        }
    }

    fn sim_location(&self, id: SaveId) -> Result<&SimLocation> {
        self.sim_locations
            .get(&id)
            .ok_or_else(|| invalid(format!("No saved Sim with ID {id}")))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SaveSearch<'a> {
    pub revision: &'a str,
    pub households: Vec<&'a SaveHousehold>,
    pub sims: Vec<&'a SaveSim>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveValidationIssue {
    pub sim_id: SaveId,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveValidation {
    pub revision: String,
    pub valid: bool,
    pub resource_count: usize,
    pub household_count: usize,
    pub sim_count: usize,
    pub occult_form_count: usize,
    pub outfit_count: usize,
    /// Some saves have legitimately unresolved or deferred household records.
    pub missing_member_records: usize,
    pub issues: Vec<SaveValidationIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveComparison {
    pub before_revision: String,
    pub after_revision: String,
    pub slot_changed: bool,
    pub save_data_changed: bool,
    pub households: SaveChanges,
    pub sims: SaveChanges,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveChanges {
    pub added: Vec<SaveId>,
    pub removed: Vec<SaveId>,
    pub changed: Vec<SaveId>,
}

fn compare_revisions<'a>(
    before: impl Iterator<Item = (SaveId, &'a str)>,
    after: impl Iterator<Item = (SaveId, &'a str)>,
) -> SaveChanges {
    let mut before: BTreeMap<_, _> = before.collect();
    let mut changes = SaveChanges::default();
    for (id, revision) in after {
        match before.remove(&id) {
            None => changes.added.push(id),
            Some(original) if original != revision => changes.changed.push(id),
            Some(_) => {}
        }
    }
    changes.removed = before.into_keys().collect();
    changes.added.sort_unstable();
    changes.changed.sort_unstable();
    changes
}

#[derive(Debug)]
struct ParsedPayload {
    slot: Option<SaveSlot>,
    households: Vec<SaveHousehold>,
    sims: Vec<SaveSim>,
    sim_locations: BTreeMap<SaveId, SimLocation>,
}

fn dbpf_error(error: external_cas_assets::Error) -> TrayError {
    match error {
        external_cas_assets::Error::Changed => TrayError::Conflict("Save changed on disk".into()),
        _ => invalid(format!("Save DBPF: {error}")),
    }
}

fn digest_hex(digest: &[u8]) -> String {
    use fmt::Write;
    let mut out = String::with_capacity(digest.len() * 2);
    for value in digest {
        write!(&mut out, "{value:02x}").expect("writing to a String cannot fail");
    }
    out
}

fn opt_u32(fields: &[Field<'_>], number_: u32) -> Result<Option<u32>> {
    number(fields, number_, 0)?
        .map(|value| {
            u32::try_from(value).map_err(|_| invalid(format!("Invalid uint32 field {number_}")))
        })
        .transpose()
}

fn required_id(fields: &[Field<'_>], number_: u32, owner: &str) -> Result<SaveId> {
    number(fields, number_, 1)?
        .filter(|id| *id != 0)
        .map(SaveId)
        .ok_or_else(|| invalid(format!("Missing stable {owner} identifier")))
}

fn parse_id_list(raw: &[u8]) -> Result<Vec<SaveId>> {
    let mut ids = Vec::new();
    for field in fields(raw)?.iter().filter(|field| field.number == 1) {
        match field.wire {
            1 => ids.extend(field.integer.map(SaveId)),
            2 if field.value.len() % 8 == 0 => {
                ids.extend(field.value.chunks_exact(8).map(|part| {
                    SaveId(u64::from_le_bytes(part.try_into().expect("fixed64 chunk")))
                }));
            }
            _ => return Err(invalid("Invalid fixed64 member list")),
        }
    }
    Ok(ids)
}

fn parse_save_payload(payload: &[u8]) -> Result<ParsedPayload> {
    let root = fields(payload)?;
    let slot = unique(&root, 2)?
        .map(|owner| {
            let f = fields(owner.bytes()?)?;
            Ok::<_, TrayError>(SaveSlot {
                id: number(&f, 1, 1)?.map(SaveId),
                title: text(&f, 9)?,
                active_household_id: number(&f, 11, 0)?.map(SaveId),
                timestamp: number(&f, 10, 0)?.map(|timestamp| timestamp.to_string()),
                compatibility_version: opt_u32(&f, 14)?,
            })
        })
        .transpose()?;
    let mut households = Vec::new();
    let mut household_ids = BTreeSet::new();
    let mut sims = Vec::new();
    let mut sim_locations = BTreeMap::new();
    for owner in root
        .iter()
        .filter(|owner| owner.number == 5 || owner.number == 6)
    {
        let raw = owner.bytes()?;
        let f = fields(raw)?;
        if owner.number == 5 {
            let id = required_id(&f, 2, "HouseholdData")?;
            if !household_ids.insert(id) {
                return Err(invalid(format!("Duplicate HouseholdData identifier {id}")));
            }
            households.push(SaveHousehold {
                id,
                name: text(&f, 3)?,
                home_zone_id: number(&f, 4, 1)?.map(SaveId),
                sim_ids: unique(&f, 11)?
                    .map(|list| parse_id_list(list.bytes()?))
                    .transpose()?
                    .unwrap_or_default(),
                revision: sha256(raw),
            });
        } else {
            let id = required_id(&f, 1, "SimData")?;
            let start = raw.as_ptr() as usize - payload.as_ptr() as usize;
            let location = SimLocation {
                index: sims.len(),
                value_range: start..start + raw.len(),
            };
            if sim_locations.insert(id, location).is_some() {
                return Err(invalid(format!("Duplicate SimData identifier {id}")));
            }
            sims.push(SaveSim {
                id,
                household_id: number(&f, 4, 1)?.map(SaveId),
                first_name: text(&f, 5)?,
                last_name: text(&f, 6)?,
                gender: opt_u32(&f, 7)?,
                age: opt_u32(&f, 8)?,
                extended_species: opt_u32(&f, 60)?,
                revision: sha256(raw),
            });
        }
    }
    if slot.is_none() && households.is_empty() && sims.is_empty() {
        return Err(invalid(
            "SaveGameData lacks a slot, households and Sim records",
        ));
    }
    Ok(ParsedPayload {
        slot,
        households,
        sims,
        sim_locations,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveListEntry {
    pub filename: String,
    pub slot_number: u32,
    /// Native suffix such as "ver0" or "week.ver0"; absent for the primary file.
    pub backup_version: Option<String>,
    pub revision: Option<String>,
    pub slot: Option<SaveSlot>,
    pub household_count: Option<usize>,
    pub sim_count: Option<usize>,
    pub error: Option<String>,
}

pub fn browse_saves(directory: impl AsRef<Path>) -> Result<Vec<SaveListEntry>> {
    let metadata = fs::symlink_metadata(directory.as_ref())?;
    if !metadata.is_dir() || is_reparse(&metadata) {
        return Err(invalid("Expected a regular save directory"));
    }
    let mut results = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let Some(filename) = entry.file_name().into_string().ok() else {
            continue;
        };
        let Some((slot_number, backup_version)) = save_filename(&filename) else {
            continue;
        };
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_file() || is_reparse(&metadata) {
            continue;
        }
        let mut record = SaveListEntry {
            filename,
            slot_number,
            backup_version,
            revision: None,
            slot: None,
            household_count: None,
            sim_count: None,
            error: None,
        };
        match SaveDocument::open(entry.path()) {
            Ok(document) => {
                let summary = document.summary;
                record.revision = Some(summary.revision);
                record.slot = summary.slot;
                record.household_count = Some(summary.households.len());
                record.sim_count = Some(summary.sims.len());
            }
            Err(error) => record.error = Some(error.to_string()),
        }
        results.push(record);
    }
    results.sort_by(|a, b| {
        (a.slot_number, &a.backup_version, &a.filename).cmp(&(
            b.slot_number,
            &b.backup_version,
            &b.filename,
        ))
    });
    Ok(results)
}

fn save_filename(filename: &str) -> Option<(u32, Option<String>)> {
    let lower = filename.to_ascii_lowercase();
    let (slot, version) = lower.strip_prefix("slot_")?.split_once(".save")?;
    if slot.len() != 8 || !slot.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let slot = u32::from_str_radix(slot, 16).ok()?;
    if version.is_empty() {
        return Some((slot, None));
    }
    let version = version.strip_prefix('.')?;
    let index = version
        .strip_prefix("ver")
        .or_else(|| version.strip_prefix("day.ver"))
        .or_else(|| version.strip_prefix("week.ver"))?;
    if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((slot, Some(version.to_owned())))
}

fn is_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveEdit {
    pub sim_id: SaveId,
    pub expected_sim_revision: String,
    pub form: SaveFormSelector,
    pub operation: SaveOperation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSlotSelection {
    pub sim_id: SaveId,
    pub expected_sim_revision: String,
    pub form: SaveFormSelector,
    pub outfit_id: SaveId,
    pub part_index: usize,
    pub body_type: u32,
    pub cas_part_id: SaveId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SaveOperation {
    SetSkinTone {
        expected_skin_tone: Option<SaveId>,
        skin_tone: SaveId,
    },
    SetOutfitPart {
        outfit_id: SaveId,
        part_index: usize,
        expected_body_type: u32,
        expected_cas_part_id: SaveId,
        cas_part_id: SaveId,
    },
    SetOutfitColorShift {
        outfit_id: SaveId,
        part_index: usize,
        expected_body_type: u32,
        expected_cas_part_id: SaveId,
        expected_color_shift: SaveId,
        color_shift: SaveId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveReceipt {
    pub schema_version: u32,
    pub source_revision: String,
    pub revision: String,
    pub destination: PathBuf,
    pub resource_count: usize,
    pub changed_sim: Option<SaveId>,
    pub changed_sim_revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSimRevision {
    pub id: SaveId,
    pub before_revision: String,
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveBatchReceipt {
    pub schema_version: u32,
    pub source_revision: String,
    pub revision: String,
    pub destination: PathBuf,
    pub resource_count: usize,
    pub changed_sims: Vec<SaveSimRevision>,
}

impl From<SaveBatchReceipt> for SaveReceipt {
    fn from(receipt: SaveBatchReceipt) -> Self {
        let changed = receipt.changed_sims.into_iter().next();
        Self {
            schema_version: receipt.schema_version,
            source_revision: receipt.source_revision,
            revision: receipt.revision,
            destination: receipt.destination,
            resource_count: receipt.resource_count,
            changed_sim: changed.as_ref().map(|sim| sim.id),
            changed_sim_revision: changed.map(|sim| sim.revision),
        }
    }
}

fn conflict(message: impl Into<String>) -> TrayError {
    TrayError::Conflict(message.into())
}

impl SaveDocument {
    /// Publish a byte-identical snapshot with verified readback. The destination must be new.
    pub fn copy_to(
        &self,
        destination: impl AsRef<Path>,
        expected_revision: &str,
    ) -> Result<SaveReceipt> {
        self.publish(destination.as_ref(), expected_revision, &[])
            .map(Into::into)
    }

    /// Apply exactly one operation to the selected native Sim/form in a new file.
    pub fn edit_to(
        &self,
        destination: impl AsRef<Path>,
        expected_revision: &str,
        edit: &SaveEdit,
    ) -> Result<SaveReceipt> {
        self.edit_batch_to(destination, expected_revision, std::slice::from_ref(edit))
            .map(Into::into)
    }

    /// Apply ordered edits atomically. Each Sim revision refers to the input save.
    /// Per-operation original values are checked at their point in the sequence.
    pub fn edit_batch_to(
        &self,
        destination: impl AsRef<Path>,
        expected_revision: &str,
        edits: &[SaveEdit],
    ) -> Result<SaveBatchReceipt> {
        self.require_save_revision(expected_revision)?;
        let mut seen = BTreeSet::new();
        let ids = edits
            .iter()
            .map(|edit| edit.sim_id)
            .filter(|id| seen.insert(*id))
            .collect();
        let mut draft = self.import_draft(SaveSelection::Sims(ids))?;
        for edit in edits {
            let baseline = &self.summary.sims[self.sim_location(edit.sim_id)?.index].revision;
            if &edit.expected_sim_revision != baseline {
                return Err(conflict(format!(
                    "Sim {} revision changed in the input save",
                    edit.sim_id
                )));
            }
            let mut current = edit.clone();
            current.expected_sim_revision = sha256(draft.save_sim(edit.sim_id)?.1);
            draft.apply_save_edit(draft.revision(), &current)?;
        }
        let (_, changes) = draft.save_changes()?;
        self.publish(destination.as_ref(), expected_revision, &changes)
    }

    fn publish(
        &self,
        destination: &Path,
        expected_revision: &str,
        changes: &[(SaveId, &[u8])],
    ) -> Result<SaveBatchReceipt> {
        self.require_save_revision(expected_revision)?;
        let destination = output_path(destination)?;
        let (modified_payload, changed_sims) = self.rewrite_sims(changes)?;
        let replacements = match &modified_payload {
            Some(payload) => self.package_replacements(payload)?,
            None => Vec::new(),
        };
        let parent = destination
            .parent()
            .expect("output_path resolves the parent");
        let (stage, mut stage_file) = Stage::create(parent)?;
        let expected_output_revision = copy_package(
            &self.source,
            &mut stage_file,
            self.index.file_size,
            expected_revision,
            &replacements,
        )?;
        stage_file.sync_all()?;
        drop(stage_file);

        let staged = SaveDocument::open(&stage.path)?;
        if staged.summary.revision != expected_output_revision
            || staged.payload != modified_payload.as_deref().unwrap_or(&self.payload)
            || staged.summary.resource_count != self.summary.resource_count
            || staged.resource.key != self.resource.key
        {
            return Err(invalid("Staged save verification failed"));
        }
        for change in &changed_sims {
            let location = staged.sim_location(change.id)?;
            if staged.summary.sims[location.index].revision != change.revision {
                return Err(invalid(
                    "Staged native Sim revision does not match the edit",
                ));
            }
            staged.appearance(change.id)?;
        }

        // Linking the finished file publishes a complete snapshot atomically and fails if any
        // file, hard link or symlink already uses the destination name.
        fs::hard_link(&stage.path, &destination)?;
        Ok(SaveBatchReceipt {
            schema_version: SAVE_API_VERSION,
            source_revision: expected_revision.to_owned(),
            revision: expected_output_revision,
            destination,
            resource_count: staged.summary.resource_count,
            changed_sims,
        })
    }

    fn require_save_revision(&self, expected: &str) -> Result<()> {
        if expected != self.summary.revision {
            return Err(conflict(
                "Save revision changed; reopen the source and review the edit",
            ));
        }
        Ok(())
    }

    fn rewrite_sims(
        &self,
        changes: &[(SaveId, &[u8])],
    ) -> Result<(Option<Vec<u8>>, Vec<SaveSimRevision>)> {
        let mut replacements = BTreeMap::new();
        for &(id, raw) in changes {
            let index = self.sim_location(id)?.index;
            if self.native_sim(id)? == raw {
                continue;
            }
            if replacements.insert(index, raw).is_some() {
                return Err(invalid("Native Sim replacement appears more than once"));
            }
        }
        if replacements.is_empty() {
            return Ok((None, Vec::new()));
        }
        let mut rewritten = Vec::with_capacity(self.payload.len());
        let mut changed_sims = Vec::with_capacity(replacements.len());
        let mut cursor = 0;
        let root = fields(&self.payload)?;
        for (index, owner) in root.iter().filter(|owner| owner.number == 6).enumerate() {
            let Some(raw) = replacements.remove(&index) else {
                continue;
            };
            let start = owner.raw.as_ptr() as usize - self.payload.as_ptr() as usize;
            rewritten.extend_from_slice(&self.payload[cursor..start]);
            write_blob_replacement(&mut rewritten, owner, raw)?;
            cursor = start + owner.raw.len();
            let original = &self.summary.sims[index];
            changed_sims.push(SaveSimRevision {
                id: original.id,
                before_revision: original.revision.clone(),
                revision: sha256(raw),
            });
        }
        if !replacements.is_empty() {
            return Err(invalid(
                "Native SimData change could not be placed in its exact save record",
            ));
        }
        rewritten.extend_from_slice(&self.payload[cursor..]);
        Ok((Some(rewritten), changed_sims))
    }

    fn package_replacements(&self, payload: &[u8]) -> Result<Vec<Replacement>> {
        ReadLimits::default()
            .check(payload.len() as u64)
            .map_err(dbpf_error)?;
        let IndexSnapshot {
            mut header,
            mut index,
        } = self
            .index
            .index_snapshot(&AtomicBool::new(false))
            .map_err(dbpf_error)?;
        if header[INDEX_HOLE_FIELDS].iter().any(|byte| *byte != 0) {
            return Err(invalid(
                "Save writes require a DBPF with no active hole table",
            ));
        }
        let mut source = File::open(&self.source)?;
        let stored = match self.resource.compression {
            0 => payload.to_vec(),
            STORAGE_ZLIB => {
                let mut encoder =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(payload)?;
                encoder.finish()?
            }
            STORAGE_REFPACK => {
                use std::io::{Seek, SeekFrom};
                let mut storage_flags = [0];
                source.seek(SeekFrom::Start(self.resource.offset))?;
                source.read_exact(&mut storage_flags)?;
                encode_refpack(payload, storage_flags[0])
            }
            _ => {
                return Err(invalid(
                    "SaveGameData compression is unsupported for editing",
                ))
            }
        };
        drop(source);
        let stored_size = u32::try_from(stored.len())
            .ok()
            .filter(|size| size & 0x8000_0000 == 0)
            .ok_or_else(|| invalid("Edited SaveGameData exceeds the DBPF stored-size field"))?;
        let target = entry_range(&self.resource);
        let index_offset = get_u32(&header, INDEX_OFFSET)?;
        let legacy_offset = get_u32(&header, INDEX_LEGACY_OFFSET)?;
        if legacy_offset != 0 && index_offset != 0 && legacy_offset != index_offset {
            return Err(invalid("DBPF has conflicting index locations"));
        }
        let index_start = u64::from(if index_offset == 0 {
            legacy_offset
        } else {
            index_offset
        });
        let index_range = index_start..index_start + index.len() as u64;
        if target.start < DBPF_HEADER_SIZE || ranges_overlap(&target, &index_range) {
            return Err(invalid("SaveGameData overlaps DBPF metadata"));
        }
        let delta = i64::from(stored_size) - i64::from(self.resource.stored_size);
        if self
            .index
            .file_size
            .checked_add_signed(delta)
            .is_none_or(|size| size > u64::from(u32::MAX))
        {
            return Err(invalid(
                "Edited save exceeds the supported DBPF offset range",
            ));
        }
        let relocated_index = shifted_offset(index_start, &target, delta)?;
        if index_offset != 0 {
            put_u32(&mut header, INDEX_OFFSET, relocated_index)?;
        }
        if legacy_offset != 0 {
            put_u32(&mut header, INDEX_LEGACY_OFFSET, relocated_index)?;
        }

        // Reuse the already authenticated entry list. Only walk the index's compact
        // widths to locate writable columns. Keep original flags, keys and markers.
        let flags = get_u32(&index, 0)?;
        let missing = 3 - flags.count_ones() as usize;
        let mut cursor = 4 + 4 * flags.count_ones() as usize;
        for entry in self.index.entries.validated().map_err(dbpf_error)? {
            let offset_at = cursor + 4 * (missing + 1);
            cursor = offset_at + 12 + if entry.extended { 4 } else { 0 };
            if entry.deleted() {
                continue;
            }
            if entry.ordinal == self.resource.ordinal {
                put_u32(
                    &mut index,
                    offset_at + 4,
                    stored_size | if entry.extended { 1 << 31 } else { 0 },
                )?;
                put_u32(&mut index, offset_at + 8, payload.len() as u32)?;
                continue;
            }
            let extent = entry_range(entry);
            if ranges_overlap(&target, &extent)
                || (entry.stored_size == 0
                    && extent.start > target.start
                    && extent.start < target.end)
            {
                return Err(invalid(
                    "SaveGameData shares its storage with another resource",
                ));
            }
            put_u32(
                &mut index,
                offset_at,
                shifted_offset(entry.offset, &target, delta)?,
            )?;
        }
        if cursor != index.len() {
            return Err(invalid("DBPF index boundaries changed before editing"));
        }
        let mut replacements = vec![
            Replacement {
                range: 0..DBPF_HEADER_SIZE,
                bytes: header,
            },
            Replacement {
                range: index_range,
                bytes: index,
            },
            Replacement {
                range: target,
                bytes: stored,
            },
        ];
        replacements.sort_by_key(|replacement| replacement.range.start);
        Ok(replacements)
    }
}

impl ProjectDraft {
    /// Publish the draft's selected revisions into a new copy of its verified source.
    pub fn publish_save(
        &self,
        destination: &Path,
        expected_draft_revision: u64,
    ) -> Result<SaveBatchReceipt> {
        self.require_revision(expected_draft_revision)?;
        let (source, changes) = self.save_changes()?;
        SaveDocument::open(&source.path)?.publish(destination, &source.revision, &changes)
    }

    /// Apply one identity-checked operation and record it in the editor undo history.
    pub fn apply_save_edit(&mut self, expected_revision: u64, edit: &SaveEdit) -> Result<()> {
        self.require_revision(expected_revision)?;
        let (sim_index, raw) = self.save_sim(edit.sim_id)?;
        if sha256(raw) != edit.expected_sim_revision {
            return Err(conflict(
                "Draft Sim revision changed; refresh the selected Sim",
            ));
        }
        let appearance = parse_sim_appearance(sim_index, raw)?;
        let form = selected_form(&appearance, &edit.form)?;
        match edit.operation {
            SaveOperation::SetSkinTone {
                expected_skin_tone,
                skin_tone,
            } => {
                let updated = edit_skin_tone(form, expected_skin_tone, skin_tone)?;
                let updated = match form.occult_form_index {
                    Some(index) => replace_occult_form(raw, index, &updated)?,
                    None => updated,
                };
                self.update_document(
                    sim_index,
                    &updated,
                    "llamalogic-save:SimData10/OccultSimData16",
                )
            }
            SaveOperation::SetOutfitPart {
                outfit_id,
                part_index,
                expected_body_type,
                expected_cas_part_id,
                cas_part_id,
            } => {
                let slot = self.native_edit_slot(
                    sim_index,
                    form,
                    outfit_id,
                    part_index,
                    (expected_body_type, expected_cas_part_id),
                )?;
                self.apply_slot(expected_revision, &slot, cas_part_id.0, expected_body_type)
            }
            SaveOperation::SetOutfitColorShift {
                outfit_id,
                part_index,
                expected_body_type,
                expected_cas_part_id,
                expected_color_shift,
                color_shift,
            } => {
                let slot = self.native_edit_slot(
                    sim_index,
                    form,
                    outfit_id,
                    part_index,
                    (expected_body_type, expected_cas_part_id),
                )?;
                self.apply_color_shift(
                    expected_revision,
                    &slot,
                    Some(expected_color_shift.0),
                    color_shift.0,
                    MissingColorShiftPolicy::RequireExisting,
                )
            }
        }
    }

    /// Resolve a serialized save selection into the editor's identity-checked outfit slot.
    pub fn resolve_save_slot(&self, selected: &SaveSlotSelection) -> Result<OutfitSlot> {
        let (index, raw) = self.save_sim(selected.sim_id)?;
        if sha256(raw) != selected.expected_sim_revision {
            return Err(conflict(
                "Draft Sim revision changed; refresh the selected Sim",
            ));
        }
        let appearance = parse_sim_appearance(index, raw)?;
        let form = selected_form(&appearance, &selected.form)?;
        self.native_edit_slot(
            index,
            form,
            selected.outfit_id,
            selected.part_index,
            (selected.body_type, selected.cas_part_id),
        )
    }

    fn native_edit_slot(
        &self,
        sim_index: usize,
        form: &super::AppearanceForm,
        outfit_id: SaveId,
        part_index: usize,
        expected: (u32, SaveId),
    ) -> Result<OutfitSlot> {
        let mut outfits = form
            .outfits
            .iter()
            .filter(|outfit| outfit.outfit_id == outfit_id.0);
        let outfit = outfits
            .next()
            .ok_or_else(|| conflict("Selected native outfit is absent"))?;
        if outfits.next().is_some() {
            return Err(conflict(
                "Selected outfit identity is ambiguous within its form",
            ));
        }
        self.slot_view()
            .find(|slot| {
                slot.sim_index == sim_index
                    && slot.occult_form_index == form.occult_form_index
                    && slot.outfit_index == outfit.outfit_index
                    && slot.part_index == part_index
                    && (slot.body_type, SaveId(slot.part_id)) == expected
            })
            .cloned()
            .ok_or_else(|| conflict("Selected outfit part or body type changed"))
    }
}

fn selected_form<'a>(
    appearance: &'a SimAppearance,
    selector: &SaveFormSelector,
) -> Result<&'a super::AppearanceForm> {
    match *selector {
        SaveFormSelector::Base => Ok(&appearance.base),
        SaveFormSelector::Occult { index, occult_type } => {
            let form = appearance
                .occult_forms
                .get(index)
                .ok_or_else(|| conflict("Selected occult form is absent"))?;
            if form.occult_type != occult_type {
                return Err(conflict("Selected occult form identity changed"));
            }
            Ok(form)
        }
    }
}

fn edit_skin_tone(
    form: &super::AppearanceForm,
    expected: Option<SaveId>,
    skin_tone: SaveId,
) -> Result<Vec<u8>> {
    if form.skin_tone.map(SaveId) != expected {
        return Err(conflict("Skin tone changed on the selected form"));
    }
    let raw = &form.native.bytes;
    if expected == Some(skin_tone) {
        return Ok(raw.clone());
    }
    if skin_tone.0 == 0 {
        return Err(invalid("Expected a nonzero native skin tone identifier"));
    }
    let tag = if form.occult_form_index.is_some() {
        16
    } else {
        10
    };
    let parsed = fields(raw)?;
    if let Some(field) = unique(&parsed, tag)? {
        let mut encoded = field.raw[..tag_length(field)?].to_vec();
        append_varint(&mut encoded, skin_tone.0);
        return Ok(replace_field(raw, field, &encoded));
    }
    let mut result = raw.clone();
    append_varint(&mut result, u64::from(tag) << 3);
    append_varint(&mut result, skin_tone.0);
    Ok(result)
}

fn required_field<'a, 'b>(fields: &'b [Field<'a>], tag: u32) -> Result<&'b Field<'a>> {
    unique(fields, tag)?.ok_or_else(|| invalid(format!("Required native field {tag} is absent")))
}

fn replace_occult_form(sim: &[u8], index: usize, updated: &[u8]) -> Result<Vec<u8>> {
    let f = fields(sim)?;
    let attributes = required_field(&f, 30)?;
    let attributes_raw = attributes.bytes()?;
    let f = fields(attributes_raw)?;
    let tracker = required_field(&f, 17)?;
    let tracker_raw = tracker.bytes()?;
    let f = fields(tracker_raw)?;
    let form = f
        .iter()
        .filter(|field| field.number == 3)
        .nth(index)
        .ok_or_else(|| invalid("Selected native occult form field is absent"))?;
    let updated_tracker = replace_blob(tracker_raw, form, updated)?;
    let updated_attributes = replace_blob(attributes_raw, tracker, &updated_tracker)?;
    replace_blob(sim, attributes, &updated_attributes)
}

fn tag_length(field: &Field<'_>) -> Result<usize> {
    let mut end = 0;
    varint(field.raw, &mut end)?;
    Ok(end)
}

fn append_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        output.push(value as u8 | 128);
        value >>= 7;
    }
    output.push(value as u8);
}

fn replace_blob(raw: &[u8], field: &Field<'_>, replacement: &[u8]) -> Result<Vec<u8>> {
    let mut encoded = Vec::with_capacity(field.raw.len().max(replacement.len()));
    write_blob_replacement(&mut encoded, field, replacement)?;
    Ok(replace_field(raw, field, &encoded))
}

fn write_blob_replacement(
    encoded: &mut Vec<u8>,
    field: &Field<'_>,
    replacement: &[u8],
) -> Result<()> {
    let current = field.bytes()?;
    let prefix_length = field.raw.len() - current.len();
    if replacement.len() == current.len() {
        encoded.extend_from_slice(&field.raw[..prefix_length]);
    } else {
        let tag_length = tag_length(field)?;
        encoded.extend_from_slice(&field.raw[..tag_length]);
        append_varint(encoded, replacement.len() as u64);
    }
    encoded.extend_from_slice(replacement);
    Ok(())
}

fn replace_field(raw: &[u8], field: &Field<'_>, replacement: &[u8]) -> Vec<u8> {
    let start = field.raw.as_ptr() as usize - raw.as_ptr() as usize;
    let end = start + field.raw.len();
    let mut result = Vec::with_capacity(raw.len() - field.raw.len() + replacement.len());
    result.extend_from_slice(&raw[..start]);
    result.extend_from_slice(replacement);
    result.extend_from_slice(&raw[end..]);
    result
}

fn entry_range(entry: &ResourceEntry) -> Range<u64> {
    entry.offset..entry.offset + u64::from(entry.stored_size)
}

fn ranges_overlap(a: &Range<u64>, b: &Range<u64>) -> bool {
    !a.is_empty() && !b.is_empty() && a.start < b.end && b.start < a.end
}

fn shifted_offset(offset: u64, replaced: &Range<u64>, delta: i64) -> Result<u32> {
    let relocated = if offset >= replaced.end {
        offset.checked_add_signed(delta)
    } else {
        Some(offset)
    };
    relocated
        .and_then(|offset| u32::try_from(offset).ok())
        .ok_or_else(|| invalid("Edited save exceeds the DBPF index offset range"))
}

fn get_u32(raw: &[u8], at: usize) -> Result<u32> {
    let bytes = raw
        .get(at..at + 4)
        .ok_or_else(|| invalid("Truncated DBPF metadata"))?;
    Ok(u32::from_le_bytes(
        bytes.try_into().expect("four-byte metadata word"),
    ))
}

fn put_u32(raw: &mut [u8], at: usize, word: u32) -> Result<()> {
    raw.get_mut(at..at + 4)
        .ok_or_else(|| invalid("Truncated DBPF metadata"))?
        .copy_from_slice(&word.to_le_bytes());
    Ok(())
}

struct Replacement {
    range: Range<u64>,
    bytes: Vec<u8>,
}

fn copy_package(
    source: &Path,
    output: &mut File,
    source_size: u64,
    expected_revision: &str,
    replacements: &[Replacement],
) -> Result<String> {
    let mut streams = PackageCopy {
        input: File::open(source)?,
        output,
        original: Sha256::new(),
        copied: Sha256::new(),
        buffer: vec![0; 256 * 1024],
    };
    let mut cursor = 0;
    for replacement in replacements {
        if cursor > replacement.range.start || replacement.range.end > source_size {
            return Err(invalid("Invalid DBPF write extents"));
        }
        streams.transfer(replacement.range.start - cursor, true)?;
        streams.transfer(replacement.range.end - replacement.range.start, false)?;
        cursor = replacement.range.end;
        streams.output.write_all(&replacement.bytes)?;
        streams.copied.update(&replacement.bytes);
    }
    streams.transfer(source_size - cursor, true)?;
    if streams.input.read(&mut [0])? != 0
        || digest_hex(&streams.original.finalize()) != expected_revision
    {
        return Err(conflict("Source save bytes changed before publication"));
    }
    Ok(digest_hex(&streams.copied.finalize()))
}

struct PackageCopy<'a> {
    input: File,
    output: &'a mut File,
    original: Sha256,
    copied: Sha256,
    buffer: Vec<u8>,
}

impl PackageCopy<'_> {
    fn transfer(&mut self, count: u64, keep: bool) -> Result<()> {
        let mut remaining = count;
        while remaining > 0 {
            let used = remaining.min(self.buffer.len() as u64) as usize;
            let bytes = &mut self.buffer[..used];
            self.input.read_exact(bytes).map_err(|error| {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    conflict("Source save length changed before publication")
                } else {
                    error.into()
                }
            })?;
            self.original.update(&*bytes);
            if keep {
                self.output.write_all(bytes)?;
                self.copied.update(&*bytes);
            }
            remaining -= used as u64;
        }
        Ok(())
    }
}

/// Preserve RefPack storage on native saves using greedy LZ matches and the
/// format's three command widths. The existing DBPF reader verifies the result.
fn encode_refpack(input: &[u8], original_flags: u8) -> Vec<u8> {
    let size = (input.len() as u32).to_be_bytes();
    let wide_size = input.len() > 0xff_ffff || original_flags & 0x80 != 0;
    let flags = 0x10 | (original_flags & 0x60) | if wide_size { 0x80 } else { 0 };
    let mut output = vec![flags, 0xfb];
    output.extend_from_slice(if wide_size { &size } else { &size[1..] });
    let mut previous = vec![usize::MAX; 1 << 16];
    let mut anchor = 0;
    let mut at = 0;
    while input.len().saturating_sub(at) >= 3 {
        let hash = refpack_hash(input, at);
        let last = std::mem::replace(&mut previous[hash], at);
        if last == usize::MAX || at - last > 131_072 {
            at += 1;
            continue;
        }
        let distance = at - last;
        let max = 1028.min(input.len() - at);
        let length = input[at..at + max]
            .iter()
            .zip(&input[last..last + max])
            .take_while(|(now, before)| now == before)
            .count();
        let minimum = if distance <= 1024 {
            3
        } else if distance <= 16_384 {
            4
        } else {
            5
        };
        if length < minimum {
            at += 1;
            continue;
        }

        let literals = refpack_literals(input, &mut output, anchor, at);
        let distance = distance - 1;
        let prefix = literals.len() as u8;
        if length <= 10 && distance < 1024 {
            output.push(((distance >> 8) as u8) << 5 | ((length - 3) as u8) << 2 | prefix);
            output.push(distance as u8);
        } else if length <= 67 && distance < 16_384 {
            output.push(0x80 | (length - 4) as u8);
            output.push(prefix << 6 | (distance >> 8) as u8);
            output.push(distance as u8);
        } else {
            let len = length - 5;
            output.push(0xc0 | ((distance >> 16) as u8) << 4 | ((len >> 8) as u8) << 2 | prefix);
            output.push((distance >> 8) as u8);
            output.push(distance as u8);
            output.push(len as u8);
        }
        output.extend_from_slice(literals);
        let end = at + length;
        at += 1;
        while at < end && input.len() - at >= 3 {
            previous[refpack_hash(input, at)] = at;
            at += 1;
        }
        at = end;
        anchor = end;
    }
    let literals = refpack_literals(input, &mut output, anchor, input.len());
    output.push(0xfc | literals.len() as u8);
    output.extend_from_slice(literals);
    output
}

fn refpack_hash(input: &[u8], at: usize) -> usize {
    let key =
        u32::from(input[at]) | (u32::from(input[at + 1]) << 8) | (u32::from(input[at + 2]) << 16);
    (key.wrapping_mul(0x9e37_79b1) >> 16) as usize
}

fn refpack_literals<'a>(
    input: &'a [u8],
    output: &mut Vec<u8>,
    mut start: usize,
    end: usize,
) -> &'a [u8] {
    while end - start >= 4 {
        let size = (end - start).min(112) & !3;
        output.push(0xe0 | (size / 4 - 1) as u8);
        output.extend_from_slice(&input[start..start + size]);
        start += size;
    }
    &input[start..end]
}

fn output_path(path: &Path) -> Result<PathBuf> {
    let filename = path
        .file_name()
        .ok_or_else(|| invalid("Expected a new save filename"))?;
    let name = filename
        .to_str()
        .ok_or_else(|| invalid("Save filename must be Unicode"))?;
    if name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || ":*?\"<>|".contains(c))
    {
        return Err(invalid("Invalid output save filename"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let info = fs::symlink_metadata(parent)?;
    if !info.is_dir() || is_reparse(&info) {
        return Err(invalid("Expected a regular output directory"));
    }
    let parent = fs::canonicalize(parent)?;
    let standard_saves_directory = parent.ancestors().any(|dir| {
        let Some(game_directory) = dir.parent() else {
            return false;
        };
        path_name_is(dir, "saves") && path_name_is(game_directory, "The Sims 4")
    });
    if standard_saves_directory {
        return Err(invalid(
            "Export a new save copy outside the game's native Saves directory",
        ));
    }
    let destination = parent.join(filename);
    match fs::symlink_metadata(&destination) {
        Ok(_) => Err(conflict("Save destination already exists")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(destination),
        Err(error) => Err(error.into()),
    }
}

fn path_name_is(path: &Path, expected: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
}

struct Stage {
    path: PathBuf,
}

impl Stage {
    fn create(parent: &Path) -> Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..64 {
            let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".external-cas-save-{}-{nonce}.pending",
                std::process::id()
            ));
            match OpenOptions::new().create_new(true).write(true).open(&path) {
                Ok(file) => return Ok((Self { path }, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(conflict("Could not reserve a new staging file"))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
