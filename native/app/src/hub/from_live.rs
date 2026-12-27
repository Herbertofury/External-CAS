//! Read-only import of an Apex Studio capture or portable draft.
use super::*;
use base64::{engine::general_purpose::STANDARD,Engine};
use external_cas_link::owner::NativeRecord;
use external_cas_tray::{live_draft::{LiveDraftSource,open_live_draft},saves::SaveId,sha256};

pub(super) fn record(input:NativeRecord)->Result<ProjectDraft,String>{
    if !input.evidence_only || !input.unknown_fields_retained_in_native_bytes ||
        input.native_message_type!="EA.Sims4.Persistence.SimData" || input.native_bytes==0 ||
        input.native_bytes>7*1024*1024 || input.native_base64.len()!=input.native_bytes.div_ceil(3)*4{
        return Err("Apex did not return a complete bounded SimData capture.".into())
    }
    let raw=STANDARD.decode(input.native_base64).map_err(|e|e.to_string())?;
    if raw.len()!=input.native_bytes || sha256(&raw)!=input.native_sha256{
        return Err("The captured Sim differs from its recorded identity.".into())
    }
    let source=LiveDraftSource{sim_id:SaveId(input.sim_id),save_guid:SaveId(input.save_guid),
        history_lane:input.history_lane,history_node:input.history_node,native_sha256:input.native_sha256};
    ProjectDraft::from_live(source,raw).map_err(|e|e.to_string())
}

pub(super) fn card(draft:ProjectDraft)->Result<Card,String>{
    let sim=draft.live_sim_metadata().map_err(|e|e.to_string())?.ok_or("No retained native owner.")?;
    let live=draft.live_source().ok_or("Missing Live source")?;
    let id=live.sim_id.0;
    if sim.sim_id!=Some(id)||sim.native_sha256!=live.native_sha256{
        return Err("The original Live Sim changed.".into())
    }
    let name=format!("{} {}",sim.first_name,sim.last_name).trim().to_owned();
    let name=if name.is_empty(){"Unnamed Sim".to_string()}else{name};
    let family_id=format!("{}:{}",live.save_guid.0,live.history_node);
    let revision=sha256(draft.native_sims().map_err(|e|e.to_string())?.first().ok_or("No live member")?);
    let search=format!("{name} Live Apex {id} {id:016x}").to_lowercase();
    Ok(Card{source:Source::Recovered(Arc::new(draft)),origin:Origin::Live,
        path:PathBuf::new(),family:"Apex capture".into(),family_id,name,label:"Live draft".into(),
        id,index:0,avatar:None,pixels:None,revision,editor_preview:false,search})
}
pub(super) fn file(path:&Path)->Result<Card,String>{
    card(open_live_draft(path).map_err(|e|e.to_string())?)
}

/// A selected record is local evidence and has no household write authority.
pub(super) fn archived(path:&Path,digest:&str)->Result<Card,String>{
    crate::storage::reject_linked_recovery_path(path)?;
    let meta=std::fs::metadata(path).map_err(|e|e.to_string())?;
    if !meta.is_file() || meta.len()>8*1024*1024{return Err("Unexpected Apex receipt size.".into())}
    let raw=std::fs::read(path).map_err(|e|e.to_string())?;
    if raw.len() as u64!=meta.len() || sha256(&raw)!=digest{return Err("The Apex receipt changed.".into())}
    decode_archived(&raw, digest)
}

#[derive(serde::Deserialize)]
struct Envelope<T> { ok: bool, protocol: String, operation: String, state: String, result: T }
impl<T> Envelope<T> {
    fn checked(&self, operation: &str) -> Result<(), String> {
        if !self.ok || self.protocol != "sims4/1" || self.operation != operation || self.state != "completed" {
            return Err("Expected an exact completed read-only Apex native receipt.".into());
        }
        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentSnapshot {
    schema: u32, ok: bool, request_state: String, request_id: String,
    sim_id: String, save_guid: String, native_message_type: String,
    native_sha256: String, native_bytes: usize, native_base64: String,
    native_serializer_called: bool, unknown_fields_retained_in_native_bytes: bool,
    runtime_only_fields_complete: bool, save_file_written: bool,
    scope: String, data: serde_json::Value, field_schemas: serde_json::Value,
}

fn decimal(value: &str) -> Result<u64, String> {
    let number: u64 = value.parse().map_err(|_| "Native snapshot ID is not a uint64")?;
    if number == 0 || number.to_string() != value { return Err("Native snapshot ID is not canonical".into()); }
    Ok(number)
}

fn decode_archived(raw: &[u8], digest: &str) -> Result<Card, String> {
    if raw.is_empty() || raw.len() > 8 * 1024 * 1024 || sha256(raw) != digest {
        return Err("The retained Apex receipt changed or exceeds its bound.".into());
    }
    #[derive(serde::Deserialize)] struct Kind { operation: String }
    let kind: Kind = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    match kind.operation.as_str() {
        "history_record" => {
            let env: Envelope<NativeRecord> = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
            env.checked("history_record")?;
            card(record(env.result)?)
        }
        "sim_native_record" => {
            let env: Envelope<CurrentSnapshot> = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
            env.checked("sim_native_record")?;
            let input = env.result;
            if input.schema != 1 || !input.ok || input.request_state != "completed"
                || input.request_id.len() != 32 || !input.request_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || !input.native_serializer_called || !input.unknown_fields_retained_in_native_bytes || input.save_file_written
                || input.native_message_type != "EA.Sims4.Persistence.SimData" || input.native_bytes == 0
                || input.native_bytes > 7 * 1024 * 1024 || input.native_base64.len() != input.native_bytes.div_ceil(3) * 4
                || input.scope.is_empty() || input.scope.len() > 2048
                || !input.data.is_object() || !input.field_schemas.is_object() {
                return Err("The current native receipt is not a complete read-only serializer observation.".into());
            }
            // Even a future complete runtime projection confers no owner or
            // generation authority. Only the original binary bytes are loaded.
            let _runtime_projection_complete = input.runtime_only_fields_complete;
            let native = STANDARD.decode(&input.native_base64).map_err(|e|e.to_string())?;
            if native.len() != input.native_bytes || sha256(&native) != input.native_sha256
                || STANDARD.encode(&native) != input.native_base64 {
                return Err("Native snapshot bytes differ from their exact encoded identity.".into());
            }
            let source = external_cas_tray::native_snapshot::NativeSnapshotSource {
                sim_id: SaveId(decimal(&input.sim_id)?), save_guid: SaveId(decimal(&input.save_guid)?),
                receipt_sha256: digest.into(), native_sha256: input.native_sha256,
            };
            let draft = ProjectDraft::from_snapshot(source, native).map_err(|e|e.to_string())?;
            snapshot_card(draft)
        }
        _ => Err("Only history_record or sim_native_record captures may be opened.".into()),
    }
}

fn snapshot_card(draft: ProjectDraft) -> Result<Card, String> {
    let source = draft.snapshot_source().ok_or("Missing read-only snapshot source")?;
    let sim = draft.snapshot_sim_metadata().map_err(|e|e.to_string())?.ok_or("Missing native snapshot metadata")?;
    let id = source.sim_id.0;
    let family_id = format!("snapshot:{}", source.receipt_sha256);
    let revision = source.receipt_sha256.clone();
    let name = format!("{} {}", sim.first_name, sim.last_name).trim().to_string();
    let name = if name.is_empty() {"Unnamed Sim".into()} else {name};
    let search = format!("{name} Read-only native snapshot").to_lowercase();
    Ok(Card { source: Source::Recovered(Arc::new(draft)), origin: Origin::Snapshot, path: PathBuf::new(),
        family: "Read-only native snapshot".into(), family_id, revision, name,
        label: "Snapshot".into(), search, id, index: 0, avatar: None, pixels: None, editor_preview: false })
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use serde_json::json;
    fn native() -> Vec<u8> {
        let mut bytes=vec![9]; bytes.extend(23u64.to_le_bytes());
        // Own unknown field 1007, retained exactly (no game fixture data).
        bytes.extend([0xf8, 0x3e, 99]); bytes
    }
    fn envelope() -> serde_json::Value {
        let native=native();
        json!({"ok":true,"protocol":"sims4/1","operation":"sim_native_record","state":"completed",
            "result":{"schema":1,"ok":true,"request_state":"completed","request_id":"a".repeat(32),
            "sim_id":"23","save_guid":"11","native_message_type":"EA.Sims4.Persistence.SimData",
            "native_sha256":sha256(&native),"native_bytes":native.len(),"native_base64":STANDARD.encode(&native),
            "native_serializer_called":true,"unknown_fields_retained_in_native_bytes":true,
            "runtime_only_fields_complete":false,"save_file_written":false,"scope":"Own synthetic read-only fixture",
            "data":{},"field_schemas":{}}})
    }
    fn open(value:&serde_json::Value) -> Result<Card,String> {
        let raw=serde_json::to_vec(value).unwrap();decode_archived(&raw,&sha256(&raw))
    }
    #[test]
    fn current_snapshot_keeps_unknown_bytes_and_never_invents_a_live_owner() {
        let card=open(&envelope()).unwrap();assert_eq!(card.origin,Origin::Snapshot);
        let mut draft=card.draft().unwrap();assert_eq!(draft.native_sims().unwrap(),vec![native().as_slice()]);
        assert!(draft.live_source().is_none() && draft.save_source().is_none() && draft.tray_archive_source().is_none());
        assert!(draft.snapshot_source().is_some());assert!(!draft.is_changed());
        assert!(draft.undo(0).unwrap_err().to_string().contains("read-only"));
        assert_eq!(draft.native_sims().unwrap()[0],native());
    }
    #[test]
    fn current_snapshot_rejects_identity_authority_and_serializer_changes() {
        for (field,value) in [("sim_id",json!("24")),("sim_id",json!("023")),("save_guid",json!("0")),
            ("save_file_written",json!(true)),("native_serializer_called",json!(false)),
            ("unknown_fields_retained_in_native_bytes",json!(false)),("request_state",json!("unresolved")),
            ("native_sha256",json!("0".repeat(64))), ("native_bytes",json!(1)),
            ("history_node",json!("b".repeat(32))),("generation",json!("c".repeat(64)))] {
            let mut value_record=envelope();value_record["result"][field]=value;
            assert!(open(&value_record).is_err(),"accepted changed {field}");
        }
        for field in ["ok","protocol","operation","state"] {
            let mut value=envelope();value[field]=json!("wrong");assert!(open(&value).is_err());
        }
    }
    #[test]
    fn historical_history_record_contract_stays_distinct() {
        let native=native();let history=json!({"ok":true,"protocol":"sims4/1","operation":"history_record","state":"completed",
            "result":{"sim_id":"23","save_guid":"11","history_lane":"11:12:23:1:full-appearance-v1","history_node":"a".repeat(32),
            "native_message_type":"EA.Sims4.Persistence.SimData","native_sha256":sha256(&native),"native_bytes":native.len(),
            "native_base64":STANDARD.encode(&native),"evidence_only":true,"unknown_fields_retained_in_native_bytes":true}});
        let card=open(&history).unwrap();assert_eq!(card.origin,Origin::Live);
        assert!(card.draft().unwrap().snapshot_source().is_none());
    }
    #[test]
    #[ignore = "requires explicitly selected retained project-local sim_native_record evidence"]
    fn retained_current_snapshot_is_read_only_and_archives_exactly() {
        let path=PathBuf::from(std::env::var("EXTERNAL_CAS_SNAPSHOT_RECEIPT").unwrap());
        let digest=std::env::var("EXTERNAL_CAS_SNAPSHOT_SHA256").unwrap();
        let card=archived(&path,&digest).unwrap();let draft=card.draft().unwrap();
        assert_eq!(card.origin,Origin::Snapshot);assert!(draft.live_source().is_none());
        assert!(!draft.slot_view().collect::<Vec<_>>().is_empty());
        assert_eq!(sha256(draft.native_sims().unwrap()[0]),draft.snapshot_source().unwrap().native_sha256);
        let scratch=PathBuf::from(std::env::var("EXTERNAL_CAS_SNAPSHOT_SCRATCH").unwrap());
        let workspace=Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
        assert!(scratch.starts_with(workspace.join(".local/evidence")) && !scratch.exists());
        let mut archive=crate::draft_archive::Archive::open(&scratch).unwrap();
        let head=archive.put("retained-snapshot",0,None,Path::new(""),Origin::Snapshot,
            card.id,&card.name,"Original",&draft).unwrap();
        let restored=archive.restore(&head).unwrap();
        assert_eq!(restored.native_sims().unwrap(),draft.native_sims().unwrap());
        assert_eq!(restored.snapshot_source(),draft.snapshot_source());
        assert!(restored.live_source().is_none());
        eprintln!("Retained snapshot: {} slots; exact original bytes retained; no owner/history write grant",draft.slot_view().len());
    }
}
