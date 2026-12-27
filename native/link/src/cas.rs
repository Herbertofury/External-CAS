// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-owned CAS observations. Live SimInfo is a separate authority.
use crate::{
    Digest32, LinkError, OperationId, Result,
    live::{bounded_read, check_metadata, check_parents, parse_hex, to_hex},
    protocol::new_nonce,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod watch;

pub const PROFILE_CAS_FOLDER: &str = "ExternalCAS-CAS";
pub const OBSERVATION_FILE: &str = "observation.json";
const PROTOCOL: u32 = 1;
const MAX_OBSERVATION_BYTES: usize = 96 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CasObservationState {
    Active,
    Unavailable,
    Closed,
}

/// Decimal-string wire identities retain all bits through AS3, Python, and JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasTarget {
    #[serde(with = "decimal")]
    pub save_guid: u64,
    #[serde(with = "decimal")]
    pub household_id: u64,
    #[serde(with = "decimal")]
    pub sim_id: u64,
    pub owner_id: String,
    pub native_generation: String,
    pub native_session: u32,
    pub form_flags: u32,
    pub form_layer: u32,
    pub outfit_type: u8,
    pub outfit_index: u8,
}

impl CasTarget {
    fn validate(&self) -> Result<()> {
        let valid_owner = self.owner_id.split_once('/').is_some_and(|(owner, form)| {
            [owner, form].iter().all(|part| {
                (1..=64).contains(&part.len())
                    && part.bytes().enumerate().all(|(index, byte)| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || byte == b'_'
                            || (byte == b'-' && index > 0)
                    })
            })
        });
        let generation = self.native_generation.parse::<u64>().ok();
        if self.save_guid == 0
            || self.household_id == 0
            || self.sim_id == 0
            || !valid_owner
            || !generation
                .is_some_and(|value| value > 0 && value.to_string() == self.native_generation)
            || self.native_session == 0
            || self.form_layer > 1
            || self.form_flags.count_ones() != 1
            || self.outfit_index >= 5
        {
            return Err(invalid(
                "CAS target lacks an exact save, owner, layer or outfit",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasPartKey {
    #[serde(with = "instance")]
    pub part_key: u64,
    pub body_type: u32,
    pub layer: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasPart {
    #[serde(with = "instance")]
    pub part_key: u64,
    pub body_type: u32,
    #[serde(with = "decimal")]
    pub color: u64,
    pub layer: u32,
}

impl CasPart {
    pub fn key(&self) -> CasPartKey {
        CasPartKey {
            part_key: self.part_key,
            body_type: self.body_type,
            layer: self.layer,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasAppearanceCoverage {
    /// Exact native equipped rows were observed for this selected outfit.
    pub outfit_parts_complete: bool,
    /// Digests of retained opaque observations, scoped by native source field.
    pub observed_lanes: BTreeMap<String, Digest32>,
    pub missing: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasProducer {
    pub pid: u32,
    #[serde(with = "decimal")]
    pub started_filetime: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasObservation {
    pub protocol: u32,
    pub session_nonce: [u8; 16],
    pub sequence: u64,
    pub state: CasObservationState,
    pub target: Option<CasTarget>,
    pub parts: Vec<CasPart>,
    #[serde(default)]
    pub coverage: CasAppearanceCoverage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<CasProducer>,
}

impl CasObservation {
    pub fn validate(&self) -> Result<()> {
        if self.protocol != PROTOCOL || self.session_nonce == [0; 16] || self.sequence == 0 {
            return Err(invalid(
                "CAS observation protocol, pairing or sequence is invalid",
            ));
        }
        if self
            .producer
            .is_some_and(|producer| producer.pid == 0 || producer.started_filetime == 0)
        {
            return Err(invalid("CAS producer has no exact process lifetime"));
        }
        if self.parts.len() > 256
            || self.coverage.observed_lanes.len() > 64
            || self.coverage.missing.len() > 64
            || self
                .coverage
                .observed_lanes
                .keys()
                .chain(&self.coverage.missing)
                .any(|field| field.is_empty() || field.len() > 128)
        {
            return Err(LinkError::Budget("CAS observation extent".into()));
        }
        if self.state == CasObservationState::Active {
            self.target
                .as_ref()
                .ok_or_else(|| invalid("Active CAS observation has no owner"))?
                .validate()?;
            if self.parts.iter().any(|row| row.part_key == 0)
                || (!self.coverage.outfit_parts_complete && !self.parts.is_empty())
            {
                return Err(invalid(
                    "CAS observation supplies missing or unverified equipped rows",
                ));
            }
        } else if self.target.is_some()
            || !self.parts.is_empty()
            || self.coverage != Default::default()
        {
            return Err(invalid(
                "Inactive CAS observation retains the previous appearance",
            ));
        }
        Ok(())
    }

    /// This binds only the reported scope and explicitly does not imply whole-Sim coverage.
    pub fn revision(&self) -> Result<Digest32> {
        self.validate()?;
        if let Some(producer) = self.producer {
            digest(&(
                self.protocol,
                self.session_nonce,
                self.state,
                &self.target,
                &self.parts,
                &self.coverage,
                producer,
            ))
        } else {
            digest(&(
                self.protocol,
                self.session_nonce,
                self.state,
                &self.target,
                &self.parts,
                &self.coverage,
            ))
        }
    }

    pub fn bind_draft(
        &self,
        expected: &CasTarget,
        origin: CasDraftOrigin,
        source_revision: Digest32,
    ) -> Result<CasDraftBinding> {
        self.validate()?;
        let target = self
            .target
            .clone()
            .ok_or_else(|| LinkError::Unsupported("No active in-game CAS owner".into()))?;
        if source_revision == [0; 32] {
            return Err(invalid("An exact source draft revision is required"));
        }
        if &target != expected {
            return Err(LinkError::Stale(
                "The draft binding differs from the selected CAS target".into(),
            ));
        }
        Ok(CasDraftBinding {
            session_nonce: self.session_nonce,
            sequence: self.sequence,
            target,
            origin,
            source_revision,
            baseline_revision: self.revision()?,
        })
    }

    pub fn prepare_color(
        &self,
        binding: CasDraftBinding,
        part: CasPartKey,
        before: u64,
        after: u64,
    ) -> Result<CasColorReview> {
        self.check_binding(&binding)?;
        let expected_revision = self.color_postimage(part, before, after)?;
        let mut review = CasColorReview {
            operation_id: new_nonce()?,
            binding,
            part,
            before,
            after,
            expected_revision,
            review_sha256: [0; 32],
        };
        review.review_sha256 = review.digest()?;
        Ok(review)
    }

    fn check_binding(&self, binding: &CasDraftBinding) -> Result<()> {
        if self.state != CasObservationState::Active
            || self.session_nonce != binding.session_nonce
            || self.sequence != binding.sequence
            || self.target.as_ref() != Some(&binding.target)
            || self.revision()? != binding.baseline_revision
            || binding.source_revision == [0; 32]
        {
            return Err(LinkError::Stale(
                "CAS selection, form, outfit or appearance changed since review".into(),
            ));
        }
        Ok(())
    }

    fn color_postimage(&self, key: CasPartKey, before: u64, after: u64) -> Result<Digest32> {
        if !self.coverage.outfit_parts_complete || before == after {
            return Err(invalid("An exact existing packed-color change is required"));
        }
        let mut expected = self.clone();
        let mut rows = expected.parts.iter_mut().filter(|part| part.key() == key);
        let part = rows.next().ok_or_else(|| {
            LinkError::Stale("Draft part is absent from the selected CAS outfit".into())
        })?;
        if rows.next().is_some() || part.color != before {
            return Err(LinkError::Stale(
                "CAS part is ambiguous or its original packed color changed".into(),
            ));
        }
        part.color = after;
        expected.revision()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CasDraftOrigin {
    Tray,
    Save,
    Live,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasDraftBinding {
    pub session_nonce: [u8; 16],
    pub sequence: u64,
    pub baseline_revision: Digest32,
    pub target: CasTarget,
    pub origin: CasDraftOrigin,
    pub source_revision: Digest32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasColorReview {
    pub operation_id: OperationId,
    pub binding: CasDraftBinding,
    pub part: CasPartKey,
    #[serde(with = "decimal")]
    pub before: u64,
    #[serde(with = "decimal")]
    pub after: u64,
    pub expected_revision: Digest32,
    pub review_sha256: Digest32,
}

impl CasColorReview {
    fn digest(&self) -> Result<Digest32> {
        digest(&(
            "External CAS packed color review v1",
            self.operation_id,
            &self.binding,
            self.part,
            self.before.to_string(),
            self.after.to_string(),
            self.expected_revision,
        ))
    }

    pub fn validate_for(
        &self,
        observation: &CasObservation,
        confirmed_review: Digest32,
    ) -> Result<()> {
        if self.operation_id == [0; 16]
            || self.review_sha256 != confirmed_review
            || self.review_sha256 != self.digest()?
        {
            return Err(invalid(
                "Exact packed-color review confirmation is required",
            ));
        }
        observation.check_binding(&self.binding)?;
        if observation.color_postimage(self.part, self.before, self.after)?
            != self.expected_revision
        {
            return Err(invalid("The reviewed CAS postimage changed"));
        }
        Ok(())
    }
}

pub struct ProfileCasClient {
    directory: PathBuf,
    session_nonce: [u8; 16],
}

impl ProfileCasClient {
    /// Creates an invitation for the active Apex CAS owner in this explicit local profile.
    pub fn invite(profile: &Path) -> Result<[u8; 16]> {
        let root = profile_path(profile)?.join(PROFILE_CAS_FOLDER);
        check_parents(&root)?;
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        check_metadata(&fs::symlink_metadata(&root)?, true)?;
        let session_nonce = new_nonce()?;
        let session_name = to_hex(&session_nonce);
        fs::create_dir(root.join(&session_name))?;
        let staged = root.join(format!("{session_name}.part"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        let written = file
            .write_all(session_name.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written.and_then(|()| fs::rename(&staged, root.join("pairing"))) {
            let _ = fs::remove_file(staged);
            return Err(error.into());
        }
        Ok(session_nonce)
    }

    pub fn open(profile: &Path, session_nonce: [u8; 16]) -> Result<Self> {
        if session_nonce == [0; 16] {
            return Err(invalid("An explicit CAS session nonce is required"));
        }
        let directory = profile_path(profile)?
            .join(PROFILE_CAS_FOLDER)
            .join(to_hex(&session_nonce));
        check_parents(&directory)?;
        check_metadata(&fs::symlink_metadata(&directory)?, true)?;
        Ok(Self {
            directory,
            session_nonce,
        })
    }

    pub fn observe(&self) -> Result<CasObservation> {
        let observation = self.read_observation()?;
        observation
            .live_producer()
            .map(watch::ProducerSignal::open)
            .transpose()?;
        Ok(observation)
    }

    fn read_observation(&self) -> Result<CasObservation> {
        let observation: CasObservation = serde_json::from_slice(&bounded_read(
            &self.directory.join(OBSERVATION_FILE),
            MAX_OBSERVATION_BYTES,
        )?)?;
        observation.validate()?;
        if observation.session_nonce != self.session_nonce {
            return Err(LinkError::Stale(
                "Native CAS observation belongs to another pairing".into(),
            ));
        }
        if observation.state != CasObservationState::Closed {
            self.ensure_pairing()?;
        }
        Ok(observation)
    }

    fn pairing_root(&self) -> &Path {
        self.directory
            .parent()
            .expect("CAS pair has a profile exchange root")
    }

    fn ensure_pairing(&self) -> Result<()> {
        let advertised = bounded_read(&self.pairing_root().join("pairing"), 32)?;
        if advertised != to_hex(&self.session_nonce).as_bytes() {
            return Err(LinkError::Stale(
                "The local native CAS pairing changed".into(),
            ));
        }
        Ok(())
    }

    pub fn watch(&self) -> Result<CasObservationStream<'_>> {
        let pairing = watch::DirectoryNotice::open(self.pairing_root())?;
        let watch = watch::DirectoryNotice::open(&self.directory)?;
        let current = match self.read_observation() {
            Ok(observation) => Some(observation),
            Err(LinkError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                self.ensure_pairing()?;
                None
            }
            Err(error) => return Err(error),
        };
        let producer = current
            .as_ref()
            .and_then(CasObservation::live_producer)
            .map(watch::ProducerSignal::open)
            .transpose()?;
        Ok(CasObservationStream {
            client: self,
            watch,
            pairing,
            current,
            producer,
            revoked: false,
        })
    }

    pub fn apply_color(&self, review: &CasColorReview, confirmed_review: Digest32) -> Result<()> {
        review.validate_for(&self.observe()?, confirmed_review)?;
        Err(LinkError::Unsupported("This CAS publisher supplies observations. Packed-color Apply requires a qualified atomic game owner.".into()))
    }
}

pub struct CasObservationStream<'a> {
    client: &'a ProfileCasClient,
    watch: watch::DirectoryNotice,
    pairing: watch::DirectoryNotice,
    current: Option<CasObservation>,
    producer: Option<watch::ProducerSignal>,
    revoked: bool,
}

impl CasObservation {
    fn live_producer(&self) -> Option<CasProducer> {
        if self.state == CasObservationState::Closed {
            None
        } else {
            self.producer
        }
    }
}

impl CasObservationStream<'_> {
    pub fn current(&self) -> Option<&CasObservation> {
        self.current.as_ref()
    }

    fn revoke<T>(&mut self, error: LinkError) -> Result<T> {
        self.current = None;
        self.producer = None;
        self.revoked = true;
        Err(error)
    }

    /// Blocks the caller. A desktop UI should wait on a worker.
    pub fn wait_next(&mut self, timeout: Duration) -> Result<Option<&CasObservation>> {
        if self.revoked {
            return Err(LinkError::Stale(
                "The CAS observation watch was revoked".into(),
            ));
        }
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.state == CasObservationState::Closed)
        {
            return Ok(None);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| invalid("CAS watch timeout exceeds bounds"))?;
        loop {
            match self.watch.wait(
                deadline.saturating_duration_since(Instant::now()),
                &self.pairing,
                self.producer.as_ref(),
            ) {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => return self.revoke(error),
            }
            let next = match self.client.read_observation() {
                Ok(observation) => observation,
                Err(LinkError::Io(error))
                    if self.current.is_none() && error.kind() == std::io::ErrorKind::NotFound =>
                {
                    if let Err(error) = self.client.ensure_pairing() {
                        return self.revoke(error);
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    continue;
                }
                Err(error) => return self.revoke(error),
            };
            if let Some(previous) = &self.current {
                if next.producer != previous.producer {
                    return self.revoke(LinkError::Stale(
                        "CAS publisher process changed within one pairing".into(),
                    ));
                }
                if next.sequence < previous.sequence
                    || (next.sequence == previous.sequence && next != *previous)
                {
                    return self.revoke(LinkError::Replay);
                }
            }
            if self
                .current
                .as_ref()
                .is_none_or(|previous| next.sequence > previous.sequence)
            {
                if next.live_producer().is_some() && self.producer.is_none() {
                    match next
                        .live_producer()
                        .map(watch::ProducerSignal::open)
                        .transpose()
                    {
                        Ok(producer) => self.producer = producer,
                        Err(error) => return self.revoke(error),
                    }
                }
                self.current = Some(next);
                return Ok(self.current());
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(None)
    }
}

fn profile_path(profile: &Path) -> Result<PathBuf> {
    let profile = std::path::absolute(profile)?;
    #[cfg(windows)]
    if !matches!(profile.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(invalid("CAS observations require a local drive profile"));
    }
    Ok(profile)
}

fn digest(value: &impl Serialize) -> Result<Digest32> {
    Ok(Sha256::digest(serde_json::to_vec(value)?).into())
}

fn invalid(reason: &str) -> LinkError {
    LinkError::Invalid(reason.into())
}

mod decimal {
    use super::*;
    pub fn serialize<S: Serializer>(
        value: &u64,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        let value = text.parse::<u64>().map_err(D::Error::custom)?;
        if value.to_string() != text {
            return Err(D::Error::custom(
                "Expected canonical unsigned decimal string",
            ));
        }
        Ok(value)
    }
}

mod instance {
    use super::*;
    pub fn serialize<S: Serializer>(
        value: &u64,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("0x{value:016x}"))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        let as_hex = text
            .strip_prefix("0x")
            .ok_or_else(|| D::Error::custom("CAS part key lacks 0x prefix"))?;
        if as_hex.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Err(D::Error::custom(
                "CAS part key must use canonical lowercase",
            ));
        }
        Ok(u64::from_be_bytes(
            parse_hex::<8>(as_hex).map_err(D::Error::custom)?,
        ))
    }
}
