//! Three-way review against the exact sealed OutfitList shared by two branches.
use super::{
    conflict, verify_rebase_bytes, AppearanceDraft, ColorEdit, OutfitPlan, RowEdit, RowTarget,
};
use crate::{invalid, saves::SaveId, sha256, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowLocation {
    pub outfit_index: usize,
    pub part_index: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RebaseScope {
    All,
    Rows { rows: Vec<RowLocation> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebaseField {
    Part,
    Brightness,
    Saturation,
    Hue,
    Opacity,
}

impl RebaseField {
    fn channel(self) -> Option<usize> {
        match self {
            Self::Part => None,
            Self::Brightness => Some(0),
            Self::Saturation => Some(1),
            Self::Hue => Some(2),
            Self::Opacity => Some(3),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebaseKey {
    pub row: RowLocation,
    pub field: RebaseField,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RebaseValue {
    Part { id: SaveId },
    Lane { bits: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebaseChoice {
    KeepCurrent,
    ApplyIncoming,
}

#[derive(Clone, Debug, Serialize)]
pub struct RebaseRow {
    pub key: RebaseKey,
    pub outfit_id: SaveId,
    pub category: Option<u32>,
    pub category_index: usize,
    pub body_type: u32,
    pub layer_id: Option<u32>,
    pub base: RebaseValue,
    pub current: RebaseValue,
    pub incoming: RebaseValue,
    pub current_part: SaveId,
    pub incoming_part: SaveId,
    pub current_color: Option<SaveId>,
    pub incoming_color: Option<SaveId>,
    pub conflict: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct RebaseEvidence {
    pub current_branch: String,
    pub current_revision: String,
    pub current_archive_sha256: String,
    pub incoming_branch: String,
    pub incoming_revision: String,
    pub incoming_archive_sha256: String,
    pub base_outfits_sha256: String,
    pub review_sha256: String,
}

/// Pins the complete review. The recipe can only be applied to these same
/// current and incoming heads, and never modifies the incoming branch.
#[derive(Clone)]
pub struct RebaseReview {
    evidence: RebaseEvidence,
    rows: Vec<RebaseRow>,
    targets: BTreeMap<RowLocation, RowTarget>,
}

impl RebaseReview {
    pub fn evidence(&self) -> &RebaseEvidence {
        &self.evidence
    }
    pub fn rows(&self) -> &[RebaseRow] {
        &self.rows
    }

    pub fn unresolved(&self, decisions: &BTreeMap<RebaseKey, RebaseChoice>) -> usize {
        self.rows
            .iter()
            .filter(|row| row.conflict && !decisions.contains_key(&row.key))
            .count()
    }

    /// Compare the exact archive bytes reserialized by the verified journal API.
    /// The incoming head is borrowed, never advanced or rewritten.
    pub fn preview(
        &self,
        current: &AppearanceDraft,
        incoming: &AppearanceDraft,
        decisions: &BTreeMap<RebaseKey, RebaseChoice>,
    ) -> Result<OutfitPlan> {
        same_lineage(current, incoming)?;
        if current.id() != self.evidence.current_branch
            || current.revision() != self.evidence.current_revision
            || incoming.id() != self.evidence.incoming_branch
            || incoming.revision() != self.evidence.incoming_revision
            || sha256(&current.archive_bytes()?) != self.evidence.current_archive_sha256
            || sha256(&incoming.archive_bytes()?) != self.evidence.incoming_archive_sha256
        {
            return Err(conflict("The reviewed current or incoming branch changed"));
        }
        if current.can_redo() {
            return Err(conflict(
                "Return to the latest revision before merging to preserve the redo history",
            ));
        }
        if self.unresolved(decisions) != 0 {
            return Err(conflict(
                "Each rebase conflict requires a Keep current or Apply incoming choice",
            ));
        }
        let legal: BTreeSet<_> = self.rows.iter().map(|row| row.key).collect();
        if decisions.keys().any(|key| !legal.contains(key)) {
            return Err(invalid(
                "A rebase decision refers to a field outside this review",
            ));
        }
        let mut edits = BTreeMap::<_, RowEdit>::new();
        for row in &self.rows {
            if decisions.get(&row.key) != Some(&RebaseChoice::ApplyIncoming) {
                continue;
            }
            let target = &self.targets[&row.key.row];
            let edit = edits.entry(row.key.row).or_insert_with(|| RowEdit {
                target: target.clone(),
                part_id: None,
                color: None,
            });
            match row.incoming {
                RebaseValue::Part { id } => edit.part_id = Some(id),
                RebaseValue::Lane { bits } => {
                    let prior = match edit.color {
                        Some(ColorEdit::Packed { value }) => value.0,
                        _ => target
                            .expected
                            .color_shift
                            .ok_or_else(|| conflict("A reviewed color lane changed"))?,
                    };
                    let channel = row
                        .key
                        .field
                        .channel()
                        .ok_or_else(|| invalid("Invalid color review channel"))?;
                    edit.color = Some(ColorEdit::Packed {
                        value: SaveId(crate::sculpt_edit::set_color_lane(prior, channel, bits)),
                    });
                }
            }
        }
        let plan = current
            .preview_outfit_edits(current.revision(), &edits.into_values().collect::<Vec<_>>())?;
        verify_rebase_bytes(current.raw_outfits(), &plan)?;
        Ok(plan)
    }
}

fn same_lineage(current: &AppearanceDraft, incoming: &AppearanceDraft) -> Result<()> {
    if current.id() == incoming.id()
        || current.source() != incoming.source()
        || current.states[0].as_ref() != incoming.states[0].as_ref()
    {
        return Err(conflict(
            "Choose distinct branches of the same reviewed Sim, form, and sealed source",
        ));
    }
    Ok(())
}

impl AppearanceDraft {
    pub fn review_rebase(&self, incoming: &Self, scope: RebaseScope) -> Result<RebaseReview> {
        same_lineage(self, incoming)?;
        let mut base = self.clone();
        base.journal.cursor = 0;
        let base_outfits = base.outfits()?;
        let current_outfits = self.outfits()?;
        let incoming_outfits = incoming.outfits()?;
        if base_outfits.len() != current_outfits.len()
            || base_outfits.len() != incoming_outfits.len()
        {
            return Err(conflict(
                "The branches disagree on the sealed outfit inventory",
            ));
        }
        let requested = match scope {
            RebaseScope::All => None,
            RebaseScope::Rows { rows } => {
                let distinct = rows.iter().copied().collect::<BTreeSet<_>>();
                if distinct.len() != rows.len() || distinct.is_empty() {
                    return Err(invalid(
                        "Choose at least one distinct native row occurrence",
                    ));
                }
                Some(distinct)
            }
        };
        let mut matched = BTreeSet::new();
        let mut targets = BTreeMap::new();
        let mut rows = Vec::new();
        for ((base, current), incoming) in base_outfits
            .iter()
            .zip(&current_outfits)
            .zip(&incoming_outfits)
        {
            if requested.as_ref().is_some_and(|rows| {
                rows.range(
                    RowLocation {
                        outfit_index: current.outfit_index,
                        part_index: 0,
                    }..=RowLocation {
                        outfit_index: current.outfit_index,
                        part_index: usize::MAX,
                    },
                )
                .next()
                .is_none()
            }) {
                continue;
            }
            if base.outfit_id != current.outfit_id
                || base.outfit_id != incoming.outfit_id
                || base.category != current.category
                || base.category != incoming.category
                || base.category_index != current.category_index
                || base.category_index != incoming.category_index
            {
                return Err(conflict(
                    "The exact native outfit occurrence changed in one branch",
                ));
            }
            if base.outfit_sha256 == incoming.outfit_sha256 && requested.is_none() {
                continue;
            }
            if base.blocked.is_some()
                || current.blocked.is_some()
                || incoming.blocked.is_some()
                || base.rows.len() != current.rows.len()
                || base.rows.len() != incoming.rows.len()
            {
                return Err(conflict(
                    "A selected native outfit cannot be matched without changing its row structure",
                ));
            }
            for ((base_row, current_row), incoming_row) in
                base.rows.iter().zip(&current.rows).zip(&incoming.rows)
            {
                let location = RowLocation {
                    outfit_index: current.outfit_index,
                    part_index: current_row.part_index,
                };
                if let Some(requested) = &requested {
                    if !requested.contains(&location) {
                        continue;
                    }
                    matched.insert(location);
                }
                let prior = base_row.expected;
                let kept = current_row.expected;
                let next = incoming_row.expected;
                let identity = |row: crate::part_edit::NativeOutfitPart| {
                    (
                        row.body_type,
                        row.layer_id,
                        row.object_id,
                        row.color_shift.is_some(),
                    )
                };
                if identity(prior) != identity(kept) || identity(prior) != identity(next) {
                    return Err(conflict(
                        "A selected native row changes body type, layer, object or lane membership",
                    ));
                }
                let mut add = |field, base, local, incoming, coupled| {
                    if incoming == base || incoming == local {
                        return;
                    }
                    targets.insert(location, current_row.clone());
                    rows.push(RebaseRow {
                        key: RebaseKey {
                            row: location,
                            field,
                        },
                        outfit_id: current.outfit_id,
                        category: current.category,
                        category_index: current.category_index,
                        body_type: kept.body_type,
                        layer_id: kept.layer_id,
                        base,
                        current: local,
                        incoming,
                        current_part: SaveId(kept.part_id),
                        incoming_part: SaveId(next.part_id),
                        current_color: kept.color_shift.map(SaveId),
                        incoming_color: next.color_shift.map(SaveId),
                        conflict: local != base || coupled,
                    });
                };
                let part = |id| RebaseValue::Part { id: SaveId(id) };
                add(
                    RebaseField::Part,
                    part(prior.part_id),
                    part(kept.part_id),
                    part(next.part_id),
                    kept.color_shift != prior.color_shift && kept.color_shift != next.color_shift,
                );
                if let (Some(old), Some(local), Some(new)) =
                    (prior.color_shift, kept.color_shift, next.color_shift)
                {
                    for field in [
                        RebaseField::Brightness,
                        RebaseField::Saturation,
                        RebaseField::Hue,
                        RebaseField::Opacity,
                    ] {
                        let index = field.channel().expect("channel field");
                        let lane = |value| RebaseValue::Lane {
                            bits: crate::sculpt_edit::color_lane(value, index),
                        };
                        add(
                            field,
                            lane(old),
                            lane(local),
                            lane(new),
                            kept.part_id != prior.part_id && kept.part_id != next.part_id,
                        );
                    }
                }
            }
        }
        if requested.is_some_and(|requested| requested != matched) {
            return Err(conflict(
                "A selected row is absent from the reviewed outfits",
            ));
        }
        let base_sha = sha256(base.raw_outfits());
        let current_sha = sha256(&self.archive_bytes()?);
        let incoming_sha = sha256(&incoming.archive_bytes()?);
        let signature = serde_json::to_vec(&(
            "external-cas/appearance-rebase-review/1",
            self.id(),
            self.revision(),
            &current_sha,
            incoming.id(),
            incoming.revision(),
            &incoming_sha,
            &base_sha,
            &rows,
        ))
        .map_err(|error| invalid(error.to_string()))?;
        let evidence = RebaseEvidence {
            current_branch: self.id().into(),
            current_revision: self.revision().into(),
            current_archive_sha256: current_sha,
            incoming_branch: incoming.id().into(),
            incoming_revision: incoming.revision().into(),
            incoming_archive_sha256: incoming_sha,
            base_outfits_sha256: base_sha,
            review_sha256: sha256(&signature),
        };
        Ok(RebaseReview {
            evidence,
            rows,
            targets,
        })
    }

    pub fn apply_rebase(
        &mut self,
        incoming: &Self,
        review: &RebaseReview,
        decisions: &BTreeMap<RebaseKey, RebaseChoice>,
    ) -> Result<usize> {
        let plan = review.preview(self, incoming, decisions)?;
        let changed = plan.affected().len();
        if changed == 0 {
            return Err(invalid("Select at least one incoming change"));
        }
        self.apply_outfit_plan(plan)?;
        Ok(changed)
    }
}
