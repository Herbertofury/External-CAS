// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only replies for the local document and its last mirrored selector row.
use crate::{HostBridge, HostReply, HostRequest, HostValue as V, actor::EditorSnapshot, skewer_event::SkewerScope};
use std::sync::Mutex;

#[derive(Clone)]
struct MirroredSelection {
    revision: u64,
    sim_id: u64,
    row_index: i32,
    scope: SkewerScope,
    delivered: bool,
    rows: Vec<u64>,
    pending: Option<u64>,
}

#[derive(Default)]
pub(super) struct SelectorSession(Mutex<Option<MirroredSelection>>);

impl SelectorSession {
    /// Called after the skewer packet passes its source, scope and row checks.
    pub(super) fn begin(&self, scope: SkewerScope, snapshot: &EditorSnapshot, packet: &V) -> Result<(), String> {
        let V::Object(packet) = packet else { return Err("Mirrored selector payload has no roster".into()); };
        let row_index = signed(packet.get("selected_sim")).ok_or("Mirrored selector has no selected row")?;
        let sim = snapshot.sim.as_ref().ok_or("Mirrored selector has no active document")?;
        let Some(V::List(rows)) = packet.get("sim_data") else { return Err("Mirrored selector has no native rows".into()); };
        if !matches!(usize::try_from(row_index).ok().and_then(|row| rows.get(row)),
            Some(V::Object(row)) if row.get("simId") == Some(&V::String(sim.sim_id.to_string())))
        {
            return Err("Mirrored selector row does not own the active Sim".into());
        }
        if scope != SkewerScope::StandaloneExistingSim
            && verified_count(snapshot).is_none_or(|count| count as usize != rows.len())
        {
            return Err("Selector roster does not match verified household membership".into());
        }
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            let V::Object(row) = row else { return Err("Selector row is not an object".into()); };
            let Some(V::String(id)) = row.get("simId") else { return Err("Selector row has no Sim ID".into()); };
            ids.push(id.parse::<u64>().map_err(|_| "Selector row contains an invalid Sim ID")?);
        }
        let mut state = self.0.lock().map_err(|_| "Selector document state unavailable")?;
        *state = Some(MirroredSelection {
            revision: snapshot.revision, sim_id: sim.sim_id, row_index, scope, delivered: false,
            rows: ids, pending: None,
        });
        Ok(())
    }

    pub(super) fn finish(&self, delivered: bool) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| "Selector document state unavailable")?;
        if !delivered {
            *state = None;
        } else if let Some(document) = state.as_mut() {
            document.delivered = true;
        }
        Ok(())
    }

    pub(super) fn reply(&self, snapshot: &EditorSnapshot, request: &HostRequest) -> Option<HostReply> {
        let state = self.0.lock().ok()?;
        let document = state.as_ref().filter(|document| {
            snapshot.ready && snapshot.revision == document.revision
                && snapshot.sim.as_ref().is_some_and(|sim| {
                    sim.sim_id != 0 && sim.sim_id == document.sim_id
                        && sim.observed_fields.get("occultLayer") == Some(&V::Number(0.0))
                })
        });
        let standalone = snapshot.ready && snapshot.sim.as_ref().is_some_and(|sim| {
            sim.sim_id != 0 && snapshot.service_replies.get(super::STANDALONE_DOCUMENT_KEY)
                == Some(&V::String(sim.sim_id.to_string()))
        });
        let named = |name: &V| matches!(name, V::String(name) if name == &request.name);
        let reply = match (request.name.as_str(), &request.bridge, request.args.as_slice()) {
            ("CasSelectSim", HostBridge::CallGameService, [name, V::Number(row), V::Bool(false)])
                if named(name) && signed(Some(&V::Number(*row))).is_some()
                    && (document.is_some() || standalone || verified_count(snapshot).is_some()) =>
            {
                V::Bool(document.is_some_and(|current| current.delivered && *row == f64::from(current.row_index)))
            }
            ("GetFamilyInfo", HostBridge::CallGameService, [name, V::Null, V::Bool(false)])
                if named(name) && standalone && !snapshot.service_replies.contains_key("GetFamilyInfo")
                    && !snapshot.service_replies.contains_key("CASGetNumSimsInFamily") => V::Null,
            ("CasSelectOccultForm", HostBridge::CallGameService, [name, V::Object(fields), V::Bool(false)])
                if named(name) && document.is_some_and(|current| current.delivered)
                    && fields.len() == 1 && fields.get("select") == Some(&V::Bool(false)) => V::Undefined,
            ("CASCanDeleteNonBabySim", HostBridge::CallGameService, [name, V::Object(fields), V::Bool(false)])
                if named(name) && fields.len() == 1
                    && document.is_some_and(|current| current.scope == SkewerScope::StandaloneExistingSim
                        && fields.get("simId") == Some(&V::String(current.sim_id.to_string())))
                    && !snapshot.action_services.contains("CasRemoveSim") => V::Bool(false),
            // CASLibrary still broadcasts the original event to local listeners.
            ("HideEquippedTraits", HostBridge::SendGameMessage, [name, V::Null])
                if named(name) && document.is_some_and(|current| current.delivered) => V::Bool(false),
            _ => return None,
        };
        Some(HostReply::Value(reply))
    }

    /// Resolve an exact mirror row to a local owner. The source caller still
    /// receives false until a new, actor-confirmed active roster is delivered.
    pub(super) fn queue_switch(&self, snapshot: &EditorSnapshot, request: &HostRequest) -> Option<u64> {
        if request.name != "CasSelectSim" || request.bridge != HostBridge::CallGameService
            || !snapshot.ready || !snapshot.action_services.contains("CasSelectSim")
        {
            return None;
        }
        let [V::String(name), row, V::Bool(false)] = request.args.as_slice() else { return None };
        if name != "CasSelectSim" { return None; }
        let row = usize::try_from(signed(Some(row))?).ok()?;
        let active = snapshot.sim.as_ref()?;
        let mut state = self.0.lock().ok()?;
        let mirror = state.as_mut()?;
        if !mirror.delivered || mirror.pending.is_some() || mirror.revision != snapshot.revision || mirror.sim_id != active.sim_id
            || active.observed_fields.get("occultLayer") != Some(&V::Number(0.0))
            || mirror.scope != SkewerScope::WorkingHousehold
        {
            return None;
        }
        let target = *mirror.rows.get(row)?;
        if target == mirror.sim_id || target == 0 {
            return None;
        }
        mirror.pending = Some(request.request_id);
        Some(target)
    }

    pub(super) fn release_switch(&self, request_id: u64) {
        if let Ok(mut state) = self.0.lock()
            && let Some(current) = state.as_mut()
            && current.pending == Some(request_id)
        {
            current.pending = None;
        }
    }
}

fn verified_count(snapshot: &EditorSnapshot) -> Option<i32> {
    if !snapshot.ready || snapshot.sim.as_ref().is_none_or(|sim| sim.sim_id == 0) {
        return None;
    }
    let Some(V::Object(count)) = snapshot.service_replies.get("CASGetNumSimsInFamily") else { return None };
    signed(count.get("numSims")).filter(|size| *size > 0)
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
    use crate::actor::ObservedSimInfo;

    fn packet(selected: i32, ids: &[u64]) -> V {
        V::Object([
            ("selected_sim".into(), V::Number(f64::from(selected))),
            ("sim_data".into(), V::List(ids.iter().map(|id| {
                V::Object([("simId".into(), V::String(id.to_string()))].into())
            }).collect())),
        ].into())
    }

    #[test]
    fn working_household_request_is_queued_once_and_confirms_only_the_new_mirrored_owner() {
        let session = SelectorSession::default();
        let ids = [81, 92];
        let mut snapshot = EditorSnapshot {
            revision: 7,
            ready: true,
            sim: Some(ObservedSimInfo {
                sim_id: ids[0], first_name: String::new(), last_name: String::new(),
                age: Some(16), gender: Some(4096), species_type: Some(1),
                observed_fields: [("occultLayer".into(), V::Number(0.0))].into(),
            }),
            service_replies: [(
                "CASGetNumSimsInFamily".into(),
                V::Object([("numSims".into(), V::Number(2.0))].into()),
            )].into(),
            action_services: ["CasSelectSim".to_string()].into(),
            ..Default::default()
        };
        let request = HostRequest {
            request_id: 3, bridge: HostBridge::CallGameService, name: "CasSelectSim".into(),
            args: vec![V::String("CasSelectSim".into()), V::Number(1.0), V::Bool(false)],
        };
        session.begin(SkewerScope::WorkingHousehold, &snapshot, &packet(0, &ids)).unwrap();
        assert_eq!(session.queue_switch(&snapshot, &request), None);
        session.finish(true).unwrap();
        assert_eq!(session.queue_switch(&snapshot, &request), Some(ids[1]));
        assert!(matches!(session.reply(&snapshot, &request), Some(HostReply::Value(V::Bool(false)))));
        assert_eq!(session.queue_switch(&snapshot, &request), None);
        session.release_switch(request.request_id);
        assert_eq!(session.queue_switch(&snapshot, &request), Some(ids[1]));
        snapshot.revision += 1;
        snapshot.sim.as_mut().unwrap().sim_id = ids[1];
        assert!(matches!(session.reply(&snapshot, &request), Some(HostReply::Value(V::Bool(false)))));
        session.begin(SkewerScope::WorkingHousehold, &snapshot, &packet(1, &ids)).unwrap();
        assert!(matches!(session.reply(&snapshot, &request), Some(HostReply::Value(V::Bool(false)))));
        session.finish(true).unwrap();
        assert!(matches!(session.reply(&snapshot, &request), Some(HostReply::Value(V::Bool(true)))));
    }

    #[test]
    fn sole_document_selection_requires_a_current_acknowledged_roster() {
        let session = SelectorSession::default();
        let id = 9_007_199_254_740_993u64;
        let mut snapshot = EditorSnapshot {
            revision: 7,
            ready: true,
            sim: Some(ObservedSimInfo {
                sim_id: id,
                first_name: String::new(),
                last_name: String::new(),
                age: Some(16),
                gender: Some(4096),
                species_type: Some(1),
                observed_fields: [("occultLayer".into(), V::Number(0.0))].into(),
            }),
            ..Default::default()
        };
        let call = |name: &str, payload: V| HostRequest {
            request_id: 1,
            name: name.into(),
            bridge: HostBridge::CallGameService,
            args: vec![V::String(name.into()), payload, V::Bool(false)],
        };
        let select = call("CasSelectSim", V::Number(0.0));
        let delete = call("CASCanDeleteNonBabySim", V::Object([("simId".into(), V::String(id.to_string()))].into()));
        assert!(session.reply(&snapshot, &select).is_none());
        snapshot.service_replies.insert(super::super::STANDALONE_DOCUMENT_KEY.into(), V::String(id.to_string()));
        assert!(matches!(session.reply(&snapshot, &call("GetFamilyInfo", V::Null)), Some(HostReply::Value(V::Null))));
        assert!(session.reply(&snapshot, &call("GetFamilyInfo", V::String("12".into()))).is_none());
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(false)))));
        let standalone = packet(0, &[id]);
        session.begin(SkewerScope::StandaloneExistingSim, &snapshot, &standalone).unwrap();
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(false)))));
        assert!(matches!(session.reply(&snapshot, &delete), Some(HostReply::Value(V::Bool(false)))));
        session.finish(true).unwrap();
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(true)))));
        assert!(matches!(session.reply(&snapshot, &call("CasSelectSim", V::Number(1.0))), Some(HostReply::Value(V::Bool(false)))));
        assert!(session.reply(&snapshot, &call("CasSelectSim", V::String("0".into()))).is_none());
        for alternate in [true, false] {
            let form = call("CasSelectOccultForm", V::Object([("select".into(), V::Bool(alternate))].into()));
            assert_eq!(matches!(session.reply(&snapshot, &form), Some(HostReply::Value(V::Undefined))), !alternate);
        }
        snapshot.revision += 1;
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(false)))));
        session.begin(SkewerScope::StandaloneExistingSim, &snapshot, &standalone).unwrap();
        session.finish(false).unwrap();
        assert!(session.reply(&snapshot, &delete).is_none());
        snapshot.service_replies.clear();
        let family = packet(1, &[id - 1, id]);
        assert!(session.begin(SkewerScope::VerifiedHousehold, &snapshot, &family).is_err());
        snapshot.service_replies.insert(
            "CASGetNumSimsInFamily".into(), V::Object([("numSims".into(), V::Number(2.0))].into()),
        );
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(false)))));
        session.begin(SkewerScope::VerifiedHousehold, &snapshot, &family).unwrap();
        session.finish(true).unwrap();
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(false)))));
        assert!(matches!(session.reply(&snapshot, &call("CasSelectSim", V::Number(1.0))), Some(HostReply::Value(V::Bool(true)))));
        assert!(session.reply(&snapshot, &call("GetFamilyInfo", V::Null)).is_none());
    }
}
