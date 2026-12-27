// SPDX-License-Identifier: GPL-3.0-or-later
//! Complete, rebuildable resource locators in the existing catalog database.
//! Fresh filesystem tokens qualify generation membership. Selected packages
//! still authenticate raw cached indexes against the original source files.
use super::*;
use external_cas_assets::{Catalog, Error as AssetError, dbpf::IndexSnapshot,
    scan::{CatalogLookup, Provider, ScanProgress}, source_token::{self, SourceToken}};
use std::{collections::BTreeSet, sync::{Arc, Mutex}};
#[path="resource_view.rs"]
mod view;
#[path="resource_namespace.rs"]
mod namespace;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS resource_generation (
 id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL,
 qualified INTEGER NOT NULL CHECK(qualified IN (0,1)),
 package_count INTEGER NOT NULL, resource_count INTEGER NOT NULL
);
INSERT OR IGNORE INTO resource_generation VALUES(1,0,0,0,0);
CREATE TABLE IF NOT EXISTS resource_package (
 package_index INTEGER PRIMARY KEY, path_key BLOB NOT NULL UNIQUE,
 path_label TEXT NOT NULL, token_json TEXT NOT NULL, index_sha BLOB NOT NULL,
 header BLOB NOT NULL, raw_index BLOB NOT NULL,
 entry_count INTEGER NOT NULL, live_count INTEGER NOT NULL, casp_count INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS resource_locator (
 package_index INTEGER NOT NULL REFERENCES resource_package(package_index) ON DELETE CASCADE,
 entry_index INTEGER NOT NULL, key_type INTEGER NOT NULL, key_group INTEGER NOT NULL,
 key_instance BLOB NOT NULL, PRIMARY KEY(package_index,entry_index)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS resource_key_lookup ON resource_locator(key_type,key_group,key_instance,package_index,entry_index);
CREATE INDEX IF NOT EXISTS resource_instance_lookup ON resource_locator(key_type,key_instance,key_group);
CREATE TRIGGER IF NOT EXISTS resource_package_insert AFTER INSERT ON resource_package BEGIN
 UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END;
CREATE TRIGGER IF NOT EXISTS resource_package_update AFTER UPDATE ON resource_package BEGIN
 UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END;
CREATE TRIGGER IF NOT EXISTS resource_package_delete AFTER DELETE ON resource_package BEGIN
 UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END;
CREATE TRIGGER IF NOT EXISTS resource_locator_insert AFTER INSERT ON resource_locator BEGIN
 UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END;
CREATE TRIGGER IF NOT EXISTS resource_locator_update AFTER UPDATE ON resource_locator BEGIN
 UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END;
CREATE TRIGGER IF NOT EXISTS resource_locator_delete AFTER DELETE ON resource_locator BEGIN
 UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END;
"#;

#[derive(Clone, Debug, Default)]
pub struct ResourceCacheProgress {
    pub phase:&'static str,
    pub packages: usize,
    pub resources: u64,
    pub reused: bool,
}

/// Enumerate complete requested membership without opening package indexes.
/// Links and inaccessible paths refuse reuse, rather than silently omit files.
fn source_paths(roots: &[PathBuf], cancel: &AtomicBool) -> Result<Vec<PathBuf>> {
    let mut pending = roots.to_vec();
    let mut seen = HashSet::new();
    let mut packages = BTreeSet::new();
    while let Some(path) = pending.pop() {
        cancelled(cancel)?;
        let metadata = std::fs::symlink_metadata(&path)?;
        #[cfg(windows)]
        { use std::os::windows::fs::MetadataExt;
          if metadata.file_attributes() & 0x400 != 0 { return Err(Error::Invalid("resource cache scope contains a reparse path".into())); }
        }
        if metadata.file_type().is_symlink() { return Err(Error::Invalid("resource cache scope contains a link".into())); }
        let path = path.canonicalize()?;
        if !seen.insert(path.clone()) { continue; }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path)? { cancelled(cancel)?; pending.push(entry?.path()); }
        } else if metadata.is_file() && path.extension().is_some_and(|s| s.eq_ignore_ascii_case("package")) {
            packages.insert(path);
        }
    }
    Ok(packages.into_iter().collect())
}

fn asset_error(error: impl fmt::Display) -> AssetError { AssetError::Invalid(format!("persistent resource catalog: {error}")) }
fn digest(bytes: Vec<u8>) -> Result<[u8; 32]> {
    bytes.try_into().map_err(|_| Error::Invalid("resource index SHA extent".into()))
}
type ResourceDescriptor=(PathBuf,[u8;32],Vec<u8>,usize,usize,usize);
fn identity_blob(hash:&mut sha2::Sha256,bytes:&[u8]) {
    use sha2::Digest;
    hash.update((bytes.len() as u64).to_le_bytes());hash.update(bytes);
}
/// Hash only the ORIGINAL validated inputs retained by this generation. Never
/// refresh tokens here and accidentally relabel an old prepared scene as new.
fn generation_identity(schema_version:i64,revision:i64,roots:&[PathBuf],sources:&[(PathBuf,SourceToken)],
    descriptors:&[ResourceDescriptor],cancel:&AtomicBool)->Result<[u8;32]> {
    use sha2::{Digest,Sha256};
    cancelled(cancel)?;if sources.len()!=descriptors.len(){return Err(Error::Invalid("source identity descriptor count differs".into()));}
    let mut hash=Sha256::new();hash.update(b"external-cas.authenticated-resource-generation.v1\0");
    hash.update(APPLICATION_ID.to_le_bytes());hash.update(SCHEMA_VERSION.to_le_bytes());
    hash.update(schema_version.to_le_bytes());hash.update(revision.to_le_bytes());
    identity_blob(&mut hash,if cfg!(windows){b"windows-utf16le"}else{b"unix-bytes"});
    hash.update((roots.len() as u64).to_le_bytes());for root in roots {cancelled(cancel)?;identity_blob(&mut hash,&path_key(root));}
    hash.update((sources.len() as u64).to_le_bytes());
    for (ordinal,((path,token),(descriptor_path,index_sha,header,count,live,casp))) in sources.iter().zip(descriptors).enumerate() {
        cancelled(cancel)?;
        if path!=descriptor_path||header.len()!=96||*count>u32::MAX as usize||live>count||casp>live {
            return Err(Error::Invalid("source identity descriptor bounds differ".into()));
        }
        hash.update((ordinal as u64).to_le_bytes());identity_blob(&mut hash,&path_key(path));
        hash.update(index_sha);identity_blob(&mut hash,header);
        for count in [*count,*live,*casp]{hash.update((count as u64).to_le_bytes());}
        hash.update(token.volume_serial.to_le_bytes());hash.update(token.file_id);hash.update(token.usn.to_le_bytes());
        hash.update(token.change_time.to_le_bytes());hash.update(token.size.to_le_bytes());hash.update(token.modified.to_le_bytes());hash.update(token.created.to_le_bytes());
    }
    cancelled(cancel)?;Ok(hash.finalize().into())
}

struct Generation {
    connection: Mutex<rusqlite::Connection>,
    revision: i64,
    schema_version: i64,
    sources: Vec<(PathBuf, SourceToken)>,
    index_hashes: Vec<[u8;32]>,
    descriptor_bounds:Vec<(usize,usize,usize)>,
    source_identity:[u8;32],
    roots: Vec<PathBuf>,
}
impl Generation {
    fn validate_inventory_sources(&self,cancel:&AtomicBool)->external_cas_assets::Result<()> {
        {let connection=self.connection.lock().map_err(asset_error)?;self.check(&connection)?;}
        let current=source_paths(&self.roots,cancel).map_err(|error|match error {Error::Cancelled=>AssetError::Cancelled,other=>asset_error(other)})?;
        let expected=self.sources.iter().map(|(path,_)|path.clone()).collect::<BTreeSet<_>>();
        if current.into_iter().collect::<BTreeSet<_>>()!=expected{return Err(AssetError::Changed);}
        source_token::validate_all(&self.sources,cancel,|_,_|{})?;
        let connection=self.connection.lock().map_err(asset_error)?;self.check(&connection)
    }
    fn check_descriptors(&self,packages:&[PackageIndex],cancel:&AtomicBool)->external_cas_assets::Result<()> {
        if packages.len()!=self.sources.len(){return Err(AssetError::Changed);}
        for (((package,(path,token)),sha),(count,live,casp)) in packages.iter().zip(&self.sources).zip(&self.index_hashes).zip(&self.descriptor_bounds) {
            if cancel.load(Ordering::Relaxed){return Err(AssetError::Cancelled);}
            if &package.path!=path||package.index_sha256!=*sha||package.file_size!=token.size
                ||package.entries.entry_count()!=*count||package.entries.live_count()!=*live||package.entries.casp_count()!=*casp {
                return Err(AssetError::Changed);
            }
        }Ok(())
    }
    fn check(&self, connection: &rusqlite::Connection) -> external_cas_assets::Result<()> {
        let schema: i64 = connection.pragma_query_value(None,"schema_version",|r|r.get(0)).map_err(asset_error)?;
        if schema != self.schema_version { return Err(AssetError::Changed); }
        let current: (i64, i64) = connection.query_row(
            "SELECT revision,qualified FROM resource_generation WHERE id=1", [], |r| Ok((r.get(0)?,r.get(1)?))).map_err(asset_error)?;
        if current != (self.revision, 1) { return Err(AssetError::Changed); }
        Ok(())
    }
    fn snapshot(&self, package: usize, expected: [u8; 32]) -> external_cas_assets::Result<IndexSnapshot> {
        let connection = self.connection.lock().map_err(asset_error)?;
        let tx = connection.unchecked_transaction().map_err(asset_error)?;
        self.check(&tx)?;
        let (header_size,index_size): (i64,i64) = tx.query_row(
            "SELECT length(header),length(raw_index) FROM resource_package WHERE package_index=?1",[package as i64],|r| Ok((r.get(0)?,r.get(1)?))).map_err(asset_error)?;
        if header_size != 96 || !(0..=512*1024*1024).contains(&index_size) {
            return Err(asset_error("cached raw index extent exceeds hydration budget"));
        }
        let (header, index, sha): (Vec<u8>, Vec<u8>, Vec<u8>) = tx.query_row(
            "SELECT header,raw_index,index_sha FROM resource_package WHERE package_index=?1",
            [package as i64], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(asset_error)?;
        if sha.as_slice() != expected { return Err(AssetError::Changed); }
        tx.commit().map_err(asset_error)?;
        Ok(IndexSnapshot { header, index })
    }
}
impl CatalogLookup for Generation {
    fn authenticated_locator_namespace(&self,type_id:u32,group:Option<u32>,limits:external_cas_assets::scan::LocatorLimits,cancel:&AtomicBool)->external_cas_assets::Result<Vec<external_cas_assets::scan::AuthenticatedLocator>> {
        namespace::load(self,type_id,group,limits,cancel)
    }
    fn provider_count(&self,key:ResourceKey,cancel:&AtomicBool)->external_cas_assets::Result<usize> {
        if cancel.load(Ordering::Relaxed){return Err(AssetError::Cancelled);}
        let connection=self.connection.lock().map_err(asset_error)?;let tx=connection.unchecked_transaction().map_err(asset_error)?;self.check(&tx)?;
        let guard=ProgressGuard::new(&tx,cancel);
        let count:i64=tx.query_row("SELECT count(*) FROM resource_locator WHERE key_type=?1 AND key_group=?2 AND key_instance=?3",params![key.type_id,key.group_id,key.instance_id.to_le_bytes().as_slice()],|row|row.get(0)).map_err(|error|if cancel.load(Ordering::Relaxed){AssetError::Cancelled}else{asset_error(error)})?;
        drop(guard);self.check(&tx)?;tx.commit().map_err(asset_error)?;usize::try_from(count).map_err(asset_error)
    }
    fn restricted_to_paths(self:Arc<Self>,paths:&[PathBuf],cancel:&AtomicBool)->external_cas_assets::Result<Option<Catalog>> {
        view::restrict(self,paths,None,cancel).map(Some)
    }
    fn revision(&self)->i64 { self.revision }
    fn authenticated_source_identity(&self,packages:&[PackageIndex],cancel:&AtomicBool)->external_cas_assets::Result<Option<[u8;32]>> {
        self.check_descriptors(packages,cancel)?;
        // Logical cache validity only. This is NOT source-file freshness IO.
        let connection=self.connection.lock().map_err(asset_error)?;self.check(&connection)?;
        if cancel.load(Ordering::Relaxed){return Err(AssetError::Cancelled);}Ok(Some(self.source_identity))
    }
    fn providers(&self, key: ResourceKey) -> external_cas_assets::Result<Vec<Provider>> {
        let connection = self.connection.lock().map_err(asset_error)?;
        let tx = connection.unchecked_transaction().map_err(asset_error)?;
        self.check(&tx)?;
        let mut statement = tx.prepare_cached("SELECT package_index,entry_index FROM resource_locator WHERE key_type=?1 AND key_group=?2 AND key_instance=?3 ORDER BY package_index,entry_index").map_err(asset_error)?;
        let rows = statement.query_map(params![key.type_id, key.group_id, key.instance_id.to_le_bytes().as_slice()], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).map_err(asset_error)?;
        let mut out = Vec::new();
        for row in rows {
            let (package, entry) = row.map_err(asset_error)?;
            if package < 0 || package as usize >= self.sources.len() || entry < 0 || entry > u32::MAX as i64 { return Err(asset_error("invalid provider ordinal")); }
            out.push(Provider { package_index: package as usize, entry_index: entry as usize });
        }
        drop(statement); tx.commit().map_err(asset_error)?; Ok(out)
    }
    fn keys(&self, type_id: u32, group: Option<u32>, instance: Option<u64>) -> external_cas_assets::Result<Vec<ResourceKey>> {
        let connection = self.connection.lock().map_err(asset_error)?;
        let tx = connection.unchecked_transaction().map_err(asset_error)?;
        self.check(&tx)?;
        // Keep equality predicates explicit so SQLite can use both complete
        // TGI and type/instance indexes instead of scanning every CASP key.
        let sql = match (group.is_some(),instance.is_some()) {
            (false,false) => "SELECT DISTINCT key_group,key_instance FROM resource_locator WHERE key_type=?1",
            (true,false) => "SELECT DISTINCT key_group,key_instance FROM resource_locator WHERE key_type=?1 AND key_group=?2",
            (false,true) => "SELECT DISTINCT key_group,key_instance FROM resource_locator WHERE key_type=?1 AND key_instance=?2",
            (true,true) => "SELECT DISTINCT key_group,key_instance FROM resource_locator WHERE key_type=?1 AND key_group=?2 AND key_instance=?3",
        };
        let mut values=vec![rusqlite::types::Value::Integer(type_id as i64)];
        if let Some(group)=group { values.push(rusqlite::types::Value::Integer(group as i64)); }
        if let Some(instance)=instance { values.push(rusqlite::types::Value::Blob(instance.to_le_bytes().to_vec())); }
        let mut statement = tx.prepare_cached(sql).map_err(asset_error)?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), |r| Ok((r.get::<_,u32>(0)?,r.get::<_,Vec<u8>>(1)?))).map_err(asset_error)?;
        let mut out = Vec::new();
        for row in rows {
            let (group, instance) = row.map_err(asset_error)?;
            let instance = u64::from_le_bytes(instance.try_into().map_err(|_|asset_error("instance extent"))?);
            out.push(ResourceKey::new(type_id,group,instance));
        }
        out.sort(); drop(statement); tx.commit().map_err(asset_error)?; Ok(out)
    }
    fn providers_of_type(&self,type_id:u32,cancel:&AtomicBool)->external_cas_assets::Result<Vec<(ResourceKey,Provider)>> {
        if cancel.load(Ordering::Relaxed){return Err(AssetError::Cancelled);}
        let connection=self.connection.lock().map_err(asset_error)?;
        let tx=connection.unchecked_transaction().map_err(asset_error)?;
        self.check(&tx)?;
        let guard=ProgressGuard::new(&tx,cancel);
        let mut statement=tx.prepare_cached("SELECT package_index,entry_index,key_group,key_instance FROM resource_locator WHERE key_type=?1 ORDER BY package_index,entry_index").map_err(asset_error)?;
        let mut rows=statement.query([type_id]).map_err(asset_error)?;
        let mut result=Vec::new();
        while let Some(row)=rows.next().map_err(|error|if cancel.load(Ordering::Relaxed){AssetError::Cancelled}else{asset_error(error)})? {
            if cancel.load(Ordering::Relaxed){return Err(AssetError::Cancelled);}
            let package:i64=row.get(0).map_err(asset_error)?;let entry:i64=row.get(1).map_err(asset_error)?;
            if package<0||package as usize>=self.sources.len()||entry<0||entry as usize>=self.descriptor_bounds[package as usize].0{return Err(asset_error("cached type provider outside authenticated package bounds"));}
            let group:u32=row.get(2).map_err(asset_error)?;
            let instance:Vec<u8>=row.get(3).map_err(asset_error)?;
            let instance=u64::from_le_bytes(instance.try_into().map_err(|_|asset_error("cached type provider instance extent"))?);
            result.push((ResourceKey::new(type_id,group,instance),Provider{package_index:package as usize,entry_index:entry as usize}));
        }
        drop(rows);drop(statement);drop(guard);
        self.check(&tx)?;tx.commit().map_err(asset_error)?;Ok(result)
    }
    fn validate(&self, packages:&[PackageIndex], cancel: &AtomicBool) -> external_cas_assets::Result<()> {
        self.check_descriptors(packages,cancel)?;
        self.validate_inventory_sources(cancel)
    }
}

impl CatalogCache {
    /// The first scan remains authoritative. Publish only a complete successful
    /// scan; cancellation/failed writes leave the prior transaction untouched.
    pub fn publish_resource_catalog(&mut self, catalog: &Catalog, cancel: &AtomicBool,
        report: impl FnMut(&ResourceCacheProgress)) -> Result<()> {
        self.publish_resource_catalog_inner(catalog,cancel,report,false,None).map(|_|())
    }
    /// Background browse setup must not replace a different active character
    /// generation. The eligibility test and publication share one transaction.
    pub fn publish_resource_catalog_if_unqualified(&mut self,catalog:&Catalog,roots:&[PathBuf],cancel:&AtomicBool,
        report:impl FnMut(&ResourceCacheProgress))->Result<bool> {
        let expected=catalog.packages.iter().map(|package|package.path.clone()).collect::<BTreeSet<_>>();
        if source_paths(roots,cancel)?.into_iter().collect::<BTreeSet<_>>()!=expected{return Err(Error::Asset(AssetError::Changed));}
        self.publish_resource_catalog_inner(catalog,cancel,report,true,Some(roots))
    }
    fn publish_resource_catalog_inner(&mut self,catalog:&Catalog,cancel:&AtomicBool,
        mut report:impl FnMut(&ResourceCacheProgress),only_unqualified:bool,roots:Option<&[PathBuf]>)->Result<bool> {
        cancelled(cancel)?;
        if !catalog.issues.is_empty() { return Err(Error::Invalid("cannot persist a partial resource scan".into())); }
        catalog.validate_cached_sources(cancel)?;
        let tx = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if only_unqualified&&tx.query_row("SELECT qualified FROM resource_generation WHERE id=1",[],|row|row.get::<_,i64>(0))?==1 {return Ok(false);}
        tx.execute("UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1", [])?;
        tx.execute("DELETE FROM resource_locator", [])?;
        tx.execute("DELETE FROM resource_package", [])?;
        let mut progress = ResourceCacheProgress::default();
        let mut tokens = Vec::with_capacity(catalog.packages.len());
        {
            let mut packages = tx.prepare_cached("INSERT INTO resource_package VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)")?;
            let mut locators = tx.prepare_cached("INSERT INTO resource_locator VALUES(?1,?2,?3,?4,?5)")?;
            for (package_index, package) in catalog.packages.iter().enumerate() {
                cancelled(cancel)?;
                let before = source_token::observe(&package.path,cancel)?;
                let snapshot = package.index_snapshot(cancel)?;
                let entries = package.entries.validated()?;
                packages.execute(params![package_index as i64,path_key(&package.path),package.path.to_string_lossy(),serde_json::to_string(&before)?,package.index_sha256.as_slice(),snapshot.header,snapshot.index,entries.len() as i64,package.entries.live_count() as i64,package.entries.casp_count() as i64])?;
                for (entry_index, entry) in entries.iter().enumerate() {
                    if entry_index % 1024 == 0 { cancelled(cancel)?; }
                    locators.execute(params![package_index as i64,entry_index as i64,entry.key.type_id,entry.key.group_id,entry.key.instance_id.to_le_bytes().as_slice()])?;
                }
                if source_token::observe(&package.path,cancel)? != before { return Err(Error::Asset(AssetError::Changed)); }
                tokens.push((package.path.clone(),before));
                progress.packages += 1; progress.resources += entries.len() as u64; report(&progress);
            }
        }
        // Every member must still describe the same generation at publication.
        for (path, token) in tokens { if source_token::observe(&path,cancel)? != token { return Err(Error::Asset(AssetError::Changed)); } }
        if let Some(roots)=roots {
            let expected=catalog.packages.iter().map(|package|package.path.clone()).collect::<BTreeSet<_>>();
            if source_paths(roots,cancel)?.into_iter().collect::<BTreeSet<_>>()!=expected{return Err(Error::Asset(AssetError::Changed));}
        }
        cancelled(cancel)?;
        tx.execute("UPDATE resource_generation SET qualified=1,package_count=?1,resource_count=?2 WHERE id=1",params![progress.packages as i64,progress.resources as i64])?;
        tx.commit()?; Ok(true)
    }
    /// Quarantine eligibility only; keep all cache rows for diagnosis/rebuild.
    pub fn invalidate_resource_catalog(&mut self,expected_revision:i64,cancel:&AtomicBool)->Result<bool> {
        cancelled(cancel)?;
        let tx=self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed=tx.execute("UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND revision=?1",[expected_revision])?;
        cancelled(cancel)?;tx.commit()?;Ok(changed!=0)
    }

    /// Returns None only for an absent/stale generation. Other failures are
    /// explicit, allowing the app to report one fallback instead of retrying.
    pub fn try_load_resource_catalog(&self, roots: &[PathBuf], cancel: &AtomicBool,
        mut report: impl FnMut(&ResourceCacheProgress)) -> Result<Option<Catalog>> {
        let total_start=Instant::now();
        cancelled(&cancel)?;
        let census_start=Instant::now();
        let paths = source_paths(roots,&cancel)?;
        let census_ms=census_start.elapsed().as_secs_f64()*1000.;
        let rows_start=Instant::now();
        let mut callbacks_ms=0.;
        let tx = self.connection.unchecked_transaction()?;
        // A missing/replaced invalidation trigger cannot qualify a generation.
        for table in ["resource_package","resource_locator"] {
            for operation in ["INSERT","UPDATE","DELETE"] {
                let name=format!("{table}_{}",operation.to_ascii_lowercase());
                let actual: Option<String> = tx.query_row("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name=?1",[&name],|r|r.get(0)).optional()?;
                let expected=format!("CREATE TRIGGER {name} AFTER {operation} ON {table} BEGIN UPDATE resource_generation SET qualified=0,revision=revision+1 WHERE id=1 AND qualified=1; END");
                let normalize=|text:&str|text.chars().filter(|c|!c.is_ascii_whitespace()).flat_map(char::to_lowercase).collect::<String>();
                if actual.as_deref().map(normalize) != Some(normalize(&expected)) { return Ok(None); }
            }
        }
        let schema_version: i64 = tx.pragma_query_value(None,"schema_version",|r|r.get(0))?;
        let (revision,qualified,package_count,resource_count): (i64,i64,i64,i64) = tx.query_row("SELECT revision,qualified,package_count,resource_count FROM resource_generation WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        if qualified != 1 || package_count < 0 || resource_count < 0 || package_count as usize != paths.len() { return Ok(None); }
        let mut statement = tx.prepare("SELECT package_index,path_key,token_json,index_sha,header,entry_count,live_count,casp_count FROM resource_package ORDER BY package_index")?;
        let mut rows = statement.query([])?;
        let mut descriptors:Vec<ResourceDescriptor> = Vec::with_capacity(paths.len());
        let mut sources = Vec::with_capacity(paths.len());
        let mut membership = BTreeSet::new();
        let mut progress = ResourceCacheProgress { reused: true,phase:"descriptor_inventory", ..ResourceCacheProgress::default() };
        while let Some(row) = rows.next()? {
            cancelled(&cancel)?;
            let index: i64 = row.get(0)?;
            let path_bytes: Vec<u8> = row.get(1)?;
            let token: SourceToken = serde_json::from_str(&row.get::<_,String>(2)?)?;
            let sha = digest(row.get(3)?)?;
            let header: Vec<u8> = row.get(4)?;
            let count: i64 = row.get(5)?; let live: i64 = row.get(6)?; let casp: i64 = row.get(7)?;
            let path = path_from_key(path_bytes)?;
            if index != sources.len() as i64 || count < 0 || live < 0 || casp < 0 || count > u32::MAX as i64 || live > count || casp > live || !membership.insert(path.clone()) { return Err(Error::Invalid("resource descriptor generation is inconsistent".into())); }
            sources.push((path.clone(),token));
            descriptors.push((path,sha,header,count as usize,live as usize,casp as usize));
            progress.packages += 1; progress.resources += count as u64;
            let callback_start=Instant::now();report(&progress);callbacks_ms+=callback_start.elapsed().as_secs_f64()*1000.;
        }
        drop(rows); drop(statement);
        if membership != paths.into_iter().collect() || progress.packages != package_count as usize || progress.resources != resource_count as u64 { return Ok(None); }
        tx.commit()?;
        let descriptor_rows_ms=rows_start.elapsed().as_secs_f64()*1000.-callbacks_ms;
        progress.phase="source_tokens";
        let token_stats=match source_token::validate_all(&sources,cancel,|complete,_| {
            let callback_start=Instant::now();
            progress.packages=complete;report(&progress);
            callbacks_ms+=callback_start.elapsed().as_secs_f64()*1000.;
        }) {
            Ok(stats)=>stats,
            Err(AssetError::Changed)=>return Ok(None),
            Err(error)=>return Err(error.into()),
        };
        // Separate bounded connection lets Catalog outlive its setup cache.
        let session_start=Instant::now();
        let connection = rusqlite::Connection::open_with_flags(&self.path,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(std::time::Duration::from_millis(250))?;
        connection.pragma_update(None,"cache_size",-8192i64)?;
        let session_ms=session_start.elapsed().as_secs_f64()*1000.;
        let index_hashes=descriptors.iter().map(|(_,sha,_,_,_,_)|*sha).collect();
        let descriptor_bounds=descriptors.iter().map(|(_,_,_,count,live,casp)|(*count,*live,*casp)).collect();
        let identity_start=Instant::now();
        let source_identity=generation_identity(schema_version,revision,roots,&sources,&descriptors,cancel)?;
        let identity_ms=identity_start.elapsed().as_secs_f64()*1000.;
        let generation = Arc::new(Generation { connection: Mutex::new(connection),revision,schema_version,sources,index_hashes,descriptor_bounds,source_identity,roots:roots.to_vec() });
        let mut packages = Vec::with_capacity(descriptors.len());
        let construction_start=Instant::now();
        for (index,(path,sha,header,count,live,casp)) in descriptors.into_iter().enumerate() {
            let retained = generation.clone();
            let loader = Arc::new(move |cancel: &AtomicBool| {
                if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
                retained.snapshot(index,sha)
            });
            packages.push(PackageIndex::deferred(path,sha,&header,count,live,casp,loader)?);
        }
        { let connection = generation.connection.lock().map_err(|_| Error::Invalid("resource connection lock".into()))?; generation.check(&connection)?; }
        let construction_ms=construction_start.elapsed().as_secs_f64()*1000.;
        let timings_ms=std::collections::BTreeMap::from([
            ("path_census",census_ms),("source_tokens",token_stats.wall_ms),("descriptor_sql_rows",descriptor_rows_ms),
            ("source_identity",identity_ms),
            ("source_token_workers",token_stats.workers as f64),
            ("source_token_open_sum",token_stats.sum.open_ms),("source_token_metadata_sum",token_stats.sum.metadata_ms),
            ("source_token_identity_sum",token_stats.sum.identity_ms),("source_token_basic_sum",token_stats.sum.basic_ms),
            ("source_token_usn_sum",token_stats.sum.usn_ms),("source_token_close_sum",token_stats.sum.close_ms),
            ("read_session_open",session_ms),("descriptor_construction",construction_ms),("progress_callbacks",callbacks_ms),
            ("persisted_load_total",total_start.elapsed().as_secs_f64()*1000.)]);
        Ok(Some(Catalog::from_persisted(packages,generation,ScanProgress { timings_ms,packages:progress.packages as u64,resources:progress.resources, ..ScanProgress::default() })))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use external_cas_assets::{ReadLimits, dbpf::CASP};
    use std::fs;
    fn package(path: &Path, ty: u32, instance: u64, payload: &[u8]) {
        let mut bytes = vec![0u8;96];
        bytes[..4].copy_from_slice(b"DBPF");
        bytes[4..8].copy_from_slice(&2u32.to_le_bytes()); bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[36..40].copy_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(payload);
        let index_at = bytes.len() as u32;
        bytes[64..68].copy_from_slice(&index_at.to_le_bytes());
        let mut index = Vec::new();
        for word in [0,ty,17,(instance>>32) as u32,instance as u32,96,0x80000000|payload.len() as u32,payload.len() as u32] { index.extend_from_slice(&word.to_le_bytes()); }
        index.extend_from_slice(&0u16.to_le_bytes()); index.extend_from_slice(&1u16.to_le_bytes());
        bytes[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes()); bytes.extend(index);
        fs::write(path,bytes).unwrap();
    }
    fn fixture() -> (tempfile::TempDir, Vec<PathBuf>, Catalog, CatalogCache) {
        let dir = tempfile::tempdir().unwrap();
        let roots=vec![dir.path().join("one.package"),dir.path().join("two.package"),dir.path().join("unused.package")];
        package(&roots[0],CASP,0xfedc_ba98_7654_3210,b"first payload");
        package(&roots[1],CASP,0xfedc_ba98_7654_3210,b"other payload");
        package(&roots[2],123,5,b"third payload");
        let cancel = AtomicBool::new(false);
        let catalog=Catalog::scan_roots(&roots,&cancel, |_|{}).unwrap();
        let mut cache=CatalogCache::open(dir.path().join("catalog.sqlite3")).unwrap();
        cache.publish_resource_catalog(&catalog,&cancel, |_|{}).unwrap();
        (dir,roots,catalog,cache)
    }
    #[test]
    fn complete_generation_queries_duplicates_and_hydrates_only_selected_packages() {
        let (_dir,roots,original,cache)=fixture(); let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap();
        assert!(loaded.by_key.is_empty());
        assert!(loaded.packages.iter().all(|p|!p.entries.is_hydrated()));
        let key=ResourceKey::new(CASP,17,0xfedc_ba98_7654_3210);
        assert_eq!(loaded.providers(key),original.providers(key));
        assert_eq!(loaded.casp_candidates(key.instance_id)[0].providers.len(),2);
        assert!(loaded.packages.iter().all(|p|!p.entries.is_hydrated()));
        let selected=loaded.providers(key)[0];
        let (index,entry)=loaded.provider(selected).unwrap();
        let actual=index.read_resource(entry,ReadLimits::default()).unwrap();
        let (expected_index,expected_entry)=original.provider(selected).unwrap();
        assert_eq!(actual,expected_index.read_resource(expected_entry,ReadLimits::default()).unwrap());
        assert_eq!(loaded.packages.iter().filter(|p|p.entries.is_hydrated()).count(),1);
        assert_eq!(loaded.keys_matching(CASP,None,None),vec![key]);
        loaded.validate_cached_sources(&cancel).unwrap();
    }
    #[test]
    fn restricted_views_remap_and_filter_all_queries_without_cloning_entries() {
        let (_dir,roots,original,cache)=fixture();let cancel=AtomicBool::new(false);
        assert!(original.restricted_to_paths(&roots[..1],&cancel).unwrap().is_none());
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        let paths=vec![roots[1].clone(),roots[0].clone()];
        let view=loaded.restricted_to_paths(&paths,&cancel).unwrap().unwrap();
        assert_eq!(view.packages.iter().map(|package|package.path.clone()).collect::<Vec<_>>(),paths.iter().map(|path|path.canonicalize().unwrap()).collect::<Vec<_>>());
        assert!(view.packages.iter().all(|package|!package.entries.is_hydrated()));
        let key=ResourceKey::new(CASP,17,0xfedc_ba98_7654_3210);
        assert_eq!(view.providers(key).as_ref(),[Provider{package_index:0,entry_index:0},Provider{package_index:1,entry_index:0}]);
        assert_eq!(view.keys_matching(CASP,Some(17),Some(key.instance_id)),vec![key]);
        assert!(view.keys_matching(123,None,None).is_empty());
        assert!(view.providers(ResourceKey::new(123,17,5)).is_empty());
        assert!(view.providers_of_type(123,&cancel).unwrap().is_empty());
        assert_eq!(view.providers_of_type(CASP,&cancel).unwrap().len(),2);
        assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        let selected=view.providers(key)[0];let (package,entry)=view.provider(selected).unwrap();
        assert_eq!(package.read_resource(entry,ReadLimits::default()).unwrap(),b"other payload");
        assert_eq!(view.packages.iter().filter(|package|package.entries.is_hydrated()).count(),1);
        assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        let nested=view.restricted_to_paths(&roots[..1],&cancel).unwrap().unwrap();
        let direct=loaded.restricted_to_paths(&roots[..1],&cancel).unwrap().unwrap();
        assert_eq!(nested.authenticated_source_identity(),direct.authenticated_source_identity());
        assert!(nested.restricted_to_paths(&roots[1..2],&cancel).is_err(),"cannot widen a nested view");
        assert!(nested.packages.iter().all(|package|!package.entries.is_hydrated()));
        view.validate_cached_sources(&cancel).unwrap();
    }
    #[test]
    fn restricted_views_keep_full_origin_freshness_and_descriptor_guards() {
        let (_dir,roots,_original,cache)=fixture();let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        assert!(loaded.restricted_to_paths(&[],&cancel).is_err());
        assert!(loaded.restricted_to_paths(&[roots[0].clone(),roots[0].clone()],&cancel).is_err());
        assert!(loaded.restricted_to_paths(&roots[..1],&AtomicBool::new(true)).is_err());
        let mut view=loaded.restricted_to_paths(&roots[..1],&cancel).unwrap().unwrap();
        let identity=view.authenticated_source_identity().unwrap();
        let reversed=loaded.restricted_to_paths(&[roots[1].clone(),roots[0].clone()],&cancel).unwrap().unwrap();
        assert_ne!(reversed.authenticated_source_identity(),Some(identity));
        view.packages[0].index_sha256[0]^=1;
        assert!(view.authenticated_source_identity().is_none());assert!(view.validate_cached_sources(&cancel).is_err());
        let view=loaded.restricted_to_paths(&roots[..1],&cancel).unwrap().unwrap();
        let writer=fs::File::options().write(true).open(&roots[2]).unwrap();
        assert!(view.validate_cached_sources(&cancel).is_err(),"an excluded open writer still revokes the complete original generation");drop(writer);
        let time=fs::metadata(&roots[2]).unwrap().modified().unwrap();let mut raw=fs::read(&roots[2]).unwrap();raw[96]^=1;fs::write(&roots[2],raw).unwrap();
        fs::File::options().write(true).open(&roots[2]).unwrap().set_times(fs::FileTimes::new().set_modified(time)).unwrap();
        assert!(view.validate_cached_sources(&cancel).is_err(),"excluded same-timestamp source changes cannot disappear behind a view");
        cache.connection.execute("UPDATE resource_locator SET key_group=18 WHERE package_index=0",[]).unwrap();
        assert!(view.authenticated_source_identity().is_none());
        assert!(view.providers_of_type(CASP,&cancel).is_err());
    }
    #[test]
    fn type_provider_query_is_complete_lazy_cancellable_and_revision_guarded() {
        let (_dir,roots,original,cache)=fixture();let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        for typ in [CASP,123,456] {
            assert_eq!(loaded.providers_of_type(typ,&cancel).unwrap(),original.providers_of_type(typ,&cancel).unwrap());
        }
        assert_eq!(loaded.providers_of_type(CASP,&cancel).unwrap().len(),2,"keep both same-TGI providers");
        let key=ResourceKey::new(CASP,17,0xfedc_ba98_7654_3210);
        assert_eq!(loaded.provider_count(key,&cancel).unwrap(),2);assert_eq!(loaded.provider_count(ResourceKey::default(),&cancel).unwrap(),0);
        assert!(matches!(loaded.provider_count(key,&AtomicBool::new(true)),Err(AssetError::Cancelled)));
        assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        assert!(matches!(loaded.providers_of_type(CASP,&AtomicBool::new(true)),Err(AssetError::Cancelled)));
        assert!(loaded.cached_error().is_none(),"cancellation must not poison the immutable cache");
        cache.connection.execute("UPDATE resource_locator SET key_group=18 WHERE package_index=0",[]).unwrap();
        assert!(loaded.providers_of_type(CASP,&cancel).is_err());
        assert!(loaded.cached_error().is_some());
        assert!(loaded.validate_cached_sources(&cancel).is_err());
    }
    #[test]
    fn background_browse_publication_preserves_active_generation_and_refuses_new_members() {
        let (dir,roots,original,mut cache)=fixture();let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        let identity=loaded.authenticated_source_identity().unwrap();
        assert!(!cache.publish_resource_catalog_if_unqualified(&original,&roots,&cancel,|_|panic!("must not start replacing an active generation")).unwrap());
        assert_eq!(loaded.authenticated_source_identity(),Some(identity));
        let inputs=dir.path().join("browse-inputs");fs::create_dir(&inputs).unwrap();
        package(&inputs.join("one.package"),CASP,9,b"own source");
        let browse_roots=vec![inputs.clone()];
        let browse=Catalog::scan_roots(&browse_roots,&cancel,|_|{}).unwrap();
        assert!(cache.invalidate_resource_catalog(loaded.persisted_revision().unwrap(),&cancel).unwrap());
        let mut changed=false;
        let result=cache.publish_resource_catalog_if_unqualified(&browse,&browse_roots,&cancel,|_|{
            if !changed {package(&inputs.join("new.package"),CASP,10,b"new member during publication");changed=true;}
        });
        assert!(matches!(result,Err(Error::Asset(AssetError::Changed))));
        assert!(cache.try_load_resource_catalog(&browse_roots,&cancel,|_|{}).unwrap().is_none());
        let current=Catalog::scan_roots(&browse_roots,&cancel,|_|{}).unwrap();
        assert!(cache.publish_resource_catalog_if_unqualified(&current,&browse_roots,&cancel,|_|{}).unwrap());
        cache.try_load_resource_catalog(&browse_roots,&cancel,|_|{}).unwrap().unwrap().validate_cached_sources(&cancel).unwrap();
    }
    #[test]
    fn authenticated_identity_is_stable_opaque_and_never_refreshes_old_source_tokens() {
        let (_dir,roots,original,mut cache)=fixture();let cancel=AtomicBool::new(false);
        assert!(original.authenticated_source_identity().is_none());
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        let identity=loaded.authenticated_source_identity().unwrap();
        assert_eq!(Some(identity),loaded.authenticated_source_identity());
        assert_eq!(Some(identity),cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap().authenticated_source_identity());
        assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        assert!(matches!(loaded.authenticated_source_identity_cancellable(&AtomicBool::new(true)),Err(AssetError::Cancelled)));
        let mut writer=fs::File::options().write(true).open(&roots[0]).unwrap();
        // Identity extraction must not query fresh tokens/leases or turn an old
        // prepared snapshot into a new one merely because a source changed.
        assert_eq!(loaded.authenticated_source_identity(),Some(identity));
        assert!(loaded.validate_cached_sources(&cancel).is_err());drop(writer);
        let modified=fs::metadata(&roots[0]).unwrap().modified().unwrap();let mut bytes=fs::read(&roots[0]).unwrap();bytes[96]^=1;fs::write(&roots[0],bytes).unwrap();
        writer=fs::File::options().write(true).open(&roots[0]).unwrap();writer.set_times(fs::FileTimes::new().set_modified(modified)).unwrap();drop(writer);
        assert_eq!(loaded.authenticated_source_identity(),Some(identity));assert!(loaded.validate_cached_sources(&cancel).is_err());
        assert!(cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().is_none());
        let current=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap();cache.publish_resource_catalog(&current,&cancel,|_|{}).unwrap();
        assert!(loaded.authenticated_source_identity().is_none());
        let fresh=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();assert_ne!(fresh.authenticated_source_identity().unwrap(),identity);
    }
    #[test]
    fn authenticated_identity_refuses_public_descriptor_and_foreign_entry_mutations() {
        let (dir,roots,_original,cache)=fixture();let cancel=AtomicBool::new(false);
        for mutation in 0..8 {
            let mut loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
            assert!(loaded.authenticated_source_identity().is_some());
            match mutation {
                0=>loaded.packages.swap(0,1),
                1=>{loaded.packages.pop();},
                2=>loaded.packages[0].path=loaded.packages[1].path.clone(),
                3=>loaded.packages[0].index_sha256[0]^=1,
                4=>loaded.packages[0].file_size^=1,
                5=>loaded.packages[0].entries[0].offset^=1,
                6=>{let original=&loaded.packages[0].entries[0];let foreign=dir.path().join("foreign.fixture");package(&foreign,original.key.type_id,original.key.instance_id^1,b"third payload");
                    let other=PackageIndex::open(foreign).unwrap();assert_eq!(loaded.packages[0].entries.entry_count(),other.entries.entry_count());assert_eq!(loaded.packages[0].entries.casp_count(),other.entries.casp_count());
                    loaded.packages[0].entries=other.entries;assert!(loaded.packages[0].reader().is_err());},
                _=>{let entry=loaded.packages[0].entries[0].clone();loaded.packages[0].entries.push(entry);},
            }
            assert!(loaded.authenticated_source_identity().is_none(),"mutation {mutation}");assert!(loaded.validate_cached_sources(&cancel).is_err(),"mutation {mutation}");
        }
    }
    #[test]
    fn authenticated_identity_refuses_changed_database_schema_and_generation() {
        for schema_change in [false,true] {
            let (_dir,roots,_original,cache)=fixture();let cancel=AtomicBool::new(false);let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
            assert!(loaded.authenticated_source_identity().is_some());
            if schema_change {cache.connection.execute_batch("CREATE INDEX own_schema_test ON resource_locator(key_group);").unwrap();}
            else {cache.connection.execute("DELETE FROM resource_locator WHERE package_index=0",[]).unwrap();}
            assert!(loaded.authenticated_source_identity().is_none());
        }
    }
    #[test]
    fn generation_digest_binds_every_original_token_field_order_header_and_bounds() {
        let (_dir,roots,catalog,_cache)=fixture();let cancel=AtomicBool::new(false);
        let sources=catalog.packages.iter().map(|package|(package.path.clone(),source_token::observe(&package.path,&cancel).unwrap())).collect::<Vec<_>>();
        let descriptors=catalog.packages.iter().map(|package|(package.path.clone(),package.index_sha256,package.index_snapshot(&cancel).unwrap().header,package.entries.entry_count(),package.entries.live_count(),package.entries.casp_count())).collect::<Vec<_>>();
        let original=generation_identity(5,7,&roots,&sources,&descriptors,&cancel).unwrap();
        let mutations:[fn(&mut SourceToken);7]=[|token|token.volume_serial^=1,|token|token.file_id[0]^=1,|token|token.usn+=1,
            |token|token.change_time^=1,|token|token.size+=1,|token|token.modified^=1,|token|token.created^=1];
        for mutate in mutations {let mut changed=sources.clone();mutate(&mut changed[0].1);assert_ne!(generation_identity(5,7,&roots,&changed,&descriptors,&cancel).unwrap(),original);}
        let mut reordered=sources.clone();let mut reordered_descriptors=descriptors.clone();reordered.swap(0,1);reordered_descriptors.swap(0,1);
        assert_ne!(generation_identity(5,7,&roots,&reordered,&reordered_descriptors,&cancel).unwrap(),original);
        let mut changed_roots=roots.clone();changed_roots.reverse();assert_ne!(generation_identity(5,7,&changed_roots,&sources,&descriptors,&cancel).unwrap(),original);
        let mut changed=descriptors.clone();changed[0].2[95]^=1;assert_ne!(generation_identity(5,7,&roots,&sources,&changed,&cancel).unwrap(),original);
        let mut changed=descriptors.clone();changed[0].1[0]^=1;assert_ne!(generation_identity(5,7,&roots,&sources,&changed,&cancel).unwrap(),original);
        let mut changed=descriptors.clone();changed[0].3+=1;assert_ne!(generation_identity(5,7,&roots,&sources,&changed,&cancel).unwrap(),original);
        assert_ne!(generation_identity(6,7,&roots,&sources,&descriptors,&cancel).unwrap(),original);
        assert_ne!(generation_identity(5,8,&roots,&sources,&descriptors,&cancel).unwrap(),original);
        assert!(matches!(generation_identity(5,7,&roots,&sources,&descriptors,&AtomicBool::new(true)),Err(Error::Cancelled)));
    }
    #[test]
    fn source_tokens_detect_same_timestamp_payload_changes_and_new_membership() {
        let (dir,roots,_original,cache)=fixture(); let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap();
        let time=fs::metadata(&roots[0]).unwrap().modified().unwrap();
        let mut bytes=fs::read(&roots[0]).unwrap(); bytes[96]^=1; fs::write(&roots[0],bytes).unwrap();
        fs::File::options().write(true).open(&roots[0]).unwrap().set_times(fs::FileTimes::new().set_modified(time)).unwrap();
        assert!(cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().is_none());
        assert!(loaded.validate_cached_sources(&cancel).is_err());
        let added=dir.path().join("added.package"); package(&added,1,2,b"fresh");
        assert!(cache.try_load_resource_catalog(&[dir.path().to_path_buf()],&cancel, |_|{}).unwrap().is_none());
    }
    #[test]
    fn newly_added_package_and_public_package_reordering_refuse_publication() {
        let (dir,_roots,_original,cache)=fixture();let cancel=AtomicBool::new(false);
        let roots=vec![dir.path().to_path_buf()];
        let mut loaded=cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap();
        loaded.packages.swap(0,1);
        assert!(loaded.validate_cached_sources(&cancel).is_err());
        loaded.packages.swap(0,1);loaded.validate_cached_sources(&cancel).unwrap();
        package(&dir.path().join("new.package"),567,890,b"a new provider");
        assert!(loaded.validate_cached_sources(&cancel).is_err());
    }
    #[test]
    fn locator_and_blob_mutation_invalidate_existing_and_future_generation() {
        for sql in ["DELETE FROM resource_locator WHERE package_index=0", "UPDATE resource_package SET raw_index=x'01' WHERE package_index=0", "UPDATE resource_package SET live_count=0 WHERE package_index=0"] {
            let (_dir,roots,_original,cache)=fixture(); let cancel=AtomicBool::new(false);
            let loaded=cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap();
            cache.connection.execute(sql,[]).unwrap();
            assert!(cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().is_none());
            let _=loaded.providers(ResourceKey::new(CASP,17,0xfedc_ba98_7654_3210));
            assert!(loaded.validate_cached_sources(&cancel).is_err());
        }
    }
    #[test]
    fn cancelled_publication_rolls_back_prior_complete_generation() {
        let (_dir,roots,original,mut cache)=fixture(); let cancel=AtomicBool::new(false);
        let result=cache.publish_resource_catalog(&original,&cancel, |_|cancel.store(true,Ordering::Relaxed));
        assert!(matches!(result,Err(Error::Cancelled)));
        cancel.store(false,Ordering::Relaxed);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap();
        loaded.validate_cached_sources(&cancel).unwrap();
    }
    #[test]
    fn failed_sql_write_preserves_prior_complete_generation() {
        let (_dir,roots,original,mut cache)=fixture();let cancel=AtomicBool::new(false);
        cache.connection.pragma_update(None,"query_only",true).unwrap();
        assert!(cache.publish_resource_catalog(&original,&cancel, |_|{}).is_err());
        cache.connection.pragma_update(None,"query_only",false).unwrap();
        cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap().validate_cached_sources(&cancel).unwrap();
    }
    #[test]
    fn missing_trigger_refuses_reuse_and_concurrent_schema_changes_refuse_existing_catalog() {
        let (_dir,roots,_original,cache)=fixture(); let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().unwrap();
        cache.connection.execute_batch("DROP TRIGGER resource_package_update; UPDATE resource_package SET raw_index=zeroblob(length(raw_index)) WHERE package_index=0;").unwrap();
        assert!(cache.try_load_resource_catalog(&roots,&cancel, |_|{}).unwrap().is_none());
        assert!(loaded.packages[0].entries.validated().is_err());
        assert!(loaded.validate_cached_sources(&cancel).is_err());
    }
    #[test]
    fn authenticated_namespace_matches_eager_entries_without_hydrating_packages(){
        use external_cas_assets::scan::LocatorLimits;
        let(_dir,roots,original,cache)=fixture();let cancel=AtomicBool::new(false);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
        let namespace=loaded.authenticated_locator_namespace(CASP,Some(17),LocatorLimits::default(),&cancel).unwrap().unwrap();
        assert!(namespace.catalog_matches(&loaded));assert!(!namespace.catalog_matches(&original));assert_eq!(namespace.source_identity(),loaded.authenticated_source_identity().unwrap());
        let expected=original.providers_of_type(CASP,&cancel).unwrap();assert_eq!(namespace.entries().len(),expected.len());
        for(row,(key,provider))in namespace.entries().iter().zip(expected){assert_eq!(row.provider,provider);assert_eq!(row.entry.key,key);assert_eq!(row.entry,original.provider(provider).unwrap().1.clone());assert_eq!(namespace.entry(provider),Some(&row.entry));}
        assert_eq!(namespace.keys().collect::<Vec<_>>(),original.keys_matching(CASP,Some(17),None));
        assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        loaded.validate_cached_sources(&cancel).unwrap();
        assert!(original.authenticated_locator_namespace(CASP,None,LocatorLimits::default(),&cancel).unwrap().is_none());
        drop(namespace);
        let empty=loaded.authenticated_locator_namespace(0xdeadbeef,None,LocatorLimits::default(),&cancel).unwrap().unwrap();assert!(empty.entries().is_empty());assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
    }
    #[test]
    fn authenticated_namespace_detects_sql_omission_and_corrupt_zero_match_package(){
        use external_cas_assets::scan::LocatorLimits;
        for damage in ["DELETE FROM resource_locator WHERE package_index=(SELECT min(package_index) FROM resource_locator WHERE key_type=55242443)","UPDATE resource_package SET raw_index=zeroblob(length(raw_index)) WHERE package_index=(SELECT package_index FROM resource_locator WHERE key_type=123)"]{
            let(_dir,roots,_original,cache)=fixture();let cancel=AtomicBool::new(false);let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();
            let revision=loaded.persisted_revision().unwrap();
            // Deliberately simulate damaged persisted rows whose revision word
            // was also restored. Only this disposable fixture bypasses normal
            // invalidation; the complete raw-index projection must still fail.
            cache.connection.execute_batch("BEGIN IMMEDIATE").unwrap();cache.connection.execute(damage,[]).unwrap();cache.connection.execute("UPDATE resource_generation SET revision=?1,qualified=1 WHERE id=1",[revision]).unwrap();cache.connection.execute_batch("COMMIT").unwrap();
            assert!(loaded.authenticated_source_identity().is_some(),"logical revision alone intentionally still matches this corrupted fixture");
            assert!(loaded.authenticated_locator_namespace(CASP,Some(17),LocatorLimits::default(),&cancel).is_err(),"all-package streaming must catch {damage}");
            assert!(loaded.cached_error().is_some());assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));
        }
    }
    #[test]
    fn authenticated_namespace_cancel_and_budget_refuse_partial_outputs(){
        use external_cas_assets::scan::LocatorLimits;
        let(_dir,roots,_original,cache)=fixture();
        for limits in [LocatorLimits{max_locators:1,max_output_bytes:32*1024*1024},LocatorLimits{max_locators:131072,max_output_bytes:1}]{let cancel=AtomicBool::new(false);let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();assert!(matches!(loaded.authenticated_locator_namespace(CASP,None,limits,&cancel),Err(AssetError::Budget{..})));assert!(loaded.packages.iter().all(|package|!package.entries.is_hydrated()));assert!(loaded.cached_error().is_none());assert!(loaded.authenticated_locator_namespace(CASP,None,LocatorLimits::default(),&cancel).unwrap().is_some());}
        let cancel=AtomicBool::new(false);let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();cancel.store(true,Ordering::Relaxed);assert!(matches!(loaded.authenticated_locator_namespace(CASP,None,LocatorLimits::default(),&cancel),Err(AssetError::Cancelled)));assert!(loaded.cached_error().is_none());cancel.store(false,Ordering::Relaxed);assert!(loaded.authenticated_locator_namespace(CASP,None,LocatorLimits::default(),&cancel).unwrap().is_some());
    }
}
