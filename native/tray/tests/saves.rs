use external_cas_assets::{PackageIndex, ReadLimits};
use external_cas_tray::part_edit::{
    NativeOutfitPart, NativeSimReplacement, OutfitEditTarget, OutfitPartEdit, OutfitPartEdits,
};
use external_cas_tray::saves::{
    browse_saves, SaveDocument, SaveEdit, SaveFormSelector, SaveId, SaveOperation, SaveSelection,
    SAVE_GAME_DATA,
};
use external_cas_tray::{sha256, MissingColorShiftPolicy, TrayError};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const FIRST: SaveId = SaveId(0x01e3_4567_89ab_cdef);
const SECOND: SaveId = SaveId(0x0fe3_4567_89ab_cdef);
const HOUSEHOLD: SaveId = SaveId(0xf123_4567_89ab_cdef);
const OCCULT_PART: SaveId = SaveId(0xabcd_ef00_0000_0006);
const NEW_PART: SaveId = SaveId(0xadcd_1fed_8900_0004);
const PREFIX: &[u8] = b"opaque DBPF resource before selected data";
const SUFFIX: &[u8] = b"opaque DBPF resource after selected data";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/save-qualification");
        fs::create_dir_all(&root).unwrap();
        let path = root.join(format!(
            "test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.file(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(&self.0) {
            for file in entries.flatten() {
                if file.file_type().is_ok_and(|kind| kind.is_file()) {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn vint(mut value: u64) -> Vec<u8> {
    let mut result = Vec::new();
    while value >= 128 {
        result.push(value as u8 | 128);
        value >>= 7;
    }
    result.push(value as u8);
    result
}

fn integer(id: u32, value: u64) -> Vec<u8> {
    [vint(u64::from(id) << 3), vint(value)].concat()
}

fn opaque_group() -> Vec<u8> {
    [
        vint((123_u64 << 3) | 3),
        integer(1, 123454),
        vint((123_u64 << 3) | 4),
    ]
    .concat()
}

fn fixed(id: u32, value: u64) -> Vec<u8> {
    [vint((u64::from(id) << 3) | 1), value.to_le_bytes().to_vec()].concat()
}

fn blob(id: u32, value: &[u8]) -> Vec<u8> {
    [
        vint((u64::from(id) << 3) | 2),
        vint(value.len() as u64),
        value.to_vec(),
    ]
    .concat()
}

fn outfit(outfit_id: u64, part: SaveId, color: u64) -> Vec<u8> {
    let parts = [
        fixed(1, 12),
        blob(112, b"unknown part metadata"),
        blob(1, &part.0.to_le_bytes()),
    ]
    .concat();
    let bodies = blob(1, &[5, 9]);
    let colors = [integer(1, 3), blob(1, &vint(color)), opaque_group()].concat();
    [
        integer(1, outfit_id),
        integer(2, 2),
        blob(5, &parts),
        blob(7, &bodies),
        blob(12, &colors),
        blob(15, &blob(1, &[0, 4])),
        blob(52, b"unknown outfit metadata"),
    ]
    .concat()
}

fn payload(occult_part: SaveId, color: u64, reverse: bool) -> Vec<u8> {
    payload_with_parts(occult_part, color, SaveId(55), 111, reverse)
}

fn payload_with_parts(
    occult_part: SaveId,
    color: u64,
    second_part: SaveId,
    skin: u64,
    reverse: bool,
) -> Vec<u8> {
    let slot = [fixed(1, 2), blob(9, b"Test slot"), integer(11, HOUSEHOLD.0)].concat();
    let members = [fixed(1, FIRST.0), blob(1, &SECOND.0.to_le_bytes())].concat();
    let household = [
        fixed(2, HOUSEHOLD.0),
        blob(3, b"Vega Household"),
        blob(11, &members),
        opaque_group(),
    ]
    .concat();
    let modifier = [
        integer(1, 0x9fdf_1234_7788),
        vec![0x15],
        0.375_f32.to_le_bytes().to_vec(),
        opaque_group(),
    ]
    .concat();
    let facial = [
        integer(1, 0xacbd_acbd_f00f_9999),
        blob(2, &modifier),
        blob(3, &modifier),
        opaque_group(),
    ]
    .concat();
    let genetics = [
        blob(1, &facial),
        blob(2, b"0.1,0.2,0.3,0.4,0.5,0.6"),
        blob(
            5,
            &blob(1, &[integer(1, 0xef88_1279), integer(2, 19)].concat()),
        ),
        opaque_group(),
    ]
    .concat();
    let occult = [
        integer(1, 2),
        integer(16, skin),
        blob(11, b"0.3,0.2,0.9,0.4,0.5,0.6"),
        blob(12, &facial),
        blob(17, &genetics),
        blob(21, &blob(1, &outfit(202, occult_part, color))),
        blob(98, b"opaque occult attributes"),
    ]
    .concat();
    let occult_tracker = [
        integer(1, 3),
        integer(2, 2),
        blob(3, &occult),
        opaque_group(),
    ]
    .concat();
    let attributes = [blob(17, &occult_tracker), blob(99, b"private mod data")].concat();
    let empty_outfit = [
        integer(1, 112),
        integer(2, 2),
        blob(41, b"empty native outfit metadata"),
    ]
    .concat();
    let base_outfits = [
        blob(1, &outfit(101, SaveId(42), 9)),
        blob(44, b"unknown list metadata"),
        blob(1, &empty_outfit),
    ]
    .concat();
    let sim = [
        fixed(1, FIRST.0),
        fixed(4, HOUSEHOLD.0),
        blob(5, "Lívia".as_bytes()),
        blob(6, b"Vega"),
        integer(7, 4096),
        integer(8, 32),
        integer(10, 127),
        blob(12, b"0.8,0.9,0.3,0.4,0.5,0.6"),
        blob(18, &facial),
        blob(21, &base_outfits),
        blob(28, &genetics),
        blob(30, &attributes),
        integer(38, 2),
        integer(39, 1),
        integer(60, 1),
        opaque_group(),
    ]
    .concat();
    let second = [
        fixed(1, SECOND.0),
        fixed(4, HOUSEHOLD.0),
        blob(5, b"Omar"),
        blob(6, b"Vega"),
        integer(7, 8192),
        integer(8, 32),
        blob(21, &blob(1, &outfit(303, second_part, 42))),
        opaque_group(),
    ]
    .concat();
    let (first_sim, second_sim) = if reverse {
        (second, sim)
    } else {
        (sim, second)
    };
    [
        integer(1, 321),
        blob(2, &slot),
        blob(5, &household),
        blob(6, &first_sim),
        opaque_group(),
        blob(6, &second_sim),
        blob(51, b"unrelated save manager data"),
    ]
    .concat()
}

#[test]
fn imports_native_projects_and_publishes_multi_sim_editor_history() {
    let fixture = Fixture::new();
    let source = fixture.write("source.save", &original_bytes());
    let save = SaveDocument::open(&source).unwrap();
    let mut household = save
        .import_draft(SaveSelection::Household(HOUSEHOLD))
        .unwrap();
    let separate = save.import_draft(SaveSelection::Sim(FIRST)).unwrap();
    assert_eq!(
        household.save_source().unwrap().sim_ids,
        vec![FIRST, SECOND]
    );
    assert_eq!(
        save.import_draft(SaveSelection::All)
            .unwrap()
            .native_sims()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        household.native_sims().unwrap(),
        [
            save.native_sim(FIRST).unwrap(),
            save.native_sim(SECOND).unwrap()
        ]
    );
    assert!(household.documents().is_empty());
    assert!(save
        .import_draft(SaveSelection::Sims(vec![FIRST, FIRST]))
        .is_err());
    assert!(save.import_draft(SaveSelection::Sim(SaveId(5))).is_err());
    let source_slot = separate
        .slot_view()
        .find(|slot| slot.occult_form_index == Some(0) && slot.part_index == 1)
        .unwrap();
    let first_slot = household
        .slot_view()
        .find(|slot| {
            slot.sim_id == FIRST.0 && slot.occult_form_index == Some(0) && slot.part_index == 1
        })
        .unwrap()
        .clone();
    let second_slot = household
        .slot_view()
        .find(|slot| slot.sim_id == SECOND.0 && slot.part_index == 1)
        .unwrap()
        .clone();
    household
        .copy_outfit_part_from(0, &second_slot, &separate, 0, source_slot)
        .unwrap();
    household
        .apply_color_shift(
            1,
            &first_slot,
            Some(127),
            u64::MAX,
            MissingColorShiftPolicy::RequireExisting,
        )
        .unwrap();
    let tone = SaveEdit {
        sim_id: FIRST,
        expected_sim_revision: sha256(household.native_sims().unwrap()[0]),
        form: SaveFormSelector::Occult {
            index: 0,
            occult_type: Some(2),
        },
        operation: SaveOperation::SetSkinTone {
            expected_skin_tone: Some(SaveId(111)),
            skin_tone: SaveId(300),
        },
    };
    household.apply_save_edit(2, &tone).unwrap();
    assert!(household.is_changed());
    assert!(household
        .apply_slot(2, &first_slot, 55, first_slot.body_type)
        .is_err());
    assert!(household.apply_save_edit(3, &tone).is_err());
    assert!(!separate.is_changed());
    assert!(household.can_undo());
    household.undo(3).unwrap();
    assert_eq!(
        household.appearance().unwrap()[0].occult_forms[0].skin_tone,
        Some(111)
    );
    household.redo(4).unwrap();
    assert_eq!(
        household.appearance().unwrap()[0].occult_forms[0].skin_tone,
        Some(300)
    );
    let output = fixture.file("edited.save");
    assert!(household.publish_save(&output, 3).is_err());
    let receipt = household.publish_save(&output, 5).unwrap();
    let after = SaveDocument::open(&output).unwrap();
    assert_eq!(
        receipt
            .changed_sims
            .iter()
            .map(|change| change.id)
            .collect::<Vec<_>>(),
        vec![FIRST, SECOND]
    );
    assert_eq!(
        after.native_save_data(),
        payload_with_parts(OCCULT_PART, u64::MAX, OCCULT_PART, 300, false)
    );
    let after_first = after.appearance(FIRST).unwrap();
    let before_first = save.appearance(FIRST).unwrap();
    assert_eq!(
        after_first.base.facial.unwrap().native.bytes,
        before_first.base.facial.unwrap().native.bytes
    );
    assert_eq!(
        after_first.base.genetics.unwrap().native.bytes,
        before_first.base.genetics.unwrap().native.bytes
    );
    assert_eq!(
        after_first.occult_forms[0].physique,
        before_first.occult_forms[0].physique
    );
    assert_eq!(
        after_first.occult_forms[0]
            .facial
            .as_ref()
            .unwrap()
            .native
            .bytes,
        before_first.occult_forms[0]
            .facial
            .as_ref()
            .unwrap()
            .native
            .bytes
    );
    check_unchanged_resources(&source, &output);
}

#[test]
fn batch_checks_original_sim_revisions_and_ordered_field_guards() {
    let fixture = Fixture::new();
    let source = fixture.write("source.save", &original_bytes());
    let save = SaveDocument::open(&source).unwrap();
    let first = edit(&save, replace_operation());
    let later = edit(
        &save,
        SaveOperation::SetOutfitColorShift {
            outfit_id: SaveId(202),
            part_index: 1,
            expected_body_type: 9,
            expected_cas_part_id: NEW_PART,
            expected_color_shift: SaveId(127),
            color_shift: SaveId(300),
        },
    );
    let second = SaveEdit {
        sim_id: SECOND,
        expected_sim_revision: save.sim(SECOND).unwrap().sim.revision,
        form: SaveFormSelector::Base,
        operation: SaveOperation::SetOutfitPart {
            outfit_id: SaveId(303),
            part_index: 1,
            expected_body_type: 9,
            expected_cas_part_id: SaveId(55),
            cas_part_id: NEW_PART,
        },
    };
    let output = fixture.file("batch.save");
    assert!(save
        .edit_batch_to(
            &output,
            &save.summary().revision,
            &[later.clone(), first.clone()]
        )
        .is_err());
    assert!(!output.exists());
    let receipt = save
        .edit_batch_to(&output, &save.summary().revision, &[first, second, later])
        .unwrap();
    assert_eq!(receipt.changed_sims.len(), 2);
    assert_eq!(
        SaveDocument::open(output).unwrap().native_save_data(),
        payload_with_parts(NEW_PART, 300, NEW_PART, 111, false)
    );
    assert_eq!(fs::read(source).unwrap(), original_bytes());
}

fn container(payload: &[u8], compression: u16, flags: u32, index_first: bool) -> Vec<u8> {
    let stored = match compression {
        0 => payload.to_vec(),
        0x5a42 => {
            let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            zip.write_all(payload).unwrap();
            zip.finish().unwrap()
        }
        0xffff => {
            let mut data = vec![0x50, 0xfb];
            data.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
            let mut chunks = payload.chunks_exact(4);
            for chunk in chunks.by_ref() {
                data.push(0xe0);
                data.extend_from_slice(chunk);
            }
            data.push(0xfc | chunks.remainder().len() as u8);
            data.extend_from_slice(chunks.remainder());
            data
        }
        _ => unreachable!(),
    };
    let shared = [SAVE_GAME_DATA, 7, 0x5555];
    let stride = 16 + 4 * (3 - flags.count_ones() as usize);
    let index_size =
        4 + 4 * flags.count_ones() as usize + 4 * stride + if compression != 0 { 4 } else { 0 } + 4;
    let mut bytes = vec![0; 96];
    bytes[..4].copy_from_slice(b"DBPF");
    bytes[4] = 2;
    bytes[8] = 1;
    bytes[36] = 4;
    bytes[76] = 0xeb;
    bytes[44..48].copy_from_slice(&(index_size as u32).to_le_bytes());
    let mut index_at = 96;
    if index_first {
        bytes.resize(96 + index_size, 0);
    }
    bytes.extend_from_slice(b"DBPF uninterpreted gap");
    let prefix_at = bytes.len();
    bytes.extend(PREFIX);
    let target_at = bytes.len();
    bytes.extend(&stored);
    let suffix_at = bytes.len();
    bytes.extend(SUFFIX);
    bytes.extend(b"non-resource data after payloads");
    if !index_first {
        index_at = bytes.len();
        bytes.resize(index_at + index_size, 0);
    }
    let offset_at = if index_first { 40 } else { 64 };
    bytes[offset_at..offset_at + 4].copy_from_slice(&(index_at as u32).to_le_bytes());
    bytes.extend_from_slice(b"opaque file suffix");
    let mut index = flags.to_le_bytes().to_vec();
    for (i, value) in shared.iter().enumerate() {
        if flags & (1 << i) != 0 {
            index.extend(value.to_le_bytes());
        }
    }
    let entries = [
        (0x5432, 1, prefix_at, PREFIX.len(), PREFIX.len(), 0),
        (0x1212, 2, suffix_at, SUFFIX.len(), SUFFIX.len(), 0),
        (
            SAVE_GAME_DATA,
            3,
            target_at,
            stored.len(),
            payload.len(),
            compression,
        ),
        (0xf2f2, 4, u32::MAX as usize, 19, 27, 0xffe0),
    ];
    for (kind, id, offset, size, memory, storage) in entries {
        for (i, value) in [kind, shared[1], shared[2]].iter().enumerate() {
            if flags & (1 << i) == 0 {
                index.extend(value.to_le_bytes());
            }
        }
        let extended = if storage == 0 { 0 } else { 1 << 31 };
        for value in [id, offset as u32, size as u32 | extended, memory as u32] {
            index.extend(value.to_le_bytes());
        }
        if storage != 0 {
            index.extend(storage.to_le_bytes());
            index.extend_from_slice(&1u16.to_le_bytes());
        }
    }
    assert_eq!(index_size, index.len());
    bytes[index_at..index_at + index_size].copy_from_slice(&index);
    bytes
}

fn original_bytes() -> Vec<u8> {
    container(&payload(OCCULT_PART, 127, false), 0xffff, 2, false)
}

fn edit(original: &SaveDocument, operation: SaveOperation) -> SaveEdit {
    SaveEdit {
        sim_id: FIRST,
        expected_sim_revision: original.sim(FIRST).unwrap().sim.revision,
        form: SaveFormSelector::Occult {
            index: 0,
            occult_type: Some(2),
        },
        operation,
    }
}

fn replace_operation() -> SaveOperation {
    SaveOperation::SetOutfitPart {
        outfit_id: SaveId(202),
        part_index: 1,
        expected_body_type: 9,
        expected_cas_part_id: OCCULT_PART,
        cas_part_id: NEW_PART,
    }
}

fn check_unchanged_resources(before: &Path, after: &Path) {
    let before = PackageIndex::open(before).unwrap();
    let after = PackageIndex::open(after).unwrap();
    let before_entries = before.entries.validated().unwrap();
    let after_entries = after.entries.validated().unwrap();
    assert_eq!(before_entries.len(), after_entries.len());
    for (a, b) in before_entries.iter().zip(after_entries) {
        assert_eq!(
            (a.key, a.extended, a.compression, a.committed),
            (b.key, b.extended, b.compression, b.committed)
        );
        if a.deleted() {
            assert_eq!(a, b);
        } else if a.key.type_id != SAVE_GAME_DATA {
            assert_eq!(
                (a.stored_size, a.memory_size),
                (b.stored_size, b.memory_size)
            );
            assert_eq!(
                before.read_resource(a, ReadLimits::default()).unwrap(),
                after.read_resource(b, ReadLimits::default()).unwrap()
            );
        }
    }
}

#[test]
fn reads_native_slots_members_occults_and_empty_outfits() {
    let fixture = Fixture::new();
    let original = original_bytes();
    let source = fixture.write("Slot_00000002.save", &original);
    fixture.write("Slot_00000002.save.day.ver1", &original);
    fixture.write("Slot_00000002.save.ver0", b"corrupt candidate");
    fixture.write("Slot_wrong.save", &original);
    let doc = SaveDocument::open(source).unwrap();
    assert_eq!(doc.summary().revision, sha256(&original));
    assert_eq!(doc.summary().slot.as_ref().unwrap().title, "Test slot");
    assert_eq!(doc.summary().households[0].sim_ids, vec![FIRST, SECOND]);
    assert_eq!(doc.search("vEgA").sims.len(), 2);
    assert_eq!(doc.search("LÍVIA").sims[0].id, FIRST);
    assert_eq!(doc.search(&SECOND.to_string()).sims[0].id, SECOND);
    let sim = doc.sim(FIRST).unwrap();
    assert_eq!(sim.occult_types, Some(3));
    assert_eq!(sim.current_occult_types, Some(2));
    assert_eq!(sim.base.current_outfit_match, Some(1));
    assert!(sim.base.outfits[1].parts.is_empty());
    assert_eq!(
        sim.occult_forms[0].outfits[0].parts[1].cas_part_id,
        OCCULT_PART
    );
    assert_eq!(
        sim.occult_forms[0].outfits[0].parts[1].color_shift,
        Some(SaveId(127))
    );
    assert!(doc.validate().valid);
    assert_eq!(doc.native_save_data(), payload(OCCULT_PART, 127, false));
    assert_eq!(sha256(doc.native_sim(FIRST).unwrap()), sim.sim.revision);
    let entries = browse_saves(&fixture.0).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].backup_version, None);
    assert_eq!(entries[1].backup_version.as_deref(), Some("day.ver1"));
    assert!(entries[2].error.is_some());
}

#[test]
fn replacement_is_lossless_across_native_container_layouts() {
    let fixture = Fixture::new();
    for (number, (compression, flags, index_first)) in
        [(0, 0, true), (0xffff, 2, false), (0x5a42, 6, true)]
            .into_iter()
            .enumerate()
    {
        let original = container(
            &payload(OCCULT_PART, 127, false),
            compression,
            flags,
            index_first,
        );
        let source = fixture.write(&format!("source-{number}.save"), &original);
        let output = fixture.file(&format!("edited-{number}.save"));
        let doc = SaveDocument::open(&source).unwrap();
        let edit = edit(&doc, replace_operation());
        let receipt = doc
            .edit_to(&output, &doc.summary().revision, &edit)
            .unwrap();
        let modified = SaveDocument::open(&output).unwrap();
        assert_eq!(receipt.changed_sim, Some(FIRST));
        assert_eq!(
            receipt.changed_sim_revision,
            Some(modified.sim(FIRST).unwrap().sim.revision)
        );
        assert_eq!(receipt.revision, sha256(&fs::read(&output).unwrap()));
        assert_eq!(modified.native_save_data(), payload(NEW_PART, 127, false));
        assert_eq!(
            doc.native_sim(SECOND).unwrap(),
            modified.native_sim(SECOND).unwrap()
        );
        let delta = doc.compare(&modified);
        assert_eq!(delta.sims.changed, vec![FIRST]);
        assert!(delta.households.changed.is_empty());
        assert!(!delta.slot_changed);
        assert!(delta.save_data_changed);
        check_unchanged_resources(&source, &output);
        assert!(fs::read(output).unwrap().ends_with(b"opaque file suffix"));
        assert_eq!(fs::read(source).unwrap(), original);
    }
}

#[test]
fn packed_color_growth_and_exact_alias_safety() {
    let fixture = Fixture::new();
    let bytes = original_bytes();
    let source = fixture.write("source.save", &bytes);
    let doc = SaveDocument::open(&source).unwrap();
    let patch = edit(
        &doc,
        SaveOperation::SetOutfitColorShift {
            outfit_id: SaveId(202),
            part_index: 1,
            expected_body_type: 9,
            expected_cas_part_id: OCCULT_PART,
            expected_color_shift: SaveId(127),
            color_shift: SaveId(u64::MAX),
        },
    );
    let destination = fixture.file("changed.save");
    doc.edit_to(&destination, &doc.summary().revision, &patch)
        .unwrap();
    let modified = SaveDocument::open(&destination).unwrap();
    assert_eq!(
        modified.native_save_data(),
        payload(OCCULT_PART, u64::MAX, false)
    );
    let mut stale_guard = patch.clone();
    stale_guard.expected_sim_revision = "stale".to_owned();
    let failed = fixture.file("failed.save");
    assert!(matches!(
        doc.edit_to(&failed, &doc.summary().revision, &stale_guard),
        Err(TrayError::Conflict(_))
    ));
    assert!(!failed.exists());
    let mut mistarget = patch;
    mistarget.form = SaveFormSelector::Occult {
        index: 0,
        occult_type: Some(4),
    };
    assert!(matches!(
        doc.edit_to(&failed, &doc.summary().revision, &mistarget),
        Err(TrayError::Conflict(_))
    ));
    assert!(!failed.exists());
    let destination_before = fs::read(&destination).unwrap();
    assert!(doc.copy_to(&destination, &doc.summary().revision).is_err());
    assert!(doc.copy_to(&source, &doc.summary().revision).is_err());
    assert_eq!(fs::read(destination).unwrap(), destination_before);
    assert_eq!(fs::read(&source).unwrap(), bytes);

    let noop = edit(
        &doc,
        SaveOperation::SetSkinTone {
            expected_skin_tone: Some(SaveId(111)),
            skin_tone: SaveId(111),
        },
    );
    let noop_path = fixture.file("noop.save");
    let receipt = doc
        .edit_to(&noop_path, &doc.summary().revision, &noop)
        .unwrap();
    assert_eq!(receipt.changed_sim, None);
    assert_eq!(receipt.revision, doc.summary().revision);
    assert_eq!(fs::read(noop_path).unwrap(), bytes);
}

#[test]
fn old_open_handle_refuses_source_changes_and_reorder_keeps_sim_identity() {
    let fixture = Fixture::new();
    let original_bytes = original_bytes();
    let source = fixture.write("source.save", &original_bytes);
    let doc = SaveDocument::open(&source).unwrap();
    let reordered = fixture.write(
        "reordered.save",
        &container(&payload(OCCULT_PART, 127, true), 0, 0, false),
    );
    let after = SaveDocument::open(reordered).unwrap();
    let comparison = doc.compare(&after);
    assert_eq!(comparison.sims.changed, Vec::<SaveId>::new());
    assert!(comparison.save_data_changed);
    let good_copy = fixture.file("copy.save");
    doc.copy_to(&good_copy, &doc.summary().revision).unwrap();
    assert_eq!(fs::read(good_copy).unwrap(), original_bytes);
    let destination = fixture.file("stale.save");
    let mut altered = original_bytes;
    *altered.last_mut().unwrap() = b'X';
    fs::write(source, altered).unwrap();
    assert!(matches!(
        doc.copy_to(&destination, &doc.summary().revision),
        Err(TrayError::Conflict(_))
    ));
    assert!(!destination.exists());
    assert!(fs::read_dir(&fixture.0).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".pending")
    }));
}

#[test]
fn cli_uses_string_identities_and_failure_envelopes() {
    let fixture = Fixture::new();
    let source = fixture.write("source.save", &original_bytes());
    let binary = env!("CARGO_BIN_EXE_cas-save");
    let response = Command::new(binary)
        .arg("sim")
        .arg(&source)
        .arg(FIRST.0.to_string())
        .output()
        .unwrap();
    assert!(response.status.success());
    let json: Value = serde_json::from_slice(&response.stdout).unwrap();
    assert_eq!(json["result"]["sim"]["id"], FIRST.to_string());
    assert_eq!(json["result"]["sim"]["household_id"], HOUSEHOLD.to_string());
    assert_eq!(
        json["result"]["occult_forms"][0]["outfits"][0]["parts"][1]["cas_part_id"],
        OCCULT_PART.to_string()
    );
    let native = Command::new(binary)
        .arg("native-sim")
        .arg(&source)
        .arg(FIRST.to_string())
        .output()
        .unwrap();
    assert!(native.status.success());
    let json: Value = serde_json::from_slice(&native.stdout).unwrap();
    let native_bytes: Vec<u8> = serde_json::from_value(json["result"]["bytes"].clone()).unwrap();
    let doc = SaveDocument::open(&source).unwrap();
    assert_eq!(native_bytes, doc.native_sim(FIRST).unwrap());
    assert_eq!(json["result"]["sim_revision"], sha256(&native_bytes));
    let failure = Command::new(binary)
        .arg("sim")
        .arg(&source)
        .arg("bad-identifier")
        .output()
        .unwrap();
    assert!(!failure.status.success());
    let json: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert!(json["error"].is_string());
}

#[test]
#[ignore = "requires an authorized private save copy and an isolated output directory"]
fn qualify_native_tattoo_transaction() {
    let source = PathBuf::from(std::env::var_os("EXTERNAL_CAS_TATTOO_SAVE").unwrap());
    let output = PathBuf::from(std::env::var_os("EXTERNAL_CAS_TATTOO_OUTPUT").unwrap());
    let save = SaveDocument::open(&source).unwrap();
    let mut draft = save.import_draft(SaveSelection::All).unwrap();
    let appearances = draft.appearance().unwrap();
    let mut candidates = Vec::new();
    for sim in &appearances {
        for form in std::iter::once(&sim.base).chain(&sim.occult_forms) {
            for outfit in &form.outfits {
                if !outfit.parts.is_empty() {
                    candidates.push((
                        OutfitEditTarget {
                            sim_index: sim.sim_index,
                            sim_id: sim.sim_id,
                            expected_sim_sha256: sim.base.native.sha256.clone(),
                            form: form
                                .occult_form_index
                                .map_or(SaveFormSelector::Base, |index| SaveFormSelector::Occult {
                                    index,
                                    occult_type: form.occult_type,
                                }),
                            outfit_index: outfit.outfit_index,
                            outfit_id: outfit.outfit_id,
                            expected_outfit_sha256: outfit.native.sha256.clone(),
                        },
                        &outfit.parts,
                    ));
                }
            }
        }
    }
    let tattoo = |parts: &[external_cas_tray::OutfitPartAppearance]| {
        parts
            .iter()
            .position(|part| (0x2d..=0x36).contains(&part.body_type))
    };
    let (remove, remove_index) = candidates
        .iter()
        .filter(|(target, _)| target.form == SaveFormSelector::Base)
        .find_map(|(target, parts)| tattoo(parts).map(|index| (target, index)))
        .unwrap();
    let (replace, replace_index) = candidates
        .iter()
        .filter(|(target, _)| target.form != SaveFormSelector::Base)
        .find_map(|(target, parts)| tattoo(parts).map(|index| (target, index)))
        .unwrap();
    let remove_part = draft.outfit_parts(remove).unwrap()[remove_index];
    let replace_part = draft.outfit_parts(replace).unwrap()[replace_index];
    let candidate_part = candidates
        .iter()
        .flat_map(|(_, parts)| parts.iter())
        .find(|part| {
            part.body_type == replace_part.body_type && part.cas_part_id != replace_part.part_id
        })
        .unwrap();
    let insert = candidates
        .iter()
        .find(|(target, parts)| {
            target.form == SaveFormSelector::Base
                && target != remove
                && target.sim_id != remove.sim_id
                && target.sim_id != replace.sim_id
                && parts
                    .iter()
                    .all(|part| part.body_type != remove_part.body_type)
        })
        .unwrap()
        .0
        .clone();
    let insert_index = draft.outfit_parts(&insert).unwrap().len();
    let batches = vec![
        OutfitPartEdits {
            target: remove.clone(),
            edits: vec![OutfitPartEdit::Remove {
                index: remove_index,
                expected: remove_part,
            }],
        },
        OutfitPartEdits {
            target: replace.clone(),
            edits: vec![OutfitPartEdit::Replace {
                index: replace_index,
                expected: replace_part,
                part: NativeOutfitPart {
                    part_id: candidate_part.cas_part_id,
                    ..replace_part
                },
            }],
        },
        OutfitPartEdits {
            target: insert,
            edits: vec![OutfitPartEdit::Insert {
                index: insert_index,
                part: remove_part,
            }],
        },
    ];
    draft.apply_outfit_part_edits(0, &batches).unwrap();
    draft.undo(1).unwrap();
    assert!(!draft.is_changed());
    draft.redo(2).unwrap();
    let new_save = output.join("tattoo-transaction.save");
    let receipt = draft.publish_save(&new_save, 3).unwrap();
    assert!(receipt.changed_sims.len() >= 2);
    assert!(SaveDocument::open(&new_save).unwrap().validate().valid);
    check_unchanged_resources(&source, &new_save);
    fs::write(
        output.join("operations.json"),
        serde_json::to_vec_pretty(&batches).unwrap(),
    )
    .unwrap();
    fs::write(
        output.join("receipt.json"),
        serde_json::to_vec_pretty(&receipt).unwrap(),
    )
    .unwrap();
}

#[test]
fn native_appearance_transaction_checks_every_save_sim_before_changes() {
    let fixture = Fixture::new();
    let source = fixture.write("source.save", &original_bytes());
    let save = SaveDocument::open(&source).unwrap();
    let mut draft = save.import_draft(SaveSelection::All).unwrap();
    let from_source = |id, index, pitch: f32| {
        let raw = save.native_sim(id).unwrap();
        let mut revised = raw.to_vec();
        revised.push(9 << 3 | 5);
        revised.extend(pitch.to_le_bytes());
        NativeSimReplacement {
            sim_index: index,
            sim_id: id.0,
            expected_sim_sha256: sha256(raw),
            bytes: revised,
        }
    };
    let one = from_source(FIRST, 0, 0.25);
    let two = from_source(SECOND, 1, 0.50);
    let mut invalid = two.clone();
    invalid.expected_sim_sha256.clear();
    assert!(draft
        .replace_verified_native_sims(0, &[one.clone(), invalid])
        .is_err());
    assert!(!draft.is_changed());
    assert!(!draft.can_undo());
    draft
        .replace_verified_native_sims(0, &[one.clone(), two.clone()])
        .unwrap();
    assert_eq!(draft.revision(), 1);
    assert_eq!(
        draft.native_sims().unwrap(),
        vec![one.bytes.as_slice(), two.bytes.as_slice()]
    );
    draft.undo(1).unwrap();
    assert!(!draft.is_changed());
    assert!(!draft.can_undo());
    draft.redo(2).unwrap();
    let path = fixture.file("whole-appearance-copy.save");
    let receipt = draft.publish_save(&path, 3).unwrap();
    assert_eq!(receipt.changed_sims.len(), 2);
    let reloaded = SaveDocument::open(&path).unwrap();
    assert_eq!(reloaded.native_sim(FIRST).unwrap(), one.bytes);
    assert_eq!(reloaded.native_sim(SECOND).unwrap(), two.bytes);
    check_unchanged_resources(&source, &path);
}
