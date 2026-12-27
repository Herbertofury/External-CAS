//! A Live Mode read or transfer always runs in the signed local Apex owner.
//! The desktop keeps draft memory independent and never replays a command.
use super::*;
use external_cas_link::owner::*;
use std::sync::Mutex;
use std::time::Instant;

#[path = "live_household.rs"]
mod household;

#[derive(Clone)]
pub(super) struct Current {
    pub members: Vec<household::Member>,
    pub sim: ObservedSim,
    pub world: OwnerWorld,
    pub outfit: OwnerOutfit,
    pub studio: StudioStatus,
    pub captured: Instant,
    pub pid: u32,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct SourcePin {
    pub key: String,
    pub hash: String,
    pub generation: u64,
}
impl SourcePin {
    pub fn valid(&self, docs: &[Document]) -> bool {
        docs.iter().any(|d| {
            d.key == self.key
                && d.generation == self.generation
                && d.pin().is_ok_and(|pin| pin == self.hash)
        })
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Pending {
    pub review: OwnerReview,
    pub source: Option<SourcePin>,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Accepted {
    pub token: String,
    pub after: OwnerObservation,
    pub original: OwnerObservation,
    pub item: Pending,
}
#[derive(Clone)]
pub(super) enum Candidate {
    Garment {
        from_outfit: u8,
        from_part: u16,
        id: u64,
        packed: Option<String>,
    },
    Color(String),
}
pub(super) struct Proposal {
    pub active: Current,
    pub target: u16,
    pub candidate: Candidate,
    pub origin: OwnerOrigin,
    pub source: Option<SourcePin>,
}
pub(super) enum Job {
    Read,
    Open(Current),
    Household(Current, Option<u64>),
    Review(Proposal),
    Check(Pending),
    Stash(Pending),
    Apply(Pending),
    Undo(Accepted),
    Recover {
        item: Pending,
        undo: bool,
    },
    ResolvePreview {
        item: Pending,
        undo: bool,
        action: PreviewAction,
    },
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PreviewAction {
    Discard,
    Reconcile,
}

#[derive(Clone)]
struct Recovery {
    item: Pending,
    write: OwnerWrite,
    before: OwnerObservation,
    dispatch: String,
}

struct Flight {
    item: Pending,
    write: OwnerWrite,
    before: OwnerObservation,
    dispatch: Arc<Mutex<Option<String>>>,
}

struct Failure {
    message: String,
    uncertain: bool,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            uncertain: false,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

impl Flight {
    fn recovery(&self) -> Option<Recovery> {
        let dispatch = self.dispatch.lock().ok()?.clone()?;
        Some(Recovery {
            item: self.item.clone(),
            write: self.write,
            before: self.before.clone(),
            dispatch,
        })
    }
}

enum Change {
    Opened(Card),
    Household(Vec<Card>),
    Current(Current),
    Reviewed(Pending),
    Conflict(OwnerComparison),
    Applied(Accepted),
    Undone,
    Stashed,
    Unchanged(String),
    Awaiting {
        message: String,
        resolution: Option<PreviewAction>,
    },
}

fn explanation<T>(receipt: &OwnerReceipt<T>) -> String {
    let reason = receipt
        .failure
        .as_ref()
        .and_then(|e| e.get("native_reason"))
        .and_then(|v| v.as_str())
        .or(receipt.error.as_deref())
        .unwrap_or("No confirmed result");
    format!("{reason}   ·   Receipt {}", receipt.dispatch_id)
}

fn result<T>(reply: OwnerResult<OwnerReceipt<T>>) -> Result<T, String> {
    let receipt = reply.map_err(|e| e.to_string())?;
    if !receipt.ok || receipt.state != OwnerState::Completed {
        return Err(explanation(&receipt));
    }
    receipt
        .result
        .ok_or("Missing response from the verified owner.".into())
}
fn read(c: &mut OwnerClient) -> Result<Current, String> {
    let info = result(c.apex_status())?;
    if !info.isolated || !info.owner_ready || !info.script_connected {
        return Err("No paired household in Live Mode. Your local drafts remain available.".into());
    }
    let pid = info.pid.ok_or("No game process")?;
    let status = result(c.world_status())?;
    // A partial roster may still support the existing active-only workflow.
    // Never offer a household import until every identity has been verified.
    let members = household::roster(&status).unwrap_or_default();
    let world = status.selection;
    let id = world
        .active_sim_id
        .ok_or("Choose the active Sim in Live Mode.")?;
    read_member(c, id, world, pid, members)
}

fn read_member(
    c: &mut OwnerClient,
    id: u64,
    world: OwnerWorld,
    pid: u32,
    members: Vec<household::Member>,
) -> Result<Current, String> {
    let sim = result(c.sim_status(id))?
        .sim
        .filter(|s| s.instanced && s.id == id)
        .ok_or("Active Sim changed.")?;
    let form = sim.current_form.ok_or("No active form was reported.")?;
    let studio = result(c.studio_status(id, form))?;
    let which = studio
        .current_outfit_index
        .ok_or("No exact active outfit is available.")?;
    let outfit = studio
        .outfit_inventory
        .get(usize::from(which))
        .filter(|o| o.identity.index == which)
        .cloned()
        .ok_or("The active outfit is not in this Studio inventory.")?;
    if studio.current_form_flags != form
        || studio.inspected_form_flags != form
        || sim.current_outfit != Some((outfit.identity.category, outfit.identity.ordinal))
        || result(c.world_status())?.selection != world
        || result(c.apex_status())?.pid != Some(pid)
    {
        return Err("The selection changed during the read. Refresh Live Mode.".into());
    }
    Ok(Current {
        members,
        sim,
        world,
        outfit,
        studio,
        captured: Instant::now(),
        pid,
    })
}
fn request(c: &mut OwnerClient, p: Proposal) -> Result<Pending, String> {
    let now = p.active;
    let part = now
        .outfit
        .parts
        .get(usize::from(p.target))
        .filter(|v| v.index == p.target)
        .ok_or("No selection on this outfit.")?;
    let slot = OwnerSlot {
        sim_id: now.sim.id,
        form: now.studio.current_form_flags,
        outfit_index: now.outfit.identity.index,
        part_index: p.target,
    };
    let owner = result(c.owner_live_target(slot))?;
    if owner.target.world != now.world
        || owner.target.slot != now.outfit.identity
        || owner.appearance_sha256 != now.studio.appearance_sha256
        || owner.pending_preview.is_some()
        || owner.part.cas_part_id != part.cas_part_id
        || owner.part.color_hex != part.color_hex
        || owner.part.layer_id != part.layer_id
        || owner.part.body_type != part.body_type
    {
        return Err("The live outfit or active Sim changed. Refresh before reviewing.".into());
    }
    let basis = OwnerReviewBasis {
        origin: p.origin,
        expected_revision: owner.revision.clone(),
        source_revision: p
            .source
            .as_ref()
            .map(|s| s.hash.clone())
            .unwrap_or_else(|| owner.appearance_sha256.clone()),
    };
    let review = match p.candidate {
        Candidate::Garment {
            from_outfit,
            from_part,
            id,
            packed,
        } => {
            let review = result(c.owner_live_review_part(&OwnerPartReview {
                slot,
                basis,
                source_outfit: from_outfit,
                source_part: from_part,
                replacement_cas_part_id: id,
            }))?;
            if review.plan.after_part.cas_part_id != id
                || review.plan.after_part.color_hex != packed
            {
                return Err("The native color no longer matches the selected source item.".into());
            }
            review
        }
        Candidate::Color(after_color) => {
            let before_color = part
                .color_hex
                .clone()
                .ok_or("This part has no packed color.")?;
            result(c.owner_live_review_color(&OwnerColorReview {
                slot,
                basis,
                before_color,
                after_color,
            }))?
        }
    };
    if review.plan.before != owner {
        return Err("The reviewed preimage changed. No edits were sent.".into());
    }
    Ok(Pending {
        review,
        source: p.source,
    })
}

fn verdict(m: OwnerMutation, p: &Pending, undo: bool) -> Result<Change, String> {
    if m.review == p.review.review && m.state == "conflict" && m.appearance_written == Some(false) {
        return Ok(Change::Conflict(OwnerComparison {
            review: m.review,
            state: m.state,
            differences: m.differences,
            current: m.after,
            appearance_written: false,
        }));
    }
    if m.readback_verified != Some(true)
        || m.appearance_written != Some(true)
        || m.review != p.review.review
        || !m
            .details
            .get("request_id")
            .and_then(|v| v.as_str())
            .is_some_and(native_request_id)
    {
        return Err("No confirmed Live write. Keep this receipt and check again.".into());
    }
    let after = m.after.ok_or("Live readback is missing.")?;
    let before = &p.review.plan.before;
    if undo && m.state == "rolled-back" && &after == before {
        return Ok(Change::Undone);
    }
    if undo
        || m.state != "applied"
        || after.target != before.target
        || after.pending_preview.is_some()
        || after.history_node == before.history_node
        || after.appearance_sha256 == before.appearance_sha256
        || after.part != p.review.plan.after_part
        || after.wardrobe_sha256 != p.review.plan.after_wardrobe_sha256
    {
        return Err("The native result differs from the review. Inspect history before sending another edit.".into());
    }
    Ok(Change::Applied(Accepted {
        token: m.review,
        after,
        original: before.clone(),
        item: p.clone(),
    }))
}

fn verified_unchanged(receipt: &OwnerReceipt<OwnerMutation>, attempt: &Recovery) -> bool {
    let Some(raw) = receipt.failure.as_ref() else {
        return false;
    };
    let Ok(row) = serde_json::from_value::<OwnerMutation>(raw.clone()) else {
        return false;
    };
    receipt.state == OwnerState::Refused
        && receipt.request_id.is_some()
        && row.state == "failed"
        && row.review == attempt.item.review.review
        && row.appearance_written == Some(false)
        && row.readback_verified == Some(true)
        && row.after.as_ref() == Some(&attempt.before)
        && raw.get("preview_cancelled").and_then(|v| v.as_bool()) == Some(true)
        && raw
            .get("automatic_replay_authorized")
            .and_then(|v| v.as_bool())
            == Some(false)
        && raw
            .get("cleanup_request_id")
            .and_then(|v| v.as_str())
            .is_some_and(native_request_id)
        && matches!(
            raw.get("native_request_state").and_then(|v| v.as_str()),
            Some("failed" | "cancelled")
        )
}

fn native_request_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn write_outcome(
    receipt: OwnerReceipt<OwnerMutation>,
    attempt: &Recovery,
) -> Result<Change, Failure> {
    if let Some(confirmed) = receipt.result {
        return verdict(confirmed, &attempt.item, attempt.write == OwnerWrite::Undo).map_err(
            |message| Failure {
                message,
                uncertain: true,
            },
        );
    }
    if matches!(receipt.state, OwnerState::Busy | OwnerState::Cancelled)
        && receipt.failure.is_none()
    {
        return Ok(Change::Unchanged(format!(
            "No Live write was dispatched. {}",
            explanation(&receipt)
        )));
    }
    if verified_unchanged(&receipt, attempt) {
        return Ok(Change::Unchanged(format!(
            "The rejected preview was cancelled and the original was verified. {}",
            explanation(&receipt)
        )));
    }
    Err(Failure {
        message: explanation(&receipt),
        uncertain: true,
    })
}

fn dispatched(
    receipt: OwnerResult<OwnerReceipt<OwnerMutation>>,
    item: &Pending,
    write: OwnerWrite,
    before: &OwnerObservation,
) -> Result<Change, Failure> {
    let receipt = receipt.map_err(|e| Failure {
        uncertain: e.write_may_have_dispatched,
        message: e.to_string(),
    })?;
    let attempt = Recovery {
        item: item.clone(),
        write,
        before: before.clone(),
        dispatch: receipt.dispatch_id.clone(),
    };
    write_outcome(receipt, &attempt)
}

fn owner_evidence(
    receipt: OwnerReceipt<OwnerMutation>,
    attempt: &Recovery,
) -> Result<Change, Failure> {
    if verified_unchanged(&receipt, attempt) {
        return Ok(Change::Unchanged(format!(
            "The exact unchanged state was verified. {}",
            explanation(&receipt)
        )));
    }
    if let Some(row) = receipt.result {
        if row.review != attempt.item.review.review {
            return Err(
                "Apex returned a different Live review. The earlier dispatch is still unresolved."
                    .into(),
            );
        }
        if attempt.write == OwnerWrite::Apply
            && row.state == "reviewed"
            && row.appearance_written == Some(false)
        {
            return Ok(Change::Unchanged(
                "No native Apply intent was retained. Refresh for a fresh review.".into(),
            ));
        }
        if attempt.write == OwnerWrite::Undo
            && row.state == "applied"
            && row.after.as_ref() == Some(&attempt.before)
            && row.readback_verified == Some(true)
            && row.appearance_written == Some(true)
            && row
                .details
                .get("request_id")
                .and_then(|v| v.as_str())
                .is_some_and(native_request_id)
        {
            return Ok(Change::Unchanged(
                "The previous Apply receipt is intact. No native Undo intent was retained.".into(),
            ));
        }
        if row.state == "stashed" && row.appearance_written == Some(false) {
            if row
                .details
                .get("preview_cancelled")
                .and_then(|v| v.as_bool())
                == Some(true)
            {
                if row.after.as_ref() != Some(&attempt.before) {
                    return Err("The cancelled preview readback differs from the original. Inspect the retained review.".into());
                }
                return Ok(Change::Unchanged(
                    "The exact unchanged preview was discarded. Refresh for a fresh review.".into(),
                ));
            }
            if attempt.write == OwnerWrite::Apply {
                return Ok(Change::Stashed);
            }
        }
        if row.state == "unresolved" {
            return unresolved_evidence(&row.details, &row.state, &row.review, attempt)
                .map_err(Into::into);
        }
        return verdict(row, &attempt.item, attempt.write == OwnerWrite::Undo).map_err(Into::into);
    }
    if let Some(raw) = &receipt.failure
        && let Ok(row) = serde_json::from_value::<OwnerMutation>(raw.clone())
    {
        return unresolved_evidence(&row.details, &row.state, &row.review, attempt)
            .map_err(Into::into);
    }
    Err(explanation(&receipt).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const DISPATCH: &str = "abababababababababababababababab";
    const REQUEST: &str = "01010101010101010101010101010101";
    const CANCEL: &str = "02020202020202020202020202020202";

    fn observed() -> Value {
        json!({
            "target":{"world":{"save_guid":"12","save_slot":1,"zone_id":"13",
                "household_id":"14","client_id":"15","active_sim_id":"16","world_revision":"world"},
                "generation":"fixture","form":1,"slot":{"index":0,"category":0,"ordinal":0,"outfit_id":"17"},
                "part_index":0,"layer_id":0,"body_type":9,"lane":"fixture"},
            "part":{"index":0,"body_type":9,"target":"0:9:0","cas_part_id":"123",
                "color_hex":"0000000000000000","object_id":null,"layer_id":0,"label":null},
            "wardrobe_sha256":"1".repeat(64),"appearance_sha256":"2".repeat(64),
            "history_node":"3".repeat(32),"pending_preview":null,"revision":"4".repeat(64),
        })
    }

    fn pending() -> Pending {
        let before = observed();
        let mut proposed = before["part"].clone();
        proposed["cas_part_id"] = json!("456");
        Pending {
            review: serde_json::from_value(json!({
                "state":"reviewed","review":"a".repeat(64),"appearance_written":false,
                "plan":{"origin":"tray","source_revision":"5".repeat(64),"before":before,
                         "after_part":proposed,"after_wardrobe_sha256":"6".repeat(64),"action":"part_preview"}
            })).unwrap(),
            source: None,
        }
    }

    fn recovery(write: OwnerWrite) -> Recovery {
        let item = pending();
        Recovery {
            before: item.review.plan.before.clone(),
            item,
            write,
            dispatch: DISPATCH.into(),
        }
    }

    fn rejected(attempt: &Recovery) -> OwnerReceipt<OwnerMutation> {
        OwnerReceipt {
            dispatch_id: DISPATCH.into(),
            operation: "owner_live_apply",
            ok: false,
            state: OwnerState::Refused,
            request_id: Some(REQUEST.into()),
            error: Some("Rejected fixture".into()),
            result: None,
            failure: Some(json!({"state":"failed","review":attempt.item.review.review,
                "request_id":REQUEST,"native_request_state":"failed","cleanup_request_id":CANCEL,
                "readback_verified":true,"appearance_written":false,"preview_cancelled":true,
                "automatic_replay_authorized":false,"after":observed()})),
        }
    }

    #[test]
    fn losing_a_worker_during_preflight_does_not_invent_a_native_submission() {
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let attempt = recovery(OwnerWrite::Apply);
        let mut link = Connection {
            rx: Some(rx),
            pending: Some(attempt.item.clone()),
            flight: Some(Flight {
                item: attempt.item,
                write: attempt.write,
                before: attempt.before,
                dispatch: Arc::new(Mutex::new(None)),
            }),
            ..Default::default()
        };
        link.update(&egui::Context::default(), false);
        assert!(link.unresolved.is_none() && link.recovery.is_none());
        assert!(link.pending.is_some());
        assert!(link.status.contains("No Live write was dispatched"));
    }

    #[test]
    fn losing_a_worker_after_queueing_keeps_the_exact_dispatch_and_blocks_replay() {
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let attempt = recovery(OwnerWrite::Undo);
        let mut link = Connection {
            rx: Some(rx),
            pending: Some(attempt.item.clone()),
            flight: Some(Flight {
                item: attempt.item,
                write: attempt.write,
                before: attempt.before,
                dispatch: Arc::new(Mutex::new(Some(DISPATCH.into()))),
            }),
            ..Default::default()
        };
        link.update(&egui::Context::default(), false);
        assert_eq!(link.recovery.as_ref().unwrap().dispatch, DISPATCH);
        assert!(link.unresolved.as_ref().unwrap().1);
        assert!(link.status.contains(DISPATCH));
        link.fresh_review(&egui::Context::default());
        assert!(link.pending.is_some() && link.unresolved.is_some());
    }

    #[test]
    fn only_a_verified_unchanged_rejection_releases_the_write_gate() {
        let attempt = recovery(OwnerWrite::Apply);
        assert!(matches!(
            write_outcome(rejected(&attempt), &attempt),
            Ok(Change::Unchanged(_))
        ));
        let mut changed = rejected(&attempt);
        changed.failure.as_mut().unwrap()["after"]["history_node"] = json!("f".repeat(32));
        assert!(matches!(
            write_outcome(changed, &attempt),
            Err(Failure {
                uncertain: true,
                ..
            })
        ));
        let mut plain = rejected(&attempt);
        plain.failure = None;
        assert!(matches!(
            write_outcome(plain, &attempt),
            Err(Failure {
                uncertain: true,
                ..
            })
        ));
    }

    #[test]
    fn recovery_offers_only_the_verified_preview_phase_and_undo_checks_the_original_history() {
        let attempt = recovery(OwnerWrite::Undo);
        let mut details = std::collections::BTreeMap::from([
            ("phase".into(), json!("apply")),
            ("native_apply_intent_recorded".into(), json!(true)),
            ("native_request_state".into(), json!("failed")),
            ("automatic_replay_authorized".into(), json!(false)),
        ]);
        let review = &attempt.item.review.review;
        assert!(unresolved_evidence(&details, "unresolved", review, &attempt).is_err());
        details.insert("phase".into(), json!("rollback"));
        assert!(matches!(
            unresolved_evidence(&details, "unresolved", review, &attempt),
            Ok(Change::Awaiting {
                resolution: Some(PreviewAction::Reconcile),
                ..
            })
        ));
        details.insert("native_request_state".into(), json!("running"));
        assert!(matches!(
            unresolved_evidence(&details, "unresolved", review, &attempt),
            Ok(Change::Awaiting {
                resolution: None,
                ..
            })
        ));
        let mut restored = OwnerMutation {
            state: "rolled-back".into(),
            review: review.clone(),
            appearance_written: Some(true),
            readback_verified: Some(true),
            after: Some(attempt.before.clone()),
            differences: vec![],
            details: std::collections::BTreeMap::from([("request_id".into(), json!(REQUEST))]),
        };
        assert!(matches!(
            verdict(restored.clone(), &attempt.item, true),
            Ok(Change::Undone)
        ));
        restored.after.as_mut().unwrap().history_node = "f".repeat(32);
        assert!(verdict(restored, &attempt.item, true).is_err());
    }

    #[test]
    fn readback_does_not_offer_the_same_uncertain_preview_cleanup_twice() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(Change::Awaiting {
            message: "Still checking".into(),
            resolution: Some(PreviewAction::Reconcile),
        }))
        .ok()
        .unwrap();
        let mut connection = Connection {
            rx: Some(rx),
            resolution_attempted: true,
            ..Default::default()
        };
        connection.update(&egui::Context::default(), false);
        assert!(connection.resolution.is_none());
    }

    #[test]
    #[ignore = "requires the authorized retained QA04 receipts; contacts no game"]
    fn actual_qa04_undo_restores_the_exact_original_and_rejects_another_reviews_receipt() {
        let root = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_OWNER_QA")
                .expect("Provide the authorized receipt directory"),
        );
        let result = |file: &str| {
            let doc: Value =
                serde_json::from_slice(&std::fs::read(root.join(file)).unwrap()).unwrap();
            doc["result"].clone()
        };
        let item = Pending {
            review: serde_json::from_value(result("qa04-top-01-review.json")).unwrap(),
            source: None,
        };
        let applied = serde_json::from_value(result("qa04-top-01-apply.json")).unwrap();
        assert!(verdict(applied, &item, false).is_ok_and(|r| matches!(r, Change::Applied(_))));
        let undo = serde_json::from_value(result("qa04-undo-01-rollback.json")).unwrap();
        assert!(verdict(undo, &item, true).is_ok_and(|r| matches!(r, Change::Undone)));
        let other = serde_json::from_value(result("qa04-undo-02-rollback.json")).unwrap();
        assert!(verdict(other, &item, true).is_err());
    }
}

fn unresolved_evidence(
    details: &std::collections::BTreeMap<String, serde_json::Value>,
    state: &str,
    review: &str,
    attempt: &Recovery,
) -> Result<Change, String> {
    if state != "unresolved"
        || review != attempt.item.review.review
        || details.get("phase").and_then(|v| v.as_str()) != Some(attempt.write.phase())
        || details
            .get("automatic_replay_authorized")
            .and_then(|v| v.as_bool())
            != Some(false)
    {
        return Err(
            "The receipt does not resolve this exact Live request. It remains held.".into(),
        );
    }
    let resolution = match details
        .get("native_apply_intent_recorded")
        .and_then(|v| v.as_bool())
    {
        Some(false) => Some(PreviewAction::Discard),
        Some(true)
            if matches!(
                details.get("native_request_state").and_then(|v| v.as_str()),
                Some("failed" | "cancelled")
            ) =>
        {
            Some(PreviewAction::Reconcile)
        }
        _ => None,
    };
    let message = details
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("The native write remains unresolved. Check its retained receipt.");
    Ok(Change::Awaiting {
        message: message.into(),
        resolution,
    })
}

fn recover(c: &mut OwnerClient, attempt: &Recovery) -> Result<Change, Failure> {
    if let Some(receipt) = c
        .retained_live_write(
            &attempt.dispatch,
            attempt.write,
            &attempt.item.review.review,
        )
        .map_err(|e| e.to_string())?
        && let Ok(terminal) = write_outcome(receipt, attempt)
    {
        return Ok(terminal);
    }
    let receipt = c
        .owner_live_receipt(&attempt.item.review.review)
        .map_err(|e| e.to_string())?;
    owner_evidence(receipt, attempt)
}

fn open_card(c: &mut OwnerClient, s: &Current) -> Result<Card, Failure> {
    let version = s
        .studio
        .revision
        .as_deref()
        .ok_or("The appearance has no verified revision.")?;
    let node = s
        .studio
        .details
        .get("history_cursor")
        .and_then(|v| v.as_str())
        .ok_or("Apex has no matching history node.")?;
    let record = result(c.history_record(s.sim.id, s.studio.current_form_flags, version, node))?;
    if record.history_lane != s.studio.history_lane
        || record.save_guid != s.world.save_guid
        || result(c.world_status())?.selection != s.world
        || result(c.apex_status())?.pid != Some(s.pid)
    {
        return Err("The selected Live owner changed. Refresh before opening a copy.".into());
    }
    let draft = from_live::record(record)?;
    let check = result(c.studio_status(s.sim.id, s.studio.current_form_flags))?;
    if check.revision != s.studio.revision
        || check.appearance_sha256 != s.studio.appearance_sha256
        || check.history_lane != s.studio.history_lane
        || check.details.get("history_cursor").and_then(|v| v.as_str()) != Some(node)
    {
        return Err(
            "The Sim changed while the copy was opening. Existing tabs are untouched.".into(),
        );
    }
    from_live::card(draft).map_err(Into::into)
}

fn execute(
    c: &mut OwnerClient,
    task: Job,
    flight: Option<&Arc<Mutex<Option<String>>>>,
    prior: Option<&Recovery>,
) -> Result<Change, Failure> {
    let checking = matches!(&task, Job::Check(_));
    let record_dispatch = |id: &str| {
        if let Some(lock) = flight
            && let Ok(mut observed) = lock.lock()
        {
            *observed = Some(id.to_owned());
        }
    };
    match task {
        Job::Read => read(c).map(Change::Current).map_err(Into::into),
        Job::Open(s) => open_card(c, &s).map(Change::Opened),
        Job::Household(s, member) => household::open(c, s, member),
        Job::Review(p) => request(c, p).map(Change::Reviewed).map_err(Into::into),
        Job::Check(p) | Job::Apply(p) => {
            let compare = result(c.owner_live_compare(&p.review.review))?;
            if compare.state != "match" || compare.current.as_ref() != Some(&p.review.plan.before) {
                return Ok(Change::Conflict(compare));
            }
            if checking {
                return Ok(Change::Reviewed(p));
            }
            let receipt = c.owner_live_apply_tracked(&p.review.review, record_dispatch);
            dispatched(receipt, &p, OwnerWrite::Apply, &p.review.plan.before)
        }
        Job::Stash(p) => {
            let r = result(c.owner_live_stash(&p.review.review))?;
            if r.state != "stashed" || r.appearance_written != Some(false) {
                return Err("The review was not stashed.".into());
            }
            Ok(Change::Stashed)
        }
        Job::Undo(a) => {
            let b = &a.after.target;
            let slot = OwnerSlot {
                sim_id: b.world.active_sim_id.ok_or("No active Sim")?,
                form: b.form,
                outfit_index: b.slot.index,
                part_index: b.part_index,
            };
            if result(c.owner_live_target(slot))? != a.after {
                return Err("Live Mode changed after this edit. Undo was withheld.".into());
            }
            let receipt =
                c.owner_live_rollback_tracked(&a.token, &a.after.revision, record_dispatch);
            dispatched(receipt, &a.item, OwnerWrite::Undo, &a.after)
        }
        Job::Recover { item, undo } => {
            let attempt = matching_attempt(prior, &item, undo)?;
            recover(c, attempt)
        }
        Job::ResolvePreview { item, undo, action } => {
            let attempt = matching_attempt(prior, &item, undo)?;
            let receipt = c
                .resolve_live_preview(
                    &attempt.item.review.review,
                    attempt.write,
                    action == PreviewAction::Discard,
                )
                .map_err(|e| e.to_string())?;
            owner_evidence(receipt, attempt)
        }
    }
}

fn matching_attempt<'a>(
    attempt: Option<&'a Recovery>,
    item: &Pending,
    undo: bool,
) -> Result<&'a Recovery, Failure> {
    attempt
        .filter(|attempt| &attempt.item == item && (attempt.write == OwnerWrite::Undo) == undo)
        .ok_or_else(|| "Choose the exact retained Live request.".into())
}

#[derive(Default)]
pub(super) struct Connection {
    pub imported: Option<Card>,
    pub opened_household: Vec<Card>,
    binding: Option<OwnerBinding>,
    last_open: bool,
    attempted: bool,
    rx: Option<mpsc::Receiver<Result<Change, Failure>>>,
    flight: Option<Flight>,
    recovery: Option<Recovery>,
    resolution_attempted: bool,
    pub status: String,
    pub current: Option<Current>,
    pub pending: Option<Pending>,
    pub conflict: Option<OwnerComparison>,
    pub accepted: Option<Accepted>,
    pub unresolved: Option<(Pending, bool)>,
    pub resolution: Option<PreviewAction>,
    pub slot: u16,
    pub draft_source: Option<String>,
    pub query: String,
    pub error: bool,
}
impl Connection {
    pub fn connected(&self) -> bool {
        self.binding.is_some()
    }
    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }
    pub fn ready(&self) -> bool {
        !self.busy() && (!self.connected() || self.attempted || !self.last_open)
    }
    pub fn bind(&mut self, binding: OwnerBinding) {
        if self.busy() || self.unresolved.is_some() {
            return;
        }
        self.binding = Some(binding);
        self.status = "Select Live Mode to read the paired household.".into();
    }
    pub fn submit(&mut self, ctx: &egui::Context, task: Job) {
        if self.busy() {
            return;
        }
        let Some(binding) = self.binding.clone() else {
            return;
        };
        let still_selected = match &task {
            Job::Check(item) | Job::Stash(item) | Job::Apply(item) => {
                self.pending.as_ref() == Some(item)
            }
            Job::Undo(accepted) => self.accepted.as_ref() == Some(accepted),
            _ => true,
        };
        if !still_selected {
            self.status = "The current Live review changed. Inspect the selected row again.".into();
            self.error = true;
            return;
        }
        if self.unresolved.is_some()
            && !matches!(
                task,
                Job::Recover { .. } | Job::ResolvePreview { .. } | Job::Read
            )
        {
            return;
        }
        let resolving = matches!(&task, Job::ResolvePreview { .. });
        if let Job::ResolvePreview { action, .. } = &task
            && (self.resolution != Some(*action) || self.resolution_attempted)
        {
            return;
        }
        let flight = match &task {
            Job::Apply(item) => Some(Flight {
                item: item.clone(),
                write: OwnerWrite::Apply,
                before: item.review.plan.before.clone(),
                dispatch: Arc::new(Mutex::new(None)),
            }),
            Job::Undo(a) => Some(Flight {
                item: a.item.clone(),
                write: OwnerWrite::Undo,
                before: a.after.clone(),
                dispatch: Arc::new(Mutex::new(None)),
            }),
            _ => None,
        };
        self.status = match &task {
            Job::Open(_) => "Verifying the current native record…",
            Job::Household(_, Some(_)) => "Opening a household member…",
            Job::Household(_, None) => "Checking each household member…",
            Job::Read => "Reading the selected Sim…",
            Job::Review(_) => "Checking both appearances…",
            Job::Check(_) => "Comparing with the current game…",
            Job::Stash(_) => "Keeping this review…",
            Job::Apply(_) => "Apex is checking and applying the reviewed change…",
            Job::Undo(_) => "Checking for newer edits before Undo…",
            Job::Recover { .. } => "Reading the existing receipt…",
            Job::ResolvePreview { .. } => "Verifying the owned preview before cancellation…",
        }
        .into();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        let dispatch = flight.as_ref().map(|flight| flight.dispatch.clone());
        let recovery = self.recovery.clone();
        let started = std::thread::Builder::new()
            .name("apex-owner-call".into())
            .spawn(move || {
                let answer = OwnerClient::start(&binding, Duration::from_secs(50))
                    .map_err(|e| Failure::from(e.to_string()))
                    .and_then(|mut client| {
                        execute(&mut client, task, dispatch.as_ref(), recovery.as_ref())
                    });
                let _ = tx.send(answer);
                wake.request_repaint();
            });
        self.attempted = true;
        self.error = false;
        match started {
            Ok(_) => {
                self.rx = Some(rx);
                self.flight = flight;
                if resolving {
                    self.resolution = None;
                    self.resolution_attempted = true;
                }
            }
            Err(error) => {
                self.status = error.to_string();
                self.error = true
            }
        }
    }
    pub fn update(&mut self, ctx: &egui::Context, open: bool) {
        if !self.last_open
            && open
            && self.connected()
            && !self.busy()
            && self.unresolved.is_none()
            && self.pending.is_none()
        {
            self.submit(ctx, Job::Read)
        }
        self.last_open = open;
        let Some(rx) = &self.rx else { return };
        let response = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(Failure {
                message: "The owner connection ended.".into(),
                uncertain: self.flight.as_ref().and_then(Flight::recovery).is_some(),
            }),
        };
        self.rx = None;
        let flight = self.flight.take();
        self.error = false;
        match response {
            Err(e) => {
                self.error = true;
                self.status = e.message;
                self.current = None;
                if let Some(flight) = flight {
                    if e.uncertain
                        && let Some(attempt) = flight.recovery()
                    {
                        self.status.push_str(&format!(
                            " Check the original dispatch receipt {}.",
                            attempt.dispatch
                        ));
                        self.unresolved =
                            Some((attempt.item.clone(), attempt.write == OwnerWrite::Undo));
                        self.recovery = Some(attempt);
                        self.resolution = None;
                    } else {
                        self.status.push_str(
                            " No Live write was dispatched. Refresh to review the current Sim.",
                        );
                    }
                }
            }
            Ok(Change::Opened(card)) => {
                self.imported = Some(card);
                self.status = "Live draft opened independently.".into();
            }
            Ok(Change::Household(cards)) => {
                self.status = format!("{} verified household drafts ready.", cards.len());
                self.opened_household = cards;
            }
            Ok(Change::Current(snapshot)) => {
                self.slot = snapshot.outfit.parts.first().map(|p| p.index).unwrap_or(0);
                self.status = if self.pending.is_some() {
                    "Use Check again to compare this draft."
                } else {
                    "Active outfit read from Apex."
                }
                .into();
                self.current = Some(snapshot)
            }
            Ok(Change::Reviewed(p)) => {
                self.pending = Some(p);
                self.conflict = None;
                self.status = "Review the selected item below. Your draft stays open.".into()
            }
            Ok(Change::Conflict(c)) => {
                self.clear_recovery();
                self.status = "The live target changed. The draft was kept.".into();
                self.conflict = Some(c);
                self.error = true;
            }
            Ok(Change::Stashed) => {
                self.pending = None;
                self.conflict = None;
                self.clear_recovery();
                self.status = "Kept for later. The game was unchanged.".into()
            }
            Ok(Change::Applied(a)) => {
                self.accepted = Some(a);
                self.pending = None;
                self.conflict = None;
                self.clear_recovery();
                self.status="Applied to Live Mode. Exact wardrobe verified. Save in game to keep this change.".into();
                self.current = None;
            }
            Ok(Change::Undone) => {
                self.accepted = None;
                self.pending = None;
                self.conflict = None;
                self.clear_recovery();
                self.status = "Undone. The original appearance and history now match.".into();
                self.current = None;
            }
            Ok(Change::Unchanged(message)) => {
                self.pending = None;
                self.conflict = None;
                self.clear_recovery();
                self.status = message;
                self.current = None;
            }
            Ok(Change::Awaiting {
                message,
                resolution,
            }) => {
                self.status = message;
                if !self.resolution_attempted {
                    self.resolution = resolution;
                }
            }
        }
    }

    fn clear_recovery(&mut self) {
        self.unresolved = None;
        self.recovery = None;
        self.resolution = None;
        self.resolution_attempted = false;
    }

    /// Keep the durable review as evidence and return to a new in-game read.
    pub fn fresh_review(&mut self, ctx: &egui::Context) {
        if !self.busy() && self.unresolved.is_none() {
            self.pending = None;
            self.conflict = None;
            self.current = None;
            self.submit(ctx, Job::Read);
        }
    }
}
