// SPDX-License-Identifier: GPL-3.0-or-later
//! Original CAS voice-button metadata and compiled age/species pitch domains.
//! This never chooses or changes a Sim's actual voice actor or pitch.
use crate::{HostValue as V, menus::CasMenuSnapshot};
use external_cas_room::{DataDocument, DataValue as D};

fn field<'a>(value: &'a D, name: &str) -> Result<&'a D, String> {
    value
        .field(name)?
        .ok_or_else(|| format!("Original voice field {name} absent"))
}
fn vector(value: &D) -> Result<&[D], String> {
    if let D::Vector(value) = value {
        Ok(value)
    } else {
        Err("Original voice vector schema differs".into())
    }
}
fn key(value: &D) -> Result<i64, String> {
    if let D::Signed64(value) = value {
        Ok(*value)
    } else {
        Err("Original voice enum key is not Signed64".into())
    }
}
fn object(fields: impl IntoIterator<Item = (&'static str, V)>) -> V {
    V::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn column(
    doc: &DataDocument,
    schema: &str,
    size: usize,
    name: &str,
    offset: usize,
    typ: u16,
) -> Result<(), String> {
    let rows = doc
        .schemas
        .iter()
        .filter(|row| row.name == schema)
        .collect::<Vec<_>>();
    if rows.len() != 1 || rows[0].size != size {
        return Err(format!("Original voice schema {schema} differs"));
    }
    let cols = rows[0]
        .columns
        .iter()
        .filter(|col| col.name == name)
        .collect::<Vec<_>>();
    if cols.len() != 1 || cols[0].offset != offset || cols[0].data_type != typ {
        return Err(format!("Original voice column {schema}.{name} differs"));
    }
    Ok(())
}
fn icon(menu: &CasMenuSnapshot, value: &D) -> Result<V, String> {
    let D::Opaque {
        data_type: 19,
        source_offset,
        bytes,
    } = value
    else {
        return Err("Original voice icon ResourceKey schema differs".into());
    };
    if bytes.len() != 16
        || menu.original_bytes.get(
            *source_offset
                ..source_offset
                    .checked_add(16)
                    .ok_or("Voice icon extent overflow")?,
        ) != Some(bytes.as_slice())
    {
        return Err("Original voice icon differs from retained source bytes".into());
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
}
fn selected_row<'a>(rows: &'a [D], wanted: i64) -> Result<Option<&'a D>, String> {
    let mut selected = None;
    for row in rows {
        if key(field(row, "key")?)? == wanted && selected.replace(row).is_some() {
            return Err("Original voice enum key is ambiguous".into());
        }
    }
    Ok(selected)
}
/// Accept the original {species,age} request. Source row order is untouched.
/// Native E5B60 selects exact age, otherwise its explicit adult(32) row.
pub fn reply(menu: &CasMenuSnapshot, payload: Option<&V>) -> Result<V, String> {
    let Some(V::Object(input)) = payload else {
        return Err("Original voice request requires species/age Object".into());
    };
    let read = |name: &str| match input.get(name) {
        Some(V::Number(n))
            if n.is_finite() && *n >= 0. && *n <= u32::MAX as f64 && n.fract() == 0. =>
        {
            Ok(*n as u32)
        }
        _ => Err(format!("Original voice {name} is not UInt32")),
    };
    get(menu, read("species")?, read("age")?)
}
pub fn get(menu: &CasMenuSnapshot, species: u32, age: u32) -> Result<V, String> {
    if !(1..=6).contains(&species) {
        return Err("Original voice species domain is unqualified".into());
    }
    let doc = &menu.document;
    column(
        doc,
        "cas.cas_tuning.CASTuning",
        56,
        "CAS_VOICES_DATA",
        48,
        14,
    )?;
    for name in ["CasVoicesSpeciesKeyValue", "CasVoicesAgeKeyValue"] {
        column(doc, name, 16, "key", 0, 8)?;
        column(doc, name, 16, "value", 8, 14)?;
    }
    for (name, offset, typ) in [
        ("icon", 0, 19),
        ("icon_selected", 16, 19),
        ("tooltip", 32, 20),
    ] {
        column(doc, "CasVoicesDataTuple", 40, name, offset, typ)?;
    }
    let roots = doc
        .instances
        .iter()
        .filter_map(|(_, v)| match v {
            D::Object { schema, .. } if schema == "cas.cas_tuning.CASTuning" => Some(v),
            _ => None,
        })
        .collect::<Vec<_>>();
    if roots.len() != 1 {
        return Err("Original voice CASTuning root is absent or ambiguous".into());
    }
    let species_row = selected_row(
        vector(field(roots[0], "CAS_VOICES_DATA")?)?,
        i64::from(species),
    )?
    .ok_or("Original voice species row absent")?;
    let ages = vector(field(species_row, "value")?)?;
    let selected = selected_row(ages, i64::from(age))?
        .or(selected_row(ages, 32)?)
        .ok_or("Original voice exact/adult age row absent")?;
    let selected_age = u32::try_from(key(field(selected, "key")?)?)
        .map_err(|_| "Original selected voice age is not UInt32")?;
    let count = voice_count(species, selected_age);
    let mut result = Vec::new();
    for (index, row) in vector(field(selected, "value")?)?.iter().enumerate() {
        let D::Unsigned32(hash) = field(row, "tooltip")? else {
            return Err("Original voice tooltip is not LocKey32".into());
        };
        let V::Object(mut value) = object([
            ("icon", icon(menu, field(row, "icon")?)?),
            ("icon_selected", icon(menu, field(row, "icon_selected")?)?),
            ("tooltip", object([("hash", V::Number(f64::from(*hash)))])),
        ]) else {
            unreachable!()
        };
        if index < count as usize {
            let (min, max) = pitch_bounds(actor_for_index(species, selected_age, index as u32));
            value.insert("minPitch".into(), V::Number(f64::from(min)));
            value.insert("maxPitch".into(), V::Number(f64::from(max)));
        }
        result.push(V::Object(value));
    }
    Ok(V::List(result))
}
/// Native333F50 with its original non-unique(false) argument.
fn voice_count(species: u32, age: u32) -> u32 {
    match species {
        2 | 4 => {
            if age & 6 != 0 {
                2
            } else {
                5
            }
        }
        3 => {
            if age & 6 != 0 {
                2
            } else {
                3
            }
        }
        5 | 6 => 1,
        _ => {
            if age & 0x78 != 0 {
                6
            } else if age & 0x7c != 0 {
                2
            } else {
                1
            }
        }
    }
}
/// Native333A60; source indices are voice-button order, not persistent IDs.
fn actor_for_index(species: u32, age: u32, index: u32) -> u32 {
    match species {
        2 | 4 => {
            if age & 4 != 0 {
                if index == 1 { 0x6a77238a } else { 0x6a772389 }
            } else {
                match index {
                    1 => 0x6d7728c3,
                    2 => 0x6d7728c2,
                    3 => 0x6d7728c5,
                    4 => 0x6d7728c4,
                    _ => 0x6d7728c0,
                }
            }
        }
        3 => {
            if age & 4 != 0 {
                if index == 1 { 0x66771dfe } else { 0x66771dfd }
            } else {
                match index {
                    1 => 0x65771c6b,
                    2 => 0x65771c6a,
                    _ => 0x65771c68,
                }
            }
        }
        5 => {
            if age & 4 != 0 {
                0x6a77238a
            } else {
                0x70772d22
            }
        }
        6 => {
            if age & 4 != 0 {
                0x6e772a5c
            } else {
                0x70772d32
            }
        }
        _ => {
            if age & 4 != 0 {
                0x6e772a55 + u32::from(index == 1)
            } else if age & 2 != 0 {
                0x617715dc
            } else if age & 0x80 != 0 {
                0x687720a3
            } else {
                match index {
                    1 => 0x6b77251f,
                    2 => 0x6b772518,
                    3 => 0x64771a17,
                    4 => 0x64771a14,
                    5 => 0x64771a15,
                    _ => 0x6b77251a,
                }
            }
        }
    }
}
/// Native333CB0 writes exact float32 bits; no UI range normalization.
fn pitch_bounds(actor: u32) -> (f32, f32) {
    let (minimum, maximum) = match actor {
        0x64771a14 | 0x64771a17 => (0xbf800000, 0x40000000),
        0x64771a15 => (0xbf800000, 0x3fe00000),
        0x6b772518 => (0xbfcccccd, 0x3f800000),
        0x6b77251a => (0xbfb33333, 0x3f99999a),
        0x6b77251f => (0xc0066666, 0x3f99999a),
        _ => (0xbf800000, 0x3f800000),
    };
    (f32::from_bits(minimum), f32::from_bits(maximum))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiVoiceSelection {
    pub raw_actor: u32,
    pub resolved_actor: u32,
    pub index: u32,
    /// Original SimInfo uses one-based voiceActor, unlike button-array indices.
    pub ui_actor: u32,
    /// Original333B90 leaves index0 on an unknown actor. Preserve that fact,
    /// rather than claiming the observed actor was recognized or replacing it.
    pub index_recognized: bool,
}
/// Native365660→334A50→333B90 and SimInfo's final index+1. Inputs must be
/// observed native fields. An absent stored actor is not an observed zero.
pub fn selection(
    species: u32,
    age_gender: u32,
    raw_actor: u32,
) -> Result<UiVoiceSelection, String> {
    if !(1..=6).contains(&species) {
        return Err("Original voice species domain is unqualified".into());
    }
    let resolved_actor = normalize_actor(species, age_gender, raw_actor);
    let (index, index_recognized) = match resolved_actor {
        0 | 0x617715dc | 0x65771c68 | 0x66771dfd | 0x687720a3 | 0x6a772389 | 0x6b77251a
        | 0x6d7728c0 | 0x6e772a55 | 0x6e772a5c | 0x70772d32 => (0, true),
        0x65771c6b | 0x66771dfe | 0x6a77238a | 0x6b77251f | 0x6d7728c3 | 0x6e772a56 => (1, true),
        0x65771c6a | 0x6b772518 | 0x6d7728c2 => (2, true),
        0x64771a17 | 0x6d7728c5 => (3, true),
        0x64771a14 | 0x6d7728c4 => (4, true),
        0x64771a15 => (5, true),
        _ => (0, false),
    };
    Ok(UiVoiceSelection {
        raw_actor,
        resolved_actor,
        index,
        ui_actor: index + 1,
        index_recognized,
    })
}
pub fn current_ui_actor(
    persistent_actor: u32,
    age_gender: u32,
    species: u32,
) -> Result<u32, String> {
    selection(species, age_gender, persistent_actor).map(|selection| selection.ui_actor)
}
fn default_actor(species: u32, flags: u32) -> u32 {
    match species {
        2 | 4 => {
            if flags & 4 != 0 {
                0x6a772389
            } else {
                0x6d7728c0
            }
        }
        3 => {
            if flags & 4 != 0 {
                0x66771dfd
            } else {
                0x65771c68
            }
        }
        5 => {
            if flags & 4 != 0 {
                0x6a77238a
            } else {
                0x70772d22
            }
        }
        6 => {
            if flags & 4 != 0 {
                0x6e772a5c
            } else {
                0x70772d32
            }
        }
        _ => {
            if flags & 4 != 0 {
                0x6e772a55
            } else if flags & 2 != 0 {
                0x617715dc
            } else if flags & 0x80 != 0 {
                0x687720a3
            } else {
                0x6b77251a
            }
        }
    }
}
fn normalize_actor(species: u32, flags: u32, actor: u32) -> u32 {
    if actor == 0 {
        return default_actor(species, flags);
    }
    let (mask, actor_species) = match actor {
        0x64771a14 | 0x64771a15 | 0x64771a17 => (0x1078, 1),
        0x6b772518 | 0x6b77251a | 0x6b77251f => (0x2078, 1),
        0x617715dc => (0x3002, 1),
        0x687720a3 => (0x3080, 1),
        0x6e772a55 | 0x6e772a56 => (0x3004, 1),
        0x65771c68 | 0x65771c6a | 0x65771c6b => (0x3078, 3),
        0x66771dfd | 0x66771dfe => (0x3004, 3),
        0x6d7728c0 | 0x6d7728c2 | 0x6d7728c3 | 0x6d7728c4 | 0x6d7728c5 => (0x3078, 2),
        0x6a772389 | 0x6a77238a => (0x3004, 2),
        0x6e772a5c => (0x3004, 6),
        0x70772d22 => (0x3078, 5),
        0x70772d32 => (0x3078, 6),
        _ => return actor,
    };
    if (if species == 4 { 2 } else { species }) != actor_species {
        return default_actor(species, flags);
    }
    let overlap = mask & flags;
    if overlap & 0x86 != 0 || (mask & 0x78 != 0 && flags & 0x78 != 0) || flags & 1 != 0 {
        return actor;
    }
    if flags & 0x78 != 0 {
        return match actor {
            0x617715dc | 0x687720a3 | 0x6e772a55 => {
                if flags & 0x1000 != 0 {
                    0x64771a17
                } else {
                    0x6b77251a
                }
            }
            0x6e772a56 => {
                if flags & 0x1000 != 0 {
                    0x64771a15
                } else {
                    0x6b772518
                }
            }
            0x66771dfd => 0x65771c68,
            0x66771dfe => 0x65771c6a,
            0x6a772389 => 0x6d7728c0,
            0x6a77238a => 0x6d7728c4,
            0x6e772a5c => 0x70772d32,
            _ => actor,
        };
    }
    if flags & 4 != 0 {
        return match actor {
            0x64771a14 | 0x64771a15 | 0x6b772518 | 0x6b77251f => 0x6e772a56,
            0x64771a17 | 0x6b77251a | 0x617715dc | 0x687720a3 => 0x6e772a55,
            0x65771c68 | 0x65771c6b => 0x66771dfd,
            0x65771c6a => 0x66771dfe,
            0x6d7728c0 | 0x6d7728c2 | 0x6d7728c3 | 0x6d7728c5 => 0x6a772389,
            0x6d7728c4 => 0x6a77238a,
            0x70772d32 => 0x6e772a5c,
            _ => actor,
        };
    }
    let human_transition = matches!(
        actor,
        0x64771a14
            | 0x64771a15
            | 0x64771a17
            | 0x6b772518
            | 0x6b77251a
            | 0x6b77251f
            | 0x687720a3
            | 0x6e772a55
            | 0x6e772a56
    );
    if flags & 2 != 0 && human_transition {
        return 0x617715dc;
    }
    if flags & 0x80 != 0 && (human_transition || actor == 0x617715dc) {
        return 0x687720a3;
    }
    actor
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compiled_domains_preserve_age_bits_voice_order_and_float_bits() {
        assert_eq!(
            [voice_count(1, 1), voice_count(1, 4), voice_count(1, 16)],
            [1, 2, 6]
        );
        assert_eq!(
            [
                voice_count(2, 4),
                voice_count(2, 32),
                voice_count(3, 4),
                voice_count(3, 32),
                voice_count(6, 32)
            ],
            [2, 5, 2, 3, 1]
        );
        assert_eq!(actor_for_index(1, 16, 0), 0x6b77251a);
        assert_eq!(actor_for_index(1, 4, 1), 0x6e772a56);
        assert_eq!(
            pitch_bounds(actor_for_index(1, 16, 1)).0.to_bits(),
            0xc0066666
        );
        assert_eq!(
            pitch_bounds(actor_for_index(1, 16, 5)).1.to_bits(),
            0x3fe00000
        );
    }
    #[test]
    fn selected_keys_refuse_duplicates_instead_of_inventing_priority() {
        let row = |key| D::Object {
            schema: "OwnRow".into(),
            schema_hash: 0,
            fields: vec![("key".into(), D::Signed64(key))],
        };
        assert!(selected_row(&[row(4), row(4)], 4).is_err());
        assert!(selected_row(&[row(4)], 32).unwrap().is_none());
    }
    #[test]
    fn stored_actor_uses_native_normalization_and_one_based_ui_index() {
        let adult = selection(1, 0x1010, 0x64771a15).unwrap();
        assert_eq!(
            (
                adult.resolved_actor,
                adult.index,
                adult.ui_actor,
                adult.index_recognized
            ),
            (0x64771a15, 5, 6, true)
        );
        let child = selection(1, 0x1004, 0x64771a14).unwrap();
        assert_eq!(
            (child.raw_actor, child.resolved_actor, child.ui_actor),
            (0x64771a14, 0x6e772a56, 2)
        );
        let other_species = selection(3, 0x2010, 0x64771a15).unwrap();
        assert_eq!(other_species.resolved_actor, 0x65771c68);
        let unknown = selection(1, 0x1010, 1).unwrap();
        assert_eq!(
            (
                unknown.raw_actor,
                unknown.resolved_actor,
                unknown.ui_actor,
                unknown.index_recognized
            ),
            (1, 1, 1, false)
        );
        assert!(selection(7, 0x1010, 0x64771a15).is_err());
    }
}
