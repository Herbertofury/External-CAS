//! Local, revision-pinned three-way appearance review and selective transfer.

use crate::appearance::parse_sim_appearance;
use crate::part_edit::{
    NativeOutfitPart, NativeSimReplacement, OutfitEditTarget, OutfitPartEdit, OutfitPartEdits,
};
use crate::saves::{SaveFormSelector, SaveId};
use crate::sculpt_edit::{
    change_physique_axis, color_lane, inspect_sync_sculpt_fields, preview_sync_sculpt_patch,
    set_color_lane, ModifierGroup, SculptChange, SculptPatch, SculptPath, SculptProjection,
    SculptScope, SculptSnapshot, SculptValue,
};
use crate::{fields, invalid, sha256, ProjectDraft, Result, TrayError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const EVIDENCE: &str = "native-appearance-v1:reviewed-three-way-sync";
const CHANNELS: [&str; 4] = ["Brightness", "Saturation", "Hue", "Opacity"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub sim_index: usize,
    pub form: SaveFormSelector,
    pub outfit_index: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Replace,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRow {
    pub id: String,
    pub group: String,
    pub label: String,
    pub kind: ChangeKind,
    pub current: String,
    pub proposed: String,
    #[serde(with = "optional_id")]
    pub current_part: Option<u64>,
    #[serde(with = "optional_id")]
    pub proposed_part: Option<u64>,
    pub conflict: bool,
    pub blocked: Option<String>,
    pub outfit_index: Option<usize>,
    pub part_index: Option<usize>,
    pub body_type: Option<u32>,
    pub layer_id: Option<u32>,
}

mod optional_id {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        value: &Option<u64>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        value.map(SaveId).serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<u64>, D::Error> {
        Option::<SaveId>::deserialize(deserializer).map(|value| value.map(|id| id.0))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub revision: String,
    pub rows: Vec<ReviewRow>,
    pub warnings: Vec<String>,
    #[serde(skip)]
    target: DraftPin,
    #[serde(skip)]
    plans: BTreeMap<String, Plan>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct DraftPin {
    selection: Selection,
    draft_revision: u64,
    source_revision: String,
    sim_id: u64,
    sim_revision: String,
    form_revision: String,
}

#[derive(Clone, Debug)]
struct Plan {
    row: ReviewRow,
    edit: Edit,
}

#[derive(Clone, Debug)]
enum Edit {
    Sculpt(SculptPath, Option<SculptValue>),
    Physique(SculptPath, usize, u32),
    GeneticColor(SculptPath, usize, u16),
    GeneticColorLane(SculptPath, Option<SaveId>),
    GeneticLayer(SculptPath, Option<u32>),
    Part {
        outfit: usize,
        index: usize,
        part_id: u64,
    },
    Color {
        outfit: usize,
        index: usize,
        channel: usize,
        bits: u16,
    },
    RemovePart {
        outfit: usize,
        index: usize,
    },
    InsertPart {
        outfit: usize,
        before: usize,
        source_order: usize,
        row: NativeOutfitPart,
    },
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct OutfitKey {
    category: Option<u32>,
    ordinal: usize,
}

#[derive(Clone, Debug)]
struct Outfit {
    key: OutfitKey,
    target: OutfitEditTarget,
    unique_id_in_category: bool,
    rows: ResultRows,
    strict_empty_object: bool,
    strict_empty_layer: bool,
}

#[derive(Clone, Debug)]
enum ResultRows {
    Supported(Vec<NativeOutfitPart>),
    Unsupported(String),
}

#[derive(Debug)]
struct Context {
    pin: DraftPin,
    species: Option<u32>,
    age: Option<u32>,
    gender: Option<u32>,
    selected_type_count: usize,
    sculpt: Option<SculptProjection>,
    outfits: Vec<Outfit>,
    warnings: Vec<String>,
}

fn conflict(message: impl Into<String>) -> TrayError {
    TrayError::Conflict(message.into())
}

fn document_revision(draft: &ProjectDraft) -> String {
    if let Some(source) = draft.live_source() {
        let key = format!(
            "live-v1\n{}\n{}\n{}",
            source.history_lane, source.history_node, source.native_sha256
        );
        return sha256(key.as_bytes());
    }
    if let Some(source) = draft.save_source() {
        let key = format!("{}\n{}", source.path.to_string_lossy(), source.revision);
        return sha256(key.as_bytes());
    }
    let mut key = String::new();
    for document in draft.documents() {
        key.push_str(&document.sha256);
    }
    sha256(key.as_bytes())
}

fn load(draft: &ProjectDraft, selection: &Selection, outfit_only: bool) -> Result<Context> {
    let sims = draft.native_sims()?;
    let raw = sims
        .get(selection.sim_index)
        .ok_or_else(|| conflict("Selected Sim is absent"))?;
    let sim = parse_sim_appearance(selection.sim_index, raw)?;
    if sim.sim_id == 0 {
        return Err(conflict("Selected Sim has no stable native identity"));
    }
    let (form, selected_type_count) = match selection.form {
        SaveFormSelector::Base => (&sim.base, 1),
        SaveFormSelector::Occult { index, occult_type } => {
            let form = sim
                .occult_forms
                .get(index)
                .filter(|v| v.occult_type == occult_type)
                .ok_or_else(|| conflict("Selected occult form identity changed"))?;
            let count = sim
                .occult_forms
                .iter()
                .filter(|v| v.occult_type == occult_type)
                .count();
            (form, count)
        }
    };
    if selection
        .outfit_index
        .is_some_and(|index| index >= form.outfits.len())
    {
        return Err(conflict("Selected native outfit is absent"));
    }
    let mut warnings = Vec::new();
    let sculpt = if outfit_only {
        None
    } else {
        match inspect_sync_sculpt_fields(raw, selection.form.clone()) {
            Ok(view) => {
                for path in &view.ambiguous {
                    let (_, label) = sculpt_label(path);
                    warnings.push(format!(
                        "{label} has indistinguishable native entries and was preserved"
                    ));
                }
                Some(view)
            }
            Err(error) => {
                warnings.push(format!(
                    "Sculpt fields could not be reviewed for this form. {error}"
                ));
                None
            }
        }
    };
    // Count the full native form before filtering to the requested outfit.
    // An explicit selection does not make a repeated ID a lineage key.
    let mut outfit_id_counts = BTreeMap::<_, usize>::new();
    for outfit in &form.outfits {
        *outfit_id_counts
            .entry((outfit.category, outfit.outfit_id))
            .or_default() += 1;
    }
    let mut ordinals = BTreeMap::new();
    let mut outfits = Vec::new();
    for outfit in &form.outfits {
        let ordinal = ordinals.entry(outfit.category).or_insert(0);
        let key = OutfitKey {
            category: outfit.category,
            ordinal: *ordinal,
        };
        *ordinal += 1;
        if selection
            .outfit_index
            .is_some_and(|index| index != outfit.outfit_index)
        {
            continue;
        }
        let target = OutfitEditTarget {
            sim_index: selection.sim_index,
            sim_id: sim.sim_id,
            expected_sim_sha256: sim.base.native.sha256.clone(),
            form: selection.form.clone(),
            outfit_index: outfit.outfit_index,
            outfit_id: outfit.outfit_id,
            expected_outfit_sha256: outfit.native.sha256.clone(),
        };
        let native = fields(&outfit.native.bytes)?;
        let strict_empty_object = native.iter().any(|f| f.number == 14);
        let strict_empty_layer = native.iter().any(|f| f.number == 15);
        let rows = match draft.outfit_parts(&target) {
            Ok(rows) => ResultRows::Supported(rows),
            Err(error) => ResultRows::Unsupported(error.to_string()),
        };
        outfits.push(Outfit {
            key,
            target,
            unique_id_in_category: outfit_id_counts[&(outfit.category, outfit.outfit_id)] == 1,
            rows,
            strict_empty_object,
            strict_empty_layer,
        });
    }
    Ok(Context {
        pin: DraftPin {
            selection: selection.clone(),
            draft_revision: draft.revision(),
            source_revision: document_revision(draft),
            sim_id: sim.sim_id,
            sim_revision: sim.base.native.sha256.clone(),
            form_revision: form.native.sha256.clone(),
        },
        species: sim.extended_species,
        age: sim.age,
        gender: sim.gender,
        selected_type_count,
        sculpt,
        outfits,
        warnings,
    })
}

fn same_form(left: &Context, right: &Context) -> bool {
    match (&left.pin.selection.form, &right.pin.selection.form) {
        (SaveFormSelector::Base, SaveFormSelector::Base) => true,
        (
            SaveFormSelector::Occult {
                index: a,
                occult_type: Some(left_type),
            },
            SaveFormSelector::Occult {
                index: b,
                occult_type: Some(right_type),
            },
        ) => {
            left_type == right_type
                && (left.selected_type_count == 1 && right.selected_type_count == 1
                    || a == b && left.pin.form_revision == right.pin.form_revision)
        }
        _ => false,
    }
}

fn changed<T: PartialEq>(
    base: Option<Option<T>>,
    source: Option<T>,
    current: Option<T>,
) -> Option<(ChangeKind, bool)> {
    if current == source
        || base.as_ref().is_some_and(|base| base == &source)
        || (base.is_none() && source.is_none())
    {
        return None;
    }
    let kind = match (&current, &source) {
        (None, Some(_)) => ChangeKind::Add,
        (Some(_), None) => ChangeKind::Remove,
        _ => ChangeKind::Replace,
    };
    Some((kind, base.is_some_and(|base| base != current)))
}

fn review_row(
    id: String,
    group: &str,
    label: String,
    transition: (ChangeKind, bool),
    current: String,
    proposed: String,
) -> ReviewRow {
    ReviewRow {
        id,
        group: group.into(),
        label,
        kind: transition.0,
        current,
        proposed,
        conflict: transition.1,
        blocked: None,
        current_part: None,
        proposed_part: None,
        outfit_index: None,
        part_index: None,
        body_type: None,
        layer_id: None,
    }
}

fn part_hex(id: u64) -> String {
    format!("0x{id:016x}")
}

fn occurrence_label(key: OutfitKey) -> String {
    match key.category {
        Some(category) => format!("Outfit category {category}, position {}", key.ordinal + 1),
        None => format!("Unclassified outfit {}", key.ordinal + 1),
    }
}

fn pair_outfit<'a>(
    other: &'a Context,
    current: &Outfit,
    explicit: bool,
    same_sim: bool,
) -> Option<&'a Outfit> {
    if explicit {
        return other.outfits.first();
    }
    other.outfits.iter().find(|candidate| {
        candidate.key == current.key
            && (candidate.key.category.is_some()
                || same_sim && candidate.target.outfit_id == current.target.outfit_id)
    })
}

type ValueMap<'a> = BTreeMap<&'a SculptPath, &'a SculptValue>;

fn values(view: &SculptSnapshot) -> ValueMap<'_> {
    view.fields
        .iter()
        .filter(|field| {
            !matches!(
                field.path,
                SculptPath::OutfitPart { .. }
                    | SculptPath::OutfitColor { .. }
                    | SculptPath::OutfitLayer { .. }
            )
        })
        .map(|field| (&field.path, &field.value))
        .collect()
}

fn scalar_text(value: Option<&SculptValue>) -> String {
    match value {
        None => "Absent".into(),
        Some(SculptValue::Present) => "Present".into(),
        Some(SculptValue::Id { value }) => part_hex(value.0),
        Some(SculptValue::Unsigned { value }) => value.to_string(),
        Some(SculptValue::Float { bits }) => f32::from_bits(*bits).to_string(),
        Some(SculptValue::Text { value }) => value.clone(),
        Some(SculptValue::Modifier { amount_bits }) => amount_bits
            .map(|bits| f32::from_bits(bits).to_string())
            .unwrap_or_else(|| "Present without amount".into()),
        Some(SculptValue::GeneticPart {
            color_shift,
            layer_id,
            ..
        }) => {
            format!(
                "Color {}, layer {}",
                color_shift
                    .map(|id| part_hex(id.0))
                    .unwrap_or_else(|| "absent".into()),
                layer_id
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "absent".into())
            )
        }
    }
}

fn sculpt_label(path: &SculptPath) -> (&'static str, String) {
    match path {
        SculptPath::Sculpt {
            scope: SculptScope::Visible,
            id,
        } => ("Presets", format!("Sculpt {id}")),
        SculptPath::Sculpt { id, .. } => ("Genetics", format!("Inherited sculpt {id}")),
        SculptPath::Modifier {
            scope: SculptScope::Genetic,
            group,
            key,
        } => ("Genetics", format!("Inherited {group:?} modifier {key}")),
        SculptPath::Modifier {
            group: ModifierGroup::Body | ModifierGroup::AgedBody,
            key,
            ..
        } => ("Body", format!("Body modifier {key}")),
        SculptPath::Modifier { group, key, .. } => ("Face", format!("{group:?} modifier {key}")),
        SculptPath::Physique {
            scope: SculptScope::Visible,
        } => ("Body", "Physique".into()),
        SculptPath::Physique { .. } => ("Genetics", "Inherited physique".into()),
        SculptPath::SkinTone => ("Skin", "Skin tone".into()),
        SculptPath::SkinToneValueShift => ("Skin", "Skin tone value shift".into()),
        SculptPath::CustomTexture => ("Skin", "Custom texture".into()),
        SculptPath::GeneticPart {
            list,
            body_type,
            part_id,
        } => (
            "Genetics",
            format!("{list:?} part {part_id}, body type {body_type}"),
        ),
        _ => unreachable!("outfit fields have a separate review"),
    }
}

fn physique_bits(value: Option<&SculptValue>) -> Option<Vec<u32>> {
    let SculptValue::Text { value } = value? else {
        return None;
    };
    let value = value.strip_suffix(',').unwrap_or(value);
    value
        .split(',')
        .map(|term| {
            let value = term.trim().parse::<f32>().ok()?;
            value.is_finite().then_some(value.to_bits())
        })
        .collect()
}

fn genetic_fields(value: &SculptValue) -> Option<(Option<SaveId>, Option<u32>)> {
    match value {
        SculptValue::GeneticPart {
            color_shift,
            layer_id,
            ..
        } => Some((*color_shift, *layer_id)),
        _ => None,
    }
}

fn blocked(plan: &mut Plan, reason: &str) {
    plan.row.blocked.get_or_insert_with(|| reason.into());
}

fn review_sculpt(
    base: Option<&SculptProjection>,
    source: &SculptProjection,
    current: &SculptProjection,
) -> Result<Vec<Plan>> {
    let ambiguous: BTreeSet<_> = source
        .ambiguous
        .iter()
        .chain(&current.ambiguous)
        .chain(base.into_iter().flat_map(|view| &view.ambiguous))
        .collect();
    let base = base.map(|view| values(&view.snapshot));
    let source_view = values(&source.snapshot);
    let current_view = values(&current.snapshot);
    let possible_replacements: BTreeSet<_> = [SculptScope::Visible, SculptScope::Genetic]
        .into_iter()
        .filter(|&scope| {
            base.as_ref().is_some_and(|base| {
                let exact_sculpt = |path: &&SculptPath| {
                    matches!(path, SculptPath::Sculpt { scope: found, .. } if *found == scope)
                        && !ambiguous.contains(path)
                };
                base.keys()
                    .filter(|path| exact_sculpt(path))
                    .any(|path| !source_view.contains_key(path) && !current_view.contains_key(path))
                    && source_view
                        .keys()
                        .filter(|path| exact_sculpt(path))
                        .any(|path| !base.contains_key(path) && !current_view.contains_key(path))
                    && current_view
                        .keys()
                        .filter(|path| exact_sculpt(path))
                        .any(|path| !base.contains_key(path) && !source_view.contains_key(path))
            })
        })
        .collect();
    let paths: BTreeSet<_> = source_view
        .keys()
        .chain(current_view.keys())
        .copied()
        .collect();
    let mut plans = Vec::new();
    for path in paths {
        if ambiguous.contains(path) {
            continue;
        }
        let old = current_view.get(path).copied();
        let new = source_view.get(path).copied();
        let ancestor = base.as_ref().map(|base| base.get(path).copied());
        let (group, label) = sculpt_label(path);
        let key = format!(
            "sculpt:{}",
            serde_json::to_string(path).map_err(|e| invalid(e.to_string()))?
        );
        if let SculptPath::Physique { .. } = path {
            if let (Some(old), Some(new)) = (physique_bits(old), physique_bits(new)) {
                let baseline = ancestor.map(|value| physique_bits(value));
                if old.len() == new.len()
                    && baseline.as_ref().is_none_or(|baseline| {
                        baseline
                            .as_ref()
                            .is_none_or(|baseline| baseline.len() == old.len())
                    })
                {
                    for (index, (&old, &new)) in old.iter().zip(&new).enumerate() {
                        let ancestor = baseline
                            .as_ref()
                            .map(|v| v.as_ref().map(|bits| bits[index]));
                        if let Some(transition) = changed(ancestor, Some(new), Some(old)) {
                            plans.push(Plan {
                                row: review_row(
                                    format!("{key}:axis:{index}"),
                                    group,
                                    format!("{label} axis {}", index + 1),
                                    transition,
                                    f32::from_bits(old).to_string(),
                                    f32::from_bits(new).to_string(),
                                ),
                                edit: Edit::Physique(path.clone(), index, new),
                            });
                        }
                    }
                    continue;
                }
            }
        }
        if let (Some((old_color, old_layer)), Some((new_color, new_layer))) =
            (old.and_then(genetic_fields), new.and_then(genetic_fields))
        {
            let ancestor_metadata = ancestor.map(|value| value.and_then(genetic_fields));
            if let Some(transition) = changed(
                ancestor_metadata.map(|v| v.and_then(|(_, layer)| layer)),
                new_layer,
                old_layer,
            ) {
                let display = |value: Option<u32>| {
                    value
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "Absent".into())
                };
                plans.push(Plan {
                    row: review_row(
                        format!("{key}:layer"),
                        group,
                        format!("{label} layer"),
                        transition,
                        display(old_layer),
                        display(new_layer),
                    ),
                    edit: Edit::GeneticLayer(path.clone(), new_layer),
                });
            }
            if let (Some(old), Some(new)) = (old_color, new_color) {
                for (channel, name) in CHANNELS.iter().enumerate() {
                    let ancestor = ancestor_metadata.map(|v| {
                        v.and_then(|(color, _)| color)
                            .map(|id| color_lane(id.0, channel))
                    });
                    let (old, new) = (color_lane(old.0, channel), color_lane(new.0, channel));
                    if let Some(transition) = changed(ancestor, Some(new), Some(old)) {
                        plans.push(Plan {
                            row: review_row(
                                format!("{key}:color:{channel}"),
                                group,
                                format!("{label} {name}"),
                                transition,
                                old.to_string(),
                                new.to_string(),
                            ),
                            edit: Edit::GeneticColor(path.clone(), channel, new),
                        });
                    }
                }
            } else if let Some(transition) = changed(
                ancestor_metadata.map(|v| v.and_then(|(color, _)| color)),
                new_color,
                old_color,
            ) {
                plans.push(Plan {
                    row: review_row(
                        format!("{key}:color"),
                        group,
                        format!("{label} color"),
                        transition,
                        old_color
                            .map(|id| part_hex(id.0))
                            .unwrap_or_else(|| "Absent".into()),
                        new_color
                            .map(|id| part_hex(id.0))
                            .unwrap_or_else(|| "Absent".into()),
                    ),
                    edit: Edit::GeneticColorLane(path.clone(), new_color),
                });
            }
            continue;
        }
        if let Some(mut transition) = changed(ancestor, new, old) {
            // Native sculpt IDs carry no slot category. A shared removal
            // followed by different additions cannot identify a replacement.
            let ambiguous_replacement = matches!(path, SculptPath::Sculpt { scope, .. }
                if transition.0 == ChangeKind::Add
                    && ancestor == Some(None)
                    && possible_replacements.contains(scope));
            transition.1 |= ambiguous_replacement;
            let mut proposed = new.cloned();
            if old.is_none()
                && (source.snapshot.target.sim_id != current.snapshot.target.sim_id
                    || source.snapshot.target.form != current.snapshot.target.form)
            {
                if let Some(SculptValue::GeneticPart { object_id, .. }) = &mut proposed {
                    *object_id = None;
                }
            }
            let mut plan = Plan {
                row: review_row(
                    key,
                    group,
                    label,
                    transition,
                    scalar_text(old),
                    scalar_text(new),
                ),
                edit: Edit::Sculpt(path.clone(), proposed),
            };
            if ambiguous_replacement {
                blocked(
                    &mut plan,
                    "Both branches replaced a shared sculpt and native IDs do not identify its preset slot",
                );
            }
            if matches!(path, SculptPath::Physique { .. }) && old.is_some() && new.is_some() {
                blocked(
                    &mut plan,
                    "Stored physique layouts differ or contain unsupported terms",
                );
            }
            if matches!(path, SculptPath::CustomTexture)
                && !matches!(current.snapshot.target.form, SaveFormSelector::Base)
            {
                blocked(&mut plan, "Custom textures are stored on the base Sim");
            }
            plans.push(plan);
        }
    }
    Ok(plans)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct BodySlot {
    body_type: u32,
    layer: Option<u32>,
}

#[derive(Clone, Copy)]
struct RowPosition {
    index: usize,
    row: NativeOutfitPart,
}

fn body_slots(rows: &[NativeOutfitPart]) -> BTreeMap<BodySlot, Vec<RowPosition>> {
    let mut slots = BTreeMap::<_, Vec<_>>::new();
    for (index, row) in rows.iter().copied().enumerate() {
        let slot = BodySlot {
            body_type: row.body_type,
            layer: row.layer_id,
        };
        slots
            .entry(slot)
            .or_default()
            .push(RowPosition { index, row });
    }
    slots
}

fn outfit_group(body_type: u32) -> &'static str {
    if (0x2d..=0x36).contains(&body_type) {
        "Tattoos"
    } else {
        "Outfits"
    }
}

fn outfit_row(
    target: &Outfit,
    slot: BodySlot,
    current: Option<RowPosition>,
    proposed: Option<RowPosition>,
    transition: (ChangeKind, bool),
    suffix: &str,
) -> ReviewRow {
    let id = format!(
        "outfit:{}:body:{}:layer:{:?}:row:{:?}:{suffix}",
        target.target.outfit_index,
        slot.body_type,
        slot.layer,
        current.or(proposed).map(|value| value.index)
    );
    let label = format!(
        "{}, body type {}{}",
        occurrence_label(target.key),
        slot.body_type,
        slot.layer
            .map(|layer| format!(", layer {layer}"))
            .unwrap_or_default()
    );
    let mut row = review_row(
        id,
        outfit_group(slot.body_type),
        label,
        transition,
        current
            .map(|value| part_hex(value.row.part_id))
            .unwrap_or_else(|| "Absent".into()),
        proposed
            .map(|value| part_hex(value.row.part_id))
            .unwrap_or_else(|| "Absent".into()),
    );
    row.current_part = current.map(|v| v.row.part_id);
    row.proposed_part = proposed.map(|v| v.row.part_id);
    row.outfit_index = Some(target.target.outfit_index);
    row.part_index = current.map(|v| v.index);
    row.body_type = Some(slot.body_type);
    row.layer_id = slot.layer;
    row
}

struct OutfitReview<'a> {
    target: &'a Outfit,
    old_rows: &'a [NativeOutfitPart],
    new_rows: &'a [NativeOutfitPart],
    same_sim: bool,
    anchors: BTreeMap<usize, usize>,
}

impl OutfitReview<'_> {
    fn insert(&self, position: RowPosition) -> (Edit, Option<&'static str>) {
        let target = self.target;
        let receiver = self.old_rows.first();
        let object_active =
            receiver.map_or(target.strict_empty_object, |row| row.object_id.is_some());
        let layer_required =
            receiver.map_or(target.strict_empty_layer, |row| row.layer_id.is_some());
        let color_active = receiver.and_then(|v| v.color_shift).is_some();
        if object_active && (!self.same_sim || position.row.object_id.is_none()) {
            return (
                Edit::Blocked,
                Some("Insertion would require an unverified recipient object ID"),
            );
        }
        if layer_required != position.row.layer_id.is_some()
            && (receiver.is_some() || layer_required)
        {
            return (
                Edit::Blocked,
                Some("Source and recipient native layer lanes do not align"),
            );
        }
        if color_active && position.row.color_shift.is_none() {
            return (
                Edit::Blocked,
                Some("Insertion needs a color value for the recipient's aligned color lane"),
            );
        }
        let previous = self
            .anchors
            .range(..position.index)
            .next_back()
            .map(|(_, target)| *target);
        let next = self
            .anchors
            .range(position.index + 1..)
            .next()
            .map(|(_, target)| *target);
        if matches!((previous, next), (Some(previous), Some(next)) if previous >= next) {
            return (
                Edit::Blocked,
                Some("Neighboring native outfit rows moved and no insertion position is certain"),
            );
        }
        let mut row = position.row;
        if !object_active {
            row.object_id = None;
        }
        if receiver.is_some() && !color_active {
            row.color_shift = None;
        }
        (
            Edit::InsertPart {
                outfit: target.target.outfit_index,
                before: next.unwrap_or(self.old_rows.len()),
                source_order: position.index,
                row,
            },
            None,
        )
    }

    fn moved(
        &self,
        slot: BodySlot,
        current: Option<RowPosition>,
        source: Option<RowPosition>,
    ) -> bool {
        let introduced_elsewhere =
            |part: RowPosition, own: &[NativeOutfitPart], other: &[NativeOutfitPart]| {
                other.iter().any(|row| {
                    row.part_id == part.row.part_id
                        && (row.body_type != slot.body_type || row.layer_id != slot.layer)
                        && !own.iter().any(|existing| {
                            (existing.part_id, existing.body_type, existing.layer_id)
                                == (row.part_id, row.body_type, row.layer_id)
                        })
                })
            };
        current.is_some_and(|part| introduced_elsewhere(part, self.old_rows, self.new_rows))
            || source.is_some_and(|part| introduced_elsewhere(part, self.new_rows, self.old_rows))
    }

    fn rows(
        &self,
        slot: BodySlot,
        ancestor: Option<Option<RowPosition>>,
        source: Option<RowPosition>,
        current: Option<RowPosition>,
        ambiguous: bool,
        plans: &mut Vec<Plan>,
    ) {
        let target = self.target;
        let outfit = target.target.outfit_index;
        if let (Some(source), Some(current)) = (source, current) {
            let ancestor_part = ancestor.map(|v| v.map(|v| v.row.part_id));
            if let Some(mut transition) = changed(
                ancestor_part,
                Some(source.row.part_id),
                Some(current.row.part_id),
            ) {
                if let Some(Some(ancestor)) = ancestor {
                    transition.1 |= current.row.part_id == ancestor.row.part_id
                        && current.row.color_shift != ancestor.row.color_shift
                        && current.row.color_shift != source.row.color_shift;
                }
                let mut plan = Plan {
                    row: outfit_row(
                        target,
                        slot,
                        Some(current),
                        Some(source),
                        transition,
                        "part",
                    ),
                    edit: Edit::Part {
                        outfit,
                        index: current.index,
                        part_id: source.row.part_id,
                    },
                };
                if ambiguous || self.moved(slot, Some(current), Some(source)) {
                    blocked(&mut plan, "Native outfit slot identity is ambiguous");
                }
                plans.push(plan);
            }
            let ancestor_color = ancestor.map(|v| v.and_then(|v| v.row.color_shift));
            match (source.row.color_shift, current.row.color_shift) {
                (Some(new), Some(old)) => {
                    for (channel, name) in CHANNELS.iter().enumerate() {
                        let base =
                            ancestor_color.map(|v| v.map(|value| color_lane(value, channel)));
                        let (new, old) = (color_lane(new, channel), color_lane(old, channel));
                        if let Some(mut transition) = changed(base, Some(new), Some(old)) {
                            if let Some(Some(ancestor)) = ancestor {
                                transition.1 |= current.row.part_id != ancestor.row.part_id
                                    && current.row.part_id != source.row.part_id;
                            }
                            let mut row = outfit_row(
                                target,
                                slot,
                                Some(current),
                                Some(source),
                                transition,
                                name,
                            );
                            row.label.push_str(&format!(" {name}"));
                            row.current = old.to_string();
                            row.proposed = new.to_string();
                            let mut plan = Plan {
                                row,
                                edit: Edit::Color {
                                    outfit,
                                    index: current.index,
                                    channel,
                                    bits: new,
                                },
                            };
                            if ambiguous {
                                blocked(&mut plan, "Native outfit slot identity is ambiguous");
                            }
                            plans.push(plan);
                        }
                    }
                }
                (new, old) => {
                    if let Some(transition) = changed(ancestor_color, new, old) {
                        let mut row = outfit_row(
                            target,
                            slot,
                            Some(current),
                            Some(source),
                            transition,
                            "color_lane",
                        );
                        row.label.push_str(" color lane");
                        row.current = old.map(part_hex).unwrap_or_else(|| "Absent".into());
                        row.proposed = new.map(part_hex).unwrap_or_else(|| "Absent".into());
                        row.blocked = Some("An individual color edit cannot change the presence of an aligned outfit lane".into());
                        plans.push(Plan {
                            row,
                            edit: Edit::Blocked,
                        });
                    }
                }
            }
        } else {
            let row_value = |position: RowPosition| position.row;
            if let Some(transition) = changed(
                ancestor.map(|v| v.map(row_value)),
                source.map(row_value),
                current.map(row_value),
            ) {
                let membership = if source.is_some() {
                    "membership-add"
                } else {
                    "membership-remove"
                };
                let mut row = outfit_row(target, slot, current, source, transition, membership);
                let edit = if ambiguous || self.moved(slot, current, source) {
                    row.blocked =
                        Some("Native outfit row membership or layer moved ambiguously".into());
                    Edit::Blocked
                } else if let Some(source) = source {
                    let (edit, error) = self.insert(source);
                    row.blocked = error.map(str::to_owned);
                    edit
                } else {
                    Edit::RemovePart {
                        outfit,
                        index: current.unwrap().index,
                    }
                };
                plans.push(Plan { row, edit });
            }
        }
    }
}

fn supported(outfit: &Outfit) -> std::result::Result<&[NativeOutfitPart], &str> {
    match &outfit.rows {
        ResultRows::Supported(rows) => Ok(rows),
        ResultRows::Unsupported(error) => Err(error),
    }
}

fn part_counts(rows: &[RowPosition]) -> BTreeMap<u64, usize> {
    let mut counts = BTreeMap::new();
    for row in rows {
        *counts.entry(row.row.part_id).or_default() += 1;
    }
    counts
}

fn ambiguous_membership(ancestor: Option<&[RowPosition]>, source: &[RowPosition]) -> bool {
    let Some(ancestor) = ancestor else {
        return true;
    };
    let before = part_counts(ancestor);
    let after = part_counts(source);
    let mut added = false;
    let mut removed = false;
    for (id, &count) in &before {
        let new = after.get(id).copied().unwrap_or(0);
        if new != count && new.max(count) > 1 {
            return true;
        }
        removed |= new < count;
    }
    for (id, &count) in &after {
        let old = before.get(id).copied().unwrap_or(0);
        if old != count && old.max(count) > 1 {
            return true;
        }
        added |= count > old;
    }
    // A distinct insertion and removal inside the same stacked slot can be
    // a replacement. The wire data cannot tell which rows correspond.
    added && removed
}

fn review_outfit(
    base: Option<&Outfit>,
    source: &Outfit,
    current: &Outfit,
    same_sim: bool,
    plans: &mut Vec<Plan>,
    warnings: &mut Vec<String>,
) {
    let read = || -> std::result::Result<_, &str> {
        Ok((
            base.map(supported).transpose()?,
            supported(source)?,
            supported(current)?,
        ))
    };
    let (base_rows, new_rows, old_rows) = match read() {
        Ok(rows) => rows,
        Err(error) => {
            warnings.push(format!(
                "{} could not be compared. {error}",
                occurrence_label(current.key)
            ));
            return;
        }
    };
    let all_base = base_rows.map(body_slots);
    let all_new = body_slots(new_rows);
    let all_old = body_slots(old_rows);
    let slots: BTreeSet<_> = all_new.keys().chain(all_old.keys()).copied().collect();
    let mut review = OutfitReview {
        target: current,
        old_rows,
        new_rows,
        same_sim,
        anchors: BTreeMap::new(),
    };
    let entry = |map: &BTreeMap<BodySlot, Vec<RowPosition>>, slot: BodySlot| {
        map.get(&slot).cloned().unwrap_or_default()
    };
    // Establish insertion anchors before producing review rows. Only exact
    // single slots or independently identifiable occurrences qualify.
    for &slot in &slots {
        let source = entry(&all_new, slot);
        let target = entry(&all_old, slot);
        let base_len = all_base
            .as_ref()
            .and_then(|v| v.get(&slot))
            .map_or(0, Vec::len);
        match (source.as_slice(), target.as_slice()) {
            ([source], [target])
                if base_len <= 1 && !review.moved(slot, Some(*target), Some(*source)) =>
            {
                review.anchors.insert(source.index, target.index);
            }
            _ => {
                for candidate in &source {
                    let id = candidate.row.part_id;
                    if source.iter().filter(|v| v.row.part_id == id).count() == 1 {
                        let matches: Vec<_> =
                            target.iter().filter(|v| v.row.part_id == id).collect();
                        if let [target] = matches.as_slice() {
                            review.anchors.insert(candidate.index, target.index);
                        }
                    }
                }
            }
        }
    }
    for slot in slots {
        let source = entry(&all_new, slot);
        let target = entry(&all_old, slot);
        let ancestor = all_base.as_ref().map(|base| entry(base, slot));
        if source
            .len()
            .max(target.len())
            .max(ancestor.as_ref().map_or(0, Vec::len))
            <= 1
        {
            review.rows(
                slot,
                ancestor.as_ref().map(|v| v.first().copied()),
                source.first().copied(),
                target.first().copied(),
                false,
                plans,
            );
            continue;
        }
        let identifiers: BTreeSet<_> = source
            .iter()
            .chain(&target)
            .map(|v| v.row.part_id)
            .collect();
        let structural_ambiguity = ambiguous_membership(ancestor.as_deref(), &source);
        for id in identifiers {
            let lookup = |rows: &[RowPosition]| {
                let mut matching = rows.iter().filter(|v| v.row.part_id == id);
                let item = matching.next().copied();
                (item, matching.next().is_some())
            };
            let (new, dup_new) = lookup(&source);
            let (old, dup_old) = lookup(&target);
            let base = ancestor.as_ref().map(|v| lookup(v));
            if dup_new || dup_old || base.is_some_and(|v| v.1) {
                warnings.push(format!(
                    "{} has indistinguishable occurrences of {} in body type {}",
                    occurrence_label(current.key),
                    part_hex(id),
                    slot.body_type
                ));
                continue;
            }
            review.rows(
                slot,
                base.map(|v| v.0),
                new,
                old,
                structural_ambiguity && (new.is_none() || old.is_none()),
                plans,
            );
        }
    }
}

fn context_mismatch(source: &Context, current: &Context) -> Option<&'static str> {
    let differs = |a: Option<u32>, b: Option<u32>| matches!((a, b), (Some(a), Some(b)) if a != b);
    if differs(source.species, current.species) {
        Some("The source and recipient have different native species")
    } else if differs(source.age, current.age) {
        Some("The source and recipient have different native ages")
    } else if differs(source.gender, current.gender) {
        Some("The source and recipient have different native genders")
    } else {
        None
    }
}

/// Without an ancestor, review a copy of the source's existing compatible fields.
/// With an ancestor, compare only source changes and detect concurrent changes
/// to each affected field. A merge requires the same native Sim and form.
pub fn review(
    base: Option<(&ProjectDraft, &Selection)>,
    source: &ProjectDraft,
    source_selection: &Selection,
    current: &ProjectDraft,
    current_selection: &Selection,
) -> Result<Review> {
    let outfit_only = source_selection.outfit_index.is_some()
        || current_selection.outfit_index.is_some()
        || base.is_some_and(|(_, selection)| selection.outfit_index.is_some());
    let ancestor = base
        .map(|(draft, selection)| load(draft, selection, outfit_only))
        .transpose()?;
    let donor = load(source, source_selection, outfit_only)?;
    let recipient = load(current, current_selection, outfit_only)?;
    let same_sim = donor.pin.sim_id == recipient.pin.sim_id;
    if let Some(ancestor) = &ancestor {
        if !same_sim
            || ancestor.pin.sim_id != recipient.pin.sim_id
            || !same_form(ancestor, &recipient)
            || !same_form(&donor, &recipient)
        {
            return Err(conflict(
                "Three-way merge requires the same native Sim and form in all three drafts",
            ));
        }
    }
    let mut warnings = donor.warnings.clone();
    warnings.extend(recipient.warnings.iter().cloned());
    if let Some(ancestor) = &ancestor {
        warnings.extend(ancestor.warnings.iter().cloned());
    }
    let mismatch = context_mismatch(&donor, &recipient);
    if let Some(reason) = mismatch {
        warnings.push(reason.into());
    }
    let mut plans = Vec::new();
    if !outfit_only {
        if let (Some(donor), Some(recipient)) = (&donor.sculpt, &recipient.sculpt) {
            let base_sculpt = ancestor
                .as_ref()
                .and_then(|context| context.sculpt.as_ref());
            if ancestor.is_none() || base_sculpt.is_some() {
                let raw = current.native_sims()?[current_selection.sim_index];
                let mut sculpt_plans = review_sculpt(base_sculpt, donor, recipient)?;
                for plan in &mut sculpt_plans {
                    if plan.row.kind == ChangeKind::Remove {
                        if let Edit::Sculpt(path, None) = &plan.edit {
                            let change = SculptChange {
                                path: path.clone(),
                                before: recipient
                                    .snapshot
                                    .fields
                                    .iter()
                                    .find(|field| &field.path == path)
                                    .map(|field| field.value.clone()),
                                after: None,
                            };
                            let patch = SculptPatch {
                                target: recipient.snapshot.target.clone(),
                                changes: vec![change],
                            };
                            if let Err(error) = preview_sync_sculpt_patch(raw, &patch) {
                                blocked(plan, &error.to_string());
                            }
                        }
                    }
                }
                plans.extend(sculpt_plans);
            }
        }
    }
    let paired =
        source_selection.outfit_index.is_some() && current_selection.outfit_index.is_some();
    let same_native_form = same_sim && same_form(&donor, &recipient);
    let mut seen_source = BTreeSet::new();
    for target in &recipient.outfits {
        let Some(source) = pair_outfit(&donor, target, paired, same_native_form) else {
            if !outfit_only || source_selection.outfit_index.is_none() {
                warnings.push(format!(
                    "{} has no matching source outfit",
                    occurrence_label(target.key)
                ));
            }
            continue;
        };
        seen_source.insert(source.target.outfit_index);
        let base_outfit = ancestor
            .as_ref()
            .and_then(|a| pair_outfit(a, target, false, true));
        let requires_lineage = same_native_form && !paired || ancestor.is_some();
        let unique_in_branches = source.unique_id_in_category && target.unique_id_in_category;
        if requires_lineage
            && (!unique_in_branches || base_outfit.is_some_and(|base| !base.unique_id_in_category))
        {
            warnings.push(format!(
                "{} has a repeated native outfit ID in this form category; its appearance was preserved",
                occurrence_label(target.key)
            ));
            continue;
        }
        if requires_lineage
            && (source.target.outfit_id != target.target.outfit_id || source.key != target.key)
        {
            warnings.push(format!(
                "{} changed native outfit identity or order",
                occurrence_label(target.key)
            ));
            continue;
        }
        if ancestor.is_some()
            && base_outfit.is_none_or(|base| base.target.outfit_id != target.target.outfit_id)
        {
            warnings.push(format!(
                "{} has no verified ancestor outfit",
                occurrence_label(target.key)
            ));
            continue;
        }
        review_outfit(
            base_outfit,
            source,
            target,
            same_native_form
                && unique_in_branches
                && source.key.category == target.key.category
                && source.target.outfit_id == target.target.outfit_id,
            &mut plans,
            &mut warnings,
        );
    }
    for outfit in &donor.outfits {
        if !seen_source.contains(&outfit.target.outfit_index) {
            warnings.push(format!(
                "{} has no matching recipient outfit",
                occurrence_label(outfit.key)
            ));
        }
    }
    let mut rows = Vec::new();
    let mut indexed = BTreeMap::new();
    for mut plan in plans {
        if let Some(reason) = mismatch {
            blocked(&mut plan, reason);
        }
        rows.push(plan.row.clone());
        if indexed.insert(plan.row.id.clone(), plan).is_some() {
            return Err(invalid(
                "Two native changes resolved to one review identity",
            ));
        }
    }
    let signature = serde_json::to_vec(&(
        &recipient.pin,
        &donor.pin,
        ancestor.as_ref().map(|a| &a.pin),
        &rows,
    ))
    .map_err(|error| invalid(error.to_string()))?;
    Ok(Review {
        revision: sha256(&signature),
        rows,
        warnings,
        target: recipient.pin,
        plans: indexed,
    })
}

type SelectedSculpts = BTreeMap<SculptPath, Option<SculptValue>>;

fn edited_sculpt<'a>(
    snapshot: &SculptSnapshot,
    changes: &'a mut SelectedSculpts,
    path: &SculptPath,
) -> Result<&'a mut SculptValue> {
    let entry = changes.entry(path.clone()).or_insert_with(|| {
        snapshot
            .fields
            .iter()
            .find(|field| &field.path == path)
            .map(|field| field.value.clone())
    });
    entry
        .as_mut()
        .ok_or_else(|| conflict("The reviewed native field is no longer present"))
}

#[derive(Clone, Debug, Default)]
struct OutfitChanges {
    replaced: BTreeMap<usize, NativeOutfitPart>,
    removed: BTreeSet<usize>,
    inserted: Vec<(usize, usize, NativeOutfitPart)>,
}

impl OutfitChanges {
    fn row(
        &mut self,
        snapshot: &[NativeOutfitPart],
        index: usize,
    ) -> Result<&mut NativeOutfitPart> {
        let original = snapshot
            .get(index)
            .copied()
            .ok_or_else(|| conflict("Reviewed outfit slot changed"))?;
        Ok(self.replaced.entry(index).or_insert(original))
    }

    fn operations(mut self, snapshot: &[NativeOutfitPart]) -> Result<Vec<OutfitPartEdit>> {
        let mut edits = Vec::new();
        for (index, part) in self.replaced {
            if self.removed.contains(&index) {
                return Err(invalid(
                    "One selection both removes and changes the same outfit row",
                ));
            }
            edits.push(OutfitPartEdit::Replace {
                index,
                expected: snapshot[index],
                part,
            });
        }
        for &index in self.removed.iter().rev() {
            edits.push(OutfitPartEdit::Remove {
                index,
                expected: snapshot[index],
            });
        }
        self.inserted
            .sort_by_key(|&(anchor, source_order, _)| (anchor, source_order));
        for (inserted, (anchor, _, part)) in self.inserted.into_iter().enumerate() {
            let before = anchor - self.removed.range(..anchor).count() + inserted;
            edits.push(OutfitPartEdit::Insert {
                index: before,
                part,
            });
        }
        Ok(edits)
    }
}

fn loaded_outfit(context: &Context, index: usize) -> Result<&Outfit> {
    context
        .outfits
        .iter()
        .find(|outfit| outfit.target.outfit_index == index)
        .ok_or_else(|| conflict("Reviewed native outfit changed"))
}

impl Review {
    /// Suitable for a group or select-all action. Conflicts require the caller
    /// to add the exact reviewed row IDs individually.
    pub fn compatible_ids(&self) -> BTreeSet<String> {
        self.plans
            .iter()
            .filter(|(_, plan)| !plan.row.conflict && plan.row.blocked.is_none())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Apply explicit selections against the exact recipient reviewed earlier.
    /// The caller resolves a conflict by individually selecting its row, or
    /// keeping the current value by leaving that row unselected.
    pub fn apply(
        &self,
        current: &mut ProjectDraft,
        expected_revision: u64,
        selected: &BTreeSet<String>,
    ) -> Result<()> {
        current.require_revision(expected_revision)?;
        if expected_revision != self.target.draft_revision {
            return Err(conflict("Recipient draft changed since appearance review"));
        }
        let selected = selected
            .iter()
            .map(|id| {
                let plan = self
                    .plans
                    .get(id)
                    .ok_or_else(|| invalid("Selected row is outside this appearance review"))?;
                if let Some(reason) = &plan.row.blocked {
                    return Err(invalid(format!("Selected row is blocked. {reason}")));
                }
                Ok(&plan.edit)
            })
            .collect::<Result<Vec<_>>>()?;
        let outfit_only = selected.iter().all(|edit| {
            matches!(
                edit,
                Edit::Part { .. }
                    | Edit::Color { .. }
                    | Edit::InsertPart { .. }
                    | Edit::RemovePart { .. }
            )
        });
        let loaded = load(current, &self.target.selection, outfit_only)?;
        if loaded.pin != self.target {
            return Err(conflict(
                "Recipient Sim, form, or source changed since appearance review",
            ));
        }
        if selected.is_empty() {
            return Ok(());
        }
        let mut live_sculpt = SelectedSculpts::new();
        let mut live_outfits = BTreeMap::<usize, OutfitChanges>::new();
        let sculpt = || {
            loaded
                .sculpt
                .as_ref()
                .map(|view| &view.snapshot)
                .ok_or_else(|| conflict("Reviewed sculpt fields are no longer available"))
        };
        let mut structural = false;
        for edit in selected {
            match edit {
                Edit::Sculpt(path, value) => {
                    live_sculpt.insert(path.clone(), value.clone());
                }
                Edit::Physique(path, index, bits) => {
                    let value = edited_sculpt(sculpt()?, &mut live_sculpt, path)?;
                    if let SculptValue::Text { value } = value {
                        *value = change_physique_axis(value, *index, *bits)?;
                    } else {
                        return Err(invalid("Reviewed physique is no longer text"));
                    }
                }
                Edit::GeneticColor(path, channel, bits) => {
                    let value = edited_sculpt(sculpt()?, &mut live_sculpt, path)?;
                    if let SculptValue::GeneticPart {
                        color_shift: Some(value),
                        ..
                    } = value
                    {
                        value.0 = set_color_lane(value.0, *channel, *bits);
                    } else {
                        return Err(conflict(
                            "Reviewed inherited color lane is no longer present",
                        ));
                    }
                }
                Edit::GeneticColorLane(path, color) => {
                    let value = edited_sculpt(sculpt()?, &mut live_sculpt, path)?;
                    if let SculptValue::GeneticPart { color_shift, .. } = value {
                        *color_shift = *color;
                    } else {
                        return Err(conflict(
                            "Reviewed inherited color field is no longer present",
                        ));
                    }
                }
                Edit::GeneticLayer(path, new_layer) => {
                    let value = edited_sculpt(sculpt()?, &mut live_sculpt, path)?;
                    if let SculptValue::GeneticPart { layer_id, .. } = value {
                        *layer_id = *new_layer;
                    } else {
                        return Err(conflict("Reviewed inherited layer is no longer present"));
                    }
                }
                Edit::Part {
                    outfit,
                    index,
                    part_id,
                } => {
                    let rows = supported(loaded_outfit(&loaded, *outfit)?).map_err(invalid)?;
                    live_outfits
                        .entry(*outfit)
                        .or_default()
                        .row(rows, *index)?
                        .part_id = *part_id;
                }
                Edit::Color {
                    outfit,
                    index,
                    channel,
                    bits,
                } => {
                    let rows = supported(loaded_outfit(&loaded, *outfit)?).map_err(invalid)?;
                    let row = live_outfits.entry(*outfit).or_default().row(rows, *index)?;
                    let value = row
                        .color_shift
                        .ok_or_else(|| conflict("Reviewed outfit color lane is absent"))?;
                    row.color_shift = Some(set_color_lane(value, *channel, *bits));
                }
                Edit::RemovePart { outfit, index } => {
                    structural = true;
                    live_outfits
                        .entry(*outfit)
                        .or_default()
                        .removed
                        .insert(*index);
                }
                Edit::InsertPart {
                    outfit,
                    before,
                    source_order,
                    row,
                } => {
                    structural = true;
                    live_outfits.entry(*outfit).or_default().inserted.push((
                        *before,
                        *source_order,
                        *row,
                    ));
                }
                Edit::Blocked => return Err(invalid("Selected review row cannot be applied")),
            }
        }

        // Stage through the existing, schema-checked typed editors. The
        // recipient still has its original bytes and history if staging fails.
        let mut staged = current.clone();
        if !live_sculpt.is_empty() {
            let snapshot = sculpt()?;
            let changes = live_sculpt
                .into_iter()
                .map(|(path, after)| {
                    let before = snapshot
                        .fields
                        .iter()
                        .find(|field| field.path == path)
                        .map(|field| field.value.clone());
                    SculptChange {
                        path,
                        before,
                        after,
                    }
                })
                .collect();
            staged.apply_sync_sculpt_patches(
                staged.revision(),
                &[SculptPatch {
                    target: snapshot.target.clone(),
                    changes,
                }],
            )?;
        }
        let sim_index = self.target.selection.sim_index;
        let outfit_edits = {
            let updated_sim_revision = sha256(staged.native_sims()?[sim_index]);
            live_outfits
                .into_iter()
                .map(|(index, changes)| {
                    let outfit = loaded_outfit(&loaded, index)?;
                    let mut target = outfit.target.clone();
                    target.expected_sim_sha256 = updated_sim_revision.clone();
                    let edits = changes.operations(supported(outfit).map_err(invalid)?)?;
                    Ok(OutfitPartEdits { target, edits })
                })
                .collect::<Result<Vec<_>>>()?
        };
        if !outfit_edits.is_empty() {
            staged.apply_outfit_part_edits(staged.revision(), &outfit_edits)?;
        }
        let bytes = staged.native_sims()?[sim_index].to_vec();
        // The whole-message gate treats the outfit row inventory as immutable.
        // Structural rows already passed the typed lane and identity checks on
        // the staged draft, so commit that exact candidate with one history entry.
        if structural {
            current.update_native_sims(BTreeMap::from([(sim_index, bytes)]), EVIDENCE)
        } else {
            let replacement = NativeSimReplacement {
                sim_index,
                sim_id: self.target.sim_id,
                expected_sim_sha256: self.target.sim_revision.clone(),
                bytes,
            };
            if outfit_edits.is_empty() {
                current.replace_verified_native_sims(expected_revision, &[replacement])
            } else {
                current.replace_native_sims_with_evidence(
                    expected_revision,
                    &[replacement],
                    EVIDENCE,
                )
            }
        }
    }
}
