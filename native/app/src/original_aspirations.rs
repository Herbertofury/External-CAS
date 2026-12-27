// SPDX-License-Identifier: GPL-3.0-or-later
//! Source-qualified projections for the installed aspiration service shapes.
//! Static package records and native CAS eligibility are independent inputs.

use crate::library::SourcePin;
use external_cas_assets::{Catalog, ReadLimits, ResourceKey, scan::LocatorLimits};
use external_cas_character::ResourceResolver;
use external_cas_room::{DataDocument, DataValue as D, parse_simdata_with_budget_and_usage};
use external_cas_scene::ScopePolicy;
use external_cas_source_ui::{HostBridge, HostRequest, HostValue as V};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, Ordering},
};

const TYPE: u32 = 0x545a_c67a;
const CATEGORY: u32 = 0x0050_db3b;
const TRACK: u32 = 0x0020_fc6d;
const MAX_ROWS: usize = 4096;
pub(crate) const CATEGORIES_SERVICE: &str = "CasGetAspirationCategories";
pub(crate) const TRACKS_SERVICE: &str = "GetAspirationTrackStaticData";

struct Category {
    name: u32,
    icon: ResourceKey,
}

struct Track {
    name: u32,
    description: u32,
    icon: ResourceKey,
    icon_high_res: ResourceKey,
    category: u64,
    reward: u64,
    primary_trait: u64,
    aspirations: Vec<u64>,
    hidden: Option<bool>,
}

pub(crate) struct AspirationSources {
    categories: BTreeMap<u64, Category>,
    tracks: BTreeMap<u64, Track>,
    pub(crate) pins: Vec<SourcePin>,
}

/// Native CAS projection for one actually presented category. A caller must
/// supply a complete observation for the currently selected Sim and revision.
pub(crate) struct ObservedCategory {
    pub(crate) id: u64,
    pub(crate) state: CategoryState,
    pub(crate) display_track_as_category: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum CategoryState {
    Enabled = 0,
    DisabledActive = 1,
    DisabledInactive = 2,
}

/// Flags and pack identity from the native track definition table; the graph
/// of installed packages cannot establish live event or pack state.
pub(crate) struct ObservedTrack {
    pub(crate) pack_id: i32,
    pub(crate) is_live_event_reward: bool,
    pub(crate) is_hidden_unlockable: bool,
}

pub(crate) fn load(
    catalog: &Catalog,
    policy: &ScopePolicy<'_>,
    cancel: &AtomicBool,
) -> Result<AspirationSources, String> {
    if !policy.catalog_matches(catalog) || !policy.coverage.configured_scope_complete() {
        return Err("Incomplete aspiration source scope".into());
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
    let mut output = AspirationSources {
        categories: BTreeMap::new(),
        tracks: BTreeMap::new(),
        pins: Vec::new(),
    };
    let mut budget = 32usize * 1024 * 1024;
    for group in [CATEGORY, TRACK] {
        let namespace = catalog
            .authenticated_locator_namespace(TYPE, Some(group), LocatorLimits::default(), cancel)
            .map_err(|e| e.to_string())?;
        let keys = if let Some(namespace) = &namespace {
            namespace.keys().collect::<Vec<_>>()
        } else {
            catalog.keys_matching(TYPE, Some(group), None)
        };
        if let Some(error) = catalog.cached_error() {
            return Err(error.to_string());
        }
        if keys.is_empty() || keys.len() > MAX_ROWS {
            return Err("Aspiration source inventory absent or out of bounds".into());
        }
        for key in keys {
            if cancel.load(Ordering::Relaxed) {
                return Err("Aspiration source read cancelled".into());
            }
            let observed = resolver.get(key);
            let (Some(provider), Some(sha), Some(raw)) = (
                observed.selected,
                observed.payload_sha256,
                observed.bytes.as_ref(),
            ) else {
                return Err(format!(
                    "Aspiration source {key} unresolved: {:?}",
                    observed.error
                ));
            };
            if let Some(namespace) = &namespace {
                let expected = policy
                    .resolve_namespace(key, namespace)
                    .map_err(|e| e.to_string())?;
                if expected.selected != Some(provider) {
                    return Err(format!(
                        "Aspiration source {key} differs from the authenticated winner"
                    ));
                }
            }
            let (package, entry) = catalog
                .provider(provider)
                .ok_or("Aspiration provider disappeared")?;
            if entry.deleted() || entry.key != key || key.instance_id == 0 {
                return Err("Aspiration source key changed or is invalid".into());
            }
            let (doc, cost) = parse_simdata_with_budget_and_usage(raw, cancel, budget)?;
            budget = budget
                .checked_sub(cost)
                .ok_or("Aspiration parse budget exceeded")?;
            let duplicate = if group == CATEGORY {
                output
                    .categories
                    .insert(key.instance_id, read_category(&doc)?)
                    .is_some()
            } else {
                output
                    .tracks
                    .insert(key.instance_id, read_track(&doc)?)
                    .is_some()
            };
            if duplicate {
                return Err("Duplicate aspiration resource identity".into());
            }
            output.pins.push(SourcePin {
                key: key.to_string(),
                provider_path: package.path.clone(),
                ordinal: entry.ordinal,
                index_sha256: crate::hash_string(&package.index_sha256),
                payload_sha256: crate::hash_string(&sha),
            });
        }
    }
    if output
        .tracks
        .values()
        .any(|row| !output.categories.contains_key(&row.category))
    {
        return Err("An aspiration track refers to an unresolved category".into());
    }
    Ok(output)
}

fn root<'a>(
    doc: &'a DataDocument,
    expected: &str,
    layouts: &[(u32, u32, usize)],
) -> Result<&'a D, String> {
    let [
        (
            _,
            value @ D::Object {
                schema,
                schema_hash,
                ..
            },
        ),
    ] = doc.instances.as_slice()
    else {
        return Err("Expected one aspiration SimData instance".into());
    };
    if schema != expected
        || doc
            .schemas
            .iter()
            .filter(|s| {
                s.name == *schema
                    && s.hash == *schema_hash
                    && layouts.iter().any(|(version, hash, size)| {
                        *version == doc.version && *hash == s.hash && *size == s.size
                    })
            })
            .count()
            != 1
    {
        return Err(format!("Unsupported {expected} SimData layout"));
    }
    Ok(value)
}

fn read_category(doc: &DataDocument) -> Result<Category, String> {
    let row = root(
        doc,
        "AspirationCategory",
        &[(256, 3545308954, 32), (257, 2201676608, 40)],
    )?;
    Ok(Category {
        name: text(row, "display_text")?,
        icon: icon(row, "icon")?,
    })
}

fn read_track(doc: &DataDocument) -> Result<Track, String> {
    let row = root(
        doc,
        "AspirationTrack",
        &[(256, 1425913340, 80), (257, 356778396, 88)],
    )?;
    let Some(D::Vector(items)) = row.field("aspirations")? else {
        return Err("Aspiration track levels are absent".into());
    };
    if items.len() > 1024 {
        return Err("Aspiration track level limit exceeded".into());
    }
    let mut seen_ids = BTreeSet::new();
    let mut levels = BTreeMap::new();
    for item in items {
        let D::Object {
            schema,
            schema_hash,
            ..
        } = item
        else {
            return Err("Aspiration level entry is not an object".into());
        };
        if !matches!(
            (schema.as_str(), *schema_hash),
            ("aspirations", 4220290236) | ("AspirationsMappingTuple", 3490904540)
        ) {
            return Err("Aspiration level mapping layout is unqualified".into());
        }
        let Some(D::Signed64(level)) = item.field("key")? else {
            return Err("Aspiration level number is absent".into());
        };
        let id = id(item, "value")?;
        if *level <= 0 || id == 0 || !seen_ids.insert(id) || levels.insert(*level, id).is_some() {
            return Err("Aspiration track has ambiguous level order or identity".into());
        }
    }
    if levels.keys().copied().ne(1..=levels.len() as i64) {
        return Err("Aspiration track levels are not contiguous from level one".into());
    }
    let hidden = match row.field("is_hidden_unlockable")? {
        Some(D::Boolean(value @ (0 | 1))) => Some(*value == 1),
        None if doc.version == 256 => None,
        _ => return Err("Aspiration track hidden eligibility is malformed".into()),
    };
    Ok(Track {
        name: text(row, "display_text")?,
        description: text(row, "description_text")?,
        icon: icon(row, "icon")?,
        icon_high_res: icon(row, "icon_high_res")?,
        category: id(row, "category")?,
        reward: id(row, "reward")?,
        primary_trait: id(row, "primary_trait")?,
        aspirations: levels.into_values().collect(),
        hidden,
    })
}

fn text(row: &D, field: &str) -> Result<u32, String> {
    match row.field(field)? {
        Some(D::Unsigned32(value)) => Ok(*value),
        _ => Err(format!("Missing aspiration LocKey {field}")),
    }
}

fn id(row: &D, field: &str) -> Result<u64, String> {
    match row.field(field)? {
        Some(D::Unsigned64(value)) => Ok(*value),
        _ => Err(format!("Missing aspiration identifier {field}")),
    }
}

fn icon(row: &D, field: &str) -> Result<ResourceKey, String> {
    match row.field(field)? {
        Some(D::Opaque {
            data_type: 19,
            bytes,
            ..
        }) if bytes.len() == 16 => {
            let instance = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            let kind = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
            let group = u32::from_le_bytes(bytes[12..].try_into().unwrap());
            Ok(ResourceKey::new(kind, group, instance))
        }
        _ => Err(format!("Missing aspiration ResourceKey {field}")),
    }
}

fn object<const N: usize>(fields: [(&str, V); N]) -> V {
    V::Object(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    )
}

fn loc(hash: u32) -> V {
    object([("hash", V::Number(f64::from(hash)))])
}

fn key(value: ResourceKey) -> V {
    object([
        ("type", V::Number(f64::from(value.type_id))),
        ("group", V::Number(f64::from(value.group_id))),
        ("instance", V::String(value.instance_id.to_string())),
    ])
}

impl AspirationSources {
    /// Use only after the caller binds the native category observation to the
    /// same editor revision/Sim and revalidates these source pins.
    pub(crate) fn category_reply(
        &self,
        request: &HostRequest,
        sim_id: u64,
        observed: &[ObservedCategory],
    ) -> Result<V, String> {
        if request.bridge != HostBridge::CallGameService
            || request.name != CATEGORIES_SERVICE
            || !matches!(request.args.as_slice(), [V::String(name), V::Null, V::Bool(false)] if name == CATEGORIES_SERVICE)
            || sim_id == 0
            || observed.is_empty()
            || observed.len() > self.categories.len()
        {
            return Err(
                "Exact CAS aspiration category request and native observation required".into(),
            );
        }
        let mut seen = BTreeSet::new();
        let mut rows = Vec::with_capacity(observed.len());
        for row in observed {
            if !seen.insert(row.id) {
                return Err("Duplicate observed aspiration category".into());
            }
            let item = self
                .categories
                .get(&row.id)
                .ok_or("Observed category lacks an installed source")?;
            rows.push(object([
                ("uid", V::String(row.id.to_string())),
                ("name", loc(item.name)),
                ("icon", key(item.icon)),
                ("state", V::Number(f64::from(row.state as i32))),
                (
                    "bDisplayTrackAsCategory",
                    V::Bool(row.display_track_as_category),
                ),
                ("simId", V::String(sim_id.to_string())),
            ]));
        }
        Ok(V::List(rows))
    }

    /// Reject partial tables. AS3 caches the complete reply globally and
    /// resolves track IDs and category memberships from that cached table.
    pub(crate) fn track_reply(
        &self,
        request: &HostRequest,
        observed: &BTreeMap<u64, ObservedTrack>,
    ) -> Result<V, String> {
        if request.bridge != HostBridge::CallGameService
            || request.name != TRACKS_SERVICE
            || !matches!(request.args.as_slice(), [V::String(name), V::Null, V::Bool(true)] if name == TRACKS_SERVICE)
            || observed.is_empty()
            || self.tracks.keys().ne(observed.keys())
        {
            return Err("Exact aspiration track request and complete native table required".into());
        }
        let mut rows = Vec::with_capacity(observed.len());
        for (id, row) in observed {
            let item = &self.tracks[id];
            if row.pack_id < 0
                || item
                    .hidden
                    .is_some_and(|hidden| hidden != row.is_hidden_unlockable)
            {
                return Err(
                    "Observed aspiration track flags disagree with installed tuning".into(),
                );
            }
            rows.push(object([
                ("uid", V::String(id.to_string())),
                ("category", V::String(item.category.to_string())),
                ("description_text", loc(item.description)),
                ("display_text", loc(item.name)),
                ("icon", key(item.icon)),
                ("iconHighRes", key(item.icon_high_res)),
                ("rewardId", V::String(item.reward.to_string())),
                ("primary_trait", V::String(item.primary_trait.to_string())),
                (
                    "aspirations",
                    V::List(
                        item.aspirations
                            .iter()
                            .map(|id| V::String(id.to_string()))
                            .collect(),
                    ),
                ),
                ("packId", V::Number(f64::from(row.pack_id))),
                ("isHiddenUnlockable", V::Bool(row.is_hidden_unlockable)),
                ("is_liveevent_reward", V::Bool(row.is_live_event_reward)),
            ]));
        }
        Ok(V::List(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_replies_refuse_unobserved_eligibility_and_preserve_wide_ids() {
        let id = 9_007_199_254_741_009;
        let image = ResourceKey::new(0x00b2_d882, 7, id);
        let sources = AspirationSources {
            categories: BTreeMap::from([(
                id,
                Category {
                    name: 8,
                    icon: image,
                },
            )]),
            tracks: BTreeMap::from([(
                id,
                Track {
                    name: 9,
                    description: 10,
                    icon: image,
                    icon_high_res: image,
                    category: id,
                    reward: 0,
                    primary_trait: id,
                    aspirations: vec![id],
                    hidden: Some(true),
                },
            )]),
            pins: Vec::new(),
        };
        let request = |name: &str, asynchronous| HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: name.into(),
            args: vec![V::String(name.into()), V::Null, V::Bool(asynchronous)],
        };
        assert!(
            sources
                .category_reply(&request(CATEGORIES_SERVICE, false), id, &[])
                .is_err()
        );
        assert!(
            sources
                .track_reply(&request(TRACKS_SERVICE, true), &BTreeMap::new())
                .is_err()
        );
        let projection = [ObservedCategory {
            id,
            state: CategoryState::DisabledActive,
            display_track_as_category: false,
        }];
        let V::List(categories) = sources
            .category_reply(&request(CATEGORIES_SERVICE, false), id, &projection)
            .unwrap()
        else {
            panic!("Category reply was not an Array");
        };
        let V::Object(row) = &categories[0] else {
            panic!("Expected an Object")
        };
        assert_eq!(row["uid"], V::String(id.to_string()));
        assert_eq!(row["simId"], V::String(id.to_string()));
        assert_eq!(row["icon"], key(image));
        let mut availability = BTreeMap::from([(
            id,
            ObservedTrack {
                pack_id: 44,
                is_live_event_reward: true,
                is_hidden_unlockable: false,
            },
        )]);
        assert!(
            sources
                .track_reply(&request(TRACKS_SERVICE, true), &availability)
                .is_err()
        );
        availability.get_mut(&id).unwrap().is_hidden_unlockable = true;
        assert!(
            sources
                .track_reply(&request(TRACKS_SERVICE, false), &availability)
                .is_err()
        );
        let V::List(tracks) = sources
            .track_reply(&request(TRACKS_SERVICE, true), &availability)
            .unwrap()
        else {
            panic!("Track reply was not an Array");
        };
        let V::Object(row) = &tracks[0] else {
            panic!("Expected an Object")
        };
        assert_eq!(row["aspirations"], V::List(vec![V::String(id.to_string())]));
        assert_eq!(row["packId"], V::Number(44.0));
    }

    #[test]
    #[ignore = "requires explicitly selected authorized installed tuning package copies"]
    fn installed_category_and_track_rows_decode_with_native_layouts() {
        use external_cas_assets::PackageIndex;
        let providers = std::env::var_os("EXTERNAL_CAS_ASPIRATION_PACKAGES")
            .expect("select installed providers");
        let cancel = AtomicBool::new(false);
        let mut categories = BTreeSet::new();
        let mut tracks = BTreeSet::new();
        for path in std::env::split_paths(&providers) {
            let index = PackageIndex::open(path).unwrap();
            let mut reader = index.reader().unwrap();
            for entry in index.entries.iter().filter(|entry| {
                !entry.deleted()
                    && entry.key.type_id == TYPE
                    && matches!(entry.key.group_id, CATEGORY | TRACK)
            }) {
                let raw = reader
                    .read_resource(
                        entry,
                        ReadLimits {
                            max_resource_bytes: 256 * 1024,
                        },
                    )
                    .unwrap();
                let (doc, _) =
                    parse_simdata_with_budget_and_usage(&raw, &cancel, 2 * 1024 * 1024).unwrap();
                if entry.key.group_id == CATEGORY {
                    let value =
                        read_category(&doc).unwrap_or_else(|error| panic!("{} {error}", entry.key));
                    categories.insert(entry.key);
                    assert!(value.icon.is_empty() || value.icon.type_id == 0x00b2_d882);
                } else {
                    let value =
                        read_track(&doc).unwrap_or_else(|error| panic!("{} {error}", entry.key));
                    tracks.insert(entry.key);
                    assert_ne!(value.category, 0);
                }
            }
        }
        assert!(!categories.is_empty() && !tracks.is_empty());
        println!(
            "Installed exact resource namespaces: {} categories, {} tracks",
            categories.len(),
            tracks.len()
        );
    }
}
