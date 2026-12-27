// SPDX-License-Identifier: GPL-3.0-or-later
//! Native1620270's personality-pool predicate only. Registry population,
//! working-context construction, pack/hidden/override filters, equipped merge
//! and final DTO marshalling are separate qualified boundaries.
use external_cas_room::{DataDocument, DataValue as D};
#[derive(Clone, Copy, Debug)]
pub struct EligibilityContext {
    pub age_gender: u32,
    pub species: u32,
    pub occult_flags: u32,
}
#[derive(Clone, Debug)]
pub struct Predicate {
    pub trait_type: i64,
    pub ages: Vec<i64>,
    pub species: Vec<i64>,
    pub occults: Vec<i64>,
    pub tags: Vec<i64>,
}
fn field<'a>(value: &'a D, name: &str) -> Result<&'a D, String> {
    value
        .field(name)?
        .ok_or_else(|| format!("Trait eligibility source field {name} absent"))
}
fn enums(value: &D) -> Result<Vec<i64>, String> {
    let D::Vector(rows) = value else {
        return Err("Trait eligibility enum source is not a vector".into());
    };
    if rows.len() > 16384 {
        return Err("Trait eligibility enum vector exceeds bounded projection".into());
    }
    rows.iter()
        .map(|row| match row {
            D::Signed64(v) => Ok(*v),
            _ => Err("Trait eligibility enum is not Signed64".into()),
        })
        .collect()
}
impl Predicate {
    pub fn from_document(doc: &DataDocument) -> Result<Self, String> {
        let [(_, root)] = doc.instances.as_slice() else {
            return Err("Trait eligibility root absent/ambiguous".into());
        };
        let name=crate::preference_items::trait_layout(doc,root)?;
        let schemas = doc
            .schemas
            .iter()
            .filter(|schema| schema.name == name)
            .collect::<Vec<_>>();
        let [schema] = schemas.as_slice() else {
            return Err("Trait eligibility schema absent/ambiguous".into());
        };
        if schema.size != 192 {
            return Err("Trait eligibility schema size differs from native source".into());
        }
        for (name, offset, kind) in [
            ("ages", 0, 14),
            ("occults", 136, 14),
            ("species", 148, 14),
            ("tags", 156, 14),
            ("trait_type", 176, 8),
        ] {
            let columns = schema
                .columns
                .iter()
                .filter(|column| column.name == name)
                .collect::<Vec<_>>();
            if columns.len() != 1 || columns[0].offset != offset || columns[0].data_type != kind {
                return Err(format!("Trait eligibility column {name} layout differs"));
            }
        }
        let D::Signed64(trait_type) = field(root, "trait_type")? else {
            return Err("Trait eligibility type is not Signed64".into());
        };
        Ok(Self {
            trait_type: *trait_type,
            ages: enums(field(root, "ages")?)?,
            species: enums(field(root, "species")?)?,
            occults: enums(field(root, "occults")?)?,
            tags: enums(field(root, "tags")?)?,
        })
    }
    /// Exact CPU predicate for trait_type0. Do not use this alone to advertise
    /// a complete available catalog: native callers apply additional policies.
    pub fn matches(&self, context: EligibilityContext, requested_groups: &[u32]) -> bool {
        self.trait_type == 0 && self.applies_to(context) &&
            (requested_groups.is_empty() || requested_groups.iter().any(|group|
                self.tags.iter().any(|tag| *tag as u64 == u64::from(*group))))
    }
    pub(crate) fn applies_to(&self, context:EligibilityContext)->bool {
        let ages = self
            .ages
            .iter()
            .fold(0u32, |bits, value| bits | *value as u32);
        if (context.age_gender & 255) & ages == 0 {
            return false;
        }
        let species_mask = self.species.iter().fold(0u32, |bits, value| {
            let value = *value as u32;
            bits | if value == 0 {
                0
            } else {
                1u32.wrapping_shl(value)
            }
        });
        let species = if context.species == 4 {
            2
        } else {
            context.species
        };
        let active_species = if species == 0 {
            0
        } else {
            1u32.wrapping_shl(species)
        };
        if species_mask & active_species == 0 {
            return false;
        }
        let active_occult = [2u32, 4, 8, 16, 32, 64]
            .into_iter()
            .find(|bit| context.occult_flags & bit != 0)
            .unwrap_or(1);
        let occults = self
            .occults
            .iter()
            .fold(0u32, |bits, value| bits | *value as u32);
        if occults != 0 && occults & active_occult == 0 {
            return false;
        }
        true
    }
}
/// Original full personality-list marshalling for the external editor's
/// explicitly owned imported working vector. Native optional resource-exclusion
/// overrides are absent in this editor; pack admission uses the separately
/// reported authorized-installed-assets policy, not an EA account assertion.
pub fn packet(
    registry: &crate::available_traits::TraitRegistrySnapshot,
    groups_source: &crate::sim_info_ui::UiSourceResource,
    sim_id: u64,
    context: EligibilityContext,
    working: &[u64],
    packs: &crate::pack_capabilities::Registry,
) -> Result<external_cas_source_ui::HostValue, String> {
    use crate::available_traits::TraitState;
    use external_cas_source_ui::{
        HostValue as V,
        trait_records::{self, TraitTypeIndex, TraitView},
    };
    use std::collections::{BTreeMap, BTreeSet};
    registry.personality_ids()?;
    if sim_id == 0 || !packs.indexed_scope_complete {
        return Err("Current Sim or authorized installed-pack scope is unqualified".into());
    }
    if groups_source.pin.key != crate::trait_groups_ui::KEY.to_string()
        || external_cas_tray::sha256(&groups_source.original_bytes)
            != groups_source.pin.payload_sha256
    {
        return Err("Original trait-group source differs from its retained pin".into());
    }
    let V::List(group_rows) = crate::trait_groups_ui::project(
        &groups_source.document,
        &groups_source.original_bytes,
        &std::sync::atomic::AtomicBool::new(false),
    )?
    else {
        return Err("Original trait-group packet differs".into());
    };
    let groups = group_rows
        .iter()
        .map(|row| {
            let V::Object(row) = row else {
                return Err("Original trait-group row differs".to_owned());
            };
            match row.get("groupId") {
                Some(V::Number(value))
                    if value.is_finite()
                        && value.fract() == 0.
                        && *value >= 0.
                        && *value <= u32::MAX as f64 =>
                {
                    Ok(*value as u32)
                }
                _ => Err("Original trait-group UInt32 differs".into()),
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut index = TraitTypeIndex {
        complete: true,
        ..Default::default()
    };
    let mut views = BTreeMap::new();
    for row in &registry.records {
        match row.state {
            TraitState::Personality | TraitState::OtherType => {
                index.observed.insert(
                    row.key.instance_id,
                    row.trait_type.ok_or("Qualified Trait type absent")?,
                );
                if row.state == TraitState::Personality {
                    views.insert(
                        row.key.instance_id,
                        TraitView {
                            id: row.key.instance_id,
                            original_bytes: row
                                .original_bytes
                                .as_deref()
                                .ok_or("Personality source bytes absent")?,
                            document: row
                                .document
                                .as_deref()
                                .ok_or("Personality source document absent")?,
                        },
                    );
                }
            }
            TraitState::Deleted => {}
            _ => return Err("Present Trait has incomplete source classification".into()),
        }
    }
    let known = index.observed.keys().copied().collect::<BTreeSet<_>>();
    let current = trait_records::current_ids_of_type(working, 0, &index)?;
    let equipped = working.iter().copied().collect::<BTreeSet<_>>();
    let predicates = views
        .iter()
        .map(|(&id, view)| Ok((id, Predicate::from_document(view.document)?)))
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    let mut result = BTreeMap::new();
    for requested in std::iter::once(0).chain(groups.iter().copied()) {
        if result.contains_key(&requested.to_string()) {
            continue;
        }
        let requested_filter = if requested == 0 {
            vec![]
        } else {
            vec![requested]
        };
        let ids = predicates
            .iter()
            .filter_map(|(&id, predicate)| {
                predicate.matches(context, &requested_filter).then_some(id)
            })
            .collect::<BTreeSet<_>>();
        let mut output = Vec::new();
        for id in ids {
            let view = views
                .get(&id)
                .ok_or("Current personality Trait source is incomplete")?;
            let [(_, root)] = view.document.instances.as_slice() else {
                return Err("Personality source root differs".into());
            };
            let D::Boolean(hidden) = field(root, "cas_trait_hidden")? else {
                return Err("Original CAS trait hidden flag differs".into());
            };
            if *hidden != 0 {
                continue;
            }
            let D::Signed64(allowed_pack) = field(root, "cas_allowed_pack")? else {
                return Err("Original CAS trait pack enum differs".into());
            };
            let pack = *allowed_pack as i32;
            if pack != i32::MIN && !packs.authorized_asset_pack_ids.contains(&i64::from(pack)) {
                continue;
            }
            // Native16200D0 picks the FIRST declared metadata group whose
            // UInt32 key is in the trait's full-width tag vector.
            let group = if requested == 0 {
                0
            } else {
                groups
                    .iter()
                    .copied()
                    .find(|group| {
                        predicates[&id]
                            .tags
                            .iter()
                            .any(|tag| *tag as u64 == u64::from(*group))
                    })
                    .unwrap_or(0)
            };
            let V::Object(mut record) = trait_records::project_record(view, group, &known)? else {
                return Err("Original Trait record is not an Object".into());
            };
            record.insert("equipped".into(), V::Bool(equipped.contains(&id)));
            record.insert(
                "conflictTraits".into(),
                trait_records::conflict_titles(id, &current, &views)?.unwrap_or(V::Undefined),
            );
            output.push(V::Object(record));
        }
        result.insert(requested.to_string(), V::List(output));
    }
    Ok(V::Object(BTreeMap::from([
        ("simId".into(), V::String(sim_id.to_string())),
        ("groups".into(), V::Object(result)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires explicitly qualified private full Trait registry and actual editor context"]
    fn export_actual_contextual_packets_for_native_comparison() {
        use crate::available_traits::{TraitRegistryRecord, TraitRegistrySnapshot, TraitState};
        use std::{
            path::PathBuf,
            sync::{Arc, atomic::AtomicBool},
        };
        let directory =
            PathBuf::from(std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_PACKET_FIXTURE").unwrap());
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(directory.join("snapshot.json")).unwrap())
                .unwrap();
        assert_eq!(meta["source_qualified"], true);
        assert_eq!(meta["classification_complete"], true);
        assert_eq!(meta["full_coverage"], true);
        let mut records = Vec::new();
        for row in meta["records"].as_array().unwrap() {
            let key = &row["key"];
            let key = external_cas_assets::ResourceKey::new(
                key["type_id"].as_u64().unwrap() as u32,
                key["group_id"].as_u64().unwrap() as u32,
                key["instance_id"].as_u64().unwrap(),
            );
            let state = match row["state"].as_str().unwrap() {
                "Personality" => TraitState::Personality,
                "OtherType" => TraitState::OtherType,
                "Deleted" => TraitState::Deleted,
                _ => panic!("unqualified fixture record"),
            };
            let pin: Option<crate::library::SourcePin> =
                serde_json::from_value(row["pin"].clone()).unwrap();
            let (raw, document) = if state == TraitState::Personality {
                let raw =
                    std::fs::read(directory.join(format!("trait-{:016x}.bin", key.instance_id)))
                        .unwrap();
                assert_eq!(
                    external_cas_tray::sha256(&raw),
                    pin.as_ref().unwrap().payload_sha256
                );
                let doc = external_cas_room::parse_simdata(&raw, &AtomicBool::new(false)).unwrap();
                (Some(Arc::from(raw)), Some(Arc::new(doc)))
            } else {
                (None, None)
            };
            records.push(TraitRegistryRecord {
                key,
                trait_type: row["trait_type"].as_i64(),
                state,
                pin,
                original_bytes: raw,
                document,
                row_source_offset: row["row_source_offset"].as_u64().map(|n| n as usize),
                source_bytes: row["source_bytes"].as_u64().unwrap() as usize,
                display_override_count: row["display_override_count"].as_u64().map(|n| n as usize),
                condition_vector_columns: row["condition_vector_columns"].as_u64().unwrap()
                    as usize,
                issue: None,
            });
        }
        let num = |name: &str| meta[name].as_u64().unwrap() as usize;
        let registry = TraitRegistrySnapshot {
            source_identity: meta["source_identity"].as_str().map(str::to_owned),
            records,
            source_pins: serde_json::from_value(meta["source_pins"].clone()).unwrap(),
            provider_locators: num("provider_locators"),
            unique_keys: num("unique_keys"),
            source_qualified: true,
            classification_complete: true,
            full_coverage: true,
            source_bytes_read: meta["source_bytes_read"].as_u64().unwrap(),
            retained_raw_bytes: num("retained_raw_bytes"),
            retained_bytes_conservative: num("retained_bytes_conservative"),
            peak_owned_bytes_conservative: num("peak_owned_bytes_conservative"),
            memory_budget: num("memory_budget"),
            elapsed_ms: meta["elapsed_ms"].as_f64().unwrap(),
            issues: vec![],
        };
        let report: serde_json::Value = serde_json::from_slice(
            &std::fs::read(std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_PACKET_CONTEXT").unwrap())
                .unwrap(),
        )
        .unwrap();
        let original = report["native_character"]["sim_info_ui"]["supporting_resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["pin"]["key"].as_str() == Some(crate::trait_groups_ui::KEY.to_string().as_str())
            })
            .unwrap();
        let raw: Vec<u8> = serde_json::from_value(original["original_bytes"].clone()).unwrap();
        let group = crate::sim_info_ui::UiSourceResource {
            pin: serde_json::from_value(original["pin"].clone()).unwrap(),
            document: external_cas_room::parse_simdata(&raw, &AtomicBool::new(false)).unwrap(),
            original_bytes: raw,
        };
        let mut packs = crate::pack_capabilities::Registry::default();
        packs.indexed_scope_complete = true;
        packs.authorized_asset_pack_ids=serde_json::from_value(report["source_ui_runtime"]["authorized_asset_pack_registry"]["authorized_asset_pack_ids"].clone()).unwrap();
        let sim_id = report["native_character"]["identity"]["sim_id"]
            .as_u64()
            .unwrap();
        let working: Vec<u64> =
            serde_json::from_value(report["native_character"]["traits"]["native_ids"].clone())
                .unwrap();
        let started = std::time::Instant::now();
        let value = packet(
            &registry,
            &group,
            sim_id,
            EligibilityContext {
                age_gender: 4112,
                species: 1,
                occult_flags: 1,
            },
            &working,
            &packs,
        )
        .unwrap();
        let elapsed = started.elapsed().as_secs_f64() * 1000.;
        let out = std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_PACKET_OUTPUT").unwrap();
        let document = serde_json::json!({"private":true,"full_cas_accepted":false,"game_contacted":false,"source_registry_fixture":directory,"context_report":std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_PACKET_CONTEXT"),"projection_ms_debug":elapsed,"packet":crate::sim_info_ui::json(&value)});
        std::fs::write(out, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
    }

    #[test]
    #[ignore = "requires explicitly selected isolated native eligibility oracle"]
    fn all_isolated_native_predicates_match_rust() {
        let path = std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_ELIGIBILITY_ORACLE").unwrap();
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(rows.len(), 1430);
        for row in rows {
            let source = &row["predicate"];
            let values = |name: &str| {
                source[name]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_i64().unwrap())
                    .collect()
            };
            let predicate = Predicate {
                trait_type: source["type"].as_i64().unwrap(),
                ages: values("ages"),
                species: values("species"),
                occults: values("occults"),
                tags: values("tags"),
            };
            let context = &row["context"];
            let context = EligibilityContext {
                age_gender: context["flags"].as_u64().unwrap().try_into().unwrap(),
                species: context["species"].as_u64().unwrap().try_into().unwrap(),
                occult_flags: context["occults"].as_u64().unwrap().try_into().unwrap(),
            };
            let groups = row["groups"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap().try_into().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                predicate.matches(context, &groups),
                row["eligible"].as_bool().unwrap()
            );
        }
    }

    #[test]
    fn native_species_alias_occult_priority_and_unsigned_tag_edges_stay_distinct() {
        let mut predicate = Predicate {
            trait_type: 0,
            ages: vec![16],
            species: vec![2],
            occults: vec![2],
            tags: vec![u32::MAX as i64],
        };
        let context = EligibilityContext {
            age_gender: 0x1010,
            species: 4,
            occult_flags: 6,
        };
        assert!(predicate.matches(context, &[u32::MAX]));
        predicate.tags = vec![-1];
        assert!(!predicate.matches(context, &[u32::MAX]));
        predicate.tags = vec![753];
        predicate.occults = vec![4];
        assert!(!predicate.matches(context, &[753]));
        predicate.occults.clear();
        assert!(predicate.matches(context, &[753]));
        predicate.species = vec![4];
        assert!(!predicate.matches(context, &[753]));
        predicate.species = vec![2];
        predicate.ages.clear();
        assert!(!predicate.matches(context, &[753]));
    }
    #[test]
    fn low_age_bits_and_x86_shift_width_are_native_not_authored_categories() {
        let predicate = Predicate {
            trait_type: 0,
            ages: vec![-1],
            species: vec![32],
            occults: vec![],
            tags: vec![],
        };
        assert!(predicate.matches(
            EligibilityContext {
                age_gender: 16,
                species: 32,
                occult_flags: 128
            },
            &[]
        ));
        assert!(!predicate.matches(
            EligibilityContext {
                age_gender: 0x1000,
                species: 32,
                occult_flags: 0
            },
            &[]
        ));
        assert!(!predicate.matches(
            EligibilityContext {
                age_gender: 16,
                species: 0,
                occult_flags: 0
            },
            &[]
        ));
    }
}
