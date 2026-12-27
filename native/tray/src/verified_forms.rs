//! Read-only receiver for Apex's sealed, detached appearance bundles.
//!
//! These records never become SimData, ProjectDraft revisions or Live grants.
//! A caller-supplied export digest binds the receipt, and an independently
//! opened native save binds the exact file, its slot and the selected member.
#[path = "verified_forms_draft.rs"]
pub mod draft;
use crate::{
    appearance::parse_outfit_list,
    fields, invalid,
    saves::{SaveDocument, SaveId},
    sha256, unique, OutfitAppearance, Result, TrayError,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{de, Deserialize, Deserializer};
use serde_json::{value::RawValue, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::Read,
    path::Path,
};

pub const SCHEMA: &str = "apex-verified-forms/1";
pub const FORM_FLAGS: [u32; 7] = [1, 2, 4, 8, 16, 32, 64];
const MAX_EXPORT: u64 = 32 * 1024 * 1024;
const MAX_NATIVE: usize = 8 * 1024 * 1024;
const APPEARANCE_FIELDS: &[&str] = &[
    "__outfits__",
    "custom_texture",
    "facial_attributes",
    "genetic_data",
    "parts_custom_tattoos",
    "pelt_layers",
    "physique",
    "skin_tone",
    "skin_tone_val_shift",
    "voice_actor",
    "voice_effect",
    "voice_pitch",
];
const SERIALIZATION: &str = "canonical ASCII JSON, sorted keys, separators comma/colon, finite numbers, no trailing newline";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    pub sim_id: SaveId,
    pub household_id: SaveId,
    /// The seal's GUID, independently checked against the native save when bound.
    pub save_guid: SaveId,
    pub slot_id: u32,
    pub save_sha256: String,
    pub save_resource_sha256: Option<String>,
    pub disk_sim_record_sha256: Option<String>,
    pub native_selected_household_is_active: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativePresence {
    /// This exact kind occurs in the save's stored native occult tracker.
    Stored { occurrences: usize },
    /// The native tracker identifies this as the primary SimData appearance.
    Primary,
    /// Only the seal supplied this appearance for inspection.
    SealedOnly,
}

#[derive(Clone, Debug)]
pub struct VerifiedForm {
    pub flag: u32,
    pub native_presence: NativePresence,
    pub appearance_sha256: String,
    pub raw_payload_sha256: String,
    pub field_sha256: BTreeMap<String, String>,
    pub outfits: Vec<OutfitAppearance>,
    pub wrapper_current_kind: u32,
    pub wrapper_available_mask: u64,
    native_saved_wrapper_present: bool,
    raw_outfits: Vec<u8>,
    raw_genetics: Vec<u8>,
    typed_payload: Box<RawValue>,
}

impl VerifiedForm {
    pub fn raw_outfits(&self) -> &[u8] {
        &self.raw_outfits
    }

    pub fn raw_genetics(&self) -> &[u8] {
        &self.raw_genetics
    }

    /// The verified detached typed appearance, with the original JSON spelling.
    pub fn typed_payload(&self) -> &str {
        self.typed_payload.get()
    }
}

#[derive(Clone, Debug)]
pub struct VerifiedForms {
    identity: SourceIdentity,
    export_sha256: String,
    seal_sha256: String,
    active_form: u32,
    forms: Vec<VerifiedForm>,
}

impl VerifiedForms {
    /// The active canonical kind at capture, independent of current Runtime state.
    pub fn active_form(&self) -> u32 {
        self.active_form
    }
    pub fn identity(&self) -> &SourceIdentity {
        &self.identity
    }

    pub fn export_sha256(&self) -> &str {
        &self.export_sha256
    }

    pub fn seal_sha256(&self) -> &str {
        &self.seal_sha256
    }

    pub fn forms(&self) -> &[VerifiedForm] {
        &self.forms
    }
}

/// The digest-checked export before a trusted save has been associated. Only
/// the requested identity is exposed at this stage.
pub struct PinnedFormsExport {
    source: SourceIdentity,
    export_sha256: String,
    seal_sha256: String,
    active_form: u32,
    disk_stored_form_flags: Vec<u32>,
    forms: Vec<VerifiedForm>,
}

impl PinnedFormsExport {
    pub fn open(path: &Path, expected_sha256: &str) -> Result<Self> {
        for item in path.ancestors().filter(|item| !item.as_os_str().is_empty()) {
            let metadata = fs::symlink_metadata(item)?;
            if metadata.file_type().is_symlink() || is_reparse(&metadata) {
                return Err(invalid(
                    "Verified forms require a local, non-redirected export",
                ));
            }
        }
        let file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_EXPORT {
            return Err(invalid(
                "Verified forms export is not a bounded regular file",
            ));
        }
        let mut raw = Vec::new();
        file.take(MAX_EXPORT + 1).read_to_end(&mut raw)?;
        Self::parse(&raw, expected_sha256)
    }

    pub fn parse(raw: &[u8], expected_sha256: &str) -> Result<Self> {
        if raw.len() as u64 > MAX_EXPORT
            || !digest(expected_sha256)
            || sha256(raw) != expected_sha256
        {
            return Err(invalid(
                "Verified forms export SHA-256 does not match the trusted digest",
            ));
        }
        let export: WireExport = from_json(raw)?;
        if export.schema != SCHEMA || export.serialization != SERIALIZATION {
            return Err(invalid("Unsupported verified forms export schema"));
        }
        let active_form = flag(&export.active_canonical_form)?;
        if export.form_count != FORM_FLAGS.len()
            || export.restore_authority
            || export.edit_authority
            || export.active_override_authority
            || export.native_simdata_synthesized
            || export.current_runtime_verified
            || !digest(&export.revision)
            || !FORM_FLAGS.contains(&active_form)
        {
            return Err(invalid(
                "Verified forms must be a complete, read-only offline export",
            ));
        }
        let mut raw_fields: UniqueMap<Box<RawValue>> = from_json(raw)?;
        raw_fields.0.remove("revision");
        let revision_text = canonical_object(&raw_fields.0)?;
        if sha256(revision_text.as_bytes()) != export.revision {
            return Err(invalid(
                "Verified forms internal revision differs from its digest",
            ));
        }
        let (source, seal_sha256, disk_stored_form_flags) = export.source_proof.identity()?;
        let mut forms = export.forms.0;
        if forms.len() != FORM_FLAGS.len() {
            return Err(invalid(
                "A verified forms export must describe exactly seven native kinds",
            ));
        }
        let forms = FORM_FLAGS
            .into_iter()
            .map(|flag| {
                let row = forms
                    .remove(&flag.to_string())
                    .ok_or_else(|| invalid(format!("Missing verified native form flag {flag}")))?;
                if row.native_saved_wrapper_present != disk_stored_form_flags.contains(&flag) {
                    return Err(invalid(
                        "Per-form native save presence contradicts the seal's inventory",
                    ));
                }
                row.verify(flag)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            source,
            export_sha256: expected_sha256.to_owned(),
            seal_sha256,
            active_form,
            disk_stored_form_flags,
            forms,
        })
    }

    pub fn identity(&self) -> &SourceIdentity {
        &self.source
    }

    pub fn bind(mut self, save: &SaveDocument, selected_sim: SaveId) -> Result<VerifiedForms> {
        let metadata = save.summary();
        let source = &self.source;
        let slot = metadata.slot.as_ref().and_then(|slot| slot.id);
        if metadata.revision != source.save_sha256
            || slot != Some(SaveId(u64::from(source.slot_id)))
            || selected_sim != source.sim_id
        {
            return Err(TrayError::Conflict(
                "Verified forms were sealed for a different save revision, slot, or Sim".into(),
            ));
        }
        if save.native_guid()? != source.save_guid {
            return Err(TrayError::Conflict(
                "The sealed GUID differs from the exact native save GUID".into(),
            ));
        }
        let sim = metadata.sims.iter().find(|row| row.id == selected_sim);
        let household = metadata
            .households
            .iter()
            .find(|row| row.id == source.household_id);
        if sim.and_then(|row| row.household_id) != Some(source.household_id)
            || !household.is_some_and(|row| {
                row.sim_ids.iter().filter(|&&id| id == selected_sim).count() == 1
            })
        {
            return Err(TrayError::Conflict(
                "Verified forms household membership does not match the exact native save".into(),
            ));
        }
        if source
            .save_resource_sha256
            .as_ref()
            .is_some_and(|pin| pin != &metadata.save_data_revision)
            || source
                .disk_sim_record_sha256
                .as_ref()
                .is_some_and(|pin| sim.is_none_or(|record| pin != &record.revision))
            || source
                .native_selected_household_is_active
                .is_some_and(|active| {
                    active
                        != (metadata
                            .slot
                            .as_ref()
                            .and_then(|slot| slot.active_household_id)
                            == Some(source.household_id))
                })
        {
            return Err(TrayError::Conflict(
                "The seal's native save-resource identity differs".into(),
            ));
        }
        let native = save.appearance(selected_sim)?;
        let mut disk_flags = native
            .occult_forms
            .iter()
            .map(|form| {
                form.occult_type
                    .ok_or_else(|| invalid("Missing native occult kind in the matching save"))
            })
            .collect::<Result<Vec<_>>>()?;
        disk_flags.sort_unstable();
        if disk_flags != self.disk_stored_form_flags {
            return Err(TrayError::Conflict(
                "The sealed and directly parsed native form inventories disagree".into(),
            ));
        }
        for form in &mut self.forms {
            let occurrences = native
                .occult_forms
                .iter()
                .filter(|view| view.occult_type == Some(form.flag))
                .count();
            if form.native_saved_wrapper_present != (occurrences != 0) {
                return Err(TrayError::Conflict(
                    "The sealed native wrapper occurrence changed".into(),
                ));
            }
            form.native_presence = if occurrences != 0 {
                NativePresence::Stored { occurrences }
            } else if native.current_occult_types == Some(form.flag) {
                NativePresence::Primary
            } else {
                NativePresence::SealedOnly
            };
        }
        Ok(VerifiedForms {
            identity: self.source,
            export_sha256: self.export_sha256,
            seal_sha256: self.seal_sha256,
            active_form: self.active_form,
            forms: self.forms,
        })
    }
}

#[cfg(windows)]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse(_: &fs::Metadata) -> bool {
    false
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn decimal(value: &str) -> Result<SaveId> {
    value
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0 && id.to_string() == value)
        .map(SaveId)
        .ok_or_else(|| invalid("Invalid canonical native identity in verified forms"))
}

fn flag(value: &str) -> Result<u32> {
    u32::try_from(decimal(value)?.0).map_err(|_| invalid("Native form flag exceeds its range"))
}

fn canonical_object(values: &BTreeMap<String, Box<RawValue>>) -> Result<String> {
    let mut canonical = String::from("{");
    for (i, (key, value)) in values.iter().enumerate() {
        if i != 0 {
            canonical.push(',');
        }
        canonical.push_str(
            &serde_json::to_string(key).map_err(|_| invalid("Invalid verified forms key"))?,
        );
        canonical.push(':');
        canonical.push_str(value.get());
    }
    canonical.push('}');
    Ok(canonical)
}

fn from_json<T: de::DeserializeOwned>(raw: &[u8]) -> Result<T> {
    serde_json::from_slice(raw).map_err(|error| {
        invalid(format!(
            "Invalid verified forms JSON at line {}, column {}",
            error.line(),
            error.column(),
        ))
    })
}

struct UniqueMap<T>(BTreeMap<String, T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for UniqueMap<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Visitor<T> {
            type Value = UniqueMap<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with distinct keys")
            }
            fn visit_map<M: de::MapAccess<'de>>(
                self,
                mut access: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                let mut rows = BTreeMap::new();
                while let Some((key, value)) = access.next_entry()? {
                    if rows.insert(key, value).is_some() || rows.len() > 1024 {
                        return Err(de::Error::custom("duplicate or excessive verified fields"));
                    }
                }
                Ok(UniqueMap(rows))
            }
        }
        deserializer.deserialize_map(Visitor(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireExport {
    schema: String,
    source_proof: WireSource,
    forms: UniqueMap<WireForm>,
    form_count: usize,
    active_canonical_form: String,
    restore_authority: bool,
    edit_authority: bool,
    active_override_authority: bool,
    native_simdata_synthesized: bool,
    current_runtime_verified: bool,
    serialization: String,
    #[serde(rename = "known_omissions")]
    _known_omissions: Vec<String>,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireSource {
    sim_id: String,
    household_id: String,
    save_guid: String,
    slot_id: u32,
    save_sha256: String,
    save_guid_source: String,
    native_save_guid_verified: bool,
    save_resource_sha256: Option<String>,
    disk_sim_record_sha256: Option<String>,
    native_selected_household_is_active: Option<bool>,
    marker_bound: bool,
    seal_digest_verified: bool,
    seal_sha256: String,
    bank_record_sha256: String,
    contract_sha256: String,
    input_sha256: UniqueMap<String>,
    disk_stored_form_flags: Vec<String>,
    disk_missing_canonical_flags: Vec<String>,
    native_parser_sha256: String,
}

impl WireSource {
    fn identity(self) -> Result<(SourceIdentity, String, Vec<u32>)> {
        let stored = self
            .disk_stored_form_flags
            .iter()
            .map(|value| flag(value))
            .collect::<Result<Vec<_>>>()?;
        let missing = self
            .disk_missing_canonical_flags
            .iter()
            .map(|value| flag(value))
            .collect::<Result<Vec<_>>>()?;
        let proof_label_matches = matches!(
            (
                self.save_guid_source.as_str(),
                self.native_save_guid_verified
            ),
            ("sealed_target", false) | ("native_dbpf_and_sealed_target", true)
        );
        let extended_proof_matches = if self.native_save_guid_verified {
            self.save_resource_sha256.as_deref().is_some_and(digest)
                && self.disk_sim_record_sha256.as_deref().is_some_and(digest)
                && self.native_selected_household_is_active.is_some()
        } else {
            self.save_resource_sha256.is_none()
                && self.disk_sim_record_sha256.is_none()
                && self.native_selected_household_is_active.is_none()
        };
        if !proof_label_matches
            || !extended_proof_matches
            || !self.marker_bound
            || !self.seal_digest_verified
            || !digest(&self.save_sha256)
            || !digest(&self.seal_sha256)
            || !digest(&self.bank_record_sha256)
            || !digest(&self.contract_sha256)
            || !digest(&self.native_parser_sha256)
            || !self.input_sha256.0.keys().map(String::as_str).eq([
                "bank",
                "marker",
                "owner_capture",
                "owners",
                "seals",
                "slot",
            ])
            || self.input_sha256.0.values().any(|value| !digest(value))
            || self.input_sha256.0["slot"] != self.save_sha256
            || !stored.windows(2).all(|pair| pair[0] <= pair[1])
            || !FORM_FLAGS
                .into_iter()
                .filter(|flag| !stored.contains(flag))
                .eq(missing)
        {
            return Err(invalid("Verified forms source proof is malformed"));
        }
        Ok((
            SourceIdentity {
                sim_id: decimal(&self.sim_id)?,
                household_id: decimal(&self.household_id)?,
                save_guid: decimal(&self.save_guid)?,
                slot_id: self.slot_id,
                save_sha256: self.save_sha256,
                save_resource_sha256: self.save_resource_sha256,
                disk_sim_record_sha256: self.disk_sim_record_sha256,
                native_selected_household_is_active: self.native_selected_household_is_active,
            },
            self.seal_sha256,
            stored,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireForm {
    name: String,
    typed_payload: Box<RawValue>,
    appearance_sha256: String,
    raw_payload_sha256: String,
    field_sha256: UniqueMap<String>,
    raw_typed_sha256: UniqueMap<String>,
    raw_outfits: NativeBytes,
    raw_genetics: NativeBytes,
    wrapper_flags: WrapperContext,
    native_saved_wrapper_present: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrapperContext {
    fields: UniqueMap<Box<RawValue>>,
    field_sha256: UniqueMap<String>,
    ending_boundary_rechecked: bool,
    ending_context_equal: bool,
    #[serde(rename = "scope")]
    _scope: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrapperQuery {
    query: String,
    value: Option<String>,
    values: Option<Vec<String>>,
}

impl WrapperContext {
    fn verify(&self, flag: u32) -> Result<u64> {
        let names = [
            "age",
            "base_trait_ids",
            "current_occult_types",
            "flags",
            "gender",
            "occult_types",
            "species",
        ];
        if !self.ending_boundary_rechecked
            || !self.ending_context_equal
            || !self.fields.0.keys().map(String::as_str).eq(names)
            || !self.fields.0.keys().eq(self.field_sha256.0.keys())
        {
            return Err(invalid("Native wrapper metadata is incomplete or unstable"));
        }
        let decimal_value = |value: &str| {
            value
                .parse::<u64>()
                .ok()
                .filter(|id| id.to_string() == value)
        };
        let mut mask = 0;
        for (name, value) in &self.fields.0 {
            if sha256(format!("[{}]", value.get()).as_bytes()) != self.field_sha256.0[name] {
                return Err(invalid("Native wrapper metadata digest mismatch"));
            }
            let value: WrapperQuery = from_json(value.get().as_bytes())?;
            if value.query != "returned-value" {
                return Err(invalid("Native wrapper field was not observed"));
            }
            if name == "base_trait_ids" {
                if value.value.is_some()
                    || !value.values.is_some_and(|values| {
                        values.len() <= 1024 && values.iter().all(|id| decimal_value(id).is_some())
                    })
                {
                    return Err(invalid("Invalid observed trait ID list"));
                }
                continue;
            }
            let number = value
                .value
                .as_deref()
                .filter(|_| value.values.is_none())
                .and_then(decimal_value)
                .ok_or_else(|| invalid("Invalid observed native wrapper scalar"))?;
            if name == "current_occult_types" && number != u64::from(flag) {
                return Err(invalid("Observed form flag differs from the exported kind"));
            }
            if name == "occult_types" {
                mask = number;
            }
        }
        Ok(mask)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeBytes {
    base64: String,
    sha256: String,
    bytes: usize,
    kind: String,
}

impl NativeBytes {
    fn verify(self, field: &TypedField) -> Result<Vec<u8>> {
        if self.bytes > MAX_NATIVE
            || !digest(&self.sha256)
            || !matches!(field.kind.as_str(), "bytes" | "protobuf")
            || self.kind != field.kind
            || field.value.as_str() != Some(&self.base64)
        {
            return Err(invalid(
                "Detached native bytes disagree with the typed appearance",
            ));
        }
        let bytes = STANDARD
            .decode(&self.base64)
            .map_err(|_| invalid("Invalid base64 in detached native appearance"))?;
        if bytes.len() != self.bytes || sha256(&bytes) != self.sha256 {
            return Err(invalid(
                "Detached native appearance bytes failed their integrity check",
            ));
        }
        Ok(bytes)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypedField {
    kind: String,
    value: Value,
}

impl WireForm {
    fn verify(self, flag: u32) -> Result<VerifiedForm> {
        let name_index = FORM_FLAGS
            .iter()
            .position(|&candidate| candidate == flag)
            .ok_or_else(|| invalid("Unknown verified form kind"))?;
        if self.name
            != [
                "Human",
                "Alien",
                "Vampire",
                "Mermaid",
                "Spellcaster",
                "Werewolf",
                "Fairy",
            ][name_index]
        {
            return Err(invalid(
                "Verified form name differs from the exported native kind",
            ));
        }
        let wrapper_available_mask = self.wrapper_flags.verify(flag)?;
        if sha256(self.typed_payload.get().as_bytes()) != self.raw_payload_sha256 {
            return Err(invalid(
                "Exact typed appearance payload digest disagrees with the export",
            ));
        }
        let typed: UniqueMap<Box<RawValue>> = from_json(self.typed_payload.get().as_bytes())?;
        let normalized_hashes = self.field_sha256.0;
        let raw_hashes = self.raw_typed_sha256.0;
        if typed.0.len() != APPEARANCE_FIELDS.len()
            || !typed
                .0
                .keys()
                .map(String::as_str)
                .eq(APPEARANCE_FIELDS.iter().copied())
            || !typed.0.keys().eq(normalized_hashes.keys())
            || !typed.0.keys().eq(raw_hashes.keys())
            || normalized_hashes.values().any(|value| !digest(value))
        {
            return Err(invalid(
                "Verified form is missing a native appearance field or digest",
            ));
        }
        let encoded_hashes = serde_json::to_vec(&normalized_hashes)
            .map_err(|_| invalid("Verified form field digest encoding failed"))?;
        if sha256(&encoded_hashes) != self.appearance_sha256 {
            return Err(invalid(
                "Normalized appearance digest disagrees with its field digests",
            ));
        }
        for (key, payload) in &typed.0 {
            let raw_digest = sha256(payload.get().as_bytes());
            if raw_hashes[key] != raw_digest
                || !matches!(key.as_str(), "__outfits__" | "genetic_data")
                    && normalized_hashes[key] != raw_digest
            {
                return Err(invalid(
                    "Typed appearance field differs from its recorded digest",
                ));
            }
        }
        let outfit_field = from_json(typed.0["__outfits__"].get().as_bytes())?;
        let genetic_field = from_json(typed.0["genetic_data"].get().as_bytes())?;
        let raw_outfits = self.raw_outfits.verify(&outfit_field)?;
        let raw_genetics = self.raw_genetics.verify(&genetic_field)?;
        if outfit_field.kind != "protobuf"
            || raw_outfits.is_empty()
            || normalized_hashes["__outfits__"]
                != normalized_hash(&outfit_field.kind, &normalize_outfits(&raw_outfits)?)
            || normalized_hashes["genetic_data"]
                != normalized_hash(&genetic_field.kind, &normalize_genetics(&raw_genetics))
        {
            return Err(invalid(
                "Native outfit or genetics normalization differs from the seal",
            ));
        }
        let mut outfits = parse_outfit_list(&raw_outfits)?;
        let mut occurrences = BTreeMap::<_, usize>::new();
        for outfit in &mut outfits {
            let occurrence = occurrences.entry(outfit.category).or_default();
            outfit.category_index = *occurrence;
            *occurrence += 1;
        }
        Ok(VerifiedForm {
            flag,
            native_presence: NativePresence::SealedOnly,
            appearance_sha256: self.appearance_sha256,
            raw_payload_sha256: self.raw_payload_sha256,
            field_sha256: normalized_hashes,
            outfits,
            wrapper_current_kind: flag,
            wrapper_available_mask,
            native_saved_wrapper_present: self.native_saved_wrapper_present,
            raw_outfits,
            raw_genetics,
            typed_payload: self.typed_payload,
        })
    }
}

fn normalized_hash(kind: &str, raw: &[u8]) -> String {
    sha256(format!(r#"{{"kind":"{kind}","value":"{}"}}"#, STANDARD.encode(raw)).as_bytes())
}

fn normalize_outfits(raw: &[u8]) -> Result<Vec<u8>> {
    let fields = fields(raw)?;
    let mut outfits = Vec::new();
    for field in fields.iter().filter(|field| field.number == 1) {
        let nested = crate::fields(field.bytes()?)?;
        let mut category = 0;
        for field in nested.iter().filter(|field| field.number == 2) {
            category = field
                .integer
                .filter(|&value| field.wire == 0 && value <= u32::MAX as u64)
                .ok_or_else(|| {
                    invalid("Unsupported native outfit category during normalization")
                })?;
        }
        outfits.push((category, field.raw));
    }
    if outfits.len() > 1024 {
        return Err(invalid(
            "The sealed appearance contains too many native outfits",
        ));
    }
    outfits.sort_by_key(|(category, _)| *category);
    let mut sorted = outfits.into_iter().map(|(_, bytes)| bytes);
    Ok(fields
        .iter()
        .flat_map(|field| {
            if field.number == 1 {
                sorted.next().unwrap_or(field.raw)
            } else {
                field.raw
            }
        })
        .copied()
        .collect())
}

fn normalize_genetics(raw: &[u8]) -> Vec<u8> {
    fn field_set(raw: &[u8]) -> Option<Vec<crate::Field<'_>>> {
        fields(raw).ok().filter(|rows| rows.len() <= 4096)
    }
    fn parts(raw: &[u8]) -> Option<Vec<crate::Field<'_>>> {
        let rows = field_set(raw)?;
        let mut count = 0;
        for row in rows.iter().filter(|row| row.number == 1) {
            count += 1;
            if count > 1024 {
                return None;
            }
            let nested = field_set(row.bytes().ok()?)?;
            let id = unique(&nested, 1).ok()??;
            let body = unique(&nested, 2).ok()??;
            if id.wire != 0 || id.integer? == 0 || body.wire != 0 || body.integer? > u32::MAX as u64
            {
                return None;
            }
        }
        Some(rows)
    }
    fn normalized(raw: &[u8]) -> Option<Vec<u8>> {
        let rows = field_set(raw)?;
        let supported = [2, 2, 5, 0, 2, 2];
        let mut known = BTreeMap::new();
        for field in rows.iter().filter(|field| (1..=6).contains(&field.number)) {
            if field.wire != supported[field.number as usize - 1]
                || known.insert(field.number, field).is_some()
            {
                return None;
            }
        }
        let current = parts(known.get(&5)?.bytes().ok()?)?;
        let preferred = parts(known.get(&6)?.bytes().ok()?)?;
        let growth = preferred
            .iter()
            .filter(|field| field.number == 1)
            .map(|field| field.value)
            .collect::<BTreeSet<_>>();
        let retained = current
            .iter()
            .filter(|field| field.number != 1 || !growth.contains(field.value))
            .flat_map(|field| field.raw)
            .copied()
            .collect::<Vec<_>>();
        let mut owned = vec![42];
        let mut length = retained.len();
        while length >= 128 {
            owned.push(length as u8 | 128);
            length >>= 7;
        }
        owned.push(length as u8);
        owned.extend_from_slice(&retained);
        let mut ordered = known.into_iter().map(|(tag, field)| {
            if tag == 5 {
                owned.as_slice()
            } else {
                field.raw
            }
        });
        Some(
            rows.iter()
                .flat_map(|field| {
                    if (1..=6).contains(&field.number) {
                        ordered.next().unwrap_or(field.raw)
                    } else {
                        field.raw
                    }
                })
                .copied()
                .collect(),
        )
    }
    normalized(raw).unwrap_or_else(|| raw.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(tag: u8, value: &[u8]) -> Vec<u8> {
        assert!(tag < 16 && value.len() < 128);
        [&[(tag << 3) | 2, value.len() as u8][..], value].concat()
    }

    #[test]
    fn outfit_sort_preserves_category_occurrence_and_unknown_chunks() {
        let a = wrap(1, &[0x10, 4, 0x08, 3]);
        let b = wrap(1, &[0x10, 0, 0x08, 4]);
        let c = wrap(1, &[0x10, 0, 0x08, 8]);
        let unknown = wrap(9, b"opaque outfit-list bytes");
        let input = [&a[..], &unknown, &b, &c].concat();
        assert_eq!(
            normalize_outfits(&input).unwrap(),
            [&b[..], &unknown, &c, &a].concat()
        );
    }

    #[test]
    fn genetics_normalization_omits_only_exact_growth_duplicates() {
        let part = wrap(1, &[8, 1, 16, 19]);
        let different = wrap(1, &[8, 1, 16, 18]);
        let unknown = wrap(9, b"opaque native field");
        let base = wrap(5, &[&part[..], &different].concat());
        let growth = wrap(6, &part);
        let input = [&growth[..], &unknown, &base].concat();
        let expected = [&wrap(5, &different)[..], &unknown, &growth].concat();
        assert_eq!(normalize_genetics(&input), expected);
        assert_eq!(normalize_genetics(b"opaque bytes"), b"opaque bytes");
    }

    #[test]
    fn duplicate_objects_are_never_projected_by_last_value() {
        assert!(from_json::<UniqueMap<Box<RawValue>>>(br#"{"1":{},"1":{}}"#).is_err());
        assert!(from_json::<UniqueMap<String>>(br#"{"field":"a","field":"b"}"#).is_err());
    }
}
