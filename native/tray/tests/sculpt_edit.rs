use external_cas_tray::saves::{
    SaveDocument, SaveFormSelector, SaveId, SaveSelection, SAVE_GAME_DATA,
};
use external_cas_tray::sculpt_edit::{
    change_physique_axis, diff_sculpt_fields, inspect_sculpt_fields, plan_outfit_field_copy,
    plan_sculpt_copy, plan_sculpt_field_copies, preview_sculpt_patch, GeneticPartList,
    ModifierGroup, PackedColorChannel, SculptChange, SculptChangeKind, SculptCopyMember,
    SculptFieldCopy, SculptPatch, SculptPath, SculptScope, SculptSnapshot, SculptValue,
};
use external_cas_tray::{create_project, scan_library, sha256, ProjectDraft, TrayError};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DONOR: SaveId = SaveId(0xbcad_f123_4500_0678);
const RECEIVER: SaveId = SaveId(0x1234_8efe_edcb_fedc);
const BODY: SaveId = SaveId(0xdd00_0011_0022_0033);
const NO_AMOUNT: SaveId = SaveId(0x9876_fade);
const OVERLAY: SaveId = SaveId(0xaced_5100_1010_8888);
const NEW_OVERLAY: SaveId = SaveId(0xaced_5200_1010_9999);
const FACE_SCULPT: SaveId = SaveId(3);
const DONOR_COLOR: SaveId = SaveId(0xffaa_08f0_0006_7854);
const GENETIC_PART: SaveId = SaveId(0x7600_1200_b900_0300);
const OCCULT: SaveFormSelector = SaveFormSelector::Occult {
    index: 0,
    occult_type: Some(4),
};
const TRAY_METADATA: &str = "0x00000000!0x000000000000004d.trayitem";
const TRAY_HOUSEHOLD: &str = "0x00000000!0x000000000000004d.householdbinary";
const TRAY_PORTRAIT: &str = "0x00000013!0x0000000000000384.sgi";

fn vint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 128 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

fn uint(tag: u32, value: u64) -> Vec<u8> {
    [vint(u64::from(tag) * 8), vint(value)].concat()
}

fn fixed64(tag: u32, value: u64) -> Vec<u8> {
    [vint(u64::from(tag) * 8 + 1), value.to_le_bytes().to_vec()].concat()
}

fn float(tag: u32, value: f32) -> Vec<u8> {
    [
        vint(u64::from(tag) * 8 + 5),
        value.to_bits().to_le_bytes().to_vec(),
    ]
    .concat()
}

fn blob(tag: u32, value: &[u8]) -> Vec<u8> {
    [
        vint(u64::from(tag) * 8 + 2),
        vint(value.len() as u64),
        value.to_vec(),
    ]
    .concat()
}

fn opaque() -> Vec<u8> {
    [
        vint(123 * 8 + 3),
        blob(2, b"future data"),
        vint(123 * 8 + 4),
    ]
    .concat()
}

fn facial(amount: f32, packed_sculpt: bool, extra: &[u8]) -> Vec<u8> {
    let mut sculpts = vec![0x82, 0, 0xac, 2]; // native nonminimal 2, followed by 300
    if packed_sculpt {
        sculpts.push(FACE_SCULPT.0 as u8);
    }
    let modifier = [uint(1, BODY.0), opaque(), float(2, amount)].concat();
    [
        blob(1, &sculpts),
        opaque(),
        uint(1, 789),
        blob(3, &modifier),
        blob(5, &uint(1, NO_AMOUNT.0)),
        extra.to_vec(),
    ]
    .concat()
}

fn genetics(color: u64, extra: &[u8]) -> Vec<u8> {
    genetics_with(color, 15, 210, extra)
}

fn genetics_with(color: u64, owner: u64, layer: u64, extra: &[u8]) -> Vec<u8> {
    let part = [
        uint(1, GENETIC_PART.0),
        opaque(),
        uint(2, 29),
        uint(3, color),
        uint(4, owner),
        uint(5, layer),
    ]
    .concat();
    [
        blob(1, &facial(0.0625, true, &[])),
        blob(2, b"0,0,0,0,0,0,0,0,0"),
        blob(5, &[opaque(), blob(1, &part)].concat()),
        blob(6, extra),
        opaque(),
    ]
    .concat()
}

fn outfit(id: u64, part: SaveId, color: u64) -> Vec<u8> {
    let ids = [fixed64(1, 42), opaque(), blob(1, &part.0.to_le_bytes())].concat();
    let bodies = blob(1, &[5, 29]);
    let colors = [opaque(), blob(1, &[vec![0x9c, 0], vint(color)].concat())].concat();
    let layer_ids = [uint(1, 7), opaque(), blob(1, &vint(15))].concat();
    blob(
        1,
        &[
            uint(1, id),
            uint(2, 1),
            blob(5, &ids),
            blob(7, &bodies),
            opaque(),
            blob(12, &colors),
            blob(15, &layer_ids),
        ]
        .concat(),
    )
}

fn occult(amount: f32, packed_sculpt: bool) -> Vec<u8> {
    [
        uint(1, 4),
        blob(11, b"0,0,0.1,0,0,0,0,0,0,"),
        blob(12, &facial(amount, packed_sculpt, &[])),
        uint(16, 120),
        blob(17, &genetics(42, &[])),
        blob(21, &outfit(12, OVERLAY, 133)),
        float(22, 0.3),
        opaque(),
    ]
    .concat()
}

fn sim(
    id: SaveId,
    amount: f32,
    occult_form: &[u8],
    base_outfit: &[u8],
    facial_extra: &[u8],
) -> Vec<u8> {
    let inactive_form = [uint(1, 1), blob(17, &genetics(763, &[])), opaque()].concat();
    let tracker = [
        uint(1, 5),
        uint(2, 4),
        blob(3, occult_form),
        opaque(),
        blob(3, &inactive_form),
    ]
    .concat();
    [
        fixed64(1, id.0),
        fixed64(4, 9),
        blob(5, b"Fixture"),
        blob(6, b"Sim"),
        uint(10, 300),
        blob(12, b"0.20, -0.0 ,0,0,0,0,0,0,0,"),
        blob(18, &facial(amount, true, facial_extra)),
        blob(21, base_outfit),
        blob(28, &genetics(42, &[])),
        blob(30, &[blob(17, &tracker), opaque()].concat()),
        uint(62, 789),
        float(67, -0.0),
        opaque(),
    ]
    .concat()
}

fn save_bytes(sims: &[&[u8]]) -> Vec<u8> {
    let mut data = [uint(1, 321), blob(2, &fixed64(1, 23))].concat();
    for sim in sims {
        data.extend(blob(6, sim));
        data.extend(opaque());
    }
    let mut bytes = vec![0; 96];
    bytes[..4].copy_from_slice(b"DBPF");
    bytes[4] = 2;
    bytes[8] = 1;
    bytes[36] = 1;
    bytes[44..48].copy_from_slice(&32_u32.to_le_bytes());
    bytes[64..68].copy_from_slice(&(96_u32 + data.len() as u32).to_le_bytes());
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
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(".local/sculpt-qualification")
            .join(format!(
                "case-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn save(&self, name: &str, sims: &[&[u8]]) -> SaveDocument {
        let source = self.file(name);
        fs::write(&source, save_bytes(sims)).unwrap();
        SaveDocument::open(source).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in ["input.save", "output.save"] {
            let _ = fs::remove_file(self.file(name));
        }
        for directory in ["source", "project", "edited"] {
            let directory = self.file(directory);
            for name in [TRAY_METADATA, TRAY_HOUSEHOLD, TRAY_PORTRAIT] {
                let _ = fs::remove_file(directory.join(name));
                let _ = fs::remove_file(directory.join("native").join(name));
            }
            let _ = fs::remove_file(directory.join("ExternalCasProject.json"));
            let _ = fs::remove_dir(directory.join("native"));
            let _ = fs::remove_dir(directory);
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn body() -> SculptPath {
    SculptPath::Modifier {
        scope: SculptScope::Visible,
        group: ModifierGroup::Body,
        key: BODY,
    }
}

fn value(snapshot: &SculptSnapshot, path: &SculptPath) -> Option<SculptValue> {
    snapshot
        .fields
        .iter()
        .find(|candidate| &candidate.path == path)
        .map(|candidate| candidate.value.clone())
}

fn patch(snapshot: &SculptSnapshot, changes: &[(SculptPath, Option<SculptValue>)]) -> SculptPatch {
    SculptPatch {
        target: snapshot.target.clone(),
        changes: changes
            .iter()
            .map(|(path, after)| SculptChange {
                path: path.clone(),
                before: value(snapshot, path),
                after: after.clone(),
            })
            .collect(),
    }
}

fn pair(source: SculptPath, target: SculptPath, member: SculptCopyMember) -> SculptFieldCopy {
    SculptFieldCopy {
        source,
        target,
        member,
    }
}

#[test]
fn explicit_members_merge_into_one_cross_occult_patch_and_leave_unselected_wire_exact() {
    use PackedColorChannel::{Hue, Saturation};
    use SculptCopyMember::{ColorChannel, GeneticLayer, PhysiqueAxis, Whole};

    let fixture = Fixture::new();
    let donor_raw = sim(
        DONOR,
        0.75,
        &occult(0.25, true),
        &outfit(44, NEW_OVERLAY, DONOR_COLOR.0),
        &[],
    );
    let donor_raw = replace_exact(
        &donor_raw,
        &blob(12, b"0.20, -0.0 ,0,0,0,0,0,0,0,"),
        &blob(12, b"0.20, -0.0 ,0.625,0,0,0,0,0,0,"),
    );
    let donor_raw = replace_exact(
        &donor_raw,
        &blob(28, &genetics(42, &[])),
        &blob(28, &genetics_with(DONOR_COLOR.0, 777, 333, &[])),
    );
    let old_form = occult(-0.25, false);
    let recipient_raw = sim(RECEIVER, 0.5, &old_form, &outfit(7, OVERLAY, 55), &[]);
    let save = fixture.save("input.save", &[&donor_raw, &recipient_raw]);
    let mut draft = save.import_draft(SaveSelection::All).unwrap();
    let donor = inspect_sculpt_fields(&donor_raw, SaveFormSelector::Base).unwrap();
    let recipient = inspect_sculpt_fields(&recipient_raw, OCCULT).unwrap();
    let whole_identity = |path: SculptPath, member| pair(path.clone(), path, member);
    let source_part = SculptPath::OutfitPart {
        outfit_id: SaveId(44),
        part_index: 1,
        body_type: 29,
    };
    let target_part = SculptPath::OutfitPart {
        outfit_id: SaveId(12),
        part_index: 1,
        body_type: 29,
    };
    let source_color = SculptPath::OutfitColor {
        outfit_id: SaveId(44),
        part_index: 1,
        body_type: 29,
    };
    let target_color = SculptPath::OutfitColor {
        outfit_id: SaveId(12),
        part_index: 1,
        body_type: 29,
    };
    let genetic = SculptPath::GeneticPart {
        list: GeneticPartList::Inherited,
        body_type: 29,
        part_id: GENETIC_PART,
    };
    let selection = [
        pair(source_part, target_part, Whole),
        pair(
            source_color.clone(),
            target_color.clone(),
            ColorChannel { channel: Hue },
        ),
        pair(
            source_color.clone(),
            target_color.clone(),
            ColorChannel {
                channel: Saturation,
            },
        ),
        whole_identity(genetic.clone(), ColorChannel { channel: Hue }),
        whole_identity(genetic.clone(), GeneticLayer),
        whole_identity(
            SculptPath::Physique {
                scope: SculptScope::Visible,
            },
            PhysiqueAxis { index: 2 },
        ),
        whole_identity(body(), Whole),
        whole_identity(
            SculptPath::Sculpt {
                scope: SculptScope::Visible,
                id: FACE_SCULPT,
            },
            Whole,
        ),
    ];
    let json = serde_json::to_string(&selection).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<SculptFieldCopy>>(&json).unwrap(),
        selection
    );
    let planned = plan_sculpt_field_copies(&donor, &recipient, &selection).unwrap();
    assert_eq!(planned.changes.len(), 6);
    assert!(plan_sculpt_field_copies(
        &donor,
        &recipient,
        &[
            selection[1].clone(),
            pair(source_color.clone(), target_color.clone(), Whole),
        ]
    )
    .is_err());
    assert!(plan_sculpt_field_copies(
        &donor,
        &recipient,
        &[
            selection[3].clone(),
            whole_identity(genetic.clone(), SculptCopyMember::GeneticColor),
        ]
    )
    .is_err());
    assert!(plan_sculpt_field_copies(
        &donor,
        &recipient,
        &[pair(
            source_color,
            SculptPath::OutfitColor {
                outfit_id: SaveId(12),
                part_index: 0,
                body_type: 5
            },
            ColorChannel { channel: Hue }
        ),]
    )
    .is_err());
    assert!(plan_sculpt_field_copies(
        &donor,
        &recipient,
        &[whole_identity(
            SculptPath::Sculpt {
                scope: SculptScope::Visible,
                id: SaveId(12345678)
            },
            Whole,
        )]
    )
    .is_err());

    draft
        .apply_sculpt_patches(0, std::slice::from_ref(&planned))
        .unwrap();
    let expected_color = (DONOR_COLOR.0 & 0x0000_ffff_ffff_0000) | 133;
    let expected_genetic = (DONOR_COLOR.0 & 0x0000_ffff_0000_0000) | 42;
    let new_form = replace_exact(
        &old_form,
        &blob(21, &outfit(12, OVERLAY, 133)),
        &blob(21, &outfit(12, NEW_OVERLAY, expected_color)),
    );
    let new_form = replace_exact(
        &new_form,
        &blob(17, &genetics(42, &[])),
        &blob(17, &genetics_with(expected_genetic, 15, 333, &[])),
    );
    let new_form = replace_exact(
        &new_form,
        &blob(11, b"0,0,0.1,0,0,0,0,0,0,"),
        &blob(11, b"0,0,0.625,0,0,0,0,0,0,"),
    );
    let new_face = [facial(0.75, false, &[]), uint(1, FACE_SCULPT.0)].concat();
    let new_form = replace_exact(
        &new_form,
        &blob(12, &facial(-0.25, false, &[])),
        &blob(12, &new_face),
    );
    let old_owner = blob(3, &old_form);
    let new_owner = blob(3, &new_form);
    let original_appearance = draft.appearance().unwrap();
    assert_eq!(
        original_appearance[1].occult_forms[0].native.bytes,
        new_form
    );
    // Build the expected entire Sim with the fixture's parent lengths.
    let expected_sim = sim(RECEIVER, 0.5, &new_form, &outfit(7, OVERLAY, 55), &[]);
    assert!(recipient_raw
        .windows(old_owner.len())
        .any(|chunk| chunk == old_owner));
    assert!(expected_sim
        .windows(new_owner.len())
        .any(|chunk| chunk == new_owner));
    assert_eq!(
        draft.native_sims().unwrap(),
        [donor_raw.as_slice(), expected_sim.as_slice()]
    );
    assert!(draft.apply_sculpt_patches(1, &[planned]).is_err());
    draft.undo(1).unwrap();
    assert_eq!(
        draft.native_sims().unwrap(),
        [donor_raw.as_slice(), recipient_raw.as_slice()]
    );
}

#[test]
fn whole_genetic_copy_preserves_recipient_linkage_and_ignores_an_owner_only_difference() {
    let receiver_raw = sim(RECEIVER, 0.5, &occult(-0.25, false), &[], &[]);
    let donor_raw = sim(DONOR, 0.5, &occult(-0.25, false), &[], &[]);
    let donor_owner_only = replace_exact(
        &donor_raw,
        &blob(28, &genetics(42, &[])),
        &blob(28, &genetics_with(42, 777, 210, &[])),
    );
    let target = inspect_sculpt_fields(&receiver_raw, SaveFormSelector::Base).unwrap();
    let donor = inspect_sculpt_fields(&donor_owner_only, SaveFormSelector::Base).unwrap();
    let genetic = SculptPath::GeneticPart {
        list: GeneticPartList::Inherited,
        body_type: 29,
        part_id: GENETIC_PART,
    };
    assert!(
        plan_sculpt_copy(&donor, &target, Some(std::slice::from_ref(&genetic)))
            .unwrap()
            .changes
            .is_empty()
    );
    assert!(plan_sculpt_copy(&donor, &target, None)
        .unwrap()
        .changes
        .is_empty());

    let donor_raw = replace_exact(
        &donor_raw,
        &blob(28, &genetics(42, &[])),
        &blob(28, &genetics_with(DONOR_COLOR.0, 777, 333, &[])),
    );
    let donor = inspect_sculpt_fields(&donor_raw, SaveFormSelector::Base).unwrap();
    let copied = plan_sculpt_copy(&donor, &target, Some(&[genetic])).unwrap();
    assert_eq!(
        copied.changes[0].after,
        Some(SculptValue::GeneticPart {
            color_shift: Some(DONOR_COLOR),
            object_id: Some(SaveId(15)),
            layer_id: Some(333),
        })
    );
    let fixture = Fixture::new();
    let save = fixture.save("input.save", &[&receiver_raw]);
    let mut draft = save.import_draft(SaveSelection::All).unwrap();
    draft.apply_sculpt_patches(0, &[copied]).unwrap();
    let expected = replace_exact(
        &receiver_raw,
        &blob(28, &genetics(42, &[])),
        &blob(28, &genetics_with(DONOR_COLOR.0, 15, 333, &[])),
    );
    assert_eq!(draft.native_sims().unwrap(), [expected.as_slice()]);
}

#[test]
#[ignore = "requires the approved native save copy pinned inside the local project"]
fn qualify_one_tattoo_color_member_in_a_real_native_save_copy() {
    let source = PathBuf::from(std::env::var_os("EXTERNAL_CAS_MEMBER_COPY_SAVE").unwrap());
    let expected_sha = std::env::var("EXTERNAL_CAS_MEMBER_COPY_SHA256").unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    assert!(source.starts_with(workspace.join(".local")));
    assert_eq!(sha256(&fs::read(&source).unwrap()), expected_sha);
    let save = SaveDocument::open(&source).unwrap();
    let (sim, outfit_index, part_index, path, original_color) = save
        .summary()
        .sims
        .iter()
        .find_map(|sim| {
            let native = save.native_sim(sim.id).ok()?;
            inspect_sculpt_fields(native, SaveFormSelector::Base).ok()?;
            let appearance = save.appearance(sim.id).ok()?;
            appearance.base.outfits.iter().find_map(|outfit| {
                outfit.parts.iter().find_map(|part| {
                    ((0x2d..=0x36).contains(&part.body_type)).then_some(())?;
                    Some((
                        sim.id,
                        outfit.outfit_index,
                        part.part_index,
                        SculptPath::OutfitColor {
                            outfit_id: SaveId(outfit.outfit_id),
                            part_index: part.part_index,
                            body_type: part.body_type,
                        },
                        part.color_shift?,
                    ))
                })
            })
        })
        .expect("The native copy must contain an addressable tattoo and color");
    let original = save.import_draft(SaveSelection::Sim(sim)).unwrap();
    let view = |draft: &ProjectDraft| {
        inspect_sculpt_fields(draft.native_sims().unwrap()[0], SaveFormSelector::Base).unwrap()
    };
    let baseline = view(&original);
    let mut donor = original.clone();
    let mut recipient = original.clone();
    let donor_color = SaveId(original_color ^ (0x1 << 32) ^ (0x4 << 48));
    let local_color = SaveId(original_color ^ (0x2 << 16));
    for (branch, color) in [(&mut donor, donor_color), (&mut recipient, local_color)] {
        branch
            .apply_sculpt_patches(
                0,
                &[patch(
                    &baseline,
                    &[(path.clone(), Some(SculptValue::Id { value: color }))],
                )],
            )
            .unwrap();
    }
    let before = recipient.native_sims().unwrap()[0].to_vec();
    let after = plan_sculpt_field_copies(
        &view(&donor),
        &view(&recipient),
        &[pair(
            path.clone(),
            path.clone(),
            SculptCopyMember::ColorChannel {
                channel: PackedColorChannel::Hue,
            },
        )],
    )
    .unwrap();
    let expected_color = SaveId(local_color.0 ^ (1 << 32));
    assert_eq!(after.changes.len(), 1);
    assert_eq!(
        after.changes[0].after,
        Some(SculptValue::Id {
            value: expected_color
        })
    );
    let before_appearance = recipient.appearance().unwrap().remove(0);
    recipient.apply_sculpt_patches(1, &[after]).unwrap();
    let exported_wire = recipient.native_sims().unwrap()[0].to_vec();
    let appearance = recipient.appearance().unwrap().remove(0);
    let observed = &appearance.base.outfits[outfit_index].parts[part_index];
    assert_eq!(observed.color_shift, Some(expected_color.0));
    for (index, (old, new)) in before_appearance
        .base
        .outfits
        .iter()
        .zip(&appearance.base.outfits)
        .enumerate()
    {
        for (part, (before, after)) in old.parts.iter().zip(&new.parts).enumerate() {
            if index != outfit_index || part != part_index {
                assert_eq!(before.color_shift, after.color_shift);
            }
            assert_eq!(before.cas_part_id, after.cas_part_id);
            assert_eq!(before.body_type, after.body_type);
        }
        if index != outfit_index {
            assert_eq!(old.native.bytes, new.native.bytes);
        }
    }
    let protected = |message: &external_cas_tray::NativeMessage| {
        message
            .fields
            .iter()
            .filter(|field| field.number != 21)
            .map(|field| message.encoded(field).unwrap().to_vec())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        protected(&before_appearance.base.native),
        protected(&appearance.base.native)
    );
    recipient.undo(2).unwrap();
    assert_eq!(recipient.native_sims().unwrap(), [before.as_slice()]);
    recipient.redo(3).unwrap();
    assert_eq!(recipient.native_sims().unwrap(), [exported_wire.as_slice()]);
    let fixture = Fixture::new();
    let destination = fixture.file("output.save");
    recipient.publish_save(&destination, 4).unwrap();
    let reopened = SaveDocument::open(destination).unwrap();
    for record in &save.summary().sims {
        let expected = if record.id == sim {
            &exported_wire
        } else {
            save.native_sim(record.id).unwrap()
        };
        assert_eq!(reopened.native_sim(record.id).unwrap(), expected);
    }
    assert_eq!(sha256(&fs::read(source).unwrap()), expected_sha);
}

#[test]
fn copies_individual_fields_across_sims_and_forms_with_exact_readback_and_undo() {
    let fixture = Fixture::new();
    let donor_outfit = outfit(1, NEW_OVERLAY, DONOR_COLOR.0);
    let before_outfit = outfit(7, OVERLAY, 55);
    let donor_occult = occult(0.25, false);
    let before_occult = occult(-0.25, true);
    let donor = sim(DONOR, 0.75, &donor_occult, &donor_outfit, &[]);
    let receiver = sim(RECEIVER, 0.625, &before_occult, &before_outfit, &[]);
    let save = fixture.save("input.save", &[&donor, &receiver]);
    let mut draft = save.import_draft(SaveSelection::All).unwrap();

    let donor_view = inspect_sculpt_fields(&donor, SaveFormSelector::Base).unwrap();
    let receiver_base = inspect_sculpt_fields(&receiver, SaveFormSelector::Base).unwrap();
    let receiver_occult = inspect_sculpt_fields(&receiver, OCCULT).unwrap();
    let mut base_copy = plan_sculpt_copy(&donor_view, &receiver_base, Some(&[body()])).unwrap();
    assert_eq!(base_copy.changes[0].kind(), Some(SculptChangeKind::Replace));

    let source_part = SculptPath::OutfitPart {
        outfit_id: SaveId(1),
        part_index: 1,
        body_type: 29,
    };
    let target_part = SculptPath::OutfitPart {
        outfit_id: SaveId(7),
        part_index: 1,
        body_type: 29,
    };
    let source_color = SculptPath::OutfitColor {
        outfit_id: SaveId(1),
        part_index: 1,
        body_type: 29,
    };
    let target_color = SculptPath::OutfitColor {
        outfit_id: SaveId(7),
        part_index: 1,
        body_type: 29,
    };
    for (from, to) in [(&source_part, &target_part), (&source_color, &target_color)] {
        base_copy.changes.extend(
            plan_outfit_field_copy(&donor_view, from, &receiver_base, to)
                .unwrap()
                .changes,
        );
    }
    let mut occult_copy = plan_sculpt_copy(&donor_view, &receiver_occult, Some(&[body()])).unwrap();
    let sculpt = SculptPath::Sculpt {
        scope: SculptScope::Visible,
        id: FACE_SCULPT,
    };
    let removal = patch(&receiver_occult, &[(sculpt, None)]);
    assert_eq!(removal.changes[0].kind(), Some(SculptChangeKind::Remove));
    occult_copy.changes.extend(removal.changes);
    let donor_edit = patch(
        &donor_view,
        &[(
            body(),
            Some(SculptValue::Modifier {
                amount_bits: Some((-0.125_f32).to_bits()),
            }),
        )],
    );
    let selected_changes = [base_copy, occult_copy, donor_edit];
    draft.apply_sculpt_patches(0, &selected_changes).unwrap();
    assert_eq!(draft.revision(), 1);
    assert!(draft.can_undo());

    let expected_donor = sim(DONOR, -0.125, &donor_occult, &donor_outfit, &[]);
    let expected_receiver = sim(
        RECEIVER,
        0.75,
        &occult(0.75, false),
        &outfit(7, NEW_OVERLAY, DONOR_COLOR.0),
        &[],
    );
    assert_eq!(
        draft.native_sims().unwrap(),
        [expected_donor.as_slice(), expected_receiver.as_slice()]
    );
    assert!(draft.apply_sculpt_patches(1, &selected_changes).is_err());
    assert_eq!(draft.revision(), 1);
    draft.undo(1).unwrap();
    assert_eq!(
        draft.native_sims().unwrap(),
        [donor.as_slice(), receiver.as_slice()]
    );
    draft.redo(2).unwrap();
    assert_eq!(
        draft.native_sims().unwrap(),
        [expected_donor.as_slice(), expected_receiver.as_slice()]
    );

    let destination = fixture.file("output.save");
    let receipt = draft.publish_save(&destination, 3).unwrap();
    assert_eq!(receipt.changed_sims.len(), 2);
    let reopened = SaveDocument::open(destination).unwrap();
    assert_eq!(reopened.native_sim(DONOR).unwrap(), expected_donor);
    assert_eq!(reopened.native_sim(RECEIVER).unwrap(), expected_receiver);
    assert_eq!(
        fs::read(fixture.file("input.save")).unwrap(),
        save_bytes(&[&donor, &receiver])
    );
}

#[test]
fn add_remove_replace_and_restore_distinguish_missing_native_values() {
    let fixture = Fixture::new();
    let receiver = [fixed64(1, RECEIVER.0), fixed64(4, 9), opaque()].concat();
    let save = fixture.save("input.save", &[&receiver]);
    let mut draft = save.import_draft(SaveSelection::All).unwrap();
    let empty = inspect_sculpt_fields(&receiver, SaveFormSelector::Base).unwrap();
    assert!(empty.fields.is_empty());

    let modifier = SculptPath::Modifier {
        scope: SculptScope::Genetic,
        group: ModifierGroup::AgedFace,
        key: NO_AMOUNT,
    };
    let part = SculptPath::GeneticPart {
        list: GeneticPartList::Growth,
        body_type: 29,
        part_id: GENETIC_PART,
    };
    let physique = SculptPath::Physique {
        scope: SculptScope::Visible,
    };
    let tone = SculptPath::SkinToneValueShift;
    let additions = patch(
        &empty,
        &[
            (
                modifier.clone(),
                Some(SculptValue::Modifier { amount_bits: None }),
            ),
            (
                part.clone(),
                Some(SculptValue::GeneticPart {
                    color_shift: Some(DONOR_COLOR),
                    object_id: None,
                    layer_id: Some(0),
                }),
            ),
            (
                physique.clone(),
                Some(SculptValue::Text {
                    value: "1,  -0.0  ,0.0100,0,0,0,0,0,0,".into(),
                }),
            ),
            (
                tone.clone(),
                Some(SculptValue::Float {
                    bits: (-0.0_f32).to_bits(),
                }),
            ),
        ],
    );
    assert!(additions
        .changes
        .iter()
        .all(|change| change.kind() == Some(SculptChangeKind::Add)));
    let compiled = serde_json::to_string(&additions).unwrap();
    assert_eq!(
        serde_json::from_str::<SculptPatch>(&compiled).unwrap(),
        additions
    );
    let preview = preview_sculpt_patch(&receiver, &additions).unwrap();
    draft.apply_sculpt_patches(0, &[additions]).unwrap();
    let raw = draft.native_sims().unwrap()[0];
    let after = inspect_sculpt_fields(raw, SaveFormSelector::Base).unwrap();
    assert_eq!(after, preview);
    assert_eq!(diff_sculpt_fields(&empty, &after).unwrap().len(), 4);
    assert_eq!(
        value(&after, &modifier),
        Some(SculptValue::Modifier { amount_bits: None })
    );
    assert_eq!(
        value(&after, &tone),
        Some(SculptValue::Float { bits: 0x8000_0000 })
    );

    let original = "1,  -0.0  ,0.0100,0,0,0,0,0,0,";
    let edited = change_physique_axis(original, 1, 0.5_f32.to_bits()).unwrap();
    assert_eq!(edited, "1,  0.5  ,0.0100,0,0,0,0,0,0,");
    let changed = patch(
        &after,
        &[(physique.clone(), Some(SculptValue::Text { value: edited }))],
    );
    draft.apply_sculpt_patches(1, &[changed]).unwrap();
    let before_restore =
        inspect_sculpt_fields(draft.native_sims().unwrap()[0], SaveFormSelector::Base).unwrap();
    let restore = plan_sculpt_copy(&after, &before_restore, Some(&[physique])).unwrap();
    draft.apply_sculpt_patches(2, &[restore]).unwrap();
    assert_eq!(
        inspect_sculpt_fields(draft.native_sims().unwrap()[0], SaveFormSelector::Base).unwrap(),
        after
    );

    let remove = plan_sculpt_copy(&empty, &after, None).unwrap();
    assert_eq!(remove.changes.len(), 4);
    draft.apply_sculpt_patches(3, &[remove]).unwrap();
    let current =
        inspect_sculpt_fields(draft.native_sims().unwrap()[0], SaveFormSelector::Base).unwrap();
    assert!(diff_sculpt_fields(&empty, &current).unwrap().is_empty());
    let no_op = plan_sculpt_copy(&empty, &current, None).unwrap();
    draft.apply_sculpt_patches(4, &[no_op]).unwrap();
    assert_eq!(draft.revision(), 4);
}

#[test]
fn rejects_stale_duplicate_unmapped_and_lossy_changes_before_mutation() {
    let fixture = Fixture::new();
    let donor = sim(
        DONOR,
        0.75,
        &occult(0.25, true),
        &outfit(1, NEW_OVERLAY, DONOR_COLOR.0),
        &[],
    );
    let receiver = sim(
        RECEIVER,
        0.625,
        &occult(-0.25, true),
        &outfit(7, OVERLAY, 55),
        &[],
    );
    let save = fixture.save("input.save", &[&donor, &receiver]);
    let mut draft = save.import_draft(SaveSelection::All).unwrap();
    let donor_view = inspect_sculpt_fields(&donor, SaveFormSelector::Base).unwrap();
    let receiver_base = inspect_sculpt_fields(&receiver, SaveFormSelector::Base).unwrap();
    let valid = plan_sculpt_copy(&donor_view, &receiver_base, Some(&[body()])).unwrap();

    let mut stale = patch(
        &donor_view,
        &[(
            body(),
            Some(SculptValue::Modifier {
                amount_bits: Some(0),
            }),
        )],
    );
    stale.target.sim_revision = sha256(b"unrelated older wire bytes");
    assert!(matches!(
        draft.apply_sculpt_patches(0, &[valid, stale]),
        Err(TrayError::Conflict(_))
    ));
    assert_eq!(draft.revision(), 0);
    assert_eq!(
        draft.native_sims().unwrap(),
        [donor.as_slice(), receiver.as_slice()]
    );
    assert!(!draft.can_undo());

    let duplicate_sculpt = sim(
        DONOR,
        0.75,
        &occult(0.25, true),
        &[],
        &uint(1, FACE_SCULPT.0),
    );
    assert!(matches!(
        inspect_sculpt_fields(&duplicate_sculpt, SaveFormSelector::Base),
        Err(TrayError::Conflict(_))
    ));
    let duplicate_key = sim(
        DONOR,
        0.75,
        &occult(0.25, true),
        &[],
        &blob(3, &uint(1, BODY.0)),
    );
    assert!(matches!(
        inspect_sculpt_fields(&duplicate_key, SaveFormSelector::Base),
        Err(TrayError::Conflict(_))
    ));
    let duplicate_outfit = outfit(1, OVERLAY, 14).repeat(2);
    let duplicate = sim(DONOR, 0.75, &occult(0.25, true), &duplicate_outfit, &[]);
    assert!(matches!(
        inspect_sculpt_fields(&duplicate, SaveFormSelector::Base),
        Err(TrayError::Conflict(_))
    ));

    let unreviewed = patch(&donor_view, &[(body(), None)]);
    assert!(preview_sculpt_patch(&donor, &unreviewed)
        .unwrap_err()
        .to_string()
        .contains("unknown"));
    let nan = patch(
        &donor_view,
        &[(
            SculptPath::SkinToneValueShift,
            Some(SculptValue::Float {
                bits: f32::NAN.to_bits(),
            }),
        )],
    );
    assert!(preview_sculpt_patch(&donor, &nan).is_err());
    let absent_outfit = SculptPath::OutfitColor {
        outfit_id: SaveId(1),
        part_index: 1,
        body_type: 29,
    };
    assert!(plan_sculpt_copy(&donor_view, &receiver_base, Some(&[absent_outfit])).is_err());
    assert!(matches!(
        inspect_sculpt_fields(
            &donor,
            SaveFormSelector::Occult {
                index: 0,
                occult_type: Some(1)
            }
        ),
        Err(TrayError::Conflict(_))
    ));
}

fn tray_metadata() -> Vec<u8> {
    let sim = [blob(3, b"Fixture"), blob(4, b"Sim"), uint(5, 900)].concat();
    let household = [uint(1, 1), blob(2, &sim), opaque()].concat();
    let payload = [
        uint(1, 77),
        blob(4, b"Fixture Household"),
        blob(10, &blob(2, &household)),
    ]
    .concat();
    [
        0_u32.to_le_bytes().to_vec(),
        (payload.len() as u32).to_le_bytes().to_vec(),
        payload,
    ]
    .concat()
}

fn tray_household(sim: &[u8]) -> Vec<u8> {
    let account = [
        uint(1, 321),
        uint(2, 9),
        blob(3, b"Fixture Household"),
        opaque(),
        blob(6, sim),
    ]
    .concat();
    let payload = [blob(1, &account), opaque()].concat();
    let image = b"opaque embedded image bytes";
    let suffix = [
        vec![7],
        1_u32.to_le_bytes().to_vec(),
        900_u64.to_le_bytes().to_vec(),
        (image.len() as u32).to_le_bytes().to_vec(),
        image.to_vec(),
    ]
    .concat();
    let size = 12 + payload.len() as u32 + suffix.len() as u32;
    [2_u32, size, 0, payload.len() as u32]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .chain(payload)
        .chain(suffix)
        .collect()
}

fn replace_exact(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    let locations = raw
        .windows(old.len())
        .enumerate()
        .filter_map(|(at, window)| (window == old).then_some(at))
        .collect::<Vec<_>>();
    assert_eq!(locations.len(), 1);
    let at = locations[0];
    [
        raw[..at].to_vec(),
        new.to_vec(),
        raw[at + old.len()..].to_vec(),
    ]
    .concat()
}

#[test]
fn tray_projects_preserve_portraits_genetic_unknowns_and_whitespace() {
    let fixture = Fixture::new();
    let source = fixture.file("source");
    fs::create_dir(&source).unwrap();
    let raw = sim(
        RECEIVER,
        0.25,
        &occult(0.5, true),
        &outfit(7, OVERLAY, 55),
        &[],
    );
    let household = tray_household(&raw);
    let metadata = tray_metadata();
    let portrait = b"opaque encrypted portrait";
    fs::write(source.join(TRAY_HOUSEHOLD), &household).unwrap();
    fs::write(source.join(TRAY_METADATA), &metadata).unwrap();
    fs::write(source.join(TRAY_PORTRAIT), portrait).unwrap();
    let group = scan_library(&source).unwrap().groups.remove(0);
    let project = create_project(&group, &fixture.file("project")).unwrap();
    let mut draft = ProjectDraft::from_project(&project).unwrap();

    let before = inspect_sculpt_fields(&raw, SaveFormSelector::Base).unwrap();
    let part = SculptPath::GeneticPart {
        list: GeneticPartList::Inherited,
        body_type: 29,
        part_id: GENETIC_PART,
    };
    let original_physique = "0.20, -0.0 ,0,0,0,0,0,0,0,";
    let edited_physique = change_physique_axis(original_physique, 1, 0.875_f32.to_bits()).unwrap();
    let edit = patch(
        &before,
        &[
            (
                part,
                Some(SculptValue::GeneticPart {
                    color_shift: Some(DONOR_COLOR),
                    object_id: Some(SaveId(15)),
                    layer_id: Some(210),
                }),
            ),
            (
                SculptPath::Physique {
                    scope: SculptScope::Visible,
                },
                Some(SculptValue::Text {
                    value: edited_physique.clone(),
                }),
            ),
        ],
    );
    draft.apply_sculpt_patches(0, &[edit]).unwrap();
    let expected = replace_exact(
        &raw,
        &blob(28, &genetics(42, &[])),
        &blob(28, &genetics(DONOR_COLOR.0, &[])),
    );
    let expected = replace_exact(
        &expected,
        &blob(12, original_physique.as_bytes()),
        &blob(12, edited_physique.as_bytes()),
    );
    assert_eq!(draft.native_sims().unwrap(), [expected.as_slice()]);
    let edited = draft.save_as(&fixture.file("edited")).unwrap();
    let reopened = ProjectDraft::from_project(&edited).unwrap();
    assert_eq!(reopened.native_sims().unwrap(), [expected.as_slice()]);
    let native = fixture.file("edited").join("native");
    assert_eq!(
        fs::read(native.join(TRAY_HOUSEHOLD)).unwrap(),
        tray_household(&expected)
    );
    assert_eq!(fs::read(native.join(TRAY_METADATA)).unwrap(), metadata);
    assert_eq!(fs::read(native.join(TRAY_PORTRAIT)).unwrap(), portrait);
    assert_eq!(fs::read(source.join(TRAY_HOUSEHOLD)).unwrap(), household);
}

#[test]
fn removes_an_optional_amount_without_erasing_the_modifier_or_its_unknown_siblings() {
    let fixture = Fixture::new();
    let amount = -0.375;
    let raw = sim(RECEIVER, amount, &occult(0.5, true), &[], &[]);
    let mut draft = fixture
        .save("input.save", &[&raw])
        .import_draft(SaveSelection::All)
        .unwrap();
    let before = inspect_sculpt_fields(&raw, SaveFormSelector::Base).unwrap();
    let edit = patch(
        &before,
        &[(body(), Some(SculptValue::Modifier { amount_bits: None }))],
    );
    draft.apply_sculpt_patches(0, &[edit]).unwrap();

    let modifier = [uint(1, BODY.0), opaque(), float(2, amount)].concat();
    let absent_modifier = [uint(1, BODY.0), opaque()].concat();
    let prior_face = facial(amount, true, &[]);
    let exact_face = replace_exact(&prior_face, &blob(3, &modifier), &blob(3, &absent_modifier));
    let expected = replace_exact(&raw, &blob(18, &prior_face), &blob(18, &exact_face));
    assert_eq!(draft.native_sims().unwrap(), [expected.as_slice()]);

    let after = inspect_sculpt_fields(&expected, SaveFormSelector::Base).unwrap();
    let same = patch(
        &after,
        &[(body(), Some(SculptValue::Modifier { amount_bits: None }))],
    );
    draft.apply_sculpt_patches(1, &[same]).unwrap();
    assert_eq!(draft.revision(), 1);
    assert_eq!(draft.native_sims().unwrap(), [expected.as_slice()]);
    draft.undo(1).unwrap();
    assert_eq!(draft.native_sims().unwrap(), [raw.as_slice()]);
}

#[test]
#[ignore = "requires a SHA-256-pinned disposable copy of a native save"]
fn qualify_copied_save_cross_form_sculpt() {
    let source = PathBuf::from(std::env::var_os("EXTERNAL_CAS_SCULPT_SOURCE").unwrap());
    let expected_hash = std::env::var("EXTERNAL_CAS_SCULPT_SOURCE_SHA256").unwrap();
    assert_eq!(sha256(&fs::read(&source).unwrap()), expected_hash);
    let save = SaveDocument::open(&source).unwrap();
    let mut bases = Vec::new();
    let mut forms = Vec::new();
    for sim in &save.summary().sims {
        let raw = save.native_sim(sim.id).unwrap();
        if let Ok(base) = inspect_sculpt_fields(raw, SaveFormSelector::Base) {
            bases.push(base);
        }
        if let Ok(native) = save.appearance(sim.id) {
            for form in native.occult_forms {
                let selector = SaveFormSelector::Occult {
                    index: form.occult_form_index.unwrap(),
                    occult_type: form.occult_type,
                };
                if let Ok(snapshot) = inspect_sculpt_fields(raw, selector) {
                    forms.push(snapshot);
                }
            }
        }
    }

    let (target, patch) = forms.iter().find_map(|target| {
        for source in &bases {
            if source.target.sim_id == target.target.sim_id {
                continue;
            }
            let Some(field) = source.fields.iter().find(|field| {
                matches!(field.path, SculptPath::Modifier { scope: SculptScope::Visible, .. })
                    && matches!(field.value, SculptValue::Modifier { amount_bits: Some(bits) } if f32::from_bits(bits).is_finite())
                    && value(target, &field.path).is_some_and(|old| old != field.value)
            }) else {
                continue;
            };
            if let Ok(patch) = plan_sculpt_copy(source, target, Some(std::slice::from_ref(&field.path))) {
                return Some((target, patch));
            }
        }
        None
    }).expect("The authorized copy must contain a matching modifier with different values on two Sims");

    let target_id = target.target.sim_id;
    let source_raw = save.native_sim(target_id).unwrap();
    let expected = preview_sculpt_patch(source_raw, &patch).unwrap();
    let mut draft = save.import_draft(SaveSelection::Sim(target_id)).unwrap();
    draft.apply_sculpt_patches(0, &[patch]).unwrap();
    let fixture = Fixture::new();
    let output = fixture.file("output.save");
    let receipt = draft.publish_save(&output, 1).unwrap();
    assert_eq!(receipt.changed_sims.len(), 1);
    assert_eq!(receipt.changed_sims[0].id, target_id);
    let reopened = SaveDocument::open(&output).unwrap();
    let reopened_raw = reopened.native_sim(target_id).unwrap();
    assert_eq!(
        inspect_sculpt_fields(reopened_raw, target.target.form.clone()).unwrap(),
        expected
    );
    for sim in &save.summary().sims {
        if sim.id != target_id {
            assert_eq!(
                save.native_sim(sim.id).unwrap(),
                reopened.native_sim(sim.id).unwrap()
            );
        }
    }
    draft.undo(1).unwrap();
    assert_eq!(draft.native_sims().unwrap(), [source_raw]);
    assert_eq!(sha256(&fs::read(source).unwrap()), expected_hash);
}
