//! Read-only appearance packets for the original installed CAS host.
//!
//! Installed CAS movie 62ECC59A:00000000:DF09D526F4C77B95, ordinal 1182,
//! payload 9fc8a98c142a76af0ec5669249f612e3ca432ab8394ed7506b2dffd1a47038ed,
//! qualifies the selectors. Native OutfitData carries stored part rows
//! independent of viewport culling. The original descriptor qualifies custom
//! tattoo fields 75 (SimData) and 23 (OccultSimData).

use external_cas_source_ui::{
    HostBridge, HostReply, HostRequest, HostValue, actor::EditorSnapshot,
};
use external_cas_tray::{AppearanceForm, SimAppearance, saves::SaveFormSelector, sha256};
use std::collections::{BTreeMap, BTreeSet};

#[path = "original_appearance_hair.rs"]
mod hair;
pub(crate) use hair::{HeadHairColor, HeadHairSource, project_head_hair_source};
#[path = "original_appearance_hair_edit.rs"]
mod hair_edit;
#[path = "original_outfits.rs"]
mod outfits;
pub(crate) use hair_edit::{HairColorEdit, HairColorRegion, plan_independent_hair_colors};

/// Internal snapshot table. It is never itself an original service reply.
pub(crate) const SNAPSHOT_KEY: &str = "ExternalCAS.OriginalAppearanceState";
const PHYSIQUE: &str = "CASPhysiqueValues";
const BODY_TYPE: &str = "CasCheckForBodyType";
const TATTOO: &str = "CasGetPartTattooPaintLayerPresent";
const PART_OR_TATTOO: &str = "CasHasPartOrTattooPaintLayer";
const HAIR_MATCH: &str = "CasGetHairMatchingFlags";
pub(crate) const HEAD_HAIR_COLOR: &str = "CasGetSimHeadHairColor";
/// The selector's original one-way initialization acknowledgement.
pub(crate) const READY_NOTIFICATION: &str = "CASReady";

/// Project one selected native form and exact wire outfit. The physique value
/// comes from the existing qualified SimInfo projection for this same form.
pub(crate) fn project(
    native: &SimAppearance,
    selector: &SaveFormSelector,
    outfit_index: Option<usize>,
    physique_values: Option<&HostValue>,
) -> Result<HostValue, String> {
    if native.sim_id == 0 || sha256(&native.base.native.bytes) != native.base.native.sha256 {
        return Err("The selected native Sim revision is invalid.".into());
    }
    let form = match *selector {
        SaveFormSelector::Base => &native.base,
        SaveFormSelector::Occult { index, occult_type } => native
            .occult_forms
            .get(index)
            .filter(|form| form.occult_form_index == Some(index) && form.occult_type == occult_type)
            .ok_or("The selected native occult form changed.")?,
    };
    if sha256(&form.native.bytes) != form.native.sha256 {
        return Err("The selected native form revision changed.".into());
    }
    let mut packet = BTreeMap::from([
        ("simId".into(), HostValue::String(native.sim_id.to_string())),
        (
            "simRevision".into(),
            HostValue::String(native.base.native.sha256.clone()),
        ),
        (
            "formRevision".into(),
            HostValue::String(form.native.sha256.clone()),
        ),
    ]);
    if let Some(index) = outfit_index {
        let outfit = form
            .outfits
            .get(index)
            .filter(|outfit| {
                outfit.outfit_index == index && sha256(&outfit.native.bytes) == outfit.native.sha256
            })
            .ok_or("The selected native outfit revision changed.")?;
        let types = outfit
            .parts
            .iter()
            .filter(|part| part.cas_part_id != 0)
            .map(|part| part.body_type)
            .filter(|id| *id != 0)
            .collect();
        packet.insert(
            "outfitId".into(),
            HostValue::String(outfit.outfit_id.to_string()),
        );
        packet.insert("outfitIndex".into(), HostValue::String(index.to_string()));
        packet.insert(
            "outfitRevision".into(),
            HostValue::String(outfit.native.sha256.clone()),
        );
        if let Ok(part) = hair::native_head_hair(outfit) {
            packet.insert(
                "headHairPartId".into(),
                HostValue::String(part.cas_part_id.to_string()),
            );
        }
        packet.insert("bodyTypes".into(), type_list(types));
        if let Ok(plan) = outfits::project(form, index) {
            packet.insert(outfits::PLAN.into(), plan);
        }
    }
    match tattoo_types(form) {
        Ok(types) => {
            packet.insert("tattooTypes".into(), type_list(types));
        }
        Err(error) => {
            packet.insert("tattooIssue".into(), HostValue::String(error));
        }
    }
    if let Some(values) = physique_values {
        if form.physique.is_none() {
            return Err("Physique input is missing from the selected native form.".into());
        }
        validate_physique(values)?;
        packet.insert("physiqueValues".into(), values.clone());
    }
    Ok(HostValue::Object(packet))
}

/// Attach a worker-qualified resource only to the same Sim, form and outfit.
pub(crate) fn attach_head_hair_color(
    packet: &mut HostValue,
    hair: &HeadHairColor,
) -> Result<(), String> {
    let HostValue::Object(packet) = packet else {
        return Err("Original appearance snapshot shape differs.".into());
    };
    for (name, expected) in [
        ("simId", hair.sim_id.to_string()),
        ("simRevision", hair.sim_revision.clone()),
        ("formRevision", hair.form_revision.clone()),
        ("outfitId", hair.outfit_id.to_string()),
        ("outfitIndex", hair.outfit_index.to_string()),
        ("outfitRevision", hair.outfit_revision.clone()),
        ("headHairPartId", hair.part_id.to_string()),
    ] {
        if packet.get(name) != Some(&HostValue::String(expected)) {
            return Err(
                "The selected head-hair color came from a different native revision.".into(),
            );
        }
    }
    packet.insert(
        "headHairColor".into(),
        HostValue::Number(f64::from(hair.argb)),
    );
    Ok(())
}

/// Resolve the proven request shapes against the latest immutable actor
/// snapshot. None leaves unrelated services to their existing handlers.
pub(crate) fn reply(snapshot: &EditorSnapshot, request: &HostRequest) -> Option<HostReply> {
    match request.name.as_str() {
        READY_NOTIFICATION => return Some(ready_notification(request)),
        outfits::CURRENT => return Some(match outfits::current(snapshot, request) {
            Ok(value) => HostReply::Value(value),
            Err(error) => HostReply::Unavailable(error),
        }),
        SNAPSHOT_KEY => {
            return Some(HostReply::Unavailable(
                "The appearance snapshot table is internal editor state.".into(),
            ));
        }
        PHYSIQUE | BODY_TYPE | TATTOO | PART_OR_TATTOO | HAIR_MATCH | HEAD_HAIR_COLOR | outfits::PLANNED | outfits::SELECT => {}
        _ => return None,
    }
    let response = (|| -> Result<HostValue, String> {
        if !snapshot.ready {
            return Err("The verified native appearance snapshot is unavailable.".into());
        }
        let Some(HostValue::Object(packet)) = snapshot.service_replies.get(SNAPSHOT_KEY) else {
            return Err("The verified native appearance snapshot is unavailable.".into());
        };
        let sim = snapshot
            .sim
            .as_ref()
            .ok_or("The current Sim identity is unavailable.")?;
        if packet.get("simId") != Some(&HostValue::String(sim.sim_id.to_string())) {
            return Err("The appearance query belongs to a different Sim.".into());
        }
        if matches!(request.name.as_str(), outfits::PLANNED | outfits::SELECT) {
            return outfits::query(snapshot, packet, request);
        }
        if request.name == PHYSIQUE {
            if request.bridge != HostBridge::SendGameMessage {
                return Err(
                    "The original physique packet is a SendGameMessage notification.".into(),
                );
            }
            let [HostValue::String(name), supplied] = request.args.as_slice() else {
                return Err("The original physique message requires its exact array.".into());
            };
            if name != PHYSIQUE {
                return Err("The original physique message name changed.".into());
            }
            let observed = packet
                .get("physiqueValues")
                .ok_or("The original physique values are unqualified.")?;
            validate_physique(supplied)?;
            if supplied != observed || sim.observed_fields.get("physiqueValues") != Some(observed) {
                return Err(
                    "The physique notification differs from the current native SimInfo.".into(),
                );
            }
            // The original CommunicationManager separately dispatches this
            // payload to its in-movie listeners. There is no game consumer here.
            return Ok(HostValue::Bool(false));
        }
        if request.bridge != HostBridge::CallGameService {
            return Err("The original appearance query uses CallGameService.".into());
        }
        let [
            HostValue::String(name),
            selector,
            HostValue::Bool(async_call),
        ] = request.args.as_slice()
        else {
            return Err("The original appearance query envelope changed.".into());
        };
        if name != &request.name {
            return Err("The original appearance query name changed.".into());
        }
        match request.name.as_str() {
            BODY_TYPE => {
                if *async_call {
                    return Err("The original body-type query is synchronous.".into());
                }
                let HostValue::Object(input) = selector else {
                    return Err("The original body-type query requires an object selector.".into());
                };
                if input.len() != 2
                    || input.get("check_hidden_parts") != Some(&HostValue::Bool(true))
                {
                    return Err(
                        "The original imported body-type query includes all stored parts.".into(),
                    );
                }
                let body_type = body_type(input.get("body_type"))?;
                Ok(HostValue::Bool(contains(
                    packet.get("bodyTypes"),
                    body_type,
                )?))
            }
            TATTOO | PART_OR_TATTOO => {
                if *async_call {
                    return Err("The original tattoo layer query is synchronous.".into());
                }
                // CASLayerComponent initially queries its default int
                // mBodyType. Its Refresh exits early for CASBodyType.NONE
                // (0); FULLBODY is a separate stored slot (5). An unselected
                // paint button has no part or layer to save.
                if selector == &HostValue::Number(0.) {
                    return Ok(HostValue::Bool(false));
                }
                let body_type = body_type(Some(selector))?;
                let part = if request.name == PART_OR_TATTOO {
                    Some(contains(packet.get("bodyTypes"), body_type))
                } else {
                    None
                };
                if matches!(part, Some(Ok(true))) {
                    return Ok(HostValue::Bool(true));
                }
                if let Some(HostValue::String(reason)) = packet.get("tattooIssue") {
                    return Err(reason.clone());
                }
                let tattoo = contains(packet.get("tattooTypes"), body_type)?;
                Ok(HostValue::Bool(
                    tattoo || part.transpose()?.unwrap_or(false),
                ))
            }
            HAIR_MATCH => {
                if !*async_call || selector != &HostValue::Null {
                    return Err("The original hair-matching query requires its null selector and true flag.".into());
                }
                // The movie consumes an int32 mask for multiple controls.
                // The independent CASP color shifts and OutfitData's
                // match_hair_style Boolean do not establish that mask.
                Err("Hair-matching flags have no qualified imported native bit mapping.".into())
            }
            HEAD_HAIR_COLOR => {
                if !*async_call || selector != &HostValue::Null {
                    return Err(
                        "The original head-hair query requires its null selector and true flag."
                            .into(),
                    );
                }
                let observed = packet.get("headHairColor");
                match observed {
                    Some(HostValue::Number(value))
                        if value.is_finite()
                            && value.fract() == 0.
                            && (1. ..=u32::MAX as f64).contains(value) =>
                    {
                        Ok(HostValue::Number(*value))
                    }
                    _ => Err("The selected head-hair swatch is unqualified.".into()),
                }
            }
            _ => unreachable!(),
        }
    })();
    Some(match response {
        Ok(value) => HostReply::Value(value),
        Err(error) => HostReply::Unavailable(error),
    })
}

fn ready_notification(request: &HostRequest) -> HostReply {
    // CASSimSelectorMain.Initialize invokes this as a void service before its
    // SimInfo query. Movie 62ECC59A:00000000:26DF5B0A7B97963E, ordinal 790,
    // payload 9c47d530cc8d548c8e9e78ad6e44ae33a8e24645eaf54af9d42dbeb684780a21.
    if request.bridge == HostBridge::CallGameService
        && matches!(request.args.as_slice(), [
            HostValue::String(name), HostValue::Null, HostValue::Bool(false)
        ] if name == READY_NOTIFICATION)
    {
        HostReply::Value(HostValue::Undefined)
    } else {
        HostReply::Unavailable("The original CASReady notification envelope differs.".into())
    }
}

fn validate_physique(value: &HostValue) -> Result<(), String> {
    if let HostValue::List(values) = value {
        if values.len() == 2
            && values
                .iter()
                .all(|v| matches!(v, HostValue::Number(n) if (0. ..=1.).contains(n)))
        {
            return Ok(());
        }
    }
    Err("The original physique notification requires two finite normalized values.".into())
}

fn body_type(value: Option<&HostValue>) -> Result<u32, String> {
    match value {
        Some(HostValue::Number(value))
            if value.is_finite()
                && value.fract() == 0.
                && (1. ..=u32::MAX as f64).contains(value) =>
        {
            Ok(*value as u32)
        }
        _ => Err("Choose an explicit native body type for this appearance query.".into()),
    }
}

fn type_list(types: BTreeSet<u32>) -> HostValue {
    HostValue::List(
        types
            .into_iter()
            .map(|value| HostValue::Number(f64::from(value)))
            .collect(),
    )
}

fn contains(types: Option<&HostValue>, body_type: u32) -> Result<bool, String> {
    let Some(HostValue::List(types)) = types else {
        return Err("The requested native appearance inventory is unavailable.".into());
    };
    Ok(types.contains(&HostValue::Number(f64::from(body_type))))
}

fn tattoo_types(form: &AppearanceForm) -> Result<BTreeSet<u32>, String> {
    let tag = if form.occult_form_index.is_some() {
        23
    } else {
        75
    };
    form.native
        .fields
        .iter()
        .filter(|field| field.number == tag)
        .filter_map(|field| {
            let result = if field.wire == 2 {
                let raw = form
                    .native
                    .payload(field)
                    .ok_or("The custom tattoo extent changed.");
                raw.and_then(|raw| {
                    tattoo_record(raw).map_err(|_| "A stored custom tattoo record is unsupported.")
                })
            } else {
                Err("The native custom tattoo field changed wire type.")
            };
            match result {
                Ok(Some(body)) => Some(Ok(body)),
                Ok(None) => None,
                Err(error) => Some(Err(error.to_owned())),
            }
        })
        .collect()
}

fn varint(raw: &[u8], offset: &mut usize) -> Result<u64, ()> {
    let mut result = 0u64;
    for index in 0..10 {
        let byte = *raw.get(*offset).ok_or(())?;
        *offset += 1;
        if index == 9 && byte > 1 {
            return Err(());
        }
        result |= u64::from(byte & 127) << (7 * index);
        if byte & 128 == 0 {
            return Ok(result);
        }
    }
    Err(())
}

fn tattoo_record(raw: &[u8]) -> Result<Option<u32>, ()> {
    let mut at = 0;
    let mut body = None;
    let mut texture = None;
    while at < raw.len() {
        let tag = varint(raw, &mut at)?;
        let number = tag >> 3;
        if number == 0 || number >= 1 << 29 {
            return Err(());
        }
        let wire = tag & 7;
        match (number, wire) {
            (1, 0) if body.is_none() => {
                body = Some(u32::try_from(varint(raw, &mut at)?).map_err(|_| ())?)
            }
            (2, 0) if texture.is_none() => texture = Some(varint(raw, &mut at)?),
            (1 | 2, _) => return Err(()),
            (_, 0) => {
                varint(raw, &mut at)?;
            }
            (_, 1 | 2 | 5) => {
                let width = match wire {
                    1 => 8,
                    5 => 4,
                    _ => usize::try_from(varint(raw, &mut at)?).map_err(|_| ())?,
                };
                at = at
                    .checked_add(width)
                    .filter(|&end| end <= raw.len())
                    .ok_or(())?;
            }
            _ => return Err(()),
        }
    }
    let body = body.filter(|id| *id != 0).ok_or(())?;
    Ok(texture.filter(|id| *id != 0).map(|_| body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_source_ui::actor::ObservedSimInfo;
    use external_cas_tray::{
        ProjectDraft,
        live_draft::{LiveDraftSource, open_live_draft},
        saves::SaveId,
    };

    fn vint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 128 {
            out.push(value as u8 | 128);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    fn uint(tag: u32, value: u64) -> Vec<u8> {
        [vint(u64::from(tag) << 3), vint(value)].concat()
    }

    fn blob(tag: u32, value: &[u8]) -> Vec<u8> {
        [
            vint((u64::from(tag) << 3) | 2),
            vint(value.len() as u64),
            value.to_vec(),
        ]
        .concat()
    }

    fn outfit(body: u32) -> Vec<u8> {
        let part = [vec![9], 909u64.to_le_bytes().to_vec()].concat();
        let outfit = [
            uint(1, 4),
            blob(5, &part),
            blob(7, &uint(1, u64::from(body))),
        ]
        .concat();
        blob(21, &blob(1, &outfit))
    }

    fn tattoo(tag: u32, body: u32, instance: u64) -> Vec<u8> {
        blob(tag, &[uint(1, u64::from(body)), uint(2, instance)].concat())
    }

    fn fixture() -> SimAppearance {
        let physique = b"0.2,0.4,0,0,0,0,0,0,0";
        let occult = [
            uint(1, 4),
            blob(11, physique),
            outfit(38),
            tattoo(23, 47, u64::MAX),
        ]
        .concat();
        let raw = [
            vec![9],
            61u64.to_le_bytes().to_vec(),
            blob(12, physique),
            outfit(6),
            blob(30, &blob(17, &blob(3, &occult))),
            tattoo(75, 45, 0x8faa_ff00_0000_3210),
        ]
        .concat();
        ProjectDraft::from_live(
            LiveDraftSource {
                sim_id: SaveId(61),
                save_guid: SaveId(41),
                history_lane: "41:1:61:1:full-appearance-v1".into(),
                history_node: "0123456789abcdef0123456789abcdef".into(),
                native_sha256: sha256(&raw),
            },
            raw,
        )
        .unwrap()
        .appearance()
        .unwrap()
        .remove(0)
    }

    fn view(
        native: &SimAppearance,
        selector: SaveFormSelector,
        outfit: Option<usize>,
    ) -> EditorSnapshot {
        let physical = HostValue::List(vec![HostValue::Number(0.25), HostValue::Number(0.5)]);
        snapshot(native, selector, outfit, Some(physical))
    }

    fn snapshot(
        native: &SimAppearance,
        selector: SaveFormSelector,
        outfit: Option<usize>,
        physique: Option<HostValue>,
    ) -> EditorSnapshot {
        let packet = project(native, &selector, outfit, physique.as_ref()).unwrap();
        EditorSnapshot {
            ready: true,
            sim: Some(ObservedSimInfo {
                sim_id: native.sim_id,
                first_name: "Fixture".into(),
                last_name: "Sim".into(),
                age: native.age,
                gender: native.gender,
                species_type: native.extended_species,
                observed_fields: physique
                    .into_iter()
                    .map(|value| ("physiqueValues".into(), value))
                    .collect(),
            }),
            service_replies: BTreeMap::from([(SNAPSHOT_KEY.into(), packet)]),
            ..EditorSnapshot::default()
        }
    }

    fn request(
        bridge: HostBridge,
        name: &str,
        selector: HostValue,
        flag: Option<bool>,
    ) -> HostRequest {
        let args = [
            Some(HostValue::String(name.into())),
            Some(selector),
            flag.map(HostValue::Bool),
        ]
        .into_iter()
        .flatten()
        .collect();
        HostRequest {
            request_id: 1,
            bridge,
            name: name.into(),
            args,
        }
    }

    fn service(snapshot: &EditorSnapshot, name: &str, selector: HostValue) -> Option<HostReply> {
        reply(
            snapshot,
            &request(HostBridge::CallGameService, name, selector, Some(false)),
        )
    }

    fn selection(body: u32, hidden: bool) -> HostValue {
        HostValue::Object(BTreeMap::from([
            ("body_type".into(), HostValue::Number(f64::from(body))),
            ("check_hidden_parts".into(), HostValue::Bool(hidden)),
        ]))
    }

    #[test]
    fn original_queries_observe_only_the_pinned_form_and_explicit_body_type() {
        let native = fixture();
        let base = view(&native, SaveFormSelector::Base, Some(0));
        let occult = view(
            &native,
            SaveFormSelector::Occult {
                index: 0,
                occult_type: Some(4),
            },
            Some(0),
        );
        assert!(matches!(
            service(&base, BODY_TYPE, selection(6, true)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        assert!(matches!(
            service(&occult, BODY_TYPE, selection(6, true)),
            Some(HostReply::Value(HostValue::Bool(false)))
        ));
        assert!(matches!(
            service(&occult, BODY_TYPE, selection(38, true)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        assert!(matches!(
            service(&base, BODY_TYPE, selection(6, false)),
            Some(HostReply::Unavailable(_))
        ));
        assert!(matches!(
            service(&base, TATTOO, HostValue::Number(45.)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        assert!(matches!(
            service(&occult, TATTOO, HostValue::Number(45.)),
            Some(HostReply::Value(HostValue::Bool(false)))
        ));
        assert!(matches!(
            service(&occult, TATTOO, HostValue::Number(47.)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        assert!(matches!(
            service(&base, TATTOO, HostValue::Null),
            Some(HostReply::Unavailable(_))
        ));
        assert!(matches!(
            service(&base, PART_OR_TATTOO, HostValue::Number(45.)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        assert!(matches!(
            service(&base, PART_OR_TATTOO, HostValue::Number(6.)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        let without_outfit = view(&native, SaveFormSelector::Base, None);
        assert!(matches!(
            service(&without_outfit, PART_OR_TATTOO, HostValue::Number(45.)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        assert!(matches!(
            service(&without_outfit, PART_OR_TATTOO, HostValue::Number(6.)),
            Some(HostReply::Unavailable(_))
        ));
    }

    #[test]
    fn validates_physique_notification_and_withholds_unproved_hair_flags() {
        let mut snapshot = view(&fixture(), SaveFormSelector::Base, Some(0));
        let exact = HostValue::List(vec![HostValue::Number(0.25), HostValue::Number(0.5)]);
        let notification = request(HostBridge::SendGameMessage, PHYSIQUE, exact.clone(), None);
        assert!(matches!(
            reply(&snapshot, &notification),
            Some(HostReply::Value(HostValue::Bool(false)))
        ));
        let wrong = request(HostBridge::CallGameService, PHYSIQUE, exact, Some(false));
        assert!(matches!(
            reply(&snapshot, &wrong),
            Some(HostReply::Unavailable(_))
        ));
        snapshot.sim.as_mut().unwrap().sim_id = 62;
        assert!(matches!(
            reply(&snapshot, &notification),
            Some(HostReply::Unavailable(_))
        ));
        snapshot.sim.as_mut().unwrap().sim_id = 61;
        let hair = request(
            HostBridge::CallGameService,
            HAIR_MATCH,
            HostValue::Null,
            Some(true),
        );
        assert!(
            matches!(reply(&snapshot, &hair), Some(HostReply::Unavailable(reason)) if reason.contains("bit mapping"))
        );
        assert!(
            reply(
                &snapshot,
                &request(
                    HostBridge::CallGameService,
                    "Other",
                    HostValue::Null,
                    Some(false)
                )
            )
            .is_none()
        );
        assert!(tattoo_record(&[8, 45, 8, 46, 16, 1]).is_err());
        assert!(tattoo_record(&[8, 45, 16, 0]).unwrap().is_none());
    }

    #[test]
    fn unselected_paint_slot_is_distinct_from_full_body_and_the_active_paint_target() {
        let native = fixture();
        let snapshot = view(&native, SaveFormSelector::Base, Some(0));
        for service_name in [TATTOO, PART_OR_TATTOO] {
            // Both the native outfit and the form's paint inventory have
            // populated real slots. NONE cannot act as an any-part query.
            assert!(matches!(
                service(&snapshot, service_name, HostValue::Number(0.)),
                Some(HostReply::Value(HostValue::Bool(false)))
            ));
            assert!(matches!(
                service(&snapshot, service_name, HostValue::Number(5.)),
                Some(HostReply::Value(HostValue::Bool(false)))
            ));
            assert!(matches!(
                service(&snapshot, service_name, HostValue::Number(45.)),
                Some(HostReply::Value(HostValue::Bool(true)))
            ));
            assert!(matches!(
                service(&snapshot, service_name, HostValue::Null),
                Some(HostReply::Unavailable(_))
            ));
        }
    }

    #[test]
    fn selector_readiness_is_a_void_notification_before_any_native_snapshot() {
        let snapshot = EditorSnapshot::default();
        assert!(matches!(
            service(&snapshot, READY_NOTIFICATION, HostValue::Null),
            Some(HostReply::Value(HostValue::Undefined))
        ));
        assert!(matches!(
            service(&snapshot, READY_NOTIFICATION, HostValue::Number(0.)),
            Some(HostReply::Unavailable(_))
        ));
        let wrong_bridge = request(
            HostBridge::SendGameMessage,
            READY_NOTIFICATION,
            HostValue::Null,
            None,
        );
        assert!(matches!(
            reply(&snapshot, &wrong_bridge),
            Some(HostReply::Unavailable(_))
        ));
        assert!(!snapshot.ready && snapshot.sim.is_none());
    }

    #[test]
    #[ignore = "requires an authorized retained native standalone draft"]
    fn queries_a_retained_native_draft_without_touching_the_game() {
        let path = std::path::PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_ORIGINAL_APPEARANCE_DRAFT").unwrap(),
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        assert!(path.starts_with(root.join(".local")));
        let draft = open_live_draft(&path).unwrap();
        let native = draft.appearance().unwrap().remove(0);
        let source = draft.live_source().unwrap();
        assert_eq!(native.sim_id, source.sim_id.0);
        assert_eq!(
            sha256(draft.original_live_sim().unwrap()),
            source.native_sha256
        );
        let outfit = native
            .base
            .outfits
            .iter()
            .find(|outfit| {
                outfit
                    .parts
                    .iter()
                    .any(|part| part.body_type != 0 && part.cas_part_id != 0)
            })
            .expect("retained native outfit");
        let body_type = outfit
            .parts
            .iter()
            .find(|part| part.body_type != 0 && part.cas_part_id != 0)
            .unwrap()
            .body_type;
        let snapshot = snapshot(
            &native,
            SaveFormSelector::Base,
            Some(outfit.outfit_index),
            None,
        );
        assert!(matches!(
            service(&snapshot, BODY_TYPE, selection(body_type, true)),
            Some(HostReply::Value(HostValue::Bool(true)))
        ));
        let absent = (1..=4096)
            .find(|check| !outfit.parts.iter().any(|part| part.body_type == *check))
            .unwrap();
        assert!(matches!(
            service(&snapshot, BODY_TYPE, selection(absent, true)),
            Some(HostReply::Value(HostValue::Bool(false)))
        ));
        assert!(matches!(
            service(&snapshot, PART_OR_TATTOO, HostValue::Number(0.)),
            Some(HostReply::Value(HostValue::Bool(false)))
        ));
    }
}
