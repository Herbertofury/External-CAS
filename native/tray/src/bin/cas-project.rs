//! Local JSON interface for verified Tray snapshots. Never operates on the game process.
use external_cas_tray::{
    create_project, export_native, read_document, reopen_project, scan_library, sha256,
    MissingColorShiftPolicy, OutfitSlot, ProjectDraft, TrayGroup, TrayProject,
};
use serde_json::{json, Value};
use std::{error::Error, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "cas-project list TRAY | import TRAY GROUP_KEY NEW_PROJECT | inspect PROJECT | slots PROJECT | color PROJECT REVISION SLOT EXPECTED_HEX NEW_HEX NEW_PROJECT | copy-part PROJECT REVISION FROM_SLOT TO_SLOT NEW_PROJECT | export PROJECT REVISION NEW_DIRECTORY";

fn group_key(group: &TrayGroup) -> Result<String> {
    let mut files = Vec::new();
    for file in group.paths() {
        let doc = read_document(&file)?;
        files.push((doc.filename, doc.sha256));
    }
    files.sort_unstable();
    Ok(sha256(&serde_json::to_vec(&files)?))
}

fn selected(path: &str, expected: &str) -> Result<TrayProject> {
    let p = reopen_project(Path::new(path))?;
    if p.manifest_sha256() != expected {
        return Err("The saved revision changed. Inspect it again before continuing.".into());
    }
    if !p.check_source_conflicts().is_empty() {
        return Err(
            "The original Tray files changed or became unavailable. Keep both versions and review."
                .into(),
        );
    }
    Ok(p)
}

fn summary(p: &TrayProject) -> Result<Value> {
    let draft = ProjectDraft::from_project(p)?;
    let sims = draft
        .appearance()?
        .into_iter()
        .map(|sim| {
            let forms = std::iter::once(&sim.base)
                .chain(&sim.occult_forms)
                .map(|f| {
                    json!({"form_index":f.occult_form_index, "occult_type":f.occult_type,
                   "outfits":f.outfits.len(), "appearance_sha256":f.native.sha256})
                })
                .collect::<Vec<_>>();
            json!({"sim_index":sim.sim_index, "sim_id":sim.sim_id.to_string(), "forms":forms,
               "occult_types":sim.occult_types,"current_occult_types":sim.current_occult_types})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"revision":p.manifest_sha256(),"edit_sequence":draft.revision(),
              "sims":sims,"slots":draft.slots()?.len(),"files":p.documents.len(),
              "source_conflicts":p.check_source_conflicts().len(),
              "game_import_verified":false,"original_files_written":false}),
    )
}

fn slot_key(slot: &OutfitSlot) -> Result<String> {
    // Includes form, Sim digest, outfit ID, category, type, index and current part.
    Ok(sha256(&serde_json::to_vec(slot)?))
}

fn find_slot(draft: &ProjectDraft, key: &str) -> Result<OutfitSlot> {
    let mut found = None;
    for slot in draft.slots()? {
        if slot_key(&slot)? == key && found.replace(slot).is_some() {
            return Err("Ambiguous outfit slot. No edit was made.".into());
        }
    }
    found.ok_or_else(|| "The Sim, form, outfit or part changed. Refresh the slot list.".into())
}

fn hex64(s: &str) -> Result<u64> {
    if s.len() != 16 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("A packed color requires exactly 16 hexadecimal digits.".into());
    }
    Ok(u64::from_str_radix(s, 16)?)
}

fn publish(mut draft: ProjectDraft, original: &TrayProject, dest: &str) -> Result<Value> {
    if !draft.can_undo() || !draft.is_changed() {
        return Err("Nothing changed. No new project was created.".into());
    }
    let after: Vec<_> = draft
        .documents()
        .iter()
        .map(|d| (d.filename.clone(), d.sha256.clone()))
        .collect();
    draft.undo(draft.revision())?;
    if draft.is_changed()
        || draft.documents().len() != original.documents.len()
        || !draft
            .documents()
            .iter()
            .zip(&original.documents)
            .all(|(a, b)| a.filename == b.filename && a.bytes() == b.bytes())
    {
        return Err("Undo did not preserve the original bytes.".into());
    }
    draft.redo(draft.revision())?;
    if draft.documents().len() != after.len()
        || !draft
            .documents()
            .iter()
            .zip(&after)
            .all(|(d, (name, hash))| d.filename == *name && d.sha256 == *hash)
    {
        return Err("Redo did not reproduce the requested change.".into());
    }
    let saved = draft.save_as(Path::new(dest))?;
    let verified = reopen_project(&saved.directory)?;
    if verified.documents.len() != draft.documents().len()
        || !verified
            .documents
            .iter()
            .zip(draft.documents())
            .all(|(a, b)| a.filename == b.filename && a.bytes() == b.bytes())
    {
        return Err("The saved project failed exact readback. Keep the previous revision.".into());
    }
    let mut result = summary(&verified)?;
    result["undo_redo_verified"] = json!(true);
    result["reopened_byte_exact"] = json!(true);
    Ok(result)
}

fn execute(args: &[String]) -> Result<Value> {
    match args {
        [cmd] if cmd == "help" || cmd == "--help" => Ok(json!({"usage":USAGE})),
        [cmd, root] if cmd == "list" => {
            let library = scan_library(Path::new(root))?;
            let mut groups = Vec::new();
            for group in &library.groups {
                let complete = group.household_path.is_some() && group.missing.is_empty();
                let key = if complete {
                    Some(group_key(group)?)
                } else {
                    None
                };
                groups.push(json!({"group_key":key, "complete":complete,
                    "files":group.paths().len(),"name":group.metadata.name,
                    "sim_count":group.metadata.declared_family_size}));
            }
            Ok(
                json!({"groups":groups,"issues":library.issues.len(),"files":library.files_observed}),
            )
        }
        [cmd, root, key, dest] if cmd == "import" => {
            let library = scan_library(Path::new(root))?;
            let mut matched = None;
            for group in &library.groups {
                if group.household_path.is_some()
                    && group.missing.is_empty()
                    && group_key(group)? == *key
                    && matched.replace(group).is_some()
                {
                    return Err("The source identifies more than one household.".into());
                }
            }
            let group = matched
                .ok_or("The selected group is incomplete or changed. Refresh the library.")?;
            let saved = create_project(group, Path::new(dest))?;
            let mut observed = saved
                .documents
                .iter()
                .map(|d| (d.filename.clone(), d.sha256.clone()))
                .collect::<Vec<_>>();
            observed.sort_unstable();
            if sha256(&serde_json::to_vec(&observed)?) != *key {
                return Err(
                    "The source changed during import. Inspect the isolated copy before use."
                        .into(),
                );
            }
            summary(&saved)
        }
        [cmd, p] if cmd == "inspect" => summary(&reopen_project(Path::new(p))?),
        [cmd, p] if cmd == "slots" => {
            let project = reopen_project(Path::new(p))?;
            let draft = ProjectDraft::from_project(&project)?;
            let mut slots = Vec::new();
            for color in draft.color_shifts()? {
                let s = &color.slot;
                slots.push(json!({"slot":slot_key(s)?, "sim_id":s.sim_id.to_string(),
                    "sim_index":s.sim_index,"form_index":s.occult_form_index,
                    "outfit_index":s.outfit_index, "outfit_id":s.outfit_id.to_string(),
                    "category":s.category.to_string(),"part_index":s.part_index,
                    "body_type":s.body_type,"part_id":format!("{:016X}",s.part_id),
                    "color":color.value.map(|v|format!("{v:016X}")),"storage":color.storage}));
            }
            Ok(json!({"revision":project.manifest_sha256(),"slots":slots}))
        }
        [cmd, p, rev, key, expected, new, dest] if cmd == "color" => {
            let project = selected(p, rev)?;
            let mut draft = ProjectDraft::from_project(&project)?;
            let slot = find_slot(&draft, key)?;
            let (old, policy) = if expected == "absent" {
                (None, MissingColorShiftPolicy::MaterializeNeutralOthers)
            } else {
                (
                    Some(hex64(expected)?),
                    MissingColorShiftPolicy::RequireExisting,
                )
            };
            draft.apply_color_shift(draft.revision(), &slot, old, hex64(new)?, policy)?;
            publish(draft, &project, dest)
        }
        [cmd, p, rev, from, to, dest] if cmd == "copy-part" => {
            let project = selected(p, rev)?;
            let mut draft = ProjectDraft::from_project(&project)?;
            let (src, dst) = (find_slot(&draft, from)?, find_slot(&draft, to)?);
            draft.apply_slot(draft.revision(), &dst, src.part_id, src.body_type)?;
            publish(draft, &project, dest)
        }
        [cmd, p, rev, dest] if cmd == "export" => {
            let project = selected(p, rev)?;
            let receipt = export_native(&project, Path::new(dest))?;
            Ok(
                json!({"revision":rev,"export":receipt,"original_files_written":false,
                      "game_import_verified":false,"portraits_regenerated":false}),
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match execute(&args) {
        Ok(result) => println!("{}", json!({"ok":true,"result":result})),
        Err(e) => {
            eprintln!("{}", json!({"ok":false,"error":e.to_string()}));
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_color_width_and_unsigned_top_bit() {
        assert_eq!(hex64("FFFFFFFFFFFFFFFF").unwrap(), u64::MAX);
        assert_eq!(hex64("0000000000000012").unwrap(), 18);
        for invalid in [
            "0",
            "f",
            "-FFFFFFFFFFFFFFF",
            "+FFFFFFFFFFFFFFF",
            "FFFFFFFFFFFFFFFFF",
            "000000000000000g",
        ] {
            assert!(hex64(invalid).is_err());
        }
    }
    #[test]
    fn slot_keys_cannot_cross_form_sim_outfit_or_payload() {
        let a = OutfitSlot {
            sim_index: 0,
            sim_id: u64::MAX,
            occult_form_index: None,
            outfit_index: 0,
            outfit_id: u64::MAX,
            category: 0,
            part_index: 2,
            body_type: 1,
            part_id: 7,
            native_sim_sha256: "0".repeat(64),
        };
        let key = slot_key(&a).unwrap();
        for updated in [
            OutfitSlot {
                sim_id: 3,
                ..a.clone()
            },
            OutfitSlot {
                occult_form_index: Some(0),
                ..a.clone()
            },
            OutfitSlot {
                outfit_id: 445,
                ..a.clone()
            },
            OutfitSlot {
                native_sim_sha256: "1".repeat(64),
                ..a.clone()
            },
        ] {
            assert_ne!(key, slot_key(&updated).unwrap());
        }
    }
}
