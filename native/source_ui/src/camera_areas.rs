//! Original ShiftCameraTunables host packets, with observed visibility only.

use crate::{HostBridge, HostRequest, HostValue};
use external_cas_room::SourceUiCameraArea;
use std::collections::{BTreeMap, BTreeSet};

pub const SERVICES: [&str; 4] = [
    "CasRegisterUIArea",
    "CasNotifyUIAreaVisible",
    "CasClearCachedUIVisibilityMap",
    "CasUIStageResized",
];
const MAX_AREAS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraAreaEvent {
    Register { id: u32, delta_x: i32 },
    Visibility { id: u32, visible: bool },
    ClearVisibility,
    StageResized,
}

pub(crate) fn parse(request: &HostRequest) -> Result<CameraAreaEvent, String> {
    use HostValue as Value;
    if request.bridge != HostBridge::CallGameService
        || !matches!(request.args.first(), Some(Value::String(name)) if name == &request.name)
    {
        return Err("CAS camera area requires its original service envelope".into());
    }
    match request.name.as_str() {
        name @ ("CasRegisterUIArea" | "CasNotifyUIAreaVisible") => {
            // Installed CommunicationManager.CallGameService defaults the
            // flag to false and forwards it to ExternalInterface even when
            // ShiftCameraTunables omits it.
            let [_, Value::Object(fields), Value::Bool(false)] = request.args.as_slice() else {
                return Err(
                    "CAS camera area requires its original object and synchronous false flag"
                        .into(),
                );
            };
            let number = |key, minimum, maximum| match fields.get(key) {
                Some(Value::Number(v))
                    if v.is_finite() && v.fract() == 0. && *v >= minimum && *v <= maximum =>
                {
                    Ok(*v as i32)
                }
                _ => Err(format!("CAS camera area {key} requires a bounded integer")),
            };
            let id = number("id", 1., 65535.)? as u32;
            if fields.len() != 2 {
                return Err("CAS camera area object has an unexpected field count".into());
            }
            if name == "CasRegisterUIArea" {
                Ok(CameraAreaEvent::Register {
                    id,
                    delta_x: number("deltaX", -8192., 8192.)?,
                })
            } else if let Some(Value::Bool(visible)) = fields.get("visible") {
                Ok(CameraAreaEvent::Visibility {
                    id,
                    visible: *visible,
                })
            } else {
                Err("CAS camera area visibility requires an original Boolean".into())
            }
        }
        name @ ("CasClearCachedUIVisibilityMap" | "CasUIStageResized") => {
            if !matches!(request.args.as_slice(), [_, Value::Null, Value::Bool(true)]) {
                return Err(
                    "CAS camera area stage event requires original Null and asynchronous true"
                        .into(),
                );
            }
            Ok(if name == "CasClearCachedUIVisibilityMap" {
                CameraAreaEvent::ClearVisibility
            } else {
                CameraAreaEvent::StageResized
            })
        }
        _ => Err("Unknown original CAS camera area service".into()),
    }
}

/// Retained packets belonging to one original movie runtime. The app resets
/// this state when replacing the source VM. Registrations and visibility have
/// distinct lifetimes within that runtime.
#[derive(Debug, Default)]
pub struct CameraAreaState {
    registered: BTreeMap<u32, Option<i32>>,
    visible: BTreeSet<u32>,
}

impl CameraAreaState {
    pub fn observe(&mut self, event: CameraAreaEvent) -> Result<(), String> {
        match event {
            CameraAreaEvent::Register { id, delta_x } => {
                if let Some(existing) = self.registered.get_mut(&id) {
                    if *existing != Some(delta_x) {
                        *existing = None;
                        return Err("CAS camera area was registered with conflicting deltas".into());
                    }
                } else if self.registered.len() < MAX_AREAS {
                    self.registered.insert(id, Some(delta_x));
                } else {
                    return Err("CAS camera area registration budget exceeded".into());
                }
            }
            CameraAreaEvent::Visibility { id, visible: true } => {
                if self.visible.len() >= MAX_AREAS && !self.visible.contains(&id) {
                    return Err("CAS camera area visibility budget exceeded".into());
                }
                self.visible.insert(id);
            }
            CameraAreaEvent::Visibility { id, visible: false } => {
                self.visible.remove(&id);
            }
            CameraAreaEvent::ClearVisibility => self.visible.clear(),
            CameraAreaEvent::StageResized => {}
        }
        Ok(())
    }

    /// Resolve one independently qualified visible pane. Visibility of extra
    /// or unknown panes requires its own composition evidence.
    pub fn active(&self) -> Result<Option<SourceUiCameraArea>, String> {
        let mut observed = self.visible.iter();
        let Some(&id) = observed.next() else {
            return Ok(None);
        };
        if observed.next().is_some() {
            return Err("Simultaneous CAS UI camera areas require composition evidence".into());
        }
        let Some(Some(delta_x)) = self.registered.get(&id) else {
            return Err("Visible CAS camera area lacks a unique registration".into());
        };
        SourceUiCameraArea::from_registration(id, *delta_x).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HostValue::{Bool, Null, Number, Object, String as Name};

    fn request(service: &str, suffix: impl IntoIterator<Item = HostValue>) -> HostRequest {
        HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: service.into(),
            args: std::iter::once(Name(service.into()))
                .chain(suffix)
                .collect(),
        }
    }

    #[test]
    fn installed_wrapper_forwards_false_for_registration_and_visibility() {
        let mut state = CameraAreaState::default();
        for (service, fields, expected) in [
            (
                "CasRegisterUIArea",
                [("id".into(), Number(1.)), ("deltaX".into(), Number(260.))],
                CameraAreaEvent::Register {
                    id: 1,
                    delta_x: 260,
                },
            ),
            (
                "CasNotifyUIAreaVisible",
                [("id".into(), Number(1.)), ("visible".into(), Bool(true))],
                CameraAreaEvent::Visibility {
                    id: 1,
                    visible: true,
                },
            ),
        ] {
            let payload = Object(BTreeMap::from(fields));
            let event = parse(&request(service, [payload.clone(), Bool(false)])).unwrap();
            assert_eq!(event, expected);
            state.observe(event).unwrap();
            assert!(parse(&request(service, [payload.clone()])).is_err());
            assert!(parse(&request(service, [payload.clone(), Bool(true)])).is_err());
            assert!(parse(&request(service, [payload, Bool(false), Null])).is_err());
        }
        assert_eq!(
            state.active().unwrap(),
            Some(SourceUiCameraArea::Personality)
        );
    }

    #[test]
    fn installed_stage_events_forward_null_and_true() {
        for (service, expected) in [
            (
                "CasClearCachedUIVisibilityMap",
                CameraAreaEvent::ClearVisibility,
            ),
            ("CasUIStageResized", CameraAreaEvent::StageResized),
        ] {
            assert_eq!(
                parse(&request(service, [Null, Bool(true)])).unwrap(),
                expected
            );
            assert!(parse(&request(service, [Null, Bool(false)])).is_err());
            assert!(parse(&request(service, [Object(BTreeMap::new()), Bool(true)])).is_err());
            assert!(parse(&request(service, [Null, Bool(true), Null])).is_err());
        }
    }
}
