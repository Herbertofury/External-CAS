// SPDX-License-Identifier: GPL-3.0-or-later
//! Ordered local JSONL client for the trusted Apex CLI. Use a worker thread.
use crate::{
    Digest32, LinkError,
    live::{check_metadata, check_parents, parse_hex, to_hex},
    protocol::new_nonce,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::Duration,
};

const PROTOCOL: &str = "sims4/1";
const CONFIG_LIMIT: u64 = 262_144;
const CLI_LIMIT: u64 = 64 * 1024 * 1024;
const REPLY_LIMIT: usize = 8 * 1024 * 1024;
pub type OwnerResult<T> = std::result::Result<T, OwnerError>;

/// The dispatch ID remains available after a lost or unverifiable reply.
#[derive(Debug)]
pub struct OwnerError {
    pub dispatch_id: Option<String>,
    pub operation: Option<&'static str>,
    pub write_may_have_dispatched: bool,
    pub cause: LinkError,
}

impl fmt::Display for OwnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.dispatch_id, self.operation) {
            (Some(id), Some(operation)) => {
                write!(f, "Apex {operation} dispatch {id}: {}", self.cause)
            }
            _ => write!(f, "Apex owner bridge: {}", self.cause),
        }
    }
}

impl std::error::Error for OwnerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

impl From<LinkError> for OwnerError {
    fn from(cause: LinkError) -> Self {
        Self {
            dispatch_id: None,
            operation: None,
            write_may_have_dispatched: false,
            cause,
        }
    }
}

/// Explicitly trust the installed launcher and its own Python environment.
#[derive(Clone)]
pub struct OwnerBinding {
    executable: PathBuf,
    cli_sha256: Digest32,
    config: PathBuf,
    config_sha256: Digest32,
}

impl OwnerBinding {
    pub fn new(
        executable: impl AsRef<Path>,
        cli_sha256: Digest32,
        config: impl AsRef<Path>,
    ) -> OwnerResult<Self> {
        let executable = executable.as_ref().to_path_buf();
        let config = config.as_ref().to_path_buf();
        validate_cli_path(&executable)?;
        let mut executable_lease = lease_file(&executable, CLI_LIMIT)?;
        let mut config_lease = lease_file(&config, CONFIG_LIMIT)?;
        if hash_file(&mut executable_lease)? != cli_sha256 {
            return Err(LinkError::Authentication.into());
        }
        let config_sha256 = validate_config(&mut config_lease)?;
        Ok(Self {
            executable,
            cli_sha256,
            config,
            config_sha256,
        })
    }

    pub fn config_sha256(&self) -> Digest32 {
        self.config_sha256
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerState {
    Completed,
    Plan,
    Refused,
    Unresolved,
    Cancelled,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerWrite {
    Apply,
    Undo,
}

impl OwnerWrite {
    fn operation(self) -> &'static str {
        match self {
            Self::Apply => "owner_live_apply",
            Self::Undo => "owner_live_rollback",
        }
    }

    fn receipt_state(self) -> &'static str {
        match self {
            Self::Apply => "applied",
            Self::Undo => "rolled-back",
        }
    }

    pub fn phase(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Undo => "rollback",
        }
    }
}

/// Typed success or the original structured failure with its native identity.
#[derive(Debug)]
pub struct OwnerReceipt<T> {
    pub dispatch_id: String,
    pub operation: &'static str,
    pub ok: bool,
    pub state: OwnerState,
    pub request_id: Option<String>,
    pub error: Option<String>,
    pub result: Option<T>,
    pub failure: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    protocol: String,
    operation: String,
    dispatch_id: String,
    ok: bool,
    state: OwnerState,
    result: Option<Value>,
    error: Option<String>,
    #[serde(default)]
    replayed: bool,
}

#[derive(Serialize)]
struct Request<'a, A> {
    protocol: &'static str,
    operation: &'static str,
    dispatch_id: &'a str,
    arguments: A,
    execute_write: bool,
}

pub struct OwnerClient {
    process: Option<Process>,
    deadline: Duration,
}

impl OwnerClient {
    pub fn start(binding: &OwnerBinding, timeout: Duration) -> OwnerResult<Self> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(
                invalid("Apex owner timeout must be positive and at most 300 seconds").into(),
            );
        }
        let mut cli = lease_file(&binding.executable, CLI_LIMIT)?;
        let mut config = lease_file(&binding.config, CONFIG_LIMIT)?;
        if hash_file(&mut cli)? != binding.cli_sha256
            || validate_config(&mut config)? != binding.config_sha256
        {
            return Err(LinkError::Authentication.into());
        }
        let process = Process::start(binding, [cli, config])?;
        Ok(Self {
            process: Some(process),
            deadline: timeout,
        })
    }

    pub fn close(&mut self) {
        drop(self.process.take());
    }

    pub fn bridge_status(&mut self) -> OwnerResult<OwnerReceipt<BridgeStatus>> {
        self.call("bridge_status", json!({}), false)
    }

    /// Arm a short-lived read-only viewport subscription for an explicit local client.
    pub fn game_preview_arm(
        &mut self,
        pid: u32,
        client_pid: u32,
        invite_hex: &str,
        lease_ms: u32,
        max_fps: u32,
    ) -> OwnerResult<OwnerReceipt<GamePreviewStatus>> {
        crate::preview::validate_lease(pid, lease_ms, max_fps)?;
        validate_preview_invite(invite_hex)?;
        if client_pid == 0 {
            return Err(invalid("Game preview requires an exact local client PID").into());
        }
        self.checked(
            "game_preview_arm",
            json!({"pid":pid, "client_pid":client_pid, "invite_hex":invite_hex,
                   "lease_ms":lease_ms, "max_fps":max_fps}),
            true,
            |status: &GamePreviewStatus| status.pid == pid && status.ok && status.armed,
        )
    }

    pub fn game_preview_disarm(
        &mut self,
        pid: u32,
        invite_hex: &str,
    ) -> OwnerResult<OwnerReceipt<GamePreviewStatus>> {
        validate_sim(u64::from(pid))?;
        validate_preview_invite(invite_hex)?;
        self.checked(
            "game_preview_disarm",
            json!({"pid":pid, "invite_hex":invite_hex}),
            true,
            |status: &GamePreviewStatus| {
                status.pid == pid && status.ok && !status.armed && !status.streaming
            },
        )
    }

    pub fn game_preview_status(
        &mut self,
        pid: u32,
    ) -> OwnerResult<OwnerReceipt<GamePreviewStatus>> {
        validate_sim(u64::from(pid))?;
        self.checked(
            "game_preview_status",
            json!({"pid":pid}),
            false,
            |status: &GamePreviewStatus| {
                status.pid == pid && status.ok && (!status.streaming || status.armed)
            },
        )
    }

    /// Inspect a retained outer dispatch without resubmitting its action.
    pub fn bridge_receipt(&mut self, dispatch_id: &str) -> OwnerResult<OwnerReceipt<Value>> {
        validate_hex::<16>(dispatch_id)?;
        self.checked(
            "bridge_receipt",
            json!({"id": dispatch_id}),
            false,
            |result: &Value| match result.get("response") {
                Some(Value::Null) => {
                    result.get("phase").and_then(Value::as_str) == Some("submitted")
                }
                Some(response @ Value::Object(_)) => {
                    response.get("dispatch_id").and_then(Value::as_str) == Some(dispatch_id)
                        && response.get("protocol").and_then(Value::as_str) == Some(PROTOCOL)
                        && response.get("operation") == result.get("operation")
                        && response.get("state") == result.get("phase")
                }
                _ => false,
            },
        )
    }

    pub fn apex_status(&mut self) -> OwnerResult<OwnerReceipt<ApexStatus>> {
        self.call("apex_status", json!({}), false)
    }

    pub fn world_status(&mut self) -> OwnerResult<OwnerReceipt<WorldStatus>> {
        self.call("world_status", json!({}), false)
    }

    pub fn sim_status(&mut self, sim_id: u64) -> OwnerResult<OwnerReceipt<SimStatus>> {
        validate_sim(sim_id)?;
        self.checked(
            "sim_status",
            json!({"sim_id": sim_id.to_string()}),
            false,
            |result: &SimStatus| result.sim.as_ref().is_none_or(|sim| sim.id == sim_id),
        )
    }

    pub fn studio_status(
        &mut self,
        sim_id: u64,
        form: u32,
    ) -> OwnerResult<OwnerReceipt<StudioStatus>> {
        validate_sim(sim_id)?;
        if !valid_form(form) && !(0x4000_0000..0x8000_0000).contains(&form) {
            return Err(invalid("Expected an existing Studio form or appearance handle").into());
        }
        self.checked(
            "studio_status",
            json!({"sim_id": sim_id.to_string(), "form": form}),
            false,
            |result: &StudioStatus| {
                let mut lane = result.history_lane.split(':');
                result.inspected_form_flags == form
                    && lane.nth(2).and_then(decimal::parse) == Some(sim_id)
                    && lane.next().and_then(decimal::parse) == Some(u64::from(form))
            },
        )
    }

    pub fn history_record(
        &mut self,
        sim_id: u64,
        form: u32,
        expected_revision: &str,
        node_id: &str,
    ) -> OwnerResult<OwnerReceipt<NativeRecord>> {
        validate_sim(sim_id)?;
        validate_hex::<32>(expected_revision)?;
        validate_hex::<16>(node_id)?;
        if !valid_form(form) {
            return Err(invalid("An exact existing Sim form is required").into());
        }
        self.checked(
            "history_record",
            json!({"sim_id":sim_id.to_string(),"form":form,
            "expected_revision":expected_revision,"node_id":node_id}),
            false,
            |r: &NativeRecord| {
                r.sim_id == sim_id
                    && r.history_node == node_id
                    && r.evidence_only
                    && r.native_message_type == "EA.Sims4.Persistence.SimData"
                    && r.unknown_fields_retained_in_native_bytes
            },
        )
    }

    pub fn owner_live_target(
        &mut self,
        slot: OwnerSlot,
    ) -> OwnerResult<OwnerReceipt<OwnerObservation>> {
        slot.validate()?;
        self.checked(
            "owner_live_target",
            slot,
            false,
            |result: &OwnerObservation| result.matches_slot(slot),
        )
    }

    pub fn owner_live_review_part(
        &mut self,
        review: &OwnerPartReview,
    ) -> OwnerResult<OwnerReceipt<OwnerReview>> {
        review.slot.validate()?;
        review.basis.validate()?;
        validate_sim(review.replacement_cas_part_id)?;
        validate_indices(review.source_outfit, review.source_part)?;
        self.checked(
            "owner_live_review_part",
            review,
            true,
            |result: &OwnerReview| {
                result.matches(review.slot, &review.basis)
                    && result.plan.after_part.cas_part_id == review.replacement_cas_part_id
                    && result.plan.action == "part_preview"
            },
        )
    }

    pub fn owner_live_review_color(
        &mut self,
        review: &OwnerColorReview,
    ) -> OwnerResult<OwnerReceipt<OwnerReview>> {
        review.slot.validate()?;
        review.basis.validate()?;
        validate_packed(&review.before_color)?;
        validate_packed(&review.after_color)?;
        self.checked(
            "owner_live_review_color",
            review,
            true,
            |result: &OwnerReview| {
                result.matches(review.slot, &review.basis)
                    && result.plan.before.part.color_hex.as_deref() == Some(&review.before_color)
                    && result.plan.after_part.color_hex.as_deref() == Some(&review.after_color)
                    && result.plan.after_part.cas_part_id == result.plan.before.part.cas_part_id
                    && result.plan.action == "color_edit"
            },
        )
    }

    pub fn owner_live_compare(
        &mut self,
        review: &str,
    ) -> OwnerResult<OwnerReceipt<OwnerComparison>> {
        validate_hex::<32>(review)?;
        self.checked(
            "owner_live_compare",
            json!({"review": review}),
            false,
            |result: &OwnerComparison| {
                result.review == review
                    && !result.appearance_written
                    && matches!(result.state.as_str(), "match" | "conflict")
            },
        )
    }

    pub fn owner_live_stash(&mut self, review: &str) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        validate_hex::<32>(review)?;
        self.checked(
            "owner_live_stash",
            json!({"review": review}),
            true,
            |result: &OwnerMutation| {
                result.review == review
                    && result.state == "stashed"
                    && result.appearance_written == Some(false)
            },
        )
    }

    /// Submit this exact reviewed edit once. A lost receipt does not authorize retry.
    pub fn owner_live_apply(&mut self, review: &str) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        self.owner_live_apply_tracked(review, |_| {})
    }

    pub fn owner_live_apply_tracked(
        &mut self,
        review: &str,
        submitted: impl FnOnce(&str),
    ) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        validate_hex::<32>(review)?;
        self.checked_tracked(
            OwnerWrite::Apply.operation(),
            json!({"review": review}),
            true,
            submitted,
            |result: &OwnerMutation| result.matches(review, "applied"),
        )
    }

    pub fn owner_live_rollback(
        &mut self,
        review: &str,
        expected_revision: &str,
    ) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        self.owner_live_rollback_tracked(review, expected_revision, |_| {})
    }

    pub fn owner_live_rollback_tracked(
        &mut self,
        review: &str,
        expected_revision: &str,
        submitted: impl FnOnce(&str),
    ) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        validate_hex::<32>(review)?;
        validate_hex::<32>(expected_revision)?;
        self.checked_tracked(
            OwnerWrite::Undo.operation(),
            json!({"review": review, "expected_revision": expected_revision}),
            true,
            submitted,
            |result: &OwnerMutation| result.matches(review, "rolled-back"),
        )
    }

    pub fn owner_live_receipt(&mut self, review: &str) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        validate_hex::<32>(review)?;
        self.checked(
            "owner_live_receipt",
            json!({"review": review}),
            false,
            |result: &OwnerMutation| result.review == review,
        )
    }

    /// Inspect the exact outer write dispatch. A missing or pending receipt
    /// never authorizes replay or proves that the native write was withheld.
    pub fn retained_live_write(
        &mut self,
        dispatch: &str,
        write: OwnerWrite,
        review: &str,
    ) -> OwnerResult<Option<OwnerReceipt<OwnerMutation>>> {
        validate_hex::<32>(review)?;
        let receipt = self.bridge_receipt(dispatch)?;
        let Some(body) = receipt.result else {
            return Ok(None);
        };
        retained_write(body, dispatch, write, review).map_err(Into::into)
    }

    /// Cancel only the backend's exact owned preview, or reconcile a proved
    /// rejected native Apply. Neither operation retries the original edit.
    pub fn resolve_live_preview(
        &mut self,
        review: &str,
        write: OwnerWrite,
        discarded_before_dispatch: bool,
    ) -> OwnerResult<OwnerReceipt<OwnerMutation>> {
        validate_hex::<32>(review)?;
        let op = if discarded_before_dispatch {
            "owner_live_discard_preview"
        } else {
            "owner_live_reconcile"
        };
        self.checked(
            op,
            json!({"review": review, "phase": write.phase()}),
            true,
            |result: &OwnerMutation| {
                result.review == review
                    && (result.state == "stashed"
                        && result.appearance_written == Some(false)
                        && result.details.get("preview_cancelled") == Some(&Value::Bool(true))
                        || !discarded_before_dispatch
                            && result.matches(review, write.receipt_state()))
            },
        )
    }

    fn checked<A: Serialize, T: DeserializeOwned>(
        &mut self,
        operation: &'static str,
        arguments: A,
        execute_write: bool,
        matches: impl FnOnce(&T) -> bool,
    ) -> OwnerResult<OwnerReceipt<T>> {
        self.checked_tracked(operation, arguments, execute_write, |_| {}, matches)
    }

    fn checked_tracked<A: Serialize, T: DeserializeOwned>(
        &mut self,
        operation: &'static str,
        arguments: A,
        execute_write: bool,
        submitted: impl FnOnce(&str),
        matches: impl FnOnce(&T) -> bool,
    ) -> OwnerResult<OwnerReceipt<T>> {
        let receipt = self.call_tracked(operation, arguments, execute_write, submitted)?;
        if receipt
            .result
            .as_ref()
            .is_some_and(|result| !matches(result))
        {
            self.close();
            return Err(OwnerError {
                dispatch_id: Some(receipt.dispatch_id),
                operation: Some(operation),
                write_may_have_dispatched: execute_write,
                cause: LinkError::Stale(
                    "Apex receipt describes a different owner, revision or outcome".into(),
                ),
            });
        }
        Ok(receipt)
    }
    fn call<A: Serialize, T: DeserializeOwned>(
        &mut self,
        operation: &'static str,
        arguments: A,
        execute_write: bool,
    ) -> OwnerResult<OwnerReceipt<T>> {
        self.call_tracked(operation, arguments, execute_write, |_| {})
    }

    fn call_tracked<A: Serialize, T: DeserializeOwned>(
        &mut self,
        operation: &'static str,
        arguments: A,
        execute_write: bool,
        submitted: impl FnOnce(&str),
    ) -> OwnerResult<OwnerReceipt<T>> {
        let dispatch_id = to_hex(&new_nonce()?);
        let mut packet = serde_json::to_vec(&Request {
            protocol: PROTOCOL,
            operation,
            dispatch_id: &dispatch_id,
            arguments,
            execute_write,
        })
        .map_err(LinkError::from)?;
        if packet.len() >= 1024 * 1024 {
            return Err(LinkError::Budget("Apex owner request".into()).into());
        }
        packet.push(b'\n');
        let process = self
            .process
            .as_ref()
            .ok_or_else(|| LinkError::Stale("The owner bridge is closed".into()))?;
        if process.send.send(packet).is_err() {
            self.close();
            return Err(OwnerError {
                dispatch_id: Some(dispatch_id),
                operation: Some(operation),
                write_may_have_dispatched: false,
                cause: LinkError::Stale(
                    "The owner bridge exited before the request was queued".into(),
                ),
            });
        }
        submitted(&dispatch_id);
        let frame = match process.reply.recv_timeout(self.deadline) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "Apex did not reply in time").into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(LinkError::Stale("Apex owner bridge ended".into()))
            }
        };
        match frame.and_then(|frame| validate_receipt(frame, operation, &dispatch_id)) {
            Ok(receipt) => Ok(receipt),
            Err(cause) => {
                self.close();
                Err(OwnerError {
                    dispatch_id: Some(dispatch_id),
                    operation: Some(operation),
                    write_may_have_dispatched: execute_write,
                    cause,
                })
            }
        }
    }
}

fn retained_write(
    body: Value,
    dispatch: &str,
    write: OwnerWrite,
    review: &str,
) -> crate::Result<Option<OwnerReceipt<OwnerMutation>>> {
    if body.get("operation").and_then(Value::as_str) != Some(write.operation()) {
        return Err(invalid(
            "The retained dispatch belongs to a different Live operation",
        ));
    }
    let response = body
        .get("response")
        .ok_or_else(|| invalid("Missing retained Live response"))?;
    if response.is_null() {
        return Ok(None);
    }
    let frame = serde_json::from_value(response.clone())?;
    let receipt = validate_receipt::<OwnerMutation>(frame, write.operation(), dispatch)?;
    if receipt
        .result
        .as_ref()
        .is_some_and(|row| !row.matches(review, write.receipt_state()))
        || receipt
            .failure
            .as_ref()
            .and_then(|row| row.get("review"))
            .is_some_and(|id| id != review)
    {
        return Err(invalid(
            "The retained dispatch belongs to a different Live review",
        ));
    }
    Ok(Some(receipt))
}

fn validate_receipt<T: DeserializeOwned>(
    frame: Frame,
    operation: &'static str,
    dispatch_id: &str,
) -> crate::Result<OwnerReceipt<T>> {
    if frame.protocol != PROTOCOL
        || frame.operation != operation
        || frame.dispatch_id != dispatch_id
    {
        return Err(LinkError::Stale(
            "Apex response did not match the exact ordered dispatch".into(),
        ));
    }
    if frame.replayed {
        return Err(LinkError::Replay);
    }
    if frame.ok != matches!(frame.state, OwnerState::Completed | OwnerState::Plan)
        || frame.state == OwnerState::Plan
        || frame
            .result
            .as_ref()
            .is_some_and(|value| !value.is_object())
        || frame.ok && frame.error.is_some()
        || frame
            .result
            .as_ref()
            .and_then(|value| value.get("ok"))
            .is_some_and(|ok| ok.as_bool() != Some(frame.ok))
    {
        return Err(invalid("Apex receipt has a contradictory result state"));
    }
    let request_id = match frame.result.as_ref().and_then(|row| row.get("request_id")) {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            validate_hex::<16>(value)?;
            Some(value.clone())
        }
        _ => {
            return Err(invalid(
                "Apex receipt has an invalid native request identity",
            ));
        }
    };
    let (result, failure) = if frame.ok {
        let body = frame
            .result
            .ok_or_else(|| invalid("Apex completion is missing its result"))?;
        (Some(serde_json::from_value(body)?), None)
    } else {
        (None, frame.result)
    };
    Ok(OwnerReceipt {
        dispatch_id: frame.dispatch_id,
        operation,
        ok: frame.ok,
        state: frame.state,
        request_id,
        error: frame.error,
        result,
        failure,
    })
}

fn invalid(message: &str) -> LinkError {
    LinkError::Invalid(message.into())
}

fn validate_hex<const N: usize>(value: &str) -> crate::Result<()> {
    parse_hex::<N>(value)?;
    if value.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(invalid(
            "Apex IDs and revisions require lowercase hexadecimal",
        ));
    }
    Ok(())
}

fn validate_sim(value: u64) -> crate::Result<()> {
    if value == 0 {
        return Err(invalid("Expected an exact nonzero native ID"));
    }
    Ok(())
}

fn valid_form(value: u32) -> bool {
    matches!(value, 1 | 2 | 4 | 8 | 16 | 32 | 64)
}

fn validate_indices(outfit: u8, part: u16) -> crate::Result<()> {
    if outfit >= 128 || part >= 16384 {
        return Err(invalid(
            "Apex outfit or part index is outside its native bound",
        ));
    }
    Ok(())
}

fn validate_packed(value: &str) -> crate::Result<()> {
    parse_hex::<8>(value)?;
    if value.bytes().any(|byte| byte.is_ascii_lowercase()) {
        return Err(invalid(
            "Apex packed color requires 16 uppercase hexadecimal digits",
        ));
    }
    Ok(())
}

fn validate_preview_invite(invite: &str) -> crate::Result<()> {
    validate_hex::<16>(invite)?;
    if parse_hex::<16>(invite)? == [0; 16] {
        return Err(invalid(
            "Game preview requires an exact nonzero lease invitation",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
pub struct GamePreviewStatus {
    pub ok: bool,
    pub armed: bool,
    pub streaming: bool,
    pub pid: u32,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct OwnerSlot {
    #[serde(with = "decimal")]
    pub sim_id: u64,
    pub form: u32,
    pub outfit_index: u8,
    pub part_index: u16,
}

impl OwnerSlot {
    fn validate(self) -> crate::Result<()> {
        validate_sim(self.sim_id)?;
        if !valid_form(self.form) {
            return Err(invalid(
                "Apex live review requires one existing native form",
            ));
        }
        validate_indices(self.outfit_index, self.part_index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OwnerOrigin {
    Tray,
    Save,
    Live,
}

#[derive(Clone, Debug, Serialize)]
pub struct OwnerReviewBasis {
    pub expected_revision: String,
    pub origin: OwnerOrigin,
    pub source_revision: String,
}

impl OwnerReviewBasis {
    fn validate(&self) -> crate::Result<()> {
        validate_hex::<32>(&self.expected_revision)?;
        validate_hex::<32>(&self.source_revision)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct OwnerPartReview {
    #[serde(flatten)]
    pub slot: OwnerSlot,
    #[serde(flatten)]
    pub basis: OwnerReviewBasis,
    pub source_outfit: u8,
    pub source_part: u16,
    #[serde(with = "decimal")]
    pub replacement_cas_part_id: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct OwnerColorReview {
    #[serde(flatten)]
    pub slot: OwnerSlot,
    #[serde(flatten)]
    pub basis: OwnerReviewBasis,
    pub before_color: String,
    pub after_color: String,
}

#[derive(Deserialize)]
pub struct NativeRecord {
    #[serde(with = "decimal")]
    pub sim_id: u64,
    #[serde(with = "decimal")]
    pub save_guid: u64,
    pub history_node: String,
    pub history_lane: String,
    pub native_message_type: String,
    pub native_sha256: String,
    pub native_bytes: usize,
    pub native_base64: String,
    pub evidence_only: bool,
    pub unknown_fields_retained_in_native_bytes: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BridgeStatus {
    pub protocol: String,
    pub operations: u32,
    pub scopes: Vec<String>,
    pub has_profile: bool,
    pub game_contacted: bool,
    pub native: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ApexStatus {
    pub isolated: bool,
    pub state: String,
    pub script_connected: bool,
    pub owner_ready: bool,
    pub event_loop_ready: bool,
    pub pid: Option<u32>,
    pub build: Option<String>,
    pub script_sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WorldStatus {
    #[serde(flatten)]
    pub selection: OwnerWorld,
    pub clock_speed: i32,
    pub household_members: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerWorld {
    #[serde(with = "decimal")]
    pub save_guid: u64,
    pub save_slot: u32,
    #[serde(with = "decimal")]
    pub zone_id: u64,
    #[serde(with = "decimal")]
    pub household_id: u64,
    #[serde(with = "decimal")]
    pub client_id: u64,
    #[serde(default, with = "decimal_optional")]
    pub active_sim_id: Option<u64>,
    pub world_revision: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SimStatus {
    pub sim: Option<ObservedSim>,
    pub revision: Option<String>,
    #[serde(flatten)]
    pub details: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ObservedSim {
    #[serde(with = "decimal")]
    pub id: u64,
    pub name: Option<String>,
    pub current_form: Option<u32>,
    pub instanced: bool,
    pub current_outfit: Option<(u8, u8)>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct StudioStatus {
    pub revision: Option<String>,
    pub history_lane: String,
    pub appearance_sha256: String,
    pub inspected_form_flags: u32,
    pub current_form_flags: u32,
    pub pending_preview: Option<String>,
    pub current_outfit_index: Option<u8>,
    pub outfit_inventory: Vec<OwnerOutfit>,
    #[serde(flatten)]
    pub details: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerOutfitIdentity {
    pub index: u8,
    pub category: u8,
    pub ordinal: u8,
    #[serde(with = "decimal")]
    pub outfit_id: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OwnerOutfit {
    #[serde(flatten)]
    pub identity: OwnerOutfitIdentity,
    pub category_name: Option<String>,
    pub parts: Vec<OwnerPart>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerPart {
    pub index: u16,
    pub body_type: u32,
    pub target: String,
    #[serde(with = "decimal")]
    pub cas_part_id: u64,
    pub color_hex: Option<String>,
    #[serde(default, with = "decimal_optional")]
    pub object_id: Option<u64>,
    pub layer_id: Option<u32>,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerTarget {
    pub world: OwnerWorld,
    pub generation: String,
    pub form: u32,
    pub slot: OwnerOutfitIdentity,
    pub part_index: u16,
    pub layer_id: Option<u32>,
    pub body_type: u32,
    pub lane: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerObservation {
    pub target: OwnerTarget,
    pub part: OwnerPart,
    pub wardrobe_sha256: String,
    pub appearance_sha256: String,
    pub history_node: String,
    pub pending_preview: Option<String>,
    pub revision: String,
}

impl OwnerObservation {
    fn matches_slot(&self, slot: OwnerSlot) -> bool {
        self.target.world.active_sim_id == Some(slot.sim_id)
            && self.target.form == slot.form
            && self.target.slot.index == slot.outfit_index
            && self.target.part_index == slot.part_index
            && self.part.index == slot.part_index
            && self.target.body_type == self.part.body_type
            && self.target.layer_id == self.part.layer_id
            && self.part.target
                == format!(
                    "{}:{}:{}",
                    slot.outfit_index, self.part.body_type, slot.part_index
                )
            && self.target.slot.outfit_id != 0
            && self.part.cas_part_id != 0
            && validate_hex::<32>(&self.revision).is_ok()
            && validate_hex::<32>(&self.appearance_sha256).is_ok()
            && validate_hex::<32>(&self.wardrobe_sha256).is_ok()
            && validate_hex::<16>(&self.history_node).is_ok()
            && self
                .pending_preview
                .as_deref()
                .is_none_or(|preview| validate_hex::<16>(preview).is_ok())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerReview {
    pub state: String,
    pub review: String,
    pub plan: OwnerReviewPlan,
    pub appearance_written: bool,
}

impl OwnerReview {
    fn matches(&self, slot: OwnerSlot, basis: &OwnerReviewBasis) -> bool {
        let before = &self.plan.before;
        let after = &self.plan.after_part;
        self.state == "reviewed"
            && !self.appearance_written
            && validate_hex::<32>(&self.review).is_ok()
            && before.matches_slot(slot)
            && before.revision == basis.expected_revision
            && self.plan.origin == basis.origin
            && self.plan.source_revision == basis.source_revision
            && after.target == before.part.target
            && after.index == before.part.index
            && after.layer_id == before.part.layer_id
            && after.body_type == before.part.body_type
            && after.object_id == before.part.object_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OwnerReviewPlan {
    pub origin: OwnerOrigin,
    pub source_revision: String,
    pub before: OwnerObservation,
    pub after_part: OwnerPart,
    pub after_wardrobe_sha256: String,
    pub action: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OwnerComparison {
    pub review: String,
    pub state: String,
    pub differences: Vec<String>,
    pub current: Option<OwnerObservation>,
    pub appearance_written: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OwnerMutation {
    pub state: String,
    pub review: String,
    pub appearance_written: Option<bool>,
    pub readback_verified: Option<bool>,
    pub after: Option<OwnerObservation>,
    #[serde(default)]
    pub differences: Vec<String>,
    #[serde(flatten)]
    pub details: BTreeMap<String, Value>,
}

impl OwnerMutation {
    fn matches(&self, review: &str, expected: &str) -> bool {
        self.review == review
            && match self.state.as_str() {
                state if state == expected => {
                    self.readback_verified == Some(true)
                        && self.appearance_written == Some(true)
                        && self.after.is_some()
                        && self
                            .details
                            .get("request_id")
                            .and_then(Value::as_str)
                            .is_some()
                }
                "conflict" => self.appearance_written == Some(false),
                _ => false,
            }
    }
}

mod decimal {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn parse(value: &str) -> Option<u64> {
        let number = value.parse::<u64>().ok()?;
        (number.to_string() == value).then_some(number)
    }
    pub fn serialize<S: Serializer>(value: &u64, output: S) -> Result<S::Ok, S::Error> {
        output.collect_str(value)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
        parse(&String::deserialize(input)?)
            .ok_or_else(|| D::Error::custom("Expected exact decimal native uint64"))
    }
}

mod decimal_optional {
    use serde::{Deserialize, Deserializer, de::Error};
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
        Option::<String>::deserialize(input)?
            .map(|value| {
                super::decimal::parse(&value)
                    .ok_or_else(|| D::Error::custom("Expected exact decimal native uint64"))
            })
            .transpose()
    }
}

fn local_absolute(path: &Path) -> crate::Result<()> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(invalid(
            "The Apex owner bridge requires an absolute local path",
        ));
    }
    #[cfg(windows)]
    windows::validate_local_path(path)?;
    Ok(())
}

fn validate_cli_path(path: &Path) -> crate::Result<()> {
    local_absolute(path)?;
    #[cfg(windows)]
    if !path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(invalid("Select the installed Apex CLI executable"));
    }
    Ok(())
}

fn lease_file(path: &Path, limit: u64) -> crate::Result<File> {
    local_absolute(path)?;
    check_parents(path)?;
    check_metadata(&std::fs::symlink_metadata(path)?, false)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Deny replacement and writes while the trusted child is using the binding.
        options.share_mode(1).custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let info = file.metadata()?;
    check_metadata(&info, false)?;
    if !(1..=limit).contains(&info.len()) {
        return Err(LinkError::Budget(
            "Apex executable or configuration file".into(),
        ));
    }
    Ok(file)
}

fn hash_file(file: &mut File) -> crate::Result<Digest32> {
    let mut buffer = [0; 32 * 1024];
    let mut input = file.take(CLI_LIMIT + 1);
    let mut hasher = Sha256::new();
    loop {
        let size = input.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hasher.update(&buffer[..size]);
    }
    if input.limit() == 0 {
        return Err(LinkError::Budget("Apex executable digest".into()));
    }
    Ok(hasher.finalize().into())
}

fn validate_config(file: &mut File) -> crate::Result<Digest32> {
    let mut bytes = Vec::new();
    file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(LinkError::Budget("Apex private configuration".into()));
    }
    let config: Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
    if config.get("schema").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(invalid("An exact sims4/1 configuration is required"));
    }
    for key in ["apex", "workspace", "scratch"] {
        let root = config.get(key).and_then(Value::as_str).ok_or_else(|| {
            invalid("Apex configuration requires local source, workspace and scratch roots")
        })?;
        local_absolute(Path::new(root))?;
    }
    if let Some(scopes) = config.get("scopes") {
        let scopes = scopes
            .as_array()
            .ok_or_else(|| invalid("Apex configuration scopes must be an array"))?;
        if !scopes.iter().any(|item| item == "read")
            || scopes.iter().any(|item| {
                !matches!(
                    item.as_str(),
                    Some("read" | "project" | "preview" | "live" | "launch" | "save" | "exit")
                )
            })
        {
            return Err(invalid(
                "Apex configuration contains unsupported access scopes",
            ));
        }
    }
    Ok(Sha256::digest(bytes).into())
}

struct Process {
    send: SyncSender<Vec<u8>>,
    reply: Receiver<crate::Result<Frame>>,
    child: Child,
    job: Option<windows::Job>,
    _leases: [File; 2],
}

impl Process {
    fn start(binding: &OwnerBinding, leases: [File; 2]) -> crate::Result<Self> {
        let mut command = Command::new(&binding.executable);
        command
            .arg("--config")
            .arg(&binding.config)
            .args(["--json", "bridge-stream"])
            .current_dir(
                binding
                    .executable
                    .parent()
                    .expect("validated executable parent"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("SIMS4_CONFIG")
            .env_remove("PYTHONPATH")
            .env_remove("PYTHONHOME")
            .env_remove("PYTHONSTARTUP")
            .env("PYTHONNOUSERSITE", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1");
        let (child, job) = windows::spawn(&mut command)?;
        let (send, inbox) = mpsc::sync_channel::<Vec<u8>>(1);
        let (outbox, reply) = mpsc::sync_channel(1);
        let mut process = Self {
            send,
            reply,
            child,
            job: Some(job),
            _leases: leases,
        };
        let mut input = process
            .child
            .stdin
            .take()
            .ok_or_else(|| invalid("Apex CLI has no request pipe"))?;
        let output = process
            .child
            .stdout
            .take()
            .ok_or_else(|| invalid("Apex CLI has no response pipe"))?;
        thread::Builder::new()
            .name("apex-owner-jsonl".into())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                // Each queued call is issued once. Killing the owned job releases both pipes.
                while let Ok(request) = inbox.recv() {
                    let reply = input
                        .write_all(&request)
                        .and_then(|()| input.flush())
                        .map_err(LinkError::from)
                        .and_then(|()| read_frame(&mut reader));
                    let failed = reply.is_err();
                    if outbox.send(reply).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(process)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The job owns the Windows executable launcher and all its descendants.
        drop(self.job.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_frame(input: &mut impl BufRead) -> crate::Result<Frame> {
    let mut bytes = Vec::new();
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Apex owner bridge closed without a full reply",
            )
            .into());
        }
        let end = buffer.iter().position(|byte| *byte == b'\n');
        let extent = end.unwrap_or(buffer.len());
        if bytes.len() + extent > REPLY_LIMIT {
            return Err(LinkError::Budget("Apex owner JSONL receipt".into()));
        }
        bytes.extend_from_slice(&buffer[..extent]);
        if end.is_some() {
            if extent + 1 != buffer.len() {
                return Err(invalid(
                    "Apex sent unsolicited output after the ordered response",
                ));
            }
            input.consume(extent + 1);
            return Ok(serde_json::from_slice(&bytes)?);
        }
        input.consume(extent);
    }
}

#[cfg(not(windows))]
mod windows {
    use super::*;
    pub struct Job;
    pub(super) fn spawn(_: &mut Command) -> crate::Result<(Child, Job)> {
        Err(LinkError::Unsupported(
            "The Apex owner bridge requires Windows".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Cursor};

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn envelope(operation: &str, result: Value) -> Value {
        json!({"protocol": PROTOCOL, "operation": operation, "dispatch_id": ID,
               "ok": true, "state": "completed", "result": result})
    }

    fn parse<T: DeserializeOwned>(
        value: Value,
        operation: &'static str,
    ) -> crate::Result<OwnerReceipt<T>> {
        validate_receipt(serde_json::from_value(value)?, operation, ID)
    }

    #[test]
    fn ordered_receipts_reject_foreign_and_replayed_results() {
        let mut row = envelope(
            "owner_live_stash",
            json!({"state":"stashed","review":"example","appearance_written":false}),
        );
        assert!(parse::<OwnerMutation>(row.clone(), "owner_live_apply").is_err());
        row["dispatch_id"] = json!("fedcba9876543210fedcba9876543210");
        assert!(parse::<OwnerMutation>(row.clone(), "owner_live_stash").is_err());
        row["dispatch_id"] = json!(ID);
        row["replayed"] = json!(true);
        assert!(matches!(
            parse::<OwnerMutation>(row, "owner_live_stash"),
            Err(LinkError::Replay)
        ));
    }

    #[test]
    fn tracking_a_write_on_a_closed_transport_never_marks_it_submitted() {
        let mut closed = OwnerClient {
            process: None,
            deadline: Duration::from_secs(1),
        };
        let err = closed
            .owner_live_apply_tracked(&"a".repeat(64), |_| {
                panic!("a command was tracked before it entered the owner pipe")
            })
            .unwrap_err();
        assert!(!err.write_may_have_dispatched);
        assert!(err.dispatch_id.is_none());
    }

    #[test]
    fn retained_live_evidence_is_bound_to_the_original_dispatch_operation_and_review() {
        let review = "a".repeat(64);
        let pending = json!({"operation":"owner_live_apply","phase":"submitted","response":null});
        assert!(
            retained_write(pending, ID, OwnerWrite::Apply, &review)
                .unwrap()
                .is_none()
        );
        let mut frame = envelope(
            "owner_live_apply",
            json!({"state":"conflict","review":review,"appearance_written":false}),
        );
        let body = |response| json!({"operation":"owner_live_apply","phase":"completed","response":response});
        assert!(
            retained_write(body(frame.clone()), ID, OwnerWrite::Apply, &review)
                .unwrap()
                .is_some()
        );
        assert!(retained_write(body(frame.clone()), ID, OwnerWrite::Undo, &review).is_err());
        assert!(
            retained_write(body(frame.clone()), ID, OwnerWrite::Apply, &"b".repeat(64)).is_err()
        );
        frame["dispatch_id"] = json!("fedcba9876543210fedcba9876543210");
        assert!(retained_write(body(frame), ID, OwnerWrite::Apply, &review).is_err());
    }

    #[test]
    fn refuses_ambiguous_or_unbounded_jsonl() {
        assert!(read_frame(&mut Cursor::new(b"{}\n{}\n")).is_err());
        assert!(matches!(
            read_frame(&mut Cursor::new(vec![b'x'; REPLY_LIMIT + 2])),
            Err(LinkError::Budget(_))
        ));
        let duplicated = br#"{"protocol":"sims4/1","operation":"bridge_status","operation":"owner_live_apply","dispatch_id":"0123456789abcdef0123456789abcdef","ok":false,"state":"refused"}"#;
        let mut line = duplicated.to_vec();
        line.push(b'\n');
        assert!(read_frame(&mut Cursor::new(line)).is_err());
    }

    #[test]
    fn retains_structured_refusals_and_full_native_id_precision() {
        let mut row = envelope(
            "owner_live_apply",
            json!({"state":"failed","request_id": ID,"reason":"native owner changed"}),
        );
        row["ok"] = json!(false);
        row["state"] = json!("refused");
        row["error"] = json!("Native owner changed.");
        let result = parse::<OwnerMutation>(row, "owner_live_apply").unwrap();
        assert!(!result.ok);
        assert_eq!(result.request_id.as_deref(), Some(ID));
        assert_eq!(result.failure.unwrap()["reason"], "native owner changed");
        assert_eq!(result.error.as_deref(), Some("Native owner changed."));
        let target = OwnerSlot {
            sim_id: u64::MAX,
            form: 64,
            outfit_index: 2,
            part_index: 3,
        };
        assert_eq!(
            serde_json::to_value(target).unwrap()["sim_id"],
            "18446744073709551615"
        );
    }

    #[test]
    #[ignore = "requires explicit existing trusted CLI, SHA256, Apex source and task scratch"]
    fn actual_pinned_cli_serves_a_read_only_configuration_without_game_access() {
        let get_path = |name| PathBuf::from(std::env::var_os(name).unwrap());
        let executable = get_path("EXTERNAL_CAS_OWNER_CLI");
        let apex = get_path("EXTERNAL_CAS_OWNER_APEX_ROOT");
        let workspace = tempfile::tempdir_in(get_path("EXTERNAL_CAS_OWNER_SCRATCH")).unwrap();
        let root = workspace.path();
        let project = root.join("project");
        let session = root.join("session");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&session).unwrap();
        let config = root.join("bridge.json");
        let content = json!({"schema": PROTOCOL, "apex": apex, "workspace": project,
                             "scratch": session, "scopes": ["read"]});
        fs::write(&config, serde_json::to_vec(&content).unwrap()).unwrap();
        let hash =
            parse_hex::<32>(&std::env::var("EXTERNAL_CAS_OWNER_CLI_SHA256").unwrap()).unwrap();
        let binding = OwnerBinding::new(executable, hash, &config).unwrap();
        let mut client = OwnerClient::start(&binding, Duration::from_secs(20)).unwrap();
        let first = client.bridge_status().unwrap();
        let second = client.bridge_status().unwrap();
        assert_ne!(first.dispatch_id, second.dispatch_id);
        for receipt in [first, second] {
            let result = receipt.result.expect("actual CLI returned bridge_status");
            assert_eq!(result.protocol, PROTOCOL);
            assert_eq!(result.scopes, ["read"]);
            assert!(!result.has_profile && !result.game_contacted);
            assert!(result.operations > 20);
        }
        let refused = client.owner_live_apply(&"a".repeat(64)).unwrap();
        assert!(!refused.ok && refused.state == OwnerState::Refused);
        client.close();
        assert!(client.bridge_status().is_err());
        let mut timed = OwnerClient::start(&binding, Duration::from_millis(1)).unwrap();
        let timeout = timed.bridge_status().unwrap_err();
        assert!(
            matches!(&timeout.cause, LinkError::Io(error) if error.kind() == io::ErrorKind::TimedOut)
        );
        assert!(timeout.dispatch_id.is_some());
        assert!(!timeout.write_may_have_dispatched);
        assert!(timed.process.is_none());
        fs::write(&config, b"{}").unwrap();
        assert!(OwnerClient::start(&binding, Duration::from_secs(2)).is_err());
    }

    #[test]
    #[ignore = "requires authorized retained QA04 receipt fixture directory; contacts no game"]
    fn retained_owner_receipts_match_typed_native_contract() {
        let root = PathBuf::from(std::env::var_os("EXTERNAL_CAS_OWNER_QA").unwrap());
        let read = |name: &str| {
            let input = fs::read(root.join(format!("qa04-top-01-{name}.json"))).unwrap();
            serde_json::from_slice::<Frame>(&input).unwrap()
        };
        fn check<T: DeserializeOwned>(frame: Frame, op: &'static str) -> T {
            let expected = frame.dispatch_id.to_owned();
            validate_receipt::<T>(frame, op, &expected)
                .unwrap()
                .result
                .unwrap()
        }
        let target = check::<OwnerObservation>(read("target"), "owner_live_target");
        let plan = check::<OwnerReview>(read("review"), "owner_live_review_part");
        let applied = check::<OwnerMutation>(read("apply"), "owner_live_apply");
        let receipt = check::<OwnerMutation>(read("receipt"), "owner_live_receipt");
        let _ = check::<ApexStatus>(read("status"), "apex_status");
        let _ = check::<SimStatus>(read("actor"), "sim_status");
        let _ = check::<OwnerComparison>(read("compare"), "owner_live_compare");
        assert_eq!(target, plan.plan.before);
        assert_eq!(applied.after, receipt.after);
        let slot = OwnerSlot {
            sim_id: target.target.world.active_sim_id.unwrap(),
            form: target.target.form,
            outfit_index: target.target.slot.index,
            part_index: target.target.part_index,
        };
        let basis = OwnerReviewBasis {
            expected_revision: target.revision.clone(),
            origin: plan.plan.origin,
            source_revision: plan.plan.source_revision.clone(),
        };
        assert!(target.matches_slot(slot) && plan.matches(slot, &basis));
        assert!(applied.matches(&plan.review, "applied"));
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        ffi::c_void,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        path::Prefix,
        ptr,
    };

    type Handle = *mut c_void;

    pub struct Job(OwnedHandle);

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_ws: usize,
        max_ws: usize,
        max_processes: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io_counters: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process: usize,
        peak_job: usize,
    }

    #[repr(C)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        id: u32,
        owner: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, bytes: u32)
        -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
        fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
        fn OpenThread(access: u32, inherit: i32, tid: u32) -> Handle;
        fn ResumeThread(thread: Handle) -> u32;
    }

    fn handle(raw: Handle) -> io::Result<OwnedHandle> {
        if raw.is_null() || raw as usize == usize::MAX {
            return Err(io::Error::last_os_error());
        }
        // Each caller passes an owned kernel handle on success.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    pub(super) fn validate_local_path(path: &Path) -> crate::Result<()> {
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return Err(invalid("Apex owner paths require a local Windows drive"));
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return Err(invalid("Apex owner paths require a local Windows drive"));
        };
        if path.components().any(|part| matches!(part, Component::Normal(value) if value.encode_wide().any(|unit| matches!(unit, 0 | 58)))) {
            return Err(invalid("Apex owner paths cannot use a named stream"));
        }
        let root = [u16::from(letter), 58, 92, 0];
        if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6) {
            return Err(invalid(
                "Apex executable and configuration require local Windows storage",
            ));
        }
        Ok(())
    }

    pub(super) fn spawn(command: &mut Command) -> crate::Result<(Child, Job)> {
        let job = Job(handle(unsafe {
            CreateJobObjectW(ptr::null(), ptr::null())
        })?);
        let mut limit = ExtendedLimit::default();
        limit.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                9,
                ptr::from_ref(&limit).cast(),
                size_of::<ExtendedLimit>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        // Suspend the launcher until assigned. This prevents its Python child
        // from escaping the job before assignment and retaining open pipes.
        let mut child = command.creation_flags(0x0800_0004).spawn()?;
        let task = child.id();
        let result = (|| -> crate::Result<()> {
            if unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), child.as_raw_handle()) }
                == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            resume_launcher(task)
        })();
        if let Err(error) = result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, job))
    }

    fn resume_launcher(pid: u32) -> crate::Result<()> {
        let snapshot = handle(unsafe { CreateToolhelp32Snapshot(4, 0) })?;
        let mut entry = ThreadEntry {
            size: size_of::<ThreadEntry>() as u32,
            usage: 0,
            id: 0,
            owner: 0,
            base_priority: 0,
            delta_priority: 0,
            flags: 0,
        };
        if unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let mut selected = None;
        loop {
            if entry.size < 16 {
                return Err(invalid(
                    "Windows did not report a complete launcher thread record",
                ));
            }
            if entry.owner == pid && selected.replace(entry.id).is_some() {
                return Err(invalid(
                    "The suspended Apex launcher has ambiguous startup threads",
                ));
            }
            entry.size = size_of::<ThreadEntry>() as u32;
            if unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(18) {
                    return Err(error.into());
                }
                break;
            }
        }
        let id = selected
            .ok_or_else(|| invalid("Windows did not expose the suspended Apex launcher thread"))?;
        let primary = handle(unsafe { OpenThread(2, 0, id) })?;
        if unsafe { ResumeThread(primary.as_raw_handle()) } != 1 {
            return Err(invalid("Windows did not resume the owned Apex launcher"));
        }
        Ok(())
    }
}
