//! Standalone snapshots of an exact game-owned native SimData capture.

use super::{
    external_destination, invalid, read_stable_with_limit, sha256, ProjectDraft, Result, TrayError,
    MAX_FILE_BYTES,
};
use crate::saves::SaveId;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: &[u8; 8] = b"CASDRAFT";
pub const LIVE_DRAFT_VERSION: u32 = 1;
const HEADER_BYTES: usize = 24;
const MAX_METADATA_BYTES: usize = 16 * 1024;
const MAX_COPY_BYTES: u64 = 2 * MAX_FILE_BYTES + MAX_METADATA_BYTES as u64 + HEADER_BYTES as u64;

/// The exact accepted Apex history node owning this captured SimData.
/// Save GUID names its origin. This pin conveys no permission to any save.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveDraftSource {
    pub sim_id: SaveId,
    pub save_guid: SaveId,
    pub history_lane: String,
    pub history_node: String,
    pub native_sha256: String,
}

impl LiveDraftSource {
    pub(crate) fn verify_original(&self, original: &[u8]) -> Result<()> {
        if self.sim_id.0 == 0
            || self.save_guid.0 == 0
            || !lower_hex(&self.native_sha256, 64)
            || !lower_hex(&self.history_node, 32)
            || !self.valid_lane()
        {
            return Err(invalid(
                "Live capture provenance does not identify an exact owner and history node",
            ));
        }
        if original.is_empty() || original.len() as u64 > MAX_FILE_BYTES {
            return Err(invalid(
                "Live SimData capture exceeds the supported native extent",
            ));
        }
        if sha256(original) != self.native_sha256 {
            return Err(TrayError::Conflict(
                "Live SimData bytes do not match their accepted capture digest".into(),
            ));
        }
        Ok(())
    }

    fn valid_lane(&self) -> bool {
        if self.history_lane.len() > 160 {
            return false;
        }
        let mut parts = self.history_lane.split(':');
        let (Some(guid), Some(slot), Some(sim), Some(form)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Some(slot) = decimal(slot).and_then(|n| u32::try_from(n).ok()) else {
            return false;
        };
        if decimal(guid) != Some(self.save_guid.0)
            || decimal(sim) != Some(self.sim_id.0)
            || decimal(form)
                .and_then(|value| u32::try_from(value).ok())
                .is_none()
        {
            return false;
        }
        if matches!(slot, 0 | u32::MAX) {
            let pid = parts
                .next()
                .and_then(|runtime| runtime.strip_prefix("runtime-"))
                .and_then(decimal)
                .and_then(|value| u32::try_from(value).ok());
            if pid.unwrap_or_default() == 0 {
                return false;
            }
        }
        parts.next() == Some("full-appearance-v1") && parts.next().is_none()
    }
}

fn decimal(value: &str) -> Option<u64> {
    if value.is_empty()
        || (value.len() > 1 && value.starts_with('0'))
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok()
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveDraftReceipt {
    pub version: u32,
    pub revision: u64,
    pub sim_id: SaveId,
    pub original_sha256: String,
    pub native_sha256: String,
    pub file_sha256: String,
    pub destination: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    source: LiveDraftSource,
    revision: u64,
    current_sha256: String,
}

fn checked_path(path: &Path) -> Result<PathBuf> {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Expected one local Live draft filename"))?;
    if filename
        .chars()
        .any(|c| c.is_control() || ":*?\"<>|".contains(c))
    {
        return Err(invalid("Invalid standalone Live draft filename"));
    }
    let stem = filename
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_lowercase();
    if [
        "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
        "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8",
        "lpt9",
    ]
    .contains(&stem.as_str())
    {
        return Err(invalid("Choose a regular standalone Live draft filename"));
    }
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("casdraft"))
        || path.components().any(|part| match part {
            Component::Normal(value) => {
                let value = value.to_string_lossy().to_ascii_lowercase();
                matches!(
                    value.as_str(),
                    "electronic arts" | "mods" | "tray" | "saves"
                ) || value.starts_with("the sims 4")
            }
            Component::Prefix(prefix) => matches!(
                prefix.kind(),
                std::path::Prefix::UNC(_, _) | std::path::Prefix::VerbatimUNC(_, _)
            ),
            _ => false,
        })
    {
        return Err(invalid(
            "Choose a .casdraft file in an isolated local workspace",
        ));
    }
    external_destination(path)
}

/// Open an independent native draft. Both payloads, the owner, protected
/// native fields and exact persisted revision are verified before use.
pub fn open_live_draft(path: &Path) -> Result<ProjectDraft> {
    let path = checked_path(path)?;
    decode(&read_stable_with_limit(&path, MAX_COPY_BYTES)?)
}

fn decode(bytes: &[u8]) -> Result<ProjectDraft> {
    let Some(header) = bytes.get(..HEADER_BYTES) else {
        return Err(invalid("Incomplete native draft header"));
    };
    let number = |start| u32::from_le_bytes(header[start..start + 4].try_into().unwrap());
    if &header[..8] != MAGIC || number(8) != LIVE_DRAFT_VERSION {
        return Err(invalid("Unsupported standalone Live draft format"));
    }
    let meta_len = number(12) as usize;
    let original_len = number(16) as usize;
    let current_len = number(20) as usize;
    if meta_len == 0
        || meta_len > MAX_METADATA_BYTES
        || original_len == 0
        || original_len as u64 > MAX_FILE_BYTES
        || current_len as u64 > MAX_FILE_BYTES
    {
        return Err(invalid(
            "Standalone Live draft contains invalid native extents",
        ));
    }
    let end_of_meta = HEADER_BYTES + meta_len;
    let end_of_original = end_of_meta + original_len;
    if end_of_original + current_len != bytes.len() {
        return Err(invalid(
            "Standalone Live draft contains trailing or missing bytes",
        ));
    }
    let manifest: Manifest =
        serde_json::from_slice(&bytes[HEADER_BYTES..end_of_meta]).map_err(|error| {
            invalid(format!(
                "Standalone Live draft metadata is invalid. {error}"
            ))
        })?;
    let original = &bytes[end_of_meta..end_of_original];
    let current = if current_len == 0 {
        original
    } else {
        &bytes[end_of_original..]
    };
    if !lower_hex(&manifest.current_sha256, 64) || sha256(current) != manifest.current_sha256 {
        return Err(invalid("Standalone Live draft current digest differs"));
    }
    ProjectDraft::recover_live_revision(
        manifest.source,
        original.to_vec(),
        current.to_vec(),
        manifest.revision,
    )
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(1);

struct Stage(PathBuf);

impl Stage {
    fn new(parent: &Path) -> Result<(Self, File)> {
        for _ in 0..32 {
            let serial = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".live-draft-{}-{serial}.casdraft",
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((Self(path), file)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(invalid(
            "Could not reserve a private Live draft staging file",
        ))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl ProjectDraft {
    /// Publish a verified new standalone copy of this exact Live revision.
    pub fn publish_live_draft(
        &self,
        path: &Path,
        expected_revision: u64,
    ) -> Result<LiveDraftReceipt> {
        self.require_revision(expected_revision)?;
        let source = self
            .live_source()
            .ok_or_else(|| invalid("Choose a standalone Live draft"))?;
        let original = self
            .original_live_sim()
            .ok_or_else(|| invalid("The original Live payload is absent"))?;
        let records = self.native_sims()?;
        let [current] = records.as_slice() else {
            return Err(invalid("A standalone Live draft must own exactly one Sim"));
        };
        let destination = checked_path(path)?;
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                return Err(TrayError::Conflict(
                    "Live draft destination already exists".into(),
                ))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let manifest = Manifest {
            source: source.clone(),
            revision: expected_revision,
            current_sha256: sha256(current),
        };
        let meta = serde_json::to_vec(&manifest).map_err(|error| invalid(error.to_string()))?;
        let changed = if original == *current { &[] } else { *current };
        let mut bytes =
            Vec::with_capacity(HEADER_BYTES + meta.len() + original.len() + changed.len());
        bytes.extend_from_slice(MAGIC);
        for width in [
            LIVE_DRAFT_VERSION,
            meta.len() as u32,
            original.len() as u32,
            changed.len() as u32,
        ] {
            bytes.extend_from_slice(&width.to_le_bytes());
        }
        bytes.extend_from_slice(&meta);
        bytes.extend_from_slice(original);
        bytes.extend_from_slice(changed);
        let (stage, mut file) = Stage::new(destination.parent().unwrap())?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if read_stable_with_limit(&stage.0, MAX_COPY_BYTES)? != bytes {
            return Err(invalid(
                "Standalone Live draft failed exact staged readback",
            ));
        }
        let reloaded = decode(&bytes)?;
        if reloaded.live_source() != Some(source)
            || reloaded.revision() != expected_revision
            || reloaded.original_live_sim() != Some(original)
            || reloaded.native_sims()? != records
        {
            return Err(invalid(
                "Standalone Live draft failed native revision readback",
            ));
        }
        fs::hard_link(&stage.0, &destination)?;
        if read_stable_with_limit(&destination, MAX_COPY_BYTES)? != bytes {
            return Err(invalid(
                "The published Live draft differs from the staged copy. Inspect the destination.",
            ));
        }
        Ok(LiveDraftReceipt {
            version: LIVE_DRAFT_VERSION,
            revision: expected_revision,
            sim_id: source.sim_id,
            original_sha256: source.native_sha256.clone(),
            native_sha256: manifest.current_sha256,
            file_sha256: sha256(&bytes),
            destination,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        part_edit::{OutfitEditTarget, OutfitPartEdit, OutfitPartEdits},
        quick_sync::{review, Selection},
        saves::SaveFormSelector,
        sculpt_edit::{
            inspect_sculpt_fields, ModifierGroup, SculptChange, SculptPatch, SculptPath,
            SculptScope, SculptValue,
        },
        MissingColorShiftPolicy, NativeMessage, OutfitSlot,
    };
    use serde_json::Value;

    fn env_path(key: &str) -> PathBuf {
        let path = PathBuf::from(std::env::var_os(key).unwrap_or_else(|| panic!("Set {key}")));
        assert!(path.is_absolute());
        path
    }

    fn read_evidence(key: &str) -> (PathBuf, String, Value) {
        let path = env_path(key);
        let bytes = fs::read(&path).unwrap();
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["ok"], true);
        (path, sha256(&bytes), document)
    }

    fn decode64(text: &str) -> Vec<u8> {
        let symbol = |byte| match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => 0,
            _ => panic!("Invalid base64 in the retained capture"),
        };
        assert_eq!(text.len() % 4, 0);
        let mut decoded = Vec::new();
        for (index, quad) in text.as_bytes().chunks_exact(4).enumerate() {
            let [a, b, c, d] = <[u8; 4]>::try_from(quad).unwrap();
            assert!(a != b'=' && b != b'=');
            if c == b'=' || d == b'=' {
                assert_eq!((index + 1) * 4, text.len());
            }
            let [a, b, vc, vd] = [a, b, c, d].map(symbol);
            decoded.push(a << 2 | b >> 4);
            if c != b'=' {
                decoded.push(b << 4 | vc >> 2);
            } else {
                assert_eq!(d, b'=');
                assert_eq!(b & 15, 0);
            }
            if d != b'=' {
                decoded.push(vc << 6 | vd);
            } else {
                assert_eq!(vc & 3, 0);
            }
        }
        decoded
    }

    fn slate() -> PathBuf {
        let root = env_path("EXTERNAL_CAS_LIVE_DRAFT_SCRATCH");
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        assert!(
            root.starts_with(checkout.join(".local"))
                && !root.components().any(|part| part == Component::ParentDir)
        );
        fs::create_dir_all(&root).unwrap();
        let serial = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("native-capture-{}-{serial}", std::process::id()));
        fs::create_dir(&path).unwrap();
        path
    }

    fn current(draft: &ProjectDraft) -> &[u8] {
        draft.native_sims().unwrap()[0]
    }

    fn untouched<'a>(message: &'a NativeMessage, except: &[u32]) -> Vec<&'a [u8]> {
        message
            .fields
            .iter()
            .filter(|field| !except.contains(&field.number))
            .map(|field| message.encoded(field).unwrap())
            .collect()
    }

    fn slot(
        draft: &ProjectDraft,
        outfit_id: SaveId,
        outfit: usize,
        part: usize,
        body: u32,
    ) -> OutfitSlot {
        draft
            .slot_view()
            .find(|row| {
                row.occult_form_index.is_none()
                    && row.outfit_id == outfit_id.0
                    && row.outfit_index == outfit
                    && row.part_index == part
                    && row.body_type == body
            })
            .unwrap()
            .clone()
    }

    fn shift(draft: &ProjectDraft, selected: &OutfitSlot) -> Option<u64> {
        draft
            .color_shifts()
            .unwrap()
            .into_iter()
            .find(|row| &row.slot == selected)
            .unwrap()
            .value
    }

    fn set_shift(draft: &mut ProjectDraft, selected: &OutfitSlot, before: u64, after: u64) {
        draft
            .apply_color_shift(
                draft.revision(),
                selected,
                Some(before),
                after,
                MissingColorShiftPolicy::RequireExisting,
            )
            .unwrap();
    }

    #[test]
    #[ignore = "requires the retained native Apex capture and its accepted outfit readback"]
    fn qualifies_retained_live_simdata_editing_and_independent_reopen() {
        let root = slate();
        let (capture_path, capture_pin, capture) =
            read_evidence("EXTERNAL_CAS_LIVE_DRAFT_EVIDENCE");
        let (readback_path, readback_pin, readback) =
            read_evidence("EXTERNAL_CAS_LIVE_DRAFT_READBACK");
        let capture = &capture["result"];
        let readback = &readback["result"];
        let source: LiveDraftSource = serde_json::from_value(serde_json::json!({
            "sim_id": capture["sim_id"],
            "save_guid": capture["save_guid"],
            "history_lane": capture["history_lane"],
            "history_node": capture["history_node"],
            "native_sha256": capture["native_sha256"],
        }))
        .unwrap();
        let raw = decode64(capture["native_base64"].as_str().unwrap());
        assert_eq!(
            source.native_sha256,
            std::env::var("EXTERNAL_CAS_LIVE_DRAFT_SHA256").unwrap()
        );
        assert_eq!(capture["native_bytes"].as_u64(), Some(raw.len() as u64));
        assert_eq!(
            capture["native_message_type"],
            "EA.Sims4.Persistence.SimData"
        );
        assert_eq!(capture["native_serializer_called"], true);
        assert_eq!(capture["unknown_fields_retained_in_native_bytes"], true);
        assert_eq!(capture["history_node"], readback["history_node"]);
        assert_eq!(capture["history_lane"], readback["target"]["lane"]);
        assert_eq!(readback["target"]["form"], 1);

        let original = ProjectDraft::from_live(source.clone(), raw.clone()).unwrap();
        let verified_metadata = original.live_sim_metadata().unwrap().unwrap();
        assert_eq!(verified_metadata.sim_id, Some(source.sim_id.0));
        assert!(!verified_metadata.first_name.is_empty());
        assert_eq!(current(&original), raw);
        assert_eq!(original.original_live_sim(), Some(raw.as_slice()));
        assert!(original.save_source().is_none() && original.tray_archive_source().is_none());
        assert!(original.documents().is_empty());
        assert!(original
            .publish_save(&root.join("refused.save"), 0)
            .is_err());
        assert!(original.save_as(&root.join("refused-tray")).is_err());
        assert!(!root.join("refused.save").exists() && !root.join("refused-tray").exists());
        let snapshot_file = root.join("accepted.casdraft");
        let accepted = original.publish_live_draft(&snapshot_file, 0).unwrap();
        let snapshot = open_live_draft(&snapshot_file).unwrap();
        assert_eq!(accepted.native_sha256, source.native_sha256);
        assert_eq!(snapshot.original_live_sim(), Some(raw.as_slice()));
        assert_eq!(current(&snapshot), raw);
        assert!(!snapshot.is_changed());
        assert!(fs::metadata(snapshot_file).unwrap().len() < (raw.len() * 2) as u64);

        let readback_slot = &readback["target"]["slot"];
        let part = &readback["part"];
        let outfit_id = readback_slot["outfit_id"]
            .as_str()
            .unwrap()
            .parse::<SaveId>()
            .unwrap();
        let part_index = part["index"].as_u64().unwrap() as usize;
        let body_type = part["body_type"].as_u64().unwrap() as u32;
        let expected_part = part["cas_part_id"]
            .as_str()
            .unwrap()
            .parse::<SaveId>()
            .unwrap();
        let expected_color = u64::from_str_radix(part["color_hex"].as_str().unwrap(), 16).unwrap();
        // The live session indexes its selected category; SimData stores the
        // outfit inventory in wire order. Resolve by the exact outfit ID.
        let base_appearance = original.appearance().unwrap().remove(0).base;
        let mut matches = base_appearance
            .outfits
            .iter()
            .filter(|outfit| outfit.outfit_id == outfit_id.0);
        let stored_outfit = matches.next().unwrap();
        assert!(matches.next().is_none());
        assert_eq!(
            stored_outfit.category.map(u64::from),
            readback_slot["category"].as_u64()
        );
        assert_eq!(
            stored_outfit.category_index as u64,
            readback_slot["ordinal"].as_u64().unwrap()
        );
        let outfit_index = stored_outfit.outfit_index;
        let exact_slot = slot(&original, outfit_id, outfit_index, part_index, body_type);
        assert_eq!(exact_slot.part_id, expected_part.0);
        assert_eq!(shift(&original, &exact_slot), Some(expected_color));

        let mut workshop = original.clone();
        let replacement = original
            .slot_view()
            .find(|candidate| {
                candidate.body_type == body_type && candidate.part_id != expected_part.0
            })
            .unwrap();
        workshop
            .apply_slot(0, &exact_slot, replacement.part_id, body_type)
            .unwrap();
        assert_eq!(
            slot(&workshop, outfit_id, outfit_index, part_index, body_type).part_id,
            replacement.part_id
        );
        workshop.undo(1).unwrap();
        assert_eq!(current(&workshop), raw);
        workshop.redo(2).unwrap();
        assert_eq!(
            slot(&workshop, outfit_id, outfit_index, part_index, body_type).part_id,
            replacement.part_id
        );

        let mut structure = original.clone();
        let target = OutfitEditTarget {
            sim_index: 0,
            sim_id: source.sim_id.0,
            expected_sim_sha256: source.native_sha256.clone(),
            form: SaveFormSelector::Base,
            outfit_index,
            outfit_id: outfit_id.0,
            expected_outfit_sha256: stored_outfit.native.sha256.clone(),
        };
        let mut expected_rows = structure.outfit_parts(&target).unwrap();
        let removed = expected_rows.remove(part_index);
        structure
            .apply_outfit_part_edits(
                0,
                &[OutfitPartEdits {
                    target,
                    edits: vec![OutfitPartEdit::Remove {
                        index: part_index,
                        expected: removed,
                    }],
                }],
            )
            .unwrap();
        let structural_path = root.join("removed-part.casdraft");
        structure.publish_live_draft(&structural_path, 1).unwrap();
        let reopened_structure = open_live_draft(&structural_path).unwrap();
        let updated_form = reopened_structure.appearance().unwrap().remove(0).base;
        let updated_outfit = &updated_form.outfits[outfit_index];
        let target = OutfitEditTarget {
            sim_index: 0,
            sim_id: source.sim_id.0,
            expected_sim_sha256: updated_form.native.sha256,
            form: SaveFormSelector::Base,
            outfit_index,
            outfit_id: outfit_id.0,
            expected_outfit_sha256: updated_outfit.native.sha256.clone(),
        };
        assert_eq!(
            reopened_structure.outfit_parts(&target).unwrap(),
            expected_rows
        );
        structure.undo(1).unwrap();
        assert_eq!(current(&structure), raw);

        let mut local = original.clone();
        let mut donor = original.clone();
        let local_color = expected_color ^ (1 << 16);
        let donor_color = expected_color ^ (1 << 32) ^ (1 << 48);
        set_shift(&mut local, &exact_slot, expected_color, local_color);
        set_shift(&mut donor, &exact_slot, expected_color, donor_color);
        let projected = inspect_sculpt_fields(current(&donor), SaveFormSelector::Base).unwrap();
        let body = projected
            .fields
            .iter()
            .find(|field| {
                matches!(
                    (&field.path, &field.value),
                    (
                        SculptPath::Modifier {
                            scope: SculptScope::Visible,
                            group: ModifierGroup::Body,
                            ..
                        },
                        SculptValue::Modifier {
                            amount_bits: Some(_)
                        }
                    )
                )
            })
            .unwrap();
        let SculptValue::Modifier {
            amount_bits: Some(bits),
        } = body.value
        else {
            unreachable!()
        };
        let amount = if bits == 0.25_f32.to_bits() {
            0.5_f32
        } else {
            0.25_f32
        };
        let preset = projected
            .fields
            .iter()
            .find(|field| {
                matches!(
                    field.path,
                    SculptPath::Sculpt {
                        scope: SculptScope::Visible,
                        ..
                    }
                )
            })
            .unwrap();
        donor
            .apply_sculpt_patches(
                1,
                &[SculptPatch {
                    target: projected.target,
                    changes: vec![
                        SculptChange {
                            path: body.path.clone(),
                            before: Some(body.value.clone()),
                            after: Some(SculptValue::Modifier {
                                amount_bits: Some(amount.to_bits()),
                            }),
                        },
                        SculptChange {
                            path: preset.path.clone(),
                            before: Some(preset.value.clone()),
                            after: None,
                        },
                    ],
                }],
            )
            .unwrap();

        let selection = Selection {
            sim_index: 0,
            form: SaveFormSelector::Base,
            outfit_index: None,
        };
        let merge = review(
            Some((&original, &selection)),
            &donor,
            &selection,
            &local,
            &selection,
        )
        .unwrap();
        assert_eq!(merge.compatible_ids().len(), 4);
        let before_merge = current(&local).to_vec();
        merge.apply(&mut local, 1, &merge.compatible_ids()).unwrap();
        let changed_slot = slot(&local, outfit_id, outfit_index, part_index, body_type);
        assert_eq!(shift(&local, &changed_slot), Some(donor_color ^ (1 << 16)));
        let edited = inspect_sculpt_fields(current(&local), SaveFormSelector::Base).unwrap();
        assert!(edited.fields.iter().any(|field| field.path == body.path
            && field.value
                == SculptValue::Modifier {
                    amount_bits: Some(amount.to_bits())
                }));
        assert!(edited.fields.iter().all(|field| field.path != preset.path));
        let before = original.appearance().unwrap().remove(0);
        let after = local.appearance().unwrap().remove(0);
        assert_eq!(
            untouched(&before.base.native, &[18, 21]),
            untouched(&after.base.native, &[18, 21])
        );
        for (index, (before, after)) in before
            .base
            .outfits
            .iter()
            .zip(&after.base.outfits)
            .enumerate()
        {
            let changed = if index == outfit_index {
                &[12][..]
            } else {
                &[][..]
            };
            assert_eq!(
                untouched(&before.native, changed),
                untouched(&after.native, changed)
            );
        }
        let merged = current(&local).to_vec();
        local.undo(2).unwrap();
        assert_eq!(current(&local), before_merge);
        local.redo(3).unwrap();
        assert_eq!(current(&local), merged);

        let destination = root.join("edited.casdraft");
        let receipt = local.publish_live_draft(&destination, 4).unwrap();
        let reopened = open_live_draft(&destination).unwrap();
        assert_eq!(reopened.live_source(), Some(&source));
        assert_eq!(
            reopened.live_sim_metadata().unwrap(),
            Some(verified_metadata)
        );
        assert_eq!(reopened.original_live_sim(), Some(raw.as_slice()));
        assert_eq!(current(&reopened), merged);
        assert_eq!(reopened.revision(), receipt.revision);
        assert_eq!(
            receipt.file_sha256,
            sha256(&fs::read(&destination).unwrap())
        );
        assert_eq!(receipt.native_sha256, sha256(&merged));
        assert!(local.publish_live_draft(&destination, 4).is_err());
        assert!(local
            .publish_live_draft(&root.join("stale.casdraft"), 3)
            .is_err());
        let mut corrupted = fs::read(&destination).unwrap();
        *corrupted.last_mut().unwrap() ^= 1;
        fs::write(root.join("corrupted.casdraft"), corrupted).unwrap();
        assert!(open_live_draft(&root.join("corrupted.casdraft")).is_err());

        let mut wrong = source.clone();
        wrong.sim_id.0 ^= 1;
        assert!(ProjectDraft::from_live(wrong, raw.clone()).is_err());
        let mut protected = raw.clone();
        protected.extend([0xb8, 0x3e, 1]); // Deliberately append an unsupported root varint field.
        assert!(ProjectDraft::recover_live_revision(source, raw, protected, 1).is_err());
        assert_eq!(sha256(&fs::read(capture_path).unwrap()), capture_pin);
        assert_eq!(sha256(&fs::read(readback_path).unwrap()), readback_pin);
    }
}
