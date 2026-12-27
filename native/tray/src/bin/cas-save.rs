//! JSON command-line interface for offline DBPF save copies.

use external_cas_tray::saves::{
    browse_saves, SaveDocument, SaveEdit, SaveFormSelector, SaveId, SaveSelection,
    SaveSlotSelection, SAVE_API_VERSION,
};
use external_cas_tray::sha256;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "cas-save browse DIRECTORY | inspect SAVE | search SAVE QUERY | sim SAVE SIM_ID | native-sim SAVE SIM_ID | draft-inspect SAVE [all | sim SIM_ID | household HOUSEHOLD_ID | sims SIM_ID ...] | compare BEFORE AFTER | validate SAVE | copy SOURCE NEW_OUTPUT SAVE_REVISION | edit SOURCE NEW_OUTPUT SAVE_REVISION PATCH_JSON | edit-batch SOURCE NEW_OUTPUT SAVE_REVISION PATCH_JSON | copy-part SOURCE NEW_OUTPUT SAVE_REVISION SLOTS_JSON";
const MAX_PATCH_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PartCopy {
    from: SaveSlotSelection,
    to: SaveSlotSelection,
}

fn string(argument: &OsStr) -> Result<&str> {
    argument
        .to_str()
        .ok_or_else(|| "Expected a Unicode argument".into())
}

fn read_patch<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_PATCH_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PATCH_BYTES {
        return Err("Patch JSON exceeds 4 MiB".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn parse_selection(args: &[OsString]) -> Result<SaveSelection> {
    Ok(match args {
        [] => SaveSelection::All,
        [scope] if scope == "all" => SaveSelection::All,
        [scope, id] if scope == "sim" => SaveSelection::Sim(string(id)?.parse()?),
        [scope, id] if scope == "household" => SaveSelection::Household(string(id)?.parse()?),
        [scope, ids @ ..] if scope == "sims" && !ids.is_empty() => SaveSelection::Sims(
            ids.iter()
                .map(|id| Ok(string(id)?.parse()?))
                .collect::<Result<_>>()?,
        ),
        _ => return Err(format!("Invalid draft selection. {USAGE}").into()),
    })
}

fn draft_inspect(document: &SaveDocument, selection: SaveSelection) -> Result<Value> {
    let draft = document.import_draft(selection)?;
    let appearance = draft.appearance()?;
    let slots = draft
        .slot_view()
        .map(|slot| {
            let form = match slot.occult_form_index {
                None => SaveFormSelector::Base,
                Some(index) => SaveFormSelector::Occult {
                    index,
                    occult_type: appearance[slot.sim_index].occult_forms[index].occult_type,
                },
            };
            SaveSlotSelection {
                sim_id: SaveId(slot.sim_id),
                expected_sim_revision: slot.native_sim_sha256.clone(),
                form,
                outfit_id: SaveId(slot.outfit_id),
                part_index: slot.part_index,
                body_type: slot.body_type,
                cas_part_id: SaveId(slot.part_id),
            }
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "source": draft.save_source(),
        "draft_revision": draft.revision(),
        "slots": slots,
    }))
}

fn run(arguments: &[OsString]) -> Result<Value> {
    let Some((command, args)) = arguments.split_first() else {
        return Ok(json!({"schema_version": SAVE_API_VERSION, "usage": USAGE}));
    };
    let result = match (string(command)?, args) {
        ("help" | "--help" | "-h", []) => {
            json!({"schema_version": SAVE_API_VERSION, "usage": USAGE})
        }
        ("browse", [directory]) => serde_json::to_value(browse_saves(directory)?)?,
        ("inspect", [source]) => serde_json::to_value(SaveDocument::open(source)?.summary())?,
        ("search", [source, query]) => {
            serde_json::to_value(SaveDocument::open(source)?.search(string(query)?))?
        }
        ("sim", [source, id]) => {
            serde_json::to_value(SaveDocument::open(source)?.sim(string(id)?.parse()?)?)?
        }
        ("native-sim", [source, id]) => {
            let document = SaveDocument::open(source)?;
            let id: SaveId = string(id)?.parse()?;
            let bytes = document.native_sim(id)?;
            json!({
                "save_revision": document.summary().revision,
                "sim_id": id,
                "sim_revision": sha256(bytes),
                "encoding": "protobuf_byte_array",
                "bytes": bytes,
            })
        }
        ("draft-inspect", [source, args @ ..]) => {
            draft_inspect(&SaveDocument::open(source)?, parse_selection(args)?)?
        }
        ("compare", [before, after]) => {
            let before = SaveDocument::open(before)?;
            let after = SaveDocument::open(after)?;
            serde_json::to_value(before.compare(&after))?
        }
        ("validate", [source]) => serde_json::to_value(SaveDocument::open(source)?.validate())?,
        ("copy", [source, output, revision]) => {
            serde_json::to_value(SaveDocument::open(source)?.copy_to(output, string(revision)?)?)?
        }
        ("edit", [source, output, revision, patch]) => {
            let edit = read_patch(Path::new(patch))?;
            serde_json::to_value(SaveDocument::open(source)?.edit_to(
                output,
                string(revision)?,
                &edit,
            )?)?
        }
        ("edit-batch", [source, output, revision, patch]) => {
            let edits: Vec<SaveEdit> = read_patch(Path::new(patch))?;
            serde_json::to_value(SaveDocument::open(source)?.edit_batch_to(
                output,
                string(revision)?,
                &edits,
            )?)?
        }
        ("copy-part", [source, output, revision, patch]) => {
            let copy: PartCopy = read_patch(Path::new(patch))?;
            let document = SaveDocument::open(source)?;
            if document.summary().revision != string(revision)? {
                return Err("Save revision changed; reopen the source and review the edit".into());
            }
            let selection = if copy.from.sim_id == copy.to.sim_id {
                SaveSelection::Sim(copy.from.sim_id)
            } else {
                SaveSelection::Sims(vec![copy.from.sim_id, copy.to.sim_id])
            };
            let mut draft = document.import_draft(selection)?;
            let from = draft.resolve_save_slot(&copy.from)?;
            let to = draft.resolve_save_slot(&copy.to)?;
            draft.copy_outfit_part(draft.revision(), &from, &to)?;
            serde_json::to_value(draft.publish_save(Path::new(output), draft.revision())?)?
        }
        _ => return Err(format!("Invalid arguments. {USAGE}").into()),
    };
    Ok(result)
}

fn main() -> ExitCode {
    let (response, status) = match run(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(result) => (json!({"ok": true, "result": result}), ExitCode::SUCCESS),
        Err(error) => (
            json!({"ok": false, "error": error.to_string()}),
            ExitCode::FAILURE,
        ),
    };
    let mut stdout = io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &response).is_err() || stdout.write_all(b"\n").is_err() {
        return ExitCode::FAILURE;
    }
    status
}
