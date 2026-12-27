// SPDX-License-Identifier: GPL-3.0-or-later
//! Source tag enum registry. Native loader order and raw SimData remain retained.
use crate::{
    HostValue as V, hashes,
    static_data::{self, StaticDataKind, TropesResource},
};
use external_cas_assets::PackageIndex;
use external_cas_room::{DataDocument, DataValue as D};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};
pub const FOR_HASH_BRIDGE: &str = "ExternalCAS.GetTagForHash";
pub const HASH_NAME_BRIDGE: &str = "ExternalCAS.GetTagHashName";
#[derive(Debug, Clone)]
pub struct TagDefinition {
    pub name: String,
    pub value: u32,
    pub name_hash: u32,
}
pub struct TagDefinitionsSnapshot {
    pub resource: TropesResource,
    pub rows: Vec<TagDefinition>,
    by_hash: BTreeMap<u32, u32>,
    by_value: BTreeMap<u32, u32>,
}
fn u32at(raw: &[u8], at: usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(
        raw.get(at..at.checked_add(4).ok_or("Tag byte overflow")?)
            .ok_or("Truncated tag bytes")?
            .try_into()
            .unwrap(),
    ))
}
fn relative(raw: &[u8], at: usize) -> Result<usize, String> {
    let delta = u32at(raw, at)? as i32;
    if delta == i32::MIN {
        return Err("Source tag string pointer is null".into());
    }
    usize::try_from(at as i64 + i64::from(delta))
        .map_err(|_| "Source tag pointer precedes data".into())
}
fn string_regions(raw: &[u8]) -> Result<Vec<std::ops::Range<usize>>, String> {
    let tp = relative(raw, 8)?;
    let count = u32at(raw, 12)? as usize;
    let mut regions = Vec::new();
    for i in 0..count {
        let p = tp + i * 28;
        if u32at(raw, p + 12)? == 1 && u32at(raw, p + 16)? == 1 {
            let start = relative(raw, p + 20)?;
            let end = start
                .checked_add(u32at(raw, p + 24)? as usize)
                .ok_or("Source tag string extent overflow")?;
            if end > raw.len() {
                return Err("Source tag char table exceeds data".into());
            }
            regions.push(start..end)
        }
    }
    Ok(regions)
}
fn checked_schema(
    document: &DataDocument,
    row: &D,
    columns: &[(&str, u16, usize)],
    size: usize,
) -> Result<(), String> {
    let D::Object { schema, .. } = row else {
        return Err("Source tag row is not an object".into());
    };
    let mut found = document.schemas.iter().filter(|s| &s.name == schema);
    let s = found.next().ok_or("Source tag schema absent")?;
    if found.next().is_some() || s.size != size {
        return Err("Source tag schema is ambiguous or wrong size".into());
    }
    for (name, typ, offset) in columns {
        let mut fields = s.columns.iter().filter(|c| c.name == *name);
        let c = fields.next().ok_or("Source tag schema column absent")?;
        if fields.next().is_some() || c.data_type != *typ || c.offset != *offset {
            return Err(format!("Source tag schema column {name} differs"));
        }
    }
    Ok(())
}
impl TagDefinitionsSnapshot {
    pub fn load(provider: &Path, cancel: &AtomicBool) -> Result<Self, String> {
        let index = PackageIndex::open_cancellable(provider, cancel).map_err(|e| e.to_string())?;
        Self::from_resource(static_data::read(
            &index,
            StaticDataKind::TagDefinitions.resource_key(),
            cancel,
        )?)
    }
    fn from_resource(resource: TropesResource) -> Result<Self, String> {
        let document = &resource.document;
        let mut roots = document
            .instances
            .iter()
            .filter_map(|(_, v)| v.field("EnumNameValuePairs").ok().flatten().map(|_| v));
        let root = roots.next().ok_or("Source enum registry root absent")?;
        if roots.next().is_some() {
            return Err("Source enum registry root ambiguous".into());
        }
        checked_schema(
            document,
            root,
            &[("_elements", 14, 0), ("EnumNameValuePairs", 14, 8)],
            16,
        )?;
        let D::Vector(values) = root
            .field("EnumNameValuePairs")?
            .ok_or("Source enum pairs absent")?
        else {
            return Err("Source enum pairs are not a vector".into());
        };
        let regions = string_regions(&resource.original_bytes)?;
        let mut rows = Vec::new();
        let mut by_hash = BTreeMap::new();
        let mut by_value = BTreeMap::new();
        for row in values {
            checked_schema(document, row, &[("Name", 11, 0), ("Value", 8, 8)], 16)?;
            let D::Opaque {
                data_type: 11,
                source_offset,
                bytes,
            } = row.field("Name")?.ok_or("Source tag name absent")?
            else {
                return Err("Source tag name is not retained CString".into());
            };
            if bytes.len() != 4
                || resource
                    .original_bytes
                    .get(*source_offset..source_offset + 4)
                    != Some(bytes.as_slice())
            {
                return Err("Source tag name cell changed".into());
            }
            let target = relative(&resource.original_bytes, *source_offset)?;
            let mut matching = regions.iter().filter(|r| r.contains(&target));
            let region = matching
                .next()
                .ok_or("Source tag name is outside declared char table")?;
            if matching.next().is_some() {
                return Err("Source tag string tables overlap".into());
            }
            let tail =
                &resource.original_bytes[target..region.end.min(target.saturating_add(1025))];
            let end = tail
                .iter()
                .position(|b| *b == 0)
                .ok_or("Source tag name exceeds string budget")?;
            let name = std::str::from_utf8(&tail[..end])
                .map_err(|_| "Source tag name is not UTF8")?
                .to_owned();
            let D::Signed64(value) = row.field("Value")?.ok_or("Source tag value absent")? else {
                return Err("Source tag value is not Int64".into());
            };
            let value = u32::try_from(*value)
                .map_err(|_| "Source tag value exceeds qualified UInt32 domain")?;
            let name_hash = hashes::generate_hash32(&name);
            // Original native enum loader assigns both maps in source row order.
            // Keep all aliases/rows; the last assignment wins for each map key.
            by_hash.insert(name_hash, value);
            by_value.insert(value, name_hash);
            rows.push(TagDefinition {
                name,
                value,
                name_hash,
            });
        }
        Ok(Self {
            resource,
            rows,
            by_hash,
            by_value,
        })
    }
    pub fn tag_for_hash(&self, hash: u32) -> u32 {
        if hash == 0 {
            0
        } else {
            self.by_hash.get(&hash).copied().unwrap_or(0)
        }
    }
    pub fn tag_hash_name(&self, tag: u32) -> u32 {
        self.by_value.get(&tag).copied().unwrap_or(0)
    }
    pub fn reply(&self, bridge: &str, args: &[V]) -> Result<V, String> {
        let [value] = args else {
            return Err("Source tag native Function expects one argument".into());
        };
        let integer = |v: &V| match v {
            V::Number(v)
                if v.is_finite() && v.fract() == 0. && *v >= 0. && *v <= u32::MAX as f64 =>
            {
                Ok(*v as u32)
            }
            _ => Err("Source tag lookup requires UInt32".to_owned()),
        };
        let value = match bridge {
            FOR_HASH_BRIDGE => {
                let hash = match value {
                    V::String(s) => hashes::generate_hash32(s),
                    _ => integer(value)?,
                };
                self.tag_for_hash(hash)
            }
            HASH_NAME_BRIDGE => self.tag_hash_name(integer(value)?),
            _ => return Err("Unknown original tag Function bridge".into()),
        };
        Ok(V::Number(f64::from(value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_fidelity::installed::SourcePin;
    use external_cas_room::{DataColumn, DataSchema};
    fn fixture() -> TropesResource {
        let mut raw = vec![0u8; 576];
        raw[8..12].copy_from_slice(&24i32.to_le_bytes());
        raw[12..16].copy_from_slice(&1u32.to_le_bytes());
        raw[44..48].copy_from_slice(&1u32.to_le_bytes());
        raw[48..52].copy_from_slice(&1u32.to_le_bytes());
        raw[52..56].copy_from_slice(&460i32.to_le_bytes());
        raw[56..60].copy_from_slice(&64u32.to_le_bytes());
        let mut at = 512;
        let mut entries = Vec::new();
        for (i, name) in ["First", "Alias"].iter().enumerate() {
            let source_offset = 128 + i * 16;
            let bytes = ((at - source_offset) as i32).to_le_bytes();
            raw[source_offset..source_offset + 4].copy_from_slice(&bytes);
            raw[at..at + name.len()].copy_from_slice(name.as_bytes());
            at += name.len() + 1;
            entries.push(D::Object {
                schema: "OwnPair".into(),
                schema_hash: 0,
                fields: vec![
                    (
                        "Name".into(),
                        D::Opaque {
                            data_type: 11,
                            source_offset,
                            bytes: bytes.to_vec(),
                        },
                    ),
                    ("Value".into(), D::Signed64(65)),
                ],
            });
        }
        let column = |name: &str, data_type, offset| DataColumn {
            name: name.into(),
            data_type,
            flags: 0,
            offset,
        };
        TropesResource {
            pin: SourcePin {
                provider_path: "own source fixture".into(),
                key: StaticDataKind::TagDefinitions.resource_key(),
                ordinal: 0,
                index_sha256: "a".repeat(64),
                payload_sha256: "b".repeat(64),
            },
            original_bytes: raw,
            document: DataDocument {
                version: 257,
                schemas: vec![
                    DataSchema {
                        name: "OwnEnum".into(),
                        hash: 0,
                        size: 16,
                        columns: vec![
                            column("_elements", 14, 0),
                            column("EnumNameValuePairs", 14, 8),
                        ],
                    },
                    DataSchema {
                        name: "OwnPair".into(),
                        hash: 0,
                        size: 16,
                        columns: vec![column("Name", 11, 0), column("Value", 8, 8)],
                    },
                ],
                instances: vec![(
                    "own".into(),
                    D::Object {
                        schema: "OwnEnum".into(),
                        schema_hash: 0,
                        fields: vec![
                            ("_elements".into(), D::Vector(vec![D::Signed64(65)])),
                            ("EnumNameValuePairs".into(), D::Vector(entries)),
                        ],
                    },
                )],
                issues: vec![],
            },
        }
    }
    #[test]
    fn aliases_keep_source_rows_last_reverse_assignment_and_native_misses() {
        let s = TagDefinitionsSnapshot::from_resource(fixture()).unwrap();
        assert_eq!(s.rows.len(), 2);
        assert_eq!(s.tag_for_hash(hashes::generate_hash32("FIRST")), 65);
        assert_eq!(s.tag_for_hash(hashes::generate_hash32("Alias")), 65);
        assert_eq!(s.tag_hash_name(65), hashes::generate_hash32("Alias"));
        assert_eq!(s.tag_for_hash(0), 0);
        assert_eq!(s.tag_for_hash(1), 0);
        assert_eq!(s.tag_hash_name(u32::MAX), 0);
        assert_eq!(
            s.reply(FOR_HASH_BRIDGE, &[V::String("First".into())])
                .unwrap(),
            V::Number(65.)
        );
        assert!(s.reply(FOR_HASH_BRIDGE, &[V::Null]).is_err());
        assert!(s.reply(HASH_NAME_BRIDGE, &[V::Number(-1.)]).is_err());
    }
    #[test]
    fn truncated_char_tables_wrong_schemas_and_dangling_names_are_refused() {
        for len in 0..576 {
            let mut r = fixture();
            r.original_bytes.truncate(len);
            assert!(
                TagDefinitionsSnapshot::from_resource(r).is_err(),
                "prefix {len}"
            );
        }
        let mut r = fixture();
        r.document.schemas[1].columns[0].data_type = 12;
        assert!(TagDefinitionsSnapshot::from_resource(r).is_err());
        let mut r = fixture();
        let delta = (128i32 - 128).to_le_bytes();
        r.original_bytes[128..132].copy_from_slice(&delta);
        let D::Object { fields, .. } = &mut r.document.instances[0].1 else {
            unreachable!()
        };
        let D::Vector(rows) = &mut fields[1].1 else {
            unreachable!()
        };
        let D::Object { fields, .. } = &mut rows[0] else {
            unreachable!()
        };
        let D::Opaque { bytes, .. } = &mut fields[0].1 else {
            unreachable!()
        };
        *bytes = delta.to_vec();
        assert!(TagDefinitionsSnapshot::from_resource(r).is_err());
    }
}
