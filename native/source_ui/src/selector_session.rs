// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only acknowledgements for the mirrored sole document and base layer.
use crate::{HostBridge, HostReply, HostRequest, HostValue as V, actor::EditorSnapshot, skewer_event::SkewerScope};
use std::sync::Mutex;

#[derive(Clone, Copy)]
struct SoleDocument {
    revision: u64,
    sim_id: u64,
    delivered: bool,
}

#[derive(Default)]
pub(super) struct SelectorSession(Mutex<Option<SoleDocument>>);

impl SelectorSession {
    /// Called after the skewer packet passes its source, scope and row checks.
    pub(super) fn begin(&self, scope: SkewerScope, snapshot: &EditorSnapshot) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| "Selector document state unavailable")?;
        *state = match scope {
            SkewerScope::StandaloneExistingSim => snapshot.sim.as_ref().map(|sim| SoleDocument {
                revision: snapshot.revision, sim_id: sim.sim_id, delivered: false,
            }),
            SkewerScope::VerifiedHousehold => None,
        };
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
        let document = (*self.0.lock().ok()?).filter(|document| {
            snapshot.ready && snapshot.revision == document.revision
                && snapshot.sim.as_ref().is_some_and(|sim| {
                    sim.sim_id != 0 && sim.sim_id == document.sim_id
                        && sim.observed_fields.get("occultLayer") == Some(&V::Number(0.0))
                })
        })?;
        let named = |name: &V| matches!(name, V::String(name) if name == &request.name);
        let reply = match (request.name.as_str(), &request.bridge, request.args.as_slice()) {
            ("CasSelectSim", HostBridge::CallGameService, [name, V::Number(row), V::Bool(false)])
                if named(name) && *row == 0.0 && document.delivered => V::Bool(true),
            ("CasSelectOccultForm", HostBridge::CallGameService, [name, V::Object(fields), V::Bool(false)])
                if named(name) && document.delivered
                    && fields.len() == 1 && fields.get("select") == Some(&V::Bool(false)) => V::Undefined,
            ("CASCanDeleteNonBabySim", HostBridge::CallGameService, [name, V::Object(fields), V::Bool(false)])
                if named(name) && fields.len() == 1
                    && fields.get("simId") == Some(&V::String(document.sim_id.to_string()))
                    && !snapshot.action_services.contains("CasRemoveSim") => V::Bool(false),
            // CASLibrary still broadcasts the original event to local listeners.
            ("HideEquippedTraits", HostBridge::SendGameMessage, [name, V::Null])
                if named(name) && document.delivered => V::Bool(false),
            _ => return None,
        };
        Some(HostReply::Value(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::ObservedSimInfo;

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
        session.begin(SkewerScope::StandaloneExistingSim, &snapshot).unwrap();
        assert!(session.reply(&snapshot, &select).is_none());
        assert!(matches!(session.reply(&snapshot, &delete), Some(HostReply::Value(V::Bool(false)))));
        session.finish(true).unwrap();
        assert!(matches!(session.reply(&snapshot, &select), Some(HostReply::Value(V::Bool(true)))));
        assert!(session.reply(&snapshot, &call("CasSelectSim", V::Number(1.0))).is_none());
        assert!(session.reply(&snapshot, &call("CasSelectSim", V::String("0".into()))).is_none());
        for alternate in [true, false] {
            let form = call("CasSelectOccultForm", V::Object([("select".into(), V::Bool(alternate))].into()));
            assert_eq!(matches!(session.reply(&snapshot, &form), Some(HostReply::Value(V::Undefined))), !alternate);
        }
        snapshot.revision += 1;
        assert!(session.reply(&snapshot, &select).is_none());
        session.begin(SkewerScope::StandaloneExistingSim, &snapshot).unwrap();
        session.finish(false).unwrap();
        assert!(session.reply(&snapshot, &delete).is_none());
        session.begin(SkewerScope::VerifiedHousehold, &snapshot).unwrap();
        session.finish(true).unwrap();
        assert!(session.reply(&snapshot, &select).is_none());
    }
}
