// SPDX-License-Identifier: GPL-3.0-or-later
//! Original source identity retained from before CASP metadata decoding.
use super::*;
use external_cas_assets::source_token::{self, SourceToken};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Serialize, Deserialize)]
struct StoredIdentity {
    format: u32,
    /// None explicitly requires fresh payload validation on every reuse. It
    /// does not give an unsupported filesystem NTFS identity semantics.
    token: Option<SourceToken>,
}
/// Capture BEFORE resource decoding, retain beside that immutable result, and
/// pass to bound publication. Fields cannot be refreshed by a queue/publisher.
#[derive(Clone)]
pub struct MetadataSourceEpoch {
    path: PathBuf,
    fingerprint: [u8; 32],
    identity: StoredIdentity,
}
impl MetadataSourceEpoch {
    pub fn capture(package: &PackageIndex, cancel: &AtomicBool) -> Result<Self> {
        cancelled(cancel)?;
        let _lease = SourceLease::acquire(&package.path)?;
        package.validate_memory_identity(cancel)?;
        Self::capture_under_lease(package, cancel)
    }
    pub(super) fn capture_under_lease(package: &PackageIndex, cancel: &AtomicBool) -> Result<Self> {
        cancelled(cancel)?;
        package.validate_memory_identity(cancel)?;
        let token = match source_token::observe(&package.path, cancel) {
            Ok(token) => Some(token),
            Err(external_cas_assets::Error::Unsupported(reason)) if reason.starts_with("source filesystem has no file USN query:") || reason == "persistent source change tokens are unavailable on this platform" || reason == "source has no positive journal change token" => None,
            // An open/unflushed writer or cancellation must never activate a
            // slower fallback that bypasses the original refusal.
            Err(error) => return Err(error.into()),
        };
        Ok(Self { path: package.path.clone(), fingerprint: scope::fingerprint_signature(&package.fingerprint()), identity: StoredIdentity { format: 1, token } })
    }
    pub fn has_change_token(&self) -> bool { self.identity.token.is_some() }
    pub(super) fn encoded(&self) -> Result<String> { Ok(serde_json::to_string(&self.identity)?) }
    pub(super) fn validate_under_lease(&self, package: &PackageIndex, cancel: &AtomicBool) -> Result<()> {
        cancelled(cancel)?;
        package.validate_memory_identity(cancel)?;
        if self.path != package.path || self.fingerprint != scope::fingerprint_signature(&package.fingerprint()) { return Err(Error::Asset(external_cas_assets::Error::Changed)); }
        if let Some(expected) = &self.identity.token {
            if source_token::observe(&package.path, cancel)? != *expected { return Err(Error::Asset(external_cas_assets::Error::Changed)); }
        }
        Ok(())
    }
    /// Final freshness fence for a token-supported source. Unsupported source
    /// filesystems additionally require validate_metadata's payload checks.
    pub fn validate_source(&self, package: &PackageIndex, cancel: &AtomicBool) -> Result<()> {
        let _lease = SourceLease::acquire(&package.path)?;
        self.validate_under_lease(package, cancel)?;
        if !self.has_change_token(){package.revalidate(cancel)?;}
        Ok(())
    }
    pub fn validate_metadata(&self, package: &PackageIndex, rows: &[CachedPart], unsupported: &[CachedUnsupported], cancel: &AtomicBool) -> Result<()> {
        let _lease = SourceLease::acquire(&package.path)?;
        self.validate_under_lease(package, cancel)?;
        if !self.has_change_token() { authenticate_payloads(package, rows, unsupported, cancel)?; }
        package.revalidate(cancel)?;
        self.validate_under_lease(package, cancel)
    }
    /// The slower fallback retains only compact payload pins, not a second
    /// copy of every parsed CASP. Use at the final browse publication fence.
    pub fn validate_payload_pins(&self,package:&PackageIndex,pins:&[(usize,[u8;32])],unsupported:&[usize],cancel:&AtomicBool)->Result<()> {
        let _lease=SourceLease::acquire(&package.path)?;
        self.validate_under_lease(package,cancel)?;
        authenticate_payload_pin_lists(package,pins,unsupported,cancel)?;
        package.revalidate(cancel)?;
        self.validate_under_lease(package,cancel)
    }
}

/// None denotes a legacy or future identity and is a miss without mutation.
pub(super) fn stored_matches(encoded: Option<&str>, package: &PackageIndex, cancel: &AtomicBool) -> Result<Option<bool>> {
    cancelled(cancel)?;
    let Some(encoded) = encoded else { return Ok(None); };
    let identity: StoredIdentity = serde_json::from_str(encoded)?;
    if identity.format != 1 { return Ok(None); }
    if let Some(expected) = identity.token {
        match source_token::observe(&package.path, cancel) {
            Ok(actual) if actual == expected => Ok(Some(true)),
            Ok(_) | Err(external_cas_assets::Error::Unsupported(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    } else { Ok(Some(false)) }
}

/// Compatibility APIs have no before-decode fence. Validate the caller's
/// actual source payload observations under a deny-writer lease before
/// binding a newly observed token; never authenticate stale rows by timestamp.
pub(super) fn authenticate_payloads(package: &PackageIndex, rows: &[CachedPart], unsupported: &[CachedUnsupported], cancel: &AtomicBool) -> Result<()> {
    let pins=rows.iter().map(|row|(row.entry_index,row.payload_sha256)).collect::<Vec<_>>();
    let unsupported=unsupported.iter().map(|status|status.entry_index).collect::<Vec<_>>();
    authenticate_payload_pin_lists(package,&pins,&unsupported,cancel)
}
fn authenticate_payload_pin_lists(package:&PackageIndex,pins:&[(usize,[u8;32])],unsupported:&[usize],cancel:&AtomicBool)->Result<()> {
    let mut reader = package.reader_cancellable(cancel)?;
    for (ordinal,expected) in pins {
        cancelled(cancel)?;
        let entry = package.entries.get(*ordinal).ok_or_else(|| Error::Invalid("metadata payload ordinal is outside source".into()))?;
        let raw = reader.read_resource_cancellable(entry, external_cas_assets::ReadLimits::default(), cancel)?;
        if <[u8; 32]>::from(Sha256::digest(&raw)) != *expected { return Err(Error::Asset(external_cas_assets::Error::Changed)); }
    }
    for ordinal in unsupported {
        cancelled(cancel)?;
        let entry = package.entries.get(*ordinal).ok_or_else(|| Error::Invalid("unsupported metadata ordinal is outside source".into()))?;
        match reader.read_resource_cancellable(entry, external_cas_assets::ReadLimits::default(), cancel).and_then(|raw| CasPart::parse(&raw)) {
            Ok(_) => return Err(Error::Asset(external_cas_assets::Error::Changed)),
            Err(error @ (external_cas_assets::Error::Cancelled | external_cas_assets::Error::Changed | external_cas_assets::Error::Io(_))) => return Err(error.into()),
            Err(_) => {}, // Source remains undecodable; exact prior reason retained.
        }
    }
    cancelled(cancel)
}
