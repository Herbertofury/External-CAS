// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Error, PackageIndex, ResourceEntry, ResourceKey, Result};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
};

#[derive(Clone, Debug, Default)]
pub struct ScanProgress {
    pub timings_ms: BTreeMap<&'static str,f64>,
    pub directories: u64,
    pub files: u64,
    pub packages: u64,
    pub resources: u64,
    pub skipped_links: u64,
    pub current: PathBuf,
}
#[derive(Clone, Debug)]
pub struct ScanIssue {
    pub path: PathBuf,
    pub error: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Provider {
    pub package_index: usize,
    pub entry_index: usize,
}
/// Limits for an authenticated locator projection, including its key lookup.
#[derive(Clone, Copy, Debug)]
pub struct LocatorLimits {
    pub max_locators: usize,
    pub max_output_bytes: usize,
}
impl Default for LocatorLimits {
    fn default() -> Self { Self { max_locators: 131072, max_output_bytes: 32 * 1024 * 1024 } }
}
impl LocatorLimits {
    pub fn check(&self, count: usize, entry_capacity: usize) -> Result<()> {
        // Covers actual entry capacity plus a deliberately conservative 512
        // bytes per key/locator for BTreeMap nodes, Vec indices and allocator
        // overhead. The backend's bounded stream scratch is separate.
        let bytes = entry_capacity.checked_mul(std::mem::size_of::<AuthenticatedLocator>())
            .and_then(|n| count.checked_mul(512).and_then(|keys| n.checked_add(keys)))
            .and_then(|n| n.checked_add(1024)).ok_or_else(|| Error::invalid("locator namespace allocation overflow"))?;
        if count > self.max_locators || bytes > self.max_output_bytes {
            return Err(Error::Budget { requested: bytes as u64, limit: self.max_output_bytes as u64 });
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedLocator {
    pub provider: Provider,
    pub entry: ResourceEntry,
}
/// Complete original index metadata for one exact type/group namespace.
/// Construction never proves current source freshness or authorizes a payload
/// read. The owning scope must still pass fresh token/census/config guards.
pub struct AuthenticatedLocatorNamespace<'a> {
    catalog: &'a Catalog,
    source_identity: [u8; 32],
    type_id: u32,
    group: Option<u32>,
    entries: Vec<AuthenticatedLocator>,
    by_key: BTreeMap<ResourceKey, Vec<usize>>,
}
impl AuthenticatedLocatorNamespace<'_> {
    pub fn catalog_matches(&self, catalog: &Catalog) -> bool { std::ptr::eq(self.catalog, catalog) }
    pub fn source_identity(&self) -> [u8; 32] { self.source_identity }
    pub fn type_id(&self) -> u32 { self.type_id }
    pub fn group(&self) -> Option<u32> { self.group }
    pub fn entries(&self) -> &[AuthenticatedLocator] { &self.entries }
    pub fn keys(&self) -> impl Iterator<Item = ResourceKey> + '_ { self.by_key.keys().copied() }
    pub fn for_key(&self, key: ResourceKey) -> impl Iterator<Item = &AuthenticatedLocator> + '_ {
        self.by_key.get(&key).into_iter().flatten().map(|index| &self.entries[*index])
    }
    pub fn entry(&self, provider: Provider) -> Option<&ResourceEntry> {
        self.entries.binary_search_by_key(&(provider.package_index, provider.entry_index),
            |row| (row.provider.package_index, row.provider.entry_index)).ok().map(|index| &self.entries[index].entry)
    }
}
/// Full TGI candidates for an instance-only native outfit reference. A matching
/// instance does not establish a resource group or package load precedence.
#[derive(Clone, Debug)]
pub struct CaspCandidate {
    pub key: ResourceKey,
    pub providers: Vec<Provider>,
}
#[derive(Clone, Debug)]
pub struct TextureCandidate {
    pub key: ResourceKey,
    pub kind: &'static str,
    pub providers: Vec<Provider>,
}
/// A complete persisted provider generation. Implementations must reject
/// changed membership/revisions rather than return a plausible partial list.
pub trait CatalogLookup: Send + Sync {
    /// The backend must authenticate ALL original package indexes, including
    /// packages with no SQL matches, and compare the entire requested namespace
    /// against SQL. A missing/misclassified locator cannot become an omission.
    fn authenticated_locator_namespace(&self,_type_id:u32,_group:Option<u32>,_limits:LocatorLimits,_cancel:&AtomicBool)->Result<Vec<AuthenticatedLocator>> {
        Err(Error::unsupported("authenticated locator namespace is unavailable for this backend"))
    }
    fn revision(&self)->i64;
    fn providers(&self, key: ResourceKey) -> Result<Vec<Provider>>;
    fn provider_count(&self,key:ResourceKey,cancel:&AtomicBool)->Result<usize> {if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}let count=self.providers(key)?.len();if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}Ok(count)}
    fn keys(&self, type_id: u32, group: Option<u32>, instance: Option<u64>) -> Result<Vec<ResourceKey>>;
    fn providers_of_type(&self,type_id:u32,cancel:&AtomicBool)->Result<Vec<(ResourceKey,Provider)>> {
        let mut result=Vec::new();
        for key in self.keys(type_id,None,None)? {
            if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
            result.extend(self.providers(key)?.into_iter().map(|provider|(key,provider)));
        }
        result.sort_by_key(|(_,provider)|(provider.package_index,provider.entry_index));
        Ok(result)
    }
    fn validate(&self, packages:&[PackageIndex], cancel: &AtomicBool) -> Result<()>;
    fn authenticated_source_identity(&self,_packages:&[PackageIndex],_cancel:&AtomicBool)->Result<Option<[u8;32]>> {Ok(None)}
    fn restricted_to_paths(self:Arc<Self>,_paths:&[PathBuf],_cancel:&AtomicBool)->Result<Option<Catalog>> {Ok(None)}
}
#[derive(Default)]
pub struct Catalog {
    pub packages: Vec<PackageIndex>,
    pub by_key: HashMap<ResourceKey, Vec<Provider>>,
    pub issues: Vec<ScanIssue>,
    pub progress: ScanProgress,
    pub casp_instances: HashMap<u64, Vec<ResourceKey>>,
    pub thumbnail_instances: HashMap<u64, Vec<ResourceKey>>,
    /// False only for manually assembled catalogs. A complete empty index must
    /// stay distinguishable from an unbuilt one to avoid whole-library scans.
    pub instance_indexes_ready: bool,
    lookup: Option<Arc<dyn CatalogLookup>>,
    lookup_error: Mutex<Option<String>>,
}
fn is_package(path: &Path) -> bool {
    path.extension()
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case("package"))
}

impl Catalog {
    /// None is the explicit eager-catalog fallback. Integrity lookup failures
    /// are sticky; request cancellation/budget failures cannot poison a good
    /// generation. No error can masquerade as an empty complete result.
    pub fn authenticated_locator_namespace(&self,type_id:u32,group:Option<u32>,limits:LocatorLimits,cancel:&AtomicBool)->Result<Option<AuthenticatedLocatorNamespace<'_>>> {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
        let Some(lookup)=&self.lookup else { return Ok(None); };
        let result=(|| {
            limits.check(0,0)?;
            let identity=self.authenticated_source_identity_cancellable(cancel)?.ok_or_else(|| Error::invalid("locator namespace has no authenticated source identity"))?;
            let entries=lookup.authenticated_locator_namespace(type_id,group,limits,cancel)?;
            limits.check(entries.len(),entries.capacity())?;
            let mut by_key=BTreeMap::<ResourceKey,Vec<usize>>::new();
            let mut previous=None;
            for (index,row) in entries.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
                let provider=(row.provider.package_index,row.provider.entry_index);
                if previous.is_some_and(|old|old>=provider) || row.entry.key.type_id!=type_id
                    || group.is_some_and(|group|row.entry.key.group_id!=group)
                    || row.entry.ordinal as usize!=row.provider.entry_index
                    || self.packages.get(row.provider.package_index).is_none_or(|package|row.provider.entry_index>=package.entries.entry_count()) {
                    return Err(Error::invalid("authenticated locator namespace order, key or provider bounds"));
                }
                previous=Some(provider);
                by_key.entry(row.entry.key).or_default().push(index);
            }
            if lookup.authenticated_source_identity(&self.packages,cancel)?!=Some(identity) { return Err(Error::Changed); }
            if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
            Ok(Some(AuthenticatedLocatorNamespace { catalog:self,source_identity:identity,type_id,group,entries,by_key }))
        })();
        // SQLite/projection I/O can observe cancellation as an interrupted
        // read before its next explicit cancellation check.
        let result=if result.is_err() && cancel.load(Ordering::Relaxed) {Err(Error::Cancelled)} else {result};
        if let Err(error)=&result { if !matches!(error,Error::Cancelled|Error::Budget{..}) { self.lookup_failed(Error::invalid(error.to_string())); } }
        result
    }
    pub fn provider_count(&self,key:ResourceKey,cancel:&AtomicBool)->Result<usize> {
        if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
        if let Some(lookup)=&self.lookup {match lookup.provider_count(key,cancel){Ok(count)=>Ok(count),Err(error)=>{if !matches!(&error,Error::Cancelled){self.lookup_failed(Error::invalid(error.to_string()));}Err(error)}}}
        else {Ok(self.by_key.get(&key).map_or(0,Vec::len))}
    }
    /// An explicit immutable source subset. Persisted backends can create
    /// deferred descriptors without cloning hydrated entries. None requests
    /// the caller's existing eager fallback; this never widens the source set.
    pub fn restricted_to_paths(&self,paths:&[PathBuf],cancel:&AtomicBool)->Result<Option<Catalog>> {
        if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
        let Some(lookup)=&self.lookup else{return Ok(None);};
        self.authenticated_source_identity_cancellable(cancel)?;
        lookup.clone().restricted_to_paths(paths,cancel)
    }
    /// Complete source locators of one type. Tombstones are deliberately kept;
    /// the caller must check the authenticated entry before exposing content.
    /// Unlike probing every package, a persisted lookup need not hydrate the
    /// indexes of unrelated textures, tuning, or geometry.
    pub fn providers_of_type(&self,type_id:u32,cancel:&AtomicBool)->Result<Vec<(ResourceKey,Provider)>> {
        if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
        if let Some(lookup)=&self.lookup {
            return match lookup.providers_of_type(type_id,cancel) {
                Ok(rows)=>Ok(rows),Err(error)=>{if !matches!(&error,Error::Cancelled){self.lookup_failed(Error::invalid(error.to_string()));}Err(error)}
            };
        }
        let mut result=Vec::new();
        for (key,providers) in &self.by_key {
            if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
            if key.type_id==type_id {result.extend(providers.iter().map(|provider|(*key,*provider)));}
        }
        result.sort_by_key(|(_,provider)|(provider.package_index,provider.entry_index));
        Ok(result)
    }
    /// Identity of the original qualified persisted source snapshot. It does
    /// NOT reobserve source files or prove they are still current. Fresh full
    /// catalog/scope/payload validation remains mandatory before editable Ready.
    /// Public descriptor/entry mutations and invalid cache generations refuse
    /// identity; eager/manual catalogs have no authenticated identity yet.
    pub fn authenticated_source_identity(&self)->Option<[u8;32]> {
        self.authenticated_source_identity_cancellable(&AtomicBool::new(false)).ok().flatten()
    }
    pub fn authenticated_source_identity_cancellable(&self,cancel:&AtomicBool)->Result<Option<[u8;32]>> {
        if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
        let Some(lookup)=&self.lookup else{return Ok(None);};
        if !self.issues.is_empty()||self.cached_error().is_some(){return Err(Error::invalid("source catalog has unresolved cached issues"));}
        for package in &self.packages {package.validate_memory_identity(cancel)?;}
        let identity=lookup.authenticated_source_identity(&self.packages,cancel)?;
        if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}Ok(identity)
    }
    pub fn persisted_revision(&self)->Option<i64> { self.lookup.as_ref().map(|lookup|lookup.revision()) }
    pub(crate) fn has_persisted_lookup(&self) -> bool { self.lookup.is_some() }
    pub fn cached_error(&self)->Option<String> {
        if let Ok(error)=self.lookup_error.lock() { if error.is_some() { return error.clone(); } }
        for package in &self.packages {
            if package.entries.is_hydrated() { if let Err(error)=package.entries.validated() { return Some(error.to_string()); } }
        }
        None
    }
    pub fn from_persisted(packages: Vec<PackageIndex>, lookup: Arc<dyn CatalogLookup>, progress: ScanProgress) -> Self {
        Self { packages, lookup: Some(lookup), progress, instance_indexes_ready: true, ..Self::default() }
    }
    fn lookup_failed(&self, error: Error) {
        if let Ok(mut slot) = self.lookup_error.lock() { slot.get_or_insert_with(|| error.to_string()); }
    }
    /// Mandatory before publishing a character prepared from a persisted catalog.
    pub fn validate_cached_sources(&self, cancel: &AtomicBool) -> Result<()> {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
        // Fresh eager scans already use the ordinary reader/payload guards;
        // this gate must not rehash millions of unrelated decoded entries.
        if self.lookup.is_none() { return Ok(()); }
        if let Some(lookup) = &self.lookup { lookup.validate(&self.packages,cancel)?; }
        if let Some(error) = self.lookup_error.lock().map_err(|_| Error::invalid("catalog error lock"))?.as_ref() {
            return Err(Error::invalid(format!("persisted provider lookup: {error}")));
        }
        for package in &self.packages {
            if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
            package.validate_memory_identity(cancel)?;
        }
        Ok(())
    }
    /// Targeted enumeration, including persisted keys not hydrated in memory.
    pub fn keys_matching(&self, type_id: u32, group: Option<u32>, instance: Option<u64>) -> Vec<ResourceKey> {
        if let Some(lookup) = &self.lookup {
            return match lookup.keys(type_id, group, instance) {
                Ok(keys) => keys, Err(error) => { self.lookup_failed(error); Vec::new() }
            };
        }
        let mut keys = self.by_key.keys().filter(|key| key.type_id == type_id
            && group.is_none_or(|v| v == key.group_id) && instance.is_none_or(|v| v == key.instance_id)).copied().collect::<Vec<_>>();
        keys.sort(); keys
    }
    pub fn rebuild_instance_indexes(&mut self) {
        self.casp_instances.clear();
        self.thumbnail_instances.clear();
        for key in self.by_key.keys() {
            if key.type_id == crate::dbpf::CASP {
                self.casp_instances
                    .entry(key.instance_id)
                    .or_default()
                    .push(*key);
            } else if key.type_id == crate::dbpf::THUMBNAIL {
                self.thumbnail_instances
                    .entry(key.instance_id)
                    .or_default()
                    .push(*key);
            }
        }
        self.instance_indexes_ready = true;
    }
    /// Report the exact key and specific same-group/instance texture-family
    /// alternatives documented by SimRipper. No priority or winner is inferred.
    pub fn texture_candidates(
        &self,
        declared: ResourceKey,
        include_dds: bool,
    ) -> Vec<TextureCandidate> {
        let mut keys = vec![(declared, "exact")];
        if [0x2bc0_4edf, 0x3453_cf95, 0x00b2_d882, 0xb6c8_b6a0].contains(&declared.type_id) {
            for (type_id, kind) in [
                (0x2bc0_4edf, "reference-lrle-alternative"),
                (0x3453_cf95, "reference-rle2-alternative"),
                (0x00b2_d882, "reference-dst-alternative"),
                (0xb6c8_b6a0, "reference-dds-alternative"),
            ] {
                if type_id != declared.type_id && (include_dds || type_id != 0xb6c8_b6a0) {
                    keys.push((
                        ResourceKey::new(type_id, declared.group_id, declared.instance_id),
                        kind,
                    ));
                }
            }
        }
        keys.into_iter()
            .map(|(key, kind)| TextureCandidate {
                key,
                kind,
                providers: self.providers(key).to_vec(),
            })
            .collect()
    }
    pub fn casp_candidates(&self, instance_id: u64) -> Vec<CaspCandidate> {
        let keys = if self.lookup.is_some() {
            self.keys_matching(crate::dbpf::CASP, None, Some(instance_id))
        } else if self.instance_indexes_ready {
            self.casp_instances
                .get(&instance_id)
                .cloned()
                .unwrap_or_default()
        } else {
            self.by_key
                .keys()
                .filter(|key| key.type_id == crate::dbpf::CASP && key.instance_id == instance_id)
                .copied()
                .collect()
        };
        let mut candidates = keys
            .into_iter()
            .map(|key| CaspCandidate {
                key,
                providers: self.providers(key).to_vec(),
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|c| c.key);
        candidates
    }
    pub fn unique_casp_instance(&self, instance_id: u64) -> Result<(ResourceKey, Provider)> {
        let candidates = self.casp_candidates(instance_id);
        match candidates.as_slice() {
            [candidate] if candidate.providers.len() == 1 => {
                Ok((candidate.key, candidate.providers[0]))
            }
            [] => Err(Error::invalid(format!(
                "missing CASP instance {instance_id:016X}"
            ))),
            [candidate] => Err(Error::unsupported(format!(
                "CASP instance {instance_id:016X} has {} providers for {}; select a source explicitly",
                candidate.providers.len(),
                candidate.key
            ))),
            _ => Err(Error::unsupported(format!(
                "CASP instance {instance_id:016X} matches {} full TGI keys; select a group and source explicitly",
                candidates.len()
            ))),
        }
    }
    /// Roots may be files or folders. Files/indexes are visited incrementally.
    /// Overlapping roots scan each canonical package path once. Resource
    /// duplicates, tombstones and raw storage markers remain represented.
    /// No game load order is inferred from directory order.
    pub fn scan_roots(
        roots: &[PathBuf],
        cancel: &AtomicBool,
        mut report: impl FnMut(&ScanProgress),
    ) -> Result<Self> {
        let mut out = Self {
            instance_indexes_ready: true,
            ..Self::default()
        };
        let mut seen = HashSet::new();
        let mut pending = roots.to_vec();
        while let Some(path) = pending.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let actual = match path.canonicalize() {
                Ok(p) => p,
                Err(e) => {
                    out.issues.push(ScanIssue {
                        path,
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            if !seen.insert(actual.clone()) {
                continue;
            }
            let metadata = match fs::metadata(&actual) {
                Ok(m) => m,
                Err(e) => {
                    out.issues.push(ScanIssue {
                        path,
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            out.progress.current = path.clone();
            if metadata.is_file() {
                out.scan_file(&actual, cancel)?;
                report(&out.progress);
                continue;
            }
            if !metadata.is_dir() {
                continue;
            }
            out.progress.directories += 1;
            report(&out.progress);
            let children = match fs::read_dir(&actual) {
                Ok(r) => r,
                Err(e) => {
                    out.issues.push(ScanIssue {
                        path,
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            for item in children {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let entry = match item {
                    Ok(e) => e,
                    Err(e) => {
                        out.issues.push(ScanIssue {
                            path: actual.clone(),
                            error: e.to_string(),
                        });
                        continue;
                    }
                };
                let ty = match entry.file_type() {
                    Ok(t) => t,
                    Err(e) => {
                        out.issues.push(ScanIssue {
                            path: entry.path(),
                            error: e.to_string(),
                        });
                        continue;
                    }
                };
                // Do not silently leave an explicitly selected scope through child links.
                if ty.is_symlink() {
                    out.progress.skipped_links += 1;
                    continue;
                }
                if ty.is_dir() {
                    pending.push(entry.path());
                } else if ty.is_file() {
                    // read_dir uses the canonical parent, so this is the same
                    // path identity as an independently selected package root.
                    let child = entry.path();
                    if is_package(&child) && !seen.insert(child.clone()) {
                        continue;
                    }
                    out.progress.current = child.clone();
                    out.scan_file(&child, cancel)?;
                    if out.progress.files % 64 == 0 {
                        report(&out.progress);
                    }
                }
            }
            report(&out.progress);
        }
        Ok(out)
    }
    fn scan_file(&mut self, path: &Path, cancel: &AtomicBool) -> Result<()> {
        self.progress.files += 1;
        if !is_package(path) {
            return Ok(());
        }
        match PackageIndex::open_cancellable(path, cancel) {
            Ok(package) => {
                let package_index = self.packages.len();
                for (entry_index, entry) in package.entries.iter().enumerate() {
                    let providers = self.by_key.entry(entry.key).or_default();
                    let first = providers.is_empty();
                    providers.push(Provider {
                        package_index,
                        entry_index,
                    });
                    if first {
                        if entry.key.type_id == crate::dbpf::CASP {
                            self.casp_instances
                                .entry(entry.key.instance_id)
                                .or_default()
                                .push(entry.key);
                        } else if entry.key.type_id == crate::dbpf::THUMBNAIL {
                            self.thumbnail_instances
                                .entry(entry.key.instance_id)
                                .or_default()
                                .push(entry.key);
                        }
                    }
                }
                self.progress.resources += package.entries.len() as u64;
                self.progress.packages += 1;
                self.packages.push(package);
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => self.issues.push(ScanIssue {
                path: path.to_path_buf(),
                error: e.to_string(),
            }),
        }
        Ok(())
    }
    pub fn providers(&self, key: ResourceKey) -> Cow<'_, [Provider]> {
        if let Some(lookup) = &self.lookup {
            return match lookup.providers(key) {
                Ok(providers) => Cow::Owned(providers),
                Err(error) => { self.lookup_failed(error); Cow::Borrowed(&[]) }
            };
        }
        Cow::Borrowed(self.by_key.get(&key).map(Vec::as_slice).unwrap_or(&[]))
    }
    pub fn provider(&self, p: Provider) -> Option<(&PackageIndex, &ResourceEntry)> {
        let package = self.packages.get(p.package_index)?;
        Some((package, package.entries.validated().ok()?.get(p.entry_index)?))
    }
    pub fn unique(&self, key: ResourceKey) -> Result<(&PackageIndex, &ResourceEntry)> {
        match self.providers(key).as_ref() {
            [p] => self
                .provider(*p)
                .ok_or_else(|| Error::invalid("catalog provider")),
            [] => Err(Error::invalid(format!("missing resource {key}"))),
            p => Err(Error::unsupported(format!(
                "ambiguous resource {key}: {} providers; select explicitly",
                p.len()
            ))),
        }
    }
}
