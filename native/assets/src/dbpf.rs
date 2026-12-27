// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming index access; each payload read is tied to an observed file/index.
use crate::{Bytes, Error, Result};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::{File, Metadata},
    io::{BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}},
    ops::{Deref, DerefMut},
    time::SystemTime,
};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct ResourceKey {
    pub type_id: u32,
    pub group_id: u32,
    pub instance_id: u64,
}
impl ResourceKey {
    pub const fn new(type_id: u32, group_id: u32, instance_id: u64) -> Self {
        Self {
            type_id,
            group_id,
            instance_id,
        }
    }
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}
impl fmt::Display for ResourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:08X}:{:08X}:{:016X}",
            self.type_id, self.group_id, self.instance_id
        )
    }
}
impl std::str::FromStr for ResourceKey {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        let mut p = s.split(':');
        let mut next = |len| -> Result<&str> {
            p.next()
                .filter(|s| s.len() == len && s.bytes().all(|c| c.is_ascii_hexdigit()))
                .ok_or_else(|| Error::invalid("TGI key"))
        };
        let ty = u32::from_str_radix(next(8)?, 16).map_err(|_| Error::invalid("TGI type"))?;
        let gr = u32::from_str_radix(next(8)?, 16).map_err(|_| Error::invalid("TGI group"))?;
        let instance =
            u64::from_str_radix(next(16)?, 16).map_err(|_| Error::invalid("TGI instance"))?;
        if p.next().is_some() {
            return Err(Error::invalid("TGI trailing fields"));
        }
        Ok(Self::new(ty, gr, instance))
    }
}
pub const CASP: u32 = 0x034a_eecb;
pub const GEOM: u32 = 0x015a_1849;
pub const RIG: u32 = 0x8eaf_13de;
pub const CLIP: u32 = 0x6b20_c4f3;
pub const THUMBNAIL: u32 = 0x3c1a_f1f2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceEntry {
    pub key: ResourceKey,
    pub ordinal: u32,
    pub offset: u64,
    pub stored_size: u32,
    pub memory_size: u32,
    pub compression: u16,
    /// Trailing DBPF index word (s4pi calls this Unknown2). The legacy public
    /// name is retained; zero is used by real packages as well as one.
    pub committed: u16,
    pub extended: bool,
}
impl ResourceEntry {
    pub fn deleted(&self) -> bool {
        self.compression == 0xffe0
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}
impl FileStamp {
    fn from(m: &Metadata) -> Self {
        Self {
            len: m.len(),
            modified: m.modified().ok(),
            created: m.created().ok(),
        }
    }
}

// Hash buffered file reads, rather than each two/four-byte decoded field.
// The caller limits the inner reader to the exact declared index extent.
struct DigestingRead<'a, R> {
    inner: R,
    digest: &'a mut Sha256,
}
impl<R: Read> Read for DigestingRead<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(bytes)?;
        self.digest.update(&bytes[..count]);
        Ok(count)
    }
}

// `entries` remains public for API compatibility. Retain a private identity of
// every interpreted locator field so editing that Vec cannot bypass reader
// revalidation merely because the on-disk header/index hash still matches.
fn entry_identity(entries: &[ResourceEntry], cancel: &AtomicBool) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update((entries.len() as u64).to_le_bytes());
    let mut bytes = [0u8; 41 * 1024];
    for chunk in entries.chunks(1024) {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        for (entry, out) in chunk.iter().zip(bytes.chunks_exact_mut(41)) {
            out[..4].copy_from_slice(&entry.key.type_id.to_le_bytes());
            out[4..8].copy_from_slice(&entry.key.group_id.to_le_bytes());
            out[8..16].copy_from_slice(&entry.key.instance_id.to_le_bytes());
            out[16..20].copy_from_slice(&entry.ordinal.to_le_bytes());
            out[20..28].copy_from_slice(&entry.offset.to_le_bytes());
            out[28..32].copy_from_slice(&entry.stored_size.to_le_bytes());
            out[32..36].copy_from_slice(&entry.memory_size.to_le_bytes());
            out[36..38].copy_from_slice(&entry.compression.to_le_bytes());
            out[38..40].copy_from_slice(&entry.committed.to_le_bytes());
            out[40] = u8::from(entry.extended);
        }
        digest.update(&bytes[..chunk.len() * 41]);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    Ok(digest.finalize().into())
}

/// Deferred package entries. Cache failures are sticky and returned by every
/// resource reader; the compatibility Deref is never a qualification boundary.
#[derive(Clone)]
pub struct ResourceEntries {
    loaded: OnceLock<std::result::Result<(Vec<ResourceEntry>, [u8; 32]), String>>,
    loader: Option<Arc<dyn Fn(&AtomicBool) -> Result<Vec<ResourceEntry>> + Send + Sync>>,
    count: usize,
    live: usize,
    casp: usize,
    source_index_sha256:[u8;32],
}
impl std::fmt::Debug for ResourceEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceEntries").field("count", &self.count).field("hydrated", &self.loaded.get().is_some()).finish()
    }
}
impl ResourceEntries {
    fn loaded(entries: Vec<ResourceEntry>, identity: [u8; 32],source_index_sha256:[u8;32]) -> Self {
        let count = entries.len();
        let live = entries.iter().filter(|e| !e.deleted()).count();
        let casp = entries.iter().filter(|e| !e.deleted() && e.key.type_id == CASP).count();
        Self { loaded: OnceLock::from(Ok((entries, identity))), loader: None, count, live, casp,source_index_sha256 }
    }
    fn deferred(count: usize, live: usize, casp: usize,source_index_sha256:[u8;32], loader: Arc<dyn Fn(&AtomicBool) -> Result<Vec<ResourceEntry>> + Send + Sync>) -> Self {
        Self { loaded: OnceLock::new(), loader: Some(loader), count, live, casp,source_index_sha256 }
    }
    fn load(&self, cancel: &AtomicBool) -> Result<&(Vec<ResourceEntry>, [u8; 32])> {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
        if self.loaded.get().is_none() {
            let result = (|| -> Result<_> {
                let entries = self.loader.as_ref().ok_or_else(|| Error::invalid("missing entry loader"))?(cancel)?;
                if entries.len() != self.count || entries.iter().filter(|e| !e.deleted()).count() != self.live
                    || entries.iter().filter(|e| !e.deleted() && e.key.type_id == CASP).count() != self.casp {
                    return Err(Error::invalid("cached package entry summary disagrees with authenticated index"));
                }
                let identity = entry_identity(&entries, cancel)?;
                Ok((entries, identity))
            })();
            // Cancellation belongs to a request, not the retained catalog. Do
            // not permanently poison future household switches with it.
            if matches!(result, Err(Error::Cancelled)) { return Err(Error::Cancelled); }
            let _ = self.loaded.set(result.map_err(|e| e.to_string()));
        }
        self.loaded.get().unwrap().as_ref().map_err(|e| Error::invalid(format!("cached package index: {e}")))
    }
    pub fn validated_cancellable(&self, cancel: &AtomicBool) -> Result<&Vec<ResourceEntry>> {
        self.load(cancel).map(|v| &v.0)
    }
    pub fn validated(&self) -> Result<&Vec<ResourceEntry>> {
        self.validated_cancellable(&AtomicBool::new(false))
    }
    fn original_identity(&self) -> Result<[u8; 32]> {
        self.load(&AtomicBool::new(false)).map(|v| v.1)
    }
    pub fn entry_count(&self) -> usize { self.count }
    pub fn live_count(&self) -> usize { self.live }
    pub fn casp_count(&self) -> usize { self.casp }
    pub fn is_hydrated(&self) -> bool { self.loaded.get().is_some() }
}
impl Deref for ResourceEntries {
    type Target = Vec<ResourceEntry>;
    fn deref(&self) -> &Self::Target {
        static EMPTY: Vec<ResourceEntry> = Vec::new();
        self.validated().unwrap_or(&EMPTY)
    }
}
impl DerefMut for ResourceEntries {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let _ = self.load(&AtomicBool::new(false));
        match self.loaded.get_mut().unwrap() {
            Ok((entries, _)) => entries,
            Err(e) => panic!("cannot mutate invalid package index: {e}"),
        }
    }
}
impl<'a> IntoIterator for &'a ResourceEntries {
    type Item = &'a ResourceEntry;
    type IntoIter = std::slice::Iter<'a, ResourceEntry>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}
impl<'a> IntoIterator for &'a mut ResourceEntries {
    type Item = &'a mut ResourceEntry;
    type IntoIter = std::slice::IterMut<'a, ResourceEntry>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}

/// Exact original DBPF bytes, never a serialization of interpreted locators.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct IndexSnapshot {
    pub header: Vec<u8>,
    pub index: Vec<u8>,
}
impl IndexSnapshot {
    fn digest(&self) -> Result<[u8; 32]> {
        if self.header.len() != 96 { return Err(Error::invalid("cached DBPF header extent")); }
        let mut hash = Sha256::new(); hash.update(&self.header); hash.update(&self.index); Ok(hash.finalize().into())
    }
}
struct SnapshotStream<'a> { snapshot: &'a IndexSnapshot, at: u64, offset: u64 }
impl Read for SnapshotStream<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let source = if self.at < 96 { self.snapshot.header.get(self.at as usize..) }
            else { self.at.checked_sub(self.offset).and_then(|at| self.snapshot.index.get(at as usize..)) };
        let source = source.unwrap_or(&[]);
        let n = source.len().min(out.len());
        out[..n].copy_from_slice(&source[..n]); self.at += n as u64; Ok(n)
    }
}
impl Seek for SnapshotStream<'_> {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        self.at = match from { SeekFrom::Start(at) => at,
            SeekFrom::Current(delta) => self.at.checked_add_signed(delta).ok_or_else(|| std::io::Error::other("snapshot seek"))?,
            SeekFrom::End(_) => return Err(std::io::Error::other("snapshot end seek unsupported")) };
        Ok(self.at)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ReadLimits {
    pub max_resource_bytes: u64,
}
impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_resource_bytes: 512 * 1024 * 1024,
        }
    }
}
impl ReadLimits {
    pub fn check(&self, n: u64) -> Result<()> {
        if n > self.max_resource_bytes {
            Err(Error::Budget {
                requested: n,
                limit: self.max_resource_bytes,
            })
        } else {
            Ok(())
        }
    }
}

struct IndexSummary {
    total_count: usize,
    live_count: usize,
    casp_count: usize,
    sha256: [u8; 32],
    span: (u64, u64),
}
enum IndexEvent { Count(usize), Entry(ResourceEntry) }
fn index_header(header: &[u8], file_size: u64) -> Result<(usize, u64, u64)> {
    if file_size < 96 || header.len() != 96 { return Err(Error::invalid("DBPF file/header extent")); }
    let mut r = Bytes::new(header);
    if r.take(4)? != b"DBPF" { return Err(Error::invalid("DBPF magic")); }
    if r.u32()? != 2 || r.u32()? != 1 { return Err(Error::unsupported("DBPF version (requires 2.1)")); }
    let word = |at| u32::from_le_bytes(header[at..at+4].try_into().unwrap());
    let count = word(36) as usize;
    let size = word(44) as u64;
    let offset = if word(64) == 0 { word(40) } else { word(64) } as u64;
    if !(count == 0 && size == 0) && (offset < 96 || size < 4 || offset.checked_add(size).is_none_or(|end|end > file_size)) {
        return Err(Error::invalid("DBPF index extent"));
    }
    Ok((count, offset, size))
}
/// One parser supplies both normal hydration and bounded namespace projection.
/// Visitors see provisional entries: no result is authenticated until the
/// entire parser, trailing-byte and digest checks have succeeded.
fn visit_index_stream<R: Read>(header: &[u8], index: &mut R, file_size: u64, cancel: &AtomicBool,
    mut visit: impl FnMut(IndexEvent) -> Result<()>) -> Result<IndexSummary> {
    if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
    let (count, offset, size) = index_header(header, file_size)?;
    let mut digest = Sha256::new(); digest.update(header);
    if count == 0 && size == 0 {
        visit(IndexEvent::Count(0))?;
        return Ok(IndexSummary {total_count:0,live_count:0,casp_count:0,sha256:digest.finalize().into(),span:(offset,size)});
    }
    let mut hashing = DigestingRead { inner: index.take(size), digest: &mut digest };
    let mut stream = BufReader::with_capacity(size.min(256*1024) as usize, &mut hashing);
    let mut remaining = size;
    let mut get = |n: usize| -> Result<[u8;4]> {
        if remaining < n as u64 { return Err(Error::invalid("truncated DBPF index")); }
        let mut bytes = [0;4]; stream.read_exact(&mut bytes[..n])?;
        remaining -= n as u64; Ok(bytes)
    };
    let flags = u32::from_le_bytes(get(4)?);
    if flags & !7 != 0 { return Err(Error::unsupported(format!("DBPF index flags {flags:#X}"))); }
    let mut shared = [None;3];
    for (bit,value) in shared.iter_mut().enumerate() {
        if flags & (1<<bit) != 0 { *value=Some(u32::from_le_bytes(get(4)?)); }
    }
    let minimum = 16 + 4 * (3-flags.count_ones()) as u64;
    // Shared words have already been consumed; unlike allocation, count
    // validation must be based on the exact minimum encoded entry extent.
    if count as u64 > (size-4-4*flags.count_ones() as u64)/minimum { return Err(Error::invalid("DBPF entry count exceeds index")); }
    visit(IndexEvent::Count(count))?;
    let mut live_count=0usize; let mut casp_count=0usize;
    for ordinal in 0..count {
        if ordinal%1024==0 && cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
        let ty = match shared[0] {Some(v)=>v,None=>u32::from_le_bytes(get(4)?)};
        let group = match shared[1] {Some(v)=>v,None=>u32::from_le_bytes(get(4)?)};
        let hi = match shared[2] {Some(v)=>v,None=>u32::from_le_bytes(get(4)?)};
        let lo = u32::from_le_bytes(get(4)?);
        let offset = u32::from_le_bytes(get(4)?) as u64;
        let size_word = u32::from_le_bytes(get(4)?);
        let memory_size = u32::from_le_bytes(get(4)?);
        let extended = size_word & 0x80000000 != 0;
        let stored_size = size_word & 0x7fffffff;
        let (compression,committed) = if extended {
            (u16::from_le_bytes(get(2)?[..2].try_into().unwrap()),u16::from_le_bytes(get(2)?[..2].try_into().unwrap()))
        } else {(0,1)};
        if compression != 0xffe0 && offset.checked_add(stored_size as u64).is_none_or(|end|end>file_size) {
            return Err(Error::invalid("DBPF payload outside file"));
        }
        if compression != 0xffe0 {live_count+=1;if ty==CASP {casp_count+=1;}}
        visit(IndexEvent::Entry(ResourceEntry {key:ResourceKey::new(ty,group,((hi as u64)<<32)|lo as u64),ordinal:ordinal as u32,
            offset,stored_size,memory_size,compression,committed,extended}))?;
    }
    drop(get); drop(stream); drop(hashing);
    if remaining != 0 { return Err(Error::unsupported("trailing DBPF index bytes")); }
    if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
    Ok(IndexSummary {total_count:count,live_count,casp_count,sha256:digest.finalize().into(),span:(offset,size)})
}

/// Exact complete-index validation with only one requested namespace retained.
/// It authenticates cached original index bytes, not current source files.
#[derive(Debug)]
pub struct IndexProjection {
    pub entries: Vec<ResourceEntry>,
    pub total_count: usize,
    pub live_count: usize,
    pub casp_count: usize,
    pub index_size: u64,
}
pub fn project_authenticated_index<R: Read>(header: &[u8], mut index: R, file_size: u64,
    expected_sha: [u8;32], type_id: u32, group: Option<u32>, max_matches: usize, cancel: &AtomicBool) -> Result<IndexProjection> {
    let mut entries=Vec::new();
    let summary=visit_index_stream(header,&mut index,file_size,cancel,|event| {
        let IndexEvent::Entry(entry)=event else {return Ok(());};
        if entry.key.type_id==type_id && group.is_none_or(|group|entry.key.group_id==group) {
            if entries.len()>=max_matches {return Err(Error::Budget {requested:entries.len().saturating_add(1) as u64,limit:max_matches as u64});}
            if entries.len()==entries.capacity() {
                let next=entries.capacity().max(8).saturating_mul(2).min(max_matches);
                entries.try_reserve_exact(next-entries.len()).map_err(|_|Error::invalid("DBPF projected entry allocation"))?;
            }
            entries.push(entry);
        }
        Ok(())
    })?;
    let mut extra=[0u8;1];
    if index.read(&mut extra)?!=0 {return Err(Error::invalid("cached DBPF index has undeclared trailing bytes"));}
    if summary.sha256!=expected_sha {return Err(Error::Changed);}
    if cancel.load(Ordering::Relaxed) {return Err(Error::Cancelled);}
    Ok(IndexProjection {entries,total_count:summary.total_count,live_count:summary.live_count,casp_count:summary.casp_count,index_size:summary.span.1})
}

#[derive(Clone, Debug)]
pub struct PackageIndex {
    pub path: PathBuf,
    pub entries: ResourceEntries,
    pub index_sha256: [u8; 32],
    pub file_size: u64,
    validated_path: PathBuf,
    stamp: FileStamp,
    validated_index_sha256: [u8; 32],
    index_span: (u64, u64),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageFingerprint {
    pub path: PathBuf,
    pub file_size: u64,
    pub index_sha256: [u8; 32],
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub casp_count: usize,
}
impl PackageIndex {
    /// Check public API fields without touching the source or forcing hydration.
    pub fn validate_memory_identity(&self,cancel:&AtomicBool)->Result<()> {
        if self.path != self.validated_path || self.file_size != self.stamp.len || self.index_sha256 != self.validated_index_sha256
            || self.entries.source_index_sha256!=self.validated_index_sha256 {
            return Err(Error::Changed);
        }
        if self.entries.is_hydrated() && entry_identity(self.entries.validated_cancellable(cancel)?,cancel)? != self.entries.original_identity()? {
            return Err(Error::Changed);
        }
        Ok(())
    }
    pub fn fingerprint(&self) -> PackageFingerprint {
        PackageFingerprint {
            path: self.path.clone(),
            file_size: self.file_size,
            index_sha256: self.index_sha256,
            modified: self.stamp.modified,
            created: self.stamp.created,
            casp_count: self.entries.casp_count(),
        }
    }
    pub fn revalidate(&self, cancel: &AtomicBool) -> Result<()> {
        self.reader_cancellable(cancel).map(|_| ())
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_cancellable(path, &AtomicBool::new(false))
    }
    pub fn open_cancellable(path: impl AsRef<Path>, cancel: &AtomicBool) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut f = File::open(&path)?;
        Self::from_file(path, &mut f, cancel)
    }
    fn from_file(path: PathBuf, f: &mut File, cancel: &AtomicBool) -> Result<Self> {
        let before = f.metadata()?;
        if !before.is_file() { return Err(Error::invalid("DBPF regular file")); }
        let stamp = FileStamp::from(&before);
        let parsed = Self::from_stream(path, f, stamp.clone(), cancel)?;
        if FileStamp::from(&f.metadata()?) != stamp { return Err(Error::Changed); }
        Ok(parsed)
    }
    fn from_stream<R: Read + Seek>(path: PathBuf, f: &mut R, stamp: FileStamp, cancel: &AtomicBool) -> Result<Self> {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
        if stamp.len<96 { return Err(Error::invalid("DBPF file extent")); }
        let mut header=[0u8;96]; f.rewind()?; f.read_exact(&mut header)?;
        let (_,offset,size)=index_header(&header,stamp.len)?;
        if size!=0 { f.seek(SeekFrom::Start(offset))?; }
        let mut entries=Vec::new();
        let summary=visit_index_stream(&header,f,stamp.len,cancel,|event| {
            match event {
                // Count is delivered only after flags and minimum extents
                // have been validated, before any count-derived allocation.
                IndexEvent::Count(count)=>entries.try_reserve_exact(count).map_err(|_|Error::invalid("DBPF entry allocation"))?,
                IndexEvent::Entry(entry)=>entries.push(entry),
            }
            Ok(())
        })?;
        let identity=entry_identity(&entries,cancel)?;
        Ok(Self {
            validated_path:path.clone(),path,
            entries:ResourceEntries::loaded(entries,identity,summary.sha256),
            index_sha256:summary.sha256,file_size:stamp.len,stamp,
            validated_index_sha256:summary.sha256,index_span:summary.span,
        })
    }
    pub fn index_snapshot(&self, cancel: &AtomicBool) -> Result<IndexSnapshot> {
        let mut reader = self.reader_cancellable(cancel)?;
        reader.file.rewind()?;
        let mut header = vec![0; 96]; reader.file.read_exact(&mut header)?;
        let (offset, size) = self.index_span;
        if size > 512 * 1024 * 1024 { return Err(Error::Budget { requested: size, limit: 512 * 1024 * 1024 }); }
        let mut index = vec![0; size as usize];
        if size != 0 { reader.file.seek(SeekFrom::Start(offset))?; }
        for chunk in index.chunks_mut(256 * 1024) {
            if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
            reader.file.read_exact(chunk)?;
        }
        let snapshot = IndexSnapshot { header, index };
        if snapshot.digest()? != self.validated_index_sha256 || FileStamp::from(&reader.file.metadata()?) != self.stamp {
            return Err(Error::Changed);
        }
        Ok(snapshot)
    }
    /// Create a descriptor without decoding all its entries. A selected package
    /// must hydrate exact cached raw bytes and pass fresh reader validation.
    pub fn deferred(path: PathBuf, index_sha256: [u8; 32], header: &[u8], count: usize, live: usize, casp: usize,
        snapshot_loader: Arc<dyn Fn(&AtomicBool) -> Result<IndexSnapshot> + Send + Sync>) -> Result<Self> {
        if header.len() != 96 { return Err(Error::invalid("cached DBPF header extent")); }
        let word = |at| u32::from_le_bytes(header[at..at+4].try_into().unwrap());
        if &header[..4] != b"DBPF" || word(4) != 2 || word(8) != 1 || word(36) as usize != count || live > count || casp > live {
            return Err(Error::invalid("cached DBPF descriptor"));
        }
        let metadata = std::fs::metadata(&path)?;
        let stamp = FileStamp::from(&metadata);
        let offset = if word(64) == 0 { word(40) } else { word(64) } as u64;
        let size = word(44) as u64;
        if size != 0 && (offset < 96 || offset.checked_add(size).is_none_or(|end| end > stamp.len)) {
            return Err(Error::invalid("cached DBPF index extent"));
        }
        let source = path.clone();
        let loader = Arc::new(move |cancel: &AtomicBool| {
            let snapshot = snapshot_loader(cancel)?;
            let parsed = Self::parse_snapshot(source.clone(),&snapshot,index_sha256,cancel)?;
            // The assets boundary authenticates the parser input itself. A
            // cache callback can never supply invented decoded locators.
            parsed.revalidate(cancel)?;
            Ok(parsed.entries.validated_cancellable(cancel)?.clone())
        });
        Ok(Self { validated_path:path.clone(), path, entries: ResourceEntries::deferred(count, live, casp,index_sha256, loader), index_sha256,
            file_size: stamp.len, stamp, validated_index_sha256: index_sha256, index_span: (offset, size) })
    }
    pub fn parse_snapshot(path: PathBuf, snapshot: &IndexSnapshot, expected: [u8; 32], cancel: &AtomicBool) -> Result<Self> {
        if snapshot.digest()? != expected { return Err(Error::invalid("cached raw index digest")); }
        if snapshot.header.len() != 96 { return Err(Error::invalid("cached DBPF header extent")); }
        let metadata = std::fs::metadata(&path)?;
        let word = |at| u32::from_le_bytes(snapshot.header[at..at+4].try_into().unwrap());
        if word(44) as usize != snapshot.index.len() { return Err(Error::invalid("cached index size")); }
        let offset = if word(64) == 0 { word(40) } else { word(64) } as u64;
        let mut stream = SnapshotStream { snapshot, at: 0, offset };
        Self::from_stream(path, &mut stream, FileStamp::from(&metadata), cancel)
    }
    pub fn reader(&self) -> Result<PackageReader<'_>> {
        self.reader_cancellable(&AtomicBool::new(false))
    }
    pub fn reader_cancellable(&self, cancel: &AtomicBool) -> Result<PackageReader<'_>> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if self.path != self.validated_path || self.entries.source_index_sha256!=self.validated_index_sha256 { return Err(Error::Changed); }
        self.entries.validated_cancellable(cancel)?;
        let mut file = File::open(&self.path)?;
        let before = file.metadata()?;
        if !before.is_file() || FileStamp::from(&before) != self.stamp
            || self.file_size != self.stamp.len
            || self.index_sha256 != self.validated_index_sha256 {
            return Err(Error::Changed);
        }
        // The initial parse validated every header field, index entry and
        // extent. Hash the complete 96-byte header and that exact index span
        // again. Equality proves the parser would receive identical bytes,
        // including all fields controlling interpretation. No second entry Vec
        // or per-field decoding is needed. Timestamps alone are insufficient.
        let mut header = [0u8; 96];
        file.read_exact(&mut header)?;
        let mut digest = Sha256::new();
        digest.update(header);
        let (offset, mut remaining) = self.index_span;
        if remaining != 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        let mut buffer = [0u8; 256 * 1024];
        while remaining != 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let count = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])?;
            digest.update(&buffer[..count]);
            remaining -= count as u64;
        }
        let actual: [u8; 32] = digest.finalize().into();
        if actual != self.validated_index_sha256
            || entry_identity(self.entries.validated()?, cancel)? != self.entries.original_identity()?
            || FileStamp::from(&file.metadata()?) != self.stamp {
            return Err(Error::Changed);
        }
        Ok(PackageReader { index: self, file })
    }
    pub fn read_resource(&self, entry: &ResourceEntry, limits: ReadLimits) -> Result<Vec<u8>> {
        self.reader()?.read_resource(entry, limits)
    }
    pub fn matching(&self, key: ResourceKey) -> impl Iterator<Item = &ResourceEntry> {
        self.entries.iter().filter(move |e| e.key == key)
    }
}
pub struct PackageReader<'a> {
    index: &'a PackageIndex,
    file: File,
}
impl PackageReader<'_> {
    /// Hash exactly the complete package on the same read-only handle as the
    /// validated index. This is file evidence, not a provider attribution.
    /// Reopen and revalidate before a subsequent review or write boundary.
    pub fn package_sha256(&mut self, cancel: &AtomicBool) -> Result<[u8; 32]> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if FileStamp::from(&self.file.metadata()?) != self.index.stamp {
            return Err(Error::Changed);
        }
        self.file.rewind()?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut remaining = self.index.file_size;
        while remaining > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let count = remaining.min(buffer.len() as u64) as usize;
            if let Err(err) = self.file.read_exact(&mut buffer[..count]) {
                return if err.kind() == std::io::ErrorKind::UnexpectedEof {
                    Err(Error::Changed)
                } else {
                    Err(err.into())
                };
            }
            digest.update(&buffer[..count]);
            remaining -= count as u64;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if FileStamp::from(&self.file.metadata()?) != self.index.stamp {
            return Err(Error::Changed);
        }
        Ok(digest.finalize().into())
    }

    /// Reuse an independently retained payload SHA256 to detect even a source
    /// rewrite whose file timestamps and index metadata were deliberately kept.
    pub fn read_pinned_resource(
        &mut self,
        entry: &ResourceEntry,
        expected_sha256: [u8; 32],
        limits: ReadLimits,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let bytes = self.read_resource_cancellable(entry, limits, cancel)?;
        let mut digest = Sha256::new();
        for chunk in bytes.chunks(1024 * 1024) {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            digest.update(chunk);
        }
        let actual: [u8; 32] = digest.finalize().into();
        if actual != expected_sha256 || FileStamp::from(&self.file.metadata()?) != self.index.stamp
        {
            return Err(Error::Changed);
        }
        Ok(bytes)
    }
    pub fn read_resource(&mut self, entry: &ResourceEntry, limits: ReadLimits) -> Result<Vec<u8>> {
        self.read_resource_cancellable(entry, limits, &AtomicBool::new(false))
    }
    pub fn read_resource_cancellable(
        &mut self,
        entry: &ResourceEntry,
        limits: ReadLimits,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        if self.index.entries.get(entry.ordinal as usize) != Some(entry) {
            return Err(Error::invalid("foreign resource locator"));
        }
        if entry.deleted() {
            return Err(Error::unsupported("deleted resource"));
        }
        if ![0, 1].contains(&entry.committed) {
            return Err(Error::unsupported(format!(
                "storage marker {:#06X}",
                entry.committed
            )));
        }
        if ![0, 0x5a42, 0xffff].contains(&entry.compression) {
            return Err(Error::unsupported(format!(
                "compression {:#06X}",
                entry.compression
            )));
        }
        limits.check(entry.stored_size as u64)?;
        limits.check(entry.memory_size as u64)?;
        if FileStamp::from(&self.file.metadata()?) != self.index.stamp {
            return Err(Error::Changed);
        }
        self.file.seek(SeekFrom::Start(entry.offset))?;
        let mut bytes = vec![0; entry.stored_size as usize];
        for part in bytes.chunks_mut(1024 * 1024) {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            self.file.read_exact(part)?;
        }
        let decoded = match entry.compression {
            0 => bytes,
            0xffff => decode_refpack(&bytes, entry.memory_size as usize, limits, cancel)?,
            0x5a42 => {
                let mut decoder = flate2::bufread::ZlibDecoder::new(bytes.as_slice());
                let mut output = Vec::new();
                let mut buf = [0u8; 64 * 1024];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(Error::Cancelled);
                    }
                    let n = decoder.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    if output
                        .len()
                        .checked_add(n)
                        .is_none_or(|n| n > entry.memory_size as usize)
                    {
                        return Err(Error::invalid("zlib output exceeds declared size"));
                    }
                    output.extend_from_slice(&buf[..n]);
                }
                if decoder.total_in() != bytes.len() as u64 {
                    return Err(Error::invalid("trailing zlib bytes"));
                }
                output
            }
            _ => unreachable!(),
        };
        if decoded.len() != entry.memory_size as usize {
            return Err(Error::invalid("decoded resource size mismatch"));
        }
        if FileStamp::from(&self.file.metadata()?) != self.index.stamp {
            return Err(Error::Changed);
        }
        Ok(decoded)
    }
}

pub fn decode_refpack(
    input: &[u8],
    expected: usize,
    limits: ReadLimits,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    limits.check(expected as u64)?;
    let mut r = Bytes::new(input);
    let flags = r.u8()?;
    let marker = r.u8()?;
    // Original Gibbed.RefPack checks (big_endian_header & 0x1FFF)==0x10FB.
    // Bits 0x20/0x40 are not signature bits; installed STBLs use 0x50FB.
    // Bit0 denotes an unsupported doubled header and must not be ignored.
    // Bit0x80 still selects the four-byte rather than three-byte size.
    if flags & 0x1f != 0x10 || marker != 0xfb {
        return Err(Error::unsupported(format!(
            "RefPack header 0x{flags:02x}{marker:02x}"
        )));
    }
    let mut declared = 0u64;
    for _ in 0..if flags & 0x80 != 0 { 4 } else { 3 } {
        declared = (declared << 8) | r.u8()? as u64;
    }
    if declared != expected as u64 {
        return Err(Error::invalid("RefPack declared size"));
    }
    let mut output = Vec::new();
    output
        .try_reserve(expected)
        .map_err(|_| Error::invalid("RefPack allocation"))?;
    let mut ended = false;
    while r.remaining() > 0 && !ended {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let op = r.u8()?;
        let literals: usize;
        let mut len = 0usize;
        let mut distance = 0usize;
        if op <= 0x7f {
            let b = r.u8()?;
            literals = (op & 3) as usize;
            len = ((op & 0x1c) >> 2) as usize + 3;
            distance = (((op & 0x60) as usize) << 3) + b as usize + 1;
        } else if op <= 0xbf {
            let b = r.u8()?;
            let c = r.u8()?;
            literals = (b >> 6) as usize;
            len = (op & 0x3f) as usize + 4;
            distance = (((b & 0x3f) as usize) << 8) + c as usize + 1;
        } else if op <= 0xdf {
            let b = r.u8()?;
            let c = r.u8()?;
            let d = r.u8()?;
            literals = (op & 3) as usize;
            len = (((op & 0x0c) as usize) << 6) + d as usize + 5;
            distance = (((op & 0x10) as usize) << 12) + ((b as usize) << 8) + c as usize + 1;
        } else if op <= 0xfb {
            literals = (((op & 0x1f) as usize) << 2) + 4;
        } else {
            literals = (op & 3) as usize;
            ended = true;
        }
        if output
            .len()
            .checked_add(literals + len)
            .is_none_or(|n| n > expected)
        {
            return Err(Error::invalid("RefPack output extent"));
        }
        output.extend_from_slice(r.take(literals)?);
        if len > 0 && distance > output.len() {
            return Err(Error::invalid("RefPack backreference"));
        }
        for _ in 0..len {
            let b = output[output.len() - distance];
            output.push(b);
        }
    }
    if !ended || r.remaining() != 0 || output.len() != expected {
        return Err(Error::invalid("incomplete RefPack stream"));
    }
    Ok(output)
}

#[cfg(test)]
mod reader_identity_tests {
    use super::*;
    use std::io::Write;
    fn fixture(flags: u32, count: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 96];
        bytes[..4].copy_from_slice(b"DBPF");
        bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[36..40].copy_from_slice(&count.to_le_bytes());
        bytes.extend(b"xyz");
        let offset = bytes.len() as u32;
        let mut index = flags.to_le_bytes().to_vec();
        for (i, value) in [CASP, 23u32, 45u32].into_iter().enumerate() {
            if flags & (1 << i) != 0 { index.extend(value.to_le_bytes()); }
        }
        for ordinal in 0..count {
            for (i, value) in [CASP, 23u32, 45u32].into_iter().enumerate() {
                if flags & (1 << i) == 0 { index.extend(value.to_le_bytes()); }
            }
            for value in [ordinal, 96, 0x80000003, 3] { index.extend(value.to_le_bytes()); }
            index.extend(0u16.to_le_bytes());
            index.extend(1u16.to_le_bytes());
        }
        bytes[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());
        bytes[64..68].copy_from_slice(&offset.to_le_bytes());
        bytes.extend(index);
        bytes
    }
    fn path() -> PathBuf {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target-fixtures").join(format!("reader-{}-{}", std::process::id(), SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        root.join("source.package")
    }
    fn project(bytes: &[u8], expected: [u8;32], typ: u32, group: Option<u32>, limit: usize, cancel: &AtomicBool) -> Result<IndexProjection> {
        let offset=u32::from_le_bytes(bytes[64..68].try_into().unwrap()) as usize;
        project_authenticated_index(&bytes[..96], &bytes[offset..], bytes.len() as u64, expected, typ, group, limit, cancel)
    }
    fn index_hash(bytes: &[u8]) -> [u8;32] {
        let offset=u32::from_le_bytes(bytes[64..68].try_into().unwrap()) as usize;
        let mut hash=Sha256::new(); hash.update(&bytes[..96]); hash.update(&bytes[offset..]); hash.finalize().into()
    }
    #[test]
    fn projected_index_preserves_all_flags_entries_and_empty_namespace_without_hydration() {
        for flags in 0..8 {
            let bytes=fixture(flags,10003); let expected=index_hash(&bytes);
            let projection=project(&bytes,expected,CASP,Some(23),10003,&AtomicBool::new(false)).unwrap();
            assert_eq!((projection.total_count,projection.live_count,projection.casp_count),(10003,10003,10003));
            assert_eq!(projection.entries.len(),10003);
            for (ordinal,entry) in projection.entries.iter().enumerate() {
                assert_eq!(entry,&ResourceEntry {key:ResourceKey::new(CASP,23,(45u64<<32)|ordinal as u64),ordinal:ordinal as u32,
                    offset:96,stored_size:3,memory_size:3,compression:0,committed:1,extended:true});
            }
            let empty=project(&bytes,expected,CASP,Some(24),0,&AtomicBool::new(false)).unwrap();
            assert_eq!(empty.total_count,10003);assert!(empty.entries.is_empty());
        }
    }
    #[test]
    fn projection_authenticates_unselected_entries_header_tombstones_and_exact_stream_extent() {
        let mut bytes=fixture(0,3); let start=99usize;
        bytes[start+4..start+8].copy_from_slice(&GEOM.to_le_bytes());
        // A deleted record preserves its otherwise-out-of-file offset; this is
        // the original DBPF deletion exception, not an absent provider.
        bytes[start+4+32+16..start+4+32+20].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[start+4+32+28..start+4+32+30].copy_from_slice(&0xffe0u16.to_le_bytes());
        // A non-extended entry omits both trailing u16 words.
        let last=start+4+2*32;
        bytes[last+20..last+24].copy_from_slice(&3u32.to_le_bytes());
        bytes.drain(last+28..last+32);
        let size=bytes.len()-start;bytes[44..48].copy_from_slice(&(size as u32).to_le_bytes());
        let expected=index_hash(&bytes);
        let projection=project(&bytes,expected,CASP,None,3,&AtomicBool::new(false)).unwrap();
        assert_eq!((projection.total_count,projection.live_count,projection.casp_count),(3,2,1));
        assert_eq!(projection.entries.len(),2);assert!(projection.entries[0].deleted());
        assert_eq!(projection.entries[0].ordinal,1);assert!(!projection.entries[1].extended);
        let mut changed=bytes.clone();changed[start+4+24]^=1;
        assert!(project(&changed,expected,CASP,None,3,&AtomicBool::new(false)).is_err(),"even excluded GEOM metadata participates in the complete original index digest");
        let mut changed=bytes.clone();changed[80]^=1;
        assert!(project(&changed,expected,CASP,None,3,&AtomicBool::new(false)).is_err());
        let mut changed=bytes.clone();changed.push(0);
        assert!(project(&changed,expected,CASP,None,3,&AtomicBool::new(false)).is_err(),"undeclared cached bytes cannot be ignored");
        assert!(project(&bytes[..bytes.len()-1],expected,CASP,None,3,&AtomicBool::new(false)).is_err());
        assert!(project(&bytes,expected,CASP,None,1,&AtomicBool::new(false)).is_err());
        assert!(matches!(project(&bytes,expected,CASP,None,3,&AtomicBool::new(true)),Err(Error::Cancelled)));
    }
    #[test]
    fn projection_refuses_malformed_nonmatching_indexes_and_cancels_during_streaming() {
        let bytes=fixture(0,4096);let expected=index_hash(&bytes);
        struct CancelRead<'a> { bytes:&'a [u8],cancel:&'a AtomicBool }
        impl Read for CancelRead<'_> {
            fn read(&mut self,out:&mut[u8])->std::io::Result<usize> {
                let count=self.bytes.read(out)?;self.cancel.store(true,Ordering::Relaxed);Ok(count)
            }
        }
        let cancel=AtomicBool::new(false);
        assert!(matches!(project_authenticated_index(&bytes[..96],CancelRead {bytes:&bytes[99..],cancel:&cancel},bytes.len() as u64,expected,CASP,None,4096,&cancel),Err(Error::Cancelled)));
        let mut changed=bytes.clone();changed[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(project(&changed,index_hash(&changed),GEOM,None,0,&AtomicBool::new(false)).is_err(),"a zero-match query still parses all count/extents");
        let mut changed=bytes.clone();changed[99..103].copy_from_slice(&8u32.to_le_bytes());
        assert!(project(&changed,index_hash(&changed),GEOM,None,0,&AtomicBool::new(false)).is_err());
        let mut changed=bytes.clone();changed[103+16..103+20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(project(&changed,index_hash(&changed),GEOM,None,0,&AtomicBool::new(false)).is_err(),"nonmatching payload extents must remain valid");
    }
    #[test]
    fn buffered_hash_is_exact_across_all_shared_flags_and_multiple_buffers() {
        for flags in 0..8 {
            let bytes = fixture(flags, 10001);
            let path = path();
            std::fs::write(&path, &bytes).unwrap();
            let index = PackageIndex::open(&path).unwrap();
            let mut expected = Sha256::new(); expected.update(&bytes[..96]); expected.update(&bytes[99..]);
            assert_eq!(index.index_sha256, <[u8;32]>::from(expected.finalize()));
            assert_eq!(index.entries.len(), 10001);
            assert_eq!(index.reader().unwrap().read_resource(&index.entries[10000], ReadLimits::default()).unwrap(), b"xyz");
        }
    }
    #[test]
    fn private_identity_rejects_each_public_locator_mutation_and_reordering() {
        let path = path(); std::fs::write(&path, fixture(0, 2)).unwrap();
        let index = PackageIndex::open(&path).unwrap();
        let mutations: [fn(&mut ResourceEntry); 11] = [
            |e| e.key.type_id ^= 1, |e| e.key.group_id ^= 1, |e| e.key.instance_id ^= 1,
            |e| e.ordinal ^= 1, |e| e.offset ^= 1, |e| e.stored_size ^= 1,
            |e| e.memory_size ^= 1, |e| e.compression ^= 1, |e| e.committed ^= 1,
            |e| e.extended = !e.extended, |e| e.key.instance_id ^= 1 << 63,
        ];
        for mutate in mutations {
            let mut edited = index.clone(); mutate(&mut edited.entries[0]);
            assert!(matches!(edited.reader(), Err(Error::Changed)));
        }
        let mut edited = index.clone(); edited.entries.reverse();
        assert!(matches!(edited.reader(), Err(Error::Changed)));
        let mut edited = index.clone(); edited.entries.pop();
        assert!(matches!(edited.reader(), Err(Error::Changed)));
        let mut edited = index.clone(); edited.index_sha256[0] ^= 1;
        assert!(matches!(edited.reader(), Err(Error::Changed)));
        let mut edited = index.clone(); edited.file_size ^= 1;
        assert!(matches!(edited.reader(), Err(Error::Changed)));
        let other = path.with_file_name("different.package");
        std::fs::write(&other, fixture(7, 1)).unwrap();
        let mut edited = index.clone(); edited.path = other;
        assert!(matches!(edited.reader(), Err(Error::Changed)));
        assert!(index.reader().is_ok());
    }
    #[test]
    fn equal_count_foreign_entries_cannot_replace_the_original_index_origin() {
        let first=path();let second=path();std::fs::write(&first,fixture(0,2)).unwrap();
        let mut foreign=fixture(0,2);foreign[107]^=1;std::fs::write(&second,foreign).unwrap();
        let mut index=PackageIndex::open(&first).unwrap();let other=PackageIndex::open(&second).unwrap();
        assert_eq!(index.entries.entry_count(),other.entries.entry_count());assert_eq!(index.entries.live_count(),other.entries.live_count());assert_eq!(index.entries.casp_count(),other.entries.casp_count());
        assert_ne!(index.index_sha256,other.index_sha256);index.entries=other.entries;
        // The replacement carries its own internally consistent entry digest.
        // Its private parser-origin SHA must still match THIS PackageIndex.
        assert!(matches!(index.validate_memory_identity(&AtomicBool::new(false)),Err(Error::Changed)));
        assert!(matches!(index.reader(),Err(Error::Changed)));
    }
    #[test]
    fn restored_timestamps_do_not_hide_any_header_or_index_byte_rewrite() {
        let path = path(); let bytes = fixture(0, 2);
        std::fs::write(&path, &bytes).unwrap();
        let index = PackageIndex::open(&path).unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        for offset in (0..96).chain(99..bytes.len()) {
            file.seek(SeekFrom::Start(offset as u64)).unwrap(); file.write_all(&[bytes[offset] ^ 1]).unwrap(); file.flush().unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(index.stamp.modified.unwrap())).unwrap();
            assert_eq!(FileStamp::from(&file.metadata().unwrap()), index.stamp);
            assert!(matches!(index.reader(), Err(Error::Changed)), "byte {offset}");
            file.seek(SeekFrom::Start(offset as u64)).unwrap(); file.write_all(&bytes[offset..offset+1]).unwrap(); file.flush().unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(index.stamp.modified.unwrap())).unwrap();
        }
        assert!(index.reader().is_ok());
    }
    #[test]
    fn cancelled_readers_and_empty_indexes_still_validate_header_identity() {
        let path = path(); let mut bytes = fixture(0,0); bytes.truncate(96); bytes[44..48].fill(0);
        std::fs::write(&path, bytes).unwrap();
        let index = PackageIndex::open(&path).unwrap();
        assert!(matches!(index.reader_cancellable(&AtomicBool::new(true)), Err(Error::Cancelled)));
        assert!(matches!(PackageIndex::open_cancellable(&path,&AtomicBool::new(true)), Err(Error::Cancelled)));
        assert!(index.reader().is_ok());
        let mut changed = index.clone(); changed.entries.push(ResourceEntry{key:ResourceKey::default(),ordinal:0,offset:0,stored_size:0,memory_size:0,compression:0,committed:1,extended:false});
        assert!(matches!(changed.reader(), Err(Error::Changed)));
    }
    #[test]
    fn deferred_raw_indexes_require_source_authentication_and_cancellation_does_not_poison_reuse() {
        use std::sync::atomic::AtomicUsize;
        let path=path(); std::fs::write(&path,fixture(0,2)).unwrap();
        let original=PackageIndex::open(&path).unwrap();
        let snapshot=original.index_snapshot(&AtomicBool::new(false)).unwrap();
        let count=original.entries.entry_count();let live=original.entries.live_count();let casp=original.entries.casp_count();
        let attempts=Arc::new(AtomicUsize::new(0));let calls=attempts.clone();let retained=snapshot.clone();
        let deferred=PackageIndex::deferred(path.clone(),original.index_sha256,&snapshot.header,count,live,casp,Arc::new(move |_| {
            if calls.fetch_add(1,Ordering::Relaxed)==0 { return Err(Error::Cancelled); } Ok(retained.clone())
        })).unwrap();
        assert!(!deferred.entries.is_hydrated());
        assert!(matches!(deferred.reader(),Err(Error::Cancelled)));
        assert!(!deferred.entries.is_hydrated());
        assert!(deferred.reader().is_ok());
        assert_eq!(*deferred.entries,*original.entries);
        assert_eq!(attempts.load(Ordering::Relaxed),2);
        let mut corrupt=snapshot.clone();corrupt.index[8]^=1;
        let invalid=PackageIndex::deferred(path.clone(),original.index_sha256,&snapshot.header,count,live,casp,Arc::new(move |_|Ok(corrupt.clone()))).unwrap();
        assert!(invalid.reader().is_err());
        assert!(invalid.entries.validated().is_err());
        let parsed=PackageIndex::parse_snapshot(path.clone(),&snapshot,original.index_sha256,&AtomicBool::new(false)).unwrap();
        assert_eq!(*parsed.entries,*original.entries);
        let mut source=std::fs::read(&path).unwrap();source[100]^=1;std::fs::write(&path,source).unwrap();
        assert!(parsed.reader().is_err());
    }
}
