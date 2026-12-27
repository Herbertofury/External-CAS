//! Verified native outfit row edits and appearance-only SimData transactions.

use crate::appearance::parse_sim_appearance;
use crate::draft::color::{append_blob, encode, field_bytes, replace_blob};
use crate::saves::SaveFormSelector;
use crate::{
    fields, invalid, number, sha256, unique, varint, Field, ProjectDraft, Result, TrayError,
    MAX_FIELDS,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

const OUTFIT_EVIDENCE: &str = "llamalogic-3afbfd89:OutfitData5/7/12/14/15-parallel-rows";
const APPEARANCE_EVIDENCE: &str = "llamalogic-3afbfd89:SimData-native-appearance";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutfitEditTarget {
    pub sim_index: usize,
    #[serde(with = "id_json")]
    pub sim_id: u64,
    pub expected_sim_sha256: String,
    pub form: SaveFormSelector,
    pub outfit_index: usize,
    #[serde(with = "id_json")]
    pub outfit_id: u64,
    pub expected_outfit_sha256: String,
}

/// One native outfit row. An absent optional lane belongs to the entire outfit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeOutfitPart {
    #[serde(with = "id_json")]
    pub part_id: u64,
    pub body_type: u32,
    #[serde(default, with = "optional_id_json")]
    pub color_shift: Option<u64>,
    #[serde(default, with = "optional_id_json")]
    pub object_id: Option<u64>,
    pub layer_id: Option<u32>,
}

mod id_json {
    use crate::saves::SaveId;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(id: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        SaveId(*id).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        SaveId::deserialize(deserializer).map(|id| id.0)
    }
}

mod optional_id_json {
    use crate::saves::SaveId;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(id: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error> {
        id.map(SaveId).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        Option::<SaveId>::deserialize(deserializer).map(|id| id.map(|id| id.0))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OutfitPartEdit {
    Insert {
        index: usize,
        part: NativeOutfitPart,
    },
    Replace {
        index: usize,
        expected: NativeOutfitPart,
        part: NativeOutfitPart,
    },
    Remove {
        index: usize,
        expected: NativeOutfitPart,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutfitPartEdits {
    pub target: OutfitEditTarget,
    /// Edits run in order. Positions and expected rows refer to each intermediate outfit.
    pub edits: Vec<OutfitPartEdit>,
}

/// A revised native message produced by a schema-aware local Rust editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSimReplacement {
    pub sim_index: usize,
    pub sim_id: u64,
    pub expected_sim_sha256: String,
    pub bytes: Vec<u8>,
}

impl ProjectDraft {
    pub fn outfit_parts(&self, target: &OutfitEditTarget) -> Result<Vec<NativeOutfitPart>> {
        let sims = self.native_sims()?;
        let sim = pinned_sim(
            &sims,
            target.sim_index,
            target.sim_id,
            &target.expected_sim_sha256,
        )?;
        let outfit = target_outfit(sim, target)?;
        verify_outfit_revision(outfit, target)?;
        project_rows(outfit)
    }

    /// Apply exact outfit row operations as one undo step on either draft source.
    pub fn apply_outfit_part_edits(
        &mut self,
        expected_revision: u64,
        batches: &[OutfitPartEdits],
    ) -> Result<()> {
        self.require_revision(expected_revision)?;
        let sims = self.native_sims()?;
        let mut coordinates = BTreeSet::new();
        let mut updates = BTreeMap::new();
        for batch in batches {
            let target = &batch.target;
            let original = pinned_sim(
                &sims,
                target.sim_index,
                target.sim_id,
                &target.expected_sim_sha256,
            )?;
            let original_outfit = target_outfit(original, target)?;
            verify_outfit_revision(original_outfit, target)?;
            let position = form_position(&target.form);
            if !coordinates.insert((target.sim_index, position, target.outfit_index)) {
                return Err(invalid(
                    "Combine edits for the same native outfit into one ordered batch",
                ));
            }
            if batch.edits.is_empty() {
                continue;
            }
            let current = updates
                .get(&target.sim_index)
                .map(Vec::as_slice)
                .unwrap_or(original);
            let edited_sim = edit_outfit(current, target, |outfit| {
                let mut current = outfit.to_vec();
                for edit in &batch.edits {
                    current = edit_row(&current, edit)?;
                }
                Ok(current)
            })?;
            updates.insert(target.sim_index, edited_sim);
        }
        self.update_native_sims(updates, OUTFIT_EVIDENCE)
    }

    /// Apply native appearance revisions as one history entry after validating every candidate.
    pub fn replace_verified_native_sims(
        &mut self,
        expected_revision: u64,
        replacements: &[NativeSimReplacement],
    ) -> Result<()> {
        self.replace_native_sims(expected_revision, replacements, APPEARANCE_EVIDENCE, false)
    }

    /// Typed local sculpt handlers may also change existing CASP, color and layer values.
    pub(crate) fn replace_native_sims_with_evidence(
        &mut self,
        expected_revision: u64,
        replacements: &[NativeSimReplacement],
        schema_evidence_id: &'static str,
    ) -> Result<()> {
        self.replace_native_sims(expected_revision, replacements, schema_evidence_id, true)
    }

    fn replace_native_sims(
        &mut self,
        expected_revision: u64,
        replacements: &[NativeSimReplacement],
        evidence: &'static str,
        allow_outfit_values: bool,
    ) -> Result<()> {
        self.require_revision(expected_revision)?;
        let sims = self.native_sims()?;
        let mut updates = BTreeMap::new();
        for replacement in replacements {
            let original = pinned_sim(
                &sims,
                replacement.sim_index,
                replacement.sim_id,
                &replacement.expected_sim_sha256,
            )?;
            verify_appearance_replacement(
                original,
                &replacement.bytes,
                replacement.sim_index,
                allow_outfit_values,
            )?;
            if updates
                .insert(replacement.sim_index, replacement.bytes.clone())
                .is_some()
            {
                return Err(invalid(
                    "Revised SimData appears more than once in this transaction",
                ));
            }
        }
        self.update_native_sims(updates, evidence)
    }
}

fn pinned_sim<'a>(sims: &[&'a [u8]], index: usize, id: u64, revision: &str) -> Result<&'a [u8]> {
    let sim = sims
        .get(index)
        .copied()
        .ok_or_else(|| conflict("Selected Sim is absent"))?;
    if number(&fields(sim)?, 1, 1)? != Some(id) || id == 0 || sha256(sim) != revision {
        return Err(conflict("Selected native Sim identity or revision changed"));
    }
    Ok(sim)
}

fn conflict(reason: impl Into<String>) -> TrayError {
    TrayError::Conflict(reason.into())
}

fn form_position(form: &SaveFormSelector) -> Option<usize> {
    match *form {
        SaveFormSelector::Base => None,
        SaveFormSelector::Occult { index, .. } => Some(index),
    }
}

fn owner_message(raw: &[u8], field: u32) -> Result<Option<&[u8]>> {
    unique(&fields(raw)?, field)?.map(Field::bytes).transpose()
}

fn require_owner(raw: &[u8], field: u32) -> Result<&[u8]> {
    owner_message(raw, field)?.ok_or_else(|| conflict(format!("Native field {field} is absent")))
}

fn record(raw: &[u8], tag: u32, index: usize) -> Result<&[u8]> {
    fields(raw)?
        .iter()
        .filter(|field| field.number == tag)
        .nth(index)
        .ok_or_else(|| conflict(format!("Native record {tag} at position {index} is absent")))?
        .bytes()
}

fn target_outfit<'a>(sim: &'a [u8], target: &OutfitEditTarget) -> Result<&'a [u8]> {
    let form = match target.form {
        SaveFormSelector::Base => sim,
        SaveFormSelector::Occult { index, occult_type } => {
            let tracker = require_owner(require_owner(sim, 30)?, 17)?;
            let form = record(tracker, 3, index)?;
            if number(&fields(form)?, 1, 0)? != occult_type.map(u64::from) {
                return Err(conflict("Selected native occult form identity changed"));
            }
            form
        }
    };
    let outfit = record(require_owner(form, 21)?, 1, target.outfit_index)?;
    if number(&fields(outfit)?, 1, 0)? != Some(target.outfit_id) {
        return Err(conflict("Selected native outfit identity changed"));
    }
    Ok(outfit)
}

fn verify_outfit_revision(outfit: &[u8], target: &OutfitEditTarget) -> Result<()> {
    if sha256(outfit) != target.expected_outfit_sha256 {
        return Err(conflict("Selected native outfit revision changed"));
    }
    Ok(())
}

fn edit_outfit(
    sim: &[u8],
    target: &OutfitEditTarget,
    edit: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let change_form = |form: &[u8]| {
        replace_blob(form, 21, 0, |list| {
            replace_blob(list, 1, target.outfit_index, edit)
        })
    };
    match form_position(&target.form) {
        None => change_form(sim),
        Some(index) => replace_blob(sim, 30, 0, |attributes| {
            replace_blob(attributes, 17, 0, |tracker| {
                replace_blob(tracker, 3, index, change_form)
            })
        }),
    }
}

#[derive(Clone, Copy)]
struct Lane {
    tag: u32,
    wire: u8,
    maximum: u64,
    name: &'static str,
    required: bool,
}

const PARTS: Lane = Lane {
    tag: 5,
    wire: 1,
    maximum: u64::MAX,
    name: "CAS part IDs",
    required: true,
};
const BODY: Lane = Lane {
    tag: 7,
    wire: 0,
    maximum: u32::MAX as u64,
    name: "body types",
    required: true,
};
const COLOR: Lane = Lane {
    tag: 12,
    wire: 0,
    maximum: u64::MAX,
    name: "color shifts",
    required: false,
};
const OBJECT: Lane = Lane {
    tag: 14,
    wire: 0,
    maximum: u64::MAX,
    name: "object IDs",
    required: false,
};
const LAYER: Lane = Lane {
    tag: 15,
    wire: 0,
    maximum: u32::MAX as u64,
    name: "layer IDs",
    required: false,
};
const LANES: [Lane; 5] = [PARTS, BODY, COLOR, OBJECT, LAYER];

impl Lane {
    fn value(self, row: NativeOutfitPart) -> Option<u64> {
        match self.tag {
            5 => Some(row.part_id),
            7 => Some(u64::from(row.body_type)),
            12 => row.color_shift,
            14 => row.object_id,
            15 => row.layer_id.map(u64::from),
            _ => unreachable!(),
        }
    }

    fn encode_value(self, value: u64) -> Vec<u8> {
        if self.wire == 1 {
            value.to_le_bytes().to_vec()
        } else {
            encode(value)
        }
    }
}

struct Element {
    owner: usize,
    value_range: Range<usize>,
    value: u64,
}

fn lane_elements(parsed: &[Field<'_>], lane: Lane) -> Result<Vec<Element>> {
    let mut elements = Vec::new();
    for (owner, row) in parsed
        .iter()
        .enumerate()
        .filter(|(_, field)| field.number == 1)
    {
        if row.wire == lane.wire {
            let value = row
                .integer
                .ok_or_else(|| invalid("Outfit lane scalar is absent"))?;
            elements.push(Element {
                owner,
                value_range: 0..row.value.len(),
                value,
            });
        } else if row.wire == 2 {
            let mut at = 0;
            while at < row.value.len() {
                let start = at;
                let value = if lane.wire == 1 {
                    let end = at + 8;
                    let bytes = row
                        .value
                        .get(at..end)
                        .ok_or_else(|| invalid("Truncated native fixed64 outfit row"))?;
                    at = end;
                    u64::from_le_bytes(bytes.try_into().expect("checked fixed64 width"))
                } else {
                    varint(row.value, &mut at)?
                };
                elements.push(Element {
                    owner,
                    value_range: start..at,
                    value,
                });
                if elements.len() > MAX_FIELDS {
                    return Err(invalid("Native outfit lane exceeds the element limit"));
                }
            }
        } else {
            return Err(invalid(format!(
                "Native outfit {} changed wire type",
                lane.name
            )));
        }
    }
    if elements.len() > MAX_FIELDS || elements.iter().any(|item| item.value > lane.maximum) {
        return Err(invalid(format!(
            "Native outfit {} exceeds its supported count or integer width",
            lane.name
        )));
    }
    Ok(elements)
}

fn read_lane(outfit: &[Field<'_>], lane: Lane) -> Result<(bool, Vec<Element>)> {
    let wrapper = unique(outfit, lane.tag)?.map(Field::bytes).transpose()?;
    let elements = lane_elements(&fields(wrapper.unwrap_or_default())?, lane)?;
    Ok((wrapper.is_some(), elements))
}

pub(crate) fn project_rows(raw: &[u8]) -> Result<Vec<NativeOutfitPart>> {
    let outfit = fields(raw)?;
    let (_, parts) = read_lane(&outfit, PARTS)?;
    let count = parts.len();
    let aligned = |lane: Lane| {
        let (present, elements) = read_lane(&outfit, lane)?;
        let color_empty = lane.tag == COLOR.tag && elements.is_empty();
        if (lane.required || present && !color_empty) && elements.len() != count {
            return Err(invalid(format!(
                "Native outfit {} is not aligned with its CAS part IDs",
                lane.name
            )));
        }
        Ok(elements)
    };
    let bodies = aligned(BODY)?;
    let colors = aligned(COLOR)?;
    let objects = aligned(OBJECT)?;
    let layers = aligned(LAYER)?;
    Ok(parts
        .iter()
        .enumerate()
        .map(|(index, part)| NativeOutfitPart {
            part_id: part.value,
            body_type: bodies[index].value as u32,
            color_shift: colors.get(index).map(|value| value.value),
            object_id: objects.get(index).map(|value| value.value),
            layer_id: layers.get(index).map(|value| value.value as u32),
        })
        .collect())
}

pub(crate) fn edit_row(raw: &[u8], operation: &OutfitPartEdit) -> Result<Vec<u8>> {
    let rows = project_rows(raw)?;
    let (index, before, after) = match *operation {
        OutfitPartEdit::Insert { index, part } if index <= rows.len() => (index, None, Some(part)),
        OutfitPartEdit::Insert { .. } => {
            return Err(conflict("Native outfit insertion position changed"))
        }
        OutfitPartEdit::Replace {
            index,
            expected,
            part,
        } => (index, Some(expected), Some(part)),
        OutfitPartEdit::Remove { index, expected } => (index, Some(expected), None),
    };
    if before.is_some_and(|expected| rows.get(index) != Some(&expected)) {
        return Err(conflict("Selected native outfit row changed"));
    }
    if before == after {
        return Ok(raw.to_vec());
    }
    if after.is_some_and(|row| row.part_id == 0) {
        return Err(invalid("A new outfit row requires a nonzero CAS part ID"));
    }

    let owners = fields(raw)?;
    let mut rewritten = Vec::with_capacity(raw.len());
    let mut edits = BTreeMap::new();
    for lane in LANES {
        let old = before.and_then(|row| lane.value(row));
        let new = after.and_then(|row| lane.value(row));
        let active = rows.first().and_then(|row| lane.value(*row)).is_some();
        let owner = unique(&owners, lane.tag)?;
        let strict_empty =
            rows.is_empty() && owner.is_some() && [OBJECT.tag, LAYER.tag].contains(&lane.tag);
        if strict_empty && new.is_none() {
            return Err(invalid(format!(
                "Supply an initial value for the existing empty {} lane",
                lane.name
            )));
        }
        if !lane.required && !rows.is_empty() && after.is_some() && active != new.is_some() {
            return Err(invalid(format!(
                "Supply {} only for an active native lane; every existing row must stay aligned",
                lane.name
            )));
        }
        if old == new {
            continue;
        }
        let wrapper = owner.map(Field::bytes).transpose()?.unwrap_or_default();
        let edited = change_lane(wrapper, lane, index, before.is_none(), new)?;
        edits.insert(lane.tag, edited);
    }
    for owner in &owners {
        match edits.remove(&owner.number) {
            Some(payload) => rewritten.extend(field_bytes(owner, &payload)?),
            None => rewritten.extend_from_slice(owner.raw),
        }
    }
    for (tag, payload) in edits {
        append_blob(&mut rewritten, tag, &payload);
    }
    project_rows(&rewritten)?;
    Ok(rewritten)
}

fn change_lane(
    raw: &[u8],
    lane: Lane,
    index: usize,
    insert: bool,
    new: Option<u64>,
) -> Result<Vec<u8>> {
    let parsed = fields(raw)?;
    let elements = lane_elements(&parsed, lane)?;
    let value = new
        .map(|value| lane.encode_value(value))
        .unwrap_or_default();
    let mut result = Vec::with_capacity(raw.len() + value.len());
    let target = if insert {
        elements.get(index).or_else(|| elements.last())
    } else {
        Some(
            elements
                .get(index)
                .ok_or_else(|| invalid("Outfit row is absent from its native lane"))?,
        )
    };
    let Some(target) = target else {
        if let Some(field) = parsed
            .iter()
            .find(|field| field.number == 1 && field.wire == 2)
        {
            let start = field.raw.as_ptr() as usize - raw.as_ptr() as usize;
            result.extend_from_slice(&raw[..start]);
            result.extend(field_bytes(field, &value)?);
            result.extend_from_slice(&raw[start + field.raw.len()..]);
        } else {
            result.extend_from_slice(raw);
            append_blob(&mut result, 1, &value);
        }
        return Ok(result);
    };
    let owner = &parsed[target.owner];
    let start = owner.raw.as_ptr() as usize - raw.as_ptr() as usize;
    let end = start + owner.raw.len();
    result.extend_from_slice(&raw[..start]);
    if owner.wire == 2 {
        let range = if insert {
            let at = if index == elements.len() {
                target.value_range.end
            } else {
                target.value_range.start
            };
            at..at
        } else {
            target.value_range.clone()
        };
        let mut payload = Vec::with_capacity(owner.value.len() - range.len() + value.len());
        payload.extend_from_slice(&owner.value[..range.start]);
        payload.extend_from_slice(&value);
        payload.extend_from_slice(&owner.value[range.end..]);
        result.extend(field_bytes(owner, &payload)?);
    } else if insert {
        if index == elements.len() {
            result.extend_from_slice(owner.raw);
        }
        result.push(8 | lane.wire);
        result.extend_from_slice(&value);
        if index < elements.len() {
            result.extend_from_slice(owner.raw);
        }
    } else if new.is_some() {
        result.extend_from_slice(&owner.raw[..owner.raw.len() - owner.value.len()]);
        result.extend_from_slice(&value);
    }
    result.extend_from_slice(&raw[end..]);
    Ok(result)
}

const BASE_VALUES: &[(u32, u8)] = &[
    (7, 0),
    (8, 0),
    (9, 5),
    (10, 0),
    (11, 0),
    (12, 2),
    (54, 0),
    (60, 0),
    (62, 0),
    (64, 2),
    (65, 0),
    (67, 5),
    (73, 0),
    (74, 0),
];
const OCCULT_VALUES: &[(u32, u8)] = &[(11, 2), (13, 5), (14, 0), (15, 0), (16, 0), (22, 5)];

fn verify_appearance_replacement(
    before: &[u8],
    after: &[u8],
    sim_index: usize,
    allow_outfit_values: bool,
) -> Result<()> {
    let scope = if allow_outfit_values {
        AppearanceScope::ExistingOutfitValues
    } else {
        AppearanceScope::Form
    };
    verify_replacement(before, after, sim_index, scope)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppearanceScope {
    Form,
    ExistingOutfitValues,
    LiveDraft,
}

pub(crate) fn verify_live_appearance_replacement(before: &[u8], after: &[u8]) -> Result<()> {
    if before != after {
        verify_replacement(before, after, 0, AppearanceScope::LiveDraft)?;
    }
    Ok(())
}

fn verify_replacement(
    before: &[u8],
    after: &[u8],
    sim_index: usize,
    scope: AppearanceScope,
) -> Result<()> {
    if after.len() as u64 > crate::MAX_FILE_BYTES {
        return Err(invalid("Revised native SimData exceeds the supported size"));
    }
    verify_form(before, after, false, scope)?;
    verify_owner(before, after, 30, |original, candidate| {
        preserve_fields(original, candidate, &[17], "Sim attributes")?;
        verify_owner(original, candidate, 17, |old_tracker, new_tracker| {
            preserve_fields(old_tracker, new_tracker, &[3], "occult tracker")?;
            let old_forms = repeated_blobs(old_tracker, 3)?;
            let new_forms = repeated_blobs(new_tracker, 3)?;
            if old_forms.len() != new_forms.len() {
                return Err(invalid(
                    "Revised appearance changes the stored occult form inventory",
                ));
            }
            for (original, updated) in old_forms.iter().zip(new_forms) {
                verify_form(original, updated, true, scope)?;
            }
            Ok(())
        })
    })?;
    let checked = parse_sim_appearance(sim_index, after)?;
    for form in std::iter::once(&checked.base).chain(&checked.occult_forms) {
        for outfit in &form.outfits {
            project_rows(&outfit.native.bytes)?;
        }
    }
    Ok(())
}

fn verify_form(before: &[u8], after: &[u8], occult: bool, scope: AppearanceScope) -> Result<()> {
    let (values, face, genetics) = if occult {
        (OCCULT_VALUES, 12, 17)
    } else {
        (BASE_VALUES, 18, 28)
    };
    let mut editable = values.iter().map(|(tag, _)| *tag).collect::<Vec<_>>();
    editable.extend([face, genetics]);
    if !occult {
        editable.extend([30, 63]);
    }
    if scope != AppearanceScope::Form {
        editable.push(21);
    }
    if scope == AppearanceScope::LiveDraft {
        // Live capture is a snapshot of an existing actor. Local edits may
        // alter qualified appearance fields while leaving gameplay and
        // demographic state under the original serializer's ownership.
        editable.retain(|tag| {
            if occult {
                [11, 12, 16, 17, 21, 22].contains(tag)
            } else {
                [10, 12, 18, 21, 28, 30, 62, 67].contains(tag)
            }
        });
    }
    preserve_fields(
        before,
        after,
        &editable,
        if occult {
            "occult appearance"
        } else {
            "SimData"
        },
    )?;
    let candidate = fields(after)?;
    validate_values(&candidate, values)?;
    for tag in if occult { &[11][..] } else { &[12, 64][..] } {
        if let Some(field) = unique(&candidate, *tag)? {
            std::str::from_utf8(field.bytes()?)
                .map_err(|_| invalid("Malformed native appearance text"))?;
        }
    }
    for tag in if occult {
        &[14][..]
    } else {
        &[7, 8, 11, 60, 65, 73, 74][..]
    } {
        if number(&candidate, *tag, 0)?.is_some_and(|value| value > u32::MAX as u64) {
            return Err(invalid(format!(
                "Native appearance field {tag} exceeds uint32"
            )));
        }
    }
    verify_owner(before, after, face, verify_facial)?;
    verify_owner(before, after, genetics, |old, new| {
        if scope == AppearanceScope::LiveDraft {
            preserve_fields(old, new, &[1, 2, 5, 6], "Live genetic identity")?;
        }
        verify_genetic(old, new)
    })?;
    if !occult {
        verify_owner(before, after, 63, |old, new| {
            verify_record_opaque(old, new, 1, &[1, 2], "pelt layers")?;
            for record in repeated_blobs(new, 1)? {
                let layer = fields(record)?;
                validate_values(&layer, &[(1, 0), (2, 0)])?;
                if number(&layer, 2, 0)?.is_some_and(|value| value > u32::MAX as u64) {
                    return Err(invalid("Native pelt layer color exceeds uint32"));
                }
            }
            Ok(())
        })?;
    }
    if scope != AppearanceScope::Form {
        verify_owner(before, after, 21, |old, new| {
            verify_outfit_values(old, new, scope == AppearanceScope::LiveDraft)
        })?;
    }
    Ok(())
}

fn verify_owner(
    before: &[u8],
    after: &[u8],
    tag: u32,
    verify: impl FnOnce(&[u8], &[u8]) -> Result<()>,
) -> Result<()> {
    let original = owner_message(before, tag)?;
    let updated = owner_message(after, tag)?;
    if original != updated {
        verify(original.unwrap_or_default(), updated.unwrap_or_default())?;
    }
    Ok(())
}

fn preserve_fields(before: &[u8], after: &[u8], editable: &[u32], scope: &str) -> Result<()> {
    let original = fields(before)?;
    let updated = fields(after)?;
    let old = original
        .iter()
        .filter(|field| !editable.contains(&field.number))
        .map(|field| field.raw);
    let new = updated
        .iter()
        .filter(|field| !editable.contains(&field.number))
        .map(|field| field.raw);
    if !old.eq(new) {
        return Err(invalid(format!(
            "Revised appearance changes protected or unrecognized bytes in {scope}"
        )));
    }
    Ok(())
}

fn validate_values(fields: &[Field<'_>], values: &[(u32, u8)]) -> Result<()> {
    for &(tag, wire) in values {
        let Some(field) = unique(fields, tag)? else {
            continue;
        };
        if field.wire != wire {
            return Err(invalid(format!(
                "Native appearance field {tag} has an incompatible wire type"
            )));
        }
        if wire == 5
            && !f32::from_le_bytes(field.value.try_into().expect("fixed32 payload")).is_finite()
        {
            return Err(invalid(format!(
                "Native appearance field {tag} must be finite"
            )));
        }
    }
    Ok(())
}

fn repeated_blobs(raw: &[u8], tag: u32) -> Result<Vec<&[u8]>> {
    fields(raw)?
        .iter()
        .filter(|field| field.number == tag)
        .map(Field::bytes)
        .collect()
}

fn verify_facial(old: &[u8], new: &[u8]) -> Result<()> {
    preserve_fields(old, new, &[1, 2, 3, 4, 5], "native facial customization")?;
    for tag in 2..=5 {
        preserve_record_opaque(old, new, tag, &[1, 2], "native modifier rows")?;
    }
    Ok(())
}

fn verify_genetic(old: &[u8], new: &[u8]) -> Result<()> {
    preserve_fields(old, new, &[1, 2, 3, 4, 5, 6], "native genetic data")?;
    let candidate = fields(new)?;
    validate_values(&candidate, &[(2, 2), (3, 5), (4, 0)])?;
    if number(&candidate, 4, 0)?.is_some_and(|value| value > u32::MAX as u64) {
        return Err(invalid("Native genetic voice actor exceeds uint32"));
    }
    verify_owner(old, new, 1, verify_facial)?;
    for tag in [5, 6] {
        verify_owner(old, new, tag, |before, after| {
            verify_record_opaque(before, after, 1, &[1, 2, 3, 4, 5], "genetic part rows")
        })?;
    }
    Ok(())
}

fn verify_record_opaque(
    old: &[u8],
    new: &[u8],
    tag: u32,
    known: &[u32],
    scope: &str,
) -> Result<()> {
    preserve_fields(old, new, &[tag], scope)?;
    preserve_record_opaque(old, new, tag, known, scope)
}

fn preserve_record_opaque(
    old: &[u8],
    new: &[u8],
    tag: u32,
    known: &[u32],
    scope: &str,
) -> Result<()> {
    fn opaque_rows<'a>(
        raw: &'a [u8],
        tag: u32,
        known: &[u32],
    ) -> Result<Vec<(Option<u64>, Vec<&'a [u8]>)>> {
        let mut opaque = Vec::new();
        for record in repeated_blobs(raw, tag)? {
            let row = fields(record)?;
            let unknown = row
                .iter()
                .filter(|field| !known.contains(&field.number))
                .map(|field| field.raw)
                .collect::<Vec<_>>();
            if !unknown.is_empty() {
                opaque.push((number(&row, 1, 0)?, unknown));
            }
        }
        Ok(opaque)
    }
    if opaque_rows(old, tag, known)? != opaque_rows(new, tag, known)? {
        return Err(invalid(format!(
            "Revised appearance changes unrecognized row bytes in {scope}"
        )));
    }
    Ok(())
}

fn verify_outfit_values(old: &[u8], new: &[u8], allow_row_edits: bool) -> Result<()> {
    preserve_fields(old, new, &[1], "outfit list")?;
    let old = repeated_blobs(old, 1)?;
    let new = repeated_blobs(new, 1)?;
    if old.len() != new.len() {
        return Err(invalid(
            "Revised appearance changes the native outfit inventory",
        ));
    }
    for (before, after) in old.into_iter().zip(new) {
        if before == after {
            continue;
        }
        let lanes: &[u32] = if allow_row_edits {
            &[5, 7, 12, 14, 15]
        } else {
            &[5, 12, 15]
        };
        preserve_fields(before, after, lanes, "outfit record")?;
        if !allow_row_edits && project_rows(before)?.len() != project_rows(after)?.len() {
            return Err(invalid(
                "Typed appearance edits must keep the native outfit row positions",
            ));
        }
        for &tag in lanes {
            verify_owner(before, after, tag, |old, new| {
                preserve_fields(old, new, &[1], "outfit array wrapper")
            })?;
        }
    }
    Ok(())
}
