// SPDX-License-Identifier: GPL-3.0-or-later
//! Original `CasGetSkinToneTypesData` packet from selected, installed CASTuning.
//! Native producer 4237D0 reads the 48-byte `CasSkinToneTypesEntry` rows; it
//! does not classify TONE resources or manufacture localized category text.
use crate::library::SourcePin;
use external_cas_assets::{Catalog, ReadLimits, ResourceKey};
use external_cas_room::{DataDocument, DataValue as D, parse_simdata};
use external_cas_scene::ScopePolicy;
use external_cas_source_ui::HostValue as V;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

pub const RESOURCE_KEY: ResourceKey = ResourceKey::new(0x545ac67a, 0x006ca304, 0x5e2c8d43e4f3df6c);
pub const SERVICE_NAME: &str = "CasGetSkinToneTypesData";

#[derive(Clone, Debug, Serialize)]
pub struct SkinToneType {
    pub skintone_type: i64,
    pub icon: ResourceKey,
    pub icon_selected: ResourceKey,
    pub tooltip: u32,
}

#[derive(Clone, Serialize)]
pub struct SkinToneSnapshot {
    pub pin: SourcePin,
    /// Complete original source, including every unprojected field.
    pub original_bytes: Vec<u8>,
    pub document: DataDocument,
    /// Source order and duplicate/unknown IDs are retained exactly.
    pub rows: Vec<SkinToneType>,
    #[serde(skip)]
    pub payload: V,
    pub payload_json: serde_json::Value,
}

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Skin-tone UI source projection cancelled".into())
    } else {
        Ok(())
    }
}
fn field<'a>(value: &'a D, name: &str) -> Result<&'a D, String> {
    value
        .field(name)?
        .ok_or_else(|| format!("Skin-tone source field {name} absent"))
}
fn schema(
    document: &DataDocument,
    name: &str,
    size: usize,
    columns: &[(&str, usize, u16)],
) -> Result<(), String> {
    let found = document
        .schemas
        .iter()
        .filter(|s| s.name == name)
        .collect::<Vec<_>>();
    let [source] = found.as_slice() else {
        return Err(format!(
            "Skin-tone source schema {name} absent or ambiguous"
        ));
    };
    if source.size != size {
        return Err(format!(
            "Skin-tone source schema {name} extent differs from native registration"
        ));
    }
    for &(name, offset, typ) in columns {
        let found = source
            .columns
            .iter()
            .filter(|c| c.name == name)
            .collect::<Vec<_>>();
        if found.len() != 1 || found[0].offset != offset || found[0].data_type != typ {
            return Err(format!(
                "Skin-tone source field {name} differs from native registration"
            ));
        }
    }
    Ok(())
}
fn resource_key(raw: &[u8], value: &D) -> Result<ResourceKey, String> {
    let D::Opaque {
        data_type: 19,
        source_offset,
        bytes,
    } = value
    else {
        return Err("Skin-tone icon is not a native resource key".into());
    };
    let source = raw
        .get(
            *source_offset
                ..source_offset
                    .checked_add(16)
                    .ok_or("Skin-tone icon extent overflow")?,
        )
        .ok_or("Skin-tone icon is outside retained bytes")?;
    if bytes.len() != 16 || source != bytes {
        return Err("Skin-tone icon bytes differ from retained source".into());
    }
    Ok(ResourceKey::new(
        u32::from_le_bytes(source[8..12].try_into().unwrap()),
        u32::from_le_bytes(source[12..16].try_into().unwrap()),
        u64::from_le_bytes(source[..8].try_into().unwrap()),
    ))
}
fn key_value(key: ResourceKey) -> V {
    // Original DA69A0 emits decimal UInt64 string plus UInt32 type/group.
    V::Object(BTreeMap::from([
        ("instance".into(), V::String(key.instance_id.to_string())),
        ("type".into(), V::Number(f64::from(key.type_id))),
        ("group".into(), V::Number(f64::from(key.group_id))),
    ]))
}
fn project(
    document: &DataDocument,
    raw: &[u8],
    cancel: &AtomicBool,
) -> Result<(Vec<SkinToneType>, V), String> {
    check(cancel)?;
    schema(
        document,
        "cas.cas_tuning.CASTuning",
        56,
        &[("CAS_SKINTONE_TYPE_FILTERS", 32, 14)],
    )?;
    schema(
        document,
        "CasSkinToneTypesEntry",
        48,
        &[
            ("icon", 0, 19),
            ("icon_selected", 16, 19),
            ("skintone_type", 32, 8),
            ("tooltip", 40, 20),
        ],
    )?;
    let roots = document.instances.iter().filter(|(_, value)| matches!(value, D::Object { schema, .. } if schema == "cas.cas_tuning.CASTuning")).collect::<Vec<_>>();
    let [(_, root)] = roots.as_slice() else {
        return Err("Skin-tone CASTuning instance absent or ambiguous".into());
    };
    let D::Vector(entries) = field(root, "CAS_SKINTONE_TYPE_FILTERS")? else {
        return Err("Skin-tone types are not a source vector".into());
    };
    let mut rows = Vec::with_capacity(entries.len());
    let mut values = Vec::with_capacity(entries.len());
    for entry in entries {
        check(cancel)?;
        if !matches!(entry, D::Object { schema, .. } if schema == "CasSkinToneTypesEntry") {
            return Err("Skin-tone entry source schema differs".into());
        }
        let D::Signed64(skintone_type) = field(entry, "skintone_type")? else {
            return Err("Skin-tone type is not a native Signed64".into());
        };
        let D::Unsigned32(tooltip) = field(entry, "tooltip")? else {
            return Err("Skin-tone tooltip is not a native LocKey".into());
        };
        let row = SkinToneType {
            skintone_type: *skintone_type,
            icon: resource_key(raw, field(entry, "icon")?)?,
            icon_selected: resource_key(raw, field(entry, "icon_selected")?)?,
            tooltip: *tooltip,
        };
        values.push(V::Object(BTreeMap::from([
            // Original 423898 calls DA6E60, preserving the entire signed64 ID.
            (
                "skintone_type".into(),
                V::String(row.skintone_type.to_string()),
            ),
            ("icon".into(), key_value(row.icon)),
            ("icon_selected".into(), key_value(row.icon_selected)),
            (
                "tooltip".into(),
                V::Object(BTreeMap::from([(
                    "hash".into(),
                    V::Number(f64::from(row.tooltip)),
                )])),
            ),
        ])));
        rows.push(row);
    }
    check(cancel)?;
    Ok((
        rows,
        V::Object(BTreeMap::from([("skinToneTypes".into(), V::List(values))])),
    ))
}
impl SkinToneSnapshot {
    /// Project an already authenticated selected resource. This preserves its
    /// source pin; the enclosing worker must merge it into final validation.
    pub fn from_source(
        pin: SourcePin,
        original_bytes: Vec<u8>,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        check(cancel)?;
        let key: ResourceKey = pin
            .key
            .parse()
            .map_err(|e: external_cas_assets::Error| e.to_string())?;
        if key != RESOURCE_KEY {
            return Err("Skin-tone UI source has the wrong full resource identity".into());
        }
        if external_cas_tray::sha256(&original_bytes) != pin.payload_sha256 {
            return Err("Skin-tone UI source bytes differ from their pin".into());
        }
        let document = parse_simdata(&original_bytes, cancel)?;
        let (rows, payload) = project(&document, &original_bytes, cancel)?;
        let payload_json = crate::sim_info_ui::json(&payload);
        check(cancel)?;
        Ok(Self {
            pin,
            original_bytes,
            document,
            rows,
            payload,
            payload_json,
        })
    }
    pub fn reply(&self, name: &str, cancel: &AtomicBool) -> Option<Result<V, String>> {
        (name == SERVICE_NAME).then(|| {
            check(cancel)?;
            Ok(self.payload.clone())
        })
    }
}

/// Worker-only selected-provider read. All returned pins require the existing
/// final scope/catalog/payload freshness guards before publication to the UI.
pub(crate) fn load_scoped<'a>(
    catalog: &'a Catalog,
    policy: &ScopePolicy<'a>,
    cancel: &AtomicBool,
) -> Result<SkinToneSnapshot, String> {
    check(cancel)?;
    if !policy.coverage.unindexed_paths.is_empty()
        || policy.coverage.unqualified_config_directives != 0
    {
        return Err("Configured inventory incomplete; skin-tone UI tuning withheld".into());
    }
    let decision = policy.resolve_key(RESOURCE_KEY);
    let provider = decision
        .selected
        .ok_or_else(|| format!("Skin-tone UI source unresolved: {:?}", decision.state))?;
    let (index, entry) = catalog
        .provider(provider)
        .ok_or("Selected skin-tone UI provider disappeared")?;
    if entry.key != RESOURCE_KEY || entry.deleted() {
        return Err("Selected skin-tone UI source identity changed/deleted".into());
    }
    let original_bytes = index
        .reader_cancellable(cancel)
        .map_err(|e| e.to_string())?
        .read_resource_cancellable(
            entry,
            ReadLimits {
                max_resource_bytes: 16 * 1024 * 1024,
            },
            cancel,
        )
        .map_err(|e| e.to_string())?;
    let pin = SourcePin {
        key: RESOURCE_KEY.to_string(),
        provider_path: index.path.clone(),
        ordinal: entry.ordinal,
        index_sha256: crate::hash_string(&index.index_sha256),
        payload_sha256: external_cas_tray::sha256(&original_bytes),
    };
    SkinToneSnapshot::from_source(pin, original_bytes, cancel)
}

pub(crate) struct UnqualifiedSkin {pending:crate::ui_source_epoch::Candidate<SkinToneSnapshot>}
impl UnqualifiedSkin {
    pub(crate) fn qualify(self,seal:&crate::ui_source_epoch::Seal,cancel:&AtomicBool)->Result<SkinToneSnapshot,String>{self.pending.qualify(seal,cancel)}
}
pub(crate) fn stage(preparation:&crate::ui_source_epoch::Preparation<'_>,cancel:&AtomicBool)->Result<UnqualifiedSkin,String>{
    let snapshot=load_scoped(preparation.catalog(),preparation.policy(),cancel)?;
    Ok(UnqualifiedSkin{pending:preparation.bind_candidate(snapshot)})
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_room::{DataColumn, DataSchema};
    fn fixture() -> (Vec<u8>, DataDocument) {
        let mut raw = Vec::new();
        for key in [
            ResourceKey::new(0x00b2d882, 0, u64::MAX),
            ResourceKey::new(0xffffffff, 0xabcdef01, 9007199254740993),
        ] {
            raw.extend_from_slice(&key.instance_id.to_le_bytes());
            raw.extend_from_slice(&key.type_id.to_le_bytes());
            raw.extend_from_slice(&key.group_id.to_le_bytes());
        }
        let entry = D::Object {
            schema: "CasSkinToneTypesEntry".into(),
            schema_hash: 2415306217,
            fields: vec![
                (
                    "icon".into(),
                    D::Opaque {
                        data_type: 19,
                        source_offset: 0,
                        bytes: raw[..16].to_vec(),
                    },
                ),
                (
                    "icon_selected".into(),
                    D::Opaque {
                        data_type: 19,
                        source_offset: 16,
                        bytes: raw[16..].to_vec(),
                    },
                ),
                ("skintone_type".into(), D::Signed64(i64::MIN)),
                ("tooltip".into(), D::Unsigned32(u32::MAX)),
                ("future_field".into(), D::Unsigned64(u64::MAX)),
            ],
        };
        let make_schema = |name: &str, size, columns: &[(&str, usize, u16)]| DataSchema {
            name: name.into(),
            size,
            hash: 0,
            columns: columns
                .iter()
                .map(|&(name, offset, data_type)| DataColumn {
                    name: name.into(),
                    offset,
                    data_type,
                    flags: 0,
                })
                .collect(),
        };
        (
            raw,
            DataDocument {
                version: 257,
                schemas: vec![
                    make_schema(
                        "cas.cas_tuning.CASTuning",
                        56,
                        &[("CAS_SKINTONE_TYPE_FILTERS", 32, 14)],
                    ),
                    make_schema(
                        "CasSkinToneTypesEntry",
                        48,
                        &[
                            ("icon", 0, 19),
                            ("icon_selected", 16, 19),
                            ("skintone_type", 32, 8),
                            ("tooltip", 40, 20),
                        ],
                    ),
                ],
                instances: vec![(
                    "own fixture".into(),
                    D::Object {
                        schema: "cas.cas_tuning.CASTuning".into(),
                        schema_hash: 3798495551,
                        fields: vec![(
                            "CAS_SKINTONE_TYPE_FILTERS".into(),
                            D::Vector(vec![entry.clone(), entry]),
                        )],
                    },
                )],
                issues: vec!["future field retained".into()],
            },
        )
    }
    fn entry_mut(document: &mut DataDocument) -> &mut Vec<(String, D)> {
        let D::Object { fields, .. } = &mut document.instances[0].1 else {
            panic!()
        };
        let D::Vector(rows) = &mut fields[0].1 else {
            panic!()
        };
        let D::Object { fields, .. } = &mut rows[0] else {
            panic!()
        };
        fields
    }
    #[test]
    fn original_packet_preserves_full_width_values_order_and_unknown_data() {
        let (raw, document) = fixture();
        let retained = serde_json::to_vec(&document).unwrap();
        let (rows, value) = project(&document, &raw, &AtomicBool::new(false)).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].skintone_type, i64::MIN);
        assert_eq!(rows[0].icon.instance_id, u64::MAX);
        let value = crate::sim_info_ui::json(&value);
        assert_eq!(
            value["skinToneTypes"][0]["skintone_type"],
            i64::MIN.to_string()
        );
        assert_eq!(
            value["skinToneTypes"][0]["icon"]["instance"],
            u64::MAX.to_string()
        );
        assert_eq!(
            value["skinToneTypes"][0]["icon_selected"]["instance"],
            "9007199254740993"
        );
        assert_eq!(
            value["skinToneTypes"][0]["icon_selected"]["type"].as_f64(),
            Some(f64::from(u32::MAX))
        );
        assert_eq!(
            value["skinToneTypes"][0]["tooltip"]["hash"].as_f64(),
            Some(f64::from(u32::MAX))
        );
        assert_eq!(value["skinToneTypes"][0], value["skinToneTypes"][1]);
        assert_eq!(serde_json::to_vec(&document).unwrap(), retained);
        assert!(project(&document, &raw, &AtomicBool::new(true)).is_err());
    }
    #[test]
    fn changed_schema_cells_and_ambiguous_fields_are_refused() {
        let (raw, original) = fixture();
        let mut document = original.clone();
        document.schemas[1].columns[0].offset = 4;
        assert!(project(&document, &raw, &AtomicBool::new(false)).is_err());
        let mut document = original.clone();
        document.schemas.push(document.schemas[1].clone());
        assert!(project(&document, &raw, &AtomicBool::new(false)).is_err());
        let mut document = original.clone();
        let fields = entry_mut(&mut document);
        fields.push(fields[2].clone());
        assert!(project(&document, &raw, &AtomicBool::new(false)).is_err());
        let mut document = original.clone();
        entry_mut(&mut document)[2].1 = D::Unsigned64(0);
        assert!(project(&document, &raw, &AtomicBool::new(false)).is_err());
        let mut changed = raw.clone();
        changed[0] ^= 1;
        assert!(project(&original, &changed, &AtomicBool::new(false)).is_err());
        assert!(project(&original, &raw[..16], &AtomicBool::new(false)).is_err());
    }
    #[test]
    fn source_pin_and_cancellation_are_required_before_projection() {
        let pin = SourcePin {
            key: RESOURCE_KEY.to_string(),
            provider_path: "own-fixture.package".into(),
            ordinal: 0,
            index_sha256: "00".repeat(32),
            payload_sha256: external_cas_tray::sha256(&[1, 2]),
        };
        assert!(
            SkinToneSnapshot::from_source(pin.clone(), vec![1, 2], &AtomicBool::new(true))
                .unwrap_err_text()
                .contains("cancelled")
        );
        assert!(
            SkinToneSnapshot::from_source(pin.clone(), vec![1, 3], &AtomicBool::new(false))
                .unwrap_err_text()
                .contains("pin")
        );
        let mut wrong = pin;
        wrong.key = ResourceKey::new(0x545ac67a, 0, RESOURCE_KEY.instance_id).to_string();
        assert!(
            SkinToneSnapshot::from_source(wrong, vec![1, 2], &AtomicBool::new(false))
                .unwrap_err_text()
                .contains("identity")
        );
    }
    // Result::unwrap_err needs Debug for the retained HostValue snapshot; keep
    // the production snapshot's representation independent of that test need.
    trait ErrorText {
        fn unwrap_err_text(self) -> String;
    }
    impl ErrorText for Result<SkinToneSnapshot, String> {
        fn unwrap_err_text(self) -> String {
            match self {
                Err(error) => error,
                Ok(_) => panic!("Expected source refusal"),
            }
        }
    }

    #[test]
    #[ignore = "Requires explicitly supplied private installed-source fixture paths"]
    fn private_actual_installed_castuning_projection() {
        let source = std::env::var_os("EXTERNAL_CAS_PRIVATE_SKIN_TONE_SOURCE")
            .expect("private source metadata path");
        let raw = std::env::var_os("EXTERNAL_CAS_PRIVATE_SKIN_TONE_RAW")
            .expect("private source raw path");
        let output = std::env::var_os("EXTERNAL_CAS_PRIVATE_SKIN_TONE_RECEIPT")
            .expect("private receipt path");
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(source).unwrap()).unwrap();
        let pin = SourcePin {
            key: metadata["key"].as_str().unwrap().into(),
            provider_path: metadata["provider"].as_str().unwrap().into(),
            ordinal: metadata["ordinal"].as_u64().unwrap() as u32,
            index_sha256: metadata["index_sha256"].as_str().unwrap().into(),
            payload_sha256: metadata["payload_sha256"].as_str().unwrap().into(),
        };
        let raw = std::fs::read(raw).unwrap();
        let snapshot = SkinToneSnapshot::from_source(pin, raw.clone(), &AtomicBool::new(false))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            snapshot
                .rows
                .iter()
                .map(|row| row.skintone_type)
                .collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(snapshot.original_bytes, raw);
        assert!(
            snapshot
                .reply(SERVICE_NAME, &AtomicBool::new(false))
                .unwrap()
                .is_ok()
        );
        assert!(
            snapshot
                .reply(SERVICE_NAME, &AtomicBool::new(true))
                .unwrap()
                .is_err()
        );
        assert!(
            snapshot
                .reply("UnrelatedService", &AtomicBool::new(false))
                .is_none()
        );
        let summary = serde_json::json!({ "private": true, "pin": snapshot.pin, "rows": snapshot.rows, "payload": snapshot.payload_json, "original_bytes_preserved": true, "native_producer_rva": "4237D0", "native_row_schema_registration": "16084C4", "game_contacted": false });
        std::fs::write(output, serde_json::to_vec_pretty(&summary).unwrap()).unwrap();
    }
}
