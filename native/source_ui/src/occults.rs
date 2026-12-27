// SPDX-License-Identifier: GPL-3.0-or-later
//! Original available-occult menu projection. This is a source menu, not the
//! selected Sim's stored/current occult bitfield or a mutation capability.
use crate::{HostBridge, HostRequest, HostValue as V};
use external_cas_assets::{PackageIndex, ReadLimits, ResourceKey};
use external_cas_fidelity::installed::SourcePin;
use external_cas_room::{DataDocument, DataValue as D, parse_simdata};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub const SERVICE: &str = "CasGetAvailableOccults";
pub const STATIC_SERVICE: &str = "GetCASOccultStaticData";
pub const MIN_AGE_SERVICE: &str = "GetOccultMinAgeForUI";
pub const TRACKER_SERVICES: [&str; 2] = [STATIC_SERVICE, MIN_AGE_SERVICE];
pub const TRACKER_KEY: ResourceKey = ResourceKey::new(0x545ac67a, 0x006ca304, 0xd2b64e8966cd6be0);
const ROOT: &str = "sims.occult.occult_tracker.OccultTracker";

// Slots on OccultStaticData in the selected CASLibrary. Values come from
// the same named columns of the installed OccultTrackerItem.
const CAS_LOC_KEYS: [&str; 15] = [
    "cas_add_occult_tooltip",
    "cas_alternative_form_add_tooltip",
    "cas_alternative_form_delete_tooltip",
    "cas_alternative_form_delete_confirmation",
    "cas_alternative_form_sim_name_tooltip",
    "cas_alternative_form_copy_tooltip",
    "cas_alternative_form_copy_options_heading",
    "cas_alternative_form_link_tooltip",
    "cas_disabled_while_in_alternative_form_tooltip",
    "cas_invalid_age_warning_body",
    "cas_invalid_age_warning_title",
    "cas_molecule_disabled_while_in_alternative_form_tooltip",
    "cas_base_form_copy_tooltip",
    "cas_base_form_link_tooltip",
    "cas_selected_tooltip",
];
const CAS_FLAGS: [&str; 2] = ["cas_default_to_alternative_form", "cas_can_delete_alternative_form"];

pub(crate) fn qualified_cas_library(pins: &[SourcePin]) -> bool {
    use crate::skewer_event::reviewed_cas_provider::{classify, ReviewedCasProvider};
    matches!(classify(pins), Some(ReviewedCasProvider::Expansion | ReviewedCasProvider::PalettePair))
}

pub struct OccultTrackerSnapshot {
    pub pin: SourcePin,
    pub original_bytes: Vec<u8>,
    pub document: DataDocument,
    /// Source order is authoritative: native160DEE0 returns the first exact key.
    names: Vec<(i64, u32)>,
}
fn field<'a>(value: &'a D, name: &str) -> Result<&'a D, String> {
    value
        .field(name)?
        .ok_or_else(|| format!("Original occult field {name} absent"))
}
fn vector(value: &D) -> Result<&[D], String> {
    match value {
        D::Vector(v) => Ok(v),
        _ => Err("Original occult vector differs".into()),
    }
}
fn names(document: &DataDocument) -> Result<Vec<(i64, u32)>, String> {
    for (schema, size, cols) in [
        (ROOT, 8, vec![("OCCULT_DATA", 0, 14)]),
        ("OccultDataTuple", 16, vec![("key", 0, 8), ("value", 8, 13)]),
        ("OccultTrackerItem", 96, vec![("occult_name", 80, 20)]),
    ] {
        let found = document
            .schemas
            .iter()
            .filter(|s| s.name == schema)
            .collect::<Vec<_>>();
        if found.len() != 1 || found[0].size != size {
            return Err(format!("Original occult schema {schema} differs"));
        }
        for (name, offset, kind) in cols {
            let c = found[0]
                .columns
                .iter()
                .filter(|c| c.name == name)
                .collect::<Vec<_>>();
            if c.len() != 1 || c[0].offset != offset || c[0].data_type != kind {
                return Err(format!("Original occult column {schema}.{name} differs"));
            }
        }
    }
    let roots = document
        .instances
        .iter()
        .filter_map(|(_, d)| match d {
            D::Object { schema, .. } if schema == ROOT => Some(d),
            _ => None,
        })
        .collect::<Vec<_>>();
    if roots.len() != 1 {
        return Err("Original occult tracker root absent/ambiguous".into());
    }
    vector(field(roots[0], "OCCULT_DATA")?)?
        .iter()
        .map(|row| {
            let D::Object { schema, .. } = row else {
                return Err("Original occult tuple is not an object".into());
            };
            if schema != "OccultDataTuple" {
                return Err("Original occult tuple schema differs".into());
            }
            let D::Signed64(key) = field(row, "key")? else {
                return Err("Original occult key is not Signed64".into());
            };
            let value = field(row, "value")?;
            if !matches!(value,D::Object{schema,..}if schema=="OccultTrackerItem") {
                return Err("Original occult item schema differs".into());
            }
            let D::Unsigned32(hash) = field(value, "occult_name")? else {
                return Err("Original occult name is not a LocKey".into());
            };
            Ok((*key, *hash))
        })
        .collect()
}
impl OccultTrackerSnapshot {
    pub fn load(provider: &Path, cancel: &AtomicBool) -> Result<Self, String> {
        let index = PackageIndex::open(provider).map_err(|e| e.to_string())?;
        let rows = index
            .matching(TRACKER_KEY)
            .filter(|r| !r.deleted())
            .collect::<Vec<_>>();
        if rows.len() != 1 {
            return Err("Original occult tracker fullkey absent/ambiguous".into());
        }
        let row = rows[0];
        let raw = index
            .read_resource(
                row,
                ReadLimits {
                    max_resource_bytes: 16 * 1024 * 1024,
                },
            )
            .map_err(|e| e.to_string())?;
        let pin = SourcePin {
            provider_path: index.path.clone(),
            key: row.key,
            ordinal: row.ordinal,
            index_sha256: format!(
                "{}",
                index
                    .index_sha256
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            ),
            payload_sha256: format!("{:x}", Sha256::digest(&raw)),
        };
        Self::from_source(pin, raw, cancel)
    }
    pub fn from_source(pin: SourcePin, raw: Vec<u8>, cancel: &AtomicBool) -> Result<Self, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Original occult tracker loading cancelled".into());
        }
        if pin.key != TRACKER_KEY || format!("{:x}", Sha256::digest(&raw)) != pin.payload_sha256 {
            return Err("Original occult tracker source key/payload pin differs".into());
        }
        if raw.len() > 16 * 1024 * 1024 {
            return Err("Original occult tracker byte budget exceeded".into());
        }
        let document = parse_simdata(&raw, cancel)?;
        let names = names(&document)?;
        Ok(Self {
            pin,
            original_bytes: raw,
            document,
            names,
        })
    }
    pub(crate) fn name_hash(&self, kind: u32) -> Result<u32, String> {
        self.names
            .iter()
            .find(|(key, _)| *key == i64::from(kind))
            .map(|(_, hash)| *hash)
            .ok_or_else(|| format!("Original occult tracker has no exact menu type {kind}"))
    }

    pub(crate) fn cas_reply(&self, request: &HostRequest) -> Result<V, String> {
        let [V::String(name), V::Number(selector), V::Bool(false)] = request.args.as_slice() else {
            return Err("Original occult tuning requires the synchronous numeric selector".into());
        };
        if request.bridge != HostBridge::CallGameService || name != &request.name
            || !TRACKER_SERVICES.contains(&name.as_str())
            || selector.fract() != 0.0 || !(0.0..=f64::from(i32::MAX)).contains(selector)
        {
            return Err("Original occult tuning selector differs from the installed service".into());
        }
        let kind = *selector as i64;
        let root = self.document.instances.iter().find_map(|(_, value)| {
            matches!(value, D::Object { schema, .. } if schema == ROOT).then_some(value)
        }).ok_or("Original occult tracker root is absent")?;
        let mut selected = None;
        for row in vector(field(root, "OCCULT_DATA")?)? {
            if matches!(field(row, "key")?, D::Signed64(key) if *key == kind) {
                if selected.replace(field(row, "value")?).is_some() {
                    return Err("Original occult tuning key is ambiguous".into());
                }
            }
        }
        let item = selected.ok_or_else(|| format!("Original occult tracker has no CAS tuning for exact type {kind}"))?;

        if name == MIN_AGE_SERVICE {
            return match field(item, "min_age_for_occult_ui")? {
                D::Signed64(age) if (1..=128).contains(age) && (*age as u64).is_power_of_two() => {
                    Ok(V::Number(*age as f64))
                }
                _ => Err("Occult minimum age is outside the source age enum".into()),
            };
        }
        let mut packet = std::collections::BTreeMap::new();
        for key in CAS_LOC_KEYS {
            let D::Unsigned32(hash) = field(item, key)? else {
                return Err(format!("Original occult LocKey {key} is malformed"));
            };
            packet.insert(key.into(), V::Object([("hash".into(), V::Number(f64::from(*hash)))].into()));
        }
        for key in CAS_FLAGS {
            let D::Boolean(value @ (0 | 1)) = field(item, key)? else {
                return Err(format!("Original occult flag {key} is malformed"));
            };
            packet.insert(key.into(), V::Bool(*value == 1));
        }
        Ok(V::Object(packet))
    }
}
/// Native callback ignores the argument; the standalone host additionally
/// refuses selectors outside its verified current Sim context.
pub fn validate_selector(payload: Option<&V>, current_sim_id: u64) -> Result<(), String> {
    match payload {
        None | Some(V::Null | V::Undefined) => Ok(()),
        Some(V::Object(fields))
            if fields.len() == 1
                && fields.get("simId") == Some(&V::String(current_sim_id.to_string())) =>
        {
            Ok(())
        }
        _ => Err("Available-occult selector is not the verified current Sim".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the original installed tracker selected by the QA21 host"]
    fn selected_tracker_supplies_exact_cas_age_and_static_packets() {
        let path = std::env::var_os("EXTERNAL_CAS_OCCULT_TRACKER_PACKAGE")
            .expect("select the retained installed tracker provider");
        let tracker = OccultTrackerSnapshot::load(Path::new(&path), &AtomicBool::new(false)).unwrap();
        let request = |name: &str, selector, asynchronous| HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: name.into(),
            args: vec![V::String(name.into()), selector, V::Bool(asynchronous)],
        };
        for (kind, age) in [(2., 1.), (4., 8.), (8., 8.), (16., 8.), (32., 8.), (64., 8.)] {
            assert_eq!(tracker.cas_reply(&request(MIN_AGE_SERVICE, V::Number(kind), false)), Ok(V::Number(age)));
            let V::Object(row) = tracker.cas_reply(&request(STATIC_SERVICE, V::Number(kind), false)).unwrap() else {
                panic!("expected OccultStaticData constructor object");
            };
            assert_eq!(row.len(), CAS_LOC_KEYS.len() + CAS_FLAGS.len());
            if kind == 4. {
                assert_eq!(row["cas_can_delete_alternative_form"], V::Bool(true));
                assert_eq!(
                    row["cas_base_form_copy_tooltip"],
                    V::Object([("hash".into(), V::Number(4106441616.0))].into()),
                );
            }
        }
        for name in TRACKER_SERVICES {
            for selector in [V::Number(0.), V::Number(1.), V::Number(6.), V::String("4".into())] {
                assert!(tracker.cas_reply(&request(name, selector, false)).is_err());
            }
            assert!(tracker.cas_reply(&request(name, V::Number(4.), true)).is_err());
        }
    }

    #[test]
    fn current_selector_does_not_admit_other_sims_or_unknown_parameters() {
        for p in [
            None,
            Some(V::Null),
            Some(V::Undefined),
            Some(V::Object([("simId".into(), V::String("42".into()))].into())),
        ] {
            assert!(validate_selector(p.as_ref(), 42).is_ok());
        }
        for p in [
            V::String("42".into()),
            V::Number(42.),
            V::Object(Default::default()),
            V::Object([("simId".into(), V::String("43".into()))].into()),
            V::Object([("simId".into(), V::String("042".into()))].into()),
        ] {
            assert!(validate_selector(Some(&p), 42).is_err());
        }
    }
    #[test]
    fn name_lookup_preserves_exact_signed_keys_source_order_and_zero_loc_key() {
        let snapshot = OccultTrackerSnapshot {
            pin: SourcePin {
                provider_path: "own".into(),
                key: TRACKER_KEY,
                ordinal: 0,
                index_sha256: String::new(),
                payload_sha256: String::new(),
            },
            original_bytes: vec![],
            document: DataDocument {
                version: 0,
                schemas: vec![],
                instances: vec![],
                issues: vec![],
            },
            names: vec![(4, 0), (-1, 7), (4, 9), (u32::MAX as i64, 11)],
        };
        assert_eq!(snapshot.name_hash(4).unwrap(), 0);
        assert_eq!(snapshot.name_hash(u32::MAX).unwrap(), 11);
        assert!(snapshot.name_hash(0).is_err());
    }

    #[test]
    #[ignore = "requires caller-selected private original native qualification receipt/providers"]
    fn actual_pinned_sources_match_whole_native_available_occults_callback() {
        let receipt = std::env::var_os("EXTERNAL_CAS_OCCULT_QUALIFICATION")
            .expect("explicit private receipt path");
        let receipt: serde_json::Value =
            serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
        let cancel = AtomicBool::new(false);
        let menu = crate::menus::CasMenuSnapshot::load(
            Path::new(receipt["menu_provider"].as_str().unwrap()),
            &cancel,
        )
        .unwrap();
        let tracker = OccultTrackerSnapshot::load(
            Path::new(receipt["tracker_provider"].as_str().unwrap()),
            &cancel,
        )
        .unwrap();
        assert_eq!(
            menu.pin.payload_sha256,
            receipt["menu_payload_sha256"].as_str().unwrap()
        );
        assert_eq!(
            tracker.pin.payload_sha256,
            receipt["tracker_payload_sha256"].as_str().unwrap()
        );
        fn json(value: &V) -> serde_json::Value {
            match value {
                V::Object(v) => {
                    serde_json::Value::Object(v.iter().map(|(k, v)| (k.clone(), json(v))).collect())
                }
                V::List(v) => serde_json::Value::Array(v.iter().map(json).collect()),
                V::Number(v) => serde_json::json!(*v),
                V::String(v) => serde_json::json!(v),
                _ => panic!("unexpected occult packet type"),
            }
        }
        fn canonical(v: serde_json::Value) -> serde_json::Value {
            match v {
                serde_json::Value::Number(n) => serde_json::json!(n.as_f64().unwrap()),
                serde_json::Value::Array(a) => {
                    serde_json::Value::Array(a.into_iter().map(canonical).collect())
                }
                serde_json::Value::Object(o) => serde_json::Value::Object(
                    o.into_iter().map(|(k, v)| (k, canonical(v))).collect(),
                ),
                other => other,
            }
        }
        for case in receipt["cases"].as_array().unwrap() {
            let c = &case["context"];
            let context = crate::menus::CriterionContext {
                age_gender: c["age_gender"].as_u64().map(|v| v as u32),
                species: c["species"].as_i64().map(|v| v as i32),
                occult_flags: c["occult_flags"].as_u64().map(|v| v as u32),
                active_occult_form: c["active_occult_form"].as_i64().map(|v| v as i32),
                booleans: c["booleans"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_bool().unwrap()))
                    .collect(),
                available_packs: None,
                authorized_asset_packs: Some(
                    c["authorized_asset_packs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_i64().unwrap())
                        .collect(),
                ),
            };
            let actual = menu.available_occults(&context, &tracker).unwrap();
            assert_eq!(
                canonical(json(&actual)),
                canonical(case["packet"].clone()),
                "{}",
                case["label"]
            );
        }
    }
}
