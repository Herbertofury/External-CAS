// SPDX-License-Identifier: GPL-3.0-or-later
//! Original GetPreferenceTuning DTO. The caller resolves every full-TGI winner;
//! retained source bytes and unsupported joins remain visible.
use crate::{HostValue as V, static_data::TropesResource};
use external_cas_assets::ResourceKey;
use external_cas_fidelity::installed::SourcePin;
use external_cas_room::{DataValue as D, parse_simdata};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::AtomicBool,
};

pub const SERVICE: &str = "GetPreferenceTuning";
pub const GLOBAL_KEY: ResourceKey = ResourceKey::new(0x545ac67a, 0x006ca304, 0x4285d0ddd57da451);
pub const GROUP_GROUP: u32 = 0x0090f742;
pub const CATEGORY_GROUP: u32 = 0x0004fc85;
const GLOBAL_SCHEMA: &str = "traits.preference_tuning.PreferenceTuning";
pub struct PreferenceSnapshot {
    pub resources: Vec<TropesResource>,
    pub payload: V,
    pub issues: Vec<String>,
}
fn key(group: u32, id: u64) -> ResourceKey {
    ResourceKey::new(0x545ac67a, group, id)
}
fn object(values: impl IntoIterator<Item = (String, V)>) -> V {
    V::Object(values.into_iter().collect())
}
fn loc(hash: u32) -> V {
    object([("hash".into(), V::Number(f64::from(hash)))])
}
struct Raw<'a> {
    source: &'a TropesResource,
    root: usize,
}
impl<'a> Raw<'a> {
    fn new(source: &'a TropesResource, schema: &str, size: usize) -> Result<Self, String> {
        let schemas = source
            .document
            .schemas
            .iter()
            .filter(|s| s.name == schema)
            .collect::<Vec<_>>();
        if schemas.len() != 1 || schemas[0].size != size {
            return Err(format!("Original preference schema {schema} differs"));
        }
        let names = source
            .document
            .instances
            .iter()
            .filter_map(|(n, d)| matches!(d,D::Object{schema:s,..}if s==schema).then_some(n))
            .collect::<Vec<_>>();
        if names.len() != 1 {
            return Err("Original preference named root absent/ambiguous".into());
        }
        let bytes = &source.original_bytes;
        let take = |at: usize, n: usize| {
            bytes
                .get(at..at.checked_add(n).ok_or("Preference extent overflow")?)
                .ok_or("Truncated preference table")
        };
        let u32at = |at| -> Result<u32, String> {
            Ok(u32::from_le_bytes(take(at, 4)?.try_into().unwrap()))
        };
        let i32at = |at| -> Result<i32, String> {
            Ok(i32::from_le_bytes(take(at, 4)?.try_into().unwrap()))
        };
        let relative = |at: usize| -> Result<usize, String> {
            let d = i32at(at)?;
            if d == i32::MIN {
                return Err("Preference table pointer absent".into());
            }
            usize::try_from(at as i64 + i64::from(d))
                .map_err(|_| "Preference pointer overflow".into())
        };
        let table = relative(8)?;
        let count = u32at(12)? as usize;
        if count > bytes.len() / 28 {
            return Err("Preference table count exceeds source".into());
        }
        let mut found = Vec::new();
        for i in 0..count {
            let at = table + i * 28;
            if i32at(at)? == i32::MIN {
                continue;
            }
            let n = relative(at)?;
            let tail = bytes.get(n..).ok_or("Preference table name extent")?;
            let len = tail
                .iter()
                .take(65537)
                .position(|b| *b == 0)
                .ok_or("Preference table name unterminated")?;
            if &tail[..len] == names[0].as_bytes() {
                if u32at(at + 12)? != 13 || u32at(at + 16)? as usize != size || u32at(at + 24)? != 1
                {
                    return Err("Preference root table layout differs".into());
                }
                found.push(relative(at + 20)?);
            }
        }
        if found.len() != 1 {
            return Err("Preference raw root absent/ambiguous".into());
        }
        take(found[0], size)?;
        let result = Self {
            source,
            root: found[0],
        };
        let columns: &[(&str, usize, u16)] = match schema {
            GLOBAL_SCHEMA => &[
                ("CAS_PREFERENCE_GROUPS", 0, 14),
                ("CAS_PREFERENCE_MOLECULE_EMPTY_TOOLTIP", 12, 20),
                ("CAS_PREFERENCES_CATEGORY_TAB_ICON", 16, 19),
                ("CAS_PREFERENCES_CATEGORY_TAB_ICON_SELECTED", 32, 19),
                ("CAS_PREFERENCES_CATEGORY_TAB_TOOLTIP", 48, 20),
                ("DECORATOR_CAREER_PREFERENCE_CATEGORIES", 52, 14),
                ("MAX_PREFERENCE_WARNING", 60, 20),
                ("PREFERENCE_CAPACITY", 64, 6),
                ("PREFERENCE_SIM_PANEL_EMPTY", 68, 20),
                ("RANDOMIZE_DIAG_TEXT", 72, 20),
                ("RANDOMIZE_DIAG_TITLE", 76, 20),
                ("RANDOMIZE_DIAG_TOOLTIP", 80, 20),
            ],
            "CasPreferenceGroup" => &[
                ("ages", 0, 14),
                ("capacity", 8, 6),
                ("categories", 12, 14),
                ("counter_text", 20, 20),
                ("detailed_description", 24, 20),
                ("dislike_button_text", 28, 20),
                ("header_name", 32, 20),
                ("help_tooltip", 36, 20),
                ("icon", 40, 19),
                ("icon_selected", 56, 19),
                ("items_name_negative", 72, 20),
                ("items_name_negative_header_formatted", 76, 20),
                ("items_name_positive", 80, 20),
                ("items_name_positive_header_formatted", 84, 20),
                ("like_button_text", 88, 20),
                ("name", 92, 20),
                ("none_selected_text", 96, 20),
                ("show_flair", 108, 0),
                ("timeline_label_name", 116, 11),
            ],
            "CasPreferenceCategory" => &[("_display_data", 0, 21)],
            _ => &[],
        };
        for (name, offset, kind) in columns {
            result.column(schema, name, *offset, *kind)?;
        }
        Ok(result)
    }
    fn take(&self, at: usize, n: usize) -> Result<&'a [u8], String> {
        self.source
            .original_bytes
            .get(at..at.checked_add(n).ok_or("Preference byte overflow")?)
            .ok_or_else(|| "Truncated original preference data".into())
    }
    fn u32(&self, at: usize) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(at, 4)?.try_into().unwrap()))
    }
    fn u64(&self, at: usize) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(at, 8)?.try_into().unwrap()))
    }
    fn relative(&self, at: usize) -> Result<Option<usize>, String> {
        let d = self.u32(at)? as i32;
        if d == i32::MIN {
            return Ok(None);
        }
        Ok(Some(
            usize::try_from(at as i64 + i64::from(d)).map_err(|_| "Preference pointer overflow")?,
        ))
    }
    fn vector(&self, at: usize, stride: usize) -> Result<Vec<usize>, String> {
        let n = self.u32(at + 4)? as usize;
        if n == 0 {
            return Ok(vec![]);
        }
        let p = self
            .relative(at)?
            .ok_or("Preference nonempty vector pointer absent")?;
        self.take(
            p,
            n.checked_mul(stride).ok_or("Preference vector overflow")?,
        )?;
        Ok((0..n).map(|i| p + i * stride).collect())
    }
    fn refs(&self, offset: usize) -> Result<Vec<u64>, String> {
        self.vector(self.root + offset, 8)?
            .into_iter()
            .map(|p| self.u64(p))
            .collect()
    }
    fn column(&self, schema: &str, name: &str, offset: usize, typ: u16) -> Result<(), String> {
        let schemas = self
            .source
            .document
            .schemas
            .iter()
            .filter(|s| s.name == schema)
            .collect::<Vec<_>>();
        if schemas.len() != 1 {
            return Err("Preference schema absent/ambiguous".into());
        }
        let c = schemas[0]
            .columns
            .iter()
            .filter(|c| c.name == name)
            .collect::<Vec<_>>();
        if c.len() != 1 || c[0].offset != offset || c[0].data_type != typ {
            return Err(format!(
                "Original preference column {schema}.{name} differs"
            ));
        }
        Ok(())
    }
    fn resource_key(&self, p: usize) -> Result<V, String> {
        Ok(object([
            ("instance".into(), V::String(self.u64(p)?.to_string())),
            ("type".into(), V::Number(f64::from(self.u32(p + 8)?))),
            ("group".into(), V::Number(f64::from(self.u32(p + 12)?))),
        ]))
    }
    fn text(&self, p: usize) -> Result<String, String> {
        let Some(p) = self.relative(p)? else {
            return Ok(String::new());
        };
        let rest = self
            .source
            .original_bytes
            .get(p..)
            .ok_or("Preference string extent")?;
        let n = rest
            .iter()
            .take(65537)
            .position(|b| *b == 0)
            .ok_or("Preference string unterminated")?;
        std::str::from_utf8(&rest[..n])
            .map(str::to_owned)
            .map_err(|_| "Preference string UTF8 differs".into())
    }
}

/// Includes GLOBAL_KEY on every call; then source-ordered group/category refs.
/// The caller loads missing winners and repeats until the closure is complete.
pub fn required_keys(resources: &[TropesResource]) -> Result<BTreeSet<ResourceKey>, String> {
    let mut result = BTreeSet::from([GLOBAL_KEY]);
    let mut seen = BTreeSet::new();
    for source in resources {
        if !seen.insert(source.pin.key) {
            return Err("Duplicate preference resource winner".into());
        }
        if source.pin.key == GLOBAL_KEY {
            let r = Raw::new(source, GLOBAL_SCHEMA, 88)?;
            r.column(GLOBAL_SCHEMA, "CAS_PREFERENCE_GROUPS", 0, 14)?;
            result.extend(
                r.refs(0)?
                    .into_iter()
                    .filter(|i| *i != 0)
                    .map(|i| key(GROUP_GROUP, i)),
            );
        } else if source.pin.key.type_id == 0x545ac67a && source.pin.key.group_id == GROUP_GROUP {
            let r = Raw::new(source, "CasPreferenceGroup", 120)?;
            r.column("CasPreferenceGroup", "categories", 12, 14)?;
            result.extend(
                r.refs(12)?
                    .into_iter()
                    .filter(|i| *i != 0)
                    .map(|i| key(CATEGORY_GROUP, i)),
            );
        } else if source.pin.key.type_id != 0x545ac67a || source.pin.key.group_id != CATEGORY_GROUP
        {
            return Err("Unqualified preference resource key".into());
        }
    }
    Ok(result)
}

fn category(source: &TropesResource) -> Result<V, String> {
    let raw = Raw::new(source, "CasPreferenceCategory", 12)?;
    for (name, offset) in [
        ("instance_display_description", 0),
        ("instance_display_icon", 8),
        ("instance_display_name", 16),
        ("instance_display_secondary_icon", 24),
        ("instance_display_tooltip", 32),
    ] {
        raw.column("OptionalDisplayMixinTunable", name, offset, 21)?;
    }
    let p = raw
        .relative(raw.root)?
        .ok_or("Preference category data absent")?;
    if raw.u32(raw.root + 4)? != 0x3bb04258 {
        return Err("Preference category variant is unsupported; source retained".into());
    }
    let mut values = Vec::new();
    for (name, offset, hash, icon) in [
        ("description", 0, 0x60ba1d0c, false),
        ("icon", 8, 0x190202a5, true),
        ("name", 16, 0x87e76ec3, false),
        ("tooltip", 32, 0x5c574c73, false),
        ("secondary_icon", 24, 0xe15a9d1c, true),
    ] {
        let Some(v) = raw.relative(p + offset)? else {
            continue;
        };
        if raw.u32(p + offset + 4)? != hash {
            continue;
        }
        values.push((
            name.into(),
            if icon {
                raw.resource_key(v)?
            } else {
                loc(raw.u32(v)?)
            },
        ));
    }
    values.push((
        "category_id".into(),
        V::String(source.pin.key.instance_id.to_string()),
    ));
    Ok(object(values))
}
fn group(source: &TropesResource, categories: Vec<V>) -> Result<V, String> {
    let r = Raw::new(source, "CasPreferenceGroup", 120)?;
    let p = r.root;
    let mut values = vec![
        (
            "ages".into(),
            V::List(
                r.refs(0)?
                    .into_iter()
                    .map(|v| V::String(v.to_string()))
                    .collect(),
            ),
        ),
        (
            "capacity".into(),
            V::Number(f64::from(r.u32(p + 8)? as i32)),
        ),
        ("icon".into(), r.resource_key(p + 40)?),
        ("icon_selected".into(), r.resource_key(p + 56)?),
        ("show_flair".into(), V::Bool(r.take(p + 108, 1)?[0] != 0)),
        ("timeline_label_name".into(), V::String(r.text(p + 116)?)),
        (
            "group_id".into(),
            V::String(source.pin.key.instance_id.to_string()),
        ),
        ("categories".into(), V::List(categories)),
    ];
    for (name, o) in [
        ("counter_text", 20),
        ("detailed_description", 24),
        ("dislike_button_text", 28),
        ("header_name", 32),
        ("help_tooltip", 36),
        ("items_name_negative", 72),
        ("items_name_negative_header_formatted", 76),
        ("items_name_positive", 80),
        ("items_name_positive_header_formatted", 84),
        ("like_button_text", 88),
        ("name", 92),
        ("none_selected_text", 96),
    ] {
        values.push((name.into(), loc(r.u32(p + o)?)))
    }
    Ok(object(values))
}
impl PreferenceSnapshot {
    pub fn source_pins(&self) -> Vec<SourcePin> {
        self.resources.iter().map(|r| r.pin.clone()).collect()
    }
    pub fn from_resources(resources: Vec<TropesResource>) -> Result<Self, String> {
        let mut checked = Vec::with_capacity(resources.len());
        let mut total = 0usize;
        for source in resources {
            total = total
                .checked_add(source.original_bytes.len())
                .ok_or("Preference source byte overflow")?;
            if source.original_bytes.len() > 16 * 1024 * 1024 || total > 64 * 1024 * 1024 {
                return Err("Preference source byte budget exceeded".into());
            }
            if format!("{:x}", Sha256::digest(&source.original_bytes)) != source.pin.payload_sha256
            {
                return Err("Preference source payload changed".into());
            }
            if source.pin.index_sha256.len() != 64
                || !source
                    .pin
                    .index_sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit())
            {
                return Err("Preference source index pin is invalid".into());
            }
            let document = parse_simdata(&source.original_bytes, &AtomicBool::new(false))?;
            checked.push(TropesResource {
                pin: source.pin,
                original_bytes: source.original_bytes,
                document,
            });
        }
        let required = required_keys(&checked)?;
        let bykey = checked
            .iter()
            .map(|r| (r.pin.key, r))
            .collect::<BTreeMap<_, _>>();
        for k in &required {
            if !bykey.contains_key(k) {
                return Err(format!("Preference source dependency {k} is unresolved"));
            }
        }
        if checked.len() != required.len() {
            return Err("Preference source graph contains unrelated resources".into());
        }
        let root = bykey
            .get(&GLOBAL_KEY)
            .ok_or("Preference global source absent")?;
        let r = Raw::new(root, GLOBAL_SCHEMA, 88)?;
        let p = r.root;
        let mut groups = Vec::new();
        for id in r.refs(0)? {
            if id == 0 {
                continue;
            }
            let source = bykey[&key(GROUP_GROUP, id)];
            let g = Raw::new(source, "CasPreferenceGroup", 120)?;
            let cats = g
                .refs(12)?
                .into_iter()
                .filter(|i| *i != 0)
                .map(|i| category(bykey[&key(CATEGORY_GROUP, i)]))
                .collect::<Result<Vec<_>, _>>()?;
            if !cats.is_empty() {
                groups.push(group(source, cats)?);
            }
        }
        let mut values = vec![
            (
                "casPreferencesCategoryTabIcon".into(),
                r.resource_key(p + 16)?,
            ),
            (
                "casPreferencesCategoryTabIconSelected".into(),
                r.resource_key(p + 32)?,
            ),
            (
                "preferenceCapacity".into(),
                V::Number(f64::from(r.u32(p + 64)? as i32)),
            ),
            ("preferenceGroups".into(), V::List(groups)),
        ];
        for (name, o) in [
            ("casPreferenceMoleculeEmptyTooltip", 12),
            ("casPreferencesCategoryTabTooltip", 48),
            ("maxPreferenceWarning", 60),
            ("preferenceSimPanelEmpty", 68),
            ("randomizeDiagText", 72),
            ("randomizeDiagTitle", 76),
            ("randomizeDiagTooltip", 80),
        ] {
            values.push((name.into(), loc(r.u32(p + o)?)))
        }
        // Preserve the exact bounded reads of nativeCAB60. These source bytes
        // are not relabeled as resolved category keys. The semantic mismatch
        // remains a visible qualification issue until the factory join closes.
        let decorator = r
            .vector(p + 52, 16)?
            .into_iter()
            .map(|p| r.resource_key(p))
            .collect::<Result<Vec<_>, _>>()?;
        values.push((
            "decoratorCareerPreferenceCategories".into(),
            V::List(decorator),
        ));
        Ok(Self{resources:checked,payload:object(values),issues:vec!["Native decorator category writer uses16-byte keys over source8-byte TableSetReferences; bounded original reads retained, resource-factory semantic join remains unqualified".into()]})
    }
}
pub fn validate_selector(payload: Option<&V>) -> Result<(), String> {
    if matches!(payload, None | Some(V::Null | V::Undefined)) {
        Ok(())
    } else {
        Err("Original preference-tuning service takes no selector".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selectors_and_unresolved_graphs_are_not_source_defaults() {
        for p in [None, Some(V::Null), Some(V::Undefined)] {
            assert!(validate_selector(p.as_ref()).is_ok())
        }
        for p in [
            V::Object(Default::default()),
            V::List(vec![]),
            V::String("1".into()),
            V::Number(0.),
            V::Bool(false),
        ] {
            assert!(validate_selector(Some(&p)).is_err())
        }
        assert_eq!(required_keys(&[]).unwrap(), BTreeSet::from([GLOBAL_KEY]));
        assert!(PreferenceSnapshot::from_resources(vec![]).is_err());
    }
    #[test]
    fn invalid_raw_and_schema_are_rejected_before_projection() {
        let raw = vec![0; 96];
        let source = TropesResource {
            pin: SourcePin {
                provider_path: "own.package".into(),
                key: GLOBAL_KEY,
                ordinal: 0,
                index_sha256: "12".repeat(32),
                payload_sha256: format!("{:x}", Sha256::digest(&raw)),
            },
            original_bytes: raw,
            document: external_cas_room::DataDocument {
                version: 0x101,
                schemas: vec![],
                instances: vec![],
                issues: vec![],
            },
        };
        assert!(Raw::new(&source, GLOBAL_SCHEMA, 88).is_err());
        assert!(PreferenceSnapshot::from_resources(vec![source]).is_err());
    }
    #[test]
    #[ignore = "requires private original native preference qualification receipt and pinned raw snapshots"]
    fn actual_sources_match_whole_native_preference_tuning_callback() {
        let file = std::env::var_os("EXTERNAL_CAS_PREFERENCE_QUALIFICATION")
            .expect("explicit private receipt path");
        let receipt: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let mut sources = Vec::new();
        for row in receipt["resources"].as_array().unwrap() {
            let pin: SourcePin = serde_json::from_value(row["pin"].clone()).unwrap();
            let raw = std::fs::read(row["raw_file"].as_str().unwrap()).unwrap();
            let document = parse_simdata(&raw, &AtomicBool::new(false)).unwrap();
            sources.push(TropesResource {
                pin,
                original_bytes: raw,
                document,
            });
        }
        let snapshot = PreferenceSnapshot::from_resources(sources).unwrap();
        fn json(v: &V) -> serde_json::Value {
            match v {
                V::Object(o) => {
                    serde_json::Value::Object(o.iter().map(|(k, v)| (k.clone(), json(v))).collect())
                }
                V::List(a) => serde_json::Value::Array(a.iter().map(json).collect()),
                V::Number(n) => serde_json::json!(*n),
                V::Bool(b) => serde_json::json!(*b),
                V::String(s) => serde_json::json!(s),
                V::Null => serde_json::Value::Null,
                _ => panic!("unexpected native preference type"),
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
        assert_eq!(
            canonical(json(&snapshot.payload)),
            canonical(receipt["native_packet"].clone())
        );
    }
}
