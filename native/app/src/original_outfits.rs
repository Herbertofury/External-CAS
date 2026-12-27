//! Native working-document outfit reads for the reviewed OutfitColorSync ABI.
use external_cas_source_ui::{HostBridge, HostRequest, HostValue as V, actor::EditorSnapshot};
use external_cas_tray::{AppearanceForm, sha256};
use std::collections::BTreeSet;

pub(super) const CURRENT: &str = "CasGetCurrSimOutfitSlot";
pub(super) const PLANNED: &str = "CasGetPlannedOutfits";
pub(super) const SELECT: &str = "CasSelectPlannedOutfit";
pub(super) const PLAN: &str = "outfitPlan";

/// Keep the category and category-relative index from every verified native
/// outfit of the selected form. This describes the local working document.
pub(super) fn project(form: &AppearanceForm, active_index: usize) -> Result<V, String> {
    if active_index >= form.outfits.len() {
        return Err("The selected native outfit is absent".into());
    }
    let mut slots = BTreeSet::new();
    let mut plan = Vec::with_capacity(form.outfits.len());
    for (ordinal, outfit) in form.outfits.iter().enumerate() {
        let category = outfit.category.ok_or("Native outfit category is absent")? as i32;
        let index = u8::try_from(outfit.category_index).map_err(|_| "Native outfit slot exceeds its wire extent")?;
        if outfit.outfit_index != ordinal || outfit.outfit_id == 0
            || !slots.insert((category, index)) || outfit.native.bytes.is_empty()
            || sha256(&outfit.native.bytes) != outfit.native.sha256
        {
            return Err("The native form has an invalid or ambiguous outfit slot".into());
        }
        plan.push(object([
            ("outfit_type", V::Number(f64::from(category))),
            ("outfit_index", V::Number(f64::from(index))),
            ("selected", V::Bool(ordinal == active_index)),
        ]));
    }
    Ok(V::List(plan))
}

pub(super) fn current(snapshot: &EditorSnapshot, request: &HostRequest) -> Result<V, String> {
    if !snapshot.ready || snapshot.sim.is_none()
        || request.bridge != HostBridge::CallGameService
        || !matches!(request.args.as_slice(), [V::String(name), V::Null, V::Bool(false)] if name == CURRENT)
    {
        return Err("The current original outfit query must use its exact synchronous selector".into());
    }
    let packet = snapshot.reply(CURRENT)?.ok_or("The original current outfit slot is unobserved")?;
    let V::Object(fields) = &packet else {
        return Err("The native current outfit reply is not a slot object".into());
    };
    if !valid_slot(fields) {
        return Err("The native current outfit slot has invalid wire identity".into());
    }
    Ok(packet)
}

pub(super) fn query(snapshot: &EditorSnapshot, appearance: &std::collections::BTreeMap<String, V>, request: &HostRequest) -> Result<V, String> {
    let [V::String(name), selector, V::Bool(false)] = request.args.as_slice() else {
        return Err("Original outfit requests require the reviewed synchronous ABI".into());
    };
    if request.bridge != HostBridge::CallGameService || name != &request.name {
        return Err("Original outfit request bridge differs".into());
    }
    let Some(V::List(plan)) = appearance.get(PLAN) else {
        return Err("The current form has no verified native outfit plan".into());
    };
    let Some(V::Object(current)) = snapshot.service_replies.get(CURRENT) else {
        return Err("The active working-document outfit slot is unobserved".into());
    };
    if !valid_slot(current) {
        return Err("The active working-document outfit slot has invalid wire identity".into());
    }
    let active = plan.iter().filter_map(|row| {
        let V::Object(fields) = row else { return None };
        (fields.get("selected") == Some(&V::Bool(true))).then_some(fields)
    }).collect::<Vec<_>>();
    let [active] = active.as_slice() else {
        return Err("The native outfit plan does not have one selected slot".into());
    };
    if ["outfit_type", "outfit_index"].iter().any(|key| active.get(*key) != current.get(*key)) {
        return Err("The native outfit plan no longer matches the active slot".into());
    }
    match name.as_str() {
        PLANNED => {
            let kind = signed(Some(selector)).ok_or("Original outfit plan selector is not an Int32 category")?;
            let mut rows = Vec::new();
            for row in plan {
                let V::Object(fields) = row else { return Err("Native outfit plan row has invalid shape".into()); };
                if signed(fields.get("outfit_type")) == Some(kind) {
                    let Some(V::Number(index)) = fields.get("outfit_index") else {
                        return Err("Native outfit plan row has no slot index".into());
                    };
                    let Some(V::Bool(selected)) = fields.get("selected") else {
                        return Err("Native outfit plan row has no selection flag".into());
                    };
                    rows.push(object([
                        ("outfit_index", V::Number(*index)),
                        ("selected", V::Bool(*selected)),
                    ]));
                }
            }
            if rows.is_empty() {
                return Err("The requested outfit category has no verified existing slots".into());
            }
            Ok(object([("outfit_list", V::List(rows))]))
        }
        SELECT if matches!(selector, V::Object(fields) if fields == current) => Ok(V::Undefined),
        SELECT => Err("Only the exact already-active native outfit can be acknowledged".into()),
        _ => Err("Unhandled original outfit service".into()),
    }
}

fn valid_slot(fields: &std::collections::BTreeMap<String, V>) -> bool {
    fields.len() == 2 && signed(fields.get("outfit_type")).is_some()
        && signed(fields.get("outfit_index")).and_then(|v| u8::try_from(v).ok()).is_some()
}

fn object<const N: usize>(pairs: [(&str, V); N]) -> V {
    V::Object(pairs.into_iter().map(|(key, value)| (key.into(), value)).collect())
}

fn signed(value: Option<&V>) -> Option<i32> {
    match value {
        Some(V::Number(number)) if number.fract() == 0.0
            && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(number) => Some(*number as i32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::original_appearance::{SNAPSHOT_KEY, reply};
    use external_cas_source_ui::{HostReply, actor::ObservedSimInfo};

    fn request(name: &str, selector: V, asynchronous: bool) -> HostRequest {
        HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: name.into(),
            args: vec![V::String(name.into()), selector, V::Bool(asynchronous)],
        }
    }

    #[test]
    #[ignore = "requires an authorized retained native Sim capture"]
    fn retained_native_appearance_supplies_outfit_rows_and_only_the_matching_active_selection() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use external_cas_tray::{ProjectDraft, live_draft::LiveDraftSource, saves::SaveFormSelector};

        let path = std::env::var_os("EXTERNAL_CAS_RETAINED_LIVE_CAPTURE").expect("select native capture");
        let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let result = &data["result"];
        let source: LiveDraftSource = serde_json::from_value(serde_json::json!({
            "sim_id": result["sim_id"],
            "save_guid": result["save_guid"],
            "history_lane": result["history_lane"],
            "history_node": result["history_node"],
            "native_sha256": result["native_sha256"],
        })).unwrap();
        let raw = STANDARD.decode(result["native_base64"].as_str().unwrap()).unwrap();
        let draft = ProjectDraft::from_live(source, raw).unwrap();
        let native = draft.appearance().unwrap().remove(0);
        let index = native.base.current_outfit_match.expect("capture records the current base outfit");
        let outfit = &native.base.outfits[index];
        let kind = outfit.category.unwrap() as i32;
        let slot = object([
            ("outfit_type", V::Number(f64::from(kind))),
            ("outfit_index", V::Number(outfit.category_index as f64)),
        ]);
        let appearance = crate::original_appearance::project(&native, &SaveFormSelector::Base, Some(index), None).unwrap();
        let mut snapshot = EditorSnapshot {
            revision: 7,
            ready: true,
            sim: Some(ObservedSimInfo {
                sim_id: native.sim_id,
                first_name: String::new(),
                last_name: String::new(),
                age: native.age,
                gender: native.gender,
                species_type: native.extended_species,
                observed_fields: Default::default(),
            }),
            service_replies: [(SNAPSHOT_KEY.into(), appearance), (CURRENT.into(), slot.clone())].into(),
            ..Default::default()
        };
        assert!(matches!(reply(&snapshot, &request(CURRENT, V::Null, false)), Some(HostReply::Value(value)) if value == slot));
        assert!(matches!(reply(&snapshot, &request(CURRENT, V::Number(0.0), false)), Some(HostReply::Unavailable(_))));
        assert!(matches!(reply(&snapshot, &request(SELECT, slot.clone(), false)), Some(HostReply::Value(V::Undefined))));
        assert!(matches!(reply(&snapshot, &request(SELECT, slot.clone(), true)), Some(HostReply::Unavailable(_))));
        let query = request(PLANNED, V::Number(f64::from(kind)), false);
        let Some(HostReply::Value(V::Object(packet))) = reply(&snapshot, &query) else {
            panic!("expected the captured category's outfit plan");
        };
        let expected = native.base.outfits.iter().filter(|slot| slot.category == outfit.category).map(|slot| {
            object([
                ("outfit_index", V::Number(slot.category_index as f64)),
                ("selected", V::Bool(slot.outfit_index == index)),
            ])
        }).collect();
        assert_eq!(packet["outfit_list"], V::List(expected));

        let other = native.base.outfits.iter().find(|other| other.outfit_index != index).unwrap();
        let other_slot = object([
            ("outfit_type", V::Number(f64::from(other.category.unwrap() as i32))),
            ("outfit_index", V::Number(other.category_index as f64)),
        ]);
        assert!(matches!(reply(&snapshot, &request(SELECT, other_slot.clone(), false)), Some(HostReply::Unavailable(_))));
        snapshot.service_replies.insert(CURRENT.into(), other_slot);
        assert!(matches!(reply(&snapshot, &query), Some(HostReply::Unavailable(_))));
    }
}
