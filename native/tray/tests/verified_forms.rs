use external_cas_tray::{
    saves::{SaveDocument, SaveId},
    sculpt_edit::PackedColorChannel,
    sha256,
    verified_forms::{
        draft::{ColorEdit, RowEdit},
        NativePresence, PinnedFormsExport, FORM_FLAGS,
    },
};
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

fn reseal(mut json: Value) -> Vec<u8> {
    json.as_object_mut().unwrap().remove("revision");
    json["revision"] = json!(sha256(&serde_json::to_vec(&json).unwrap()));
    serde_json::to_vec(&json).unwrap()
}

#[test]
#[ignore = "requires the approved private QA28 export and copied native save"]
fn actual_qa28_seal_binds_and_preserves_the_absent_spellcaster() {
    let path = PathBuf::from(std::env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap());
    let save_path = PathBuf::from(std::env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap());
    let expected = std::env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
    let original = fs::read(&path).unwrap();
    let receipt = PinnedFormsExport::open(&path, &expected).unwrap();
    let pinned_sim = receipt.identity().sim_id;
    let save = SaveDocument::open(&save_path).unwrap();
    let verified = receipt.bind(&save, pinned_sim).unwrap();
    assert_eq!(
        verified
            .forms()
            .iter()
            .map(|form| form.flag)
            .collect::<Vec<_>>(),
        FORM_FLAGS
    );
    let spellcaster = &verified.forms()[4];
    assert_eq!(spellcaster.native_presence, NativePresence::SealedOnly);
    assert_eq!(spellcaster.wrapper_current_kind, 16);
    assert!(spellcaster
        .outfits
        .iter()
        .any(|item| item.parts.iter().any(|part| part.color_shift.is_some())));

    assert!(PinnedFormsExport::parse(&original, &"b".repeat(64)).is_err());
    assert!(PinnedFormsExport::parse(&original, &expected)
        .unwrap()
        .bind(&save, SaveId(pinned_sim.0 ^ 1))
        .is_err());
    // A different whole-file revision with the exact same native SimData
    // cannot inherit the seal. Use only a generated private copy.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/evidence/verified-forms-receiver")
        .join(format!("changed-{}-{stamp}.save", std::process::id()));
    fs::create_dir_all(scratch.parent().unwrap()).unwrap();
    let mut staged = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&scratch)
        .unwrap();
    staged.write_all(&fs::read(&save_path).unwrap()).unwrap();
    staged
        .write_all(b"independent whole-file drift fixture")
        .unwrap();
    drop(staged);
    let changed = SaveDocument::open(&scratch);
    fs::remove_file(&scratch).unwrap();
    let changed = changed.unwrap();
    assert_eq!(
        changed.native_sim(pinned_sim).unwrap(),
        save.native_sim(pinned_sim).unwrap()
    );
    assert!(PinnedFormsExport::parse(&original, &expected)
        .unwrap()
        .bind(&changed, pinned_sim)
        .is_err());

    let mut raw: BTreeMap<String, Box<RawValue>> = serde_json::from_slice(&original).unwrap();
    let mut source: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(raw["source_proof"].get()).unwrap();
    let wrong_guid = save.native_guid().unwrap().0 ^ 1;
    source.insert(
        "save_guid".into(),
        RawValue::from_string(format!("\"{wrong_guid}\"")).unwrap(),
    );
    raw.insert(
        "source_proof".into(),
        RawValue::from_string(serde_json::to_string(&source).unwrap()).unwrap(),
    );
    raw.remove("revision");
    let revision = sha256(&serde_json::to_vec(&raw).unwrap());
    raw.insert(
        "revision".into(),
        RawValue::from_string(format!("\"{revision}\"")).unwrap(),
    );
    let wrong = serde_json::to_vec(&raw).unwrap();
    assert!(PinnedFormsExport::parse(&wrong, &sha256(&wrong))
        .unwrap()
        .bind(&save, pinned_sim)
        .is_err());

    let original_json: Value = serde_json::from_slice(&original).unwrap();
    let original_guid_claim = original_json
        .pointer("/source_proof/native_save_guid_verified")
        .unwrap()
        .as_bool()
        .unwrap();
    for (path, value) in [
        ("/edit_authority", json!(true)),
        (
            "/source_proof/native_save_guid_verified",
            json!(!original_guid_claim),
        ),
        ("/forms/16/raw_outfits/sha256", json!("0".repeat(64))),
        (
            "/forms/16/wrapper_flags/fields/current_occult_types/value",
            json!("2"),
        ),
    ] {
        let mut changed = original_json.clone();
        *changed.pointer_mut(path).unwrap() = value;
        let dirty = reseal(changed);
        assert!(
            PinnedFormsExport::parse(&dirty, &sha256(&dirty)).is_err(),
            "{path}"
        );
    }
    assert_eq!(
        sha256(&fs::read(&save_path).unwrap()),
        verified.identity().save_sha256
    );
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
#[ignore = "requires exact copied QA28 save and its pinned complete seal"]
fn actual_qa28_seal_only_branch_edits_one_batch_and_all_and_replays_exactly() {
    let path = PathBuf::from(std::env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap());
    let save_path = PathBuf::from(std::env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap());
    let pin = std::env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
    let save = SaveDocument::open(&save_path).unwrap();
    let export = PinnedFormsExport::open(&path, &pin).unwrap();
    let owner = export.identity().sim_id;
    let verified = export.bind(&save, owner).unwrap();
    let spellcaster = verified
        .forms()
        .iter()
        .find(|form| form.flag == 16)
        .unwrap();
    assert_eq!(spellcaster.native_presence, NativePresence::SealedOnly);
    let human = verified.branch_appearance(1, &"1".repeat(32)).unwrap();
    let mut draft = verified.branch_appearance(16, &"2".repeat(32)).unwrap();
    let pristine = draft.raw_outfits().to_vec();
    let origin_revision = draft.revision().to_owned();
    let original_fields = draft.typed_payload().unwrap();
    let rows = draft.outfits().unwrap();
    let donor_rows = human
        .outfits()
        .unwrap()
        .into_iter()
        .flat_map(|outfit| outfit.rows)
        .collect::<Vec<_>>();
    let target = rows
        .iter()
        .flat_map(|outfit| &outfit.rows)
        .find(|row| {
            donor_rows.iter().any(|incoming| {
                incoming.expected.body_type == row.expected.body_type
                    && incoming.expected.part_id != row.expected.part_id
            })
        })
        .unwrap()
        .clone();
    let incoming = donor_rows
        .into_iter()
        .find(|incoming| {
            incoming.expected.body_type == target.expected.body_type
                && incoming.expected.part_id != target.expected.part_id
        })
        .unwrap();
    let one = draft
        .preview_outfit_edits(
            &origin_revision,
            &[RowEdit {
                target: target.clone(),
                part_id: Some(SaveId(incoming.expected.part_id)),
                color: None,
            }],
        )
        .unwrap();
    assert_eq!(one.affected().len(), 1);
    assert_eq!(
        one.affected()[0].result.color_shift,
        target.expected.color_shift
    );
    assert_eq!(one.affected()[0].result.layer_id, target.expected.layer_id);
    assert_eq!(
        one.affected()[0].result.object_id,
        target.expected.object_id
    );
    let stale = one.clone();
    draft.apply_outfit_plan(one).unwrap();
    let after_one = draft.raw_outfits().to_vec();
    let edits = |draft: &external_cas_tray::verified_forms::draft::AppearanceDraft| {
        draft
            .outfits()
            .unwrap()
            .into_iter()
            .flat_map(|outfit| outfit.rows)
            .filter_map(|target| {
                let bits = (target.expected.color_shift? >> 32) as u16 ^ 1;
                Some(RowEdit {
                    target,
                    part_id: None,
                    color: Some(ColorEdit::Channel {
                        channel: PackedColorChannel::Hue,
                        bits,
                    }),
                })
            })
            .collect::<Vec<_>>()
    };
    let batch = edits(&draft).into_iter().take(2).collect::<Vec<_>>();
    assert_eq!(batch.len(), 2);
    let plan = draft
        .preview_outfit_edits(draft.revision(), &batch)
        .unwrap();
    for change in plan.affected() {
        let before = change.target.expected;
        assert_eq!(
            change.result.color_shift.unwrap() ^ before.color_shift.unwrap(),
            1 << 32
        );
        assert_eq!(change.result.part_id, before.part_id);
        assert_eq!(change.result.object_id, before.object_id);
        assert_eq!(change.result.layer_id, before.layer_id);
    }
    draft.apply_outfit_plan(plan).unwrap();
    let all = edits(&draft);
    assert!(all.len() > 2);
    let plan = draft.preview_outfit_edits(draft.revision(), &all).unwrap();
    assert_eq!(plan.affected().len(), all.len());
    draft.apply_outfit_plan(plan).unwrap();
    let amended = draft.raw_outfits().to_vec();
    draft.undo(&draft.revision().to_owned()).unwrap();
    draft.undo(&draft.revision().to_owned()).unwrap();
    assert_eq!(draft.raw_outfits(), after_one);
    draft.undo(&draft.revision().to_owned()).unwrap();
    assert_eq!(draft.raw_outfits(), pristine);
    assert!(draft.apply_outfit_plan(stale).is_err());
    draft.redo(&draft.revision().to_owned()).unwrap();
    let archive = draft.archive_bytes().unwrap();
    let mut reopened = verified
        .restore_appearance_branch(&archive, &sha256(&archive))
        .unwrap();
    assert_eq!(reopened.history_position(), (1, 3));
    assert_eq!(reopened.raw_outfits(), after_one);
    reopened.redo(&reopened.revision().to_owned()).unwrap();
    reopened.redo(&reopened.revision().to_owned()).unwrap();
    assert_eq!(reopened.raw_outfits(), amended);
    assert!(verified
        .restore_appearance_branch(&archive, &"0".repeat(64))
        .is_err());
    let typed =
        |value: &str| serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(value).unwrap();
    let before = typed(&original_fields);
    let after = typed(&reopened.typed_payload().unwrap());
    assert_eq!(before.len(), 12);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    for (field, bytes) in &before {
        if field != "__outfits__" {
            assert_eq!(bytes.get(), after[field].get(), "{field}");
        }
    }
    assert_eq!(spellcaster.raw_outfits(), pristine);
    assert_eq!(human.raw_outfits(), verified.forms()[0].raw_outfits());
    assert_eq!(sha256(&fs::read(&path).unwrap()), pin);
    assert_eq!(
        sha256(&fs::read(&save_path).unwrap()),
        verified.identity().save_sha256
    );
}
