//! Native process tests for detached appearance branches.
use external_cas_tray::{
    saves::{SaveDocument, SaveId},
    sha256,
    verified_forms::{PinnedFormsExport, FORM_FLAGS},
};
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

const SCHEMA: &str = "external-cas/form-draft-command/1";
const UNKNOWN_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn directory() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join(".local/evidence/form-draft-command");
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let case = root.join(format!("case-{}-{time}", std::process::id()));
    fs::create_dir_all(&case).unwrap();
    case
}

fn invoke(case: &Path, source: &Value, command: Value) -> (bool, Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cas-form-draft"))
        .current_dir(case)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            &serde_json::to_vec(&json!({"schema":SCHEMA,"source":source,"command":command}))
                .unwrap(),
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let envelope: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}\n{}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(envelope["ok"], output.status.success());
    (output.status.success(), envelope)
}

fn ok(case: &Path, source: &Value, command: Value) -> Value {
    let (success, envelope) = invoke(case, source, command);
    assert!(success, "{}", envelope["error"]);
    envelope["result"].clone()
}

fn reject(case: &Path, source: &Value, command: Value, expected: &str) {
    let (success, envelope) = invoke(case, source, command);
    assert!(!success);
    let error = envelope["error"].as_str().unwrap();
    assert!(
        error.contains(expected),
        "expected {expected:?}, got {error:?}"
    );
}

fn archive(result: &Value) -> Value {
    json!({"name":result["output"]["name"],"sha256":result["output"]["sha256"],"revision":result["revision"]})
}

#[test]
fn bad_destinations_are_refused_before_any_input_or_write() {
    let case = directory();
    let source = json!({
        "save":"unavailable.save","save_sha256":UNKNOWN_SHA,
        "export":"unavailable.json","export_sha256":UNKNOWN_SHA,"sim_id":"1",
    });
    for unsafe_name in [
        "../escape.casappearance",
        "nested/new.casappearance",
        "test:stream.casappearance",
        "con.test.casappearance",
        "bad.json",
        "/absolute.casappearance",
    ] {
        reject(
            &case,
            &source,
            json!({
                "op":"branch","form_flag":16,"branch_id":"1".repeat(32),"output":unsafe_name
            }),
            "workspace filename",
        );
    }
    let existing = case.join("existing.casappearance");
    fs::write(&existing, b"existing workspace object").unwrap();
    reject(
        &case,
        &source,
        json!({
            "op":"branch","form_flag":16,"branch_id":"1".repeat(32),"output":"existing.casappearance"
        }),
        "Output already exists",
    );
    assert_eq!(fs::read(existing).unwrap(), b"existing workspace object");
    assert_eq!(fs::read_dir(case).unwrap().count(), 1);
}

fn changed_hue(row: &Value) -> Value {
    let color: SaveId = row["expected"]["color_shift"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    json!({"kind":"channel","channel":"hue","bits":((color.0>>32) as u16)^1})
}

fn raw_fields(payload: &str) -> BTreeMap<String, Box<RawValue>> {
    serde_json::from_str(payload).unwrap()
}

#[test]
#[ignore = "requires the exact retained QA28 save copy and verified seven-form export"]
fn real_qa28_process_edits_every_form_and_restores_one_exact_history() {
    let save_path = env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap();
    let seal_path = env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap();
    let seal_pin = env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
    let case = directory();
    fs::copy(save_path, case.join("original.save")).unwrap();
    fs::copy(seal_path, case.join("reviewed.json")).unwrap();
    let save = SaveDocument::open(case.join("original.save")).unwrap();
    let export = PinnedFormsExport::open(&case.join("reviewed.json"), &seal_pin).unwrap();
    let sim = export.identity().sim_id;
    let verified = export.bind(&save, sim).unwrap();
    let source = json!({
        "save":"original.save","save_sha256":save.summary().revision,
        "export":"reviewed.json","export_sha256":seal_pin,"sim_id":sim,
    });
    let inspected = ok(&case, &source, json!({"op":"inspect"}));
    assert_eq!(
        inspected["forms"]
            .as_array()
            .unwrap()
            .iter()
            .map(|form| form["flag"].as_u64().unwrap() as u32)
            .collect::<Vec<_>>(),
        FORM_FLAGS
    );
    assert_eq!(
        inspected["forms"][4]["native_presence"]["kind"],
        "sealed_only"
    );

    let mut human_rows = Vec::new();
    for flag in FORM_FLAGS {
        let original = ok(
            &case,
            &source,
            json!({
                "op":"branch","form_flag":flag,"branch_id":format!("{flag:032x}"),"output":format!("original-{flag}.casappearance"),
            }),
        );
        let location = archive(&original);
        let restore = ok(&case, &source, json!({"op":"restore","archive":location}));
        let outfits = restore["outfits"].as_array().unwrap();
        if flag == 1 {
            human_rows = outfits
                .iter()
                .flat_map(|outfit| outfit["rows"].as_array().unwrap())
                .cloned()
                .collect();
        }
        let suitable = |row: &Value| !row["expected"]["color_shift"].is_null();
        let edits = if flag == 16 {
            let donor_for = |row: &Value| {
                human_rows.iter().find(|donor| {
                    donor["expected"]["body_type"] == row["expected"]["body_type"]
                        && donor["expected"]["part_id"] != row["expected"]["part_id"]
                })
            };
            let outfit = outfits
                .iter()
                .find(|outfit| {
                    let rows = outfit["rows"].as_array().unwrap();
                    rows.len() > 1
                        && rows.iter().all(suitable)
                        && rows.iter().any(|row| donor_for(row).is_some())
                })
                .unwrap();
            let rows = outfit["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    json!({
                        "part_index":row["part_index"],
                        "part_id":donor_for(row).map(|donor| donor["expected"]["part_id"].clone()),
                        "color":changed_hue(row),
                    })
                })
                .collect::<Vec<_>>();
            json!({"kind":"whole_outfit","outfit":{
                "outfit_index":outfit["outfit_index"],"outfit_id":outfit["outfit_id"],
                "outfit_sha256":outfit["outfit_sha256"],
            },"rows":rows})
        } else {
            let row = outfits
                .iter()
                .flat_map(|outfit| outfit["rows"].as_array().unwrap())
                .find(|row| suitable(row))
                .unwrap();
            json!({"kind":"rows","rows":[{"target":row,"part_id":null,"color":changed_hue(row)}]})
        };
        let review = ok(
            &case,
            &source,
            json!({"op":"review","archive":location,"edits":edits}),
        );
        assert!(!review["affected"].as_array().unwrap().is_empty());
        if flag == 16 {
            let mut different = edits.clone();
            let old = different["rows"][0]["color"]["bits"].as_u64().unwrap();
            different["rows"][0]["color"]["bits"] = json!(old ^ 2);
            reject(
                &case,
                &source,
                json!({"op":"apply","archive":location,"edits":different,
                "review_sha256":review["review_sha256"],"output":"unreviewed.casappearance"}),
                "matching review",
            );
            assert!(!case.join("unreviewed.casappearance").exists());
            let mut bad = location.clone();
            bad["sha256"] = json!(UNKNOWN_SHA);
            reject(
                &case,
                &source,
                json!({"op":"restore","archive":bad}),
                "reviewed digest",
            );
        }
        let edited = ok(
            &case,
            &source,
            json!({"op":"apply","archive":location,"edits":edits,
            "review_sha256":review["review_sha256"],"output":format!("edited-{flag}.casappearance")}),
        );
        assert_eq!(review["affected"], edited["affected"]);
        let head = archive(&edited);
        let rendered = ok(
            &case,
            &source,
            json!({"op":"export","archive":head,
            "format":"typed_payload","output":format!("appearance-{flag}.json")}),
        );
        let raw =
            fs::read_to_string(case.join(rendered["output"]["name"].as_str().unwrap())).unwrap();
        assert_eq!(sha256(raw.as_bytes()), rendered["output"]["sha256"]);
        let initial = &verified
            .forms()
            .iter()
            .find(|form| form.flag == flag)
            .unwrap();
        let before = raw_fields(initial.typed_payload());
        let after = raw_fields(&raw);
        assert_eq!(before.len(), 12);
        for (name, value) in before {
            if name != "__outfits__" {
                assert_eq!(value.get(), after[&name].get(), "{flag} · {name}");
            }
        }
        assert_ne!(initial.typed_payload(), raw);

        if flag == 16 {
            let undo = ok(
                &case,
                &source,
                json!({"op":"undo","archive":head,"output":"spellcaster-undo.casappearance"}),
            );
            let redo = ok(
                &case,
                &source,
                json!({"op":"redo","archive":archive(&undo),"output":"spellcaster-redo.casappearance"}),
            );
            for (result, expected, cursor) in [
                (&undo, initial.typed_payload(), 0),
                (&redo, raw.as_str(), 1),
            ] {
                let name = result["output"]["name"].as_str().unwrap();
                let bytes = fs::read(case.join(name)).unwrap();
                let draft = verified
                    .restore_appearance_branch(&bytes, result["output"]["sha256"].as_str().unwrap())
                    .unwrap();
                assert_eq!(draft.typed_payload().unwrap(), expected);
                assert_eq!(draft.history_position(), (cursor, 1));
            }
            let mut journal = fs::read(case.join("spellcaster-redo.casappearance")).unwrap();
            journal.push(b'\n');
            fs::write(case.join("already-reviewed.casappearance"), &journal).unwrap();
            let copied = ok(
                &case,
                &source,
                json!({"op":"export","archive":{
                "name":"already-reviewed.casappearance","sha256":sha256(&journal),"revision":redo["revision"],
            },"format":"archive","output":"exact-copy.casappearance"}),
            );
            assert_eq!(copied["output"]["sha256"], sha256(&journal));
            assert_eq!(
                fs::read(case.join("exact-copy.casappearance")).unwrap(),
                journal
            );
        }
        let original_file = case.join(format!("original-{flag}.casappearance"));
        assert_eq!(
            sha256(&fs::read(original_file).unwrap()),
            location["sha256"]
        );
    }
    assert_eq!(
        sha256(&fs::read(case.join("original.save")).unwrap()),
        source["save_sha256"]
    );
    assert_eq!(
        sha256(&fs::read(case.join("reviewed.json")).unwrap()),
        source["export_sha256"]
    );
}

fn edit_archive(
    case: &Path,
    source: &Value,
    head: &Value,
    rows: Vec<Value>,
    output: &str,
) -> Value {
    let edits = json!({"kind":"rows","rows":rows});
    let reviewed = ok(
        case,
        source,
        json!({"op":"review","archive":head,"edits":edits}),
    );
    archive(&ok(
        case,
        source,
        json!({"op":"apply","archive":head,"edits":edits,
        "review_sha256":reviewed["review_sha256"],"output":output}),
    ))
}

fn set_packed(target: &Value, word: u64) -> Value {
    json!({"target":target,"color":{"kind":"packed","value":SaveId(word)}})
}

fn get_color(row: &Value) -> u64 {
    row["expected"]["color_shift"]
        .as_str()
        .unwrap()
        .parse::<SaveId>()
        .unwrap()
        .0
}

#[test]
#[ignore = "requires the exact retained QA28 save and its authenticated seven-form export"]
fn qa28_process_rebase_reviews_both_resolutions_and_refuses_stale_pins() {
    let file = env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap();
    let seal = env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap();
    let pin = env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
    let case = directory();
    fs::copy(file, case.join("original.save")).unwrap();
    fs::copy(seal, case.join("reviewed.json")).unwrap();
    let saved = SaveDocument::open(case.join("original.save")).unwrap();
    let export = PinnedFormsExport::open(&case.join("reviewed.json"), &pin).unwrap();
    let id = export.identity().sim_id;
    let verified = export.bind(&saved, id).unwrap();
    let source = json!({
        "save":"original.save","save_sha256":saved.summary().revision,
        "export":"reviewed.json","export_sha256":pin,"sim_id":id
    });
    let branch = |id: &str, output| {
        archive(&ok(
            &case,
            &source,
            json!({
                "op":"branch","form_flag":16,"branch_id":id.repeat(32),"output":output
            }),
        ))
    };
    let current = branch("a", "current-original.casappearance");
    let incoming = branch("b", "incoming-original.casappearance");
    let initial = ok(&case, &source, json!({"op":"restore","archive":current}));
    let native_rows = initial["outfits"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|outfit| outfit["rows"].as_array().unwrap())
        .filter(|row| !row["expected"]["color_shift"].is_null())
        .take(2)
        .collect::<Vec<_>>();
    let [one, two] = native_rows.as_slice() else {
        panic!("QA28 needs two addressable native color rows");
    };
    let word = get_color(one);
    let other_word = get_color(two);
    let current = edit_archive(
        &case,
        &source,
        &current,
        vec![set_packed(one, word ^ 0x1_0000_0010)],
        "current.casappearance",
    );
    let incoming = edit_archive(
        &case,
        &source,
        &incoming,
        vec![
            set_packed(one, word ^ 0x0001_0002_0000_0000),
            set_packed(two, other_word ^ 0x0000_0000_0001_0000),
        ],
        "incoming.casappearance",
    );
    let read_branch = |reference: &Value| {
        let bytes = fs::read(case.join(reference["name"].as_str().unwrap())).unwrap();
        verified
            .restore_appearance_branch(&bytes, reference["sha256"].as_str().unwrap())
            .unwrap()
    };
    let base = read_branch(&current);
    let review = ok(
        &case,
        &source,
        json!({"op":"rebase_review","current":current,"incoming":incoming}),
    );
    assert_eq!(review["rows"].as_array().unwrap().len(), 3);
    assert_eq!(review["conflicts"], 1);
    assert_eq!(review["unresolved"], 1);
    assert_eq!(review["can_apply"], false);
    assert!(review["preview"].is_null());
    let review_pin = review["review_sha256"].as_str().unwrap();
    let choices = |take_hue: bool| {
        review["rows"].as_array().unwrap().iter().map(|row|json!({
            "key":row["key"],"choice":if row["conflict"]==true && !take_hue {"keep_current"}else{"apply_incoming"},
        })).collect::<Vec<_>>()
    };
    let selected_only = review["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["conflict"] == false)
        .map(|row| json!({"key":row["key"],"choice":"apply_incoming"}))
        .collect::<Vec<_>>();
    reject(
        &case,
        &source,
        json!({"op":"rebase_apply","current":current,"incoming":incoming,
        "choices":selected_only,"review_sha256":review_pin,"output":"unresolved.casappearance"}),
        "explicit",
    );
    assert!(!case.join("unresolved.casappearance").exists());
    let kept = ok(
        &case,
        &source,
        json!({"op":"rebase_review","current":current,"incoming":incoming,"choices":choices(false)}),
    );
    let take = ok(
        &case,
        &source,
        json!({"op":"rebase_review","current":current,"incoming":incoming,"choices":choices(true)}),
    );
    assert_eq!(kept["review_sha256"], review_pin);
    assert_eq!(take["review_sha256"], review_pin);
    assert_ne!(
        kept["preview"]["preview_sha256"],
        take["preview"]["preview_sha256"]
    );
    reject(
        &case,
        &source,
        json!({"op":"rebase_apply","current":current,"incoming":incoming,"choices":choices(true),
        "review_sha256":review_pin,"preview_sha256":kept["preview"]["preview_sha256"],"output":"changed-choice.casappearance"}),
        "exact reviewed preview",
    );
    assert!(!case.join("changed-choice.casappearance").exists());
    let mut after = Vec::new();
    for (resolution, choice, expected, label) in [
        (&kept, false, word ^ 0x0001_0001_0000_0010, "keep"),
        (&take, true, word ^ 0x0001_0002_0000_0010, "take"),
    ] {
        let applied = ok(
            &case,
            &source,
            json!({"op":"rebase_apply","current":current,"incoming":incoming,
            "choices":choices(choice),"review_sha256":review_pin,"preview_sha256":resolution["preview"]["preview_sha256"],
            "output":format!("{label}.casappearance")}),
        );
        let result = read_branch(&archive(&applied));
        let unchanged = raw_fields(&base.typed_payload().unwrap());
        let fields = raw_fields(&result.typed_payload().unwrap());
        for (field, value) in unchanged {
            if field != "__outfits__" {
                assert_eq!(value.get(), fields[&field].get());
            }
        }
        assert_eq!(
            sha256(result.raw_outfits()),
            resolution["preview"]["resulting_outfits_sha256"]
        );
        let view = ok(
            &case,
            &source,
            json!({"op":"restore","archive":archive(&applied)}),
        );
        let find_word = |old: &Value| {
            let outfit = old["outfit_index"].as_u64().unwrap() as usize;
            let index = old["part_index"].as_u64().unwrap() as usize;
            get_color(&view["outfits"][outfit]["rows"][index])
        };
        assert_eq!(find_word(one), expected);
        assert_eq!(find_word(two), other_word ^ 0x10000);
        after.push((archive(&applied), result.typed_payload().unwrap()));
    }

    let before_pin = incoming["sha256"].clone();
    let newer_snapshot = ok(&case, &source, json!({"op":"restore","archive":incoming}));
    let outfit = two["outfit_index"].as_u64().unwrap() as usize;
    let row = two["part_index"].as_u64().unwrap() as usize;
    let moved = &newer_snapshot["outfits"][outfit]["rows"][row];
    let changed = edit_archive(
        &case,
        &source,
        &incoming,
        vec![set_packed(moved, get_color(moved) ^ 0x80)],
        "incoming-newer.casappearance",
    );
    reject(
        &case,
        &source,
        json!({"op":"rebase_apply","current":current,"incoming":changed,"choices":choices(true),
        "review_sha256":review_pin,"output":"stale.casappearance"}),
        "review differs",
    );
    assert!(!case.join("stale.casappearance").exists());
    let mut stale = incoming.clone();
    stale["sha256"] = changed["sha256"].clone();
    reject(
        &case,
        &source,
        json!({"op":"rebase_apply","current":current,"incoming":stale,"choices":choices(true),
        "review_sha256":review_pin,"output":"invalid-pin.casappearance"}),
        "reviewed digest",
    );
    assert!(!case.join("invalid-pin.casappearance").exists());
    assert_eq!(
        sha256(&fs::read(case.join("current.casappearance")).unwrap()),
        current["sha256"]
    );
    assert_eq!(
        sha256(&fs::read(case.join("incoming.casappearance")).unwrap()),
        before_pin
    );

    let (rebased, rebased_typed) = after.pop().unwrap();
    let undo = ok(
        &case,
        &source,
        json!({"op":"undo","archive":rebased,"output":"rebase-undo.casappearance"}),
    );
    assert_eq!(
        read_branch(&archive(&undo)).typed_payload().unwrap(),
        base.typed_payload().unwrap()
    );
    let redo = ok(
        &case,
        &source,
        json!({"op":"redo","archive":archive(&undo),"output":"rebase-redo.casappearance"}),
    );
    assert_eq!(
        read_branch(&archive(&redo)).typed_payload().unwrap(),
        rebased_typed
    );
}
