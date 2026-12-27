// SPDX-License-Identifier: GPL-3.0-or-later
//! Original GetTraitGroups read packet from one explicitly resolved, retained
//! Client_TagsTraitGroupMetadata source. No authored groups/icons/translations.
use crate::{library::SourcePin, sim_info_ui::UiSourceResource};
use external_cas_assets::{Catalog, ReadLimits, ResourceKey};
use external_cas_room::{DataDocument, DataValue as D};
use external_cas_source_ui::HostValue as V;
use std::sync::atomic::{AtomicBool, Ordering};
pub const KEY: ResourceKey = ResourceKey::new(0x545ac67a, 0x003e4215, 0x064006db6c544576);
pub const SERVICE: &str = "GetTraitGroups";
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Original trait groups cancelled".into())
    } else {
        Ok(())
    }
}
fn field<'a>(value: &'a D, name: &str) -> Result<&'a D, String> {
    value
        .field(name)?
        .ok_or_else(|| format!("Original trait-group field {name} absent"))
}
fn schema(
    doc: &DataDocument,
    name: &str,
    size: usize,
    columns: &[(&str, usize, u16)],
) -> Result<(), String> {
    let schemas = doc
        .schemas
        .iter()
        .filter(|s| s.name == name)
        .collect::<Vec<_>>();
    let [source] = schemas.as_slice() else {
        return Err(format!(
            "Original trait-group schema {name} absent/ambiguous"
        ));
    };
    if source.size != size {
        return Err(format!("Original trait-group schema {name} size differs"));
    }
    for &(name, offset, kind) in columns {
        let fields = source
            .columns
            .iter()
            .filter(|c| c.name == name)
            .collect::<Vec<_>>();
        if fields.len() != 1 || fields[0].offset != offset || fields[0].data_type != kind {
            return Err(format!("Original trait-group column {name} layout differs"));
        }
    }
    Ok(())
}
fn object(fields: impl IntoIterator<Item = (&'static str, V)>) -> V {
    V::Object(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    )
}
fn loc(value: &D) -> Result<V, String> {
    let D::Unsigned32(hash) = value else {
        return Err("Original trait-group LocKey is not UInt32".into());
    };
    Ok(object([("hash", V::Number(f64::from(*hash)))]))
}
fn icon(raw: &[u8], value: &D) -> Result<V, String> {
    let D::Opaque {
        data_type: 19,
        source_offset,
        bytes,
    } = value
    else {
        return Err("Original trait-group icon is not a ResourceKey".into());
    };
    let end = source_offset
        .checked_add(16)
        .ok_or("Trait-group icon extent overflow")?;
    let source = raw
        .get(*source_offset..end)
        .ok_or("Trait-group icon outside original source")?;
    if bytes.len() != 16 || source != bytes {
        return Err("Trait-group icon differs from retained source".into());
    }
    Ok(object([
        (
            "instance",
            V::String(u64::from_le_bytes(source[..8].try_into().unwrap()).to_string()),
        ),
        (
            "type",
            V::Number(f64::from(u32::from_le_bytes(
                source[8..12].try_into().unwrap(),
            ))),
        ),
        (
            "group",
            V::Number(f64::from(u32::from_le_bytes(
                source[12..16].try_into().unwrap(),
            ))),
        ),
    ]))
}
/// Native42E400 walks the serialized map in source order. It narrows key_tag
/// to UInt32 (original DA6BD0) and does not sort by the retained DisplayIndex.
pub fn project(doc: &DataDocument, raw: &[u8], cancel: &AtomicBool) -> Result<V, String> {
    check(cancel)?;
    schema(
        doc,
        "Client_TagsTraitGroupMetadata",
        8,
        &[("tags_to_metadata_map", 0, 14)],
    )?;
    schema(
        doc,
        "Client_TagsTraitGroupMetadata.MapEntry",
        16,
        &[("key_tag", 0, 8), ("value_metadatatuple", 8, 13)],
    )?;
    schema(
        doc,
        "Client_TagsTraitGroupMetadata.MetadataValue",
        48,
        &[
            ("TagLocalizedName", 0, 20),
            ("TagLocalizedTitle", 4, 20),
            ("Icon", 8, 19),
            ("IconSelect", 24, 19),
            ("DisplayIndex", 40, 10),
        ],
    )?;
    let roots = doc
        .instances
        .iter()
        .filter_map(|(_, v)| {
            matches!(v,D::Object{schema,..}if schema=="Client_TagsTraitGroupMetadata").then_some(v)
        })
        .collect::<Vec<_>>();
    let [root] = roots.as_slice() else {
        return Err("Original trait-group root absent/ambiguous".into());
    };
    let D::Vector(rows) = field(root, "tags_to_metadata_map")? else {
        return Err("Original trait-group map is not a vector".into());
    };
    if rows.len() > 256 {
        return Err("Original trait groups exceed this editor's bounded projection".into());
    }
    let mut output = Vec::with_capacity(rows.len());
    for row in rows {
        check(cancel)?;
        let D::Signed64(tag) = field(row, "key_tag")? else {
            return Err("Original trait-group tag is not Signed64".into());
        };
        let value = field(row, "value_metadatatuple")?;
        output.push(object([
            ("groupId", V::Number(f64::from(*tag as u32))),
            ("title", loc(field(value, "TagLocalizedTitle")?)?),
            ("description", loc(field(value, "TagLocalizedName")?)?),
            ("icon", icon(raw, field(value, "Icon")?)?),
            ("icon_selected", icon(raw, field(value, "IconSelect")?)?),
        ]));
    }
    Ok(V::List(output))
}
/// Runs only on the native preparation worker. Its caller merges the exact pin
/// and revalidates complete source membership/epochs before editable Ready.
pub fn load<'a>(
    catalog: &'a Catalog,
    policy: &external_cas_scene::ScopePolicy<'a>,
    cancel: &AtomicBool,
) -> Result<UiSourceResource, String> {
    check(cancel)?;
    let decision = policy.resolve_key(KEY);
    let selected = decision.selected.ok_or_else(|| {
        format!(
            "Original trait-group provider unresolved: {:?}",
            decision.state
        )
    })?;
    let (package, entry) = catalog
        .provider(selected)
        .ok_or("Original trait-group provider disappeared")?;
    if entry.key != KEY || entry.deleted() {
        return Err("Original trait-group key changed/deleted".into());
    }
    let raw = package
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
    let document = external_cas_room::parse_simdata(&raw, cancel)?;
    project(&document, &raw, cancel)?;
    let pin = SourcePin {
        key: KEY.to_string(),
        provider_path: package.path.clone(),
        ordinal: entry.ordinal,
        index_sha256: crate::hash_string(&package.index_sha256),
        payload_sha256: external_cas_tray::sha256(&raw),
    };
    Ok(UiSourceResource {
        pin,
        original_bytes: raw,
        document,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires explicit authorized original trait-group source and native oracle"]
    fn actual_original_packet_equals_native_and_independent_reader() {
        let raw = std::fs::read(std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_GROUPS_SOURCE").unwrap())
            .unwrap();
        let oracle: serde_json::Value = serde_json::from_slice(
            &std::fs::read(std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_GROUPS_ORACLE").unwrap())
                .unwrap(),
        )
        .unwrap();
        let doc = external_cas_room::parse_simdata(&raw, &AtomicBool::new(false)).unwrap();
        let actual = project(&doc, &raw, &AtomicBool::new(false)).unwrap();
        fn literal(value: &serde_json::Value) -> V {
            match value {
                serde_json::Value::Number(number) => V::Number(number.as_f64().unwrap()),
                serde_json::Value::String(value) => V::String(value.clone()),
                serde_json::Value::Bool(value) => V::Bool(*value),
                serde_json::Value::Array(values) => V::List(values.iter().map(literal).collect()),
                serde_json::Value::Object(fields) => V::Object(
                    fields
                        .iter()
                        .map(|(key, value)| (key.clone(), literal(value)))
                        .collect(),
                ),
                serde_json::Value::Null => V::Null,
            }
        }
        assert_eq!(actual, literal(&oracle["actual"]["payload"]));
        assert!(project(&doc, &raw, &AtomicBool::new(true)).is_err());
        let mut broken = doc.clone();
        broken.schemas[0].size += 1;
        assert!(project(&broken, &raw, &AtomicBool::new(false)).is_err());
        let mut broken = raw.clone();
        let at = match &doc.instances[0].1 {
            D::Object { .. } => {
                let D::Vector(rows) = field(&doc.instances[0].1, "tags_to_metadata_map").unwrap()
                else {
                    panic!()
                };
                let D::Opaque { source_offset, .. } =
                    field(field(&rows[0], "value_metadatatuple").unwrap(), "Icon").unwrap()
                else {
                    panic!()
                };
                *source_offset
            }
            _ => panic!(),
        };
        broken[at] ^= 1;
        assert!(project(&doc, &broken, &AtomicBool::new(false)).is_err());
    }
    #[test]
    fn icon_projection_preserves_full_width_and_rejects_unpinned_extents() {
        let mut raw = u64::MAX.to_le_bytes().to_vec();
        raw.extend(u32::MAX.to_le_bytes());
        raw.extend(0x80000000u32.to_le_bytes());
        let value = D::Opaque {
            data_type: 19,
            source_offset: 0,
            bytes: raw.clone(),
        };
        let V::Object(packet) = icon(&raw, &value).unwrap() else {
            panic!()
        };
        assert_eq!(packet["instance"], V::String(u64::MAX.to_string()));
        assert_eq!(packet["type"], V::Number(f64::from(u32::MAX)));
        assert_eq!(packet["group"], V::Number(f64::from(0x80000000u32)));
        assert!(icon(&raw[..15], &value).is_err());
        assert!(loc(&D::Signed64(0)).is_err());
    }
}
