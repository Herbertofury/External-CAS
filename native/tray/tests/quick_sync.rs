use external_cas_tray::part_edit::{
    NativeOutfitPart, OutfitEditTarget, OutfitPartEdit, OutfitPartEdits,
};
use external_cas_tray::quick_sync::{review, ChangeKind, Selection};
use external_cas_tray::saves::{
    SaveDocument, SaveEdit, SaveFormSelector, SaveId, SaveOperation, SaveSelection, SAVE_GAME_DATA,
};
use external_cas_tray::sculpt_edit::{
    inspect_sculpt_fields, SculptChange, SculptPatch, SculptPath, SculptScope, SculptValue,
};
use external_cas_tray::{sha256, ProjectDraft, TrayError};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const SIM: SaveId = SaveId(0xcace_0000_0102_8424);
const DONOR: SaveId = SaveId(0xdec0_0000_2921_1820);
const ORIGINAL_COLOR: u64 = 0x4000_1200_0100_0020;
const TATTOO: NativeOutfitPart = NativeOutfitPart {
    part_id: 0xfabc_0109_0000_002d,
    body_type: 0x2d,
    color_shift: Some(ORIGINAL_COLOR),
    layer_id: Some(7),
    object_id: Some(777),
};
const SHOES: NativeOutfitPart = NativeOutfitPart {
    part_id: 0x1177_0000_0000_9abc,
    body_type: 8,
    color_shift: Some(0x4000_0000_0000_0000),
    layer_id: Some(0),
    object_id: Some(0),
};
const SELECT_ALL: Selection = Selection {
    sim_index: 0,
    form: SaveFormSelector::Base,
    outfit_index: None,
};
const OUTFIT_ONLY: Selection = Selection {
    sim_index: 0,
    form: SaveFormSelector::Base,
    outfit_index: Some(0),
};

fn vint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 128 {
        bytes.push(value as u8 | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

fn uint(tag: u32, value: u64) -> Vec<u8> {
    [vint(u64::from(tag) * 8), vint(value)].concat()
}

fn fixed(tag: u32, value: u64) -> Vec<u8> {
    [vint(u64::from(tag) * 8 + 1), value.to_le_bytes().to_vec()].concat()
}

fn blob(tag: u32, data: &[u8]) -> Vec<u8> {
    [
        vint(u64::from(tag) * 8 + 2),
        vint(data.len() as u64),
        data.to_vec(),
    ]
    .concat()
}

fn opaque() -> Vec<u8> {
    [
        vint(123 * 8 + 3),
        blob(78, b"future outfit and Sim metadata"),
        vint(123 * 8 + 4),
    ]
    .concat()
}

fn lane(tag: u32, values: impl Iterator<Item = u64>) -> Vec<u8> {
    let payload = values
        .map(|value| uint(1, value))
        .flatten()
        .collect::<Vec<_>>();
    blob(tag, &[payload, opaque()].concat())
}

fn outfit(id: u64, rows: &[NativeOutfitPart]) -> Vec<u8> {
    blob(
        1,
        &[
            uint(1, id),
            uint(2, 1),
            blob(
                5,
                &[
                    rows.iter()
                        .map(|row| fixed(1, row.part_id))
                        .flatten()
                        .collect(),
                    opaque(),
                ]
                .concat(),
            ),
            lane(7, rows.iter().map(|row| u64::from(row.body_type))),
            lane(12, rows.iter().filter_map(|row| row.color_shift)),
            lane(14, rows.iter().filter_map(|row| row.object_id)),
            lane(
                15,
                rows.iter().filter_map(|row| row.layer_id.map(u64::from)),
            ),
            opaque(),
        ]
        .concat(),
    )
}

fn sim(id: SaveId, tone: u64, physique: &str, outfits: &[u8]) -> Vec<u8> {
    [
        fixed(1, id.0),
        fixed(4, 23),
        blob(5, b"Fixture"),
        blob(6, b"Sim"),
        uint(7, 2),
        uint(8, 32),
        uint(10, tone),
        blob(12, physique.as_bytes()),
        blob(21, outfits),
        uint(60, 1),
        opaque(),
    ]
    .concat()
}

fn save_bytes(sims: &[&[u8]]) -> Vec<u8> {
    let data = [
        uint(1, 321),
        blob(2, &fixed(1, 23)),
        sims.iter().map(|sim| blob(6, sim)).flatten().collect(),
        opaque(),
    ]
    .concat();
    let mut bytes = vec![0; 96];
    bytes[..4].copy_from_slice(b"DBPF");
    bytes[4] = 2;
    bytes[8] = 1;
    bytes[36] = 1;
    bytes[44..48].copy_from_slice(&32_u32.to_le_bytes());
    bytes[64..68].copy_from_slice(&(96 + data.len() as u32).to_le_bytes());
    bytes.extend(&data);
    for word in [
        0,
        SAVE_GAME_DATA,
        0,
        0,
        3,
        96,
        data.len() as u32,
        data.len() as u32,
    ] {
        bytes.extend(word.to_le_bytes());
    }
    bytes
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(".local/quick-sync-qualification");
        let path = root.join(format!(
            "case-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn doc(&self, name: &str, sims: &[&[u8]]) -> SaveDocument {
        let path = self.0.join(name);
        fs::write(&path, save_bytes(sims)).unwrap();
        SaveDocument::open(path).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in [
            "base.save",
            "incoming.save",
            "current.save",
            "published.save",
        ] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn tone(draft: &ProjectDraft) -> Option<u64> {
    draft.appearance().unwrap()[0].base.skin_tone
}

fn editable_outfit(
    draft: &ProjectDraft,
    sim_index: usize,
    outfit_index: usize,
) -> OutfitEditTarget {
    let appearances = draft.appearance().unwrap();
    let sim = &appearances[sim_index];
    let outfit = &sim.base.outfits[outfit_index];
    OutfitEditTarget {
        sim_index,
        sim_id: sim.sim_id,
        expected_sim_sha256: sim.base.native.sha256.clone(),
        form: SaveFormSelector::Base,
        outfit_index,
        outfit_id: outfit.outfit_id,
        expected_outfit_sha256: outfit.native.sha256.clone(),
    }
}

fn edit_outfit(
    draft: &mut ProjectDraft,
    index: usize,
    expected: NativeOutfitPart,
    part: NativeOutfitPart,
) {
    let outfit = editable_outfit(draft, 0, 0);
    draft
        .apply_outfit_part_edits(
            draft.revision(),
            &[OutfitPartEdits {
                target: outfit,
                edits: vec![OutfitPartEdit::Replace {
                    index,
                    expected,
                    part,
                }],
            }],
        )
        .unwrap();
}

fn edit_tone(draft: &mut ProjectDraft, value: u64) {
    let appearance = draft.appearance().unwrap().remove(0);
    draft
        .apply_save_edit(
            draft.revision(),
            &SaveEdit {
                sim_id: SaveId(appearance.sim_id),
                expected_sim_revision: appearance.base.native.sha256,
                form: SaveFormSelector::Base,
                operation: SaveOperation::SetSkinTone {
                    expected_skin_tone: appearance.base.skin_tone.map(SaveId),
                    skin_tone: SaveId(value),
                },
            },
        )
        .unwrap();
}

fn edit_physique(draft: &mut ProjectDraft, value: &str) {
    let snapshot =
        inspect_sculpt_fields(draft.native_sims().unwrap()[0], SaveFormSelector::Base).unwrap();
    let path = SculptPath::Physique {
        scope: SculptScope::Visible,
    };
    let before = snapshot
        .fields
        .iter()
        .find(|field| field.path == path)
        .map(|field| field.value.clone());
    draft
        .apply_sculpt_patches(
            draft.revision(),
            &[SculptPatch {
                target: snapshot.target,
                changes: vec![SculptChange {
                    path,
                    before,
                    after: Some(SculptValue::Text {
                        value: value.into(),
                    }),
                }],
            }],
        )
        .unwrap();
}

#[test]
fn three_way_merges_disjoint_axes_and_channels_and_requires_explicit_conflicts() {
    let fixture = Fixture::new();
    let raw = sim(
        SIM,
        100,
        "1.00, 2.00 ,3,4,5,6,7,8,9,",
        &outfit(9, &[SHOES, TATTOO]),
    );
    let save = fixture.doc("base.save", &[&raw]);
    let base = save.import_draft(SaveSelection::All).unwrap();
    let mut source = base.clone();
    let mut target = base.clone();
    edit_tone(&mut source, 101);
    edit_tone(&mut target, 102);
    edit_physique(&mut source, "1.00, 2.25 ,3.5,4,5,6,7,8,9,");
    edit_physique(&mut target, "1.50, 2.75 ,3,4,5,6,7,8,9,");
    edit_outfit(
        &mut source,
        1,
        TATTOO,
        NativeOutfitPart {
            color_shift: Some(0x5000_1200_0100_0021),
            ..TATTOO
        },
    );
    edit_outfit(
        &mut target,
        1,
        TATTOO,
        NativeOutfitPart {
            color_shift: Some(0x4000_1211_0100_0030),
            object_id: Some(799),
            ..TATTOO
        },
    );
    let source_before = source.native_sims().unwrap()[0].to_vec();
    let target_before = target.native_sims().unwrap()[0].to_vec();
    let revision = target.revision();
    let review = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &target,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(review.rows.len(), 5);
    assert_eq!(review.rows.iter().filter(|row| row.conflict).count(), 3);
    assert!(review.rows.iter().all(|row| row.blocked.is_none()));
    let selected = review.compatible_ids();
    assert_eq!(selected.len(), 2);
    let mut explicit = selected.clone();
    explicit.insert(
        review
            .rows
            .iter()
            .find(|row| row.label == "Skin tone")
            .unwrap()
            .id
            .clone(),
    );
    let mut explicit_target = target.clone();
    review
        .apply(&mut explicit_target, revision, &explicit)
        .unwrap();
    assert_eq!(tone(&explicit_target), Some(101));

    review.apply(&mut target, revision, &selected).unwrap();
    assert_eq!(target.revision(), revision + 1);
    assert_eq!(tone(&target), Some(102));
    let target_appearance = target.appearance().unwrap().remove(0);
    assert_eq!(
        target_appearance.base.physique.as_deref(),
        Some("1.50, 2.75 ,3.5,4,5,6,7,8,9,")
    );
    let rows = target
        .outfit_parts(&editable_outfit(&target, 0, 0))
        .unwrap();
    assert_eq!(
        rows,
        [
            SHOES,
            NativeOutfitPart {
                object_id: Some(799),
                color_shift: Some(0x5000_1211_0100_0030),
                ..TATTOO
            }
        ]
    );
    assert!(matches!(
        review.apply(&mut target, revision + 1, &selected),
        Err(TrayError::Conflict(_))
    ));
    target.undo(revision + 1).unwrap();
    assert_eq!(target.native_sims().unwrap(), [target_before.as_slice()]);
    target.redo(revision + 2).unwrap();
    assert_eq!(
        target
            .outfit_parts(&editable_outfit(&target, 0, 0))
            .unwrap(),
        rows
    );
    assert_eq!(source.native_sims().unwrap(), [source_before.as_slice()]);
    assert_eq!(base.native_sims().unwrap(), [raw.as_slice()]);
    let mut original_target = save.import_draft(SaveSelection::All).unwrap();
    assert!(review.apply(&mut original_target, 0, &explicit).is_err());
}

#[test]
fn explicit_cross_sim_tattoo_copy_keeps_recipient_objects_and_ignores_other_outfits() {
    let fixture = Fixture::new();
    let new_tattoo = NativeOutfitPart {
        part_id: 123456,
        object_id: Some(989),
        ..TATTOO
    };
    let receiver = sim(
        SIM,
        200,
        "0,0,0,0,0,0,0,0,0",
        &[outfit(19, &[TATTOO, SHOES]), outfit(29, &[SHOES])].concat(),
    );
    let donor = sim(
        DONOR,
        400,
        "1,1,1,1,1,1,1,1,1",
        &[outfit(65, &[SHOES]), outfit(25, &[SHOES, new_tattoo])].concat(),
    );
    let receive_doc = fixture.doc("current.save", &[&receiver]);
    let donor_doc = fixture.doc("incoming.save", &[&donor]);
    let mut current = receive_doc.import_draft(SaveSelection::All).unwrap();
    let source = donor_doc.import_draft(SaveSelection::All).unwrap();
    let source_selection = Selection {
        outfit_index: Some(1),
        ..OUTFIT_ONLY.clone()
    };
    let review = review(None, &source, &source_selection, &current, &OUTFIT_ONLY).unwrap();
    assert_eq!(review.rows.len(), 1);
    let row = &review.rows[0];
    assert_eq!(
        (row.group.as_str(), row.kind, row.part_index),
        ("Tattoos", ChangeKind::Replace, Some(0))
    );
    assert_eq!(row.current_part, Some(TATTOO.part_id));
    assert_eq!(row.proposed_part, Some(new_tattoo.part_id));
    review
        .apply(&mut current, 0, &BTreeSet::from([row.id.clone()]))
        .unwrap();
    let expected = NativeOutfitPart {
        part_id: new_tattoo.part_id,
        ..TATTOO
    };
    let exact = sim(
        SIM,
        200,
        "0,0,0,0,0,0,0,0,0",
        &[outfit(19, &[expected, SHOES]), outfit(29, &[SHOES])].concat(),
    );
    assert_eq!(current.native_sims().unwrap(), [exact.as_slice()]);
    assert_eq!(source.native_sims().unwrap(), [donor.as_slice()]);
    let _ = serde_json::to_string(&review).unwrap();
}

#[test]
fn structural_three_way_preserves_other_rows_and_blocks_ambiguous_moves() {
    let fixture = Fixture::new();
    let current_tattoo = NativeOutfitPart {
        color_shift: Some(0x4000_00bb_99cc_0134),
        ..TATTOO
    };
    let inserted = NativeOutfitPart {
        layer_id: Some(9),
        part_id: 222098,
        object_id: Some(0),
        ..TATTOO
    };
    let initial = sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, SHOES]));
    let local = sim(SIM, 100, "0,0", &outfit(9, &[current_tattoo, SHOES]));
    let incoming = sim(SIM, 101, "0,0", &outfit(9, &[SHOES, inserted]));
    let base_doc = fixture.doc("base.save", &[&initial]);
    let source_doc = fixture.doc("incoming.save", &[&incoming]);
    let current_doc = fixture.doc("current.save", &[&local]);
    let base = base_doc.import_draft(SaveSelection::All).unwrap();
    let source = source_doc.import_draft(SaveSelection::All).unwrap();
    let mut current = current_doc.import_draft(SaveSelection::All).unwrap();
    let operation = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    let removal = operation
        .rows
        .iter()
        .find(|row| row.kind == ChangeKind::Remove)
        .unwrap();
    assert!(removal.conflict);
    assert!(removal.blocked.is_none());
    assert_eq!(operation.compatible_ids().len(), 2);
    operation
        .apply(&mut current, 0, &operation.compatible_ids())
        .unwrap();
    let expected = sim(
        SIM,
        101,
        "0,0",
        &outfit(9, &[current_tattoo, SHOES, inserted]),
    );
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
    assert_eq!(current.revision(), 1);
    current.undo(1).unwrap();
    assert_eq!(current.native_sims().unwrap(), [local.as_slice()]);
    current.redo(2).unwrap();
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);

    let moved = NativeOutfitPart {
        layer_id: Some(10),
        ..TATTOO
    };
    let raw = sim(SIM, 102, "0,0", &outfit(9, &[SHOES, moved]));
    let mut source = base_doc.import_draft(SaveSelection::All).unwrap();
    let target = editable_outfit(&source, 0, 0);
    source
        .apply_outfit_part_edits(
            0,
            &[OutfitPartEdits {
                target,
                edits: vec![
                    OutfitPartEdit::Remove {
                        index: 0,
                        expected: TATTOO,
                    },
                    OutfitPartEdit::Insert {
                        index: 1,
                        part: moved,
                    },
                ],
            }],
        )
        .unwrap();
    edit_tone(&mut source, 102);
    assert_eq!(source.native_sims().unwrap(), [raw.as_slice()]);
    let current = base_doc.import_draft(SaveSelection::All).unwrap();
    let move_review = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(
        move_review
            .rows
            .iter()
            .filter(|r| r.blocked.is_some())
            .count(),
        2
    );
    assert_eq!(move_review.compatible_ids().len(), 1);
}

fn append_occults(base: &[u8], selected: &[u8]) -> Vec<u8> {
    let sibling = [uint(1, 2), uint(16, 999), opaque()].concat();
    append_occult_pair(base, selected, &sibling)
}

fn append_occult_pair(base: &[u8], first: &[u8], second: &[u8]) -> Vec<u8> {
    let tracker = [
        uint(1, 6),
        uint(2, 4),
        blob(3, first),
        opaque(),
        blob(3, second),
    ]
    .concat();
    [
        base.to_vec(),
        blob(30, &[blob(17, &tracker), opaque()].concat()),
    ]
    .concat()
}

fn occult_body(tone: u64, physique: &str, outfits: &[u8]) -> Vec<u8> {
    occult_body_for(4, tone, physique, outfits)
}

fn occult_body_for(kind: u64, tone: u64, physique: &str, outfits: &[u8]) -> Vec<u8> {
    [
        uint(1, kind),
        blob(11, physique.as_bytes()),
        uint(16, tone),
        blob(21, outfits),
        opaque(),
    ]
    .concat()
}

#[test]
fn cross_form_copy_pairs_ordered_outfits_and_skips_already_equal_values() {
    let fixture = Fixture::new();
    let donor_tattoo = NativeOutfitPart {
        part_id: 5123,
        object_id: Some(307),
        ..TATTOO
    };
    let donor_outfits = [outfit(13, &[SHOES]), outfit(23, &[SHOES, donor_tattoo])].concat();
    let donor_raw = sim(DONOR, 101, "2,3,4", &donor_outfits);
    let receiver_base = sim(SIM, 300, "5,6,7", &outfit(2, &[SHOES]));
    let receiver_outfits = [outfit(333, &[SHOES, TATTOO]), outfit(334, &[SHOES, TATTOO])].concat();
    let receiver_raw = append_occults(
        &receiver_base,
        &occult_body(102, "2.0,0,4", &receiver_outfits),
    );
    let donor_doc = fixture.doc("incoming.save", &[&donor_raw]);
    let receiver_doc = fixture.doc("current.save", &[&receiver_raw]);
    let donor = donor_doc.import_draft(SaveSelection::All).unwrap();
    let mut receiver = receiver_doc.import_draft(SaveSelection::All).unwrap();
    let selection = Selection {
        form: SaveFormSelector::Occult {
            index: 0,
            occult_type: Some(4),
        },
        ..SELECT_ALL.clone()
    };
    let reviewed = review(None, &donor, &SELECT_ALL, &receiver, &selection).unwrap();
    assert_eq!(reviewed.rows.len(), 3);
    assert_eq!(
        reviewed
            .rows
            .iter()
            .filter_map(|row| row.outfit_index)
            .collect::<Vec<_>>(),
        [1]
    );
    reviewed
        .apply(&mut receiver, 0, &reviewed.compatible_ids())
        .unwrap();
    let replacement = NativeOutfitPart {
        part_id: donor_tattoo.part_id,
        ..TATTOO
    };
    let expected_outfits = [
        outfit(333, &[SHOES, TATTOO]),
        outfit(334, &[SHOES, replacement]),
    ]
    .concat();
    let expected = append_occults(
        &receiver_base,
        &occult_body(101, "2.0,3,4", &expected_outfits),
    );
    assert_eq!(receiver.native_sims().unwrap(), [expected.as_slice()]);
    let already_applied = review(None, &donor, &SELECT_ALL, &receiver, &selection).unwrap();
    assert!(already_applied.rows.is_empty());
    already_applied
        .apply(&mut receiver, 1, &BTreeSet::new())
        .unwrap();
    assert_eq!(receiver.revision(), 1);
}

#[test]
fn reordered_duplicate_outfit_ids_cannot_cross_wire_an_occult_three_way_merge() {
    let fixture = Fixture::new();
    let tattoo = |color| NativeOutfitPart {
        color_shift: Some(color),
        ..TATTOO
    };
    let outfit_set = |colors: [u64; 3]| {
        [
            outfit(333, &[tattoo(colors[0]), SHOES]),
            outfit(333, &[tattoo(colors[1]), SHOES]),
            outfit(334, &[tattoo(colors[2]), SHOES]),
        ]
        .concat()
    };
    let sim_base = sim(SIM, 5, "1,2", &outfit(55, &[SHOES]));
    let raw =
        |tone, colors| append_occults(&sim_base, &occult_body(tone, "3,4", &outfit_set(colors)));
    let initial = raw(100, [1, 2, 3]);
    let incoming = raw(101, [2, 1, 8]);
    let current_bytes = raw(100, [4, 2, 3]);
    let expected = raw(101, [4, 2, 8]);
    let draft = |filename, bytes: &[u8]| {
        fixture
            .doc(filename, &[bytes])
            .import_draft(SaveSelection::All)
            .unwrap()
    };
    let ancestor = draft("outfit-ancestor.save", &initial);
    let donor = draft("outfit-incoming.save", &incoming);
    let mut recipient = draft("outfit-current.save", &current_bytes);
    let full = Selection {
        form: SaveFormSelector::Occult {
            index: 0,
            occult_type: Some(4),
        },
        ..SELECT_ALL
    };
    let explicit = Selection {
        outfit_index: Some(0),
        ..full.clone()
    };
    let review_full = review(Some((&ancestor, &full)), &donor, &full, &recipient, &full).unwrap();
    assert_eq!(
        review_full
            .rows
            .iter()
            .filter_map(|row| row.outfit_index)
            .collect::<Vec<_>>(),
        [2],
    );
    assert_eq!(review_full.compatible_ids().len(), 2);
    assert!(
        review_full
            .warnings
            .iter()
            .any(|warning| warning.contains("repeated native outfit ID"))
    );
    let review_explicit = review(
        Some((&ancestor, &explicit)),
        &donor,
        &explicit,
        &recipient,
        &explicit,
    )
    .unwrap();
    assert!(review_explicit.rows.is_empty());
    assert!(
        review_explicit
            .warnings
            .iter()
            .any(|warning| warning.contains("repeated native outfit ID"))
    );
    // A manual two-way copy has explicit indices and does not infer lineage.
    let manual = review(None, &donor, &explicit, &recipient, &explicit).unwrap();
    assert_eq!(manual.compatible_ids().len(), 1);
    review_full
        .apply(&mut recipient, 0, &review_full.compatible_ids())
        .unwrap();
    assert_eq!(recipient.native_sims().unwrap(), [expected.as_slice()]);
}

#[test]
fn revisiting_two_occult_forms_revalidates_the_review_and_preserves_the_other_form_and_peer() {
    let fixture = Fixture::new();
    let sim_base = sim(SIM, 5, "1,2", &outfit(55, &[SHOES]));
    let raw = |first_color, second_color| {
        let part = |color| NativeOutfitPart {
            color_shift: Some(color),
            ..TATTOO
        };
        append_occult_pair(
            &sim_base,
            &occult_body(100, "3,4", &outfit(333, &[part(first_color), SHOES])),
            &occult_body_for(2, 999, "5,6", &outfit(333, &[part(second_color), SHOES])),
        )
    };
    let initial = raw(0x0001, 0x0002);
    let incoming = raw(0x0007, 0x0008);
    let concurrent = raw(0x10001, 0x20002);
    let after_first = raw(0x10007, 0x20002);
    let after_both = raw(0x10007, 0x20008);
    let peer_base = sim(DONOR, 300, "7,8", &outfit(41, &[TATTOO]));
    let peer_concurrent = sim(DONOR, 301, "7,8", &outfit(41, &[TATTOO]));
    let draft = |filename, bytes: &[u8], peer: &[u8]| {
        fixture
            .doc(filename, &[bytes, peer])
            .import_draft(SaveSelection::All)
            .unwrap()
    };
    let ancestor = draft("forms-ancestor.save", &initial, &peer_base);
    let donor = draft("forms-incoming.save", &incoming, &peer_base);
    let mut recipient = draft("forms-current.save", &concurrent, &peer_concurrent);
    let first = Selection {
        form: SaveFormSelector::Occult {
            index: 0,
            occult_type: Some(4),
        },
        ..SELECT_ALL
    };
    let second = Selection {
        form: SaveFormSelector::Occult {
            index: 1,
            occult_type: Some(2),
        },
        ..SELECT_ALL
    };
    let compared = |recipient: &ProjectDraft, selection: &Selection| {
        review(
            Some((&ancestor, selection)),
            &donor,
            selection,
            recipient,
            selection,
        )
        .unwrap()
    };
    let reviewed_first = compared(&recipient, &first);
    let stale_second = compared(&recipient, &second);
    assert_ne!(reviewed_first.revision, stale_second.revision);
    assert_eq!(reviewed_first.compatible_ids().len(), 1);
    assert_eq!(stale_second.compatible_ids().len(), 1);
    reviewed_first
        .apply(&mut recipient, 0, &reviewed_first.compatible_ids())
        .unwrap();
    assert!(
        stale_second
            .apply(&mut recipient, 1, &stale_second.compatible_ids())
            .is_err()
    );
    assert_eq!(
        recipient.native_sims().unwrap(),
        [after_first.as_slice(), peer_concurrent.as_slice()]
    );
    let reviewed_second = compared(&recipient, &second);
    reviewed_second
        .apply(&mut recipient, 1, &reviewed_second.compatible_ids())
        .unwrap();
    assert_eq!(
        recipient.native_sims().unwrap(),
        [after_both.as_slice(), peer_concurrent.as_slice()]
    );
    assert!(compared(&recipient, &first).rows.is_empty());
    recipient.undo(2).unwrap();
    assert_eq!(
        recipient.native_sims().unwrap(),
        [after_first.as_slice(), peer_concurrent.as_slice()]
    );
    recipient.redo(3).unwrap();
    assert_eq!(
        recipient.native_sims().unwrap(),
        [after_both.as_slice(), peer_concurrent.as_slice()]
    );
}

fn facial(sculpts: &[u8], protected_face: bool, body: f32) -> Vec<u8> {
    let modifier = |id, amount: f32| {
        [
            uint(1, id),
            opaque(),
            vec![0x15],
            amount.to_bits().to_le_bytes().to_vec(),
        ]
        .concat()
    };
    let mut payload = [blob(1, sculpts), opaque(), blob(3, &modifier(99, body))].concat();
    if protected_face {
        payload.extend(blob(2, &modifier(55, 0.25)));
    }
    blob(18, &payload)
}

fn with_face(tone: u64, face: &[u8]) -> Vec<u8> {
    [
        sim(SIM, tone, "0,0", &outfit(9, &[TATTOO, SHOES])),
        face.to_vec(),
    ]
    .concat()
}

#[test]
fn duplicate_presets_and_opaque_modifiers_leave_other_appearance_fields_editable() {
    let fixture = Fixture::new();
    // ID 1 occurs twice, including one retained noncanonical wire encoding.
    let base_raw = with_face(100, &facial(&[0x81, 0, 1, 42], true, 0.5));
    let incoming_raw = with_face(101, &facial(&[1], false, 0.75));
    let current_raw = with_face(100, &facial(&[0x81, 0, 1, 42, 88], true, 0.5));
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = fixture
        .doc("current.save", &[&current_raw])
        .import_draft(SaveSelection::All)
        .unwrap();

    let reviewed = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert!(reviewed
        .warnings
        .iter()
        .any(|warning| warning.contains("indistinguishable native entries")));
    assert_eq!(reviewed.compatible_ids().len(), 3);
    let protected = reviewed
        .rows
        .iter()
        .find(|row| row.blocked.is_some())
        .unwrap();
    assert_eq!(protected.kind, ChangeKind::Remove);
    assert!(protected
        .blocked
        .as_deref()
        .unwrap()
        .contains("unknown sibling"));
    assert!(reviewed
        .apply(&mut current, 0, &BTreeSet::from([protected.id.clone()]))
        .is_err());
    assert_eq!(current.native_sims().unwrap(), [current_raw.as_slice()]);

    reviewed
        .apply(&mut current, 0, &reviewed.compatible_ids())
        .unwrap();
    let expected = with_face(101, &facial(&[0x81, 0, 1, 88], true, 0.75));
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
    current.undo(1).unwrap();
    assert_eq!(current.native_sims().unwrap(), [current_raw.as_slice()]);
    current.redo(2).unwrap();
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
    let repeated = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert!(repeated.compatible_ids().is_empty());
    repeated.apply(&mut current, 3, &BTreeSet::new()).unwrap();
    assert_eq!(current.revision(), 3);
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
}

#[test]
fn concurrent_replacements_of_a_shared_preset_require_a_native_slot_identity() {
    let fixture = Fixture::new();
    let base_raw = with_face(100, &facial(&[14], true, 0.5));
    let incoming_raw = with_face(100, &facial(&[15], true, 0.75));
    let current_raw = with_face(100, &facial(&[16], true, 0.5));
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = fixture
        .doc("current.save", &[&current_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let review = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    let preset = review
        .rows
        .iter()
        .find(|row| row.group == "Presets")
        .unwrap();
    assert!(preset.conflict && preset.blocked.as_deref().unwrap().contains("preset slot"));
    assert_eq!(review.compatible_ids().len(), 1);
    review
        .apply(&mut current, 0, &review.compatible_ids())
        .unwrap();
    let expected = with_face(100, &facial(&[16], true, 0.75));
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
}

#[test]
fn stacked_tattoo_removal_is_reviewable_when_the_exact_occurrence_is_known() {
    let fixture = Fixture::new();
    let sibling = NativeOutfitPart {
        part_id: TATTOO.part_id + 1,
        object_id: Some(778),
        ..TATTOO
    };
    let local_only = NativeOutfitPart {
        part_id: TATTOO.part_id + 2,
        object_id: Some(779),
        ..TATTOO
    };
    let changed = NativeOutfitPart {
        color_shift: Some(ORIGINAL_COLOR ^ (0x000f << 16)),
        ..TATTOO
    };
    let sibling_changed = NativeOutfitPart {
        color_shift: Some(ORIGINAL_COLOR ^ (0x8100_u64 << 32)),
        ..sibling
    };
    let base_raw = sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, SHOES, sibling]));
    let incoming_raw = sim(SIM, 100, "0,0", &outfit(9, &[SHOES, sibling]));
    let current_raw = sim(
        SIM,
        100,
        "0,0",
        &outfit(9, &[changed, SHOES, sibling_changed, local_only]),
    );
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = fixture
        .doc("current.save", &[&current_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let reviewed = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(reviewed.rows.len(), 1);
    let removal = &reviewed.rows[0];
    assert_eq!(removal.kind, ChangeKind::Remove);
    assert_eq!(removal.current_part, Some(TATTOO.part_id));
    assert!(removal.conflict && removal.blocked.is_none());
    assert!(reviewed.compatible_ids().is_empty());
    reviewed
        .apply(&mut current, 0, &BTreeSet::from([removal.id.clone()]))
        .unwrap();
    let expected = sim(
        SIM,
        100,
        "0,0",
        &outfit(9, &[SHOES, sibling_changed, local_only]),
    );
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
    current.undo(1).unwrap();
    assert_eq!(current.native_sims().unwrap(), [current_raw.as_slice()]);
}

#[test]
fn unambiguous_stacked_tattoo_additions_keep_existing_occurrences_and_packed_color_channels() {
    let fixture = Fixture::new();
    let added = NativeOutfitPart {
        part_id: TATTOO.part_id + 1,
        object_id: Some(778),
        ..TATTOO
    };
    let local_only = NativeOutfitPart {
        part_id: TATTOO.part_id + 2,
        object_id: Some(779),
        ..TATTOO
    };
    let donor_ink = NativeOutfitPart {
        color_shift: Some(0x7ffe_5522_0100_0020),
        ..TATTOO
    };
    let local_ink = NativeOutfitPart {
        color_shift: Some(0x4000_1200_d581_00fe),
        ..TATTOO
    };
    let base_raw = sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, SHOES]));
    let incoming_raw = sim(SIM, 100, "0,0", &outfit(9, &[donor_ink, added, SHOES]));
    let current_raw = sim(SIM, 100, "0,0", &outfit(9, &[local_ink, SHOES, local_only]));
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = fixture
        .doc("current.save", &[&current_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let reviewed = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(reviewed.compatible_ids().len(), 3);
    assert!(reviewed
        .rows
        .iter()
        .any(|row| row.kind == ChangeKind::Add && row.proposed_part == Some(added.part_id)));
    reviewed
        .apply(&mut current, 0, &reviewed.compatible_ids())
        .unwrap();
    let merged = NativeOutfitPart {
        color_shift: Some(0x7ffe_5522_d581_00fe),
        ..TATTOO
    };
    let expected = sim(
        SIM,
        100,
        "0,0",
        &outfit(9, &[merged, added, SHOES, local_only]),
    );
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
    current.undo(1).unwrap();
    assert_eq!(current.native_sims().unwrap(), [current_raw.as_slice()]);
}

#[test]
fn replacing_a_tattoo_with_concurrent_local_coloring_needs_review_and_preserves_that_color() {
    let fixture = Fixture::new();
    let retained = NativeOutfitPart {
        layer_id: Some(8),
        object_id: Some(888),
        ..TATTOO
    };
    let donor = NativeOutfitPart {
        part_id: TATTOO.part_id + 1,
        ..TATTOO
    };
    let local = NativeOutfitPart {
        color_shift: Some(0x3333_1234_5678_00ff),
        ..TATTOO
    };
    let base_raw = sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, retained, SHOES]));
    let incoming_raw = sim(SIM, 100, "0,0", &outfit(9, &[donor, retained, SHOES]));
    let current_raw = sim(SIM, 100, "0,0", &outfit(9, &[local, retained, SHOES]));
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = fixture
        .doc("current.save", &[&current_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let reviewed = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(reviewed.rows.len(), 1);
    let replacement = &reviewed.rows[0];
    assert_eq!(replacement.kind, ChangeKind::Replace);
    assert!(replacement.conflict && replacement.blocked.is_none());
    reviewed
        .apply(&mut current, 0, &BTreeSet::from([replacement.id.clone()]))
        .unwrap();
    let expected_part = NativeOutfitPart {
        part_id: donor.part_id,
        ..local
    };
    let expected = sim(
        SIM,
        100,
        "0,0",
        &outfit(9, &[expected_part, retained, SHOES]),
    );
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
}

#[test]
fn ambiguous_replacement_of_one_stacked_occurrence_cannot_partially_remove_or_insert_it() {
    let fixture = Fixture::new();
    let second = NativeOutfitPart {
        part_id: TATTOO.part_id + 1,
        object_id: Some(778),
        ..TATTOO
    };
    let replacement = NativeOutfitPart {
        part_id: TATTOO.part_id + 2,
        object_id: Some(779),
        ..TATTOO
    };
    let base_raw = sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, SHOES, second]));
    let incoming_raw = sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, SHOES, replacement]));
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = base.clone();
    let reviewed = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(reviewed.rows.len(), 2);
    assert!(reviewed.rows.iter().all(|row| row.blocked.is_some()));
    assert!(reviewed
        .apply(
            &mut current,
            0,
            &BTreeSet::from([reviewed.rows[0].id.clone()])
        )
        .is_err());
    assert_eq!(current.native_sims().unwrap(), [base_raw.as_slice()]);
    assert!(!current.can_undo());
}

fn inherited_appearance(color: u64, object: u64, layer: u64) -> Vec<u8> {
    let part = [
        uint(1, TATTOO.part_id),
        opaque(),
        uint(2, 0x2d),
        uint(3, color),
        uint(4, object),
        uint(5, layer),
    ]
    .concat();
    let genetics = [opaque(), blob(5, &[blob(1, &part), opaque()].concat())].concat();
    [
        sim(SIM, 100, "0,0", &outfit(9, &[TATTOO, SHOES])),
        blob(28, &genetics),
    ]
    .concat()
}

#[test]
fn inherited_part_colors_merge_per_lane_without_changing_the_local_object_identity() {
    let fixture = Fixture::new();
    let base_raw = inherited_appearance(ORIGINAL_COLOR, 30, 7);
    let incoming_raw = inherited_appearance(0x7ffe_5522_0100_0020, 99, 8);
    let current_raw = inherited_appearance(0x4000_1200_d581_00fe, 38, 7);
    let base = fixture
        .doc("base.save", &[&base_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let source = fixture
        .doc("incoming.save", &[&incoming_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let mut current = fixture
        .doc("current.save", &[&current_raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let reviewed = review(
        Some((&base, &SELECT_ALL)),
        &source,
        &SELECT_ALL,
        &current,
        &SELECT_ALL,
    )
    .unwrap();
    assert_eq!(reviewed.rows.len(), 3);
    assert_eq!(reviewed.compatible_ids().len(), 3);
    reviewed
        .apply(&mut current, 0, &reviewed.compatible_ids())
        .unwrap();
    let expected = inherited_appearance(0x7ffe_5522_d581_00fe, 38, 8);
    assert_eq!(current.native_sims().unwrap(), [expected.as_slice()]);
    current.undo(1).unwrap();
    assert_eq!(current.native_sims().unwrap(), [current_raw.as_slice()]);
}

#[test]
#[ignore = "requires three inventory-hash-pinned disposable native save copies"]
fn qualify_three_copied_saves() {
    let sources = std::env::var_os("EXTERNAL_CAS_QUICK_SYNC_SOURCES").unwrap();
    let digests = std::env::var("EXTERNAL_CAS_QUICK_SYNC_SHA256").unwrap();
    let expected = digests.split(';').collect::<Vec<_>>();
    let sources = std::env::split_paths(&sources).collect::<Vec<_>>();
    assert_eq!(sources.len(), 3);
    assert_eq!(expected.len(), 3);
    let mut tattoo_cases = 0;
    for (case, (path, digest)) in sources.into_iter().zip(expected).enumerate() {
        assert_eq!(sha256(&fs::read(&path).unwrap()), digest);
        let save = SaveDocument::open(&path).unwrap();
        let mut fallback = None;
        let mut with_tattoo = None;
        let mut tones = BTreeSet::new();
        for sim in &save.summary().sims {
            let Ok(appearance) = save.appearance(sim.id) else {
                continue;
            };
            if let Some(tone) = appearance.base.skin_tone.filter(|tone| *tone != 0) {
                tones.insert(tone);
                let raw = save.native_sim(sim.id).unwrap();
                if inspect_sculpt_fields(raw, SaveFormSelector::Base).is_err() {
                    continue;
                }
                fallback.get_or_insert((sim.id, tone));
                if with_tattoo.is_none() {
                    for outfit in &appearance.base.outfits {
                        let Some(part) = outfit.parts.iter().find(|part| {
                            (0x2d..=0x36).contains(&part.body_type) && part.color_shift.is_some()
                        }) else {
                            continue;
                        };
                        let draft = save.import_draft(SaveSelection::Sim(sim.id)).unwrap();
                        let target = editable_outfit(&draft, 0, outfit.outfit_index);
                        if draft.outfit_parts(&target).is_ok() {
                            with_tattoo =
                                Some((sim.id, tone, outfit.outfit_index, part.part_index));
                            break;
                        }
                    }
                }
            }
        }
        let (sim_id, original_tone, tattoo) = match with_tattoo {
            Some((id, tone, outfit, index)) => (id, tone, Some((outfit, index))),
            None => {
                let (id, tone) =
                    fallback.expect("Copied save must contain an addressable native skin tone");
                (id, tone, None)
            }
        };
        let mut other_tones = tones.into_iter().filter(|tone| *tone != original_tone);
        let source_tone = other_tones
            .next()
            .unwrap_or_else(|| original_tone.checked_add(1).unwrap());
        let local_tone = other_tones
            .next()
            .unwrap_or_else(|| source_tone.max(original_tone).checked_add(1).unwrap());
        let base = save.import_draft(SaveSelection::Sim(sim_id)).unwrap();
        let mut source = base.clone();
        let mut current = base.clone();
        edit_tone(&mut source, source_tone);
        edit_tone(&mut current, local_tone);
        let mut expected_color = None;
        if let Some((outfit, index)) = tattoo {
            let original = base
                .outfit_parts(&editable_outfit(&base, 0, outfit))
                .unwrap()[index];
            let old_color = original.color_shift.unwrap();
            // The independent edits touch brightness and hue on the same row.
            for (branch, delta) in [(&mut source, 1_u64), (&mut current, 1_u64 << 32)] {
                let target = editable_outfit(branch, 0, outfit);
                branch
                    .apply_outfit_part_edits(
                        branch.revision(),
                        &[OutfitPartEdits {
                            target,
                            edits: vec![OutfitPartEdit::Replace {
                                index,
                                expected: original,
                                part: NativeOutfitPart {
                                    color_shift: Some(old_color ^ delta),
                                    ..original
                                },
                            }],
                        }],
                    )
                    .unwrap();
            }
            expected_color = Some((outfit, index, old_color ^ (1_u64 << 32) ^ 1));
            tattoo_cases += 1;
        }
        let before = current.native_sims().unwrap()[0].to_vec();
        let operation = review(
            Some((&base, &SELECT_ALL)),
            &source,
            &SELECT_ALL,
            &current,
            &SELECT_ALL,
        )
        .unwrap();
        let tone_row = operation
            .rows
            .iter()
            .find(|row| row.label == "Skin tone")
            .unwrap();
        assert!(tone_row.conflict && tone_row.blocked.is_none());
        let mut selected = operation.compatible_ids();
        assert_eq!(selected.len(), usize::from(tattoo.is_some()));
        selected.insert(tone_row.id.clone());
        let revision = current.revision();
        operation.apply(&mut current, revision, &selected).unwrap();
        assert_eq!(current.revision(), revision + 1);
        assert_eq!(tone(&current), Some(source_tone));
        if let Some((outfit, index, color)) = expected_color {
            let merged = current
                .outfit_parts(&editable_outfit(&current, 0, outfit))
                .unwrap()[index];
            assert_eq!(merged.color_shift, Some(color));
        }
        let fixture = Fixture::new();
        let output = fixture.0.join("published.save");
        let receipt = current.publish_save(&output, revision + 1).unwrap();
        let reread = SaveDocument::open(&output).unwrap();
        assert_eq!(receipt.changed_sims.len(), 1);
        for sim in &save.summary().sims {
            if sim.id == sim_id {
                assert_eq!(
                    reread.native_sim(sim.id).unwrap(),
                    current.native_sims().unwrap()[0]
                );
            } else {
                assert_eq!(
                    reread.native_sim(sim.id).unwrap(),
                    save.native_sim(sim.id).unwrap()
                );
            }
        }
        current.undo(revision + 1).unwrap();
        assert_eq!(current.native_sims().unwrap(), [before.as_slice()]);
        assert_eq!(sha256(&fs::read(path).unwrap()), digest);
        println!("Inventory case {} passed tone conflict, concurrent merge, independent readback, and undo; tattoo channel merge: {}",
            case + 1, tattoo.is_some());
    }
    assert!(
        tattoo_cases > 0,
        "At least one copied save must exercise the native tattoo channels"
    );
}
