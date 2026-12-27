//! A detached edit journal over an authenticated form's native OutfitList.
//! The original twelve fields remain sealed. The branch has no SimData or
//! save/Tray/Live writer, and its journal replays only through typed edits.
#[path = "verified_forms_rebase.rs"]
pub mod rebase;
use super::{
    canonical_object, digest, from_json, SourceIdentity, UniqueMap, VerifiedForm, VerifiedForms,
};
use crate::{
    draft::color::field_bytes,
    fields, invalid, number,
    part_edit::{edit_row, project_rows, NativeOutfitPart, OutfitPartEdit},
    saves::SaveId,
    sculpt_edit::{set_color_lane, PackedColorChannel},
    sha256, Result, TrayError,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub const DRAFT_SCHEMA: &str = "external-cas/sealed-appearance-draft/1";
pub const MAX_ARCHIVE_BYTES: usize = 8 * 1024 * 1024;
const MAX_BATCH: usize = 8_192;
const MAX_HISTORY_STEPS: usize = 2_048;
const MAX_RESIDENT_HISTORY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchSource {
    pub identity: SourceIdentity,
    pub export_sha256: String,
    pub seal_sha256: String,
    pub form_flag: u32,
    pub original_payload_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ColorEdit {
    Packed {
        value: SaveId,
    },
    Channel {
        channel: PackedColorChannel,
        bits: u16,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowTarget {
    pub outfit_index: usize,
    pub outfit_id: SaveId,
    pub outfit_sha256: String,
    pub part_index: usize,
    pub expected: NativeOutfitPart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowEdit {
    pub target: RowTarget,
    pub part_id: Option<SaveId>,
    pub color: Option<ColorEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AffectedRow {
    pub target: RowTarget,
    pub result: NativeOutfitPart,
}

#[derive(Clone, Debug)]
pub struct OutfitView {
    pub outfit_index: usize,
    pub outfit_id: SaveId,
    pub category: Option<u32>,
    pub category_index: usize,
    pub outfit_sha256: String,
    pub rows: Vec<RowTarget>,
    pub blocked: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OutfitPlan {
    source_revision: String,
    edits: Vec<RowEdit>,
    changed: Vec<AffectedRow>,
    outfits: Arc<[u8]>,
}

impl OutfitPlan {
    pub fn affected(&self) -> &[AffectedRow] {
        &self.changed
    }
    pub fn expected_revision(&self) -> &str {
        &self.source_revision
    }
    pub fn resulting_outfits_sha256(&self) -> String {
        sha256(&self.outfits)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    id: String,
    source: BranchSource,
    epoch: u64,
    cursor: usize,
    batches: Vec<Vec<RowEdit>>,
    head: String,
}

#[derive(Clone)]
pub struct AppearanceDraft {
    journal: Journal,
    original_typed: Arc<RawValue>,
    predecessor: Option<String>,
    /// Replay states retain exact bytes, including untouched encoded fields.
    states: Vec<Arc<[u8]>>,
}

impl VerifiedForms {
    pub fn branch_appearance(&self, flag: u32, id: &str) -> Result<AppearanceDraft> {
        let form = self
            .forms()
            .iter()
            .find(|form| form.flag == flag)
            .ok_or_else(|| invalid("Choose an existing verified appearance"))?;
        if !valid_id(id) {
            return Err(invalid("Expected a fresh lowercase 32-digit branch ID"));
        }
        let source = origin(self, form);
        let initial = Arc::<[u8]>::from(form.raw_outfits());
        let head = revision(id, &source, 0, &initial);
        Ok(AppearanceDraft {
            journal: Journal {
                schema: DRAFT_SCHEMA.into(),
                id: id.into(),
                source,
                epoch: 0,
                cursor: 0,
                batches: Vec::new(),
                head,
            },
            original_typed: Arc::from(
                RawValue::from_string(form.typed_payload().to_owned())
                    .map_err(|_| invalid("Invalid original typed appearance"))?,
            ),
            predecessor: None,
            states: vec![initial],
        })
    }

    /// Authenticate a local journal against the same independently bound seal,
    /// then replay both its applied and redo batches through the native editor.
    pub fn restore_appearance_branch(
        &self,
        archive: &[u8],
        expected_sha256: &str,
    ) -> Result<AppearanceDraft> {
        if archive.len() > MAX_ARCHIVE_BYTES
            || !digest(expected_sha256)
            || sha256(archive) != expected_sha256
        {
            return Err(invalid("The detached appearance archive digest differs"));
        }
        let journal: Journal = from_json(archive)?;
        let mut draft = self.branch_appearance(journal.source.form_flag, &journal.id)?;
        if journal.schema != DRAFT_SCHEMA
            || journal.source != draft.journal.source
            || journal.cursor > journal.batches.len()
            || journal.batches.len() > MAX_HISTORY_STEPS
            || journal.epoch < journal.batches.len() as u64
        {
            return Err(conflict(
                "The appearance archive belongs to a different seal or has an invalid history",
            ));
        }
        let mut resident = draft.raw_outfits().len();
        for batch in &journal.batches {
            let current = draft
                .states
                .last()
                .ok_or_else(|| invalid("Missing original OutfitList"))?;
            let (next, affected) = build_outfit_plan(current, batch)?;
            if affected.is_empty() {
                return Err(invalid("The appearance journal contains an empty edit"));
            }
            resident = resident.saturating_add(next.len());
            if resident > MAX_RESIDENT_HISTORY_BYTES {
                return Err(invalid(
                    "Detached appearance history exceeds its replay budget",
                ));
            }
            draft.states.push(next.into());
        }
        if journal.head
            != revision(
                &journal.id,
                &journal.source,
                journal.epoch,
                &draft.states[journal.cursor],
            )
        {
            return Err(conflict(
                "The appearance journal does not reproduce its pinned head",
            ));
        }
        draft.journal = journal;
        Ok(draft)
    }
}

impl AppearanceDraft {
    pub fn id(&self) -> &str {
        &self.journal.id
    }
    pub fn source(&self) -> &BranchSource {
        &self.journal.source
    }
    pub fn revision(&self) -> &str {
        &self.journal.head
    }
    /// The immediate predecessor of the last in-memory edit. A restored
    /// archive head has no unpublished transition.
    pub fn predecessor_revision(&self) -> Option<&str> {
        self.predecessor.as_deref()
    }
    pub fn original_typed_payload(&self) -> &str {
        self.original_typed.get()
    }
    pub fn raw_outfits(&self) -> &[u8] {
        &self.states[self.journal.cursor]
    }
    pub fn can_undo(&self) -> bool {
        self.journal.cursor > 0
    }
    pub fn can_redo(&self) -> bool {
        self.journal.cursor + 1 < self.states.len()
    }
    pub fn history_position(&self) -> (usize, usize) {
        (self.journal.cursor, self.journal.batches.len())
    }

    /// The full detached typed fields. Only OutfitList bytes may differ.
    pub fn typed_payload(&self) -> Result<String> {
        if self.raw_outfits() == self.states[0].as_ref() {
            return Ok(self.original_typed.get().to_owned());
        }
        let mut fields: UniqueMap<Box<RawValue>> = from_json(self.original_typed.get().as_bytes())?;
        let updated = format!(
            r#"{{"kind":"protobuf","value":"{}"}}"#,
            STANDARD.encode(self.raw_outfits())
        );
        fields.0.insert(
            "__outfits__".into(),
            RawValue::from_string(updated)
                .map_err(|_| invalid("Could not encode updated detached outfits"))?,
        );
        canonical_object(&fields.0)
    }

    pub fn outfits(&self) -> Result<Vec<OutfitView>> {
        let mut occurrences = BTreeMap::<_, usize>::new();
        outfit_fields(self.raw_outfits())?
            .into_iter()
            .enumerate()
            .map(|(index, outfit)| {
                let raw = outfit.bytes()?;
                let native = fields(raw)?;
                let outfit_id = outfit_id(&native)?;
                let category = number(&native, 2, 0)?
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|_| invalid("Native outfit category exceeds its range"))?;
                let counter = occurrences.entry(category).or_default();
                let category_index = *counter;
                *counter += 1;
                let outfit_sha256 = sha256(raw);
                let (rows, blocked) = match project_rows(raw) {
                    Ok(rows) => (
                        rows.into_iter()
                            .enumerate()
                            .map(|(part_index, expected)| RowTarget {
                                outfit_index: index,
                                outfit_id,
                                outfit_sha256: outfit_sha256.clone(),
                                part_index,
                                expected,
                            })
                            .collect(),
                        None,
                    ),
                    Err(error) => (Vec::new(), Some(error.to_string())),
                };
                Ok(OutfitView {
                    outfit_index: index,
                    outfit_id,
                    category,
                    category_index,
                    outfit_sha256,
                    rows,
                    blocked,
                })
            })
            .collect()
    }

    pub fn preview_outfit_edits(
        &self,
        expected_revision: &str,
        edits: &[RowEdit],
    ) -> Result<OutfitPlan> {
        self.require_revision(expected_revision)?;
        let (outfits, changed) = build_outfit_plan(self.raw_outfits(), edits)?;
        let changed_keys: BTreeSet<_> = changed
            .iter()
            .map(|row| (row.target.outfit_index, row.target.part_index))
            .collect();
        let edits = edits
            .iter()
            .filter(|edit| {
                changed_keys.contains(&(edit.target.outfit_index, edit.target.part_index))
            })
            .cloned()
            .collect();
        Ok(OutfitPlan {
            source_revision: expected_revision.into(),
            edits,
            changed,
            outfits: outfits.into(),
        })
    }

    pub fn apply_outfit_plan(&mut self, plan: OutfitPlan) -> Result<()> {
        self.require_revision(&plan.source_revision)?;
        if plan.changed.is_empty() {
            return Ok(());
        }
        if self.journal.cursor >= MAX_HISTORY_STEPS {
            return Err(invalid(
                "The detached appearance has reached its history limit",
            ));
        }
        let resident = self.states[..=self.journal.cursor]
            .iter()
            .fold(plan.outfits.len(), |bytes, state| {
                bytes.saturating_add(state.len())
            });
        if resident > MAX_RESIDENT_HISTORY_BYTES {
            return Err(invalid(
                "Detached appearance history exceeds its edit budget",
            ));
        }
        let epoch = self.next_epoch()?;
        self.states.truncate(self.journal.cursor + 1);
        self.journal.batches.truncate(self.journal.cursor);
        self.states.push(plan.outfits);
        self.journal.batches.push(plan.edits);
        self.move_head(self.journal.cursor + 1, epoch);
        Ok(())
    }

    pub fn undo(&mut self, expected_revision: &str) -> Result<()> {
        self.require_revision(expected_revision)?;
        if !self.can_undo() {
            return Err(conflict("No earlier detached appearance revision"));
        }
        self.move_head(self.journal.cursor - 1, self.next_epoch()?);
        Ok(())
    }

    pub fn redo(&mut self, expected_revision: &str) -> Result<()> {
        self.require_revision(expected_revision)?;
        if !self.can_redo() {
            return Err(conflict("No later detached appearance revision"));
        }
        self.move_head(self.journal.cursor + 1, self.next_epoch()?);
        Ok(())
    }

    pub fn archive_bytes(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.journal)
            .map_err(|_| invalid("Could not encode the detached journal"))?;
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(invalid(
                "Detached appearance journal exceeds its archive budget",
            ));
        }
        Ok(bytes)
    }

    fn require_revision(&self, expected: &str) -> Result<()> {
        if expected != self.revision() {
            return Err(conflict("The detached appearance revision changed"));
        }
        Ok(())
    }

    fn next_epoch(&self) -> Result<u64> {
        self.journal
            .epoch
            .checked_add(1)
            .ok_or_else(|| invalid("Detached appearance revision counter overflow"))
    }

    fn move_head(&mut self, cursor: usize, epoch: u64) {
        self.predecessor = Some(self.journal.head.clone());
        self.journal.cursor = cursor;
        self.journal.epoch = epoch;
        self.journal.head = revision(self.id(), self.source(), epoch, self.raw_outfits());
    }
}

fn origin(verified: &VerifiedForms, form: &VerifiedForm) -> BranchSource {
    BranchSource {
        identity: verified.identity().clone(),
        export_sha256: verified.export_sha256().into(),
        seal_sha256: verified.seal_sha256().into(),
        form_flag: form.flag,
        original_payload_sha256: form.raw_payload_sha256.clone(),
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn revision(id: &str, source: &BranchSource, epoch: u64, outfits: &[u8]) -> String {
    sha256(
        format!(
            "{DRAFT_SCHEMA}\n{id}\n{}\n{}\n{epoch}\n{}",
            source.export_sha256,
            source.form_flag,
            sha256(outfits)
        )
        .as_bytes(),
    )
}

fn conflict(message: &str) -> TrayError {
    TrayError::Conflict(message.into())
}

fn outfit_fields(raw: &[u8]) -> Result<Vec<crate::Field<'_>>> {
    Ok(fields(raw)?
        .into_iter()
        .filter(|field| field.number == 1)
        .collect())
}

fn outfit_id(fields: &[crate::Field<'_>]) -> Result<SaveId> {
    number(fields, 1, 0)?
        .map(SaveId)
        .ok_or_else(|| invalid("Missing native outfit ID"))
}

fn amended(before: NativeOutfitPart, edit: &RowEdit) -> Result<NativeOutfitPart> {
    let mut after = before;
    if let Some(id) = edit.part_id {
        if id.0 == 0 {
            return Err(invalid(
                "An outfit replacement requires a nonzero CAS part ID",
            ));
        }
        after.part_id = id.0;
    }
    if let Some(color) = edit.color {
        let old = before
            .color_shift
            .ok_or_else(|| invalid("This outfit has no aligned native color lane"))?;
        after.color_shift = Some(match color {
            ColorEdit::Packed { value } => value.0,
            ColorEdit::Channel { channel, bits } => {
                let index = match channel {
                    PackedColorChannel::Brightness => 0,
                    PackedColorChannel::Saturation => 1,
                    PackedColorChannel::Hue => 2,
                    PackedColorChannel::Opacity => 3,
                };
                set_color_lane(old, index, bits)
            }
        });
    }
    Ok(after)
}

fn build_outfit_plan(raw: &[u8], edits: &[RowEdit]) -> Result<(Vec<u8>, Vec<AffectedRow>)> {
    if edits.len() > MAX_BATCH {
        return Err(invalid("The detached outfit batch exceeds its row limit"));
    }
    let mut destinations = BTreeSet::new();
    let mut grouped = BTreeMap::<usize, Vec<_>>::new();
    for edit in edits {
        if !destinations.insert((edit.target.outfit_index, edit.target.part_index)) {
            return Err(invalid(
                "A detached outfit row may appear only once in a batch",
            ));
        }
        grouped
            .entry(edit.target.outfit_index)
            .or_default()
            .push(edit);
    }
    let mut candidate = Vec::with_capacity(raw.len());
    let mut affected = Vec::new();
    let mut index = 0;
    for field in fields(raw)? {
        if field.number != 1 {
            candidate.extend_from_slice(field.raw);
            continue;
        }
        let requested = grouped.remove(&index);
        index += 1;
        let Some(requested) = requested else {
            candidate.extend_from_slice(field.raw);
            continue;
        };
        let original = field.bytes()?;
        let id = outfit_id(&fields(original)?)?;
        let digest = sha256(original);
        let rows = project_rows(original)?;
        let mut revised = original.to_vec();
        for edit in requested {
            if edit.target.outfit_id != id
                || edit.target.outfit_sha256 != digest
                || rows.get(edit.target.part_index) != Some(&edit.target.expected)
            {
                return Err(conflict(
                    "The exact detached outfit or part occurrence changed",
                ));
            }
            let before = edit.target.expected;
            let result = amended(before, edit)?;
            if before != result {
                revised = edit_row(
                    &revised,
                    &OutfitPartEdit::Replace {
                        index: edit.target.part_index,
                        expected: before,
                        part: result,
                    },
                )?;
                affected.push(AffectedRow {
                    target: edit.target.clone(),
                    result,
                });
            }
        }
        if revised == original {
            candidate.extend_from_slice(field.raw);
        } else {
            candidate.extend(field_bytes(&field, &revised)?);
        }
    }
    if !grouped.is_empty() {
        return Err(conflict("A selected detached outfit occurrence is absent"));
    }
    Ok((candidate, affected))
}

/// Independently compare the proposed rebase bytes to the working outfit list.
/// Every unreviewed outfit and every opaque field remains byte-identical.
fn verify_rebase_bytes(before: &[u8], plan: &OutfitPlan) -> Result<()> {
    let mut affected = BTreeMap::<usize, BTreeMap<usize, &AffectedRow>>::new();
    for row in &plan.changed {
        affected
            .entry(row.target.outfit_index)
            .or_default()
            .insert(row.target.part_index, row);
    }
    let old = fields(before)?;
    let new = fields(&plan.outfits)?;
    if old.len() != new.len() {
        return Err(invalid("Rebase changed the native OutfitList field count"));
    }
    let mut outfit = 0;
    for (old, new) in old.into_iter().zip(new) {
        let requested = if old.number == 1 {
            let requested = affected.remove(&outfit);
            outfit += 1;
            requested
        } else {
            None
        };
        let Some(requested) = requested else {
            if old.raw != new.raw {
                return Err(invalid(
                    "Rebase changed an untouched outfit or opaque list field",
                ));
            }
            continue;
        };
        if old.number != new.number || old.wire != new.wire {
            return Err(invalid("Rebase changed a native outfit wrapper"));
        }
        let (before, after) = (old.bytes()?, new.bytes()?);
        verify_rebase_fields(before, after, &[5, 12])?;
        let old_fields = fields(before)?;
        let new_fields = fields(after)?;
        for tag in [5, 12] {
            match (
                crate::unique(&old_fields, tag)?,
                crate::unique(&new_fields, tag)?,
            ) {
                (Some(old), Some(new)) => verify_rebase_fields(old.bytes()?, new.bytes()?, &[1])?,
                (None, None) => {}
                _ => return Err(invalid("Rebase changed native outfit lane presence")),
            }
        }
        let old = project_rows(before)?;
        let new = project_rows(after)?;
        if old.len() != new.len() || requested.keys().any(|&index| index >= old.len()) {
            return Err(invalid("Rebase changed native outfit row occurrences"));
        }
        for (index, (before, after)) in old.iter().zip(&new).enumerate() {
            if let Some(edit) = requested.get(&index) {
                if *before != edit.target.expected || *after != edit.result {
                    return Err(invalid("Rebase output differs from the exact reviewed row"));
                }
            } else if before != after {
                return Err(invalid("Rebase changed an untouched native outfit row"));
            }
        }
    }
    if !affected.is_empty() {
        return Err(invalid("Rebase omitted a reviewed outfit occurrence"));
    }
    Ok(())
}

fn verify_rebase_fields(before: &[u8], after: &[u8], editable: &[u32]) -> Result<()> {
    let old = fields(before)?;
    let new = fields(after)?;
    if old.len() != new.len()
        || !old.iter().zip(&new).all(|(old, new)| {
            old.number == new.number
                && old.wire == new.wire
                && (old.raw == new.raw || editable.contains(&old.number))
        })
    {
        return Err(invalid("Rebase changed protected or unknown outfit fields"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draft::color::{append_blob, encode};

    #[test]
    fn detached_edit_preserves_unknown_fields_and_identical_untouched_occurrences() {
        let mut casp = vec![9];
        casp.extend_from_slice(&550_u64.to_le_bytes());
        append_blob(&mut casp, 87, b"opaque CASP wrapper");
        let mut colors = vec![8];
        colors.extend(encode(0x4000_0123_0000_0000));
        append_blob(&mut colors, 88, b"opaque color wrapper");
        let mut original = vec![8, 77, 16, 0];
        append_blob(&mut original, 5, &casp);
        append_blob(&mut original, 7, &[8, 6]);
        append_blob(&mut original, 12, &colors);
        append_blob(&mut original, 14, &[8, 42]);
        append_blob(&mut original, 15, &[8, 2]);
        append_blob(&mut original, 99, b"opaque outfit field");
        let mut list = Vec::new();
        append_blob(&mut list, 1, &original);
        append_blob(&mut list, 87, b"opaque list anchor");
        append_blob(&mut list, 1, &original);
        let before = project_rows(&original).unwrap()[0];
        let edit = RowEdit {
            target: RowTarget {
                outfit_index: 1,
                outfit_id: SaveId(77),
                outfit_sha256: sha256(&original),
                part_index: 0,
                expected: before,
            },
            part_id: Some(SaveId(1111)),
            color: Some(ColorEdit::Channel {
                channel: PackedColorChannel::Hue,
                bits: 0x0021,
            }),
        };
        let (candidate, affected) = build_outfit_plan(&list, &[edit.clone()]).unwrap();
        let old_list = fields(&list).unwrap();
        let new_list = fields(&candidate).unwrap();
        assert_eq!(old_list[0].raw, new_list[0].raw);
        assert_eq!(old_list[1].raw, new_list[1].raw);
        let untouched = |bytes: &[u8]| {
            fields(bytes)
                .unwrap()
                .into_iter()
                .filter(|field| !matches!(field.number, 5 | 12))
                .map(|field| field.raw.to_vec())
                .collect::<Vec<_>>()
        };
        assert_eq!(untouched(&original), untouched(new_list[2].value));
        for (field_tag, opaque_tag) in [(5, 87), (12, 88)] {
            let nested = fields(new_list[2].value)
                .unwrap()
                .into_iter()
                .find(|field| field.number == field_tag)
                .unwrap();
            assert!(fields(nested.value)
                .unwrap()
                .iter()
                .any(|field| field.number == opaque_tag));
        }
        assert_eq!(affected.len(), 1);
        assert_eq!(affected[0].result.object_id, before.object_id);
        assert_eq!(affected[0].result.layer_id, before.layer_id);
        assert_eq!(affected[0].result.color_shift, Some(0x4000_0021_0000_0000));
        let mut checked = OutfitPlan {
            source_revision: String::new(),
            edits: vec![edit.clone()],
            changed: affected,
            outfits: candidate.clone().into(),
        };
        verify_rebase_bytes(&list, &checked).unwrap();
        for marker in [
            b"opaque list anchor".as_slice(),
            b"opaque CASP wrapper",
            b"opaque color wrapper",
        ] {
            let mut tampered = candidate.clone();
            let offset = tampered
                .windows(marker.len())
                .rposition(|value| value == marker)
                .unwrap();
            tampered[offset] ^= 1;
            checked.outfits = tampered.into();
            assert!(verify_rebase_bytes(&list, &checked).is_err());
        }
        assert!(build_outfit_plan(&list, &[edit.clone(), edit.clone()]).is_err());
        assert!(build_outfit_plan(&candidate, &[edit]).is_err());
    }
}
