// SPDX-License-Identifier: GPL-3.0-or-later
//! Original CAS trait-list record/working-vector adapters. No resource discovery,
//! eligibility, entitlement or selected-Sim inference occurs here.
use crate::HostValue as V;
use external_cas_room::DataDocument;
use std::collections::{BTreeMap, BTreeSet};

/// Internal immutable editor snapshot table, never an ordinary game service.
pub const AVAILABLE_TRAIT_RECORDS_BY_GROUP_KEY: &str = "ExternalCAS.AvailableTraitRecordsByGroup";
fn canonical_id(value: &V) -> Result<u64, String> {
    let V::String(raw) = value else {
        return Err("Trait identity must be a UInt64 decimal String".into());
    };
    let id = raw
        .parse::<u64>()
        .map_err(|_| "Trait identity exceeds UInt64")?;
    if id.to_string() != *raw {
        return Err("Trait identity is not canonical UInt64 decimal".into());
    }
    Ok(id)
}
fn pool_fields(value: &V) -> Result<(u64, &BTreeMap<String, V>), String> {
    let V::Object(pool) = value else {
        return Err("Available-trait table is not an Object".into());
    };
    if pool.len() != 2 {
        return Err("Available-trait table schema differs".into());
    }
    let id = canonical_id(pool.get("simId").ok_or("Available-trait SimID absent")?)?;
    if id == 0 {
        return Err("Available-trait SimID absent".into());
    }
    let Some(V::Object(groups)) = pool.get("groups") else {
        return Err("Available-trait group map absent".into());
    };
    Ok((id, groups))
}
pub fn validate_pool(value: &V, current_sim_id: Option<u64>) -> Result<(), String> {
    let (id, groups) = pool_fields(value)?;
    if current_sim_id != Some(id) {
        return Err("Available-trait table belongs to another or unobserved Sim".into());
    }
    for (key, value) in groups {
        let group = key
            .parse::<u32>()
            .map_err(|_| "Available-trait group key exceeds UInt32")?;
        if group.to_string() != *key {
            return Err("Available-trait group key is not canonical UInt32 decimal".into());
        }
        let V::List(records) = value else {
            return Err("Available-trait group is not an Array".into());
        };
        let mut previous = None;
        for record in records {
            let V::Object(record) = record else {
                return Err("Available-trait record is not an Object".into());
            };
            let id = canonical_id(record.get("id").ok_or("Available-trait record ID absent")?)?;
            if previous.is_some_and(|old| old >= id) {
                return Err(
                    "Available-trait records must retain native unsigned sorted unique IDs".into(),
                );
            }
            previous = Some(id);
            if record.get("type") != Some(&V::String("0".into())) {
                return Err("Available personality-trait record has another type".into());
            }
            if !matches!(record.get("equipped"), Some(V::Bool(_))) {
                return Err("Available-trait equipped state unobserved".into());
            }
            match record.get("conflictTraits") {
                Some(V::Undefined) => {}
                Some(V::List(titles)) => {
                    for title in titles {
                        let V::Object(loc) = title else {
                            return Err("Conflict title is not a LocKey".into());
                        };
                        if !matches!(loc.get("hash"),Some(V::Number(n))if n.is_finite()&&n.fract()==0.&&*n>=0.&&*n<=u32::MAX as f64)
                        {
                            return Err("Conflict title hash is not UInt32".into());
                        }
                    }
                }
                _ => return Err("Conflict state must be native Undefined or a title Array".into()),
            }
        }
    }
    Ok(())
}
/// Original source asks separately for each group. Never answer another group
/// or Sim by returning a shared fallback Array. Negative AS Int32 selectors
/// preserve their raw UInt32 group bit pattern.
pub fn reply_pool(pool: &V, current_sim_id: u64, payload: Option<&V>) -> Result<V, String> {
    let (id, groups) = pool_fields(pool)?;
    if id != current_sim_id {
        return Err("Available-trait table is stale for selected Sim".into());
    }
    let Some(V::Object(query)) = payload else {
        return Err("Trait-list query must be an Object".into());
    };
    if query.keys().any(|key| key != "simId" && key != "groupId") {
        return Err("Trait-list query contains an unsupported selector".into());
    }
    if let Some(value) = query.get("simId") {
        if canonical_id(value)? != current_sim_id {
            return Err("Trait-list query requested another Sim".into());
        }
    }
    let Some(V::Number(group)) = query.get("groupId") else {
        return Err("Trait-list group selector absent or not Number".into());
    };
    if !group.is_finite()
        || group.fract() != 0.
        || *group < i32::MIN as f64
        || *group > u32::MAX as f64
    {
        return Err("Trait-list group selector is outside native Int32/UInt32".into());
    }
    let key = if *group < 0. {
        (*group as i32 as u32).to_string()
    } else {
        (*group as u32).to_string()
    };
    groups
        .get(&key)
        .cloned()
        .ok_or_else(|| format!("Trait-list group {key} is not qualified"))
}

#[derive(Clone, Copy, Debug)]
pub struct TraitView<'a> {
    pub id: u64,
    pub original_bytes: &'a [u8],
    pub document: &'a DataDocument,
}
#[derive(Clone, Debug, Default)]
pub struct TraitTypeIndex {
    pub observed: BTreeMap<u64, i64>,
    pub unsupported_present: BTreeMap<u64, String>,
    /// Absence only means native registry miss after the caller proves coverage.
    pub complete: bool,
}
impl TraitTypeIndex {
    fn get(&self, id: u64) -> Result<Option<i64>, String> {
        if let Some(issue) = self.unsupported_present.get(&id) {
            return Err(format!(
                "Present trait {id} has unqualified classification: {issue}"
            ));
        }
        if let Some(value) = self.observed.get(&id) {
            return Ok(Some(*value));
        }
        if self.complete {
            Ok(None)
        } else {
            Err(format!(
                "Trait {id} absence is not proven by a complete registry"
            ))
        }
    }
}
/// Native33E2C0 appends every matching current ID in working-vector order.
/// Requested Int32 is sign extended before comparing the source Signed64 type.
/// This is the separate current/conflict vector, NOT an eligibility union.
/// Original GetAll type0 never appends it to the eligible candidate vector:
/// the caller's E6100 branch is gated on requested type5. Sorting/deduplication
/// of eligible candidates remains a separate caller operation.
pub fn current_ids_of_type(
    working: &[u64],
    requested_type: i32,
    index: &TraitTypeIndex,
) -> Result<Vec<u64>, String> {
    let mut result = Vec::new();
    for &id in working {
        if index.get(id)? == Some(i64::from(requested_type)) {
            result.push(id);
        }
    }
    Ok(result)
}
fn object(values: impl IntoIterator<Item = (&'static str, V)>) -> V {
    V::Object(values.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn loc(hash: u32) -> V {
    object([("hash", V::Number(f64::from(hash)))])
}
struct Raw<'a> {
    bytes: &'a [u8],
}
impl<'a> Raw<'a> {
    fn take(&self, at: usize, len: usize) -> Result<&'a [u8], String> {
        self.bytes
            .get(at..at.checked_add(len).ok_or("Trait cell extent overflow")?)
            .ok_or_else(|| "Truncated original trait cell".into())
    }
    fn u32(&self, at: usize) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(at, 4)?.try_into().unwrap()))
    }
    fn i64(&self, at: usize) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.take(at, 8)?.try_into().unwrap()))
    }
    fn u64(&self, at: usize) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(at, 8)?.try_into().unwrap()))
    }
    fn relative(&self, at: usize) -> Result<Option<usize>, String> {
        let d = i32::from_le_bytes(self.take(at, 4)?.try_into().unwrap());
        if d == i32::MIN {
            return Ok(None);
        }
        let p = (at as i64)
            .checked_add(i64::from(d))
            .filter(|p| *p >= 0 && *p <= self.bytes.len() as i64)
            .ok_or("Trait relative extent")?;
        Ok(Some(p as usize))
    }
    fn text(&self, at: usize) -> Result<&'a str, String> {
        let rest = self.bytes.get(at..).ok_or("Trait string extent")?;
        let n = rest
            .iter()
            .position(|b| *b == 0)
            .ok_or("Trait string terminator")?;
        std::str::from_utf8(&rest[..n]).map_err(|_| "Trait string UTF8".into())
    }
    fn tables(&self) -> Result<Vec<(usize, u16, usize, usize, Option<usize>)>, String> {
        if self.bytes.get(..4) != Some(b"DATA") || !matches!(self.u32(4)?, 0x100 | 0x101) {
            return Err("Trait original SimData header differs".into());
        }
        let tp = self.relative(8)?.ok_or("Trait table pointer absent")?;
        let count = self.u32(12)? as usize;
        if count > 4096 {
            return Err("Trait table budget".into());
        }
        self.take(tp, count.checked_mul(28).ok_or("Trait table overflow")?)?;
        let mut tables = Vec::with_capacity(count);
        for i in 0..count {
            let at = tp + i * 28;
            let typ = self.u32(at + 12)?;
            let size = self.u32(at + 16)? as usize;
            let n = self.u32(at + 24)? as usize;
            if typ > u16::MAX as u32 || size == 0 {
                return Err("Trait table type/stride".into());
            }
            let start = self.relative(at + 20)?.ok_or("Trait table data absent")?;
            self.take(start, size.checked_mul(n).ok_or("Trait rows overflow")?)?;
            tables.push((start, typ as u16, size, n, self.relative(at + 8)?));
        }
        Ok(tables)
    }
    fn row(&self, at: usize, typ: u16, size: usize, count: usize) -> Result<(), String> {
        let tables = self.tables()?;
        let hits = tables
            .iter()
            .filter(|(start, t, s, n, _)| {
                *t == typ
                    && *s == size
                    && at >= *start
                    && (at - *start) % size == 0
                    && (at - *start) / size <= *n
                    && count <= n.saturating_sub((at - *start) / size)
            })
            .count();
        if hits != 1 {
            return Err("Trait pointer is not an unambiguous declared source row".into());
        }
        Ok(())
    }
    fn vector(&self, at: usize, typ: u16, stride: usize) -> Result<Vec<usize>, String> {
        let n = self.u32(at + 4)? as usize;
        if n == 0 {
            return Ok(Vec::new());
        }
        let start = self
            .relative(at)?
            .ok_or("Nonempty trait vector has null pointer")?;
        self.take(start, n.checked_mul(stride).ok_or("Trait vector overflow")?)?;
        self.row(start, typ, stride, n)?;
        Ok((0..n).map(|i| start + i * stride).collect())
    }
    fn root(&self, doc: &DataDocument) -> Result<usize, String> {
        let name=match doc.instances.as_slice(){
            [(_,external_cas_room::DataValue::Object{schema,schema_hash,..})]
                if schema=="AttractionPreference" && *schema_hash==1765584042 &&
                   doc.version==257 && doc.schemas.iter().any(|s|s.name==*schema&&s.hash==*schema_hash) &&
                   matches!(doc.instances[0].1.field("trait_type")?,Some(external_cas_room::DataValue::Signed64(22|23)))=>schema.as_str(),
            _=>"Trait",
        };
        let schemas = doc
            .schemas
            .iter()
            .filter(|s| s.name == name)
            .collect::<Vec<_>>();
        if schemas.len() != 1 || schemas[0].size != 192 {
            return Err("Original Trait schema differs".into());
        }
        for (name, offset, kind) in [
            ("cas_selected_icon", 56, 19),
            ("conflicting_traits", 84, 14),
            ("display_name", 92, 20),
            ("display_overrides", 100, 14),
            ("icon", 120, 19),
            ("trait_description", 168, 20),
            ("trait_type", 176, 8),
        ] {
            let fields = schemas[0]
                .columns
                .iter()
                .filter(|c| c.name == name)
                .collect::<Vec<_>>();
            if fields.len() != 1 || fields[0].offset != offset || fields[0].data_type != kind {
                return Err(format!("Trait schema column {name} differs"));
            }
        }
        let mut roots = Vec::new();
        for (start, typ, size, count, schema) in self.tables()? {
            if typ == 13 && size == 192 && count == 1 {
                let schema = schema.ok_or("Trait object schema absent")?;
                let location = self.relative(schema)?.ok_or("Trait schema name absent")?;
                if self.text(location)? == name {
                    roots.push(start);
                }
            }
        }
        if roots.len() != 1 {
            return Err("Original Trait root is absent or ambiguous".into());
        }
        Ok(roots[0])
    }
    fn icon(&self, at: usize) -> Result<V, String> {
        Ok(object([
            ("instance", V::String(self.u64(at)?.to_string())),
            ("type", V::Number(f64::from(self.u32(at + 8)?))),
            ("group", V::Number(f64::from(self.u32(at + 12)?))),
        ]))
    }
    fn enum_values(&self, at: usize, typ: u16) -> Result<Vec<u64>, String> {
        // Criteria are declared 8-byte schema objects containing a vector.
        self.row(at, 13, 8, 1)?;
        self.vector(at, typ, 8)?
            .into_iter()
            .map(|p| self.u64(p))
            .collect()
    }
    fn overrides(&self, at: usize, known: &BTreeSet<u64>) -> Result<Option<V>, String> {
        let rows = self.vector(at, 13, 40)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut out = Vec::new();
        for row in rows {
            let mut accepted = true;
            let mut criteria = Vec::new();
            for cell in self.vector(row + 24, 21, 8)? {
                let hash = self.u32(cell + 4)?;
                if !matches!(hash, 0x489c3762 | 0xfae167e6 | 0xeeea2036) {
                    accepted = false;
                    break;
                }
                let target = self
                    .relative(cell)?
                    .ok_or("Trait criterion target is null")?;
                let values = self.enum_values(target, if hash == 0xeeea2036 { 18 } else { 8 })?;
                if values.is_empty()
                    || (hash == 0xeeea2036 && values.iter().any(|id| !known.contains(id)))
                {
                    accepted = false;
                    break;
                }
                let name = if hash == 0x489c3762 {
                    "age"
                } else if hash == 0xfae167e6 {
                    "occult_type"
                } else {
                    "traits"
                };
                let values = values
                    .into_iter()
                    .map(|v| {
                        V::String(if hash == 0xeeea2036 {
                            v.to_string()
                        } else {
                            (v as i64).to_string()
                        })
                    })
                    .collect();
                criteria.push(object([(name, V::List(values))]));
            }
            if accepted {
                out.push(object([
                    ("match_all", V::List(criteria)),
                    ("title", loc(self.u32(row)?)),
                    ("description", loc(self.u32(row + 32)?)),
                    ("trait_origin_description", loc(self.u32(row + 36)?)),
                    ("icon", self.icon(row + 8)?),
                ]));
            }
        }
        Ok(Some(V::List(out)))
    }
}
/// Native43B2E0 list DTO. `computed_group_id` is the caller's qualified native
/// group lookup result, which need not equal the requested group criterion.
/// Source pins, complete registry discovery and caller selection stay external.
pub fn project_record(
    view: &TraitView<'_>,
    computed_group_id: u32,
    known_registry: &BTreeSet<u64>,
) -> Result<V, String> {
    let raw = Raw {
        bytes: view.original_bytes,
    };
    let root = raw.root(view.document)?;
    let V::Object(mut result) = object([
        ("title", loc(raw.u32(root + 92)?)),
        ("description", loc(raw.u32(root + 168)?)),
        ("id", V::String(view.id.to_string())),
        ("icon", raw.icon(root + 120)?),
        ("type", V::String(raw.i64(root + 176)?.to_string())),
        ("groupId", V::Number(f64::from(computed_group_id))),
        ("cas_selected_icon", raw.icon(root + 56)?),
    ]) else {
        unreachable!()
    };
    if let Some(overrides) = raw.overrides(root + 100, known_registry)? {
        result.insert("display_overrides".into(), overrides);
    }
    Ok(V::Object(result))
}
/// Native3324F0 checks each current trait's conflicting_traits for candidate;
/// candidate-to-current reverse lookup is not equivalent. Native424CF0 converts
/// matching current IDs to title LocKeys. Duplicate current rows remain.
/// None means native left the caller's output slot untouched, not an empty list.
/// The qualified native outgoing map adapter publishes that slot as explicit
/// GFx Undefined; callers may use `unwrap_or(HostValue::Undefined)`.
pub fn conflict_titles(
    candidate: u64,
    current_filtered: &[u64],
    registry: &BTreeMap<u64, TraitView<'_>>,
) -> Result<Option<V>, String> {
    let mut titles = Vec::new();
    for id in current_filtered {
        let view = registry
            .get(id)
            .ok_or_else(|| format!("Current filtered trait {id} source is absent"))?;
        let raw = Raw {
            bytes: view.original_bytes,
        };
        let root = raw.root(view.document)?;
        let conflicts = raw
            .vector(root + 84, 18, 8)?
            .into_iter()
            .map(|p| raw.u64(p))
            .collect::<Result<Vec<_>, _>>()?;
        if conflicts.contains(&candidate) {
            titles.push(loc(raw.u32(root + 92)?));
        }
    }
    Ok((!titles.is_empty()).then_some(V::List(titles)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn own_source(conflicts: &[u64], title: u32) -> (Vec<u8>, DataDocument) {
        use external_cas_room::{DataColumn, DataSchema};
        fn p32(raw: &mut [u8], at: usize, v: u32) {
            raw[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn rel(raw: &mut [u8], at: usize, target: usize) {
            p32(raw, at, (target as i32 - at as i32) as u32);
        }
        let mut raw = vec![0_u8; 1024];
        raw[..4].copy_from_slice(b"DATA");
        p32(&mut raw, 4, 0x101);
        rel(&mut raw, 8, 32);
        p32(&mut raw, 12, 2);
        rel(&mut raw, 40, 128);
        p32(&mut raw, 44, 13);
        p32(&mut raw, 48, 192);
        rel(&mut raw, 52, 256);
        p32(&mut raw, 56, 1);
        p32(&mut raw, 68, 0x80000000);
        p32(&mut raw, 72, 18);
        p32(&mut raw, 76, 8);
        rel(&mut raw, 80, 512);
        p32(&mut raw, 84, conflicts.len() as u32);
        rel(&mut raw, 128, 896);
        raw[896..902].copy_from_slice(b"Trait\0");
        rel(&mut raw, 256 + 84, 512);
        p32(&mut raw, 256 + 88, conflicts.len() as u32);
        p32(&mut raw, 256 + 92, title);
        for (i, id) in conflicts.iter().enumerate() {
            raw[512 + i * 8..520 + i * 8].copy_from_slice(&id.to_le_bytes());
        }
        let columns = [
            ("cas_selected_icon", 56, 19),
            ("conflicting_traits", 84, 14),
            ("display_name", 92, 20),
            ("display_overrides", 100, 14),
            ("icon", 120, 19),
            ("trait_description", 168, 20),
            ("trait_type", 176, 8),
        ]
        .into_iter()
        .map(|(name, offset, data_type)| DataColumn {
            name: name.into(),
            offset,
            data_type,
            flags: 0,
        })
        .collect();
        (
            raw,
            DataDocument {
                version: 0x101,
                schemas: vec![DataSchema {
                    name: "Trait".into(),
                    hash: 0,
                    size: 192,
                    columns,
                }],
                instances: vec![],
                issues: vec![],
            },
        )
    }
    #[test]
    fn conflicts_are_directional_current_titles_with_order_and_duplicates() {
        let (a, ad) = own_source(&[11], 101);
        let (b, bd) = own_source(&[], 202);
        let (c, cd) = own_source(&[7, 11, 11], 303);
        let registry = BTreeMap::from([
            (
                7,
                TraitView {
                    id: 7,
                    original_bytes: &a,
                    document: &ad,
                },
            ),
            (
                11,
                TraitView {
                    id: 11,
                    original_bytes: &b,
                    document: &bd,
                },
            ),
            (
                13,
                TraitView {
                    id: 13,
                    original_bytes: &c,
                    document: &cd,
                },
            ),
        ]);
        assert_eq!(
            conflict_titles(11, &[7, 13, 7], &registry).unwrap(),
            Some(V::List(vec![loc(101), loc(303), loc(101)]))
        );
        assert_eq!(
            conflict_titles(7, &[7, 13, 7], &registry).unwrap(),
            Some(V::List(vec![loc(303)]))
        );
        assert_eq!(conflict_titles(99, &[7, 13, 7], &registry).unwrap(), None);
        assert!(conflict_titles(11, &[99], &registry).is_err());
    }
    #[test]
    fn record_preserves_full_id_group_and_source_absent_overrides() {
        let (raw, doc) = own_source(&[], 101);
        let view = TraitView {
            id: u64::MAX,
            original_bytes: &raw,
            document: &doc,
        };
        let V::Object(packet) = project_record(&view, u32::MAX, &BTreeSet::new()).unwrap() else {
            panic!()
        };
        assert_eq!(packet.get("id"), Some(&V::String(u64::MAX.to_string())));
        assert_eq!(packet.get("groupId"), Some(&V::Number(f64::from(u32::MAX))));
        assert_eq!(packet.get("title"), Some(&loc(101)));
        assert!(!packet.contains_key("display_overrides"));
        for end in [0, 4, 24, 31, 90, 128, 255, 447, 511] {
            assert!(
                project_record(
                    &TraitView {
                        id: 7,
                        original_bytes: &raw[..end],
                        document: &doc
                    },
                    0,
                    &BTreeSet::new()
                )
                .is_err()
            );
        }
        let mut wrong = doc.clone();
        wrong.schemas[0].columns[0].offset += 1;
        assert!(
            project_record(
                &TraitView {
                    id: 7,
                    original_bytes: &raw,
                    document: &wrong
                },
                0,
                &BTreeSet::new()
            )
            .is_err()
        );
    }
    #[test]
    #[ignore = "Requires an explicit private native-instruction qualification manifest"]
    fn actual_pinned_record_packets_match_original_native_reference() {
        use sha2::{Digest, Sha256};
        fn json(value: V) -> serde_json::Value {
            match value {
                V::Undefined | V::Null => serde_json::Value::Null,
                V::Bool(v) => v.into(),
                V::Number(v) => v.into(),
                V::String(v) => v.into(),
                V::List(v) => serde_json::Value::Array(v.into_iter().map(json).collect()),
                V::Object(v) => {
                    serde_json::Value::Object(v.into_iter().map(|(k, v)| (k, json(v))).collect())
                }
                V::Avm2Handle(_) => panic!("Static source DTO retained a VM handle"),
            }
        }
        fn numbers(value: serde_json::Value) -> serde_json::Value {
            match value {
                serde_json::Value::Number(n) => {
                    serde_json::Value::from(n.as_f64().expect("Reference number outside f64"))
                }
                serde_json::Value::Array(a) => {
                    serde_json::Value::Array(a.into_iter().map(numbers).collect())
                }
                serde_json::Value::Object(o) => {
                    serde_json::Value::Object(o.into_iter().map(|(k, v)| (k, numbers(v))).collect())
                }
                v => v,
            }
        }
        let path = std::env::var_os("EXTERNAL_CAS_TRAIT_RECORD_QUALIFICATION")
            .expect("Explicit private manifest path required");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(manifest["schema"], 1);
        let entries = manifest["entries"].as_array().unwrap();
        assert!(!entries.is_empty());
        for entry in entries {
            let raw = std::fs::read(entry["raw_file"].as_str().unwrap()).unwrap();
            assert_eq!(
                format!("{:x}", Sha256::digest(&raw)),
                entry["payload_sha256"].as_str().unwrap()
            );
            let doc =
                external_cas_room::parse_simdata(&raw, &std::sync::atomic::AtomicBool::new(false))
                    .unwrap();
            let id = entry["id"].as_u64().unwrap();
            let group = u32::try_from(entry["group"].as_u64().unwrap()).unwrap();
            let known = entry["known_registry"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_u64().unwrap())
                .collect();
            let value = project_record(
                &TraitView {
                    id,
                    original_bytes: &raw,
                    document: &doc,
                },
                group,
                &known,
            )
            .unwrap();
            assert_eq!(
                json(value),
                numbers(entry["expected"].clone()),
                "Original native packet differs for source {id}"
            );
        }
    }
    fn own_pool() -> V {
        fn record(id: u64) -> V {
            object([
                ("id", V::String(id.to_string())),
                ("type", V::String("0".into())),
                ("equipped", V::Bool(false)),
                ("conflictTraits", V::Undefined),
            ])
        }
        object([
            ("simId", V::String(u64::MAX.to_string())),
            (
                "groups",
                V::Object(BTreeMap::from([
                    ("0".into(), V::List(vec![record(7)])),
                    ("4294967295".into(), V::List(vec![record(11)])),
                ])),
            ),
        ])
    }
    #[test]
    fn group_routing_preserves_raw_signed_bits_and_refuses_foreign_or_missing_selectors() {
        let pool = own_pool();
        validate_pool(&pool, Some(u64::MAX)).unwrap();
        let query = |id: f64| {
            object([
                ("groupId", V::Number(id)),
                ("simId", V::String(u64::MAX.to_string())),
            ])
        };
        assert_ne!(
            reply_pool(&pool, u64::MAX, Some(&query(0.))).unwrap(),
            reply_pool(&pool, u64::MAX, Some(&query(-1.))).unwrap()
        );
        assert_eq!(
            reply_pool(&pool, u64::MAX, Some(&query(-1.))).unwrap(),
            reply_pool(&pool, u64::MAX, Some(&query(u32::MAX as f64))).unwrap()
        );
        assert!(reply_pool(&pool, u64::MAX, Some(&query(1.))).is_err());
        for bad in [
            f64::NAN,
            f64::INFINITY,
            0.5,
            i32::MIN as f64 - 1.,
            u32::MAX as f64 + 1.,
        ] {
            assert!(reply_pool(&pool, u64::MAX, Some(&query(bad))).is_err());
        }
        assert!(reply_pool(&pool, u64::MAX, None).is_err());
        assert!(reply_pool(&pool, 7, Some(&query(0.))).is_err());
        assert!(validate_pool(&pool, Some(7)).is_err());
        assert!(validate_pool(&pool, None).is_err());
        assert!(
            reply_pool(
                &pool,
                u64::MAX,
                Some(&object([
                    ("groupId", V::Number(0.)),
                    ("simId", V::String("7".into()))
                ]))
            )
            .is_err()
        );
    }
    #[test]
    fn current_type_merge_preserves_order_duplicates_and_qualified_absence() {
        let index = TraitTypeIndex {
            observed: BTreeMap::from([(7, 0), (11, 6), (u64::MAX, -1)]),
            complete: true,
            ..Default::default()
        };
        assert_eq!(
            current_ids_of_type(&[7, 99, 11, 7, u64::MAX], 0, &index).unwrap(),
            [7, 7]
        );
        assert_eq!(
            current_ids_of_type(&[u64::MAX, 7], -1, &index).unwrap(),
            [u64::MAX]
        );
        let mut partial = index.clone();
        partial.complete = false;
        assert!(current_ids_of_type(&[99], 0, &partial).is_err());
        partial
            .unsupported_present
            .insert(11, "unknownschema".into());
        assert!(current_ids_of_type(&[11], 0, &partial).is_err());
    }
}
