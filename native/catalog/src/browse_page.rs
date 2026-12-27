// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded pages from complete, source-bound packages in a possibly partial
//! metadata inventory. A page never represents a complete in-memory Library.
use super::*;
use external_cas_assets::{Catalog, ReadLimits, scan::Provider};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_PACKAGES: usize = 65536;
const MAX_QUERY: usize = 4096;
const MAX_WORDS: usize = 64;
const MAX_TEXT: usize = 65536;
const MAX_PATH_KEY: usize = 131072;
const MAX_JSON_ROW: usize = 2 * 1024 * 1024;
const MAX_PAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SESSION_BYTES: usize = 32 * 1024 * 1024;
const MAX_PAGE_ROWS: usize = 128;
const READ_RESERVE: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, serde::Serialize)]
pub struct BrowseCoverage {
    pub source_packages: usize,
    pub source_casp_providers: u64,
    pub indexed_packages: usize,
    pub indexed_rows: u64,
    pub unsupported_rows: u64,
    pub pending_packages: usize,
    pub legacy_or_slow_packages: usize,
    /// Publication coverage, not a claim that this page contains every row or
    /// that unseen JSON has been decoded by the current parser.
    pub all_source_packages_indexed: bool,
}
#[derive(Clone, Debug)]
pub struct BrowseQuery {
    pub generation: u64,
    pub text: String,
    pub body_type: Option<u32>,
    pub limit: usize,
    pub after: Option<BrowseCursor>,
}
impl Default for BrowseQuery {
    fn default() -> Self { Self { generation:0,text:String::new(),body_type:None,limit:MAX_PAGE_ROWS,after:None } }
}
/// Opaque keyset cursor: callers cannot change its source, query or epoch.
#[derive(Clone, Debug)]
pub struct BrowseCursor {
    source: [u8;32], revision: i64, query: [u8;32], generation: u64,
    name: String, key: ResourceKey, path_key: Vec<u8>, ordinal: usize,
}
pub struct BrowseRow {
    pub provider: Provider,
    pub key: ResourceKey,
    pub source_path: PathBuf,
    pub index_sha256: [u8;32],
    pub payload_sha256: [u8;32],
    /// Exact visible cached metadata, independently compared with a fresh
    /// pinned source decode. Selection/editing retains its own fresh guards.
    pub casp: CasPart,
}
pub struct BrowsePage {
    pub query_generation: u64,
    pub source_identity: [u8;32],
    pub metadata_revision: i64,
    pub rows: Vec<BrowseRow>,
    pub next: Option<BrowseCursor>,
    pub coverage: BrowseCoverage,
    pub decoded_json_rows: usize,
    pub decoded_json_bytes: usize,
    pub owned_bytes_upper_bound: usize,
}
struct Member { source:usize, epoch:MetadataSourceEpoch }
pub struct BrowseSession {
    source: [u8;32], revision: i64, members:BTreeMap<i64,Member>, allowed:String,
    coverage:BrowseCoverage,
}
fn revision(connection:&rusqlite::Connection,cancel:&AtomicBool)->Result<i64> {
    sql(connection.query_row("SELECT revision FROM cache_metadata WHERE id=1",[],|row|row.get(0)),cancel)
}
fn resource_identity(catalog:&Catalog,cancel:&AtomicBool)->Result<Option<[u8;32]>> {
    Ok(catalog.authenticated_source_identity_cancellable(cancel)?)
}
fn changed(message:&str)->Error {Error::UnqualifiedScope(format!("paged browse: {message}; refresh the browse session"))}
fn checked_text(row:&rusqlite::Row<'_>,index:usize,max:usize)->rusqlite::Result<String> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Text(bytes) if bytes.len()<=max => std::str::from_utf8(bytes).map(str::to_owned).map_err(|_|rusqlite::Error::InvalidQuery),
        _=>Err(rusqlite::Error::InvalidQuery),
    }
}
fn checked_blob(row:&rusqlite::Row<'_>,index:usize,max:usize)->rusqlite::Result<Vec<u8>> {
    match row.get_ref(index)? {rusqlite::types::ValueRef::Blob(bytes) if bytes.len()<=max=>Ok(bytes.to_vec()),_=>Err(rusqlite::Error::InvalidQuery)}
}
impl CatalogCache {
    /// No CASP JSON is read here. Only complete, current, token-qualified
    /// packages participate. Missing/legacy metadata stays pending for the
    /// existing background indexer; source errors are never silently skipped.
    /// None requests the established eager-catalog fallback.
    pub fn begin_browse(&self,catalog:&Catalog,cancel:&AtomicBool)->Result<Option<BrowseSession>> {
        cancelled(cancel)?;
        let Some(source)=resource_identity(catalog,cancel)? else {return Ok(None);};
        if catalog.packages.len()>MAX_PACKAGES {return Err(Error::Invalid("paged browse source package bound".into()));}
        catalog.validate_cached_sources(cancel)?;
        let tx=self.connection.unchecked_transaction()?;let guard=ProgressGuard::new(&tx,cancel);
        let revision=revision(&tx,cancel)?;
        let mut lookup=tx.prepare_cached("SELECT id,source_identity_json,(SELECT count(*) FROM part WHERE package_id=p.id),(SELECT count(*) FROM unsupported WHERE package_id=p.id),(SELECT count(*) FROM part e JOIN unsupported u ON u.package_id=e.package_id AND u.entry_index=e.entry_index WHERE e.package_id=p.id),(SELECT count(*) FROM part e WHERE e.package_id=p.id AND (e.key_type<>?3 OR e.entry_index<0 OR e.entry_index>=?4)) FROM package p WHERE path_key=?1 AND fingerprint_sha=?2 AND expected_casp_count=?5")?;
        let mut coverage=BrowseCoverage{source_packages:0,source_casp_providers:0,indexed_packages:0,indexed_rows:0,unsupported_rows:0,pending_packages:0,legacy_or_slow_packages:0,all_source_packages_indexed:false};
        let mut members=BTreeMap::new();let mut session_bytes=4096usize;
        for (source_index,package) in catalog.packages.iter().enumerate() {
            cancelled(cancel)?;
            let count=package.entries.casp_count();if count==0 {continue;}
            coverage.source_packages+=1;coverage.source_casp_providers=coverage.source_casp_providers.checked_add(count as u64).ok_or_else(||Error::Invalid("paged browse source count overflow".into()))?;
            let fingerprint=scope::fingerprint_signature(&package.fingerprint());
            let row:Option<(i64,Option<String>,i64,i64,i64,i64)>=sql(lookup.query_row(params![path_key(&package.path),fingerprint.as_slice(),CASP,package.entries.entry_count() as i64,count as i64],|row|{
                let token=match row.get_ref(1)? {rusqlite::types::ValueRef::Null=>None,rusqlite::types::ValueRef::Text(bytes) if bytes.len()<=16384=>Some(std::str::from_utf8(bytes).map_err(|_|rusqlite::Error::InvalidQuery)?.to_owned()),_=>return Err(rusqlite::Error::InvalidQuery)};
                Ok((row.get(0)?,token,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))
            }).optional(),cancel)?;
            let Some((id,stored,rows,unsupported,overlap,invalid))=row else {coverage.pending_packages+=1;continue;};
            if rows<0 || unsupported<0 || overlap!=0 || invalid!=0 || rows.checked_add(unsupported)!=Some(count as i64) {
                return Err(changed("cached source package records are incomplete or invalid"));
            }
            let _lease=SourceLease::acquire(&package.path)?;
            if metadata_epoch::stored_matches(stored.as_deref(),package,cancel)?!=Some(true) {
                coverage.pending_packages+=1;coverage.legacy_or_slow_packages+=1;continue;
            }
            let epoch=MetadataSourceEpoch::capture_under_lease(package,cancel)?;
            if !epoch.has_change_token() {return Err(changed("source change tokens are unavailable"));}
            session_bytes=session_bytes.checked_add(path_key(&package.path).len().saturating_mul(2).saturating_add(1024)).ok_or_else(||Error::Invalid("paged browse session heap overflow".into()))?;
            if session_bytes>MAX_SESSION_BYTES {return Err(Error::Invalid("paged browse session heap budget exceeded".into()));}
            if members.insert(id,Member{source:source_index,epoch}).is_some() {return Err(changed("source package membership is duplicated"));}
            coverage.indexed_packages+=1;coverage.indexed_rows+=rows as u64;coverage.unsupported_rows+=unsupported as u64;
        }
        drop(lookup);drop(guard);sql(tx.commit(),cancel)?;cancelled(cancel)?;
        coverage.all_source_packages_indexed=coverage.pending_packages==0;
        let allowed=serde_json::to_string(&members.keys().copied().collect::<Vec<_>>())?;
        Ok(Some(BrowseSession{source,revision,members,allowed,coverage}))
    }
}
struct Header {id:i64,member:i64,ordinal:usize,key:ResourceKey,name:String,body:u32,sha:[u8;32],path:Vec<u8>,json:usize}
impl BrowseSession {
    pub fn coverage(&self)->&BrowseCoverage {&self.coverage}
    pub fn metadata_revision(&self)->i64 {self.revision}
    /// Refresh this session when the metadata revision changes. This is how a
    /// first background scan exposes newly committed complete packages without
    /// treating the current partial inventory as the complete library.
    pub fn page(&self,cache:&CatalogCache,catalog:&Catalog,query:&BrowseQuery,cancel:&AtomicBool)->Result<BrowsePage> {
        self.page_inner(cache,catalog,query,cancel,||{})
    }
    fn page_inner(&self,cache:&CatalogCache,catalog:&Catalog,query:&BrowseQuery,cancel:&AtomicBool,before_final:impl FnOnce())->Result<BrowsePage> {
        cancelled(cancel)?;
        if resource_identity(catalog,cancel)?!=Some(self.source) {return Err(changed("resource generation differs"));}
        if query.limit==0 || query.limit>MAX_PAGE_ROWS || query.text.len()>MAX_QUERY {return Err(Error::Invalid("paged browse query/limit bound".into()));}
        let normalized=query.text.to_lowercase();let words=normalized.split_whitespace().collect::<Vec<_>>();
        if words.len()>MAX_WORDS {return Err(Error::Invalid("paged browse query word bound".into()));}
        let query_hash:[u8;32]=Sha256::digest(serde_json::to_vec(&(normalized.clone(),query.body_type,query.generation))?).into();
        if let Some(cursor)=&query.after {
            if cursor.source!=self.source || cursor.revision!=self.revision || cursor.query!=query_hash || cursor.generation!=query.generation
                || cursor.name.len()>MAX_TEXT || cursor.path_key.len()>MAX_PATH_KEY {return Err(changed("cursor belongs to another query or source epoch"));}
        }
        let tx=cache.connection.unchecked_transaction()?;let guard=ProgressGuard::new(&tx,cancel);
        if revision(&tx,cancel)?!=self.revision {return Err(changed("metadata publication advanced"));}
        let mut values=vec![rusqlite::types::Value::Text(self.allowed.clone())];
        let mut statement=String::from("SELECT e.id,e.package_id,e.entry_index,e.key_type,e.key_group,e.key_instance,e.name,e.body_type,e.payload_sha,p.path_key,length(e.casp_json),typeof(e.casp_json) FROM part e JOIN package p ON p.id=e.package_id");
        let anchor=words.iter().find_map(|word|{let text=word.chars().take(3).collect::<String>();(text.chars().count()==3).then_some(text)});
        if let Some(anchor)=anchor {statement.push_str(" JOIN gram g ON g.part_id=e.id AND g.gram=?2");values.push(anchor.into());}
        statement.push_str(" WHERE e.package_id IN (SELECT value FROM json_each(?1))");
        if let Some(body)=query.body_type {values.push((body as i64).into());statement.push_str(&format!(" AND e.body_type=?{}",values.len()));}
        for word in words {values.push(word.to_owned().into());statement.push_str(&format!(" AND instr(e.search_norm,?{})>0",values.len()));}
        if let Some(cursor)=&query.after {
            let start=values.len()+1;values.extend([cursor.name.clone().into(),(cursor.key.type_id as i64).into(),(cursor.key.group_id as i64).into(),cursor.key.instance_id.to_be_bytes().to_vec().into(),cursor.path_key.clone().into(),(cursor.ordinal as i64).into()]);
            statement.push_str(&format!(" AND (e.name COLLATE BINARY,e.key_type,e.key_group,e.key_instance,p.path_key,e.entry_index)>(?{start},?{},?{},?{},?{},?{})",start+1,start+2,start+3,start+4,start+5));
        }
        values.push((query.limit as i64+1).into());statement.push_str(&format!(" ORDER BY e.name COLLATE BINARY,e.key_type,e.key_group,e.key_instance,p.path_key,e.entry_index LIMIT ?{}",values.len()));
        let mut prepared=tx.prepare(&statement)?;let mut source=prepared.query(rusqlite::params_from_iter(values))?;
        let mut headers=Vec::with_capacity(query.limit+1);let mut owned=READ_RESERVE+65536usize;
        while let Some(row)=sql(source.next(),cancel)? {
            cancelled(cancel)?;
            let header=Header{id:row.get(0)?,member:row.get(1)?,ordinal:usize_value(row.get(2)?)?,key:ResourceKey::new(u32_value(row.get(3)?)?,u32_value(row.get(4)?)?,u64::from_be_bytes(fixed(checked_blob(row,5,8)?)?)),name:checked_text(row,6,MAX_TEXT)?,body:u32_value(row.get(7)?)?,sha:fixed(checked_blob(row,8,32)?)?,path:checked_blob(row,9,MAX_PATH_KEY)?,json:usize_value(row.get(10)?)?};
            let kind:String=row.get(11)?;
            if header.key.type_id!=CASP || header.json>MAX_JSON_ROW || kind!="text" {return Err(changed("visible metadata row storage or size is unsupported"));}
            owned=owned.checked_add(header.name.capacity()+header.path.capacity()+256).ok_or_else(||Error::Invalid("paged browse header heap overflow".into()))?;
            if owned>MAX_PAGE_BYTES {return Err(Error::Invalid("paged browse header heap budget exceeded".into()));}
            headers.push(header);
        }
        drop(source);drop(prepared);
        let more=headers.len()>query.limit;if more {headers.pop();}
        let mut readers=HashMap::new();let mut leases=Vec::new();let mut selected=BTreeSet::new();let mut rows=Vec::with_capacity(headers.len());let mut json_bytes=0usize;
        let mut encoded=tx.prepare_cached("SELECT casp_json FROM part WHERE id=?1")?;
        for header in &headers {
            cancelled(cancel)?;
            let member=self.members.get(&header.member).ok_or_else(||changed("row escaped qualified membership"))?;
            let package=catalog.packages.get(member.source).ok_or_else(||changed("source package disappeared"))?;
            if path_key(&package.path)!=header.path {return Err(changed("row source path differs"));}
            if selected.insert(header.member) {leases.push(SourceLease::acquire(&package.path)?);member.epoch.validate_under_lease(package,cancel)?;}
            // Includes both typed decodes, canonical comparison buffers, Vec
            // growth and source-path strings. Only visible JSON is fetched.
            owned=owned.checked_add(header.json.checked_mul(16).ok_or_else(||Error::Invalid("paged browse JSON heap overflow".into()))?).and_then(|n|n.checked_add(header.path.len()*2+4096)).ok_or_else(||Error::Invalid("paged browse heap overflow".into()))?;
            if owned>MAX_PAGE_BYTES {return Err(Error::Invalid("paged browse JSON heap budget exceeded".into()));}
            let casp:CasPart=sql(encoded.query_row([header.id],|row|{
                match row.get_ref(0)? {rusqlite::types::ValueRef::Text(bytes) if bytes.len()==header.json=>serde_json::from_slice(bytes).map_err(|_|rusqlite::Error::InvalidQuery),_=>Err(rusqlite::Error::InvalidQuery)}
            }),cancel)?;
            if casp.name!=header.name || casp.body_type!=header.body || casp.compatibility.is_none() || casp.version>=44&&casp.color_sliders.is_none() || casp.version>=27&&casp.shared_uv_space.is_none() || casp.region_overrides.is_none() {return Err(changed("visible cached metadata is legacy or differs from its search row"));}
            let entry=package.entries.validated_cancellable(cancel)?.get(header.ordinal).ok_or_else(||changed("visible ordinal outside original index"))?;
            if entry.key!=header.key || entry.deleted() {return Err(changed("visible TGI differs from the original index"));}
            let reader=match readers.entry(member.source) {std::collections::hash_map::Entry::Occupied(entry)=>entry.into_mut(),std::collections::hash_map::Entry::Vacant(entry)=>entry.insert(package.reader_cancellable(cancel)?)};
            let raw=reader.read_pinned_resource(entry,header.sha,ReadLimits{max_resource_bytes:MAX_JSON_ROW as u64},cancel)?;
            let actual=CasPart::parse(&raw)?;
            if serde_json::to_vec(&actual)?!=serde_json::to_vec(&casp)? {return Err(changed("visible cached fields differ from the pinned actual CASP"));}
            rows.push(BrowseRow{provider:Provider{package_index:member.source,entry_index:header.ordinal},key:header.key,source_path:package.path.clone(),index_sha256:package.index_sha256,payload_sha256:header.sha,casp});
            json_bytes+=header.json;
        }
        drop(encoded);drop(readers);before_final();
        for id in selected {let member=&self.members[&id];member.epoch.validate_under_lease(&catalog.packages[member.source],cancel)?;}
        catalog.validate_cached_sources(cancel)?;cancelled(cancel)?;
        if resource_identity(catalog,cancel)?!=Some(self.source) || revision(&tx,cancel)?!=self.revision {return Err(changed("source or metadata changed before page publication"));}
        let next=if more {headers.last().map(|row|BrowseCursor{source:self.source,revision:self.revision,query:query_hash,generation:query.generation,name:row.name.clone(),key:row.key,path_key:row.path.clone(),ordinal:row.ordinal})}else{None};
        drop(guard);sql(tx.commit(),cancel)?;
        // Detect a publisher which committed after our read snapshot began.
        if revision(&cache.connection,cancel)?!=self.revision {return Err(changed("metadata publication advanced before delivery"));}
        cancelled(cancel)?;
        Ok(BrowsePage{query_generation:query.generation,source_identity:self.source,metadata_revision:self.revision,decoded_json_rows:rows.len(),rows,next,coverage:self.coverage.clone(),decoded_json_bytes:json_bytes,owned_bytes_upper_bound:owned})
    }
}

#[cfg(all(test,windows))]
mod tests {
    use super::*;
    fn casp(name:&str,body:u32)->Vec<u8> {
        let mut raw=Vec::new();for v in [26u32,0,0] {raw.extend(v.to_le_bytes());}
        let name=name.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>();assert!(name.len()<128);raw.push(name.len() as u8);raw.extend(name);
        raw.extend(1f32.to_le_bytes());raw.extend(0u16.to_le_bytes());raw.extend(1u32.to_le_bytes());raw.extend(0u32.to_le_bytes());raw.push(0);
        raw.extend(0u64.to_le_bytes());raw.extend(0u32.to_le_bytes());raw.extend(0u32.to_le_bytes());
        for value in [0u32,13,14] {raw.extend(value.to_le_bytes());}
        raw.push(0);raw.extend(body.to_le_bytes());raw.extend(0u32.to_le_bytes());raw.extend([255,32]);raw.extend(0u16.to_le_bytes());
        raw.extend([0;6]);raw.extend(0i32.to_le_bytes());raw.extend([0;9]);
        let offset=raw.len() as u32-8;raw[4..8].copy_from_slice(&offset.to_le_bytes());raw.push(1);raw.extend([0;16]);
        CasPart::parse(&raw).expect("own valid CASP fixture");raw
    }
    fn package(path:&Path,rows:&[(&str,u64,u32)]) {
        let mut raw=vec![0;96];raw[..4].copy_from_slice(b"DBPF");raw[4..8].copy_from_slice(&2u32.to_le_bytes());raw[8..12].copy_from_slice(&1u32.to_le_bytes());raw[36..40].copy_from_slice(&(rows.len() as u32).to_le_bytes());
        let mut index=0u32.to_le_bytes().to_vec();
        for(name,id,body)in rows {let data=casp(name,*body);let offset=raw.len() as u32;raw.extend(&data);for value in [CASP,0x80000000,(*id>>32) as u32,*id as u32,offset,0x80000000|data.len() as u32,data.len() as u32] {index.extend(value.to_le_bytes());}index.extend(0u16.to_le_bytes());index.extend(1u16.to_le_bytes());}
        let offset=raw.len() as u32;raw[64..68].copy_from_slice(&offset.to_le_bytes());raw[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());raw.extend(index);std::fs::write(path,raw).unwrap();
    }
    fn store(cache:&mut CatalogCache,package:&PackageIndex) {
        let cancel=AtomicBool::new(false);let epoch=MetadataSourceEpoch::capture(package,&cancel).unwrap();let mut reader=package.reader().unwrap();
        let rows=package.entries.iter().enumerate().map(|(entry_index,entry)|{let raw=reader.read_resource(entry,ReadLimits::default()).unwrap();CachedPart{entry_index,payload_sha256:Sha256::digest(&raw).into(),casp:CasPart::parse(&raw).unwrap()}}).collect::<Vec<_>>();
        cache.store_package_bound_with_progress(package,&rows,&[],&epoch,&cancel,|_|{}).unwrap();
    }
    fn fixture()->(PathBuf,Vec<PathBuf>,CatalogCache,Catalog) {
        let workspace=PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let root=workspace.join(".local/test-fixtures/browse-page").join(format!("own-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        let sources=root.join("sources");std::fs::create_dir_all(&sources).unwrap();
        package(&sources.join("a.package"),&[("alpha",10,5),("beta",11,5),("gamma",12,7)]);package(&sources.join("b.package"),&[("alpha",10,5),("omega",13,7)]);
        let roots=vec![sources];let cancel=AtomicBool::new(false);let original=Catalog::scan_roots(&roots,&cancel,|_|{}).unwrap();let mut cache=CatalogCache::open(root.join("cache.sqlite3")).unwrap();
        assert!(cache.publish_resource_catalog_if_unqualified(&original,&roots,&cancel,|_|{}).unwrap());
        store(&mut cache,&original.packages[0]);
        let loaded=cache.try_load_resource_catalog(&roots,&cancel,|_|{}).unwrap().unwrap();(root,roots,cache,loaded)
    }
    #[test]
    fn first_pages_are_bounded_partial_and_revision_refresh_exposes_new_complete_packages() {
        let(_root,_roots,mut cache,catalog)=fixture();let cancel=AtomicBool::new(false);let session=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();
        assert_eq!((session.coverage.source_packages,session.coverage.indexed_packages,session.coverage.pending_packages),(2,1,1));assert!(!session.coverage.all_source_packages_indexed);
        let mut query=BrowseQuery{generation:71,limit:2,..Default::default()};let first=session.page(&cache,&catalog,&query,&cancel).unwrap();
        assert_eq!(first.rows.iter().map(|row|row.casp.name.as_str()).collect::<Vec<_>>(),["alpha","beta"]);assert_eq!(first.decoded_json_rows,2);assert!(first.next.is_some());assert!(first.owned_bytes_upper_bound<=MAX_PAGE_BYTES);
        query.after=first.next.clone();let second=session.page(&cache,&catalog,&query,&cancel).unwrap();assert_eq!(second.rows[0].casp.name,"gamma");assert!(second.next.is_none());
        store(&mut cache,&catalog.packages[1]);assert!(session.page(&cache,&catalog,&query,&cancel).is_err(),"a cursor cannot straddle metadata publication");
        let refreshed=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();assert!(refreshed.coverage.all_source_packages_indexed);assert_eq!(refreshed.coverage.indexed_rows,5);
        let mut query=BrowseQuery{generation:72,limit:2,..Default::default()};let mut ids=BTreeSet::new();let mut names=Vec::new();loop {let page=refreshed.page(&cache,&catalog,&query,&cancel).unwrap();for row in page.rows {assert!(ids.insert((row.provider.package_index,row.provider.entry_index,row.key)));names.push(row.casp.name);}match page.next {Some(cursor)=>query.after=Some(cursor),None=>break}}
        assert_eq!(names,["alpha","alpha","beta","gamma","omega"]);assert_eq!(ids.len(),5,"duplicate full TGIs from different providers remain distinct");
    }
    #[test]
    fn unseen_json_is_not_decoded_and_visible_corrupt_metadata_never_becomes_source_content() {
        let(_root,_roots,cache,catalog)=fixture();let cancel=AtomicBool::new(false);
        cache.connection.execute("UPDATE part SET casp_json='not JSON' WHERE name='gamma'",[]).unwrap();
        let session=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();let query=BrowseQuery{generation:3,text:"ALPHA".into(),limit:1,..Default::default()};
        let first=session.page(&cache,&catalog,&query,&cancel).unwrap();assert_eq!(first.rows.len(),1);assert_eq!(first.decoded_json_rows,1);assert_eq!(first.rows[0].casp.name,"alpha");
        assert!(session.page(&cache,&catalog,&BrowseQuery{text:"gamma".into(),..query.clone()},&cancel).is_err());
        cache.connection.execute("UPDATE part SET casp_json=json_set(casp_json,'$.price',99) WHERE name='alpha'",[]).unwrap();
        let session=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();assert!(session.page(&cache,&catalog,&query,&cancel).is_err(),"valid-shape JSON changes must disagree with the independently pinned actual CASP");
    }
    #[test]
    fn cursors_limits_cancellation_legacy_and_open_writers_preserve_refusal_boundaries() {
        let(_root,_roots,cache,catalog)=fixture();let cancel=AtomicBool::new(false);let session=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();
        let query=BrowseQuery{generation:8,limit:1,..Default::default()};let page=session.page(&cache,&catalog,&query,&cancel).unwrap();
        for changed in [BrowseQuery{generation:9,after:page.next.clone(),..query.clone()},BrowseQuery{text:"beta".into(),after:page.next.clone(),..query.clone()},BrowseQuery{body_type:Some(7),after:page.next.clone(),..query.clone()},BrowseQuery{limit:129,..query.clone()}] {assert!(session.page(&cache,&catalog,&changed,&cancel).is_err());}
        assert!(matches!(session.page(&cache,&catalog,&query,&AtomicBool::new(true)),Err(Error::Cancelled)));
        let writer=OpenOptions::new().write(true).open(&catalog.packages[1].path).unwrap();assert!(session.page(&cache,&catalog,&query,&cancel).is_err(),"an unselected pending writer still revokes the full source generation");drop(writer);
        cache.connection.execute("UPDATE package SET source_identity_json=NULL",[]).unwrap();let legacy=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();assert_eq!(legacy.coverage.indexed_packages,0);assert_eq!(legacy.coverage.legacy_or_slow_packages,1);let empty=legacy.page(&cache,&catalog,&query,&cancel).unwrap();assert!(empty.rows.is_empty());assert!(!empty.coverage.all_source_packages_indexed,"unparsed legacy records must not fabricate complete empty coverage");
    }
    #[test]
    fn final_source_fence_rejects_late_same_timestamp_changes_and_new_members() {
        let(_root,roots,cache,catalog)=fixture();let cancel=AtomicBool::new(false);let session=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();let query=BrowseQuery{generation:1,limit:1,..Default::default()};
        assert!(session.page_inner(&cache,&catalog,&query,&cancel,||{let path=&catalog.packages[1].path;let time=std::fs::metadata(path).unwrap().modified().unwrap();let mut raw=std::fs::read(path).unwrap();raw[110]^=1;std::fs::write(path,raw).unwrap();OpenOptions::new().write(true).open(path).unwrap().set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();}).is_err());
        let(_root,roots_again,cache,catalog)=fixture();let session=cache.begin_browse(&catalog,&cancel).unwrap().unwrap();assert!(session.page_inner(&cache,&catalog,&query,&cancel,||{std::fs::copy(&catalog.packages[0].path,roots_again[0].join("new-provider.package")).unwrap();}).is_err());let _=roots;
        assert!(cache.begin_browse(&Catalog::default(),&cancel).unwrap().is_none(),"eager/manual source contexts retain the explicit old-path fallback");
    }
}
