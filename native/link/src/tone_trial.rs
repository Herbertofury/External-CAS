// SPDX-License-Identifier: GPL-3.0-or-later
//! One disposable Live appearance trial. This path does not register or imply
//! a production WriteQualification for the generic LinkController.
use crate::{
    Digest32, LinkError, OperationId, Result, RuntimeSession, SimIdentity,
    live::{ProfileLiveClient, SelectedSnapshot},
    protocol::ControlMessage,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const FIELD: &str = "skin_tone_val_shift";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToneDirection {
    Increase,
    Decrease,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToneTrialState {
    Prepared,
    Armed,
    Applied,
    Rejected,
    RolledBack,
    RecoveryRequired,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToneTrialPlan {
    pub operation_id: OperationId,
    pub session: RuntimeSession,
    pub identity: SimIdentity,
    pub selection_sequence: u64,
    pub field: String,
    pub direction: ToneDirection,
    pub before_shift: f64,
    pub after_shift: f64,
    pub base_revision: Digest32,
    pub expected_after_revision: Digest32,
    pub review_sha256: Digest32,
}

impl ToneTrialPlan {
    pub fn validate(&self) -> Result<()> {
        self.identity.validate()?;
        let step = match self.direction {
            ToneDirection::Increase => 1.0 / 16.0,
            ToneDirection::Decrease => -1.0 / 16.0,
        };
        let expected = (self.before_shift + step) as f32 as f64;
        if self.field != FIELD
            || self.session.save != self.identity.save
            || self.identity.form.is_some()
            || self.session.game_build.is_empty()
            || self.session.adapter_build.is_empty()
            || self.session.nonce == [0; 16]
            || self.operation_id == [0; 16]
            || self.selection_sequence == 0
            || self.base_revision == self.expected_after_revision
            || !(-1.0..=1.0).contains(&self.before_shift)
            || !(-1.0..=1.0).contains(&self.after_shift)
            || self.after_shift == self.before_shift
            || expected.to_bits() != self.after_shift.to_bits()
        {
            return Err(LinkError::Invalid("Unexpected tone trial plan".into()));
        }
        let digest: Digest32 = Sha256::digest(serde_json::to_vec(&(
            self.operation_id,
            &self.session,
            &self.identity,
            self.selection_sequence,
            &self.field,
            self.direction,
            self.base_revision,
            self.expected_after_revision,
            format!("{:016x}", self.before_shift.to_bits()),
            format!("{:016x}", self.after_shift.to_bits()),
        ))?)
        .into();
        if digest != self.review_sha256 {
            return Err(LinkError::Invalid(
                "Tone trial review digest differs".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToneTrialOutcome {
    pub plan: ToneTrialPlan,
    pub state: ToneTrialState,
    pub observed_revision: Option<Digest32>,
    pub detail: Option<String>,
}

impl ToneTrialOutcome {
    fn validate(&self) -> Result<()> {
        self.plan.validate()?;
        let expected = match self.state {
            ToneTrialState::Applied => Some(self.plan.expected_after_revision),
            ToneTrialState::Rejected | ToneTrialState::RolledBack => Some(self.plan.base_revision),
            ToneTrialState::Prepared | ToneTrialState::Armed | ToneTrialState::RecoveryRequired => {
                None
            }
        };
        if self.observed_revision != expected {
            return Err(LinkError::Invalid(
                "Tone trial did not verify the expected revision".into(),
            ));
        }
        Ok(())
    }
}

impl ProfileLiveClient {
    pub fn prepare_tone_trial(
        &self,
        selected: &SelectedSnapshot,
        direction: ToneDirection,
    ) -> Result<ToneTrialOutcome> {
        selected.snapshot.validate()?;
        let selection = &selected.selection;
        if selection.session.nonce != self.session_nonce
            || selection.identity.as_ref() != Some(&selected.snapshot.identity)
        {
            return Err(LinkError::Stale(
                "Tone trial snapshot does not match this Live selection".into(),
            ));
        }
        let outcome = self.tone_request(
            ControlMessage::TrialTonePrepare {
                identity: selected.snapshot.identity.clone(),
                selection_sequence: selection.sequence,
                base_revision: selected.snapshot.revision,
                direction,
            },
            None,
        )?;
        if outcome.state != ToneTrialState::Prepared
            || outcome.plan.session != selection.session
            || outcome.plan.identity != selected.snapshot.identity
            || outcome.plan.selection_sequence != selection.sequence
            || outcome.plan.base_revision != selected.snapshot.revision
            || outcome.plan.direction != direction
        {
            return Err(LinkError::Stale(
                "Returned tone trial differs from the requested selection".into(),
            ));
        }
        Ok(outcome)
    }

    pub fn apply_tone_trial(&self, review_sha256: Digest32) -> Result<ToneTrialOutcome> {
        self.tone_request(
            ControlMessage::TrialToneApply { review_sha256 },
            Some(review_sha256),
        )
    }

    pub fn tone_trial_status(&self, review_sha256: Digest32) -> Result<ToneTrialOutcome> {
        self.tone_request(
            ControlMessage::TrialToneStatus { review_sha256 },
            Some(review_sha256),
        )
    }

    pub fn rollback_tone_trial(&self, review_sha256: Digest32) -> Result<ToneTrialOutcome> {
        self.tone_request(
            ControlMessage::TrialToneRollback { review_sha256 },
            Some(review_sha256),
        )
    }

    fn tone_request(
        &self,
        message: ControlMessage,
        review: Option<Digest32>,
    ) -> Result<ToneTrialOutcome> {
        let ControlMessage::TrialToneOutcome(outcome) = self.request(&message)? else {
            return Err(LinkError::Invalid("Expected a tone trial outcome".into()));
        };
        outcome.validate()?;
        if outcome.plan.session.nonce != self.session_nonce
            || review.is_some_and(|digest| digest != outcome.plan.review_sha256)
        {
            return Err(LinkError::Stale(
                "Tone trial pair or review digest changed".into(),
            ));
        }
        Ok(outcome)
    }
}
