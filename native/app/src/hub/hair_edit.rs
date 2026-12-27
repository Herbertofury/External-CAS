//! Stage independent hair colors through the exact native outfit owner.

use super::*;
use crate::original_appearance::{HairColorEdit, HairColorRegion, plan_independent_hair_colors};
use external_cas_tray::part_edit::OutfitEditTarget;

pub(super) fn region(path: &SculptPath) -> Option<HairColorRegion> {
    match path {
        SculptPath::OutfitColor { body_type, .. } => HairColorRegion::from_body_type(*body_type),
        _ => None,
    }
}

pub(super) fn label(path: &SculptPath) -> Option<&'static str> {
    match region(path)? {
        HairColorRegion::Head => Some("Head hair"),
        HairColorRegion::Eyebrows => Some("Eyebrows"),
        HairColorRegion::FacialHair => Some("Facial hair"),
    }
}

pub(super) fn stage(
    fields: &mut FieldView,
    doc: &Document,
    field: &SculptField,
    prop: Option<&SculptValue>,
) -> Result<(), String> {
    if fields.stamp.as_ref() != Some(&FieldView::stamp(doc)) || fields.outfit_scope != doc.outfit {
        return Err("The selected hair field changed. Review the current outfit and draft.".into());
    }
    let checked = fields
        .target
        .as_ref()
        .ok_or("The selected native hair form has no revision.")?;
    let SculptPath::OutfitColor {
        outfit_id,
        part_index,
        body_type,
    } = field.path
    else {
        return Err("Select a native hair-color field.".into());
    };
    let region = region(&field.path).ok_or("Select head hair, eyebrows or facial hair.")?;
    let (SculptValue::Id { value: previous }, Some(SculptValue::Id { value: replacement })) =
        (&field.value, prop)
    else {
        return Err("The selected hair color requires an existing packed color.".into());
    };
    let outfit_index = fields
        .outfit_ids
        .get(&outfit_id.0)
        .copied()
        .ok_or("The selected hair outfit is absent.")?;
    if fields
        .outfit_scope
        .is_some_and(|index| index != outfit_index)
    {
        return Err("The selected hair field belongs to another outfit.".into());
    }
    let part_path = SculptPath::OutfitPart {
        outfit_id,
        part_index,
        body_type,
    };
    let Some(SculptValue::Id { value: part }) = fields
        .fields
        .iter()
        .find(|entry| entry.native.path == part_path)
        .map(|entry| &entry.native.value)
    else {
        return Err("The selected hair slot has no exact native part ID.".into());
    };
    let mut members = doc
        .draft
        .appearance()
        .map_err(|error| error.to_string())?
        .into_iter();
    let appearance = members
        .nth(doc.member.index)
        .ok_or("The selected Sim is absent.")?;
    let form = doc
        .forms
        .get(doc.kind)
        .ok_or("The selected hair form is absent.")?;
    let native = match form.selector {
        SaveFormSelector::Base => &appearance.base,
        SaveFormSelector::Occult { index, occult_type } => appearance
            .occult_forms
            .get(index)
            .filter(|form| form.occult_form_index == Some(index) && form.occult_type == occult_type)
            .ok_or("The selected hair form changed.")?,
    };
    let outfit = native
        .outfits
        .get(outfit_index)
        .filter(|outfit| outfit.outfit_id == outfit_id.0)
        .ok_or("The selected hair outfit changed.")?;
    let target = OutfitEditTarget {
        sim_index: doc.member.index,
        sim_id: checked.sim_id.0,
        expected_sim_sha256: checked.sim_revision.clone(),
        form: checked.form.clone(),
        outfit_index,
        outfit_id: outfit_id.0,
        expected_outfit_sha256: outfit.native.sha256.clone(),
    };
    let patch = plan_independent_hair_colors(
        &doc.draft,
        &target,
        &[HairColorEdit {
            region,
            part_index,
            part_id: part.0,
            previous: previous.0,
            replacement: replacement.0,
        }],
    )?;
    if patch.target != *checked {
        return Err("The verified hair patch belongs to another draft form.".into());
    }
    if let Some(change) = patch.changes.into_iter().next() {
        fields.stage(change.path, change.after);
    } else {
        fields.discard_field(&field.path);
        fields.problem = None;
    }
    fields.reload_input();
    Ok(())
}

pub(super) fn review_lanes(change: &SculptChange) -> Option<String> {
    region(&change.path)?;
    let (Some(SculptValue::Id { value: before }), Some(SculptValue::Id { value: after })) =
        (&change.before, &change.after)
    else {
        return None;
    };
    let before = PackedColorShift(before.0);
    let after = PackedColorShift(after.0);
    let lanes = AXES
        .into_iter()
        .filter(|(axis, _)| before.raw_lane(*axis) != after.raw_lane(*axis))
        .map(|(axis, label)| format!("{label} {} → {}", before.value(axis), after.value(axis)))
        .collect::<Vec<_>>();
    (!lanes.is_empty()).then(|| lanes.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::{NativeMessage, sha256};
    use std::fs;

    fn unaffected(message: &NativeMessage, edited_tag: u32) -> Vec<Vec<u8>> {
        message
            .fields
            .iter()
            .filter(|field| field.number != edited_tag)
            .map(|field| message.encoded(field).unwrap().to_vec())
            .collect()
    }

    #[test]
    #[ignore = "requires the retained native QA14 standalone draft inside the project"]
    fn retained_hair_color_reaches_staged_review_and_exact_undo() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let input =
            root.join(".local/live-draft-qualification/native-capture-1544-1/accepted.casdraft");
        let source_digest = sha256(&fs::read(&input).unwrap());
        let directory = root.join(".local/hub-qualification").join(model::new_id());
        let card = source::read_source(input.clone(), None)
            .unwrap()
            .cards
            .remove(0);
        let doc = Document::open(card).unwrap();
        let mut workspace = Workspace {
            archive: Some(Archive::open(&directory).unwrap()),
            tabs: vec![doc],
            ..Workspace::default()
        };
        let original = workspace.tabs[0].draft.native_sims().unwrap()[0].to_vec();
        let before = workspace.tabs[0].draft.appearance().unwrap().remove(0).base;
        let outfit = &before.outfits[1];
        let selected = outfit
            .parts
            .iter()
            .find(|part| part.body_type == 2 && part.cas_part_id == 0xc5c1)
            .unwrap();
        let path = SculptPath::OutfitColor {
            outfit_id: SaveId(outfit.outfit_id),
            part_index: selected.part_index,
            body_type: selected.body_type,
        };
        assert!(Section::Hair.contains(&path));
        assert!(!Section::Hair.contains(&SculptPath::OutfitColor {
            outfit_id: SaveId(outfit.outfit_id),
            part_index: 0,
            body_type: 5
        }));
        workspace.tabs[0].outfit = Some(1);
        workspace.fields.load(&workspace.tabs[0]);
        workspace.fields.section = Section::Hair;
        workspace.fields.select_field(&path);
        let field = workspace
            .fields
            .fields
            .iter()
            .find(|field| field.native.path == path)
            .unwrap()
            .native
            .clone();
        let previous = selected.color_shift.unwrap();
        let desired = PackedColorShift(previous).replace_lane(Axis::Hue, 960);
        workspace.fields.input[0] = desired.value(Axis::Hue).to_string();
        let parsed = parse_value(&path, &field.value, &workspace.fields).unwrap();
        assert_eq!(
            parsed,
            SculptValue::Id {
                value: SaveId(desired.0)
            }
        );
        stage(
            &mut workspace.fields,
            &workspace.tabs[0],
            &field,
            Some(&parsed),
        )
        .unwrap();
        assert_eq!(workspace.fields.staged.len(), 1);
        assert_eq!(
            workspace.fields.staged[&path].before,
            Some(SculptValue::Id {
                value: SaveId(previous)
            })
        );
        let summary = review_lanes(&workspace.fields.staged[&path]).unwrap();
        assert!(summary.starts_with("Hue "));
        assert!(!summary.contains("Opacity"));
        assert_eq!(workspace.tabs[0].draft.native_sims().unwrap()[0], original);
        save_active_staged(&mut workspace).unwrap();
        let bytes = workspace
            .fields
            .checkpoint(&workspace.tabs[0])
            .unwrap()
            .unwrap();
        let checkpoint = FieldView::from_checkpoint(&workspace.tabs[0], &bytes).unwrap();
        assert_eq!(checkpoint.staged, workspace.fields.staged);
        apply(&mut workspace).unwrap();

        let committed = workspace.tabs[0].draft.native_sims().unwrap()[0].to_vec();
        let after = workspace.tabs[0].draft.appearance().unwrap().remove(0).base;
        assert_eq!(
            unaffected(&before.native, 21),
            unaffected(&after.native, 21)
        );
        assert_eq!(
            unaffected(&outfit.native, 12),
            unaffected(&after.outfits[1].native, 12)
        );
        assert_eq!(
            after.outfits[1].parts[selected.part_index].color_shift,
            Some(desired.0)
        );
        for (index, part) in outfit.parts.iter().enumerate() {
            if index != selected.part_index {
                assert_eq!(part.color_shift, after.outfits[1].parts[index].color_shift);
            }
        }
        workspace.fields.load(&workspace.tabs[0]);
        assert!(
            stage(
                &mut workspace.fields,
                &workspace.tabs[0],
                &field,
                Some(&parsed)
            )
            .is_err()
        );
        assert!(workspace.fields.staged.is_empty());
        change_history(&mut workspace, false).unwrap();
        assert_eq!(workspace.tabs[0].draft.native_sims().unwrap()[0], original);
        change_history(&mut workspace, true).unwrap();
        assert_eq!(workspace.tabs[0].draft.native_sims().unwrap()[0], committed);
        assert_eq!(sha256(&fs::read(input).unwrap()), source_digest);
    }
}
