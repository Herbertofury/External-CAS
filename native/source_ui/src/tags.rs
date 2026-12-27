// SPDX-License-Identifier: GPL-3.0-or-later
//! Parameter-sensitive source CAS filter tags. Raw SimData and pins remain
//! retained; localization comes from the caller's actual selected StringBank.
use crate::{
    HostValue as V,
    static_data::{self, StaticDataKind, TropesResource},
};
use external_cas_assets::PackageIndex;
use external_cas_fidelity::localization::StringBank;
use external_cas_room::{DataDocument, DataValue as D};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

pub struct TagSnapshot {
    pub resource: TropesResource,
    pub kind: StaticDataKind,
    entries: BTreeMap<i32, u32>,
}
fn field<'a>(v: &'a D, name: &str) -> Result<&'a D, String> {
    v.field(name)?
        .ok_or_else(|| format!("Source tag field {name} absent"))
}
fn signed(v: &D) -> Result<i64, String> {
    match v {
        D::Signed64(n) => Ok(*n),
        _ => Err("Source tag enum type differs".into()),
    }
}
fn vector(v: &D) -> Result<&[D], String> {
    match v {
        D::Vector(v) => Ok(v),
        _ => Err("Source tag map vector type differs".into()),
    }
}
fn root<'a>(document: &'a DataDocument, expected: &str) -> Result<&'a D, String> {
    let mut rows = document.instances.iter().filter_map(|(_, v)| match v {
        D::Object { schema, .. } if schema == expected => Some(v),
        _ => None,
    });
    let row = rows
        .next()
        .ok_or_else(|| format!("Source {expected} schema absent"))?;
    if rows.next().is_some() {
        return Err(format!("Source {expected} schema ambiguous"));
    }
    Ok(row)
}
impl TagSnapshot {
    pub fn load(
        kind: StaticDataKind,
        provider: &Path,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let index = PackageIndex::open(provider).map_err(|e| e.to_string())?;
        let resource = static_data::read(&index, kind.resource_key(), cancel)?;
        Self::from_resource(kind, resource)
    }
    fn from_resource(kind: StaticDataKind, resource: TropesResource) -> Result<Self, String> {
        let (schema, list, selector) = match kind {
            StaticDataKind::GenderTags => ("TagGenderMapping", "Genders", "Gender"),
            StaticDataKind::OutfitTags => ("TagOutfitTypeMapping", "OutfitTypes", "OutfitType"),
            _ => return Err("Source tag mapping kind differs".into()),
        };
        let mut entries = BTreeMap::new();
        for row in vector(field(root(&resource.document, schema)?, list)?)? {
            let key = i32::try_from(signed(field(row, selector)?)?)
                .map_err(|_| "Source tag selector exceeds qualified i32 domain")?;
            let tag = u32::try_from(signed(field(row, "Tag")?)?)
                .map_err(|_| "Source tag exceeds qualified UInt32 domain")?;
            if entries.insert(key, tag).is_some() {
                return Err("Source tag selector is ambiguous".into());
            }
        }
        Ok(Self {
            resource,
            kind,
            entries,
        })
    }
    pub fn tag(&self, selector: i32) -> Result<u32, String> {
        match self.entries.get(&selector) {
            Some(tag) => Ok(*tag),
            // Original GetOutfitAppropriateTag lookup returns zero on a miss.
            None if self.kind == StaticDataKind::OutfitTags => Ok(0),
            None => Err("Source gender tag selector absent".into()),
        }
    }
    pub fn entries(&self) -> &BTreeMap<i32, u32> {
        &self.entries
    }
}
pub struct TagMetadataSnapshot {
    pub resource: TropesResource,
    names: BTreeMap<u32, u32>,
}
impl TagMetadataSnapshot {
    pub fn load(provider: &Path, cancel: &AtomicBool) -> Result<Self, String> {
        let index = PackageIndex::open(provider).map_err(|e| e.to_string())?;
        let resource =
            static_data::read(&index, StaticDataKind::TagMetadata.resource_key(), cancel)?;
        Self::from_resource(resource)
    }
    fn from_resource(resource: TropesResource) -> Result<Self, String> {
        let mut names = BTreeMap::new();
        for row in vector(field(
            root(&resource.document, "Client_TagsMetadata")?,
            "tags_to_metadata_map",
        )?)? {
            let key = u32::try_from(signed(field(row, "key_tag")?)?)
                .map_err(|_| "Source tag metadata key exceeds qualified UInt32 domain")?;
            let D::Unsigned32(hash) =
                field(field(row, "value_metadatatuple")?, "TagLocalizedName")?
            else {
                return Err("Source tag localized name is not UInt32".into());
            };
            if names.insert(key, *hash).is_some() {
                return Err("Source tag metadata key is ambiguous".into());
            }
        }
        Ok(Self { resource, names })
    }
    pub fn name_hash(&self, tag: u32) -> Result<u32, String> {
        self.names
            .get(&tag)
            .copied()
            .ok_or_else(|| "Source tag metadata entry absent".into())
    }
}
pub fn gender_reply(
    genders: &TagSnapshot,
    metadata: &TagMetadataSnapshot,
    strings: &StringBank,
    payload: Option<&V>,
) -> Result<V, String> {
    if genders.kind != StaticDataKind::GenderTags {
        return Err("Source gender mapping kind differs".into());
    }
    let tag = genders.tag(selector(payload)?)?;
    let name = strings
        .resolve_literal(metadata.name_hash(tag)?, 0, 0)?
        .to_owned();
    Ok(V::Object(BTreeMap::from([
        ("tagName".into(), V::String(name)),
        ("tagValue".into(), V::Number(f64::from(tag))),
    ])))
}
pub fn outfit_reply(outfits: &TagSnapshot, payload: Option<&V>) -> Result<V, String> {
    if outfits.kind != StaticDataKind::OutfitTags {
        return Err("Source outfit mapping kind differs".into());
    }
    Ok(V::Number(f64::from(outfits.tag(selector(payload)?)?)))
}
fn selector(payload: Option<&V>) -> Result<i32, String> {
    match payload {
        Some(V::Number(v))
            if v.is_finite()
                && v.fract() == 0.
                && *v >= f64::from(i32::MIN)
                && *v <= f64::from(i32::MAX) =>
        {
            Ok(*v as i32)
        }
        _ => Err("Source tag selector must be an observed integral Number in i32 domain".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_fidelity::installed::SourcePin;
    fn object(schema: &str, fields: Vec<(&str, D)>) -> D {
        D::Object {
            schema: schema.into(),
            schema_hash: 0,
            fields: fields.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        }
    }
    fn resource(schema: &str, field_name: &str, rows: Vec<D>) -> TropesResource {
        TropesResource {
            pin: SourcePin {
                provider_path: "own fixture".into(),
                key: StaticDataKind::GenderTags.resource_key(),
                ordinal: 0,
                index_sha256: "a".repeat(64),
                payload_sha256: "b".repeat(64),
            },
            original_bytes: Vec::new(),
            document: DataDocument {
                version: 257,
                schemas: Vec::new(),
                instances: vec![(
                    "own fixture".into(),
                    object(schema, vec![(field_name, D::Vector(rows))]),
                )],
                issues: Vec::new(),
            },
        }
    }
    #[test]
    fn maps_keep_source_zero_and_reject_ambiguity_and_unobserved_selector() {
        let row = || {
            object(
                "own",
                vec![("OutfitType", D::Signed64(17)), ("Tag", D::Signed64(0))],
            )
        };
        let snapshot = TagSnapshot::from_resource(
            StaticDataKind::OutfitTags,
            resource("TagOutfitTypeMapping", "OutfitTypes", vec![row()]),
        )
        .unwrap();
        assert_eq!(snapshot.tag(17).unwrap(), 0);
        assert_eq!(snapshot.tag(99).unwrap(), 0);
        assert_eq!(
            outfit_reply(&snapshot, Some(&V::Number(17.))).unwrap(),
            V::Number(0.)
        );
        assert!(outfit_reply(&snapshot, None).is_err());
        assert!(outfit_reply(&snapshot, Some(&V::Number(17.5))).is_err());
        assert!(outfit_reply(&snapshot, Some(&V::Number(f64::NAN))).is_err());
        assert!(
            TagSnapshot::from_resource(
                StaticDataKind::OutfitTags,
                resource("TagOutfitTypeMapping", "OutfitTypes", vec![row(), row()])
            )
            .is_err()
        );
        assert_eq!(StaticDataKind::ALL.len(), 7);
    }
    #[test]
    fn missing_gender_or_metadata_is_not_an_invented_label() {
        let snapshot = TagSnapshot::from_resource(
            StaticDataKind::GenderTags,
            resource(
                "TagGenderMapping",
                "Genders",
                vec![object(
                    "own",
                    vec![("Gender", D::Signed64(0x1000)), ("Tag", D::Signed64(73))],
                )],
            ),
        )
        .unwrap();
        assert_eq!(snapshot.tag(0x1000).unwrap(), 73);
        assert!(snapshot.tag(0x2000).is_err());
        let metadata = TagMetadataSnapshot::from_resource(resource(
            "Client_TagsMetadata",
            "tags_to_metadata_map",
            vec![object(
                "own",
                vec![
                    ("key_tag", D::Signed64(73)),
                    (
                        "value_metadatatuple",
                        object("own", vec![("TagLocalizedName", D::Unsigned32(0x76543210))]),
                    ),
                ],
            )],
        ))
        .unwrap();
        assert_eq!(metadata.name_hash(73).unwrap(), 0x76543210);
        assert!(metadata.name_hash(74).is_err());
        let strings = StringBank::from_tables(Vec::new());
        assert!(
            gender_reply(
                &snapshot,
                &metadata,
                &strings,
                Some(&V::Number(0x1000 as f64))
            )
            .is_err()
        );
    }
}
