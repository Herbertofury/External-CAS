// SPDX-License-Identifier: GPL-3.0-or-later
//! Deferred BASE/subset views of one original complete resource generation.
//! Selection is explicit source membership, not inferred game load precedence.
use super::*;
use rusqlite::types::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

struct View {
    origin: Arc<Generation>,
    indices: Vec<usize>,
    reverse: HashMap<usize, usize>,
    allowed_json: String,
    identity: [u8; 32],
}
impl View {
    fn descriptors(&self, packages: &[PackageIndex], cancel: &AtomicBool) -> external_cas_assets::Result<()> {
        if packages.len() != self.indices.len() { return Err(AssetError::Changed); }
        for (package, original) in packages.iter().zip(&self.indices) {
            if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
            let (path, token) = &self.origin.sources[*original];
            let (count, live, casp) = self.origin.descriptor_bounds[*original];
            if package.path != *path || package.file_size != token.size || package.index_sha256 != self.origin.index_hashes[*original]
                || package.entries.entry_count() != count || package.entries.live_count() != live || package.entries.casp_count() != casp { return Err(AssetError::Changed); }
        }
        Ok(())
    }
    fn rows(&self, sql: &str, values: &[Value], cancel: &AtomicBool) -> external_cas_assets::Result<Vec<(ResourceKey, Provider)>> {
        if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
        let connection = self.origin.connection.lock().map_err(asset_error)?;
        let tx = connection.unchecked_transaction().map_err(asset_error)?;
        self.origin.check(&tx)?;
        let guard = ProgressGuard::new(&tx, cancel);
        let mut statement = tx.prepare_cached(sql).map_err(asset_error)?;
        let mut rows = statement.query(rusqlite::params_from_iter(values)).map_err(asset_error)?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().map_err(|error| if cancel.load(Ordering::Relaxed) { AssetError::Cancelled } else { asset_error(error) })? {
            if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
            let typ: u32 = row.get(0).map_err(asset_error)?;
            let group: u32 = row.get(1).map_err(asset_error)?;
            let instance: Vec<u8> = row.get(2).map_err(asset_error)?;
            let package: i64 = row.get(3).map_err(asset_error)?;
            let entry: i64 = row.get(4).map_err(asset_error)?;
            let original = usize::try_from(package).map_err(asset_error)?;
            let local = self.reverse.get(&original).ok_or_else(|| asset_error("restricted query returned an unselected source"))?;
            if entry < 0 || entry as usize >= self.origin.descriptor_bounds[original].0 { return Err(asset_error("restricted provider ordinal outside original bounds")); }
            let instance = u64::from_le_bytes(instance.try_into().map_err(|_| asset_error("restricted instance extent"))?);
            result.push((ResourceKey::new(typ, group, instance), Provider { package_index: *local, entry_index: entry as usize }));
        }
        drop(rows); drop(statement); drop(guard);
        self.origin.check(&tx)?;
        tx.commit().map_err(asset_error)?;
        result.sort_by_key(|(_, provider)| (provider.package_index, provider.entry_index));
        Ok(result)
    }
}
impl CatalogLookup for View {
    fn provider_count(&self,key:ResourceKey,cancel:&AtomicBool)->external_cas_assets::Result<usize> {
        if cancel.load(Ordering::Relaxed){return Err(AssetError::Cancelled);}
        let connection=self.origin.connection.lock().map_err(asset_error)?;let tx=connection.unchecked_transaction().map_err(asset_error)?;self.origin.check(&tx)?;let guard=ProgressGuard::new(&tx,cancel);
        let count:i64=tx.query_row("SELECT count(*) FROM resource_locator WHERE key_type=?1 AND key_group=?2 AND key_instance=?3 AND package_index IN (SELECT value FROM json_each(?4))",params![key.type_id,key.group_id,key.instance_id.to_le_bytes().as_slice(),self.allowed_json],|row|row.get(0)).map_err(|error|if cancel.load(Ordering::Relaxed){AssetError::Cancelled}else{asset_error(error)})?;
        drop(guard);self.origin.check(&tx)?;tx.commit().map_err(asset_error)?;usize::try_from(count).map_err(asset_error)
    }
    fn revision(&self) -> i64 { self.origin.revision }
    fn authenticated_source_identity(&self, packages: &[PackageIndex], cancel: &AtomicBool) -> external_cas_assets::Result<Option<[u8; 32]>> {
        self.descriptors(packages, cancel)?;
        let connection = self.origin.connection.lock().map_err(asset_error)?;
        self.origin.check(&connection)?;
        Ok(Some(self.identity))
    }
    fn restricted_to_paths(self: Arc<Self>, paths: &[PathBuf], cancel: &AtomicBool) -> external_cas_assets::Result<Option<Catalog>> {
        restrict(self.origin.clone(), paths, Some(&self.reverse), cancel).map(Some)
    }
    fn providers(&self, key: ResourceKey) -> external_cas_assets::Result<Vec<Provider>> {
        self.rows("SELECT key_type,key_group,key_instance,package_index,entry_index FROM resource_locator WHERE key_type=? AND key_group=? AND key_instance=? AND package_index IN (SELECT value FROM json_each(?)) ORDER BY package_index,entry_index",
            &[Value::Integer(key.type_id as i64), Value::Integer(key.group_id as i64), Value::Blob(key.instance_id.to_le_bytes().to_vec()), Value::Text(self.allowed_json.clone())], &AtomicBool::new(false))
            .map(|rows| rows.into_iter().map(|(_, provider)| provider).collect())
    }
    fn keys(&self, typ: u32, group: Option<u32>, instance: Option<u64>) -> external_cas_assets::Result<Vec<ResourceKey>> {
        let connection = self.origin.connection.lock().map_err(asset_error)?;
        let tx = connection.unchecked_transaction().map_err(asset_error)?;
        self.origin.check(&tx)?;
        let mut sql = "SELECT DISTINCT key_group,key_instance FROM resource_locator WHERE key_type=? AND package_index IN (SELECT value FROM json_each(?))".to_owned();
        let mut values = vec![Value::Integer(typ as i64), Value::Text(self.allowed_json.clone())];
        if let Some(group) = group { sql.push_str(" AND key_group=?"); values.push(Value::Integer(group as i64)); }
        if let Some(instance) = instance { sql.push_str(" AND key_instance=?"); values.push(Value::Blob(instance.to_le_bytes().to_vec())); }
        let mut statement = tx.prepare_cached(&sql).map_err(asset_error)?;
        let mut rows = statement.query(rusqlite::params_from_iter(&values)).map_err(asset_error)?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().map_err(asset_error)? {
            let group: u32 = row.get(0).map_err(asset_error)?;
            let instance: Vec<u8> = row.get(1).map_err(asset_error)?;
            result.push(ResourceKey::new(typ, group, u64::from_le_bytes(instance.try_into().map_err(|_| asset_error("restricted key instance extent"))?)));
        }
        drop(rows); drop(statement);
        self.origin.check(&tx)?; tx.commit().map_err(asset_error)?;
        result.sort(); Ok(result)
    }
    fn providers_of_type(&self, typ: u32, cancel: &AtomicBool) -> external_cas_assets::Result<Vec<(ResourceKey, Provider)>> {
        self.rows("SELECT key_type,key_group,key_instance,package_index,entry_index FROM resource_locator WHERE key_type=? AND package_index IN (SELECT value FROM json_each(?)) ORDER BY package_index,entry_index",
            &[Value::Integer(typ as i64), Value::Text(self.allowed_json.clone())], cancel)
    }
    fn validate(&self, packages: &[PackageIndex], cancel: &AtomicBool) -> external_cas_assets::Result<()> {
        self.descriptors(packages, cancel)?;
        // Omitted sources cannot become invisible to generation freshness.
        self.origin.validate_inventory_sources(cancel)
    }
}

pub(super) fn restrict(origin: Arc<Generation>, paths: &[PathBuf], allowed: Option<&HashMap<usize, usize>>, cancel: &AtomicBool) -> external_cas_assets::Result<Catalog> {
    if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
    if paths.is_empty() { return Err(asset_error("restricted source set is empty")); }
    let original_paths = origin.sources.iter().enumerate().map(|(index, (path, _))| (path.as_path(), index)).collect::<HashMap<_, _>>();
    let mut indices = Vec::with_capacity(paths.len());
    let mut reverse = HashMap::with_capacity(paths.len());
    for path in paths {
        if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
        let canonical = path.canonicalize()?;
        let original = *original_paths.get(canonical.as_path()).ok_or_else(|| asset_error("restricted source is outside the authenticated origin"))?;
        if allowed.is_some_and(|selected| !selected.contains_key(&original)) { return Err(asset_error("nested source view cannot widen its parent membership")); }
        if reverse.insert(original, indices.len()).is_some() { return Err(asset_error("restricted source set contains duplicate canonical paths")); }
        indices.push(original);
    }
    let mut headers = Vec::with_capacity(indices.len());
    {
        let connection = origin.connection.lock().map_err(asset_error)?;
        let tx = connection.unchecked_transaction().map_err(asset_error)?;
        origin.check(&tx)?;
        for original in &indices {
            if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
            let header: Vec<u8> = tx.query_row("SELECT header FROM resource_package WHERE package_index=?1", [*original as i64], |row| row.get(0)).map_err(asset_error)?;
            if header.len() != 96 { return Err(asset_error("restricted original header extent")); }
            headers.push(header);
        }
        origin.check(&tx)?; tx.commit().map_err(asset_error)?;
    }
    let mut packages = Vec::with_capacity(indices.len());
    let mut resources = 0u64;
    for (original, header) in indices.iter().zip(headers) {
        if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); }
        let retained = origin.clone(); let ordinal = *original; let sha = origin.index_hashes[ordinal];
        let loader = Arc::new(move |cancel: &AtomicBool| { if cancel.load(Ordering::Relaxed) { return Err(AssetError::Cancelled); } retained.snapshot(ordinal, sha) });
        let (count, live, casp) = origin.descriptor_bounds[ordinal];
        resources = resources.checked_add(count as u64).ok_or_else(|| asset_error("restricted source count overflow"))?;
        packages.push(PackageIndex::deferred(origin.sources[ordinal].0.clone(), sha, &header, count, live, casp, loader)?);
    }
    let mut hash = Sha256::new(); hash.update(b"external-cas.restricted-resource-generation.v1\0"); hash.update(origin.source_identity); hash.update((indices.len() as u64).to_le_bytes());
    for original in &indices { hash.update((*original as u64).to_le_bytes()); }
    let allowed_json = serde_json::to_string(&indices).map_err(asset_error)?;
    let identity = hash.finalize().into();
    let progress = ScanProgress { packages: packages.len() as u64, files: packages.len() as u64, resources, ..Default::default() };
    let view = Arc::new(View { origin, indices, reverse, allowed_json, identity });
    Ok(Catalog::from_persisted(packages, view, progress))
}
