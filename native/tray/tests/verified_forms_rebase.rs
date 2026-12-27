use external_cas_tray::{
    saves::{SaveDocument, SaveId},
    sha256,
    verified_forms::{
        draft::{
            rebase::{RebaseChoice, RebaseField, RebaseScope, RowLocation},
            AppearanceDraft, ColorEdit, RowEdit, RowTarget,
        },
        PinnedFormsExport, VerifiedForms,
    },
};
use serde_json::value::RawValue;
use std::{collections::BTreeMap, env, fs, path::PathBuf};

fn retained() -> (VerifiedForms, PathBuf, PathBuf, String) {
    let seal = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap());
    let path = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap());
    let pin = env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
    let save = SaveDocument::open(&path).unwrap();
    let export = PinnedFormsExport::open(&seal, &pin).unwrap();
    let sim = export.identity().sim_id;
    (export.bind(&save, sim).unwrap(), seal, path, pin)
}

fn drafts(seal: &VerifiedForms) -> (AppearanceDraft, AppearanceDraft) {
    (
        seal.branch_appearance(16, &"1".repeat(32)).unwrap(),
        seal.branch_appearance(16, &"2".repeat(32)).unwrap(),
    )
}

fn targets(draft: &AppearanceDraft) -> Vec<RowTarget> {
    draft
        .outfits()
        .unwrap()
        .into_iter()
        .flat_map(|outfit| outfit.rows)
        .collect()
}

fn location(target: &RowTarget) -> RowLocation {
    RowLocation {
        outfit_index: target.outfit_index,
        part_index: target.part_index,
    }
}

fn expected(
    draft: &AppearanceDraft,
    target: &RowTarget,
) -> external_cas_tray::part_edit::NativeOutfitPart {
    draft.outfits().unwrap()[target.outfit_index].rows[target.part_index].expected
}

fn change_color(target: &RowTarget, mask: u64) -> RowEdit {
    RowEdit {
        target: target.clone(),
        part_id: None,
        color: Some(ColorEdit::Packed {
            value: SaveId(target.expected.color_shift.unwrap() ^ mask),
        }),
    }
}

fn apply(draft: &mut AppearanceDraft, edits: &[RowEdit]) {
    let plan = draft.preview_outfit_edits(draft.revision(), edits).unwrap();
    draft.apply_outfit_plan(plan).unwrap();
}

#[test]
#[ignore = "uses the retained hash-pinned QA28 save and seven-form seal"]
fn qa28_independent_color_channels_merge_without_overwriting_the_other_branch() {
    let (seal, export_path, save_path, pin) = retained();
    let (mut current, mut incoming) = drafts(&seal);
    let original_typed = current.original_typed_payload().to_owned();
    let rows = targets(&current)
        .into_iter()
        .filter(|row| row.expected.color_shift.is_some())
        .take(4)
        .collect::<Vec<_>>();
    let [independent, conflict, take, keep] = rows.as_slice() else {
        panic!("Missing editable outfits")
    };
    apply(
        &mut current,
        &[
            change_color(independent, 0x20),
            change_color(conflict, 0x1_0000_0200),
            change_color(keep, 0x400),
        ],
    );
    apply(
        &mut incoming,
        &[
            change_color(independent, 0x40_0000_0000),
            change_color(conflict, 0x0001_0002_0000_0000),
            change_color(take, 0x0000_0000_0100_0000),
        ],
    );
    let theirs = incoming.archive_bytes().unwrap();
    let outgoing = current.raw_outfits().to_vec();
    let review = current.review_rebase(&incoming, RebaseScope::All).unwrap();
    assert_eq!(review.rows().len(), 4);
    assert_eq!(review.rows().iter().filter(|row| row.conflict).count(), 1);
    assert!(review
        .rows()
        .iter()
        .all(|row| row.key.row != location(keep)));
    assert_eq!(review.evidence().incoming_archive_sha256, sha256(&theirs));
    assert!(current
        .apply_rebase(&incoming, &review, &BTreeMap::new())
        .is_err());
    assert_eq!(current.raw_outfits(), outgoing);
    let subset = current
        .review_rebase(
            &incoming,
            RebaseScope::Rows {
                rows: vec![location(independent)],
            },
        )
        .unwrap();
    assert_eq!(subset.rows().len(), 1);
    let only = BTreeMap::from([(subset.rows()[0].key, RebaseChoice::ApplyIncoming)]);
    assert_eq!(
        subset
            .preview(&current, &incoming, &only)
            .unwrap()
            .affected()
            .len(),
        1
    );

    let decisions = review
        .rows()
        .iter()
        .map(|row| {
            (
                row.key,
                if row.conflict {
                    RebaseChoice::KeepCurrent
                } else {
                    RebaseChoice::ApplyIncoming
                },
            )
        })
        .collect();
    assert_eq!(
        current
            .apply_rebase(&incoming, &review, &decisions)
            .unwrap(),
        3
    );
    assert_eq!(
        expected(&current, independent).color_shift,
        Some(independent.expected.color_shift.unwrap() ^ 0x40_0000_0020)
    );
    assert_eq!(
        expected(&current, conflict).color_shift,
        Some(conflict.expected.color_shift.unwrap() ^ 0x0001_0001_0000_0200)
    );
    assert_eq!(
        expected(&current, keep).color_shift,
        Some(keep.expected.color_shift.unwrap() ^ 0x400)
    );
    assert_eq!(incoming.archive_bytes().unwrap(), theirs);
    let merged = current.raw_outfits().to_vec();
    let typed = |json: &str| serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(json).unwrap();
    let original = typed(&original_typed);
    let current_fields = typed(&current.typed_payload().unwrap());
    for (name, before) in original {
        if name != "__outfits__" {
            assert_eq!(before.get(), current_fields[&name].get(), "{name}");
        }
    }

    current.undo(&current.revision().to_owned()).unwrap();
    assert_eq!(current.raw_outfits(), outgoing);
    assert!(review.preview(&current, &incoming, &decisions).is_err());
    let at_undo = current.review_rebase(&incoming, RebaseScope::All).unwrap();
    assert!(at_undo.preview(&current, &incoming, &decisions).is_err());
    assert!(current.can_redo());
    current.redo(&current.revision().to_owned()).unwrap();
    assert_eq!(current.raw_outfits(), merged);
    let archive = current.archive_bytes().unwrap();
    let mut restored = seal
        .restore_appearance_branch(&archive, &sha256(&archive))
        .unwrap();
    assert_eq!(restored.raw_outfits(), merged);
    restored.undo(&restored.revision().to_owned()).unwrap();
    assert_eq!(restored.raw_outfits(), outgoing);
    assert_eq!(sha256(&fs::read(export_path).unwrap()), pin);
    assert_eq!(
        sha256(&fs::read(save_path).unwrap()),
        seal.identity().save_sha256
    );
}

#[test]
#[ignore = "uses the retained hash-pinned QA28 save and seven-form seal"]
fn qa28_replaced_part_requires_an_explicit_choice_against_a_concurrent_color() {
    let (seal, _, _, _) = retained();
    let (mut current, mut incoming) = drafts(&seal);
    let human = seal.branch_appearance(1, &"3".repeat(32)).unwrap();
    let donor = targets(&human);
    let row = targets(&current)
        .into_iter()
        .find(|row| {
            row.expected.color_shift.is_some()
                && donor.iter().any(|part| {
                    part.expected.body_type == row.expected.body_type
                        && part.expected.part_id != row.expected.part_id
                })
        })
        .unwrap();
    let part = donor
        .iter()
        .find(|part| {
            part.expected.body_type == row.expected.body_type
                && part.expected.part_id != row.expected.part_id
        })
        .unwrap()
        .expected
        .part_id;
    apply(&mut current, &[change_color(&row, 0x10)]);
    apply(
        &mut incoming,
        &[RowEdit {
            target: row.clone(),
            part_id: Some(SaveId(part)),
            color: None,
        }],
    );
    assert!(current.review_rebase(&current, RebaseScope::All).is_err());
    assert!(current.review_rebase(&human, RebaseScope::All).is_err());
    let review = current.review_rebase(&incoming, RebaseScope::All).unwrap();
    let [candidate] = review.rows() else {
        panic!("Expected one part conflict")
    };
    assert_eq!(candidate.key.field, RebaseField::Part);
    assert!(candidate.conflict);
    assert!(current
        .apply_rebase(&incoming, &review, &BTreeMap::new())
        .is_err());
    let apply_incoming = BTreeMap::from([(candidate.key, RebaseChoice::ApplyIncoming)]);
    let preview = review
        .preview(&current, &incoming, &apply_incoming)
        .unwrap();
    assert_eq!(
        preview.affected()[0].result.color_shift,
        row.expected.color_shift.map(|word| word ^ 0x10)
    );
    let moved = expected_target(&incoming, &row);
    apply(&mut incoming, &[change_color(&moved, 0x80)]);
    assert!(review
        .preview(&current, &incoming, &apply_incoming)
        .is_err());
}

fn expected_target(draft: &AppearanceDraft, row: &RowTarget) -> RowTarget {
    draft.outfits().unwrap()[row.outfit_index].rows[row.part_index].clone()
}
