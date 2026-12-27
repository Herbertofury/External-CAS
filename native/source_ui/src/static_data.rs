// SPDX-License-Identifier: GPL-3.0-or-later
//! Exact static GetTropesTuning source projection. Explicit providers only;
//! unknown source fields/bytes remain retained and no game session is contacted.
use crate::HostValue as V;
use external_cas_assets::{PackageIndex, ReadLimits, ResourceKey};
use external_cas_fidelity::installed::SourcePin;
use external_cas_room::{DataDocument, DataValue as D, parse_simdata};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StaticDataKind {
    GenderStrings,
    Ages,
    GenderTags,
    OutfitTags,
    TagMetadata,
    TagDefinitions,
    TagCategories,
}
impl StaticDataKind {
    /// Every qualified static source selector. Provider priority remains the
    /// caller's configured-scope responsibility, separately for every key.
    pub const ALL: [Self; 7] = [
        Self::GenderStrings,
        Self::Ages,
        Self::GenderTags,
        Self::OutfitTags,
        Self::TagMetadata,
        Self::TagDefinitions,
        Self::TagCategories,
    ];
    pub fn resource_key(self) -> ResourceKey {
        match self {
            Self::GenderStrings => ResourceKey::new(0x545ac67a, 0x006ca304, 0x32b2cba3df34caaa),
            Self::Ages => ResourceKey::new(0x545ac67a, 0x006ca304, 0x5d0152209188c58b),
            Self::GenderTags => ResourceKey::new(0x545ac67a, 0x00057d11, 0x4947f4ad3d25ddea),
            Self::OutfitTags => ResourceKey::new(0x545ac67a, 0x00057d11, 0x407fff3cea103f48),
            Self::TagMetadata => ResourceKey::new(0x545ac67a, 0x00b98960, 0xdf407af75180173f),
            Self::TagDefinitions => ResourceKey::new(0x545ac67a, 0x006ca304, 0xdde418aff7a9d9ad),
            Self::TagCategories => crate::tag_categories::CATEGORY_ENUM_KEY,
        }
    }
    pub fn service_name(self) -> &'static str {
        match self {
            Self::GenderStrings => "GetGenderStrings",
            Self::Ages => "GetAgesData",
            Self::GenderTags | Self::TagMetadata => "GetGenderApproriateTagData",
            Self::OutfitTags => "GetOutfitAppropriateTag",
            Self::TagDefinitions => "ExternalCAS.TagDefinitions",
            Self::TagCategories => "ExternalCAS.TagCategories",
        }
    }
}
pub struct TropesResource {
    pub pin: SourcePin,
    pub original_bytes: Vec<u8>,
    pub document: DataDocument,
}
pub struct TropesSnapshot {
    pub payload: V,
    pub resources: Vec<TropesResource>,
}
fn required<'a>(d: &'a D, n: &str) -> Result<&'a D, String> {
    d.field(n)?
        .ok_or_else(|| format!("source trope field {n} absent"))
}
fn vec(d: &D) -> Result<&[D], String> {
    if let D::Vector(v) = d {
        Ok(v)
    } else {
        Err("source trope vector type differs".into())
    }
}
fn u32v(d: &D) -> Result<u32, String> {
    if let D::Unsigned32(v) = d {
        Ok(*v)
    } else {
        Err("source trope UInt32 differs".into())
    }
}
fn id(d: &D) -> Result<u64, String> {
    if let D::Unsigned64(v) = d {
        Ok(*v)
    } else {
        Err("source trope tuning ID type differs".into())
    }
}
fn root(resource: &TropesResource) -> Result<&D, String> {
    if resource.document.instances.len() != 1 {
        return Err("ambiguous source trope instance".into());
    }
    Ok(&resource.document.instances[0].1)
}
fn object(fields: impl IntoIterator<Item = (&'static str, V)>) -> V {
    V::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
pub(crate) fn read(
    index: &PackageIndex,
    key: ResourceKey,
    cancel: &AtomicBool,
) -> Result<TropesResource, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("trope metadata loading cancelled".into());
    }
    let entries = index
        .matching(key)
        .filter(|e| !e.deleted())
        .collect::<Vec<_>>();
    if entries.len() != 1 {
        return Err("source trope key has ambiguous ordinals".into());
    }
    let e = entries[0];
    let raw = index
        .read_resource(
            e,
            ReadLimits {
                max_resource_bytes: 16 * 1024 * 1024,
            },
        )
        .map_err(|e| e.to_string())?;
    let pin = SourcePin {
        provider_path: index.path.clone(),
        key,
        ordinal: e.ordinal,
        index_sha256: index
            .index_sha256
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        payload_sha256: format!("{:x}", Sha256::digest(&raw)),
    };
    let document = parse_simdata(&raw, cancel)?;
    Ok(TropesResource {
        pin,
        original_bytes: raw,
        document,
    })
}
impl TropesSnapshot {
    pub fn load(
        global_provider: &Path,
        item_providers: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let index = PackageIndex::open(global_provider).map_err(|e| e.to_string())?;
        let global = read(
            &index,
            ResourceKey::new(0x545ac67a, 0x006ca304, 0x4846c741c3a04482),
            cancel,
        )?;
        let global_data = root(&global)?;
        if !matches!(global_data,D::Object{schema,..}if schema=="relationships.global_relationship_tuning.TropeGlobalTuning")
        {
            return Err("unexpected static trope global schema".into());
        }
        let mut ids = Vec::new();
        for name in ["TROPES", "ROMANCE_TROPES"] {
            for value in vec(required(global_data, name)?)? {
                ids.push(id(value)?);
            }
        }
        let indices = item_providers
            .iter()
            .map(PackageIndex::open)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let mut items = BTreeMap::new();
        for wanted in ids {
            if items.contains_key(&wanted) {
                continue;
            }
            let mut candidates = Vec::new();
            for index in &indices {
                for entry in index.entries.iter().filter(|e| {
                    e.key.type_id == 0x545ac67a && e.key.instance_id == wanted && !e.deleted()
                }) {
                    candidates.push((index, entry.key));
                }
            }
            if candidates.len() != 1 {
                return Err(format!(
                    "source trope {wanted} has {} explicit-provider candidates",
                    candidates.len()
                ));
            }
            let (index, key) = candidates[0];
            items.insert(wanted, read(index, key, cancel)?);
        }
        let item_list = |name: &str, kind: u32| -> Result<V, String> {
            Ok(V::List(
                vec(required(global_data, name)?)?
                    .iter()
                    .map(|value| {
                        let id = id(value)?;
                        let resource = items.get(&id).ok_or("source trope reference missing")?;
                        let item = root(resource)?;
                        if resource.pin.key.group_id != 0x004dfb84
                            || !matches!(item,D::Object{schema,..}if schema=="RelationshipBit")
                        {
                            return Err("unexpected source trope item group/schema".into());
                        }
                        Ok(object([
                            (
                                "directionality",
                                V::Number(u32v(required(item, "directionality")?)? as f64),
                            ),
                            (
                                "display_name",
                                object([(
                                    "hash",
                                    V::Number(u32v(required(item, "display_name")?)? as f64),
                                )]),
                            ),
                            ("trope_id", V::String(id.to_string())),
                            ("trope_type", V::Number(kind as f64)),
                        ]))
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            ))
        };
        let relationships = |name: &str| -> Result<V, String> {
            Ok(V::List(
                vec(required(global_data, name)?)?
                    .iter()
                    .map(|value| {
                        Ok(object([
                            (
                                "key",
                                V::Number(u32v(required(value, "RelationshipType")?)? as f64),
                            ),
                            (
                                "available_tropes",
                                V::List(
                                    vec(required(value, "AvailableTropes")?)?
                                        .iter()
                                        .map(|v| Ok(V::String(id(v)?.to_string())))
                                        .collect::<Result<Vec<_>, String>>()?,
                                ),
                            ),
                        ]))
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            ))
        };
        let bits = V::List(
            vec(required(global_data, "RELATIONSHIP_TYPE_TO_BIT")?)?
                .iter()
                .map(|v| {
                    Ok(object([
                        (
                            "key",
                            V::Number(u32v(required(v, "RelationshipType")?)? as f64),
                        ),
                        (
                            "relationship_bit",
                            V::String(id(required(v, "RelationshipBit")?)?.to_string()),
                        ),
                    ]))
                })
                .collect::<Result<Vec<_>, String>>()?,
        );
        let payload = object([
            ("sim_trope_items", item_list("TROPES", 0)?),
            ("sim_romance_trope_items", item_list("ROMANCE_TROPES", 1)?),
            (
                "relationship_type_to_tropes",
                relationships("RELATIONSHIP_TYPE_TO_AVAILABLE_TROPES")?,
            ),
            (
                "romance_relationship_type_to_tropes",
                relationships("RELATIONSHIP_TYPE_TO_AVAILABLE_ROMANCE_TROPES")?,
            ),
            ("relationship_type_to_bit", bits),
        ]);
        let mut resources = vec![global];
        resources.extend(items.into_values());
        Ok(Self { payload, resources })
    }
    pub fn pins(&self) -> Vec<SourcePin> {
        self.resources.iter().map(|r| r.pin.clone()).collect()
    }
}

/// Actual installed static gender strings. These are localization keys, never
/// authored gender labels or inferred user identity.
pub struct GenderStringsSnapshot {
    pub payload: V,
    pub resource: TropesResource,
}
impl GenderStringsSnapshot {
    pub fn load(provider: &Path, cancel: &AtomicBool) -> Result<Self, String> {
        let index = PackageIndex::open(provider).map_err(|e| e.to_string())?;
        let resource = read(
            &index,
            ResourceKey::new(0x545ac67a, 0x006ca304, 0x32b2cba3df34caaa),
            cancel,
        )?;
        let payload = Self::project(&resource)?;
        Ok(Self { payload, resource })
    }
    fn project(resource: &TropesResource) -> Result<V, String> {
        let data = root(resource)?;
        if !matches!(data,D::Object{schema,..}if schema=="sims.sim_info.SimInfo") {
            return Err("Unexpected source GenderStrings schema".into());
        }
        let loc =
            |v: &D| -> Result<V, String> { Ok(object([("hash", V::Number(u32v(v)? as f64))])) };
        let mut entries = Vec::new();
        for entry in vec(required(data, "GENDER_STRINGS")?)? {
            let D::Signed64(species) = required(entry, "species")? else {
                return Err("Source gender species enum type differs".into());
            };
            let strings = required(entry, "species_strings")?;
            let mut packet = if let V::Object(p) = object([
                ("female_string", loc(required(strings, "female_string")?)?),
                ("male_string", loc(required(strings, "male_string")?)?),
            ]) {
                p
            } else {
                unreachable!()
            };
            if let Some(variants) =
                gender_age_variants(resource, required(strings, "age_variants")?)?
            {
                packet.insert("age_variants".into(), V::List(variants));
            }
            entries.push(object([
                ("species", V::String(species.to_string())),
                ("species_strings", V::Object(packet)),
            ]));
        }
        Ok(object([("gender_strings", V::List(entries))]))
    }
}
fn gender_age_variants(resource: &TropesResource, value: &D) -> Result<Option<Vec<V>>, String> {
    let D::Opaque {
        data_type: 21,
        source_offset,
        bytes,
    } = value
    else {
        return Err("Source gender age variant cell differs".into());
    };
    let take = |at: usize, len: usize| {
        resource
            .original_bytes
            .get(
                at..at
                    .checked_add(len)
                    .ok_or("Gender variant extent overflow")?,
            )
            .ok_or("Truncated source gender variant".to_owned())
    };
    if bytes.len() != 8 || take(*source_offset, 8)? != bytes {
        return Err("Retained gender variant differs from original bytes".into());
    }
    let rel = |at: usize| -> Result<Option<usize>, String> {
        let d = i32::from_le_bytes(take(at, 4)?.try_into().unwrap());
        if d == i32::MIN {
            return Ok(None);
        }
        let p = (at as i64)
            .checked_add(i64::from(d))
            .filter(|p| *p >= 0 && *p <= resource.original_bytes.len() as i64)
            .ok_or("Gender variant pointer extent")?;
        Ok(Some(p as usize))
    };
    let hash = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    // Exact native branch: absent or other source variant is not enumerated.
    // Unknown source data remains in the retained document/bytes.
    if hash != 0xf8cbbf4c {
        return Ok(None);
    }
    let Some(vector) = rel(*source_offset)? else {
        return Ok(None);
    };
    let count = u32::from_le_bytes(take(vector + 4, 4)?.try_into().unwrap()) as usize;
    let start = if count == 0 {
        0
    } else {
        rel(vector)?.ok_or("Gender age vector target absent")?
    };
    if count != 0 {
        take(
            start,
            count
                .checked_mul(16)
                .ok_or("Gender age vector extent overflow")?,
        )?;
    }
    let mut result = Vec::new();
    for n in 0..count {
        let at = start + n * 16;
        let age = i64::from_le_bytes(take(at, 8)?.try_into().unwrap());
        let strings = rel(at + 8)?.ok_or("Gender age strings target absent")?;
        let female = u32::from_le_bytes(take(strings, 4)?.try_into().unwrap());
        let male = u32::from_le_bytes(take(strings + 4, 4)?.try_into().unwrap());
        result.push(object([
            ("age", V::String(age.to_string())),
            (
                "age_variant_strings",
                object([
                    (
                        "female_string",
                        object([("hash", V::Number(female as f64))]),
                    ),
                    ("male_string", object([("hash", V::Number(male as f64))])),
                ]),
            ),
        ]));
    }
    Ok(Some(result))
}

/// Source profile settings for native0033D990's selected-Sim clothing preference.
/// The caller retains/selects the exact original tuning resource; no IDs default.
#[derive(Clone, Debug)]
pub struct ClothingPreferencePolicy {
    pub female_trait: u64,
    pub male_trait: u64,
    pub instance_name: String,
    pub source_pin: SourcePin,
}
impl ClothingPreferencePolicy {
    /// Preferred worker entry point: bind the parsed policy to exact source bytes.
    pub fn from_pinned_bytes(
        bytes: &[u8],
        instance_name: &str,
        source_pin: SourcePin,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        if source_pin.payload_sha256 != format!("{:x}", Sha256::digest(bytes)) {
            return Err("Selected clothing preference source payload changed".into());
        }
        if source_pin.key.type_id != 0x545ac67a {
            return Err("Selected clothing preference resource is not SimData".into());
        }
        let document = parse_simdata(bytes, cancel)?;
        Self::from_selected_document(&document, instance_name, source_pin)
    }
    pub fn from_selected_document(
        document: &DataDocument,
        instance_name: &str,
        source_pin: SourcePin,
    ) -> Result<Self, String> {
        let roots = document
            .schemas
            .iter()
            .filter(|s| s.name == "Client_CASTuning")
            .collect::<Vec<_>>();
        if roots.len() != 1
            || roots[0].size != 68
            || !roots[0]
                .columns
                .iter()
                .any(|c| c.name == "SpecialTraits" && c.offset == 36 && c.data_type == 13)
        {
            return Err("Source selected CASTuning SpecialTraits schema differs".into());
        }
        let schemas = document
            .schemas
            .iter()
            .filter(|s| s.name == "Client_CASTuning.SpecialTraits")
            .collect::<Vec<_>>();
        if schemas.len() != 1 || schemas[0].size != 216 {
            return Err("Source selected SpecialTraits schema differs".into());
        }
        for (name, offset) in [
            ("FemaleClothingPreferenceTrait", 40),
            ("MaleClothingPreferenceTrait", 32),
        ] {
            let cols = schemas[0]
                .columns
                .iter()
                .filter(|c| c.name == name)
                .collect::<Vec<_>>();
            if cols.len() != 1 || cols[0].offset != offset || cols[0].data_type != 18 {
                return Err(format!(
                    "Source clothing preference field {name} schema differs"
                ));
            }
        }
        let mut matches = document
            .instances
            .iter()
            .filter(|(n, _)| n == instance_name);
        let selected = matches
            .next()
            .ok_or("Source selected tuning instance absent")?;
        if matches.next().is_some() {
            return Err("Source selected tuning instance ambiguous".into());
        }
        if !matches!(&selected.1,D::Object{schema,..}if schema=="Client_CASTuning") {
            return Err("Source selected clothing tuning instance schema differs".into());
        }
        let traits = required(&selected.1, "SpecialTraits")?;
        if !matches!(traits,D::Object{schema,..}if schema=="Client_CASTuning.SpecialTraits") {
            return Err("Source selected clothing SpecialTraits object schema differs".into());
        }
        let id = |name: &str| -> Result<u64, String> {
            match required(traits, name)? {
                D::Unsigned64(v) => Ok(*v),
                _ => Err(format!("Source clothing preference {name} is not UInt64")),
            }
        };
        Ok(Self {
            female_trait: id("FemaleClothingPreferenceTrait")?,
            male_trait: id("MaleClothingPreferenceTrait")?,
            instance_name: instance_name.into(),
            source_pin,
        })
    }
    pub fn evaluate(&self, age_gender: Option<u32>, traits: Option<&[u64]>) -> Result<u32, String> {
        let age_gender = age_gender.ok_or("Observed AgeGender absent")?;
        let traits = traits.ok_or("Observed trait tracker absent; unknown is not empty")?;
        Ok(if traits.contains(&self.female_trait) {
            0x2000
        } else if traits.contains(&self.male_trait) {
            0x1000
        } else {
            age_gender & 0x3000
        })
    }
}

/// Original static age display/trait-count metadata, selected by the source's
/// explicit species/age request. This never derives a Sim's actual age.
pub struct AgesSnapshot {
    pub resource: TropesResource,
}
impl AgesSnapshot {
    pub fn load(provider: &Path, cancel: &AtomicBool) -> Result<Self, String> {
        let index = PackageIndex::open(provider).map_err(|e| e.to_string())?;
        let resource = read(&index, StaticDataKind::Ages.resource_key(), cancel)?;
        if !matches!(root(&resource)?,D::Object{schema,..}if schema=="sims.aging.aging_tuning.AgingTuning")
        {
            return Err("Unexpected source AgingTuning schema".into());
        }
        Ok(Self { resource })
    }
    pub fn reply(&self, payload: Option<&V>) -> Result<V, String> {
        let Some(V::Object(input)) = payload else {
            return Err("GetAgesData requires original species/age Object".into());
        };
        let integer = |name: &str| -> Result<u32, String> {
            match input.get(name) {
                Some(V::Number(n))
                    if n.is_finite() && *n >= 0. && *n <= u32::MAX as f64 && n.fract() == 0. =>
                {
                    Ok(*n as u32)
                }
                _ => Err(format!("Original age metadata {name} is not u32")),
            }
        };
        let species = integer("species")?;
        let age = integer("age")?;
        self.get(species, age)
    }
    pub fn get(&self, species: u32, age: u32) -> Result<V, String> {
        let mut matches = vec(required(root(&self.resource)?, "AGING_DATA")?)?
            .iter()
            .filter_map(|v| match required(v, "key").and_then(u32v) {
                Ok(k) if k == species => Some(Ok(v)),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            });
        let selected = matches.next().ok_or("Source age species absent")??;
        if matches.next().is_some() {
            return Err("Source age species ambiguous".into());
        }
        let ages = vec(required(required(selected, "value")?, "ages")?)?;
        let mut result = Vec::new();
        for entry in ages {
            let age_type = u32v(required(entry, "key")?)?;
            if age != 0 && age_type != age {
                continue;
            }
            let data = required(entry, "value")?;
            let loc =
                |v: &D| -> Result<V, String> { Ok(object([("hash", V::Number(u32v(v)? as f64))])) };
            let count = |v: &D| -> Result<V, String> {
                let D::Opaque {
                    data_type: 6,
                    source_offset,
                    bytes,
                } = v
                else {
                    return Err("Source trait count cell differs".into());
                };
                if bytes.len() != 4
                    || self.resource.original_bytes.get(
                        *source_offset
                            ..source_offset
                                .checked_add(4)
                                .ok_or("Source trait count extent")?,
                    ) != Some(bytes.as_slice())
                {
                    return Err("Source trait count cell differs from retained bytes".into());
                }
                Ok(V::Number(
                    i32::from_le_bytes(bytes.as_slice().try_into().unwrap()) as f64,
                ))
            };
            let key = |v: &D| -> Result<V, String> {
                let D::Opaque {
                    data_type: 19,
                    source_offset,
                    bytes,
                } = v
                else {
                    return Err("Source age icon ResourceKey type differs".into());
                };
                if bytes.len() != 16
                    || self.resource.original_bytes.get(
                        *source_offset
                            ..source_offset
                                .checked_add(16)
                                .ok_or("Source ResourceKey extent")?,
                    ) != Some(bytes.as_slice())
                {
                    return Err("Source age icon ResourceKey differs from retained bytes".into());
                }
                Ok(object([
                    (
                        "instance",
                        V::String(u64::from_le_bytes(bytes[..8].try_into().unwrap()).to_string()),
                    ),
                    (
                        "type",
                        V::Number(u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as f64),
                    ),
                    (
                        "group",
                        V::Number(u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as f64),
                    ),
                ]))
            };
            result.push(object([
                ("ageType", V::Number(age_type as f64)),
                ("icon", key(required(data, "cas_icon")?)?),
                ("icon_selected", key(required(data, "cas_icon_selected")?)?),
                ("name", loc(required(data, "cas_name")?)?),
                (
                    "name_gender_neutral",
                    loc(required(data, "cas_name_gender_neutral")?)?,
                ),
                (
                    "personality_traits_count",
                    count(required(data, "personality_trait_count")?)?,
                ),
                (
                    "discoverable_personality_traits_count",
                    count(required(data, "discoverable_personality_trait_count")?)?,
                ),
            ]));
        }
        if result.is_empty() {
            return Err("Requested source age metadata absent".into());
        }
        if age != 0 && result.len() != 1 {
            return Err("Requested source age metadata ambiguous".into());
        }
        Ok(V::List(result))
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    fn pin() -> SourcePin {
        SourcePin {
            provider_path: "own-fixture.package".into(),
            key: ResourceKey::new(0, 0, 0),
            ordinal: 0,
            index_sha256: "a".repeat(64),
            payload_sha256: "b".repeat(64),
        }
    }
    fn resource(raw: Vec<u8>) -> TropesResource {
        TropesResource {
            pin: pin(),
            original_bytes: raw,
            document: DataDocument {
                version: 257,
                schemas: vec![],
                instances: vec![],
                issues: vec![],
            },
        }
    }
    #[test]
    fn source_gender_variant_preserves_omission_and_refuses_truncated_targets() {
        let mut raw = vec![0u8; 48];
        raw[..4].copy_from_slice(&16i32.to_le_bytes());
        raw[4..8].copy_from_slice(&0xf8cbbf4cu32.to_le_bytes());
        raw[16..20].copy_from_slice(&8i32.to_le_bytes());
        raw[20..24].copy_from_slice(&1u32.to_le_bytes());
        raw[24..32].copy_from_slice(&4i64.to_le_bytes());
        raw[32..36].copy_from_slice(&8i32.to_le_bytes());
        raw[40..44].copy_from_slice(&17u32.to_le_bytes());
        raw[44..48].copy_from_slice(&19u32.to_le_bytes());
        let cell = D::Opaque {
            data_type: 21,
            source_offset: 0,
            bytes: raw[..8].to_vec(),
        };
        let r = resource(raw.clone());
        let result = gender_age_variants(&r, &cell).unwrap().unwrap();
        assert_eq!(result.len(), 1);
        assert!(matches!(&result[0],V::Object(v)if v.get("age")==Some(&V::String("4".into()))));
        for end in 0..48 {
            let r = resource(raw[..end].to_vec());
            assert!(
                gender_age_variants(&r, &cell).is_err(),
                "truncated prefix{end}"
            );
        }
        let mut omitted = raw;
        omitted[..4].copy_from_slice(&i32::MIN.to_le_bytes());
        let cell = D::Opaque {
            data_type: 21,
            source_offset: 0,
            bytes: omitted[..8].to_vec(),
        };
        assert!(
            gender_age_variants(&resource(omitted), &cell)
                .unwrap()
                .is_none()
        );
    }
    fn age_source() -> AgesSnapshot {
        let mut raw = vec![0u8; 40];
        raw[0..8].copy_from_slice(&u64::MAX.to_le_bytes());
        raw[8..12].copy_from_slice(&0x00b2d882u32.to_le_bytes());
        raw[16..24].copy_from_slice(&123u64.to_le_bytes());
        raw[24..28].copy_from_slice(&0x00b2d882u32.to_le_bytes());
        raw[32..36].copy_from_slice(&3i32.to_le_bytes());
        raw[36..40].copy_from_slice(&(-1i32).to_le_bytes());
        let opaque = |typ, offset, len| D::Opaque {
            data_type: typ,
            source_offset: offset,
            bytes: raw[offset..offset + len].to_vec(),
        };
        let object = |name: &str, fields: Vec<(&str, D)>| D::Object {
            schema: name.into(),
            schema_hash: 0,
            fields: fields.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        };
        let data = object(
            "AvailableAgeDataTuple",
            vec![
                ("cas_icon", opaque(19, 0, 16)),
                ("cas_icon_selected", opaque(19, 16, 16)),
                ("cas_name", D::Unsigned32(17)),
                ("cas_name_gender_neutral", D::Unsigned32(19)),
                ("personality_trait_count", opaque(6, 32, 4)),
                ("discoverable_personality_trait_count", opaque(6, 36, 4)),
            ],
        );
        let entry = object(
            "AvailableAgeDataMapping",
            vec![("key", D::Unsigned32(32)), ("value", data)],
        );
        let value = object("TunableAgingData", vec![("ages", D::Vector(vec![entry]))]);
        let species = object(
            "AgingDataMapping",
            vec![("key", D::Unsigned32(1)), ("value", value)],
        );
        let root = object(
            "sims.aging.aging_tuning.AgingTuning",
            vec![("AGING_DATA", D::Vector(vec![species]))],
        );
        let mut r = resource(raw);
        r.document.instances = vec![("own".into(), root)];
        AgesSnapshot { resource: r }
    }
    #[test]
    fn age_queries_use_exact_source_keys_resource_keys_and_signed_counts() {
        let source = age_source();
        let all = source.get(1, 0).unwrap();
        assert_eq!(all, source.get(1, 32).unwrap());
        let V::List(v) = all else { panic!() };
        let V::Object(v) = &v[0] else { panic!() };
        assert_eq!(
            v.get("discoverable_personality_traits_count"),
            Some(&V::Number(-1.))
        );
        let Some(V::Object(icon)) = v.get("icon") else {
            panic!()
        };
        assert_eq!(icon.get("instance"), Some(&V::String(u64::MAX.to_string())));
        assert_eq!(icon.get("type"), Some(&V::Number(0x00b2d882 as f64)));
        assert!(source.get(1, 64).is_err());
        assert!(source.get(2, 0).is_err());
        assert!(source.reply(None).is_err());
        assert!(
            source
                .reply(Some(&V::Object(BTreeMap::from([(
                    "species".into(),
                    V::Number(1.)
                )]))))
                .is_err()
        );
        for end in 0..40 {
            let mut source = age_source();
            source.resource.original_bytes.truncate(end);
            assert!(source.get(1, 0).is_err());
        }
    }
    #[test]
    fn clothing_preference_policy_matches_all_original_method_vectors_and_requires_observation() {
        let source: serde_json::Value =
            serde_json::from_str(include_str!("../evidence/clothing-preference-vectors.json"))
                .unwrap();
        let cases = source["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 768);
        for case in cases {
            let policy = ClothingPreferencePolicy {
                female_trait: case["female_trait"].as_u64().unwrap(),
                male_trait: case["male_trait"].as_u64().unwrap(),
                instance_name: "own fixture".into(),
                source_pin: pin(),
            };
            let traits = case["traits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                policy
                    .evaluate(
                        Some(case["age_gender"].as_u64().unwrap() as u32),
                        Some(&traits)
                    )
                    .unwrap(),
                case["expected"].as_u64().unwrap() as u32
            );
            assert!(policy.evaluate(None, Some(&traits)).is_err());
            assert!(policy.evaluate(Some(0x2000), None).is_err());
        }
    }
}
