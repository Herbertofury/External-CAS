// SPDX-License-Identifier: GPL-3.0-or-later
//! Project installed preference item/trait pairs for the selected editor Sim.
//! Source keys come from the same resolved scope as GetPreferenceTuning.
//! The offline catalog filters by the selected traits' declared age, species
//! and occult restrictions. It does not infer account or live entitlement.
use crate::{
    available_traits::TraitRegistrySnapshot,
    library::SourcePin,
    trait_catalog_ui::{EligibilityContext, Predicate},
    trait_metadata::TraitResource,
};
use external_cas_assets::{Catalog, ReadLimits};
use external_cas_character::ResourceResolver;
use external_cas_room::{DataDocument, DataValue as D};
use external_cas_scene::ScopePolicy;
use external_cas_source_ui::{HostValue as V, preferences::PreferenceSnapshot};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, Ordering},
};

const GROUP: u32 = 0x0068fdce;
pub(super) const AVAILABLE: &str = "CasGetPreferenceItemsForSim";
pub(super) const EQUIPPED: &str = "CasGetEquippedPreferences";
struct Item {
    id: u64,
    category: u64,
    like: u64,
    dislike: u64,
    tooltip: Option<u32>,
}
struct Trait {
    predicate: Predicate,
    record: V,
}
/// The installed Preference entry shares the typed Trait fields, but
/// retains its own schema name, hash and like or dislike discriminator.
pub(super) fn trait_layout<'a>(doc: &DataDocument, root: &'a D) -> Result<&'a str, String> {
    match root {
        D::Object { schema, .. } if schema == "Trait" => Ok(schema),
        D::Object {schema,schema_hash,..}
        if matches!((schema.as_str(),*schema_hash),("Preference",4223894175)|("AttractionPreference",1765584042))
            && doc.version == 257
            && doc
                .schemas
                .iter()
                .filter(|s| s.name == *schema && s.hash == *schema_hash && s.size == 192)
                .count()
                == 1
            && matches!(root.field("trait_type")?, Some(D::Signed64(22 | 23))) =>
        {
            Ok(schema)
        }
        _ => Err("Trait or preference definition has no verified matching layout".into()),
    }
}
pub(super) struct Selection {
    items: Vec<Item>,
    definitions: BTreeMap<u64, Trait>,
    pins: Vec<SourcePin>,
    excluded: usize,
}
fn read_item(id: u64, doc: &DataDocument, bytes: &[u8]) -> Result<Item, String> {
    let [(_, root)] = doc.instances.as_slice() else {
        return Err("Expected a single native preference item".into());
    };
    let D::Object {
        schema,
        schema_hash,
        fields,
    } = root
    else {
        return Err("Preference record has no native object".into());
    };
    let mut schemas = doc
        .schemas
        .iter()
        .filter(|s| s.name == *schema && s.hash == *schema_hash);
    let layout = schemas.next().ok_or("Missing preference-item layout")?;
    if schemas.next().is_some()
        || doc.version != 257
        || id == 0
        || !matches!(
            (schema.as_str(), *schema_hash, layout.size),
            ("ObjectPreferenceItem", 826603753, 32)
                | ("AttractionPreferenceItem", 106329967, 32)
                | ("ConversationPreferenceItem", 2708619757, 32)
                | ("CharacteristicPreferenceItem", 2622257611, 32)
                | ("StylePreferenceItem", 2214408029, 32)
                | ("StylePreferenceItem", 3080179506, 24)
        )
    {
        return Err(format!("Unqualified preference item schema {schema}"));
    }
    let expected = if layout.size == 32 { 4 } else { 3 };
    if fields.len() != expected || layout.columns.len() != expected {
        return Err("Preference column count changed".into());
    }
    for (name, kind, at) in [
        ("cas_preference_category", 18, 0),
        ("dislike", 18, 8),
        ("like", 18, 16),
        ("tooltip", 21, 24),
    ]
    .into_iter()
    .take(expected)
    {
        if layout
            .columns
            .iter()
            .filter(|c| c.name == name && c.data_type == kind && c.offset == at && c.flags == 0)
            .count()
            != 1
        {
            return Err(format!("Unqualified preference column {name}"));
        }
    }
    let key = |name: &str| match root.field(name)? {
        Some(D::Unsigned64(v)) if *v != 0 => Ok(*v),
        _ => Err(format!("Missing native preference key {name}")),
    };
    let like = key("like")?;
    let dislike = key("dislike")?;
    if like == dislike {
        return Err("Preference has the same like and dislike trait".into());
    }
    let tooltip = match root.field("tooltip")? {
        None if layout.size == 24 => None,
        Some(D::Opaque {
            data_type: 21,
            source_offset,
            bytes: cell,
        }) if cell.len() == 8
            && source_offset
                .checked_add(8)
                .and_then(|end| bytes.get(*source_offset..end))
                == Some(cell.as_slice()) =>
        {
            let relative = i32::from_le_bytes(cell[..4].try_into().unwrap());
            let variant = u32::from_le_bytes(cell[4..].try_into().unwrap());
            match (relative, variant) {
                (i32::MIN, 0xc1a03855) => None,
                (_, 0xf8cbbf4c) if relative != i32::MIN => {
                    let ptr = source_offset
                        .checked_add_signed(relative as isize)
                        .ok_or("Bad preference tooltip offset")?;
                    let value = ptr
                        .checked_add(4)
                        .and_then(|end| bytes.get(ptr..end))
                        .ok_or("Truncated preference tooltip")?;
                    Some(u32::from_le_bytes(value.try_into().unwrap()))
                }
                _ => return Err(format!("Unqualified tooltip variant {variant:08x}")),
            }
        }
        _ => return Err("Unsupported preference tooltip layout".into()),
    };
    Ok(Item {
        id,
        category: key("cas_preference_category")?,
        like,
        dislike,
        tooltip,
    })
}

pub(super) fn load(
    catalog: &Catalog,
    policy: &ScopePolicy<'_>,
    prefs: &PreferenceSnapshot,
    registry: &TraitRegistrySnapshot,
    cancel: &AtomicBool,
) -> Result<Selection, String> {
    registry.personality_ids()?;
    if !policy.catalog_matches(catalog)
        || !policy.coverage.unindexed_paths.is_empty()
        || policy.coverage.unqualified_config_directives != 0
    {
        return Err("Incomplete preference item source scope".into());
    }
    let categories = prefs
        .resources
        .iter()
        .filter(|p| p.pin.key.group_id == external_cas_source_ui::preferences::CATEGORY_GROUP)
        .map(|p| p.pin.key.instance_id)
        .collect::<BTreeSet<_>>();
    if categories.is_empty() {
        return Err("No matching native preference categories".into());
    }
    let choices = BTreeMap::new();
    let mut resolver = ResourceResolver::new(
        catalog,
        Some(policy),
        &choices,
        ReadLimits {
            max_resource_bytes: 256 * 1024,
        },
        16 * 1024 * 1024,
        cancel,
    );
    let keys = catalog.keys_matching(0x545ac67a, Some(GROUP), None);
    if let Some(issue) = catalog.cached_error() {
        return Err(issue.to_string());
    }
    if keys.is_empty() || keys.len() > 4096 {
        return Err("Preference sources out of bounds".into());
    }
    let mut result = Selection {
        items: Vec::new(),
        definitions: BTreeMap::new(),
        pins: Vec::new(),
        excluded: 0,
    };
    let traits = registry
        .records
        .iter()
        .map(|t| (t.key.instance_id, t))
        .collect::<BTreeMap<_, _>>();
    let known=registry.records.iter().filter(|row|row.trait_type.is_some() &&
        row.original_bytes.is_some() && row.pin.is_some()).map(|row|row.key.instance_id).collect::<BTreeSet<_>>();
    if traits.len() != registry.records.len() {
        return Err("Ambiguous trait registry".into());
    }
    // TunableStyle stores a uint32 reference. The original TraitsStaticData
    // array constructs ResourceKey objects, so retain the full observed key.
    let mut style_keys=BTreeMap::new();
    let providers=catalog.providers_of_type(0x9f5cff10,cancel).map_err(|e|e.to_string())?;
    if providers.len()>32768{return Err("Style lookup exceeded its bounded provider count".into());}
    for (key,provider) in providers {
        let (_,entry)=catalog.provider(provider).ok_or("Style provider disappeared")?;
        if key!=entry.key || key.type_id!=0x9f5cff10 {return Err("Style locator differs from the selected key".into());}
        let selected=style_keys.entry(key.instance_id).or_insert(Some(key));
        if entry.deleted() || *selected!=Some(key){*selected=None;}
    }
    let mut unique = BTreeSet::new();
    let mut budget = 64usize * 1024 * 1024;
    for key in keys {
        if cancel.load(Ordering::Relaxed) {
            return Err("Preference read cancelled".into());
        }
        if !unique.insert(key.instance_id) {
            return Err("Repeated preference identity".into());
        }
        let resource = resolver.get(key);
        let (Some(selected), Some(hash), Some(raw)) = (
            resource.selected,
            resource.payload_sha256,
            resource.bytes.as_ref(),
        ) else {
            return Err(resource
                .error
                .clone()
                .unwrap_or_else(|| format!("Missing preference item {key}")));
        };
        let (pkg, entry) = catalog
            .provider(selected)
            .ok_or("Preference locator disappeared")?;
        if entry.key != key || entry.deleted() {
            return Err("Preference source changed".into());
        }
        let (doc, cost) =
            external_cas_room::parse_simdata_with_budget_and_usage(raw, cancel, budget)?;
        budget = budget
            .checked_sub(cost)
            .ok_or("Preference resource budget exceeded")?;
        let item = read_item(key.instance_id, &doc, raw).map_err(|e| format!("{key} {e}"))?;
        result.pins.push(SourcePin {
            key: key.to_string(),
            provider_path: pkg.path.clone(),
            ordinal: entry.ordinal,
            index_sha256: crate::hash_string(&pkg.index_sha256),
            payload_sha256: crate::hash_string(&hash),
        });
        if !categories.contains(&item.category) {
            result.excluded += 1;
            continue;
        }
        for (id, expected_type) in [(item.like, 22), (item.dislike, 23)] {
            if let Some(prior) = result.definitions.get(&id) {
                if prior.predicate.trait_type != expected_type {
                    return Err("One preference Trait has conflicting roles".into());
                }
                continue;
            }
            let row = traits
                .get(&id)
                .ok_or_else(|| format!("Preference {key} has an unresolved Trait {id}"))?;
            let original = row
                .original_bytes
                .as_ref()
                .ok_or("Preference Trait bytes absent")?;
            budget = budget
                .checked_sub(original.len().saturating_mul(4))
                .ok_or("Preference trait budget exceeded")?;
            let doc =
                external_cas_room::parse_simdata_with_budget(original, cancel, 4 * 1024 * 1024)?;
            let predicate =
                Predicate::from_document(&doc).map_err(|e| format!("Preference Trait {id} {e}"))?;
            if predicate.trait_type != expected_type || row.trait_type != Some(expected_type) {
                return Err(format!(
                    "Preference Trait {id} conflicts with its declared role {expected_type}"
                ));
            }
            let resource = TraitResource {
                pin: row.pin.clone().ok_or("Missing preference Trait pin")?,
                original_bytes: original.to_vec(),
                trait_type: row.trait_type,
                document: None,
                issue: None,
            };
            let record = crate::sim_info_ui::trait_record_with_registry(id, &resource, cancel, &known, &style_keys)
                .map_err(|e| format!("Preference Trait {id} {e}"))?;
            result.definitions.insert(id, Trait { predicate, record });
        }
        result.items.push(item);
    }
    if result.items.is_empty() {
        return Err("No complete selected preference rows".into());
    }
    Ok(result)
}

impl Selection {
    pub(super) fn summary(&self) -> serde_json::Value {
        serde_json::json!({"items":self.items.len(),"resolved_traits":self.definitions.len(),
            "outside_configured_categories":self.excluded,"pinned_sources":self.pins.len(),"live_tracker_read":false})
    }
    pub(super) fn receipt(&self) -> serde_json::Value {
        serde_json::json!({"items":self.items.len(),"resolved_traits":self.definitions.len(),
            "outside_configured_categories": self.excluded, "pins":self.pins, "live_tracker_read":false})
    }

    pub(super) fn project(
        &self,
        context: EligibilityContext,
        working: &[u64],
        records: &mut BTreeMap<String, V>,
    ) -> Result<(V, V), String> {
        let mut options = Vec::with_capacity(self.items.len());
        for i in &self.items {
            let like = &self.definitions[&i.like];
            let dislike = &self.definitions[&i.dislike];
            if !like.predicate.applies_to(context) || !dislike.predicate.applies_to(context) {
                continue;
            }
            let mut item = BTreeMap::from([
                ("item_id".into(), V::String(i.id.to_string())),
                ("category_id".into(), V::String(i.category.to_string())),
                ("liked_trait_id".into(), V::String(i.like.to_string())),
                ("disliked_trait_id".into(), V::String(i.dislike.to_string())),
            ]);
            if let Some(hash) = i.tooltip {
                item.insert(
                    "tooltip".into(),
                    V::Object(BTreeMap::from([("hash".into(), V::Number(hash as f64))])),
                );
            }
            options.push(V::Object(item));
            for (id, record) in [(i.like, &like.record), (i.dislike, &dislike.record)] {
                if let Some(previous) = records.insert(id.to_string(), record.clone())
                    && &previous != record
                {
                    return Err(format!(
                        "Preference definition conflicts with equipped Trait {id}"
                    ));
                }
            }
        }
        let selected = working
            .iter()
            .copied()
            .filter(|id| self.definitions.contains_key(id))
            .collect::<Vec<_>>();
        let equipped = external_cas_source_ui::equipped_traits::project(Some(&selected))?;
        Ok((V::List(options), equipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_room::{DataColumn, DataSchema};
    fn sample() -> (DataDocument, Vec<u8>) {
        let mut raw = Vec::from([8, 0, 0, 0, 76, 191, 203, 248]);
        raw.extend(123456u32.to_le_bytes());
        let root = D::Object {
            schema: "ObjectPreferenceItem".into(),
            schema_hash: 826603753,
            fields: vec![
                ("like".to_string(), D::Unsigned64(u64::MAX - 1)),
                ("dislike".into(), D::Unsigned64(5)),
                (
                    "tooltip".into(),
                    D::Opaque {
                        data_type: 21,
                        source_offset: 0,
                        bytes: raw[..8].to_vec(),
                    },
                ),
                ("cas_preference_category".into(), D::Unsigned64(100)),
            ],
        };
        let columns = [
            ("like", 18, 16),
            ("dislike", 18, 8),
            ("tooltip", 21, 24),
            ("cas_preference_category", 18, 0),
        ]
        .map(|(key, data_type, offset)| DataColumn {
            name: key.into(),
            data_type,
            offset,
            flags: 0,
        });
        (
            DataDocument {
                version: 257,
                schemas: vec![DataSchema {
                    name: "ObjectPreferenceItem".into(),
                    hash: 826603753,
                    columns: columns.to_vec(),
                    size: 32,
                }],
                instances: vec![("example".into(), root)],
                issues: vec![],
            },
            raw,
        )
    }
    #[test]
    fn native_layout_and_pointer_are_both_required() {
        let (mut doc, mut raw) = sample();
        assert_eq!(read_item(55, &doc, &raw).unwrap().tooltip, Some(123456));
        assert!(read_item(55, &doc, &raw[..11]).is_err());
        raw[0] = 4;
        assert!(read_item(55, &doc, &raw).is_err());
        raw[0] = 8;
        doc.schemas[0].columns[0].offset = 8;
        assert!(read_item(55, &doc, &raw).is_err());
    }
    #[test]
    fn item_and_equipped_ids_are_distinct_exact_decimal_strings() {
        let (doc, raw) = sample();
        let item = read_item(55, &doc, &raw).unwrap();
        let defs = [(item.like, 22), (item.dislike, 23)].map(|(id, kind)| {
            (
                id,
                Trait {
                    predicate: Predicate {
                        trait_type: kind,
                        ages: vec![16],
                        species: vec![1],
                        occults: vec![1],
                        tags: vec![],
                    },
                    record: V::Object(BTreeMap::from([("id".into(), V::String(id.to_string()))])),
                },
            )
        });
        let sel = Selection {
            items: vec![item],
            definitions: BTreeMap::from(defs),
            pins: vec![],
            excluded: 0,
        };
        let context = EligibilityContext {
            age_gender: 16,
            species: 1,
            occult_flags: 1,
        };
        let mut records = BTreeMap::new();
        let (options, equipped) = sel.project(context, &[19, 5, 42], &mut records).unwrap();
        let V::List(rows) = options else { panic!() };
        let V::Object(row) = &rows[0] else { panic!() };
        assert_eq!(row["liked_trait_id"], V::String((u64::MAX - 1).to_string()));
        assert_eq!(row["item_id"], V::String("55".into()));
        assert_eq!(equipped, V::List(vec![V::String("5".into())]));
        assert_eq!(records.len(), 2);
        let (other, _) = sel
            .project(
                EligibilityContext {
                    age_gender: 1,
                    ..context
                },
                &[],
                &mut records,
            )
            .unwrap();
        assert_eq!(other, V::List(vec![]));
        records.insert("5".into(), V::Null);
        assert!(sel.project(context, &[], &mut records).is_err());
    }
}
