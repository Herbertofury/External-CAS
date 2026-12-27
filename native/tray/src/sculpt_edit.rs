//! Selective edits to schema-proven native appearance fields.

use super::{fields, invalid, number, sha256, unique, varint, Field, Result, TrayError};
use crate::saves::{SaveFormSelector, SaveId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

pub const SCULPT_EDIT_SCHEMA_EVIDENCE_ID: &str =
    "simripper-862a32949e5156b371e2d2f83de4e37e0bb1afcc:selective-native-appearance-v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SculptScope {
    Visible,
    Genetic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModifierGroup {
    Face,
    Body,
    AgedFace,
    AgedBody,
}

impl ModifierGroup {
    const ALL: [(Self, u32); 4] = [
        (Self::Face, 2),
        (Self::Body, 3),
        (Self::AgedFace, 4),
        (Self::AgedBody, 5),
    ];

    fn tag(self) -> u32 {
        match self {
            Self::Face => 2,
            Self::Body => 3,
            Self::AgedFace => 4,
            Self::AgedBody => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneticPartList {
    Inherited,
    Growth,
}

impl GeneticPartList {
    fn tag(self) -> u32 {
        match self {
            Self::Inherited => 5,
            Self::Growth => 6,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SculptPath {
    Sculpt {
        scope: SculptScope,
        id: SaveId,
    },
    Modifier {
        scope: SculptScope,
        group: ModifierGroup,
        key: SaveId,
    },
    Physique {
        scope: SculptScope,
    },
    SkinTone,
    SkinToneValueShift,
    CustomTexture,
    GeneticPart {
        list: GeneticPartList,
        body_type: u32,
        part_id: SaveId,
    },
    OutfitPart {
        outfit_id: SaveId,
        part_index: usize,
        body_type: u32,
    },
    OutfitColor {
        outfit_id: SaveId,
        part_index: usize,
        body_type: u32,
    },
    OutfitLayer {
        outfit_id: SaveId,
        part_index: usize,
        body_type: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SculptValue {
    Present,
    Id {
        value: SaveId,
    },
    Unsigned {
        value: u32,
    },
    Float {
        bits: u32,
    },
    Text {
        value: String,
    },
    Modifier {
        amount_bits: Option<u32>,
    },
    GeneticPart {
        color_shift: Option<SaveId>,
        object_id: Option<SaveId>,
        layer_id: Option<u32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SculptTarget {
    pub sim_id: SaveId,
    pub sim_revision: String,
    pub form: SaveFormSelector,
    pub form_revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SculptField {
    pub path: SculptPath,
    pub value: SculptValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SculptSnapshot {
    pub target: SculptTarget,
    pub fields: Vec<SculptField>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SculptChange {
    pub path: SculptPath,
    pub before: Option<SculptValue>,
    pub after: Option<SculptValue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SculptChangeKind {
    Add,
    Remove,
    Replace,
}

impl SculptChange {
    pub fn kind(&self) -> Option<SculptChangeKind> {
        match (&self.before, &self.after) {
            (None, Some(_)) => Some(SculptChangeKind::Add),
            (Some(_), None) => Some(SculptChangeKind::Remove),
            (Some(before), Some(after)) if before != after => Some(SculptChangeKind::Replace),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SculptPatch {
    pub target: SculptTarget,
    pub changes: Vec<SculptChange>,
}

/// Independently selectable 16-bit members of a stored native color shift.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackedColorChannel {
    Brightness,
    Saturation,
    Hue,
    Opacity,
}

impl PackedColorChannel {
    fn index(self) -> usize {
        match self {
            Self::Brightness => 0,
            Self::Saturation => 1,
            Self::Hue => 2,
            Self::Opacity => 3,
        }
    }

    fn copied(self, donor: SaveId, recipient: SaveId) -> SaveId {
        let index = self.index();
        SaveId(set_color_lane(
            recipient.0,
            index,
            color_lane(donor.0, index),
        ))
    }
}

pub(crate) fn color_lane(value: u64, channel: usize) -> u16 {
    (value >> (channel * 16)) as u16
}

pub(crate) fn set_color_lane(value: u64, channel: usize, bits: u16) -> u64 {
    let offset = channel * 16;
    (value & !(0xffff_u64 << offset)) | (u64::from(bits) << offset)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SculptCopyMember {
    Whole,
    ColorChannel { channel: PackedColorChannel },
    PhysiqueAxis { index: usize },
    GeneticColor,
    GeneticLayer,
}

/// An explicit donor and recipient field pair. Indices name wire positions in
/// each respective snapshot, including when the outfits have different IDs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SculptFieldCopy {
    pub source: SculptPath,
    pub target: SculptPath,
    pub member: SculptCopyMember,
}

type Values = BTreeMap<SculptPath, SculptValue>;

#[derive(Debug)]
pub(crate) struct SculptProjection {
    pub(crate) snapshot: SculptSnapshot,
    pub(crate) ambiguous: BTreeSet<SculptPath>,
}

struct Collected {
    values: Values,
    ambiguous: BTreeSet<SculptPath>,
    strict: bool,
}

fn conflict(message: impl Into<String>) -> TrayError {
    TrayError::Conflict(message.into())
}

fn insert(collected: &mut Collected, path: SculptPath, value: SculptValue) -> Result<()> {
    if collected.ambiguous.contains(&path) {
        return Ok(());
    }
    match collected.values.entry(path) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(value);
            Ok(())
        }
        std::collections::btree_map::Entry::Occupied(entry) if collected.strict => Err(conflict(
            format!("Ambiguous native appearance field {:?}", entry.key()),
        )),
        std::collections::btree_map::Entry::Occupied(entry) => {
            collected.ambiguous.insert(entry.remove_entry().0);
            Ok(())
        }
    }
}

#[derive(Clone, Copy)]
enum Step {
    Unique(u32),
    Occurrence(u32, usize),
}

fn step<'a, 'b>(parsed: &'b [Field<'a>], step: Step) -> Result<Option<&'b Field<'a>>> {
    match step {
        Step::Unique(tag) => unique(parsed, tag),
        Step::Occurrence(tag, index) => Ok(parsed.iter().filter(|f| f.number == tag).nth(index)),
    }
}

fn form_route(form: &SaveFormSelector) -> Vec<Step> {
    match form {
        SaveFormSelector::Base => Vec::new(),
        SaveFormSelector::Occult { index, .. } => {
            vec![
                Step::Unique(30),
                Step::Unique(17),
                Step::Occurrence(3, *index),
            ]
        }
    }
}

fn select_form<'a>(mut raw: &'a [u8], form: &SaveFormSelector) -> Result<&'a [u8]> {
    for segment in form_route(form) {
        let parsed = fields(raw)?;
        raw = step(&parsed, segment)?
            .ok_or_else(|| conflict("Selected native occult form is absent"))?
            .bytes()?;
    }
    if let SaveFormSelector::Occult { occult_type, .. } = form {
        if read_uint32(&fields(raw)?, 1)? != *occult_type {
            return Err(conflict("Selected native occult type changed"));
        }
    }
    Ok(raw)
}

#[derive(Clone, Copy)]
struct FormTags {
    facial: u32,
    genetic: u32,
    physique: u32,
    tone: u32,
    shift: u32,
}

fn form_tags(form: &SaveFormSelector) -> FormTags {
    match form {
        SaveFormSelector::Base => FormTags {
            facial: 18,
            genetic: 28,
            physique: 12,
            tone: 10,
            shift: 67,
        },
        SaveFormSelector::Occult { .. } => FormTags {
            facial: 12,
            genetic: 17,
            physique: 11,
            tone: 16,
            shift: 22,
        },
    }
}

fn read_uint32(parsed: &[Field<'_>], tag: u32) -> Result<Option<u32>> {
    number(parsed, tag, 0)?
        .map(|v| u32::try_from(v).map_err(|_| invalid("Native appearance uint32 overflows")))
        .transpose()
}

fn read_float_bits(parsed: &[Field<'_>], tag: u32) -> Result<Option<u32>> {
    unique(parsed, tag)?
        .map(|field| {
            if field.wire != 5 {
                return Err(invalid(format!(
                    "Native appearance float {tag} changed wire type"
                )));
            }
            Ok(u32::from_le_bytes(field.value.try_into().unwrap()))
        })
        .transpose()
}

fn read_text(parsed: &[Field<'_>], tag: u32) -> Result<Option<String>> {
    unique(parsed, tag)?
        .map(|field| {
            std::str::from_utf8(field.bytes()?)
                .map(str::to_owned)
                .map_err(|_| invalid("Native physique text is not UTF-8"))
        })
        .transpose()
}

#[derive(Clone, Copy)]
enum ElementWire {
    Varint,
    Fixed64,
}

impl ElementWire {
    fn wire(self) -> u8 {
        match self {
            Self::Varint => 0,
            Self::Fixed64 => 1,
        }
    }

    fn encode(self, value: u64) -> Vec<u8> {
        match self {
            Self::Varint => vint(value),
            Self::Fixed64 => value.to_le_bytes().to_vec(),
        }
    }

    fn read(self, raw: &[u8], at: &mut usize) -> Result<u64> {
        match self {
            Self::Varint => varint(raw, at),
            Self::Fixed64 => {
                let range = super::advance(raw, at, 8)?;
                Ok(u64::from_le_bytes(raw[range].try_into().unwrap()))
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Element {
    value: u64,
    field_index: usize,
    in_payload: Range<usize>,
}

fn elements(parsed: &[Field<'_>], tag: u32, kind: ElementWire) -> Result<Vec<Element>> {
    let mut result = Vec::new();
    for (field_index, field) in parsed.iter().enumerate().filter(|(_, f)| f.number == tag) {
        if field.wire != 2 && field.wire != kind.wire() {
            return Err(invalid(format!(
                "Native repeated field {tag} changed wire type"
            )));
        }
        let mut at = 0;
        while at < field.value.len() {
            let start = at;
            let value = kind.read(field.value, &mut at)?;
            if result.len() == super::MAX_FIELDS {
                return Err(invalid("Native repeated appearance data exceeds bound"));
            }
            result.push(Element {
                value,
                field_index,
                in_payload: start..at,
            });
        }
    }
    Ok(result)
}

fn read_facial(raw: &[u8], scope: SculptScope, out: &mut Collected) -> Result<()> {
    let parsed = fields(raw)?;
    for element in elements(&parsed, 1, ElementWire::Varint)? {
        insert(
            out,
            SculptPath::Sculpt {
                scope,
                id: SaveId(element.value),
            },
            SculptValue::Present,
        )?;
    }
    for (group, tag) in ModifierGroup::ALL {
        for field in parsed.iter().filter(|field| field.number == tag) {
            let message = fields(field.bytes()?)?;
            let Some(key) = number(&message, 1, 0)? else {
                continue;
            };
            insert(
                out,
                SculptPath::Modifier {
                    scope,
                    group,
                    key: SaveId(key),
                },
                SculptValue::Modifier {
                    amount_bits: read_float_bits(&message, 2)?,
                },
            )?;
        }
    }
    Ok(())
}

fn read_genetic_part(parsed: &[Field<'_>]) -> Result<(u32, SaveId, SculptValue)> {
    let part_id = number(parsed, 1, 0)?
        .map(SaveId)
        .ok_or_else(|| invalid("Native genetic part ID is absent"))?;
    let body_type = read_uint32(parsed, 2)?
        .ok_or_else(|| invalid("Native genetic part body type is absent"))?;
    Ok((
        body_type,
        part_id,
        SculptValue::GeneticPart {
            color_shift: number(parsed, 3, 0)?.map(SaveId),
            object_id: number(parsed, 4, 0)?.map(SaveId),
            layer_id: read_uint32(parsed, 5)?,
        },
    ))
}

fn read_genetics(raw: &[u8], out: &mut Collected) -> Result<()> {
    let parsed = fields(raw)?;
    if let Some(facial) = unique(&parsed, 1)? {
        read_facial(facial.bytes()?, SculptScope::Genetic, out)?;
    }
    if let Some(value) = read_text(&parsed, 2)? {
        insert(
            out,
            SculptPath::Physique {
                scope: SculptScope::Genetic,
            },
            SculptValue::Text { value },
        )?;
    }
    for list in [GeneticPartList::Inherited, GeneticPartList::Growth] {
        let Some(wrapper) = unique(&parsed, list.tag())? else {
            continue;
        };
        for part in fields(wrapper.bytes()?)?
            .iter()
            .filter(|part| part.number == 1)
        {
            let (body_type, part_id, value) = read_genetic_part(&fields(part.bytes()?)?)?;
            insert(
                out,
                SculptPath::GeneticPart {
                    list,
                    body_type,
                    part_id,
                },
                value,
            )?;
        }
    }
    Ok(())
}

fn outfit_array(parsed: &[Field<'_>], tag: u32, kind: ElementWire) -> Result<Vec<Element>> {
    match unique(parsed, tag)? {
        Some(wrapper) => elements(&fields(wrapper.bytes()?)?, 1, kind),
        None => Ok(Vec::new()),
    }
}

fn read_outfits(raw: &[u8], out: &mut Collected) -> Result<()> {
    let mut ids = BTreeSet::new();
    for field in fields(raw)?.iter().filter(|field| field.number == 1) {
        let parsed = fields(field.bytes()?)?;
        let outfit_id = number(&parsed, 1, 0)?
            .map(SaveId)
            .ok_or_else(|| invalid("Native outfit ID is absent"))?;
        if !ids.insert(outfit_id) {
            return Err(conflict(format!("Ambiguous native outfit ID {outfit_id}")));
        }
        let parts = outfit_array(&parsed, 5, ElementWire::Fixed64)?;
        let bodies = outfit_array(&parsed, 7, ElementWire::Varint)?;
        let colors = outfit_array(&parsed, 12, ElementWire::Varint)?;
        let layers = outfit_array(&parsed, 15, ElementWire::Varint)?;
        if parts.len() != bodies.len()
            || (!colors.is_empty() && colors.len() != parts.len())
            || (!layers.is_empty() && layers.len() != parts.len())
        {
            return Err(invalid("Native outfit appearance arrays are not aligned"));
        }
        for (part_index, (part, body)) in parts.iter().zip(bodies).enumerate() {
            let body_type = u32::try_from(body.value)
                .map_err(|_| invalid("Native outfit body type overflows"))?;
            insert(
                out,
                SculptPath::OutfitPart {
                    outfit_id,
                    part_index,
                    body_type,
                },
                SculptValue::Id {
                    value: SaveId(part.value),
                },
            )?;
            if let Some(color) = colors.get(part_index) {
                insert(
                    out,
                    SculptPath::OutfitColor {
                        outfit_id,
                        part_index,
                        body_type,
                    },
                    SculptValue::Id {
                        value: SaveId(color.value),
                    },
                )?;
            }
            if let Some(layer) = layers.get(part_index) {
                let value = u32::try_from(layer.value)
                    .map_err(|_| invalid("Native outfit layer ID overflows"))?;
                insert(
                    out,
                    SculptPath::OutfitLayer {
                        outfit_id,
                        part_index,
                        body_type,
                    },
                    SculptValue::Unsigned { value },
                )?;
            }
        }
    }
    Ok(())
}

/// Read only the selected form. Complete native messages remain authoritative.
pub fn inspect_sculpt_fields(raw: &[u8], form: SaveFormSelector) -> Result<SculptSnapshot> {
    Ok(inspect_strict(raw, form)?.snapshot)
}

fn inspect_strict(raw: &[u8], form: SaveFormSelector) -> Result<SculptProjection> {
    inspect_projection(raw, form, true)
}

/// Quick Sync reviews outfits independently. A repeated sculpt key can be
/// unsafe to address while the rest of the selected form stays editable.
pub(crate) fn inspect_sync_sculpt_fields(
    raw: &[u8],
    form: SaveFormSelector,
) -> Result<SculptProjection> {
    inspect_projection(raw, form, false)
}

fn inspect_projection(
    raw: &[u8],
    form: SaveFormSelector,
    strict: bool,
) -> Result<SculptProjection> {
    let sim_id = number(&fields(raw)?, 1, 1)?
        .map(SaveId)
        .filter(|id| id.0 != 0)
        .ok_or_else(|| invalid("Native Sim ID is absent or zero"))?;
    let selected = select_form(raw, &form)?;
    let parsed = fields(selected)?;
    let tags = form_tags(&form);
    let mut collected = Collected {
        values: BTreeMap::new(),
        ambiguous: BTreeSet::new(),
        strict,
    };
    let values = &mut collected.values;
    if let Some(value) = number(&parsed, tags.tone, 0)? {
        values.insert(
            SculptPath::SkinTone,
            SculptValue::Id {
                value: SaveId(value),
            },
        );
    }
    if let Some(bits) = read_float_bits(&parsed, tags.shift)? {
        values.insert(SculptPath::SkinToneValueShift, SculptValue::Float { bits });
    }
    if let Some(value) = read_text(&parsed, tags.physique)? {
        values.insert(
            SculptPath::Physique {
                scope: SculptScope::Visible,
            },
            SculptValue::Text { value },
        );
    }
    if matches!(form, SaveFormSelector::Base) {
        if let Some(value) = number(&parsed, 62, 0)? {
            values.insert(
                SculptPath::CustomTexture,
                SculptValue::Id {
                    value: SaveId(value),
                },
            );
        }
    }
    if let Some(facial) = unique(&parsed, tags.facial)? {
        read_facial(facial.bytes()?, SculptScope::Visible, &mut collected)?;
    }
    if let Some(genetics) = unique(&parsed, tags.genetic)? {
        read_genetics(genetics.bytes()?, &mut collected)?;
    }
    if strict {
        if let Some(outfits) = unique(&parsed, 21)? {
            read_outfits(outfits.bytes()?, &mut collected)?;
        }
    }
    let sim_revision = sha256(raw);
    let form_revision = if matches!(form, SaveFormSelector::Base) {
        sim_revision.clone()
    } else {
        sha256(selected)
    };
    Ok(SculptProjection {
        snapshot: SculptSnapshot {
            target: SculptTarget {
                sim_id,
                sim_revision,
                form,
                form_revision,
            },
            fields: collected
                .values
                .into_iter()
                .map(|(path, value)| SculptField { path, value })
                .collect(),
        },
        ambiguous: collected.ambiguous,
    })
}

fn indexed(snapshot: &SculptSnapshot) -> Result<BTreeMap<&SculptPath, &SculptValue>> {
    let mut fields = BTreeMap::new();
    for field in &snapshot.fields {
        if fields.insert(&field.path, &field.value).is_some() {
            return Err(conflict(format!(
                "Appearance selection repeats {:?}",
                field.path
            )));
        }
    }
    Ok(fields)
}

/// Differences use exact native keys and float bits, in deterministic path order.
pub fn diff_sculpt_fields(
    before: &SculptSnapshot,
    after: &SculptSnapshot,
) -> Result<Vec<SculptChange>> {
    let before = indexed(before)?;
    let after = indexed(after)?;
    let paths: BTreeSet<_> = before.keys().chain(after.keys()).copied().collect();
    Ok(paths
        .into_iter()
        .filter_map(|path| {
            let old = before.get(path).copied();
            let new = after.get(path).copied();
            (old != new).then(|| SculptChange {
                path: path.clone(),
                before: old.cloned(),
                after: new.cloned(),
            })
        })
        .collect())
}

/// Plan copy from a current or retained snapshot. Without a selection, copy
/// every compatible appearance field. Outfit fields need corresponding slots;
/// the native custom texture applies only when both selected forms are base.
/// Genetic object linkage remains owned by the recipient.
pub fn plan_sculpt_copy(
    source: &SculptSnapshot,
    target: &SculptSnapshot,
    selection: Option<&[SculptPath]>,
) -> Result<SculptPatch> {
    let changes = if let Some(selection) = selection {
        let source = indexed(source)?;
        let target = indexed(target)?;
        let mut seen = BTreeSet::new();
        let mut changes = Vec::new();
        for path in selection {
            if !seen.insert(path) {
                return Err(invalid(format!("Appearance selection repeats {path:?}")));
            }
            let old = target.get(path).copied();
            let new = source.get(path).copied();
            if old.is_none() && new.is_none() {
                return Err(invalid(format!(
                    "Selected appearance field {path:?} is absent from both forms"
                )));
            }
            if old != new {
                changes.push(SculptChange {
                    path: path.clone(),
                    before: old.cloned(),
                    after: new.cloned(),
                });
            }
        }
        changes
    } else {
        diff_sculpt_fields(target, source)?
            .into_iter()
            .filter(|change| match change.path {
                SculptPath::CustomTexture => {
                    matches!(source.target.form, SaveFormSelector::Base)
                        && matches!(target.target.form, SaveFormSelector::Base)
                }
                SculptPath::OutfitPart { .. }
                | SculptPath::OutfitColor { .. }
                | SculptPath::OutfitLayer { .. } => {
                    change.before.is_some() && change.after.is_some()
                }
                _ => true,
            })
            .collect()
    };
    let mut changes = changes;
    for change in &mut changes {
        change.after = change
            .after
            .as_ref()
            .map(|value| copied_value(value, change.before.as_ref()));
        validate_change(&target.target.form, change)?;
    }
    changes.retain(|change| change.kind().is_some());
    Ok(SculptPatch {
        target: target.target.clone(),
        changes,
    })
}

fn copied_value(donor: &SculptValue, recipient: Option<&SculptValue>) -> SculptValue {
    let mut value = donor.clone();
    if let SculptValue::GeneticPart { object_id, .. } = &mut value {
        *object_id = match recipient {
            Some(SculptValue::GeneticPart { object_id, .. }) => *object_id,
            _ => None,
        };
    }
    value
}

fn outfit_field_kind(path: &SculptPath) -> Option<(u32, u8)> {
    match path {
        SculptPath::OutfitPart { body_type, .. } => Some((*body_type, 5)),
        SculptPath::OutfitColor { body_type, .. } => Some((*body_type, 12)),
        SculptPath::OutfitLayer { body_type, .. } => Some((*body_type, 15)),
        _ => None,
    }
}

fn compatible_copy_paths(source: &SculptPath, target: &SculptPath) -> bool {
    if let Some(source) = outfit_field_kind(source) {
        return Some(source) == outfit_field_kind(target);
    }
    match (source, target) {
        (SculptPath::Sculpt { id: a, .. }, SculptPath::Sculpt { id: b, .. }) => a == b,
        (
            SculptPath::Modifier {
                group: a, key: x, ..
            },
            SculptPath::Modifier {
                group: b, key: y, ..
            },
        ) => (a, x) == (b, y),
        (SculptPath::Physique { .. }, SculptPath::Physique { .. }) => true,
        (
            SculptPath::GeneticPart {
                body_type: a,
                part_id: x,
                ..
            },
            SculptPath::GeneticPart {
                body_type: b,
                part_id: y,
                ..
            },
        ) => (a, x) == (b, y),
        _ => source == target,
    }
}

fn copy_member(
    path: &SculptPath,
    member: SculptCopyMember,
    donor: &SculptValue,
    recipient: Option<&SculptValue>,
) -> Result<SculptValue> {
    use SculptCopyMember::*;
    match (path, member, donor, recipient) {
        (_, Whole, donor, recipient) => Ok(copied_value(donor, recipient)),
        (
            SculptPath::OutfitColor { .. },
            ColorChannel { channel },
            SculptValue::Id { value: source },
            Some(SculptValue::Id { value: target }),
        ) => Ok(SculptValue::Id {
            value: channel.copied(*source, *target),
        }),
        (
            SculptPath::GeneticPart { .. },
            ColorChannel { channel },
            SculptValue::GeneticPart {
                color_shift: Some(donor),
                ..
            },
            Some(SculptValue::GeneticPart {
                color_shift: Some(recipient),
                object_id,
                layer_id,
            }),
        ) => Ok(SculptValue::GeneticPart {
            color_shift: Some(channel.copied(*donor, *recipient)),
            object_id: *object_id,
            layer_id: *layer_id,
        }),
        (
            SculptPath::GeneticPart { .. },
            GeneticColor,
            SculptValue::GeneticPart { color_shift, .. },
            Some(SculptValue::GeneticPart {
                object_id,
                layer_id,
                ..
            }),
        ) => Ok(SculptValue::GeneticPart {
            color_shift: *color_shift,
            object_id: *object_id,
            layer_id: *layer_id,
        }),
        (
            SculptPath::GeneticPart { .. },
            GeneticLayer,
            SculptValue::GeneticPart { layer_id, .. },
            Some(SculptValue::GeneticPart {
                color_shift,
                object_id,
                ..
            }),
        ) => Ok(SculptValue::GeneticPart {
            color_shift: *color_shift,
            object_id: *object_id,
            layer_id: *layer_id,
        }),
        (
            SculptPath::Physique { .. },
            PhysiqueAxis { index },
            SculptValue::Text { value: source },
            Some(SculptValue::Text { value: target }),
        ) => {
            let terms = |value: &str| value.strip_suffix(',').unwrap_or(value).split(',').count();
            if terms(source) != terms(target) {
                return Err(invalid(
                    "An axis copy requires matching native physique layouts",
                ));
            }
            let amount = source
                .split(',')
                .nth(index)
                .and_then(|term| term.trim().parse::<f32>().ok())
                .ok_or_else(|| invalid("Selected source physique term is absent or unsupported"))?;
            Ok(SculptValue::Text {
                value: change_physique_axis(target, index, amount.to_bits())?,
            })
        }
        _ => Err(invalid(
            "The selected native field member or its aligned recipient value is absent",
        )),
    }
}

struct CopyDestination {
    members: BTreeSet<SculptCopyMember>,
    value: SculptValue,
}

fn copy_members_overlap(a: SculptCopyMember, b: SculptCopyMember) -> bool {
    use SculptCopyMember::*;
    a == b
        || matches!(
            (a, b),
            (Whole, _)
                | (_, Whole)
                | (GeneticColor, ColorChannel { .. })
                | (ColorChannel { .. }, GeneticColor)
        )
}

/// Plan one atomic edit for an explicit set of field pairs. Subfields that
/// share a native word or message are combined while every unselected member
/// retains the recipient's value. A missing donor path is an error.
pub fn plan_sculpt_field_copies(
    source: &SculptSnapshot,
    target: &SculptSnapshot,
    selection: &[SculptFieldCopy],
) -> Result<SculptPatch> {
    let donor_values = indexed(source)?;
    let recipient_values = indexed(target)?;
    let mut staged = BTreeMap::<&SculptPath, CopyDestination>::new();
    for request in selection {
        if !compatible_copy_paths(&request.source, &request.target) {
            return Err(invalid(
                "The selected native field pair has different identities or kinds",
            ));
        }
        let donor = donor_values
            .get(&request.source)
            .copied()
            .ok_or_else(|| invalid("The selected donor field is absent"))?;
        let recipient = recipient_values.get(&request.target).copied();
        let previous = staged.get(&request.target);
        if previous.is_some_and(|entry| {
            entry
                .members
                .iter()
                .any(|&member| copy_members_overlap(member, request.member))
        }) {
            return Err(invalid(
                "The transfer selects overlapping members of one recipient field",
            ));
        }
        let value = copy_member(
            &request.target,
            request.member,
            donor,
            previous.map(|entry| &entry.value).or(recipient),
        )?;
        match staged.entry(&request.target) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(CopyDestination {
                    members: BTreeSet::from([request.member]),
                    value,
                });
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let destination = entry.get_mut();
                destination.members.insert(request.member);
                destination.value = value;
            }
        }
    }
    let mut changes = Vec::new();
    for (path, entry) in staged {
        let change = SculptChange {
            path: path.clone(),
            before: recipient_values.get(path).copied().cloned(),
            after: Some(entry.value),
        };
        validate_change(&target.target.form, &change)?;
        if change.kind().is_some() {
            changes.push(change);
        }
    }
    Ok(SculptPatch {
        target: target.target.clone(),
        changes,
    })
}

/// Copy an explicitly paired outfit field when source and target outfit IDs
/// or slot indices differ. Body type and value kind must agree.
pub fn plan_outfit_field_copy(
    source: &SculptSnapshot,
    source_path: &SculptPath,
    target: &SculptSnapshot,
    target_path: &SculptPath,
) -> Result<SculptPatch> {
    if outfit_field_kind(source_path).is_none()
        || outfit_field_kind(source_path) != outfit_field_kind(target_path)
    {
        return Err(invalid(
            "Outfit fields in a copy require the same native body and field types",
        ));
    }
    plan_sculpt_field_copies(
        source,
        target,
        &[SculptFieldCopy {
            source: source_path.clone(),
            target: target_path.clone(),
            member: SculptCopyMember::Whole,
        }],
    )
}

/// Update one explicit stored physique term, retaining every other term and
/// delimiter byte. Terms may carry surrounding whitespace and one trailing comma.
pub fn change_physique_axis(value: &str, index: usize, bits: u32) -> Result<String> {
    let amount = finite(bits)?;
    let mut offset = 0;
    for (axis, term) in value.split(',').enumerate() {
        if axis == index {
            let core = term.trim();
            let current = core
                .parse::<f32>()
                .map_err(|_| invalid("Selected physique term is not a native number"))?;
            if !current.is_finite() {
                return Err(invalid("Selected physique term is nonfinite"));
            }
            if current.to_bits() == bits {
                return Ok(value.to_owned());
            }
            let start = offset + term.len() - term.trim_start().len();
            let mut changed = value.to_owned();
            changed.replace_range(start..start + core.len(), &amount.to_string());
            return Ok(changed);
        }
        offset += term.len() + 1;
    }
    Err(invalid("Selected physique term is absent"))
}

fn finite(bits: u32) -> Result<f32> {
    let value = f32::from_bits(bits);
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid("Native appearance edits require a finite float"))
    }
}

fn validate_change(form: &SaveFormSelector, change: &SculptChange) -> Result<()> {
    if change.kind().is_none() {
        return Ok(());
    }
    match (&change.path, &change.after) {
        (SculptPath::CustomTexture, _) if !matches!(form, SaveFormSelector::Base) => {
            return Err(invalid("Custom texture belongs to base SimData"));
        }
        (
            SculptPath::OutfitPart { .. }
            | SculptPath::OutfitColor { .. }
            | SculptPath::OutfitLayer { .. },
            _,
        ) if change.kind() != Some(SculptChangeKind::Replace) => {
            return Err(invalid(
                "Outfit field edits require an existing aligned slot and value",
            ));
        }
        (_, None)
        | (SculptPath::Sculpt { .. }, Some(SculptValue::Present))
        | (SculptPath::Physique { .. }, Some(SculptValue::Text { .. }))
        | (SculptPath::SkinTone | SculptPath::CustomTexture, Some(SculptValue::Id { .. }))
        | (SculptPath::GeneticPart { .. }, Some(SculptValue::GeneticPart { .. }))
        | (
            SculptPath::OutfitPart { .. } | SculptPath::OutfitColor { .. },
            Some(SculptValue::Id { .. }),
        )
        | (SculptPath::OutfitLayer { .. }, Some(SculptValue::Unsigned { .. })) => {}
        (SculptPath::Modifier { .. }, Some(SculptValue::Modifier { amount_bits })) => {
            if let Some(bits) = amount_bits {
                finite(*bits)?;
            }
        }
        (SculptPath::SkinToneValueShift, Some(SculptValue::Float { bits })) => {
            finite(*bits)?;
        }
        _ => {
            return Err(invalid(format!(
                "No matching native value type for {:?}",
                change.path
            )))
        }
    }
    Ok(())
}

fn vint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 128 {
        bytes.push(value as u8 | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

// Keep a retained nonminimal native length or scalar width where it still fits.
fn vint_width(value: u64, width: usize) -> Vec<u8> {
    let mut bytes = vint(value);
    while bytes.len() < width {
        *bytes.last_mut().unwrap() |= 128;
        bytes.push(0);
    }
    bytes
}

fn encoded_field(tag: u32, wire: u8, value: &[u8]) -> Vec<u8> {
    let mut bytes = vint((u64::from(tag) << 3) | u64::from(wire));
    if wire == 2 {
        bytes.extend(vint(value.len() as u64));
    }
    bytes.extend(value);
    bytes
}

fn rebuild_field(field: &Field<'_>, value: &[u8]) -> Result<Vec<u8>> {
    if value == field.value {
        return Ok(field.raw.to_vec());
    }
    let mut tag_end = 0;
    varint(field.raw, &mut tag_end)?;
    let mut rebuilt = field.raw[..tag_end].to_vec();
    match field.wire {
        0 => {
            let mut at = 0;
            let scalar = varint(value, &mut at)?;
            rebuilt.extend(vint_width(scalar, field.value.len()));
        }
        2 => {
            let length_width = field.raw.len() - tag_end - field.value.len();
            if value.len() == field.value.len() {
                rebuilt.extend_from_slice(&field.raw[tag_end..tag_end + length_width]);
            } else {
                rebuilt.extend(vint_width(value.len() as u64, length_width));
            }
            rebuilt.extend(value);
        }
        _ => rebuilt.extend(value),
    }
    Ok(rebuilt)
}

fn splice(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    let start = old.as_ptr() as usize - raw.as_ptr() as usize;
    let end = start + old.len();
    let mut updated = Vec::with_capacity(raw.len() - old.len() + new.len());
    updated.extend(&raw[..start]);
    updated.extend(new);
    updated.extend(&raw[end..]);
    updated
}

fn update_field(
    raw: &[u8],
    old: Option<&Field<'_>>,
    tag: u32,
    wire: u8,
    value: Option<&[u8]>,
) -> Result<Vec<u8>> {
    match (old, value) {
        (Some(old), _) if old.wire != wire => Err(invalid(format!(
            "Native appearance field {tag} changed wire type"
        ))),
        (Some(old), Some(value)) => Ok(splice(raw, old.raw, &rebuild_field(old, value)?)),
        (Some(old), None) => Ok(splice(raw, old.raw, &[])),
        (None, Some(value)) => {
            let mut output = raw.to_vec();
            output.extend(encoded_field(tag, wire, value));
            Ok(output)
        }
        (None, None) => Ok(raw.to_vec()),
    }
}

fn update_singular(raw: &[u8], tag: u32, wire: u8, value: Option<&[u8]>) -> Result<Vec<u8>> {
    update_field(raw, unique(&fields(raw)?, tag)?, tag, wire, value)
}

fn update_path(
    raw: &[u8],
    path: &[Step],
    create: bool,
    update: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let Some((segment, rest)) = path.split_first() else {
        return update(raw);
    };
    let parsed = fields(raw)?;
    let owner = step(&parsed, *segment)?;
    let tag = match *segment {
        Step::Unique(tag) if owner.is_some() || create => tag,
        Step::Occurrence(tag, _) if owner.is_some() => tag,
        _ => return Err(conflict("Selected native appearance wrapper is absent")),
    };
    let old_payload = owner.map(Field::bytes).transpose()?.unwrap_or_default();
    let new_payload = update_path(old_payload, rest, create, update)?;
    update_field(raw, owner, tag, 2, Some(&new_payload))
}

fn update_element(
    raw: &[u8],
    field: &Field<'_>,
    element: &Element,
    kind: ElementWire,
    new: Option<u64>,
) -> Result<Vec<u8>> {
    if field.wire != 2 {
        let value = new.map(|value| kind.encode(value));
        return update_field(
            raw,
            Some(field),
            field.number,
            kind.wire(),
            value.as_deref(),
        );
    }
    let before_element = &field.value[element.in_payload.clone()];
    let after_element = match (kind, new) {
        (ElementWire::Varint, Some(value)) => vint_width(value, before_element.len()),
        (ElementWire::Fixed64, Some(value)) => value.to_le_bytes().to_vec(),
        (_, None) => Vec::new(),
    };
    let new_payload = splice(field.value, before_element, &after_element);
    update_field(raw, Some(field), field.number, 2, Some(&new_payload))
}

fn edit_sculpt(raw: &[u8], id: SaveId, present: bool) -> Result<Vec<u8>> {
    let parsed = fields(raw)?;
    let entries = elements(&parsed, 1, ElementWire::Varint)?;
    let mut matches = entries.iter().filter(|element| element.value == id.0);
    let existing = matches.next();
    if matches.next().is_some() {
        return Err(conflict("Native sculpt key is ambiguous"));
    }
    match (existing, present) {
        (None, true) => update_field(raw, None, 1, 0, Some(&vint(id.0))),
        (Some(element), false) => update_element(
            raw,
            &parsed[element.field_index],
            element,
            ElementWire::Varint,
            None,
        ),
        _ => Err(conflict("Selected native sculpt membership changed")),
    }
}

fn find_record<'a, 'b>(
    parsed: &'b [Field<'a>],
    tag: u32,
    matches: impl Fn(&[Field<'_>]) -> Result<bool>,
) -> Result<Option<&'b Field<'a>>> {
    let mut selected = None;
    for candidate in parsed.iter().filter(|f| f.number == tag) {
        if matches(&fields(candidate.bytes()?)?)? {
            if selected.is_some() {
                return Err(conflict(format!(
                    "Ambiguous native record in repeated field {tag}"
                )));
            }
            selected = Some(candidate);
        }
    }
    Ok(selected)
}

fn require_removable(record: &Field<'_>, last_known_tag: u32) -> Result<()> {
    if fields(record.bytes()?)?
        .iter()
        .any(|field| field.number > last_known_tag)
    {
        return Err(invalid(
            "Selected record carries unknown sibling fields that would be removed",
        ));
    }
    Ok(())
}

fn edit_modifier(
    raw: &[u8],
    group: ModifierGroup,
    key: SaveId,
    amount: Option<Option<u32>>,
) -> Result<Vec<u8>> {
    let parsed = fields(raw)?;
    let tag = group.tag();
    let record = find_record(&parsed, tag, |p| Ok(number(p, 1, 0)? == Some(key.0)))?;
    if let Some(record) = record {
        if let Some(bits) = amount {
            let bits = bits.map(u32::to_le_bytes);
            let changed =
                update_singular(record.bytes()?, 2, 5, bits.as_ref().map(|b| b.as_slice()))?;
            return update_field(raw, Some(record), tag, 2, Some(&changed));
        }
        require_removable(record, 2)?;
        return update_field(raw, Some(record), tag, 2, None);
    }
    let bits = amount.ok_or_else(|| conflict("Selected native modifier is absent"))?;
    let mut created = encoded_field(1, 0, &vint(key.0));
    if let Some(bits) = bits {
        created.extend(encoded_field(2, 5, &bits.to_le_bytes()));
    }
    update_field(raw, None, tag, 2, Some(&created))
}

fn edit_genetic_part(
    raw: &[u8],
    body_type: u32,
    part_id: SaveId,
    before: Option<&SculptValue>,
    after: Option<&SculptValue>,
) -> Result<Vec<u8>> {
    let parsed = fields(raw)?;
    let existing = find_record(&parsed, 1, |p| {
        Ok(number(p, 1, 0)? == Some(part_id.0) && read_uint32(p, 2)? == Some(body_type))
    })?;
    let Some(SculptValue::GeneticPart {
        color_shift,
        object_id,
        layer_id,
    }) = after
    else {
        let record = existing.ok_or_else(|| conflict("Selected native genetic part is absent"))?;
        require_removable(record, 5)?;
        return update_field(raw, Some(record), 1, 2, None);
    };
    let old_fields = match before {
        Some(SculptValue::GeneticPart {
            color_shift,
            object_id,
            layer_id,
        }) => [
            color_shift.map(|v| v.0),
            object_id.map(|v| v.0),
            layer_id.map(u64::from),
        ],
        _ => [None; 3],
    };
    let new_fields = [
        color_shift.map(|v| v.0),
        object_id.map(|v| v.0),
        layer_id.map(u64::from),
    ];
    let mut updated = match existing {
        Some(record) => record.bytes()?.to_vec(),
        None => [
            encoded_field(1, 0, &vint(part_id.0)),
            encoded_field(2, 0, &vint(u64::from(body_type))),
        ]
        .concat(),
    };
    for (index, (old, new)) in old_fields.into_iter().zip(new_fields).enumerate() {
        if old != new {
            let value = new.map(vint);
            updated = update_singular(&updated, 3 + index as u32, 0, value.as_deref())?;
        }
    }
    update_field(raw, existing, 1, 2, Some(&updated))
}

fn edit_outfit_array(
    raw: &[u8],
    outfit_id: SaveId,
    part_index: usize,
    body_type: u32,
    tag: u32,
    value: u64,
) -> Result<Vec<u8>> {
    update_path(raw, &[Step::Unique(21)], false, |list| {
        let parsed = fields(list)?;
        let record = find_record(&parsed, 1, |p| Ok(number(p, 1, 0)? == Some(outfit_id.0)))?
            .ok_or_else(|| conflict("Selected native outfit is absent"))?;
        let outfit = record.bytes()?;
        let body_types = outfit_array(&fields(outfit)?, 7, ElementWire::Varint)?;
        if body_types.get(part_index).map(|el| el.value) != Some(u64::from(body_type)) {
            return Err(conflict("Selected native outfit body type changed"));
        }
        let wire = if tag == 5 {
            ElementWire::Fixed64
        } else {
            ElementWire::Varint
        };
        let changed = update_path(outfit, &[Step::Unique(tag)], false, |array| {
            let parsed = fields(array)?;
            let entries = elements(&parsed, 1, wire)?;
            let element = entries
                .get(part_index)
                .ok_or_else(|| conflict("Selected native outfit part field is absent"))?;
            update_element(
                array,
                &parsed[element.field_index],
                element,
                wire,
                Some(value),
            )
        })?;
        update_field(list, Some(record), 1, 2, Some(&changed))
    })
}

fn facial_route(scope: SculptScope, tags: FormTags) -> Vec<Step> {
    match scope {
        SculptScope::Visible => vec![Step::Unique(tags.facial)],
        SculptScope::Genetic => vec![Step::Unique(tags.genetic), Step::Unique(1)],
    }
}

fn render_change(form: &[u8], tags: FormTags, change: &SculptChange) -> Result<Vec<u8>> {
    let after = change.after.as_ref();
    let create = change.before.is_none();
    match (&change.path, after) {
        (SculptPath::Sculpt { scope, id }, _) => {
            update_path(form, &facial_route(*scope, tags), create, |facial| {
                edit_sculpt(facial, *id, after.is_some())
            })
        }
        (SculptPath::Modifier { scope, group, key }, None | Some(SculptValue::Modifier { .. })) => {
            let amount = match after {
                Some(SculptValue::Modifier { amount_bits }) => Some(*amount_bits),
                _ => None,
            };
            update_path(form, &facial_route(*scope, tags), create, |facial| {
                edit_modifier(facial, *group, *key, amount)
            })
        }
        (SculptPath::Physique { scope }, None | Some(SculptValue::Text { .. })) => {
            let text = match after {
                Some(SculptValue::Text { value }) => Some(value.as_bytes()),
                _ => None,
            };
            match scope {
                SculptScope::Visible => update_singular(form, tags.physique, 2, text),
                SculptScope::Genetic => {
                    update_path(form, &[Step::Unique(tags.genetic)], create, |genetic| {
                        update_singular(genetic, 2, 2, text)
                    })
                }
            }
        }
        (SculptPath::SkinTone | SculptPath::CustomTexture, None | Some(SculptValue::Id { .. })) => {
            let tag = if change.path == SculptPath::SkinTone {
                tags.tone
            } else {
                62
            };
            let value = match after {
                Some(SculptValue::Id { value }) => Some(vint(value.0)),
                _ => None,
            };
            update_singular(form, tag, 0, value.as_deref())
        }
        (SculptPath::SkinToneValueShift, None | Some(SculptValue::Float { .. })) => {
            let bits = match after {
                Some(SculptValue::Float { bits }) => Some(bits.to_le_bytes()),
                _ => None,
            };
            update_singular(
                form,
                tags.shift,
                5,
                bits.as_ref().map(|bits| bits.as_slice()),
            )
        }
        (
            SculptPath::GeneticPart {
                list,
                body_type,
                part_id,
            },
            _,
        ) => update_path(
            form,
            &[Step::Unique(tags.genetic), Step::Unique(list.tag())],
            create,
            |parts| edit_genetic_part(parts, *body_type, *part_id, change.before.as_ref(), after),
        ),
        (
            SculptPath::OutfitPart {
                outfit_id,
                part_index,
                body_type,
            },
            Some(SculptValue::Id { value }),
        ) => edit_outfit_array(form, *outfit_id, *part_index, *body_type, 5, value.0),
        (
            SculptPath::OutfitColor {
                outfit_id,
                part_index,
                body_type,
            },
            Some(SculptValue::Id { value }),
        ) => edit_outfit_array(form, *outfit_id, *part_index, *body_type, 12, value.0),
        (
            SculptPath::OutfitLayer {
                outfit_id,
                part_index,
                body_type,
            },
            Some(SculptValue::Unsigned { value }),
        ) => edit_outfit_array(
            form,
            *outfit_id,
            *part_index,
            *body_type,
            15,
            u64::from(*value),
        ),
        _ => Err(invalid("Native appearance change has no wire mapping")),
    }
}

fn expected_fields<'a>(
    before: &'a SculptProjection,
    patch: &'a SculptPatch,
) -> Result<BTreeMap<&'a SculptPath, &'a SculptValue>> {
    if before.snapshot.target != patch.target {
        return Err(conflict("Selected native Sim or form revision changed"));
    }
    let mut expected = indexed(&before.snapshot)?;
    let mut seen = BTreeSet::new();
    for change in &patch.changes {
        if !seen.insert(&change.path) {
            return Err(invalid(format!(
                "Patch repeats appearance field {:?}",
                change.path
            )));
        }
        if before.ambiguous.contains(&change.path) {
            return Err(conflict(format!(
                "Native appearance field {:?} has indistinguishable entries",
                change.path
            )));
        }
        if expected.get(&change.path).copied() != change.before.as_ref() {
            return Err(conflict(format!(
                "Native appearance field {:?} changed",
                change.path
            )));
        }
        validate_change(&patch.target.form, change)?;
        if let Some(value) = &change.after {
            expected.insert(&change.path, value);
        } else {
            expected.remove(&change.path);
        }
    }
    Ok(expected)
}

fn render_patch(raw: &[u8], patch: &SculptPatch) -> Result<Vec<u8>> {
    let meaningful = patch
        .changes
        .iter()
        .filter(|change| change.kind().is_some());
    if meaningful.clone().next().is_none() {
        return Ok(raw.to_vec());
    }
    let tags = form_tags(&patch.target.form);
    update_path(raw, &form_route(&patch.target.form), false, |form| {
        let mut edited = form.to_vec();
        for change in meaningful {
            edited = render_change(&edited, tags, change)?;
            if edited.len() as u64 > super::MAX_FILE_BYTES {
                return Err(invalid(
                    "Revised native appearance exceeds the SimData bound",
                ));
            }
        }
        Ok(edited)
    })
}

/// Exercise the exact wire edit without writing a draft or exposing raw bytes.
pub fn preview_sculpt_patch(raw: &[u8], patch: &SculptPatch) -> Result<SculptSnapshot> {
    preview_patch(raw, patch, inspect_strict)
}

pub(crate) fn preview_sync_sculpt_patch(raw: &[u8], patch: &SculptPatch) -> Result<SculptSnapshot> {
    preview_patch(raw, patch, inspect_sync_sculpt_fields)
}

type Inspect = fn(&[u8], SaveFormSelector) -> Result<SculptProjection>;

fn preview_patch(raw: &[u8], patch: &SculptPatch, inspect: Inspect) -> Result<SculptSnapshot> {
    let before = inspect(raw, patch.target.form.clone())?;
    let expected = expected_fields(&before, patch)?;
    let updated = render_patch(raw, patch)?;
    let after = inspect(&updated, patch.target.form.clone())?;
    if indexed(&after.snapshot)? != expected || after.ambiguous != before.ambiguous {
        return Err(invalid(
            "Native appearance readback differs from the reviewed patch",
        ));
    }
    Ok(after.snapshot)
}

impl super::ProjectDraft {
    /// Apply a reviewed set of form patches in one revision and undo entry.
    /// Each patch refers to the original in-draft Sim and form revisions.
    pub fn apply_sculpt_patches(
        &mut self,
        expected_revision: u64,
        patches: &[SculptPatch],
    ) -> Result<()> {
        self.apply_sculpt_patches_in_view(expected_revision, patches, inspect_strict)
    }

    pub(crate) fn apply_sync_sculpt_patches(
        &mut self,
        expected_revision: u64,
        patches: &[SculptPatch],
    ) -> Result<()> {
        self.apply_sculpt_patches_in_view(expected_revision, patches, inspect_sync_sculpt_fields)
    }

    fn apply_sculpt_patches_in_view(
        &mut self,
        expected_revision: u64,
        patches: &[SculptPatch],
        inspect: Inspect,
    ) -> Result<()> {
        use crate::part_edit::NativeSimReplacement;

        if self.revision() != expected_revision {
            return Err(conflict(
                "Draft revision changed before the appearance edit",
            ));
        }
        let mut pending = BTreeMap::<SaveId, Vec<&SculptPatch>>::new();
        for patch in patches {
            pending.entry(patch.target.sim_id).or_default().push(patch);
        }
        if pending.is_empty() {
            return Ok(());
        }
        let sims = self.native_sims()?;
        let mut selected = BTreeMap::new();
        for (sim_index, raw) in sims.into_iter().enumerate() {
            let sim_id = number(&fields(raw)?, 1, 1)?.map(SaveId);
            if let Some(sim_id) = sim_id.filter(|id| pending.contains_key(id)) {
                if selected.insert(sim_id, (sim_index, raw)).is_some() {
                    return Err(conflict(format!(
                        "Selected Sim ID {sim_id} is duplicated in the draft"
                    )));
                }
            }
        }
        let mut replacements = Vec::new();
        for (sim_id, patches) in pending {
            let (sim_index, original) = selected.remove(&sim_id).ok_or_else(|| {
                conflict(format!("Selected Sim {sim_id} is absent from the draft"))
            })?;
            let mut positions = BTreeSet::new();
            let mut snapshots = Vec::new();
            for patch in &patches {
                let position = match patch.target.form {
                    SaveFormSelector::Base => None,
                    SaveFormSelector::Occult { index, .. } => Some(index),
                };
                if !positions.insert(position) {
                    return Err(invalid(
                        "Combine changes to the same form into one reviewed patch",
                    ));
                }
                snapshots.push(inspect(original, patch.target.form.clone())?);
            }
            let expected = snapshots
                .iter()
                .zip(&patches)
                .map(|(before, patch)| expected_fields(before, patch))
                .collect::<Result<Vec<_>>>()?;
            let mut updated = original.to_vec();
            for patch in &patches {
                updated = render_patch(&updated, patch)?;
            }
            for ((patch, expected), before) in patches.iter().zip(expected).zip(&snapshots) {
                let after = inspect(&updated, patch.target.form.clone())?;
                if indexed(&after.snapshot)? != expected || after.ambiguous != before.ambiguous {
                    return Err(invalid(
                        "Native appearance readback differs from the reviewed batch",
                    ));
                }
            }
            if updated != original {
                replacements.push(NativeSimReplacement {
                    sim_index,
                    sim_id: sim_id.0,
                    expected_sim_sha256: snapshots[0].snapshot.target.sim_revision.clone(),
                    bytes: updated,
                });
            }
        }
        self.replace_native_sims_with_evidence(
            expected_revision,
            &replacements,
            SCULPT_EDIT_SCHEMA_EVIDENCE_ID,
        )
    }
}
