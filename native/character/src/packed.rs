// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded PackedXml DATA reader. Layout/reference semantics follow maintained
//! S4TK models 4345132 (MIT); no row-size-only schema fallback is permitted.
use crate::{
    check,
    tuning::{inspect_nodes, Node},
    CharacterError, CombinedXmlInspection, Result,
};
use std::{
    collections::{BTreeMap, BTreeSet,VecDeque},
    sync::{Arc,Mutex,OnceLock,atomic::AtomicBool},
};
use sha2::{Digest,Sha256};
use crate::tuning_budget as heap;
const NULL: i32 = i32::MIN;
#[derive(Clone, Copy)]
struct Table {
    start: usize,
    size: usize,
    count: usize,
}
fn invalid(s: impl Into<String>) -> CharacterError {
    CharacterError::Invalid(s.into())
}
fn unsupported(s: impl Into<String>) -> CharacterError {
    CharacterError::Unsupported(s.into())
}
struct Packed<'a> {
    raw: &'a [u8],
    tables: [Table; 7],
    first: usize,
    root: usize,
    cancel: &'a AtomicBool,
    steps: usize,
    string_bytes: usize,
    strings: BTreeMap<u32, String>,
    nodes: Vec<Node>,
    heap:Option<heap::Account>,
    owned:usize,
}
impl<'a> Packed<'a> {
    fn bytes(raw: &[u8], at: usize, n: usize) -> Result<&[u8]> {
        raw.get(
            at..at
                .checked_add(n)
                .ok_or_else(|| invalid("DATA extent overflow"))?,
        )
        .ok_or_else(|| invalid("Truncated DATA extent"))
    }
    fn u32(raw: &[u8], at: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(
            Self::bytes(raw, at, 4)?.try_into().unwrap(),
        ))
    }
    fn i32(raw: &[u8], at: usize) -> Result<i32> {
        Ok(Self::u32(raw, at)? as i32)
    }
    fn relative(raw: &[u8], at: usize) -> Result<Option<usize>> {
        let delta = Self::i32(raw, at)?;
        if delta == NULL {
            return Ok(None);
        }
        let p = (at as i64)
            .checked_add(delta as i64)
            .ok_or_else(|| invalid("DATA relative overflow"))?;
        if p < 0 || p as usize > raw.len() {
            return Err(invalid("DATA relative target extent"));
        }
        Ok(Some(p as usize))
    }
    fn cstr(raw: &[u8], at: usize, end: usize, max: usize,budget:Option<&heap::Account>) -> Result<String> {
        if at >= end || end > raw.len() {
            return Err(invalid("DATA string extent"));
        }
        let region = &raw[at..end.min(at.saturating_add(max + 1))];
        let len = region
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| invalid("DATA string terminator/budget"))?;
        heap::string(budget,len)?;String::from_utf8(region[..len].to_vec()).map_err(|_| invalid("DATA string UTF-8"))
    }
    fn new(raw: &'a [u8], cancel: &'a AtomicBool,budget:Option<heap::Account>) -> Result<Self> {
        check(cancel)?;
        if raw.len() > 32 * 1024 * 1024 || raw.get(..4) != Some(b"DATA") {
            return Err(unsupported("Combined DATA magic/byte budget"));
        }
        let version = Self::u32(raw, 4)?;
        let header = match version {
            0x100 => 24,
            0x101 => 28,
            _ => return Err(unsupported(format!("DATA version {version:08X}"))),
        };
        Self::bytes(raw, 0, header)?;
        let to = Self::relative(raw, 8)?.ok_or_else(|| invalid("DATA null table offset"))?;
        let so = Self::relative(raw, 16)?.ok_or_else(|| invalid("DATA null schema offset"))?;
        if Self::u32(raw, 12)? != 7 || Self::u32(raw, 20)? != 3 {
            return Err(unsupported(
                "PackedXml requires seven tables and three declared schemas",
            ));
        }
        if to < header || so < header {
            return Err(invalid("DATA header/table overlap"));
        }
        Self::bytes(raw, to, 7 * 28)?;
        Self::bytes(raw, so, 3 * 24)?;
        let expected: [&[(&str, u16, usize)]; 3] = [
            &[
                ("first_element", 13, 0),
                ("top_element", 13, 4),
                ("element_count", 7, 8),
                ("string_table", 14, 12),
            ],
            &[("text", 7, 0), ("attrs", 13, 4), ("children", 13, 8)],
            &[("name", 7, 0), ("value", 7, 4)],
        ];
        let sizes = [20, 12, 8, 4, 4, 4, 1];
        let types = [13, 13, 13, 13, 13, 11, 1];
        let mut schemas = BTreeMap::new();
        for i in 0..3 {
            let p = so + i * 24;
            let size = Self::u32(raw, p + 12)? as usize;
            let cols =
                Self::relative(raw, p + 16)?.ok_or_else(|| invalid("DATA null schema columns"))?;
            let count = Self::u32(raw, p + 20)? as usize;
            if count > 64 {
                return Err(unsupported("DATA schema column budget"));
            }
            Self::bytes(raw, cols, count * 20)?;
            let mut entries = BTreeMap::new();
            for c in (0..count).map(|j| cols + j * 20) {
                let np = Self::relative(raw, c)?.ok_or_else(|| invalid("DATA null column name"))?;
                let name = Self::cstr(raw, np, raw.len(), 128,budget.as_ref())?;
                let typ = u16::from_le_bytes(Self::bytes(raw, c + 8, 2)?.try_into().unwrap());
                let offset = Self::u32(raw, c + 12)? as usize;
                heap::charge(budget.as_ref(),256)?;
                if offset >= size || entries.insert(name, (typ, offset)).is_some() {
                    return Err(invalid("DATA duplicate/invalid column"));
                }
            }
            heap::charge(budget.as_ref(),256)?;schemas.insert(p, (size, entries));
        }
        let mut tables = [Table {
            start: 0,
            size: 0,
            count: 0,
        }; 7];
        let mut previous = 0;
        for i in 0..7 {
            let p = to + i * 28;
            let schema = Self::relative(raw, p + 8)?;
            let size = Self::u32(raw, p + 16)? as usize;
            if size != sizes[i] || Self::u32(raw, p + 12)? != types[i] {
                return Err(unsupported(format!("PackedXml table {i} layout")));
            }
            let unaligned =
                Self::relative(raw, p + 20)?.ok_or_else(|| invalid("DATA null rows"))?;
            let start = unaligned
                .checked_add(15)
                .ok_or_else(|| invalid("DATA alignment overflow"))?
                & !15;
            let count = Self::u32(raw, p + 24)? as usize;
            let bytes = size
                .checked_mul(count)
                .ok_or_else(|| invalid("DATA table extent overflow"))?;
            Self::bytes(raw, start, bytes)?;
            if start < to + 7 * 28 || (i > 0 && start < previous) {
                return Err(invalid("DATA overlapping/out-of-order table rows"));
            }
            previous = start + bytes;
            if i < 3 {
                let (ss, columns) = schema.and_then(|s| schemas.get(&s)).ok_or_else(|| {
                    unsupported(format!("PackedXml table {i} references no declared schema"))
                })?;
                if *ss != size
                    || columns.len() != expected[i].len()
                    || expected[i]
                        .iter()
                        .any(|(n, t, o)| columns.get(*n) != Some(&(*t, *o)))
                {
                    return Err(unsupported(format!("PackedXml table {i} column schema")));
                }
            } else if schema.is_some() {
                return Err(unsupported("PackedXml primitive table has schema"));
            }
            tables[i] = Table { start, size, count };
        }
        if tables[0].count != 1 {
            return Err(unsupported("PackedXml document count"));
        }
        let mut out = Self {
            raw,
            tables,
            first: 0,
            root: 0,
            cancel,
            steps: 0,
            string_bytes: 0,
            strings: BTreeMap::new(),
            nodes: vec![],
            heap:budget,
            owned:0,
        };
        out.first = out
            .pointer(tables[0].start, 1)?
            .ok_or_else(|| invalid("DATA first element absent"))?;
        out.root = out
            .pointer(tables[0].start + 4, 1)?
            .ok_or_else(|| invalid("DATA root absent"))?;
        Ok(out)
    }
    fn step(&mut self) -> Result<()> {
        self.steps += 1;
        if self.steps > 6_000_000 {
            return Err(invalid("PackedXml reference budget"));
        }
        if self.steps % 1024 == 0 {
            check(self.cancel)?
        }
        Ok(())
    }
    fn keep(&mut self,bytes:usize)->Result<()>{if self.heap.is_some(){self.owned=self.owned.checked_add(bytes).ok_or_else(||invalid("Tuning inspection heap budget accounting overflow"))?;}Ok(())}
    fn row(&self, p: usize, table: usize) -> Result<usize> {
        let t = self.tables[table];
        if p < t.start || (p - t.start) % t.size != 0 || (p - t.start) / t.size >= t.count {
            return Err(invalid(format!(
                "Invalid DATA row reference in table {table}"
            )));
        }
        Ok(p)
    }
    fn pointer(&self, p: usize, table: usize) -> Result<Option<usize>> {
        Self::relative(self.raw, p)?
            .map(|p| self.row(p, table))
            .transpose()
    }
    fn refs(
        &mut self,
        start: Option<usize>,
        table: usize,
        target: usize,
        max: usize,
    ) -> Result<Vec<usize>> {
        let Some(mut p) = start else {
            return Ok(vec![]);
        };
        self.row(p, table)?;
        let mut out = vec![];
        let t = self.tables[table];
        while p < t.start + t.count * t.size {
            self.step()?;
            let Some(v) = self.pointer(p, target)? else {
                return Ok(out);
            };
            if out.len() >= max {
                return Err(invalid("PackedXml list budget"));
            }
            heap::reserve(self.heap.as_ref(),&mut out,1)?;out.push(v);
            p += 4;
        }
        Err(invalid("DATA unterminated reference list"))
    }
    fn text(&mut self, id: u32) -> Result<String> {
        self.step()?;
        if let Some(s) = self.strings.get(&id) {
            heap::string(self.heap.as_ref(),s.len())?;
            return Ok(s.clone());
        }
        let t = self.tables[5];
        if id as usize >= t.count {
            return Err(invalid("DATA string index"));
        }
        let p = Self::relative(self.raw, t.start + id as usize * 4)?
            .ok_or_else(|| invalid("DATA null string"))?;
        let chars = self.tables[6];
        if p < chars.start {
            return Err(invalid("DATA string outside character table"));
        }
        let s = Self::cstr(self.raw, p, chars.start + chars.count, 65536,self.heap.as_ref())?;
        self.string_bytes += s.len();
        if self.string_bytes > 128 * 1024 * 1024 {
            return Err(invalid("DATA string byte budget"));
        }
        if self.strings.len() < 32768 {
            heap::string(self.heap.as_ref(),s.len())?;heap::charge(self.heap.as_ref(),256)?;
            self.keep(s.capacity().saturating_add(384))?;
            self.strings.insert(id, s.clone());
        }
        Ok(s)
    }
    fn attr(&mut self, p: usize) -> Result<BTreeMap<String, String>> {
        let start = self.pointer(p + 4, 4)?;
        let mut out = BTreeMap::new();
        for a in self.refs(start, 4, 2, 128)? {
            let name = self.text(Self::u32(self.raw, a)?)?;
            let value = self.text(Self::u32(self.raw, a + 4)?)?;
            heap::charge(self.heap.as_ref(),256)?;if out.insert(name, value).is_some() {
                return Err(invalid("PackedXml duplicate attribute"));
            }
        }
        Ok(out)
    }
    fn children(&mut self, p: usize) -> Result<Vec<usize>> {
        let start = self.pointer(p + 8, 3)?;
        self.refs(start, 3, 1, 1_500_000)
    }
    fn tag(&mut self, p: usize) -> Result<String> {
        self.row(p, 1)?;
        if p < self.first {
            return Err(invalid("Expected PackedXml element"));
        }
        self.text(Self::u32(self.raw, p)?)
    }
    fn capture(&mut self, p: usize, path: &mut BTreeSet<usize>, depth: usize) -> Result<usize> {
        let mark=heap::mark(self.heap.as_ref());let before_owned=self.owned;
        self.step()?;
        if depth > 64 || self.nodes.len() >= 500_000 {
            return Err(invalid("Selective PackedXml depth/node budget"));
        }
        heap::charge(self.heap.as_ref(),128)?;if !path.insert(p) {
            return Err(invalid("PackedXml node reference cycle"));
        }
        let tag = self.tag(p)?;
        let attrs = self.attr(p)?;
        let id = self.nodes.len();
        let before_vector=heap::vec_owned(&self.nodes);heap::reserve(self.heap.as_ref(),&mut self.nodes,1)?;self.keep(heap::vec_owned(&self.nodes).saturating_sub(before_vector))?;
        if self.heap.is_some(){self.keep(heap::text_owned(&tag).saturating_add(heap::attrs_owned(&attrs)))?;}
        self.nodes.push(Node {
            tag,
            attrs,
            text: String::new(),
            children: vec![],
        });
        for child in self.children(p)? {
            if child < self.first {
                if self.pointer(child + 4, 4)?.is_some() || self.pointer(child + 8, 3)?.is_some() {
                    return Err(invalid("PackedXml text node has element fields"));
                }
                let text = self.text(Self::u32(self.raw, child)?)?;
                if self.nodes[id].text.len() + text.len() > 65536 {
                    return Err(invalid("PackedXml node text budget"));
                }
                let before=heap::text_owned(&self.nodes[id].text);heap::push_text(self.heap.as_ref(),&mut self.nodes[id].text,&text)?;self.keep(heap::text_owned(&self.nodes[id].text).saturating_sub(before))?;
            } else {
                let c = self.capture(child, path, depth + 1)?;
                let before=heap::vec_owned(&self.nodes[id].children);heap::reserve(self.heap.as_ref(),&mut self.nodes[id].children,1)?;self.keep(heap::vec_owned(&self.nodes[id].children).saturating_sub(before))?;self.nodes[id].children.push(c);
            }
        }
        path.remove(&p);
        heap::finish(self.heap.as_ref(),mark,before_owned,self.owned)?;
        Ok(id)
    }
    fn capture_nodes(mut self, classes: &[&str]) -> Result<crate::tuning::NodeInput> {
        let mark=heap::mark(self.heap.as_ref());let before=self.owned;
        if self.tag(self.root)? != "combined" {
            return Err(unsupported("DATA root is not combined"));
        }
        heap::finish(self.heap.as_ref(),mark,before,self.owned)?;
        let mut roots = vec![];
        let mut groups = vec![];
        let mut local_owned=0usize;
        for p in self.children(self.root)? {
            let mark=heap::mark(self.heap.as_ref());let before_owned=self.owned.saturating_add(local_owned);
            match self.tag(p)?.as_str() {
                "g" => {let before=heap::vec_owned(&groups);heap::reserve(self.heap.as_ref(),&mut groups,1)?;local_owned=local_owned.saturating_add(heap::vec_owned(&groups).saturating_sub(before));groups.push(self.capture(p, &mut BTreeSet::new(), 0)?)},
                "R" => {
                    let values=self.attr(p)?;if let Some(namespace)=values.get("n"){heap::string(self.heap.as_ref(),namespace.len())?;}let namespace = values.get("n").cloned().unwrap_or_default();
                    for r in self.children(p)? {
                        let item_mark=heap::mark(self.heap.as_ref());let item_owned=self.owned.saturating_add(local_owned);
                        if self.tag(r)? == "I"
                            && self
                                .attr(r)?
                                .get("c")
                                .is_some_and(|c| classes.contains(&c.as_str()))
                        {
                            if roots.len() >= 4096 {
                                return Err(invalid("PackedXml modifier record budget"));
                            }
                            let before=heap::vec_owned(&roots);heap::reserve(self.heap.as_ref(),&mut roots,1)?;heap::string(self.heap.as_ref(),namespace.len())?;local_owned=local_owned.saturating_add(heap::vec_owned(&roots).saturating_sub(before)).saturating_add(namespace.len()+128);roots.push((
                                self.capture(r, &mut BTreeSet::new(), 0)?,
                                namespace.clone(),
                            ));
                        }
                        heap::finish(self.heap.as_ref(),item_mark,item_owned,self.owned.saturating_add(local_owned))?;
                    }
                }
                _ => {}
            }
            heap::finish(self.heap.as_ref(),mark,before_owned,self.owned.saturating_add(local_owned))?;
        }
        Ok((self.nodes, roots, groups,false))
    }
}
/// Reads only the proven seven-table PackedXml layout and retains exact
/// unknown context tokens. Native record applicability/precedence is separate.
pub fn inspect_combined_data(bytes: &[u8], cancel: &AtomicBool) -> Result<CombinedXmlInspection> {
    let (nodes, roots, groups, _) =
        read_combined_data_nodes(bytes, &["Client_CASModifierTuning"], cancel)?;
    inspect_nodes(nodes, roots, groups, cancel)
}
pub(crate) fn read_combined_data_nodes(
    bytes: &[u8],
    classes: &[&str],
    cancel: &AtomicBool,
) -> Result<crate::tuning::NodeInput> {
    read_combined_data_nodes_budget(bytes,classes,cancel,None)
}
pub(crate) fn read_combined_data_nodes_budget(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,budget:Option<heap::Account>)->Result<crate::tuning::NodeInput>{Packed::new(bytes,cancel,budget)?.capture_nodes(classes)}
pub fn inspect_combined_tuning(bytes: &[u8], cancel: &AtomicBool) -> Result<CombinedXmlInspection> {
    if bytes.starts_with(b"DATA") {
        inspect_combined_data(bytes, cancel)
    } else {
        crate::inspect_combined_xml(bytes, cancel)
    }
}

const INSPECTION_CACHE_BYTES:usize=64*1024*1024;
const INSPECTION_CACHE_ENTRIES:usize=512;
#[derive(Clone,Debug,Default,serde::Serialize)]
pub struct CombinedTuningCacheStats {
    pub hits:u64,pub misses:u64,pub parses:u64,pub insertions:u64,pub evictions:u64,pub bypasses:u64,
    pub entries:usize,pub retained_bytes:usize,pub budget_bytes:usize,
}
struct InspectionEntry {digest:[u8;32],input_len:usize,value:Arc<CombinedXmlInspection>,charge:usize}
struct InspectionCache {entries:VecDeque<InspectionEntry>,used:usize,base:usize,budget:usize,limit:usize,stats:CombinedTuningCacheStats}
impl InspectionCache {
    fn new(budget:usize,limit:usize)->Self {
        let limit=limit.min(INSPECTION_CACHE_ENTRIES).min(budget.saturating_sub(64)/std::mem::size_of::<InspectionEntry>());
        let mut entries=VecDeque::new();
        let _=entries.try_reserve_exact(limit);
        let mut base=if entries.capacity()==0{0}else{entries.capacity().saturating_mul(std::mem::size_of::<InspectionEntry>()).saturating_add(64)};
        if base>budget {entries=VecDeque::new();base=0;}
        let limit=limit.min(entries.capacity());
        Self {entries,used:base,base,budget,limit,stats:CombinedTuningCacheStats::default()}
    }
    fn get(&mut self,digest:[u8;32],input_len:usize)->Option<Arc<CombinedXmlInspection>> {
        let position=self.entries.iter().position(|entry|entry.digest==digest&&entry.input_len==input_len)?;
        let entry=self.entries.remove(position)?;let value=entry.value.clone();self.entries.push_back(entry);
        self.stats.hits=self.stats.hits.saturating_add(1);Some(value)
    }
    fn put(&mut self,digest:[u8;32],input_len:usize,value:Arc<CombinedXmlInspection>,charge:usize) {
        if self.limit==0||charge>self.budget.saturating_sub(self.base) {
            self.stats.bypasses=self.stats.bypasses.saturating_add(1);return;
        }
        while !self.entries.is_empty()&&(self.entries.len()>=self.limit||self.used.saturating_add(charge)>self.budget) {
            if let Some(entry)=self.entries.pop_front(){self.used=self.used.saturating_sub(entry.charge);self.stats.evictions=self.stats.evictions.saturating_add(1);}
        }
        if self.used.saturating_add(charge)>self.budget {self.stats.bypasses=self.stats.bypasses.saturating_add(1);return;}
        self.used+=charge;self.entries.push_back(InspectionEntry {digest,input_len,value,charge});
        self.stats.insertions=self.stats.insertions.saturating_add(1);
    }
    fn snapshot(&self)->CombinedTuningCacheStats {
        CombinedTuningCacheStats {entries:self.entries.len(),retained_bytes:self.used,budget_bytes:self.budget,..self.stats.clone()}
    }
}
fn heap_buffer(capacity:usize,element:usize)->usize {
    if capacity==0{0}else{capacity.saturating_mul(element).saturating_add(64)}
}
fn strings_charge(values:&Vec<String>)->usize {
    values.iter().fold(heap_buffer(values.capacity(),std::mem::size_of::<String>()),|sum,value|sum.saturating_add(heap_buffer(value.capacity(),1)))
}
/// Retained heap buffers use actual capacities, including every nested context,
/// duplicate binding, XML buffer and diagnostic string. 512 bytes per BTreeMap
/// element conservatively covers even single-entry allocated nodes and edges.
fn inspection_charge(value:&CombinedXmlInspection)->usize {
    let mut charge=std::mem::size_of::<CombinedXmlInspection>().saturating_add(2*std::mem::size_of::<usize>()).saturating_add(64)
        .saturating_add(heap_buffer(value.records.capacity(),std::mem::size_of::<crate::TuningRecord>()))
        .saturating_add(strings_charge(&value.issues));
    for record in &value.records {
        charge=charge.saturating_add(heap_buffer(record.resource_namespace.capacity(),1)).saturating_add(strings_charge(&record.issues));
        for context in [&record.context.ages,&record.context.genders,&record.context.species,&record.context.occult].into_iter().flatten() {
            charge=charge.saturating_add(strings_charge(context));
        }
        charge=charge.saturating_add(record.modifier_names.len().saturating_mul(512));
        for name in record.modifier_names.values(){charge=charge.saturating_add(heap_buffer(name.capacity(),1));}
        charge=charge.saturating_add(record.scales.len().saturating_mul(512))
            .saturating_add(heap_buffer(record.scale_bindings.capacity(),std::mem::size_of::<(u64,String,f32)>()))
            .saturating_add(heap_buffer(record.duplicate_names.capacity(),std::mem::size_of::<(u64,String)>()));
        for (_,name,_) in &record.scale_bindings {charge=charge.saturating_add(heap_buffer(name.capacity(),1));}
        for (_,name) in &record.duplicate_names {charge=charge.saturating_add(heap_buffer(name.capacity(),1));}
        if let Some(xml)=&record.resolved_xml {charge=charge.saturating_add(heap_buffer(xml.capacity(),1));}
    }
    charge
}
fn inspection_cache()->&'static Mutex<InspectionCache> {
    static CACHE:OnceLock<Mutex<InspectionCache>>=OnceLock::new();
    CACHE.get_or_init(||Mutex::new(InspectionCache::new(INSPECTION_CACHE_BYTES,INSPECTION_CACHE_ENTRIES)))
}
fn cached_inspection(bytes:&[u8],cancel:&AtomicBool,cache:&Mutex<InspectionCache>,
    parse:impl FnOnce(&[u8],&AtomicBool)->Result<CombinedXmlInspection>)->Result<Arc<CombinedXmlInspection>> {
    check(cancel)?;
    let mut digest=Sha256::new();
    for chunk in bytes.chunks(1024*1024){check(cancel)?;digest.update(chunk);}
    let digest:[u8;32]=digest.finalize().into();check(cancel)?;
    if let Ok(mut cache)=cache.lock() {
        if let Some(hit)=cache.get(digest,bytes.len()){drop(cache);check(cancel)?;return Ok(hit);}
        cache.stats.misses=cache.stats.misses.saturating_add(1);cache.stats.parses=cache.stats.parses.saturating_add(1);
    }
    // Neither the hash nor an expensive parse holds the shared cache mutex.
    // Failures and cancelled parsing never publish an entry.
    let value=Arc::new(parse(bytes,cancel)?);check(cancel)?;
    let charge=inspection_charge(&value);check(cancel)?;
    let result=if let Ok(mut cache)=cache.lock() {
        check(cancel)?;
        if let Some(existing)=cache.get(digest,bytes.len()){existing}
        else {cache.put(digest,bytes.len(),value.clone(),charge);value}
    } else {value};
    check(cancel)?;Ok(result)
}
/// Same-process immutable parse reuse only. Callers must still resolve, read
/// and pin the actual complete source payload before invoking this function.
/// Cache identity is computed internally from all bytes, never a caller hash.
pub fn inspect_combined_tuning_cached(bytes:&[u8],cancel:&AtomicBool)->Result<Arc<CombinedXmlInspection>> {
    check(cancel)?;
    if bytes.len()>32*1024*1024{return inspect_combined_tuning(bytes,cancel).map(Arc::new);}
    cached_inspection(bytes,cancel,inspection_cache(),inspect_combined_tuning)
}
pub fn combined_tuning_cache_stats()->CombinedTuningCacheStats {
    inspection_cache().lock().map(|cache|cache.snapshot()).unwrap_or_default()
}

#[cfg(test)]
mod inspection_cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize,Ordering};
    const XML:&str=r#"<combined><!--A--><R n="cas_modifier"><I c="Client_CASModifierTuning" s="123"><L n="Ages"><E>ADULT</E></L><L n="Modifiers"><U><T n="ModifierName">ymHead_Test</T><T n="Scale">0.25</T></U></L></I></R></combined>"#;
    #[test]
    fn full_raw_identity_reuses_arcs_and_changed_or_ignored_bytes_cannot_alias() {
        let cache=Mutex::new(InspectionCache::new(1024*1024,8));let cancel=AtomicBool::new(false);
        let first=cached_inspection(XML.as_bytes(),&cancel,&cache,inspect_combined_tuning).unwrap();
        let same=cached_inspection(XML.as_bytes(),&cancel,&cache,inspect_combined_tuning).unwrap();assert!(Arc::ptr_eq(&first,&same));
        let ignored=XML.replace("<!--A-->","<!--B-->");let different=cached_inspection(ignored.as_bytes(),&cancel,&cache,inspect_combined_tuning).unwrap();
        assert!(!Arc::ptr_eq(&first,&different));assert_eq!(format!("{first:?}"),format!("{different:?}"));
        let changed=XML.replace("0.25","0.75");let new=cached_inspection(changed.as_bytes(),&cancel,&cache,inspect_combined_tuning).unwrap();
        let name=external_cas_scene::fnv64("ymHead_Test").unwrap();assert_eq!(first.records[0].scales[&name],0.25);assert_eq!(new.records[0].scales[&name],0.75);
        let stats=cache.lock().unwrap().snapshot();assert_eq!(stats.entries,3);assert_eq!(stats.parses,3);assert_eq!(stats.hits,1);assert!(stats.retained_bytes<=stats.budget_bytes);
    }
    #[test]
    fn failures_and_cancelled_parsing_are_not_retained_and_cancelled_hits_refuse() {
        let cache=Mutex::new(InspectionCache::new(1024*1024,8));let cancel=AtomicBool::new(false);
        for _ in 0..2 {assert!(cached_inspection(b"<combined><R",&cancel,&cache,inspect_combined_tuning).is_err());}
        assert_eq!(cache.lock().unwrap().snapshot().entries,0);
        assert!(matches!(cached_inspection(XML.as_bytes(),&cancel,&cache,|raw,flag| {
            let parsed=inspect_combined_tuning(raw,flag)?;flag.store(true,Ordering::Relaxed);Ok(parsed)
        }),Err(CharacterError::Cancelled)));
        assert_eq!(cache.lock().unwrap().snapshot().entries,0);cancel.store(false,Ordering::Relaxed);
        let first=cached_inspection(XML.as_bytes(),&cancel,&cache,inspect_combined_tuning).unwrap();cancel.store(true,Ordering::Relaxed);
        assert!(matches!(cached_inspection(XML.as_bytes(),&cancel,&cache,inspect_combined_tuning),Err(CharacterError::Cancelled)));
        cancel.store(false,Ordering::Relaxed);assert!(Arc::ptr_eq(&first,&cached_inspection(XML.as_bytes(),&cancel,&cache,inspect_combined_tuning).unwrap()));
    }
    #[test]
    fn actual_nested_capacities_and_map_overhead_are_charged_and_lru_is_bounded() {
        let cancel=AtomicBool::new(false);let base=inspect_combined_tuning(XML.as_bytes(),&cancel).unwrap();let charge=inspection_charge(&base);
        let mut larger=base.clone();let before=inspection_charge(&larger);let previous=larger.records[0].context.ages.as_ref().unwrap()[0].capacity();
        larger.records[0].context.ages.as_mut().unwrap()[0].reserve(8192);let added=larger.records[0].context.ages.as_ref().unwrap()[0].capacity()-previous;assert!(inspection_charge(&larger)>=before+added);
        let before=inspection_charge(&larger);larger.records[0].scales.insert(9,1.);assert!(inspection_charge(&larger)>=before+512);
        larger.records[0].resolved_xml=Some(Vec::with_capacity(2*1024*1024));assert!(inspection_charge(&larger)>=2*1024*1024);
        let tiny=Mutex::new(InspectionCache::new(charge.saturating_sub(1),1));let bypass=cached_inspection(XML.as_bytes(),&cancel,&tiny,inspect_combined_tuning).unwrap();assert_eq!(bypass.records.len(),1);
        let stats=tiny.lock().unwrap().snapshot();assert_eq!(stats.entries,0);assert_eq!(stats.bypasses,1);assert!(stats.retained_bytes<=stats.budget_bytes);
        let lru=Mutex::new(InspectionCache::new(1024*1024,2));let calls=AtomicUsize::new(0);
        for raw in [XML.to_string(),XML.replace("123","124"),XML.to_string(),XML.replace("123","125"),XML.replace("123","124")] {
            cached_inspection(raw.as_bytes(),&cancel,&lru,|bytes,flag| {calls.fetch_add(1,Ordering::Relaxed);inspect_combined_tuning(bytes,flag)}).unwrap();
        }
        let stats=lru.lock().unwrap().snapshot();assert_eq!(calls.load(Ordering::Relaxed),4);assert_eq!(stats.entries,2);assert_eq!(stats.evictions,2);assert!(stats.retained_bytes<=stats.budget_bytes);
    }
    #[test]
    fn concurrent_misses_share_one_retained_identity_without_holding_parse_lock() {
        let cache=Arc::new(Mutex::new(InspectionCache::new(1024*1024,8)));let barrier=Arc::new(std::sync::Barrier::new(4));
        let workers=(0..4).map(|_| {let cache=cache.clone();let barrier=barrier.clone();std::thread::spawn(move || {
            cached_inspection(XML.as_bytes(),&AtomicBool::new(false),&cache,|raw,cancel| {barrier.wait();inspect_combined_tuning(raw,cancel)}).unwrap()
        })}).collect::<Vec<_>>();let values=workers.into_iter().map(|worker|worker.join().unwrap()).collect::<Vec<_>>();
        assert!(values.iter().all(|value|Arc::ptr_eq(value,&values[0])));assert_eq!(cache.lock().unwrap().snapshot().entries,1);
    }
}
/// Retains a schema-checked PackedXml document (such as an installed ASM)
/// without assigning combined-tuning shared-reference semantics to its tags.
pub fn inspect_packed_xml_document(bytes:&[u8],cancel:&AtomicBool)->Result<crate::ResolvedTuningNode>{
    let mut reader=Packed::new(bytes,cancel,None)?;
    let root=reader.capture(reader.root,&mut BTreeSet::new(),0)?;
    fn copy(nodes:&[Node],id:usize)->crate::ResolvedTuningNode{
        let n=&nodes[id];crate::ResolvedTuningNode{tag:n.tag.clone(),attrs:n.attrs.clone(),text:n.text.clone(),children:n.children.iter().map(|i|copy(nodes,*i)).collect()}
    }
    check(cancel)?;Ok(copy(&reader.nodes,root))
}
