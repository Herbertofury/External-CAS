// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure original GenderOptions DTO projection from the already selected
//! Client_CASTuning document. The caller retains the exact source pin/bytes.
//! Selection and trait mutation are not inferred or performed here.
use crate::HostValue as V;
use external_cas_room::{DataDocument, DataValue as D};

fn field<'a>(value: &'a D, name: &str) -> Result<&'a D, String> {
    value
        .field(name)?
        .ok_or_else(|| format!("Original gender-option field {name} absent"))
}
fn vector(value: &D) -> Result<&[D], String> {
    match value {
        D::Vector(values) => Ok(values),
        _ => Err("Original gender-option vector schema differs".into()),
    }
}
fn signed(value: &D) -> Result<V, String> {
    match value {
        D::Signed64(value) => Ok(V::String(value.to_string())),
        _ => Err("Original gender-option enum is not Signed64".into()),
    }
}
fn ids(value: &D) -> Result<V, String> {
    Ok(V::List(
        vector(value)?
            .iter()
            .map(|value| match value {
                D::Unsigned64(value) => Ok(V::String(value.to_string())),
                _ => Err("Original gender-option trait reference is not UInt64".into()),
            })
            .collect::<Result<_, String>>()?,
    ))
}
fn object(values: impl IntoIterator<Item = (&'static str, V)>) -> V {
    V::Object(values.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn loc(value: &D) -> Result<V, String> {
    match value {
        D::Unsigned32(hash) => Ok(object([("hash", V::Number(f64::from(*hash)))])),
        _ => Err("Original gender-option LocKey schema differs".into()),
    }
}
fn column(
    doc: &DataDocument,
    schema: &str,
    size: usize,
    name: &str,
    offset: usize,
    kind: u16,
) -> Result<(), String> {
    let schemas = doc
        .schemas
        .iter()
        .filter(|s| s.name == schema)
        .collect::<Vec<_>>();
    if schemas.len() != 1 || schemas[0].size != size {
        return Err(format!("Original gender-option schema {schema} differs"));
    }
    let columns = schemas[0]
        .columns
        .iter()
        .filter(|c| c.name == name)
        .collect::<Vec<_>>();
    if columns.len() != 1 || columns[0].offset != offset || columns[0].data_type != kind {
        return Err(format!(
            "Original gender-option column {schema}.{name} differs"
        ));
    }
    Ok(())
}
/// Native422F60 marshals the currently selected Client_CASTuning profile, not
/// the unrelated global `cas.cas_tuning.CASTuning` menu resource. The app must
/// use the same verified species/occult-selected profile as its character.
pub fn project(doc: &DataDocument) -> Result<V, String> {
    for (schema, size, columns) in [
        (
            "Client_CASTuning",
            68,
            vec![
                ("GenderOptionsTitle", 40, 20),
                ("GenderOptionsList", 44, 14),
            ],
        ),
        (
            "Client_CASTuning.GenderOptionsListTuple",
            24,
            vec![
                ("GenderOptionsNameList", 0, 14),
                ("GenderOptionValues", 8, 14),
                ("CASSimCustomizationOptionType", 16, 8),
            ],
        ),
        (
            "Client_CASTuning.GenderOptionNameTuple",
            24,
            vec![("OptionName", 0, 20), ("Age", 8, 8), ("Tooltip", 16, 20)],
        ),
        (
            "Client_CASTuning.GenderOptionValueTuple",
            28,
            vec![
                ("ValueTraitList", 0, 14),
                ("ValueName", 8, 20),
                ("MaleDefault", 12, 0),
                ("FemaleDefault", 13, 0),
                ("UnselectedValueTraitList", 16, 14),
                ("UnselectedMaleDefault", 24, 0),
                ("UnselectedFemaleDefault", 25, 0),
            ],
        ),
    ] {
        for (name, offset, kind) in columns {
            column(doc, schema, size, name, offset, kind)?;
        }
    }
    let roots = doc
        .instances
        .iter()
        .filter_map(|(_, value)| match value {
            D::Object { schema, .. } if schema == "Client_CASTuning" => Some(value),
            _ => None,
        })
        .collect::<Vec<_>>();
    if roots.len() != 1 {
        return Err("Original gender-option selected profile is absent or ambiguous".into());
    }
    let root = roots[0];
    let mut options = Vec::new();
    for option in vector(field(root, "GenderOptionsList")?)? {
        let names = vector(field(option, "GenderOptionsNameList")?)?
            .iter()
            .map(|name| {
                Ok(object([
                    ("age", signed(field(name, "Age")?)?),
                    ("name", loc(field(name, "OptionName")?)?),
                    ("tooltip", loc(field(name, "Tooltip")?)?),
                ]))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let values = vector(field(option, "GenderOptionValues")?)?
            .iter()
            .map(|value| {
                let boolean = |name| field(value, name)?.bool_value().map(V::Bool);
                Ok(object([
                    ("name", loc(field(value, "ValueName")?)?),
                    ("isMaleDefault", boolean("MaleDefault")?),
                    ("isFemaleDefault", boolean("FemaleDefault")?),
                    ("isUnselectedMaleDefault", boolean("UnselectedMaleDefault")?),
                    (
                        "isUnselectedFemaleDefault",
                        boolean("UnselectedFemaleDefault")?,
                    ),
                    ("traitIdList", ids(field(value, "ValueTraitList")?)?),
                    (
                        "unselectedTraitIdList",
                        ids(field(value, "UnselectedValueTraitList")?)?,
                    ),
                ]))
            })
            .collect::<Result<Vec<_>, String>>()?;
        options.push(object([
            (
                "casSimCustomizationOptionType",
                signed(field(option, "CASSimCustomizationOptionType")?)?,
            ),
            ("optionNameList", V::List(names)),
            ("optionValueList", V::List(values)),
        ]));
    }
    Ok(object([
        ("title", loc(field(root, "GenderOptionsTitle")?)?),
        ("options", V::List(options)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_room::{DataColumn, DataSchema};
    fn obj(schema: &str, fields: Vec<(&str, D)>) -> D {
        D::Object {
            schema: schema.into(),
            schema_hash: 0,
            fields: fields.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        }
    }
    fn source() -> DataDocument {
        let raw_name = obj(
            "Client_CASTuning.GenderOptionNameTuple",
            vec![
                ("OptionName", D::Unsigned32(7)),
                ("Age", D::Signed64(-1)),
                ("Tooltip", D::Unsigned32(0)),
            ],
        );
        let raw_value = obj(
            "Client_CASTuning.GenderOptionValueTuple",
            vec![
                ("ValueName", D::Unsigned32(9)),
                ("MaleDefault", D::Boolean(1)),
                ("FemaleDefault", D::Boolean(0)),
                ("UnselectedMaleDefault", D::Boolean(0)),
                ("UnselectedFemaleDefault", D::Boolean(1)),
                (
                    "ValueTraitList",
                    D::Vector(vec![
                        D::Unsigned64(u64::MAX),
                        D::Unsigned64(0),
                        D::Unsigned64(u64::MAX),
                    ]),
                ),
                ("UnselectedValueTraitList", D::Vector(vec![])),
            ],
        );
        let option = obj(
            "Client_CASTuning.GenderOptionsListTuple",
            vec![
                ("CASSimCustomizationOptionType", D::Signed64(2)),
                ("GenderOptionsNameList", D::Vector(vec![raw_name])),
                ("GenderOptionValues", D::Vector(vec![raw_value])),
            ],
        );
        let schemas = [
            (
                "Client_CASTuning",
                68,
                vec![
                    ("GenderOptionsTitle", 40, 20),
                    ("GenderOptionsList", 44, 14),
                ],
            ),
            (
                "Client_CASTuning.GenderOptionsListTuple",
                24,
                vec![
                    ("GenderOptionsNameList", 0, 14),
                    ("GenderOptionValues", 8, 14),
                    ("CASSimCustomizationOptionType", 16, 8),
                ],
            ),
            (
                "Client_CASTuning.GenderOptionNameTuple",
                24,
                vec![("OptionName", 0, 20), ("Age", 8, 8), ("Tooltip", 16, 20)],
            ),
            (
                "Client_CASTuning.GenderOptionValueTuple",
                28,
                vec![
                    ("ValueTraitList", 0, 14),
                    ("ValueName", 8, 20),
                    ("MaleDefault", 12, 0),
                    ("FemaleDefault", 13, 0),
                    ("UnselectedValueTraitList", 16, 14),
                    ("UnselectedMaleDefault", 24, 0),
                    ("UnselectedFemaleDefault", 25, 0),
                ],
            ),
        ]
        .into_iter()
        .map(|(name, size, columns)| DataSchema {
            name: name.into(),
            hash: 0,
            size,
            columns: columns
                .into_iter()
                .map(|(name, offset, data_type)| DataColumn {
                    name: name.into(),
                    offset,
                    data_type,
                    flags: 0,
                })
                .collect(),
        })
        .collect();
        DataDocument {
            version: 0x101,
            schemas,
            instances: vec![(
                "OwnProfile".into(),
                obj(
                    "Client_CASTuning",
                    vec![
                        ("GenderOptionsTitle", D::Unsigned32(5)),
                        ("GenderOptionsList", D::Vector(vec![option])),
                    ],
                ),
            )],
            issues: vec![],
        }
    }
    #[test]
    fn full_width_ids_order_defaults_and_native_enum_strings_are_preserved() {
        let doc = source();
        let original = format!("{doc:?}");
        let result = project(&doc).unwrap();
        let V::Object(root) = result else { panic!() };
        let V::List(options) = &root["options"] else {
            panic!()
        };
        let V::Object(option) = &options[0] else {
            panic!()
        };
        assert_eq!(
            option["casSimCustomizationOptionType"],
            V::String("2".into())
        );
        let V::List(values) = &option["optionValueList"] else {
            panic!()
        };
        let V::Object(value) = &values[0] else {
            panic!()
        };
        assert_eq!(
            value["traitIdList"],
            V::List(vec![
                V::String(u64::MAX.to_string()),
                V::String("0".into()),
                V::String(u64::MAX.to_string())
            ])
        );
        assert_eq!(value["isUnselectedFemaleDefault"], V::Bool(true));
        assert_eq!(format!("{doc:?}"), original);
    }
    #[test]
    fn changed_layout_missing_fields_and_ambiguous_profiles_are_refused() {
        let mut doc = source();
        doc.schemas[0].columns[0].offset += 1;
        assert!(project(&doc).is_err());
        let mut doc = source();
        doc.instances.push(doc.instances[0].clone());
        assert!(project(&doc).is_err());
        let mut doc = source();
        let D::Object { fields, .. } = &mut doc.instances[0].1 else {
            panic!()
        };
        fields.retain(|(name, _)| name != "GenderOptionsList");
        assert!(project(&doc).is_err());
    }
}
