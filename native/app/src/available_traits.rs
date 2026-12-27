// SPDX-License-Identifier: GPL-3.0-or-later
//! Worker-only complete Trait source registry. This is metadata, not the
//! contextual native GetAllSimTraitsInfo packet or its eligibility policy.
use crate::library::SourcePin;
use external_cas_assets::{Catalog, ResourceKey};
use external_cas_character::{ResourceObservation, ResourceResolver};
use external_cas_room::{DataDocument, DataValue as D, parse_simdata_with_budget_and_usage};
use external_cas_scene::{EffectiveState, ScopePolicy};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub const TRAIT_TYPE: u32 = 0x545ac67a;
pub const TRAIT_GROUP: u32 = 0x005fdd0c;
pub const MEMORY_BUDGET: usize = 256 * 1024 * 1024;
const READ_SCRATCH: usize = 16 * 1024 * 1024;
const MAX_KEYS: usize = 65536;
const MAX_PROVIDERS_PER_KEY: usize = 4096;

// Installed simulation.zip statically declares BasePreference(Trait),
// Preference(BasePreference), GameplayObjectPreference(BasePreference), and
// AttractionPreference(Preference). These three inherited SimData schemas were
// independently compared against the complete original Trait column layout.
// Unknown classes/revisions remain unsupported rather than inferred by name.
// Private source proof: trait-subclass-source-proof-20261113.json.
const INHERITED_TRAIT_SCHEMAS: [(&str, u32); 3] = [
    ("Preference", 4_223_894_175),
    ("GameplayObjectPreference", 95_076_512),
    ("AttractionPreference", 1_765_584_042),
];
const INHERITED_TRAIT_COLUMNS: [(&str, u16, usize); 25] = [
    ("cas_idle_asm_key", 19, 32),
    ("occults", 14, 136),
    ("ui_category", 21, 184),
    ("display_name", 20, 92),
    ("trait_origin_description", 20, 172),
    ("refresh_sim_thumbnail", 0, 144),
    ("cas_trait_vfx", 11, 80),
    ("cas_trait_hidden", 0, 76),
    ("conflicting_traits", 14, 84),
    ("display_name_gender_neutral", 20, 96),
    ("thumbnail_type_asm_param", 11, 164),
    ("genders", 14, 108),
    ("icon", 19, 120),
    ("cas_allowed_pack", 8, 24),
    ("cas_trait_asm_param", 11, 72),
    ("display_overrides", 14, 100),
    ("bb_filter_tags", 14, 16),
    ("trait_description", 20, 168),
    ("trait_type", 8, 176),
    ("cas_idle_asm_state", 11, 48),
    ("ages", 14, 0),
    ("tags", 14, 156),
    ("cas_selected_icon", 19, 56),
    ("species", 14, 148),
    ("bb_filter_styles", 14, 8),
];

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum TraitState {
    Personality,
    OtherType,
    Deleted,
    Unresolved,
    UnknownSchema,
    Budget,
}
#[derive(Clone, Debug, Serialize)]
pub struct TraitRegistryRecord {
    pub key: ResourceKey,
    pub trait_type: Option<i64>,
    pub state: TraitState,
    pub pin: Option<SourcePin>,
    /// Absolute source row offset; relative SimData references remain intact.
    pub row_source_offset: Option<usize>,
    /// Every live classified source retains its complete original payload, so
    /// disk restore can verify the pin hash and reclassify the actual bytes.
    /// OtherType drops its parsed document, not this classification evidence.
    #[serde(skip)]
    pub original_bytes: Option<Arc<[u8]>>,
    #[serde(skip)]
    pub document: Option<Arc<DataDocument>>,
    pub source_bytes: usize,
    /// Observations only; conditional-display evaluation is not performed here.
    pub display_override_count: Option<usize>,
    pub condition_vector_columns: usize,
    pub issue: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct TraitRegistryProgress {
    pub phase: &'static str,
    pub keys: usize,
    pub completed: usize,
    pub provider_locators: usize,
    pub personality: usize,
    pub source_bytes_read: u64,
    pub elapsed_ms: f64,
}
#[derive(Clone, Debug, Serialize)]
pub struct TraitRegistrySnapshot {
    pub source_identity: Option<String>,
    pub records: Vec<TraitRegistryRecord>,
    /// Includes every payload used for a source tie comparison, not just winners.
    pub source_pins: Vec<SourcePin>,
    pub provider_locators: usize,
    pub unique_keys: usize,
    pub source_qualified: bool,
    pub classification_complete: bool,
    pub full_coverage: bool,
    pub source_bytes_read: u64,
    pub retained_raw_bytes: usize,
    pub retained_bytes_conservative: usize,
    pub peak_owned_bytes_conservative: usize,
    pub memory_budget: usize,
    pub elapsed_ms: f64,
    pub issues: Vec<String>,
}
impl TraitRegistrySnapshot {
    /// This only selects source trait_type0. The actual native contextual
    /// eligibility/filter/writer remains the caller's separately qualified job.
    pub fn personality_ids(&self) -> Result<Vec<u64>, String> {
        if !self.full_coverage
            || !self.source_qualified
            || !self.classification_complete
            || self.records.len() != self.unique_keys
            || self.records.is_empty()
        {
            return Err(
                "Complete source Trait classification is unavailable; personality pool withheld"
                    .into(),
            );
        }
        Ok(self
            .records
            .iter()
            .filter(|row| row.state == TraitState::Personality)
            .map(|row| row.key.instance_id)
            .collect())
    }
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Available Trait registry loading cancelled".into())
    } else {
        Ok(())
    }
}
fn bytes_string(value: &String) -> usize {
    value.capacity().saturating_add(64)
}
fn bytes_vec<T>(value: &Vec<T>) -> usize {
    value
        .capacity()
        .saturating_mul(std::mem::size_of::<T>())
        .saturating_add(if value.capacity() == 0 { 0 } else { 64 })
}
fn value_bytes(value: &D) -> usize {
    match value {
        D::FloatVectorBits(values) => bytes_vec(values),
        D::Vector(values) => {
            bytes_vec(values).saturating_add(values.iter().map(value_bytes).sum::<usize>())
        }
        D::Object { schema, fields, .. } => bytes_string(schema)
            .saturating_add(bytes_vec(fields))
            .saturating_add(
                fields
                    .iter()
                    .map(|(name, value)| bytes_string(name).saturating_add(value_bytes(value)))
                    .sum::<usize>(),
            ),
        D::Opaque { bytes, .. } => bytes_vec(bytes),
        _ => 0,
    }
}
fn document_bytes(document: &DataDocument) -> usize {
    std::mem::size_of::<DataDocument>()
        + 64
        + bytes_vec(&document.schemas)
        + bytes_vec(&document.instances)
        + bytes_vec(&document.issues)
        + document
            .schemas
            .iter()
            .map(|schema| {
                bytes_string(&schema.name)
                    + bytes_vec(&schema.columns)
                    + schema
                        .columns
                        .iter()
                        .map(|column| bytes_string(&column.name))
                        .sum::<usize>()
            })
            .sum::<usize>()
        + document
            .instances
            .iter()
            .map(|(name, value)| bytes_string(name) + value_bytes(value))
            .sum::<usize>()
        + document.issues.iter().map(bytes_string).sum::<usize>()
}
fn pin_bytes(pin: &SourcePin) -> usize {
    bytes_string(&pin.key)
        + pin.provider_path.capacity()
        + 64
        + bytes_string(&pin.index_sha256)
        + bytes_string(&pin.payload_sha256)
}
fn observation_bytes(observation: &ResourceObservation) -> usize {
    let mut total = std::mem::size_of::<ResourceObservation>()
        + 256
        + bytes_string(&observation.selection)
        + bytes_vec(&observation.candidates);
    total += observation.error.as_ref().map_or(0, bytes_string);
    for candidate in &observation.candidates {
        total += candidate.package_path.capacity()
            + 64
            + candidate.error.as_ref().map_or(0, bytes_string);
    }
    if let Some(policy) = &observation.effective_policy {
        total += bytes_vec(&policy.candidates);
        for candidate in &policy.candidates {
            total += candidate
                .package_path
                .as_ref()
                .map_or(0, |path| path.capacity() + 64)
                + bytes_vec(&candidate.evidence);
            for rule in &candidate.evidence {
                total += rule.config_path.capacity()
                    + 64
                    + bytes_string(&rule.config_sha256)
                    + bytes_string(&rule.pattern);
            }
        }
    }
    total
}
pub(crate) fn classify(document: &DataDocument, raw: &[u8]) -> Result<(i64, usize), String> {
    let [(_, root)] = document.instances.as_slice() else {
        return Err("Trait instance absent or ambiguous".into());
    };
    let D::Object {
        schema,
        schema_hash,
        ..
    } = root
    else {
        return Err("Trait instance is not an object".into());
    };
    let inherited_hash = INHERITED_TRAIT_SCHEMAS
        .iter()
        .find_map(|(name, hash)| (schema == name).then_some(*hash));
    if schema != "Trait" && inherited_hash.is_none() {
        return Err("Trait instance schema differs from native Trait".into());
    }
    let schema_name = schema;
    let schemas = document
        .schemas
        .iter()
        .filter(|schema| &schema.name == schema_name)
        .collect::<Vec<_>>();
    let [schema] = schemas.as_slice() else {
        return Err("Trait schema declaration absent or ambiguous".into());
    };
    if schema.size != 192 || schema.hash != *schema_hash {
        return Err("Trait schema differs from native192-byte layout".into());
    }
    if let Some(expected_hash) = inherited_hash {
        if schema.hash != expected_hash
            || schema.columns.len() != INHERITED_TRAIT_COLUMNS.len()
            || !schema.columns.iter().zip(INHERITED_TRAIT_COLUMNS).all(
                |(column, (name, data_type, offset))| {
                    column.name == name
                        && column.data_type == data_type
                        && column.offset == offset
                        && column.flags == 0
                },
            )
        {
            return Err("Inherited Trait schema differs from proven original layout".into());
        }
    }
    for (name, offset, typ) in [("trait_type", 176, 8), ("icon", 120, 19)] {
        let columns = schema
            .columns
            .iter()
            .filter(|column| column.name == name)
            .collect::<Vec<_>>();
        if columns.len() != 1 || columns[0].offset != offset || columns[0].data_type != typ {
            return Err(format!(
                "Trait classification field {name} differs from native layout"
            ));
        }
    }
    let Some(D::Signed64(typ)) = root.field("trait_type")? else {
        return Err("Trait type is not native Signed64".into());
    };
    let Some(D::Opaque {
        data_type: 19,
        source_offset,
        bytes,
    }) = root.field("icon")?
    else {
        return Err("Trait icon source cell is unqualified".into());
    };
    let row = source_offset
        .checked_sub(120)
        .ok_or("Trait row source extent")?;
    let end = row.checked_add(192).ok_or("Trait row extent overflow")?;
    let source = raw.get(row..end).ok_or("Trait source row truncated")?;
    if bytes.as_slice() != &source[120..136]
        || i64::from_le_bytes(source[176..184].try_into().unwrap()) != *typ
    {
        return Err("Trait parsed classification differs from retained source bytes".into());
    }
    Ok((*typ, row))
}
fn source_pin(
    catalog: &Catalog,
    key: ResourceKey,
    provider: external_cas_assets::scan::Provider,
    hash: [u8; 32],
) -> Result<SourcePin, String> {
    let (package, entry) = catalog
        .provider(provider)
        .ok_or("Trait provider disappeared")?;
    if entry.key != key || entry.deleted() {
        return Err("Trait provider changed or is deleted".into());
    }
    Ok(SourcePin {
        key: key.to_string(),
        provider_path: package.path.clone(),
        ordinal: entry.ordinal,
        index_sha256: crate::hash_string(&package.index_sha256),
        payload_sha256: crate::hash_string(&hash),
    })
}

/// Run off the UI thread. The returned immutable snapshot is source-qualified
/// only after original scope/config, all compared payloads/indexes and the
/// complete catalog generation pass fresh final validation. The256MiB limit
/// covers owned registry/read-cache/parse allocations; the shared Catalog's
/// authenticated index storage belongs to its separate source context.
pub fn load<'a>(catalog:&'a Catalog,policy:&ScopePolicy<'a>,cancel:&AtomicBool,progress:impl FnMut(&TraitRegistryProgress))->Result<TraitRegistrySnapshot,String>{
    inspect(catalog,policy,cancel,progress,true).map(|inspection|inspection.snapshot)
}
struct Inspection {snapshot:TraitRegistrySnapshot,intrinsically_complete:bool}
pub(crate) struct UnqualifiedTraits {pending:crate::ui_source_epoch::Candidate<Inspection>}
impl UnqualifiedTraits {
    pub(crate) fn qualify(self,seal:&crate::ui_source_epoch::Seal,cancel:&AtomicBool)->Result<TraitRegistrySnapshot,String>{
        let mut inspection=self.pending.qualify(seal,cancel)?;
        if !inspection.intrinsically_complete {return Err("Staged Trait source classification is incomplete; UI pool withheld".into());}
        inspection.snapshot.source_qualified=true;inspection.snapshot.full_coverage=true;
        inspection.snapshot.personality_ids()?;Ok(inspection.snapshot)
    }
}
pub(crate) fn stage(preparation:&crate::ui_source_epoch::Preparation<'_>,cancel:&AtomicBool,progress:impl FnMut(&TraitRegistryProgress))->Result<UnqualifiedTraits,String>{
    let inspection=inspect(preparation.catalog(),preparation.policy(),cancel,progress,false)?;
    Ok(UnqualifiedTraits{pending:preparation.bind_candidate(inspection)})
}
fn inspect<'a>(
    catalog: &'a Catalog,
    policy: &ScopePolicy<'a>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(&TraitRegistryProgress),
    strict:bool,
) -> Result<Inspection, String> {
    let start = Instant::now();
    check(cancel)?;
    progress(&TraitRegistryProgress {
        phase: "qualifying_sources",
        keys: 0,
        completed: 0,
        provider_locators: 0,
        personality: 0,
        source_bytes_read: 0,
        elapsed_ms: 0.,
    });
    if !policy.catalog_matches(catalog) {
        return Err("Trait registry policy belongs to another source catalog".into());
    }
    if strict {policy.revalidate_scope(cancel).map_err(|error| error.to_string())?;}
    let source_identity = catalog
        .authenticated_source_identity_cancellable(cancel)
        .map_err(|error| error.to_string())?
        .map(|hash| crate::hash_string(&hash));
    let keys = catalog.keys_matching(TRAIT_TYPE, Some(TRAIT_GROUP), None);
    if let Some(error) = catalog.cached_error() {
        return Err(format!("Trait registry enumeration failed: {error}"));
    }
    if keys.len() > MAX_KEYS {
        return Err("Trait registry key count exceeds bounded source snapshot budget".into());
    }
    let structure_reserve = 4096usize.saturating_add(catalog.packages.len().saturating_mul(256));
    if structure_reserve
        .saturating_add(
            keys.len()
                .saturating_mul(std::mem::size_of::<TraitRegistryRecord>()),
        )
        .saturating_add(bytes_vec(&keys))
        > MEMORY_BUDGET
    {
        return Err("Trait registry structural budget exceeded".into());
    }
    let mut records = Vec::with_capacity(keys.len());
    let mut pins = Vec::<SourcePin>::new();
    let mut snapshot_bytes = bytes_vec(&records) + structure_reserve;
    let mut resolver_bytes = 0usize;
    let mut documents_bytes = 0usize;
    let keys_bytes = bytes_vec(&keys);
    let choices = BTreeMap::new();
    let mut resolver = ResourceResolver::new(
        catalog,
        Some(policy),
        &choices,
        external_cas_assets::ReadLimits {
            max_resource_bytes: READ_SCRATCH as u64,
        },
        MEMORY_BUDGET as u64,
        cancel,
    );
    let mut touched = BTreeSet::new();
    let mut providers = 0usize;
    let mut personality = 0usize;
    let mut peak = snapshot_bytes + keys_bytes;
    let mut source_complete = policy.coverage.unindexed_paths.is_empty()
        && policy.coverage.unqualified_config_directives == 0;
    let mut classification_complete = true;
    let mut budget_exhausted = false;
    let mut last_progress = Instant::now();
    for (position, key) in keys.iter().copied().enumerate() {
        check(cancel)?;
        let mut record = TraitRegistryRecord {
            key,
            trait_type: None,
            state: TraitState::Unresolved,
            pin: None,
            row_source_offset: None,
            original_bytes: None,
            document: None,
            source_bytes: 0,
            display_override_count: None,
            condition_vector_columns: 0,
            issue: None,
        };
        let provider_count = catalog
            .provider_count(key, cancel)
            .map_err(|error| error.to_string())?;
        providers = providers.saturating_add(provider_count);
        if budget_exhausted || provider_count > MAX_PROVIDERS_PER_KEY {
            record.state = TraitState::Budget;
            record.issue = Some(if provider_count > MAX_PROVIDERS_PER_KEY {
                "Trait provider evidence exceeds4096-candidate bound; source not classified".into()
            } else {
                "Registry budget exhausted; source not classified".into()
            });
            source_complete = false;
            classification_complete = false;
            snapshot_bytes =
                snapshot_bytes.saturating_add(record.issue.as_ref().map_or(0, bytes_string));
            peak = peak.max(
                snapshot_bytes
                    .saturating_add(keys_bytes)
                    .saturating_add(resolver_bytes)
                    .saturating_add(documents_bytes)
                    .saturating_add(resolver.bytes as usize),
            );
            if peak > MEMORY_BUDGET {
                return Err("Trait registry bounded issue records exceed memory budget".into());
            }
            records.push(record);
            if last_progress.elapsed().as_millis() >= 100 || position + 1 == keys.len() {
                progress(&TraitRegistryProgress {
                    phase: "reading",
                    keys: keys.len(),
                    completed: position + 1,
                    provider_locators: providers,
                    personality,
                    source_bytes_read: resolver.bytes,
                    elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
                });
                last_progress = Instant::now();
            }
            continue;
        }
        let decision = policy.resolve_key(key);
        touched.extend(
            decision
                .candidates
                .iter()
                .map(|candidate| candidate.provider.package_index),
        );
        if budget_exhausted {
            record.state = TraitState::Budget;
            record.issue = Some("Registry budget exhausted; source not classified".into());
        } else if decision.state == EffectiveState::DeletedHighestPriority {
            record.state = TraitState::Deleted;
        } else if matches!(
            decision.state,
            EffectiveState::Missing
                | EffectiveState::InvalidProvider
                | EffectiveState::UnconfiguredProvider
        ) {
            record.issue = Some(format!("Trait source unresolved: {:?}", decision.state));
            source_complete = false;
        } else {
            drop(decision);
            let fixed = snapshot_bytes
                .saturating_add(keys_bytes)
                .saturating_add(resolver_bytes)
                .saturating_add(documents_bytes);
            let read_limit = MEMORY_BUDGET
                .saturating_sub(fixed)
                .saturating_sub(READ_SCRATCH);
            resolver.max_bytes = read_limit as u64;
            let observation = resolver.get(key);
            check(cancel)?;
            resolver_bytes = resolver_bytes.saturating_add(observation_bytes(&observation));
            for candidate in &observation.candidates {
                if let Some(hash) = candidate.payload_sha256 {
                    let pin = source_pin(catalog, key, candidate.provider, hash)?;
                    let extra = pin_bytes(&pin)
                        + if pins.len() == pins.capacity() {
                            let next = pins.capacity().max(16).saturating_mul(2);
                            next.saturating_mul(std::mem::size_of::<SourcePin>()) + 64
                        } else {
                            0
                        };
                    if snapshot_bytes
                        .saturating_add(extra)
                        .saturating_add(resolver_bytes)
                        .saturating_add(documents_bytes)
                        .saturating_add(resolver.bytes as usize)
                        .saturating_add(keys_bytes)
                        > MEMORY_BUDGET
                    {
                        return Err("Trait registry comparison-pin memory budget exceeded; no snapshot published".into());
                    }
                    if pins.len() == pins.capacity() {
                        let next = pins.capacity().max(16) * 2;
                        pins.try_reserve_exact(next - pins.len())
                            .map_err(|_| "Trait registry pin allocation failed")?;
                    }
                    snapshot_bytes += extra;
                    pins.push(pin);
                }
            }
            if let (Some(provider), Some(hash), Some(raw)) = (
                observation.selected,
                observation.payload_sha256,
                observation.bytes.as_ref(),
            ) {
                let pin = source_pin(catalog, key, provider, hash)?;
                snapshot_bytes = snapshot_bytes.saturating_add(pin_bytes(&pin));
                record.pin = Some(pin);
                record.source_bytes = raw.len();
                record.original_bytes = Some(raw.clone());
                let used = snapshot_bytes
                    .saturating_add(keys_bytes)
                    .saturating_add(resolver_bytes)
                    .saturating_add(documents_bytes)
                    .saturating_add(resolver.bytes as usize);
                let remaining = MEMORY_BUDGET.saturating_sub(used);
                if remaining == 0 {
                    record.state = TraitState::Budget;
                    record.issue =
                        Some("Trait parser has no remaining registry memory budget".into());
                    budget_exhausted = true;
                } else {
                    match parse_simdata_with_budget_and_usage(raw, cancel, remaining) {
                        Ok((document, parse_charge)) => {
                            peak = peak.max(used.saturating_add(parse_charge));
                            check(cancel)?;
                            record.condition_vector_columns = document
                                .schemas
                                .iter()
                                .flat_map(|schema| &schema.columns)
                                .filter(|column| column.name == "condition_vectors")
                                .count();
                            if let [(_, root)] = document.instances.as_slice() {
                                if let Some(D::Vector(values)) = root.field("display_overrides")? {
                                    record.display_override_count = Some(values.len());
                                }
                            }
                            match classify(&document, raw) {
                                Ok((typ, offset)) => {
                                    record.trait_type = Some(typ);
                                    record.row_source_offset = Some(offset);
                                    if typ == 0 {
                                        record.state = TraitState::Personality;
                                        personality += 1;
                                    } else {
                                        record.state = TraitState::OtherType;
                                    }
                                }
                                Err(error) => {
                                    record.state = TraitState::UnknownSchema;
                                    record.issue = Some(error);
                                }
                            }
                            if record.state != TraitState::OtherType {
                                let charge = document_bytes(&document);
                                if used.saturating_add(charge) > MEMORY_BUDGET {
                                    record.state = TraitState::Budget;
                                    record.issue = Some(
                                        "Parsed Trait metadata exceeds registry memory budget"
                                            .into(),
                                    );
                                    budget_exhausted = true;
                                } else {
                                    documents_bytes += charge;
                                    record.document = Some(Arc::new(document));
                                }
                            }
                        }
                        Err(error) => {
                            check(cancel)?;
                            record.state = TraitState::UnknownSchema;
                            record.issue = Some(error);
                        }
                    }
                }
            } else {
                record.issue = observation
                    .error
                    .clone()
                    .or_else(|| Some("Trait source has no qualified selected payload".into()));
                source_complete = false;
            }
        }
        if !matches!(
            record.state,
            TraitState::Personality | TraitState::OtherType | TraitState::Deleted
        ) {
            classification_complete = false;
        }
        if let Some(issue) = &record.issue {
            snapshot_bytes = snapshot_bytes.saturating_add(bytes_string(issue));
        }
        peak = peak.max(
            snapshot_bytes
                .saturating_add(keys_bytes)
                .saturating_add(resolver_bytes)
                .saturating_add(documents_bytes)
                .saturating_add(resolver.bytes as usize),
        );
        if peak > MEMORY_BUDGET {
            return Err(
                "Trait registry owned memory budget exceeded; no snapshot published".into(),
            );
        }
        records.push(record);
        if last_progress.elapsed().as_millis() >= 100 || position + 1 == keys.len() {
            progress(&TraitRegistryProgress {
                phase: "reading",
                keys: keys.len(),
                completed: position + 1,
                provider_locators: providers,
                personality,
                source_bytes_read: resolver.bytes,
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
            });
            last_progress = Instant::now();
        }
    }
    let source_bytes_read = resolver.bytes;
    drop(resolver);
    check(cancel)?;
    progress(&TraitRegistryProgress {
        phase: "validating",
        keys: keys.len(),
        completed: records.len(),
        provider_locators: providers,
        personality,
        source_bytes_read,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
    });
    // Includes packages observed only through deletion/precedence decisions.
    if strict {for package in touched {
        catalog
            .packages
            .get(package)
            .ok_or("Trait source index disappeared")?
            .reader_cancellable(cancel)
            .map_err(|error| error.to_string())?;
        check(cancel)?;
    }
    crate::library::verify_source_pins_in_catalog(&pins, catalog, cancel)?;
    policy.revalidate_scope(cancel).map_err(|error| error.to_string())?;}
    check(cancel)?;
    if catalog
        .authenticated_source_identity_cancellable(cancel)
        .map_err(|error| error.to_string())?
        .map(|hash| crate::hash_string(&hash))
        != source_identity
    {
        return Err("Trait registry source generation changed during loading".into());
    }
    let retained_raw_bytes = records
        .iter()
        .filter_map(|record| record.original_bytes.as_ref())
        .map(|bytes| bytes.len() + 64)
        .sum::<usize>();
    let full_coverage =
        source_complete && classification_complete && !budget_exhausted && !records.is_empty();
    let mut issues = Vec::new();
    if !source_complete {
        issues
            .push("Configured Trait source inventory or provider resolution is incomplete".into());
    }
    if !classification_complete {
        issues.push(
            "Some Trait source schemas could not be classified; personality pool withheld".into(),
        );
    }
    if budget_exhausted {
        issues.push(
            "Trait registry memory budget exhausted; original resources remain untouched".into(),
        );
    }
    if records.is_empty() {
        issues.push(
            "Trait source registry is absent; an empty personality pool is not fabricated".into(),
        );
    }
    Ok(Inspection {intrinsically_complete:full_coverage,snapshot:TraitRegistrySnapshot {
        source_identity,
        records,
        source_pins: pins,
        provider_locators: providers,
        unique_keys: keys.len(),
        source_qualified: strict && source_complete,
        classification_complete,
        full_coverage: strict && full_coverage,
        source_bytes_read,
        retained_raw_bytes,
        retained_bytes_conservative: snapshot_bytes
            .saturating_add(documents_bytes)
            .saturating_add(retained_raw_bytes),
        peak_owned_bytes_conservative: peak,
        memory_budget: MEMORY_BUDGET,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
        issues,
    }})
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_room::{DataColumn, DataSchema};
    fn fixture(typ: i64) -> (Vec<u8>, DataDocument) {
        let mut raw = vec![0; 192];
        raw[176..184].copy_from_slice(&typ.to_le_bytes());
        let root = D::Object {
            schema: "Trait".into(),
            schema_hash: 7,
            fields: vec![
                ("trait_type".into(), D::Signed64(typ)),
                (
                    "icon".into(),
                    D::Opaque {
                        data_type: 19,
                        source_offset: 120,
                        bytes: raw[120..136].to_vec(),
                    },
                ),
                (
                    "future_field".into(),
                    D::Opaque {
                        data_type: 6,
                        source_offset: 28,
                        bytes: vec![0; 4],
                    },
                ),
            ],
        };
        (
            raw,
            DataDocument {
                version: 257,
                schemas: vec![DataSchema {
                    name: "Trait".into(),
                    hash: 7,
                    size: 192,
                    columns: vec![
                        DataColumn {
                            name: "trait_type".into(),
                            data_type: 8,
                            flags: 0,
                            offset: 176,
                        },
                        DataColumn {
                            name: "icon".into(),
                            data_type: 19,
                            flags: 0,
                            offset: 120,
                        },
                    ],
                }],
                instances: vec![("own_trait".into(), root)],
                issues: vec!["future field preserved".into()],
            },
        )
    }
    #[test]
    fn classification_proves_layout_raw_type_and_unknown_fields_without_defaults() {
        for typ in [0, 6, -1, i64::MAX] {
            let (raw, document) = fixture(typ);
            let before = serde_json::to_vec(&document).unwrap();
            assert_eq!(classify(&document, &raw).unwrap(), (typ, 0));
            assert_eq!(serde_json::to_vec(&document).unwrap(), before);
            assert!(document_bytes(&document) > raw.len());
        }
        let (raw, mut document) = fixture(0);
        document.schemas[0].size = 200;
        assert!(classify(&document, &raw).is_err());
        let (raw, mut document) = fixture(0);
        document.schemas[0].columns[0].offset = 168;
        assert!(classify(&document, &raw).is_err());
        let (mut raw, document) = fixture(0);
        raw[176] = 1;
        assert!(classify(&document, &raw).is_err());
        let (raw, mut document) = fixture(0);
        if let D::Object { fields, .. } = &mut document.instances[0].1 {
            fields[0].1 = D::Unsigned64(0);
        }
        assert!(classify(&document, &raw).is_err());
    }
    #[test]
    fn inherited_trait_classes_require_proven_complete_layout_and_original_scalar() {
        for (name, hash) in INHERITED_TRAIT_SCHEMAS {
            let (raw, mut document) = fixture(31);
            document.schemas[0].name = name.into();
            document.schemas[0].hash = hash;
            document.schemas[0].columns = INHERITED_TRAIT_COLUMNS
                .iter()
                .map(|&(name, data_type, offset)| DataColumn {
                    name: name.into(),
                    data_type,
                    flags: 0,
                    offset,
                })
                .collect();
            if let D::Object { schema, schema_hash, .. } = &mut document.instances[0].1 {
                *schema = name.into();
                *schema_hash = hash;
            }
            assert_eq!(classify(&document, &raw).unwrap(), (31, 0));
            for index in 0..INHERITED_TRAIT_COLUMNS.len() {
                let mut changed = document.clone();
                changed.schemas[0].columns[index].offset += 1;
                assert!(classify(&changed, &raw).is_err());
                let mut changed = document.clone();
                changed.schemas[0].columns[index].flags = 1;
                assert!(classify(&changed, &raw).is_err());
                let mut changed = document.clone();
                changed.schemas[0].columns[index].data_type ^= 1;
                assert!(classify(&changed, &raw).is_err());
            }
            let mut changed = document.clone();
            changed.schemas[0].columns.swap(0, 1);
            assert!(classify(&changed, &raw).is_err());
            let mut changed = document.clone();
            changed.schemas[0].columns.pop();
            assert!(classify(&changed, &raw).is_err());
            let mut changed = document.clone();
            changed.schemas[0].hash ^= 1;
            if let D::Object { schema_hash, .. } = &mut changed.instances[0].1 {
                *schema_hash ^= 1;
            }
            assert!(classify(&changed, &raw).is_err());
            let mut changed = document.clone();
            changed.schemas[0].name = "UnprovenPreference".into();
            if let D::Object { schema, .. } = &mut changed.instances[0].1 {
                *schema = "UnprovenPreference".into();
            }
            assert!(classify(&changed, &raw).is_err());
            let mut changed_raw = raw.clone();
            changed_raw[176] = 22;
            assert!(classify(&document, &changed_raw).is_err());
        }
    }
    #[test]
    fn personality_pool_requires_complete_nonfabricated_registry() {
        let mut snapshot = TraitRegistrySnapshot {
            source_identity: None,
            records: vec![],
            source_pins: vec![],
            provider_locators: 0,
            unique_keys: 0,
            source_qualified: false,
            classification_complete: false,
            full_coverage: false,
            source_bytes_read: 0,
            retained_raw_bytes: 0,
            retained_bytes_conservative: 0,
            peak_owned_bytes_conservative: 0,
            memory_budget: MEMORY_BUDGET,
            elapsed_ms: 0.,
            issues: vec![],
        };
        assert!(snapshot.personality_ids().is_err());
        snapshot.records.push(TraitRegistryRecord {
            key: ResourceKey::new(TRAIT_TYPE, TRAIT_GROUP, 123),
            trait_type: Some(0),
            state: TraitState::Personality,
            pin: None,
            row_source_offset: None,
            original_bytes: None,
            document: None,
            source_bytes: 0,
            display_override_count: None,
            condition_vector_columns: 0,
            issue: None,
        });
        assert!(
            snapshot.personality_ids().is_err(),
            "current-Sim-only records cannot fake a complete registry"
        );
        snapshot.full_coverage = true;
        snapshot.source_qualified = true;
        snapshot.classification_complete = true;
        snapshot.unique_keys = 1;
        assert_eq!(snapshot.personality_ids().unwrap(), vec![123]);
        assert!(check(&AtomicBool::new(true)).is_err());
    }
    fn source_fixture() -> (
        std::path::PathBuf,
        external_cas_scene::GameInstallScope,
        Catalog,
    ) {
        fn put32(raw: &mut [u8], at: usize, value: u32) {
            raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn pointer(raw: &mut [u8], at: usize, target: usize) {
            put32(raw, at, (target as i32 - at as i32) as u32);
        }
        fn trait_raw(typ: i64) -> Vec<u8> {
            let mut raw = vec![0; 640];
            raw[..4].copy_from_slice(b"DATA");
            put32(&mut raw, 4, 0x101);
            pointer(&mut raw, 8, 64);
            put32(&mut raw, 12, 1);
            pointer(&mut raw, 16, 96);
            put32(&mut raw, 20, 1);
            pointer(&mut raw, 64, 512);
            pointer(&mut raw, 72, 96);
            put32(&mut raw, 76, 13);
            put32(&mut raw, 80, 192);
            pointer(&mut raw, 84, 256);
            put32(&mut raw, 88, 1);
            pointer(&mut raw, 96, 528);
            put32(&mut raw, 104, 7);
            put32(&mut raw, 108, 192);
            pointer(&mut raw, 112, 160);
            put32(&mut raw, 116, 2);
            pointer(&mut raw, 160, 544);
            raw[168..170].copy_from_slice(&8u16.to_le_bytes());
            put32(&mut raw, 172, 176);
            pointer(&mut raw, 180, 576);
            raw[188..190].copy_from_slice(&19u16.to_le_bytes());
            put32(&mut raw, 192, 120);
            for (at, name) in [
                (512, "own_trait"),
                (528, "Trait"),
                (544, "trait_type"),
                (576, "icon"),
            ] {
                raw[at..at + name.len()].copy_from_slice(name.as_bytes());
            }
            raw[432..440].copy_from_slice(&typ.to_le_bytes());
            raw
        }
        fn package(key: ResourceKey, payload: &[u8]) -> Vec<u8> {
            let mut raw = vec![0; 96];
            raw[..4].copy_from_slice(b"DBPF");
            put32(&mut raw, 4, 2);
            put32(&mut raw, 8, 1);
            put32(&mut raw, 36, 1);
            raw.extend(payload);
            let index_at = raw.len() as u32;
            let mut index = Vec::new();
            for word in [
                0,
                key.type_id,
                key.group_id,
                (key.instance_id >> 32) as u32,
                key.instance_id as u32,
                96,
                0x80000000 | payload.len() as u32,
                payload.len() as u32,
            ] {
                index.extend(word.to_le_bytes());
            }
            index.extend(0u16.to_le_bytes());
            index.extend(1u16.to_le_bytes());
            put32(&mut raw, 44, index.len() as u32);
            put32(&mut raw, 64, index_at);
            raw.extend(index);
            raw
        }
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../.local/fidelity/available-trait-tests-{}-{unique}",
            std::process::id()
        ));
        let client = root.join("Game/Data/Client");
        let simulation = root.join("Game/Data/Simulation");
        std::fs::create_dir_all(&client).unwrap();
        std::fs::create_dir_all(&simulation).unwrap();
        std::fs::write(
            client.join("Resource.cfg"),
            "Priority 100\nPackedFile *.package\n",
        )
        .unwrap();
        std::fs::write(simulation.join("Resource.cfg"), "").unwrap();
        for (id, typ) in [(7, 0), (11, 0), (13, 6)] {
            std::fs::write(
                client.join(format!("trait-{id}.package")),
                package(
                    ResourceKey::new(TRAIT_TYPE, TRAIT_GROUP, id),
                    &trait_raw(typ),
                ),
            )
            .unwrap();
        }
        let scope = external_cas_scene::GameInstallScope::discover(&root.join("Game")).unwrap();
        let catalog =
            Catalog::scan_roots(&scope.package_paths(), &AtomicBool::new(false), |_| {}).unwrap();
        (root, scope, catalog)
    }
    #[test]
    fn complete_registry_contains_all_declared_personality_traits_not_a_selected_sim_list() {
        use sha2::{Digest, Sha256};
        let (_root, scope, catalog) = source_fixture();
        let policy = scope.prepare(&catalog).unwrap();
        let cancel = AtomicBool::new(false);
        let snapshot = load(&catalog, &policy, &cancel, |_| {}).unwrap();
        assert!(snapshot.full_coverage);
        assert_eq!(snapshot.unique_keys, 3);
        assert_eq!(snapshot.provider_locators, 3);
        assert_eq!(snapshot.personality_ids().unwrap(), vec![7, 11]);
        assert_eq!(snapshot.source_pins.len(), 3);
        let other = snapshot
            .records
            .iter()
            .find(|row| row.key.instance_id == 13)
            .unwrap();
        assert_eq!(other.trait_type, Some(6));
        assert!(other.original_bytes.is_some() && other.document.is_none() && other.pin.is_some());
        let bytes = other.original_bytes.as_ref().unwrap();
        let restored = external_cas_room::parse_simdata_with_budget(bytes, &cancel, MEMORY_BUDGET)
            .unwrap();
        assert_eq!(classify(&restored, bytes).unwrap(), (6, other.row_source_offset.unwrap()));
        assert_eq!(
            crate::hash_string(&Sha256::digest(bytes)),
            other.pin.as_ref().unwrap().payload_sha256
        );
        for row in snapshot
            .records
            .iter()
            .filter(|row| row.state == TraitState::Personality)
        {
            assert!(
                row.original_bytes.is_some()
                    && row.document.is_some()
                    && row.row_source_offset.is_some()
            );
        }
        assert!(
            snapshot.retained_bytes_conservative <= MEMORY_BUDGET
                && snapshot.peak_owned_bytes_conservative <= MEMORY_BUDGET
        );
        let cancel = AtomicBool::new(false);
        assert!(
            load(&catalog, &policy, &cancel, |phase| {
                if phase.phase == "reading" {
                    cancel.store(true, Ordering::Relaxed);
                }
            })
            .is_err()
        );
    }
    #[test]
    fn late_source_and_config_changes_and_foreign_policy_refuse_publication() {
        let (root, scope, catalog) = source_fixture();
        let policy = scope.prepare(&catalog).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(load(&Catalog::default(), &policy, &cancel, |_| {}).is_err());
        let path = root.join("Game/Data/Client/trait-7.package");
        let mut changed = false;
        let result = load(&catalog, &policy, &cancel, |phase| {
            if phase.phase == "validating" && !changed {
                let time = std::fs::metadata(&path).unwrap().modified().unwrap();
                let mut raw = std::fs::read(&path).unwrap();
                raw[100] ^= 1;
                std::fs::write(&path, raw).unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_times(std::fs::FileTimes::new().set_modified(time))
                    .unwrap();
                changed = true;
            }
        });
        assert!(
            result.is_err(),
            "same-timestamp payload mutation after all metadata reads must fail"
        );
        let (root, scope, catalog) = source_fixture();
        let policy = scope.prepare(&catalog).unwrap();
        let config = root.join("Game/Data/Client/Resource.cfg");
        let mut changed = false;
        assert!(
            load(&catalog, &policy, &cancel, |phase| {
                if phase.phase == "validating" && !changed {
                    std::fs::write(&config, "Priority 200\nPackedFile *.package\n").unwrap();
                    changed = true;
                }
            })
            .is_err()
        );
    }
    #[test]
    #[ignore = "Requires explicit disposable schema5 catalog and private output; reads installed game sources"]
    fn actual_configured_trait_registry() {
        let db = std::path::PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_REGISTRY_DB")
                .expect("explicit copied schema5 DB"),
        );
        let connection =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        assert_eq!(
            connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            5,
            "do not migrate the schema4 proof DB"
        );
        drop(connection);
        let game = std::path::PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_REGISTRY_GAME").expect("explicit game root"),
        );
        let output = std::path::PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_REGISTRY_OUTPUT")
                .expect("explicit private output"),
        );
        std::fs::create_dir(&output).unwrap();
        let cancel = AtomicBool::new(false);
        let scope = external_cas_scene::GameInstallScope::discover(&game).unwrap();
        let cache = external_cas_catalog_cache::CatalogCache::open(db).unwrap();
        let catalog = cache
            .try_load_resource_catalog(&scope.package_paths(), &cancel, |_| {})
            .unwrap()
            .expect("qualified saved game generation");
        let policy = scope.prepare(&catalog).unwrap();
        let snapshot = load(&catalog, &policy, &cancel, |state| {
            if state.completed % 100 == 0 {
                eprintln!("Trait registry {}/{}", state.completed, state.keys);
            }
        })
        .unwrap();
        let mut exported = Vec::new();
        for record in &snapshot.records {
            if let Some(raw) = &record.original_bytes {
                let filename = format!("trait-{:016x}.bin", record.key.instance_id);
                std::fs::write(output.join(&filename), raw.as_ref()).unwrap();
                exported.push(serde_json::json!({"id":record.key.instance_id,"pin":record.pin,"raw_file":filename,"document":record.document.as_deref(),"row_source_offset":record.row_source_offset}));
            }
        }
        std::fs::write(
            output.join("snapshot.json"),
            serde_json::to_vec_pretty(&snapshot).unwrap(),
        )
        .unwrap();
        std::fs::write(
            output.join("retained-private.json"),
            serde_json::to_vec_pretty(&exported).unwrap(),
        )
        .unwrap();
        assert!(
            snapshot.full_coverage,
            "snapshot retains exact blockers; inspect snapshot.json"
        );
        assert!(!snapshot.personality_ids().unwrap().is_empty());
        assert!(snapshot.retained_bytes_conservative <= MEMORY_BUDGET);
        assert!(snapshot.peak_owned_bytes_conservative <= MEMORY_BUDGET);
    }
}
