// SPDX-License-Identifier: GPL-3.0-or-later
//! Disposable, private source-registry memoization. Decoding never authorizes
//! UI use: only a fresh source-owner validation can qualify a decoded candidate.
use crate::{
    available_traits::{self, TraitRegistryRecord, TraitRegistrySnapshot, TraitState},
    library::SourcePin,
};
use external_cas_assets::{Catalog, ResourceKey};
use external_cas_room::{DataValue, parse_simdata_with_budget_and_usage};
use external_cas_scene::{EffectiveState, GameInstallScope, ScopePolicy};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 2;
const MAGIC: &[u8; 8] = b"ECASTR02";
const APPLICATION_ID: i32 = 0x45435452;
const MAX_ROW: usize = 64 * 1024 * 1024;
const MAX_ROWS: i64 = 4;
const MAX_DB_BYTES: i64 = 128 * 1024 * 1024;
const MAX_KEYS: usize = 65536;
const MAX_PINS: usize = 131072;
const MAX_STRING: usize = 32768;
const MAX_RAW: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    application_sha256: [u8; 32],
    source_sha256: [u8; 32],
    scope_sha256: [u8; 32],
    protected_roots: Vec<PathBuf>,
    codec_version: u32,
}
impl Binding {
    /// Capture the ORIGINAL authenticated source identity, not a digest of new
    /// observations made later by the background writer.
    pub(crate) fn new(
        scope: &GameInstallScope,
        mut asset_roots: Vec<PathBuf>,
        source_sha256: [u8; 32],
    ) -> Result<Self, String> {
        asset_roots.insert(0, scope.root.clone());
        // Debug is deterministic for these ordered structs and this exact EXE;
        // include every config, version, rule, priority and unresolved issue.
        let scope_sha256 = hash(format!("{scope:?}").as_bytes());
        if asset_roots.len() > 65536 {
            return Err("Trait cache scope root bound".into());
        }
        Ok(Self {
            application_sha256: crate::prepared_disk::application_identity()?,
            source_sha256,
            scope_sha256,
            protected_roots: asset_roots,
            codec_version: VERSION,
        })
    }
    fn key(&self) -> Result<[u8; 32], String> {
        Ok(hash(&serde_json::to_vec(self).map_err(|e| e.to_string())?))
    }
}
pub(crate) fn path() -> Option<PathBuf> {
    if let Some(path) = crate::storage::portable_prepared("trait-registry-v2.sqlite3") {
        return Some(path);
    }
    std::env::var_os("EXTERNAL_CAS_TRAIT_REGISTRY_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|base| {
                PathBuf::from(base).join("ExternalCAS/Prepared/trait-registry-v2.sqlite3")
            })
        })
}
fn hash(raw: &[u8]) -> [u8; 32] {
    Sha256::digest(raw).into()
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Trait cache operation cancelled".into())
    } else {
        Ok(())
    }
}
fn hex_hash(value: &str) -> Result<[u8; 32], String> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Trait cache invalid source hash".into());
    }
    let mut out = [0; 32];
    for (i, v) in out.iter_mut().enumerate() {
        *v = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?
    }
    Ok(out)
}
fn pin_identity(pin: &SourcePin) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    write_pin(&mut out, pin)?;
    Ok(out)
}
fn put_u32(out: &mut Vec<u8>, v: usize) -> Result<(), String> {
    out.extend(
        u32::try_from(v)
            .map_err(|_| "Trait cache integer extent")?
            .to_le_bytes(),
    );
    Ok(())
}
fn write_string(out: &mut Vec<u8>, value: &str) -> Result<(), String> {
    if value.len() > MAX_STRING {
        return Err("Trait cache string bound".into());
    }
    put_u32(out, value.len())?;
    out.extend(value.as_bytes());
    Ok(())
}
fn write_pin(out: &mut Vec<u8>, pin: &SourcePin) -> Result<(), String> {
    let key: ResourceKey = pin
        .key
        .parse()
        .map_err(|e: external_cas_assets::Error| e.to_string())?;
    if key.to_string() != pin.key
        || key.type_id != available_traits::TRAIT_TYPE
        || key.group_id != available_traits::TRAIT_GROUP
    {
        return Err("Trait cache pin key is not canonical Trait".into());
    }
    out.extend(key.type_id.to_le_bytes());
    out.extend(key.group_id.to_le_bytes());
    out.extend(key.instance_id.to_le_bytes());
    write_string(
        out,
        pin.provider_path
            .to_str()
            .ok_or("Trait cache non-Unicode source path")?,
    )?;
    out.extend(pin.ordinal.to_le_bytes());
    out.extend(hex_hash(&pin.index_sha256)?);
    out.extend(hex_hash(&pin.payload_sha256)?);
    Ok(())
}
struct Reader<'a> {
    raw: &'a [u8],
    pos: usize,
    owned: usize,
    limit: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or("Trait cache offset overflow")?;
        let out = self.raw.get(self.pos..end).ok_or("Trait cache truncated")?;
        self.pos = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<usize, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn charge(&mut self, n: usize) -> Result<(), String> {
        self.owned = self
            .owned
            .checked_add(n)
            .ok_or("Trait cache allocation overflow")?;
        if self.owned > self.limit {
            return Err("Trait cache decoded heap budget".into());
        }
        Ok(())
    }
    fn string(&mut self) -> Result<String, String> {
        let n = self.u32()?;
        if n > MAX_STRING {
            return Err("Trait cache string bound".into());
        }
        // The temporary UTF-8 allocation and a Windows UTF-16 PathBuf can
        // coexist while a source path is decoded.
        self.charge(n.saturating_mul(3).saturating_add(128))?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|e| e.to_string())
    }
    fn pin(&mut self) -> Result<SourcePin, String> {
        let key = ResourceKey::new(self.u32()? as u32, self.u32()? as u32, self.u64()?);
        if key.type_id != available_traits::TRAIT_TYPE
            || key.group_id != available_traits::TRAIT_GROUP
        {
            return Err("Trait cache pin namespace".into());
        }
        let provider_path = PathBuf::from(self.string()?);
        let ordinal = self.u32()? as u32;
        let index_sha256 = crate::hash_string(self.take(32)?);
        let payload_sha256 = crate::hash_string(self.take(32)?);
        self.charge(256)?;
        Ok(SourcePin {
            key: key.to_string(),
            provider_path,
            ordinal,
            index_sha256,
            payload_sha256,
        })
    }
}
/// This type deliberately exposes no conversion or qualified coverage flags.
/// The source owner must inspect the candidate and perform its complete fresh
/// catalog/census/tokens/config/pin-locator validation before accepting it.
pub(crate) struct Unqualified {
    binding: Binding,
    snapshot: TraitRegistrySnapshot,
}
impl Unqualified {
    pub(crate) fn snapshot(&self) -> &TraitRegistrySnapshot {
        &self.snapshot
    }
    pub(crate) fn qualify(
        mut self,
        current: &Binding,
        cancel: &AtomicBool,
        fresh: impl FnOnce(&TraitRegistrySnapshot) -> Result<(), String>,
    ) -> Result<TraitRegistrySnapshot, String> {
        if &self.binding != current {
            return Err("Trait cache current source/scope/build binding differs".into());
        }
        check(cancel)?;
        fresh(&self.snapshot)?;
        check(cancel)?;
        self.snapshot.source_qualified = true;
        self.snapshot.classification_complete = true;
        self.snapshot.full_coverage = true;
        Ok(self.snapshot)
    }
}
/// CPU/lookup half of the fresh-owner callback. It checks the complete current
/// key sequence, every provider count/deletion decision and the exact selected
/// and tie-comparison pin locators. The caller MUST additionally run fresh
/// whole-generation package/token/census and scope/config/writer guards.
pub(crate) fn verify_inventory(
    snapshot: &TraitRegistrySnapshot,
    catalog: &Catalog,
    policy: &ScopePolicy<'_>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    verify_inventory_inner(snapshot, catalog, policy, cancel, false)
}
/// Explicit qualification seam. Keep the established product path above until
/// optimized same-build measurements demonstrate this projection helps.
pub(crate) fn verify_inventory_projected(
    snapshot: &TraitRegistrySnapshot,
    catalog: &Catalog,
    policy: &ScopePolicy<'_>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    verify_inventory_inner(snapshot, catalog, policy, cancel, true)
}
fn verify_inventory_inner(
    snapshot: &TraitRegistrySnapshot,
    catalog: &Catalog,
    policy: &ScopePolicy<'_>,
    cancel: &AtomicBool,
    project: bool,
) -> Result<(), String> {
    check(cancel)?;
    if !policy.catalog_matches(catalog)
        || !policy.coverage.unindexed_paths.is_empty()
        || policy.coverage.unqualified_config_directives != 0
    {
        return Err("Trait cache current scope coverage is incomplete".into());
    }
    let source = catalog
        .authenticated_source_identity_cancellable(cancel)
        .map_err(|e| e.to_string())?
        .map(|id| crate::hash_string(&id));
    if source.is_none() || source != snapshot.source_identity {
        return Err("Trait cache original source generation differs".into());
    }
    let namespace = if project {
        catalog
            .authenticated_locator_namespace(
                available_traits::TRAIT_TYPE,
                Some(available_traits::TRAIT_GROUP),
                external_cas_assets::scan::LocatorLimits::default(),
                cancel,
            )
            .map_err(|e| e.to_string())?
    } else {
        None
    };
    let keys = match &namespace {
        Some(namespace) => namespace.keys().collect::<Vec<_>>(),
        None => catalog.keys_matching(
            available_traits::TRAIT_TYPE,
            Some(available_traits::TRAIT_GROUP),
            None,
        ),
    };
    if let Some(error) = catalog.cached_error() {
        return Err(error.to_string());
    }
    if keys.len() != snapshot.unique_keys
        || keys.len() != snapshot.records.len()
        || keys
            .iter()
            .zip(&snapshot.records)
            .any(|(key, record)| key != &record.key)
    {
        return Err("Trait cache complete key inventory differs".into());
    }
    let locator = |pin: &SourcePin| -> Result<Vec<u8>, String> {
        let mut raw = pin_identity(pin)?;
        raw.truncate(raw.len() - 32);
        Ok(raw)
    };
    let mut pins = BTreeMap::new();
    for pin in &snapshot.source_pins {
        check(cancel)?;
        if pins.insert(locator(pin)?, pin).is_some() {
            return Err("Trait cache duplicate source pin locator".into());
        }
    }
    let mut seen = BTreeSet::new();
    let mut providers = 0usize;
    for record in &snapshot.records {
        check(cancel)?;
        let resolution = match &namespace {
            Some(namespace) => policy
                .resolve_namespace(record.key, namespace)
                .map_err(|e| e.to_string())?,
            None => policy.resolve_key(record.key),
        };
        providers = providers
            .checked_add(resolution.candidates.len())
            .ok_or("Trait cache provider count overflow")?;
        if record.state == TraitState::Deleted {
            if resolution.state != EffectiveState::DeletedHighestPriority {
                return Err("Trait cache deletion resolution changed".into());
            }
            continue;
        }
        if !matches!(
            resolution.state,
            EffectiveState::UniqueProvider
                | EffectiveState::UniqueHighestPriority
                | EffectiveState::TiedHighestPriority
        ) {
            return Err("Trait cache current provider is unresolved".into());
        }
        let expected = if let Some(provider) = resolution.selected {
            provider
        } else {
            let highest = resolution
                .candidates
                .iter()
                .filter_map(|candidate| candidate.priority)
                .max();
            resolution
                .candidates
                .iter()
                .find(|candidate| candidate.priority == highest && !candidate.deleted)
                .ok_or("Trait cache tie winner disappeared")?
                .provider
        };
        let make_locator = |provider:external_cas_assets::scan::Provider| -> Result<Vec<u8>, String> {
            let (package, entry) = match &namespace {
                Some(namespace) => Some((
                    catalog
                        .packages
                        .get(provider.package_index)
                        .ok_or("Trait cache provider package missing")?,
                    namespace
                        .entry(provider)
                        .ok_or("Trait cache authenticated provider entry missing")?,
                )),
                None => catalog.provider(provider),
            }
            .ok_or("Trait cache provider locator missing")?;
            if entry.key != record.key || entry.deleted() {
                return Err("Trait cache selected/comparison entry changed".into());
            }
            locator(&SourcePin {
                key: record.key.to_string(),
                provider_path: package.path.clone(),
                ordinal: entry.ordinal,
                index_sha256: crate::hash_string(&package.index_sha256),
                payload_sha256: "00".repeat(32),
            })
        };
        let selected = record
            .pin
            .as_ref()
            .ok_or("Trait cache live source pin absent")?;
        if locator(selected)? != make_locator(expected)? {
            return Err("Trait cache resolved source winner changed".into());
        }
        let compared: Vec<_> = if resolution.selected.is_some() {
            vec![expected]
        } else {
            resolution
                .candidates
                .iter()
                .map(|candidate| candidate.provider)
                .collect()
        };
        let highest = resolution
            .candidates
            .iter()
            .filter_map(|candidate| candidate.priority)
            .max();
        for provider in compared {
            let key = make_locator(provider)?;
            let pin = pins
                .get(&key)
                .ok_or("Trait cache complete comparison source pin absent")?;
            if resolution.selected.is_none()
                && resolution.candidates.iter().any(|candidate| {
                    candidate.provider == provider && candidate.priority == highest
                })
                && pin.payload_sha256 != selected.payload_sha256
            {
                return Err("Trait cache highest-priority comparison hashes differ".into());
            }
            seen.insert(key);
        }
    }
    if providers != snapshot.provider_locators || seen.len() != pins.len() {
        return Err("Trait cache provider count/comparison pin coverage differs".into());
    }
    if let Some(error) = catalog.cached_error() {
        return Err(error.to_string());
    }
    check(cancel)
}
pub(crate) fn encode(
    binding: &Binding,
    snapshot: &TraitRegistrySnapshot,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    check(cancel)?;
    if binding.codec_version != VERSION
        || !snapshot.source_qualified
        || !snapshot.classification_complete
        || !snapshot.full_coverage
        || !snapshot.issues.is_empty()
        || snapshot.records.len() != snapshot.unique_keys
        || snapshot.records.is_empty()
        || snapshot.records.len() > MAX_KEYS
        || snapshot.source_pins.len() > MAX_PINS
        || snapshot.source_identity.as_deref() != Some(&crate::hash_string(&binding.source_sha256))
    {
        return Err("Trait cache accepts only the complete original qualified registry".into());
    }
    let pin_size = |pin: &SourcePin| -> Result<usize, String> {
        Ok(88
            + pin
                .provider_path
                .to_str()
                .ok_or("Trait cache non-Unicode source path")?
                .len())
    };
    let mut estimated = 68usize;
    for pin in &snapshot.source_pins {
        estimated = estimated
            .checked_add(pin_size(pin)?)
            .ok_or("Trait cache encoded extent overflow")?;
    }
    for record in &snapshot.records {
        let size = if record.state == TraitState::Deleted {
            9
        } else {
            37usize
                .checked_add(pin_size(
                    record
                        .pin
                        .as_ref()
                        .ok_or("Trait cache selected pin absent")?,
                )?)
                .and_then(|value| {
                    value.checked_add(record.original_bytes.as_ref().map_or(0, |raw| raw.len()))
                })
                .ok_or("Trait cache encoded extent overflow")?
        };
        estimated = estimated
            .checked_add(size)
            .ok_or("Trait cache encoded extent overflow")?;
    }
    if estimated > MAX_ROW {
        return Err("Trait cache encoded row budget".into());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(estimated)
        .map_err(|_| "Trait cache encoding allocation unavailable")?;
    out.extend(MAGIC);
    out.extend(VERSION.to_le_bytes());
    out.extend(binding.key()?);
    put_u32(&mut out, snapshot.records.len())?;
    put_u32(&mut out, snapshot.source_pins.len())?;
    out.extend((snapshot.provider_locators as u64).to_le_bytes());
    out.extend(snapshot.source_bytes_read.to_le_bytes());
    for pin in &snapshot.source_pins {
        check(cancel)?;
        write_pin(&mut out, pin)?;
        if out.len() > MAX_ROW {
            return Err("Trait cache row bound".into());
        }
    }
    let pins = snapshot
        .source_pins
        .iter()
        .map(pin_identity)
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut previous = None;
    for record in &snapshot.records {
        check(cancel)?;
        if previous.is_some_and(|key| key >= record.key)
            || record.key.type_id != available_traits::TRAIT_TYPE
            || record.key.group_id != available_traits::TRAIT_GROUP
            || record.issue.is_some()
        {
            return Err("Trait cache record namespace/order/issue".into());
        }
        previous = Some(record.key);
        out.extend(record.key.instance_id.to_le_bytes());
        match record.state {
            TraitState::Deleted => {
                if record.pin.is_some()
                    || record.trait_type.is_some()
                    || record.original_bytes.is_some()
                    || record.document.is_some()
                    || record.row_source_offset.is_some()
                    || record.source_bytes != 0
                {
                    return Err("Trait cache deleted record has payload".into());
                }
                out.push(2);
            }
            TraitState::Personality | TraitState::OtherType => {
                let typ = record
                    .trait_type
                    .ok_or("Trait cache missing classification")?;
                let personality = record.state == TraitState::Personality;
                if personality != (typ == 0) {
                    return Err("Trait cache classification differs".into());
                }
                out.push(if personality { 0 } else { 1 });
                out.extend(typ.to_le_bytes());
                let pin = record
                    .pin
                    .as_ref()
                    .ok_or("Trait cache missing selected pin")?;
                if pin.key != record.key.to_string() || !pins.contains(&pin_identity(pin)?) {
                    return Err(
                        "Trait cache selected pin missing from complete comparison evidence".into(),
                    );
                }
                write_pin(&mut out, pin)?;
                put_u32(&mut out, record.source_bytes)?;
                put_u32(
                    &mut out,
                    record
                        .row_source_offset
                        .ok_or("Trait cache missing row extent")?,
                )?;
                put_u32(
                    &mut out,
                    record.display_override_count.unwrap_or(u32::MAX as usize),
                )?;
                put_u32(&mut out, record.condition_vector_columns)?;
                let raw = record
                    .original_bytes
                    .as_deref()
                    .ok_or("Trait cache live classification raw absent")?;
                if raw.len() != record.source_bytes
                    || raw.len() > MAX_RAW
                    || hash(raw) != hex_hash(&pin.payload_sha256)?
                {
                    return Err("Trait cache original raw hash/size differs".into());
                }
                put_u32(&mut out, raw.len())?;
                out.extend(raw);
                if personality != record.document.is_some() {
                    return Err("Trait cache live parsed-document retention differs".into());
                }
            }
            _ => return Err("Trait cache incomplete source record".into()),
        }
        if out.len() > MAX_ROW {
            return Err("Trait cache row bound".into());
        }
    }
    // Reparse/reclassify our own representation before committing it.
    decode_with_budget(
        binding,
        &out,
        cancel,
        available_traits::MEMORY_BUDGET.saturating_sub(snapshot.retained_bytes_conservative),
    )?;
    Ok(out)
}
pub(crate) fn decode(
    binding: &Binding,
    raw: &[u8],
    cancel: &AtomicBool,
) -> Result<Unqualified, String> {
    decode_with_budget(binding, raw, cancel, available_traits::MEMORY_BUDGET)
}
fn decode_with_budget(
    binding: &Binding,
    raw: &[u8],
    cancel: &AtomicBool,
    budget: usize,
) -> Result<Unqualified, String> {
    let start = Instant::now();
    check(cancel)?;
    if binding.codec_version != VERSION || raw.len() > MAX_ROW {
        return Err("Trait cache row bound".into());
    }
    let mut r = Reader {
        raw,
        pos: 0,
        owned: raw.len(),
        limit: budget.min(available_traits::MEMORY_BUDGET),
    };
    r.charge(0)?;
    if r.take(8)? != MAGIC || r.u32()? != VERSION as usize || r.take(32)? != binding.key()? {
        return Err("Trait cache format/build/source binding differs".into());
    }
    let count = r.u32()?;
    let pin_count = r.u32()?;
    let provider_locators = usize::try_from(r.u64()?).map_err(|_| "Trait cache provider extent")?;
    let source_bytes_read = r.u64()?;
    if count == 0
        || count > MAX_KEYS
        || pin_count > MAX_PINS
        || provider_locators < count
        || provider_locators > MAX_PINS
    {
        return Err("Trait cache registry count bound".into());
    }
    r.charge(
        count * std::mem::size_of::<TraitRegistryRecord>()
            + pin_count * std::mem::size_of::<SourcePin>(),
    )?;
    let mut source_pins = Vec::with_capacity(pin_count);
    for _ in 0..pin_count {
        check(cancel)?;
        source_pins.push(r.pin()?)
    }
    let mut pins = BTreeSet::new();
    for pin in &source_pins {
        let identity = pin_identity(pin)?;
        r.charge(identity.capacity().saturating_add(128))?;
        if !pins.insert(identity) {
            return Err("Trait cache duplicate comparison pin".into());
        }
    }
    let mut records = Vec::with_capacity(count);
    let mut previous = None;
    let mut retained_raw_bytes = 0usize;
    let mut peak = r.owned;
    for _ in 0..count {
        check(cancel)?;
        let key = ResourceKey::new(
            available_traits::TRAIT_TYPE,
            available_traits::TRAIT_GROUP,
            r.u64()?,
        );
        if previous.is_some_and(|old| old >= key) {
            return Err("Trait cache repeated/unsorted record key".into());
        }
        previous = Some(key);
        let state = r.u8()?;
        let mut record = TraitRegistryRecord {
            key,
            trait_type: None,
            state: TraitState::Deleted,
            pin: None,
            row_source_offset: None,
            original_bytes: None,
            document: None,
            source_bytes: 0,
            display_override_count: None,
            condition_vector_columns: 0,
            issue: None,
        };
        if state != 2 {
            if state > 1 {
                return Err("Trait cache unknown record state".into());
            }
            let typ = i64::from_le_bytes(r.take(8)?.try_into().unwrap());
            if (typ == 0) != (state == 0) {
                return Err("Trait cache invalid trait classification".into());
            }
            let pin = r.pin()?;
            if pin.key != key.to_string() || !pins.contains(&pin_identity(&pin)?) {
                return Err("Trait cache selected pin differs from complete evidence".into());
            }
            let source_bytes = r.u32()?;
            let offset = r.u32()?;
            let overrides = match r.u32()? {
                value if value == u32::MAX as usize => None,
                value => Some(value),
            };
            let conditions = r.u32()?;
            if source_bytes > MAX_RAW
                || offset.checked_add(192).is_none_or(|end| end > source_bytes)
                || overrides.is_some_and(|value| value > 100000)
                || conditions > 100000
            {
                return Err("Trait cache source row extent/metadata bound".into());
            }
            record.trait_type = Some(typ);
            record.row_source_offset = Some(offset);
            record.source_bytes = source_bytes;
            record.display_override_count = overrides;
            record.condition_vector_columns = conditions;
            record.state = if state == 0 {
                TraitState::Personality
            } else {
                TraitState::OtherType
            };
            {
                let n = r.u32()?;
                if n != source_bytes {
                    return Err("Trait cache live classification raw size differs".into());
                }
                r.charge(n + 64)?;
                let bytes = r.take(n)?;
                if hash(bytes) != hex_hash(&pin.payload_sha256)? {
                    return Err("Trait cache live classification raw hash differs".into());
                }
                let (document, charge) = parse_simdata_with_budget_and_usage(
                    bytes,
                    cancel,
                    r.limit.saturating_sub(r.owned),
                )?;
                peak = peak.max(r.owned.saturating_add(charge));
                if state == 0 {
                    r.charge(charge)?;
                }
                if available_traits::classify(&document, bytes)? != (typ, offset) {
                    return Err("Trait cache reparsed live classification/offset differs".into());
                }
                let actual_conditions = document
                    .schemas
                    .iter()
                    .flat_map(|schema| &schema.columns)
                    .filter(|column| column.name == "condition_vectors")
                    .count();
                let actual_overrides = if let [(_, root)] = document.instances.as_slice() {
                    match root.field("display_overrides")? {
                        Some(DataValue::Vector(values)) => Some(values.len()),
                        _ => None,
                    }
                } else {
                    None
                };
                if actual_overrides != overrides || actual_conditions != conditions {
                    return Err("Trait cache reparsed source observations differ".into());
                }
                retained_raw_bytes += n + 64;
                record.original_bytes = Some(Arc::from(bytes));
                if state == 0 {
                    record.document = Some(Arc::new(document));
                }
            }
            record.pin = Some(pin);
        }
        records.push(record);
    }
    if r.pos != raw.len() {
        return Err("Trait cache trailing bytes".into());
    }
    let owned = r.owned;
    Ok(Unqualified {
        binding: binding.clone(),
        snapshot: TraitRegistrySnapshot {
            source_identity: Some(crate::hash_string(&binding.source_sha256)),
            records,
            source_pins,
            provider_locators,
            unique_keys: count,
            source_qualified: false,
            classification_complete: false,
            full_coverage: false,
            source_bytes_read,
            retained_raw_bytes,
            retained_bytes_conservative: owned,
            peak_owned_bytes_conservative: peak.max(owned),
            memory_budget: available_traits::MEMORY_BUDGET,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
            issues: Vec::new(),
        },
    })
}

fn schema(connection: &Connection) -> Result<(), String> {
    let application: i32 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let version: i32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if application != APPLICATION_ID || version != VERSION as i32 {
        return Err("Trait registry cache application/schema unsupported".into());
    }
    let objects: Vec<(String, String)> = connection
        .prepare("SELECT type,name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
        .map_err(|e| e.to_string())?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if objects != vec![("table".into(), "trait_registry".into())] {
        return Err("Trait registry cache schema objects differ".into());
    }
    let columns: Vec<(String, String, i32, i32)> = connection
        .prepare("PRAGMA table_xinfo(trait_registry)")
        .map_err(|e| e.to_string())?
        .query_map([], |row| {
            Ok((row.get(1)?, row.get(2)?, row.get(3)?, row.get(5)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if columns
        != vec![
            ("key".into(), "BLOB".into(), 1, 1),
            ("created_ms".into(), "INTEGER".into(), 1, 0),
            ("payload".into(), "BLOB".into(), 1, 0),
            ("digest".into(), "BLOB".into(), 1, 0),
        ]
    {
        return Err("Trait registry cache columns differ".into());
    }
    Ok(())
}
pub(crate) fn load(
    path: &Path,
    binding: &Binding,
    cancel: &AtomicBool,
) -> Result<Option<Unqualified>, String> {
    check(cancel)?;
    if !path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "trusted_schema", false)
        .map_err(|e| e.to_string())?;
    schema(&connection)?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|e| e.to_string())?;
    let key = binding.key()?;
    let lengths:Option<(i64,i64,String,String)>=transaction.query_row("SELECT length(payload),length(digest),typeof(payload),typeof(digest) FROM trait_registry WHERE key=?1",[key.as_slice()],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional().map_err(|e|e.to_string())?;
    let Some((length, digest_length, payload_type, digest_type)) = lengths else {
        return Ok(None);
    };
    if length < 24
        || length > MAX_ROW as i64
        || digest_length != 32
        || payload_type != "blob"
        || digest_type != "blob"
    {
        return Err("Trait registry stored row length/type exceeds budget".into());
    }
    let (payload, digest): (Vec<u8>, Vec<u8>) = transaction
        .query_row(
            "SELECT payload,digest FROM trait_registry WHERE key=?1",
            [key.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    check(cancel)?;
    if payload.len() != length as usize || digest.as_slice() != hash(&payload) {
        return Err("Trait registry stored row digest differs".into());
    }
    decode(binding, &payload, cancel).map(Some)
}
pub(crate) fn put(
    path: &Path,
    binding: &Binding,
    payload: &[u8],
    cancel: &AtomicBool,
) -> Result<(), String> {
    put_with_hook(path, binding, payload, cancel, || {})
}
fn put_with_hook(
    path: &Path,
    binding: &Binding,
    payload: &[u8],
    cancel: &AtomicBool,
    before_commit: impl FnOnce(),
) -> Result<(), String> {
    check(cancel)?;
    if payload.len() > MAX_ROW {
        return Err("Trait registry row write budget".into());
    }
    safe_write_path(path, binding)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?
    }
    safe_write_path(path, binding)?;
    let created = match std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => {
            drop(file);
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error.to_string()),
    };
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "trusted_schema", false)
        .map_err(|e| e.to_string())?;
    if !created {
        schema(&connection)?
    } else {
        connection.execute_batch(&format!("BEGIN IMMEDIATE;PRAGMA application_id={APPLICATION_ID};PRAGMA user_version={VERSION};CREATE TABLE trait_registry(key BLOB PRIMARY KEY NOT NULL,created_ms INTEGER NOT NULL,payload BLOB NOT NULL,digest BLOB NOT NULL) WITHOUT ROWID;COMMIT;")).map_err(|e|e.to_string())?;
    }
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|e| e.to_string())?;
    let page_size: i64 = connection
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if page_size <= 0 {
        return Err("Trait registry database page size differs".into());
    }
    connection
        .pragma_update(
            None,
            "max_page_count",
            (MAX_DB_BYTES + 8 * 1024 * 1024) / page_size,
        )
        .map_err(|e| e.to_string())?;
    connection
        .pragma_update(None, "journal_size_limit", MAX_ROW as i64 + 65536)
        .map_err(|e| e.to_string())?;
    let transaction = connection.transaction().map_err(|e| e.to_string())?;
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis(),
    )
    .map_err(|e| e.to_string())?;
    let key = binding.key()?;
    // Free owned rows before allocating the replacement so steady-state DB
    // pages can be reused. The old row/evictions survive any rolled-back write.
    transaction
        .execute("DELETE FROM trait_registry WHERE key=?1", [key.as_slice()])
        .map_err(|e| e.to_string())?;
    loop {
        check(cancel)?;
        let (count, bytes): (i64, i64) = transaction
            .query_row(
                "SELECT count(*),coalesce(sum(length(payload)),0) FROM trait_registry",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        if count < MAX_ROWS && bytes.saturating_add(payload.len() as i64) <= MAX_DB_BYTES {
            break;
        }
        transaction.execute("DELETE FROM trait_registry WHERE key=(SELECT key FROM trait_registry ORDER BY created_ms,key LIMIT 1)",[]).map_err(|e|e.to_string())?;
    }
    transaction
        .execute(
            "INSERT INTO trait_registry(key,created_ms,payload,digest) VALUES(?1,?2,?3,?4)",
            params![key.as_slice(), now, payload, hash(payload).as_slice()],
        )
        .map_err(|e| e.to_string())?;
    before_commit();
    check(cancel)?;
    transaction.commit().map_err(|e| e.to_string())?;
    Ok(())
}
fn resolved_new_path(path: &Path) -> Result<PathBuf, String> {
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
        || (!path.is_absolute()
            && path
                .components()
                .any(|part| matches!(part, std::path::Component::Prefix(_))))
    {
        return Err(
            "Trait registry cache path has ambiguous parent/drive-relative components".into(),
        );
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let mut parent = absolute.as_path();
    let mut suffix = Vec::new();
    while !parent.exists() {
        suffix.push(
            parent
                .file_name()
                .ok_or("Trait registry cache path extent")?
                .to_os_string(),
        );
        parent = parent.parent().ok_or("Trait registry cache path parent")?;
    }
    let mut resolved = parent.canonicalize().map_err(|e| e.to_string())?;
    for piece in suffix.into_iter().rev() {
        resolved.push(piece);
    }
    Ok(resolved)
}
fn safe_write_path(path: &Path, binding: &Binding) -> Result<(), String> {
    if !path.extension().is_some_and(|value| {
        value.eq_ignore_ascii_case("sqlite3") || value.eq_ignore_ascii_case("db")
    }) {
        return Err("Trait registry cache path is not a private database".into());
    }
    let resolved = resolved_new_path(path)?;
    for root in &binding.protected_roots {
        let root = resolved_new_path(root)?;
        if resolved.starts_with(root) {
            return Err(
                "Trait registry cache cannot write inside installed game or selected asset roots"
                    .into(),
            );
        }
    }
    Ok(())
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Status {
    pub phase: String,
    pub bytes: usize,
    pub elapsed_ms: f64,
    pub issue: Option<String>,
}
/// Own this guard for the source generation's lifetime. Closing/replacing the
/// app requests cancellation; SQLite rollback completes on the worker thread.
pub(crate) struct Publisher {
    cancel: Arc<AtomicBool>,
    status: Arc<std::sync::Mutex<Status>>,
}
impl Publisher {
    pub(crate) fn start(
        path: PathBuf,
        binding: Binding,
        snapshot: Arc<TraitRegistrySnapshot>,
        repaint: Option<eframe::egui::Context>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let status = Arc::new(std::sync::Mutex::new(Status {
            phase: "queued".into(),
            ..Status::default()
        }));
        let worker_cancel = cancel.clone();
        let worker_status = status.clone();
        let result = std::thread::Builder::new()
            .name("external-cas-trait-write".into())
            .spawn(move || {
                let start = Instant::now();
                if let Ok(mut state) = worker_status.lock() {
                    state.phase = "encoding".into()
                }
                let result = encode(&binding, &snapshot, &worker_cancel).and_then(|bytes| {
                    check(&worker_cancel)?;
                    if let Ok(mut state) = worker_status.lock() {
                        state.phase = "writing".into();
                        state.bytes = bytes.len()
                    }
                    put(&path, &binding, &bytes, &worker_cancel).map(|()| bytes.len())
                });
                if let Ok(mut state) = worker_status.lock() {
                    state.elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
                    match result {
                        Ok(bytes) => {
                            state.phase = "complete".into();
                            state.bytes = bytes;
                        }
                        Err(error) => {
                            state.phase = if worker_cancel.load(Ordering::Relaxed) {
                                "cancelled"
                            } else {
                                "unavailable"
                            }
                            .into();
                            state.issue = Some(error)
                        }
                    }
                }
                if let Some(context) = repaint {
                    context.request_repaint()
                }
            });
        if let Err(error) = result {
            if let Ok(mut state) = status.lock() {
                state.phase = "unavailable".into();
                state.issue = Some(format!("Trait cache worker could not start: {error}"))
            }
        }
        Self { cancel, status }
    }
    pub(crate) fn snapshot(&self) -> Option<Status> {
        self.status.try_lock().ok().map(|state| state.clone())
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FixtureRecord {
        key: ResourceKey,
        trait_type: Option<i64>,
        state: String,
        pin: Option<SourcePin>,
        row_source_offset: Option<usize>,
        source_bytes: usize,
        display_override_count: Option<usize>,
        condition_vector_columns: usize,
        issue: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FixtureSnapshot {
        source_identity: Option<String>,
        records: Vec<FixtureRecord>,
        source_pins: Vec<SourcePin>,
        provider_locators: usize,
        unique_keys: usize,
        source_qualified: bool,
        classification_complete: bool,
        full_coverage: bool,
        source_bytes_read: u64,
        retained_raw_bytes: usize,
        retained_bytes_conservative: usize,
        peak_owned_bytes_conservative: usize,
        memory_budget: usize,
        elapsed_ms: f64,
        issues: Vec<String>,
    }
    // Explicit private test evidence only, never a production trust boundary.
    fn snapshot_fixture(path: &Path, cancel: &AtomicBool) -> TraitRegistrySnapshot {
        let bytes = std::fs::read(path.join("snapshot.json")).unwrap();
        assert!(bytes.len() < 16 * 1024 * 1024);
        let stored: FixtureSnapshot = serde_json::from_slice(&bytes).unwrap();
        let mut records = Vec::new();
        for row in stored.records {
            let state = match row.state.as_str() {
                "Personality" => TraitState::Personality,
                "OtherType" => TraitState::OtherType,
                "Deleted" => TraitState::Deleted,
                other => panic!("Unqualified fixture state {other}"),
            };
            let raw = if state == TraitState::Deleted {
                None
            } else {
                let raw =
                    std::fs::read(path.join(format!("trait-{:016x}.bin", row.key.instance_id)))
                        .unwrap();
                assert_eq!(raw.len(), row.source_bytes);
                assert_eq!(
                    hash(&raw),
                    hex_hash(&row.pin.as_ref().unwrap().payload_sha256).unwrap()
                );
                Some(Arc::<[u8]>::from(raw))
            };
            let document = if state == TraitState::Personality {
                Some(Arc::new(
                    parse_simdata_with_budget_and_usage(
                        raw.as_deref().unwrap(),
                        cancel,
                        16 * 1024 * 1024,
                    )
                    .unwrap()
                    .0,
                ))
            } else {
                None
            };
            records.push(TraitRegistryRecord {
                key: row.key,
                trait_type: row.trait_type,
                state,
                pin: row.pin,
                row_source_offset: row.row_source_offset,
                original_bytes: raw,
                document,
                source_bytes: row.source_bytes,
                display_override_count: row.display_override_count,
                condition_vector_columns: row.condition_vector_columns,
                issue: row.issue,
            });
        }
        TraitRegistrySnapshot {
            source_identity: stored.source_identity,
            records,
            source_pins: stored.source_pins,
            provider_locators: stored.provider_locators,
            unique_keys: stored.unique_keys,
            source_qualified: stored.source_qualified,
            classification_complete: stored.classification_complete,
            full_coverage: stored.full_coverage,
            source_bytes_read: stored.source_bytes_read,
            retained_raw_bytes: stored.retained_raw_bytes,
            retained_bytes_conservative: stored.retained_bytes_conservative,
            peak_owned_bytes_conservative: stored.peak_owned_bytes_conservative,
            memory_budget: stored.memory_budget,
            elapsed_ms: stored.elapsed_ms,
            issues: stored.issues,
        }
    }
    fn put32(raw: &mut [u8], at: usize, value: u32) {
        raw[at..at + 4].copy_from_slice(&value.to_le_bytes())
    }
    fn pointer(raw: &mut [u8], at: usize, target: usize) {
        put32(raw, at, (target as i32 - at as i32) as u32)
    }
    fn raw_trait() -> Vec<u8> {
        let mut raw = vec![0; 768];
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
        pointer(&mut raw, 96, 544);
        put32(&mut raw, 104, 7);
        put32(&mut raw, 108, 192);
        pointer(&mut raw, 112, 128);
        put32(&mut raw, 116, 4);
        for (i, (name, typ, offset)) in [
            ("trait_type", 8u16, 176),
            ("icon", 19, 120),
            ("display_overrides", 14, 100),
            ("future_unrecognized", 6, 28),
        ]
        .into_iter()
        .enumerate()
        {
            let p = 128 + i * 20;
            let n = 576 + i * 40;
            pointer(&mut raw, p, n);
            raw[p + 8..p + 10].copy_from_slice(&typ.to_le_bytes());
            put32(&mut raw, p + 12, offset);
            raw[n..n + name.len()].copy_from_slice(name.as_bytes())
        }
        raw[512..522].copy_from_slice(b"own_trait\0");
        raw[544..550].copy_from_slice(b"Trait\0");
        put32(&mut raw, 256 + 100, i32::MIN as u32);
        raw[256 + 28..256 + 32].copy_from_slice(&[0xfe, 0xa1, 0x21, 0x7f]);
        raw
    }
    fn fixture() -> (Binding, TraitRegistrySnapshot) {
        let cancel = AtomicBool::new(false);
        let raw = raw_trait();
        let (document, _) =
            parse_simdata_with_budget_and_usage(&raw, &cancel, 1024 * 1024).unwrap();
        assert_eq!(
            available_traits::classify(&document, &raw).unwrap(),
            (0, 256)
        );
        let binding = Binding {
            application_sha256: [1; 32],
            source_sha256: [2; 32],
            scope_sha256: [3; 32],
            protected_roots: vec!["private-own-asset-root".into()],
            codec_version: VERSION,
        };
        let key = ResourceKey::new(
            available_traits::TRAIT_TYPE,
            available_traits::TRAIT_GROUP,
            7,
        );
        let pin = SourcePin {
            key: key.to_string(),
            provider_path: "own_fixture.package".into(),
            ordinal: 5,
            index_sha256: "ab".repeat(32),
            payload_sha256: crate::hash_string(&hash(&raw)),
        };
        let second = SourcePin {
            key: ResourceKey::new(key.type_id, key.group_id, 9).to_string(),
            ordinal: 6,
            payload_sha256: {
                let mut raw = raw_trait();
                raw[256 + 176..256 + 184].copy_from_slice(&6i64.to_le_bytes());
                crate::hash_string(&hash(&raw))
            },
            ..pin.clone()
        };
        let records = vec![
            TraitRegistryRecord {
                key,
                trait_type: Some(0),
                state: TraitState::Personality,
                pin: Some(pin.clone()),
                row_source_offset: Some(256),
                original_bytes: Some(Arc::from(raw)),
                document: Some(Arc::new(document)),
                source_bytes: 768,
                display_override_count: Some(0),
                condition_vector_columns: 0,
                issue: None,
            },
            TraitRegistryRecord {
                key: ResourceKey::new(key.type_id, key.group_id, 9),
                trait_type: Some(6),
                state: TraitState::OtherType,
                pin: Some(second.clone()),
                row_source_offset: Some(256),
                original_bytes: Some(Arc::from({
                    let mut raw = raw_trait();
                    raw[256 + 176..256 + 184].copy_from_slice(&6i64.to_le_bytes());
                    raw
                })),
                document: None,
                source_bytes: 768,
                display_override_count: Some(0),
                condition_vector_columns: 0,
                issue: None,
            },
            TraitRegistryRecord {
                key: ResourceKey::new(key.type_id, key.group_id, 11),
                trait_type: None,
                state: TraitState::Deleted,
                pin: None,
                row_source_offset: None,
                original_bytes: None,
                document: None,
                source_bytes: 0,
                display_override_count: None,
                condition_vector_columns: 0,
                issue: None,
            },
        ];
        (
            binding,
            TraitRegistrySnapshot {
                source_identity: Some("02".repeat(32)),
                records,
                source_pins: vec![pin, second],
                provider_locators: 3,
                unique_keys: 3,
                source_qualified: true,
                classification_complete: true,
                full_coverage: true,
                source_bytes_read: 1536,
                retained_raw_bytes: 832,
                retained_bytes_conservative: 16384,
                peak_owned_bytes_conservative: 32768,
                memory_budget: available_traits::MEMORY_BUDGET,
                elapsed_ms: 1.,
                issues: Vec::new(),
            },
        )
    }
    fn test_path(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target-fixtures")
            .join(format!(
                "trait-disk-{name}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("own-cache.sqlite3")
    }
    #[test]
    fn roundtrip_is_unqualified_until_fresh_proof_and_preserves_original_unknown_bytes() {
        let cancel = AtomicBool::new(false);
        let (binding, snapshot) = fixture();
        let raw = encode(&binding, &snapshot, &cancel).unwrap();
        let decoded = decode(&binding, &raw, &cancel).unwrap();
        assert!(decoded.snapshot().personality_ids().is_err());
        assert!(!decoded.snapshot().source_qualified);
        assert!(!decoded.snapshot().classification_complete);
        let observed = decoded.snapshot().records[0].document.as_ref().unwrap();
        assert_eq!(
            serde_json::to_vec(observed.as_ref()).unwrap(),
            serde_json::to_vec(snapshot.records[0].document.as_deref().unwrap()).unwrap()
        );
        assert_eq!(
            decoded.snapshot().records[0].original_bytes,
            snapshot.records[0].original_bytes
        );
        let mut called = false;
        let qualified = decoded
            .qualify(&binding, &cancel, |candidate| {
                called = true;
                assert_eq!(candidate.records.len(), 3);
                assert_eq!(candidate.source_pins.len(), 2);
                Ok(())
            })
            .unwrap();
        assert!(called);
        assert_eq!(qualified.personality_ids().unwrap(), vec![7]);
        assert!(
            decode(&binding, &raw, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, |_| Err("pending writer".into()))
                .is_err()
        );
        let mut wrong = binding.clone();
        wrong.source_sha256[0] ^= 1;
        assert!(decode(&wrong, &raw, &cancel).is_err());
        wrong = binding.clone();
        wrong.scope_sha256[0] ^= 1;
        assert!(decode(&wrong, &raw, &cancel).is_err());
        wrong = binding.clone();
        wrong.application_sha256[0] ^= 1;
        assert!(decode(&wrong, &raw, &cancel).is_err());
    }
    #[test]
    fn bounded_codec_rejects_truncation_future_counts_mismatched_raw_and_false_completeness() {
        let cancel = AtomicBool::new(false);
        let (binding, mut snapshot) = fixture();
        let raw = encode(&binding, &snapshot, &cancel).unwrap();
        for end in [0, 8, 12, 40, 59, raw.len() - 1] {
            assert!(decode(&binding, &raw[..end], &cancel).is_err())
        }
        let mut bad = raw.clone();
        bad[8..12].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert!(decode(&binding, &bad, &cancel).is_err());
        bad = raw.clone();
        bad[44..48].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&binding, &bad, &cancel).is_err());
        bad = raw.clone();
        bad.push(0);
        assert!(decode(&binding, &bad, &cancel).is_err());
        snapshot.full_coverage = false;
        assert!(encode(&binding, &snapshot, &cancel).is_err());
        snapshot.full_coverage = true;
        snapshot.records[0].trait_type = Some(6);
        assert!(encode(&binding, &snapshot, &cancel).is_err());
        let (binding, mut snapshot) = fixture();
        snapshot.records[0].original_bytes = Some(Arc::from(vec![0; 768]));
        assert!(encode(&binding, &snapshot, &cancel).is_err());
        assert!(decode(&binding, &raw, &AtomicBool::new(true)).is_err());
    }
    #[test]
    fn sqlite_digest_rollback_future_and_unowned_database_are_safe_misses() {
        let cancel = AtomicBool::new(false);
        let (binding, snapshot) = fixture();
        let raw = encode(&binding, &snapshot, &cancel).unwrap();
        let path = test_path("guards");
        assert!(load(&path, &binding, &cancel).unwrap().is_none());
        put(&path, &binding, &raw, &cancel).unwrap();
        assert!(load(&path, &binding, &cancel).unwrap().is_some());
        let stopped = AtomicBool::new(false);
        assert!(
            put_with_hook(&path, &binding, &raw, &stopped, || stopped
                .store(true, Ordering::Relaxed))
            .is_err()
        );
        assert!(load(&path, &binding, &cancel).unwrap().is_some());
        let connection = Connection::open(&path).unwrap();
        connection
            .execute("UPDATE trait_registry SET digest=zeroblob(32)", [])
            .unwrap();
        assert!(load(&path, &binding, &cancel).is_err());
        connection
            .pragma_update(None, "user_version", VERSION + 1)
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(put(&path, &binding, &raw, &cancel).is_err());
        assert_eq!(before, std::fs::read(&path).unwrap());
        let unowned = test_path("unowned");
        std::fs::write(&unowned, b"private pre-existing user content").unwrap();
        assert!(put(&unowned, &binding, &raw, &cancel).is_err());
        assert_eq!(
            std::fs::read(&unowned).unwrap(),
            b"private pre-existing user content"
        );
    }
    #[test]
    fn cache_path_never_writes_assets_or_ambiguous_parent_targets() {
        let (binding, _) = fixture();
        let protected = test_path("protected").parent().unwrap().to_path_buf();
        let mut binding = binding;
        binding.protected_roots.push(protected.clone());
        assert!(safe_write_path(&protected.join("own-cache.sqlite3"), &binding).is_err());
        assert!(safe_write_path(Path::new("a/../own-cache.sqlite3"), &binding).is_err());
        assert!(safe_write_path(Path::new("not-a-database.package"), &binding).is_err());
    }
    #[test]
    fn publication_is_background_bounded_and_cancel_on_drop() {
        let (binding, snapshot) = fixture();
        let path = test_path("background");
        let publisher = Publisher::start(path.clone(), binding.clone(), Arc::new(snapshot), None);
        let start = Instant::now();
        loop {
            let state = publisher.snapshot().unwrap();
            if state.phase == "complete" {
                assert!(state.bytes > 0);
                break;
            }
            assert_ne!(state.phase, "unavailable", "{:?}", state.issue);
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(publisher);
        assert!(
            load(&path, &binding, &AtomicBool::new(false))
                .unwrap()
                .is_some()
        );
    }

    #[cfg(windows)]
    #[test]
    fn decoded_registry_cannot_cross_pending_writers_new_providers_or_same_time_rewrites() {
        fn package(key: ResourceKey, payload: &[u8], deleted: bool) -> Vec<u8> {
            let mut raw = vec![0; 96];
            raw[..4].copy_from_slice(b"DBPF");
            put32(&mut raw, 4, 2);
            put32(&mut raw, 8, 1);
            put32(&mut raw, 36, 1);
            raw.extend(payload);
            let at = raw.len() as u32;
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
                index.extend(word.to_le_bytes())
            }
            index.extend(if deleted { 0xffe0u16 } else { 0 }.to_le_bytes());
            index.extend(1u16.to_le_bytes());
            put32(&mut raw, 44, index.len() as u32);
            put32(&mut raw, 64, at);
            raw.extend(index);
            raw
        }
        let parent = test_path("live-source-guards")
            .parent()
            .unwrap()
            .to_path_buf();
        let game = parent.join("OwnGame");
        let client = game.join("Data/Client");
        let simulation = game.join("Data/Simulation");
        std::fs::create_dir_all(&client).unwrap();
        std::fs::create_dir_all(&simulation).unwrap();
        let config = client.join("Resource.cfg");
        std::fs::write(
            &config,
            "Priority 100\nPackedFile own-*.package\nPriority 50\nPackedFile lower-*.package\n",
        )
        .unwrap();
        std::fs::write(simulation.join("Resource.cfg"), "").unwrap();
        for (id, typ) in [(7, 0i64), (9, 6), (11, 0)] {
            let key = ResourceKey::new(
                available_traits::TRAIT_TYPE,
                available_traits::TRAIT_GROUP,
                id,
            );
            let mut raw = raw_trait();
            raw[256 + 176..256 + 184].copy_from_slice(&typ.to_le_bytes());
            std::fs::write(
                client.join(format!("own-{id}.package")),
                package(key, if id == 11 { &[] } else { &raw }, id == 11),
            )
            .unwrap();
        }
        let key = ResourceKey::new(
            available_traits::TRAIT_TYPE,
            available_traits::TRAIT_GROUP,
            7,
        );
        std::fs::write(
            client.join("own-7-copy.package"),
            package(key, &raw_trait(), false),
        )
        .unwrap();
        std::fs::write(
            client.join("lower-9.package"),
            package(
                ResourceKey::new(key.type_id, key.group_id, 9),
                &raw_trait(),
                false,
            ),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let scope = GameInstallScope::discover(&game).unwrap();
        let eager = Catalog::scan_roots(&scope.package_paths(), &cancel, |_| {}).unwrap();
        let mut cache = external_cas_catalog_cache::CatalogCache::open(
            parent.join("own-source-catalog.sqlite3"),
        )
        .unwrap();
        cache
            .publish_resource_catalog(&eager, &cancel, |_| {})
            .unwrap();
        let catalog = cache
            .try_load_resource_catalog(&scope.package_paths(), &cancel, |_| {})
            .unwrap()
            .unwrap();
        let policy = scope.prepare(&catalog).unwrap();
        let namespace = catalog
            .authenticated_locator_namespace(
                available_traits::TRAIT_TYPE,
                Some(available_traits::TRAIT_GROUP),
                external_cas_assets::scan::LocatorLimits::default(),
                &cancel,
            )
            .unwrap()
            .unwrap();
        assert!(
            catalog
                .packages
                .iter()
                .all(|package| !package.entries.is_hydrated())
        );
        let eager_policy = scope.prepare(&eager).unwrap();
        for key in namespace.keys() {
            assert_eq!(
                format!("{:?}", policy.resolve_namespace(key, &namespace).unwrap()),
                format!("{:?}", eager_policy.resolve_key(key))
            );
        }
        assert!(eager_policy.resolve_namespace(key, &namespace).is_err());
        assert_eq!(
            policy
                .resolve_namespace(ResourceKey::new(key.type_id, key.group_id, 11), &namespace)
                .unwrap()
                .state,
            EffectiveState::DeletedHighestPriority
        );
        assert_eq!(
            policy.resolve_namespace(key, &namespace).unwrap().state,
            EffectiveState::TiedHighestPriority
        );
        assert_eq!(
            policy
                .resolve_namespace(ResourceKey::new(key.type_id, key.group_id, 9), &namespace)
                .unwrap()
                .state,
            EffectiveState::UniqueHighestPriority
        );
        assert!(
            catalog
                .packages
                .iter()
                .all(|package| !package.entries.is_hydrated())
        );
        drop(namespace);
        let original = available_traits::load(&catalog, &policy, &cancel, |_| {}).unwrap();
        let binding = Binding::new(
            &scope,
            Vec::new(),
            catalog.authenticated_source_identity().unwrap(),
        )
        .unwrap();
        let bytes = encode(&binding, &original, &cancel).unwrap();
        let config_tokens = scope
            .configs
            .iter()
            .chain(scope.version_observation.iter())
            .map(|observation| {
                (
                    observation.path.clone(),
                    external_cas_assets::source_token::observe(&observation.path, &cancel).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let validate = |candidate: &TraitRegistrySnapshot| -> Result<(), String> {
            verify_inventory_projected(candidate, &catalog, &policy, &cancel)?;
            verify_inventory(candidate, &catalog, &policy, &cancel)?;
            scope.revalidate().map_err(|e| e.to_string())?;
            catalog
                .validate_cached_sources(&cancel)
                .map_err(|e| e.to_string())?;
            external_cas_assets::source_token::validate_all(&config_tokens, &cancel, |_, _| {})
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        decode(&binding, &bytes, &cancel)
            .unwrap()
            .qualify(&binding, &cancel, &validate)
            .unwrap();
        let package_path = client.join("own-7.package");
        let pending = std::fs::File::options()
            .write(true)
            .open(&package_path)
            .unwrap();
        assert!(
            decode(&binding, &bytes, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, &validate)
                .is_err(),
            "an unflushed package writer must prevent UI admission"
        );
        drop(pending);
        let pending = std::fs::File::options().write(true).open(&config).unwrap();
        assert!(
            decode(&binding, &bytes, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, &validate)
                .is_err(),
            "an unchanged but writable config must prevent UI admission"
        );
        drop(pending);
        let new = client.join("own-new-override.package");
        std::fs::write(
            &new,
            package(
                ResourceKey::new(
                    available_traits::TRAIT_TYPE,
                    available_traits::TRAIT_GROUP,
                    7,
                ),
                &raw_trait(),
                false,
            ),
        )
        .unwrap();
        assert!(
            decode(&binding, &bytes, &cancel)
                .unwrap()
                .qualify(&binding, &cancel, &validate)
                .is_err(),
            "new provider after decode must prevent UI admission"
        );
        // Do not delete the fixture provider to make a second check pass. A
        // fresh independent original package token proves restored timestamps.
        let old = external_cas_assets::source_token::observe(&package_path, &cancel).unwrap();
        let modified = std::fs::metadata(&package_path)
            .unwrap()
            .modified()
            .unwrap();
        let mut raw = std::fs::read(&package_path).unwrap();
        raw[96 + 256 + 28] ^= 1;
        std::fs::write(&package_path, raw).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&package_path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert!(
            external_cas_assets::source_token::validate_all(
                &[(package_path, old)],
                &cancel,
                |_, _| {}
            )
            .is_err()
        );
    }

    #[test]
    #[ignore = "Requires explicit private schema5 catalog/output and authorized installed sources"]
    fn actual_complete_registry_roundtrip_and_fresh_source_guard() {
        let db = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_REGISTRY_DB")
                .expect("explicit private schema5 catalog"),
        );
        let game = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_REGISTRY_GAME")
                .expect("explicit authorized game root"),
        );
        let output = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_DISK_OUTPUT")
                .expect("explicit new private output"),
        );
        let connection =
            Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            5,
            "never migrate the schema4 baseline"
        );
        drop(connection);
        std::fs::create_dir(&output).unwrap();
        let cancel = AtomicBool::new(false);
        let scope = GameInstallScope::discover(&game).unwrap();
        let cache = external_cas_catalog_cache::CatalogCache::open(&db).unwrap();
        let catalog = cache
            .try_load_resource_catalog(&scope.package_paths(), &cancel, |_| {})
            .unwrap()
            .expect("qualified private catalog generation");
        let policy = scope.prepare(&catalog).unwrap();
        let source_id = catalog
            .authenticated_source_identity_cancellable(&cancel)
            .unwrap()
            .unwrap();
        let binding = Binding::new(&scope, Vec::new(), source_id).unwrap();
        let config_tokens = scope
            .configs
            .iter()
            .chain(scope.version_observation.iter())
            .map(|observation| {
                (
                    observation.path.clone(),
                    external_cas_assets::source_token::observe(&observation.path, &cancel).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let start = Instant::now();
        let fixture_path =
            std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_DISK_FIXTURE").map(PathBuf::from);
        let original = match &fixture_path {
            Some(path) => snapshot_fixture(path, &cancel),
            None => available_traits::load(&catalog, &policy, &cancel, |_| {}).unwrap(),
        };
        let cold_ms = start.elapsed().as_secs_f64() * 1000.;
        let start = Instant::now();
        let payload = encode(&binding, &original, &cancel).unwrap();
        let encode_ms = start.elapsed().as_secs_f64() * 1000.;
        let path = output.join("own-trait-cache.sqlite3");
        put(&path, &binding, &payload, &cancel).unwrap();
        let start = Instant::now();
        let decoded = load(&path, &binding, &cancel).unwrap().unwrap();
        let disk_decode_ms = start.elapsed().as_secs_f64() * 1000.;
        assert!(!decoded.snapshot().full_coverage);
        assert!(decoded.snapshot().personality_ids().is_err());
        let start = Instant::now();
        let mut phases = BTreeMap::new();
        let restored = decoded
            .qualify(&binding, &cancel, |candidate| {
                let phase = Instant::now();
                verify_inventory(candidate, &catalog, &policy, &cancel)?;
                phases.insert("inventory", phase.elapsed().as_secs_f64() * 1000.);
                let keys = catalog.keys_matching(
                    available_traits::TRAIT_TYPE,
                    Some(available_traits::TRAIT_GROUP),
                    None,
                );
                assert_eq!(
                    keys,
                    candidate
                        .records
                        .iter()
                        .map(|record| record.key)
                        .collect::<Vec<_>>()
                );
                let phase = Instant::now();
                crate::library::verify_source_pins_in_catalog(
                    &candidate.source_pins,
                    &catalog,
                    &cancel,
                )?;
                phases.insert("fresh_payload_pins", phase.elapsed().as_secs_f64() * 1000.);
                let phase = Instant::now();
                scope.revalidate().map_err(|e| e.to_string())?;
                phases.insert("scope_config", phase.elapsed().as_secs_f64() * 1000.);
                let phase = Instant::now();
                catalog
                    .validate_cached_sources(&cancel)
                    .map_err(|e| e.to_string())?;
                external_cas_assets::source_token::validate_all(&config_tokens, &cancel, |_, _| {})
                    .map_err(|e| e.to_string())?;
                phases.insert(
                    "whole_generation_and_config_tokens",
                    phase.elapsed().as_secs_f64() * 1000.,
                );
                if catalog
                    .authenticated_source_identity_cancellable(&cancel)
                    .map_err(|e| e.to_string())?
                    != Some(source_id)
                {
                    return Err("Source identity changed".into());
                }
                Ok(())
            })
            .unwrap();
        let fresh_validation_ms = start.elapsed().as_secs_f64() * 1000.;
        assert_eq!(
            serde_json::to_value(&original.records).unwrap(),
            serde_json::to_value(&restored.records).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&original.source_pins).unwrap(),
            serde_json::to_value(&restored.source_pins).unwrap()
        );
        assert_eq!(
            original.personality_ids().unwrap(),
            restored.personality_ids().unwrap()
        );
        for (a, b) in original.records.iter().zip(&restored.records) {
            assert_eq!(a.original_bytes, b.original_bytes);
            assert_eq!(
                a.document
                    .as_deref()
                    .map(|v| serde_json::to_value(v).unwrap()),
                b.document
                    .as_deref()
                    .map(|v| serde_json::to_value(v).unwrap())
            )
        }
        let report = serde_json::json!({"kind":"actual-installed-source-component-roundtrip-not-app-startup","records":restored.records.len(),"personality":restored.personality_ids().unwrap().len(),"source_pins":restored.source_pins.len(),"deleted":restored.records.iter().filter(|r|r.state==TraitState::Deleted).count(),"payload_bytes":payload.len(),"fixture_path":fixture_path,"fixture_reconstruction_or_cold_registry_ms":cold_ms,"encode_ms":encode_ms,"disk_decode_ms":disk_decode_ms,"fresh_validation_ms":fresh_validation_ms,"fresh_validation_phases_ms":phases,"all_records_raw_documents_and_pins_equal":true,"source_id":crate::hash_string(&source_id)});
        std::fs::write(
            output.join("report.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        )
        .unwrap();
    }
}
