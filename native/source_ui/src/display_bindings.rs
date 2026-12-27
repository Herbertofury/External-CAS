// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed original DisplayObjectUtils request boundary. Native scene projection
//! remains the app's responsibility; parsing never changes source visibility.
use crate::{HostBridge, HostRequest, HostValue as V};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AxisClamp {
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
}
impl AxisClamp {
    /// Original non-edge binding applies max(position,min), then min(...,max).
    /// Retain that order even if source bounds reverse during initial layout.
    pub fn apply(self, value: f64) -> f64 {
        let value = self.minimum.map_or(value, |minimum| value.max(minimum));
        self.maximum.map_or(value, |maximum| value.min(maximum))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayBindingOperation {
    Bind {
        display_object: u64,
        object_id: Option<String>,
        attach_point: Option<String>,
        /// Native E53CD0 initializes missing axes to0 and narrows Numbers to
        /// float32. These f64 values represent those exact observed float32s;
        /// the original request separately retains the source doubles.
        world_offset: [f64; 3],
        view_offset: [f64; 3],
        screen_offset: [f64; 3],
        clamp_x: Option<AxisClamp>,
        clamp_y: Option<AxisClamp>,
        clamp_z: Option<AxisClamp>,
        lock_x: bool,
        lock_y: bool,
        lock_z: bool,
        lock_visibility: bool,
    },
    Unbind {
        display_object: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAttachment {
    Follow,
    Locked,
}

impl DisplayBindingOperation {
    pub fn display_object(&self) -> u64 {
        match self {
            Self::Bind { display_object, .. } | Self::Unbind { display_object } => *display_object,
        }
    }

    /// CASCustomizer's installed cursor attachment uses MOUSE without an
    /// object selector. Initialize and StopMouseDragging follow the pointer;
    /// the free-rotate branch locks both stage coordinates. These observed
    /// forms have no world/view/screen adjustments, clamps or visibility lock.
    pub fn mouse_attachment(&self) -> Result<Option<MouseAttachment>, String> {
        let Self::Bind {
            object_id,
            attach_point,
            world_offset,
            view_offset,
            screen_offset,
            clamp_x,
            clamp_y,
            clamp_z,
            lock_x,
            lock_y,
            lock_z,
            lock_visibility,
            ..
        } = self else { return Ok(None); };
        if attach_point.as_deref() != Some("MOUSE") {
            return Ok(None);
        }
        if object_id.is_some()
            || [world_offset, view_offset, screen_offset].into_iter().any(|value| *value != [0.; 3])
            || [clamp_x, clamp_y, clamp_z].into_iter().any(Option::is_some)
            || *lock_z
            || *lock_visibility
            || lock_x != lock_y
        {
            return Err("Original MOUSE attachment is outside the qualified CAS cursor forms".into());
        }
        Ok(Some(if *lock_x { MouseAttachment::Locked } else { MouseAttachment::Follow }))
    }
}
#[derive(Clone, Debug)]
pub struct DisplayBindingRequest {
    /// Verified native editor revision when the source request was admitted.
    pub snapshot_revision: u64,
    pub request_id: u64,
    pub operation: DisplayBindingOperation,
    /// Preserve the exact original packet for provenance/unsupported diagnosis.
    pub original: HostRequest,
}
/// Projection of a specific still-current source binding in an accepted app
/// frame. Fractions refer to the complete physical UI render viewport.
#[derive(Clone, Debug, PartialEq)]
pub struct BindingPlacement {
    pub request_id: u64,
    pub snapshot_revision: u64,
    pub display_object: u64,
    pub viewport_fraction: [f64; 2],
}
#[derive(Clone, Debug)]
pub struct BindingApplication {
    pub placement: BindingPlacement,
    pub coordinates: AppliedPlacement,
}
#[derive(Clone, Debug)]
pub struct BindingRejection {
    pub placement: BindingPlacement,
    pub reason: String,
}
#[derive(Clone, Debug, Default)]
pub struct BindingBatchStatus {
    pub active: usize,
    pub applied: Vec<BindingApplication>,
    pub rejected: Vec<BindingRejection>,
    pub pending: usize,
    pub batch_error: Option<String>,
}
#[derive(Default)]
pub(crate) struct BindingRegistry {
    entries: std::collections::BTreeMap<u64, (DisplayBindingRequest, usize)>,
    bytes: usize,
}
const BINDING_BYTES: usize = 8 * 1024 * 1024;
fn charge_value(v: &V, depth: usize, total: &mut usize) -> Result<(), String> {
    if depth > 64 {
        return Err("Source binding request exceeds nested value budget".into());
    }
    *total = total
        .checked_add(16)
        .ok_or("Source binding request extent overflow")?;
    match v {
        V::String(s) => {
            *total = total
                .checked_add(s.len())
                .ok_or("Source binding String extent overflow")?
        }
        V::List(values) => {
            for value in values {
                charge_value(value, depth + 1, total)?;
            }
        }
        V::Object(values) => {
            for (key, value) in values {
                *total = total
                    .checked_add(key.len())
                    .ok_or("Source binding field extent overflow")?;
                charge_value(value, depth + 1, total)?;
            }
        }
        V::Number(n) if !n.is_finite() => {
            return Err("Source binding request contains nonfinite data".into());
        }
        _ => {}
    }
    if *total > BINDING_BYTES {
        return Err("Source binding metadata byte budget exceeded".into());
    }
    Ok(())
}
impl BindingRegistry {
    pub(crate) fn admit(&mut self, request: DisplayBindingRequest) -> Result<(), String> {
        let handle = request.operation.display_object();
        if self
            .entries
            .get(&handle)
            .is_some_and(|(previous, _)| previous.request_id >= request.request_id)
        {
            return Err("Stale source binding admission".into());
        }
        let mut charge = 512usize;
        for value in &request.original.args {
            charge_value(value, 0, &mut charge)?;
        }
        let previous = self.entries.get(&handle).map_or(0, |(_, charge)| *charge);
        let bytes = self
            .bytes
            .checked_sub(previous)
            .and_then(|n| n.checked_add(charge))
            .ok_or("Source binding metadata extent overflow")?;
        if bytes > BINDING_BYTES {
            return Err(
                "Source binding metadata byte budget exhausted; a fresh runtime is required".into(),
            );
        }
        // Keep bounded unbind tombstones: obsolete app projections and stale
        // source admission cannot resurrect the same retained object.
        self.entries.insert(handle, (request, charge));
        self.bytes = bytes;
        Ok(())
    }
    pub(crate) fn prepare(
        &self,
        placements: Vec<BindingPlacement>,
        revision: u64,
        published_revision: u64,
        backend: bool,
    ) -> (
        Vec<(BindingPlacement, DisplayBindingOperation)>,
        BindingBatchStatus,
    ) {
        let active = self
            .entries
            .values()
            .filter(|(r, _)| matches!(r.operation, DisplayBindingOperation::Bind { .. }))
            .count();
        let mut status = BindingBatchStatus {
            active,
            pending: active,
            ..Default::default()
        };
        if placements
            .len()
            .checked_mul(std::mem::size_of::<BindingPlacement>())
            .is_none_or(|bytes| bytes > BINDING_BYTES)
        {
            status.batch_error = Some("Source binding projection batch exceeds byte budget".into());
            return (Vec::new(), status);
        }
        let mut selected = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut duplicate = std::collections::BTreeSet::new();
        for p in &placements {
            if !seen.insert(p.display_object) {
                duplicate.insert(p.display_object);
            }
        }
        for p in placements {
            let reason = if !backend {
                Some("Native binding backend is not available in this frame")
            } else if p.snapshot_revision != revision || revision != published_revision {
                Some("Stale source binding projection snapshot")
            } else if duplicate.contains(&p.display_object) {
                Some("Duplicate source object in projection batch")
            } else if p.viewport_fraction.iter().any(|v| !v.is_finite()) {
                Some("Nonfinite source binding projection")
            } else {
                None
            };
            if let Some(reason) = reason {
                status.rejected.push(BindingRejection {
                    placement: p,
                    reason: reason.into(),
                });
                continue;
            }
            match self.entries.get(&p.display_object) {
                Some((request, _))
                    if request.request_id == p.request_id
                        && request.snapshot_revision <= revision
                        && matches!(request.operation, DisplayBindingOperation::Bind { .. }) =>
                {
                    selected.push((p, request.operation.clone()))
                }
                _ => status.rejected.push(BindingRejection {
                    placement: p,
                    reason: "Source binding was replaced, unbound or belongs to another runtime"
                        .into(),
                }),
            }
        }
        (selected, status)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedPlacement {
    pub stage_position: [f64; 2],
    pub local_position: [f64; 2],
}
/// Apply a caller-qualified native scene/bone/view projection to the real
/// source object. Input uses fractions of the actual UI render viewport.
/// This is a 2D coordinate seam; it never changes visibility, scale or depth.
/// The caller must separately qualify the declared scene/bone and projection.
pub fn apply_projection(
    player: &mut ruffle_core::Player,
    dimensions: [u32; 2],
    operation: &DisplayBindingOperation,
    viewport_fraction: [f64; 2],
) -> Result<AppliedPlacement, String> {
    use ruffle_core::focus_tracker::TDisplayObject;
    let DisplayBindingOperation::Bind {
        display_object,
        screen_offset,
        clamp_x,
        clamp_y,
        lock_x,
        lock_y,
        ..
    } = operation
    else {
        return Err("Unbound source object has no projection".into());
    };
    if dimensions.contains(&0) || viewport_fraction.iter().any(|value| !value.is_finite()) {
        return Err("Source viewport projection is nonfinite or has zero dimensions".into());
    }
    player.mutate_with_update_context(|context| {
        let object = context
            .external_interface
            .retained_avm2_value(*display_object)
            .and_then(|value| value.as_object())
            .and_then(|object| object.as_display_object())
            .ok_or("Source binding handle is not this runtime's retained DisplayObject")?;
        if !object.is_on_stage(context) {
            return Err("Source bound object is not on its original stage".into());
        }
        let parent = object
            .parent()
            .ok_or("Source bound object has no original parent")?;
        let inverse = context
            .stage
            .view_matrix()
            .inverse()
            .ok_or("Source stage viewport transform is singular")?;
        let physical = swf::Point::from_pixels(
            viewport_fraction[0] * f64::from(dimensions[0]),
            viewport_fraction[1] * f64::from(dimensions[1]),
        );
        let stage = inverse * physical;
        let mut stage_position = [
            stage.x.to_pixels() + screen_offset[0],
            stage.y.to_pixels() + screen_offset[1],
        ];
        if let Some(clamp) = clamp_x {
            stage_position[0] = clamp.apply(stage_position[0]);
        }
        if let Some(clamp) = clamp_y {
            stage_position[1] = clamp.apply(stage_position[1]);
        }
        let local = parent
            .global_to_local(swf::Point::from_pixels(
                stage_position[0],
                stage_position[1],
            ))
            .ok_or("Source binding parent transform is singular")?;
        if !*lock_x {
            object.set_x(local.x);
        }
        if !*lock_y {
            object.set_y(local.y);
        }
        Ok(AppliedPlacement {
            stage_position,
            local_position: [object.x().to_pixels(), object.y().to_pixels()],
        })
    })
}
fn object(value: &V) -> Result<&std::collections::BTreeMap<String, V>, String> {
    if let V::Object(fields) = value {
        Ok(fields)
    } else {
        Err("Original display binding payload is not an Object".into())
    }
}
fn finite(value: Option<&V>, name: &str) -> Result<f64, String> {
    match value {
        Some(V::Number(v)) if v.is_finite() && (*v as f32).is_finite() => Ok(f64::from(*v as f32)),
        _ => Err(format!(
            "Original display binding {name} is not finite Number"
        )),
    }
}
fn vector<const N: usize>(value: Option<&V>, names: [&str; N]) -> Result<[f64; N], String> {
    let Some(value) = value else {
        return Ok([0.; N]);
    };
    let fields = object(value)?;
    if fields.keys().any(|key| !names.contains(&key.as_str())) {
        return Err("Original display binding vector contains unsupported fields".into());
    }
    let mut values = [0.; N];
    for (index, name) in names.into_iter().enumerate() {
        if fields.contains_key(name) {
            values[index] = finite(fields.get(name), name)?;
        }
    }
    Ok(values)
}
fn clamp(value: Option<&V>) -> Result<Option<AxisClamp>, String> {
    value
        .map(|value| {
            let fields = object(value)?;
            if fields
                .keys()
                .any(|key| !matches!(key.as_str(), "min" | "max"))
            {
                return Err("Original binding clamp contains unsupported fields".into());
            }
            Ok(AxisClamp {
                minimum: fields
                    .get("min")
                    .map(|v| finite(Some(v), "min"))
                    .transpose()?,
                maximum: fields
                    .get("max")
                    .map(|v| finite(Some(v), "max"))
                    .transpose()?,
            })
        })
        .transpose()
}
fn optional_string(value: Option<&V>, name: &str) -> Result<Option<String>, String> {
    match value {
        None => Ok(None),
        Some(V::String(value)) => Ok(Some(value.clone())),
        _ => Err(format!("Original binding {name} is not String")),
    }
}
fn flag(value: Option<&V>, name: &str) -> Result<bool, String> {
    match value {
        None => Ok(false),
        Some(V::Bool(value)) => Ok(*value),
        _ => Err(format!("Original binding {name} is not Boolean")),
    }
}
/// Actual Navigation/FilterPane/DisplayObjectUtils coordinate and lock fields.
/// Rich occlusion/scaling/edge packets remain explicit unsupported requests;
/// parsing a scene/bone selector does not fabricate a matching native actor.
pub fn parse(request: &HostRequest) -> Result<DisplayBindingOperation, String> {
    if request.bridge != HostBridge::CallGameService {
        return Err("Display binding requires original CallGameService bridge".into());
    }
    let fields = object(
        request
            .payload()
            .ok_or("Original display binding payload absent")?,
    )?;
    let display_object = match fields.get("displayObject") {
        Some(V::Avm2Handle(handle)) if *handle != 0 => *handle,
        _ => {
            return Err(
                "Original display binding requires its retained VM DisplayObject handle".into(),
            );
        }
    };
    match request.name.as_str() {
        "BindDisplayObject" => {
            let known = [
                "displayObject",
                "objectId",
                "attachPoint",
                "worldOffset",
                "viewOffset",
                "screenOffset",
                "clampX",
                "clampY",
                "clampZ",
                "lockX",
                "lockY",
                "lockZ",
                "lockVisibility",
            ];
            let unsupported = fields
                .keys()
                .filter(|key| !known.contains(&key.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if !unsupported.is_empty() {
                return Err(format!(
                    "Original display binding fields require qualified native projection: {unsupported:?}"
                ));
            }
            Ok(DisplayBindingOperation::Bind {
                display_object,
                object_id: optional_string(fields.get("objectId"), "objectId")?,
                attach_point: optional_string(fields.get("attachPoint"), "attachPoint")?,
                world_offset: vector(fields.get("worldOffset"), ["x", "y", "z"])?,
                view_offset: vector(fields.get("viewOffset"), ["x", "y", "z"])?,
                screen_offset: vector(fields.get("screenOffset"), ["x", "y", "z"])?,
                clamp_x: clamp(fields.get("clampX"))?,
                clamp_y: clamp(fields.get("clampY"))?,
                clamp_z: clamp(fields.get("clampZ"))?,
                lock_x: flag(fields.get("lockX"), "lockX")?,
                lock_y: flag(fields.get("lockY"), "lockY")?,
                lock_z: flag(fields.get("lockZ"), "lockZ")?,
                lock_visibility: flag(fields.get("lockVisibility"), "lockVisibility")?,
            })
        }
        "UnbindDisplayObject" => {
            if fields.len() != 1 {
                return Err("Original unbind contains unsupported fields".into());
            }
            Ok(DisplayBindingOperation::Unbind { display_object })
        }
        _ => Err("Unknown original display binding service".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    fn packet() -> HostRequest {
        let obj = |pairs: Vec<(&str, V)>| {
            V::Object(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
        };
        HostRequest {
            request_id: 37,
            bridge: HostBridge::CallGameService,
            name: "BindDisplayObject".into(),
            args: vec![
                V::String("BindDisplayObject".into()),
                obj(vec![
                    ("displayObject", V::Avm2Handle(11)),
                    (
                        "worldOffset",
                        obj(vec![
                            ("x", V::Number(1.)),
                            ("y", V::Number(2.)),
                            ("z", V::Number(3.)),
                        ]),
                    ),
                    (
                        "screenOffset",
                        obj(vec![("x", V::Number(-4.)), ("y", V::Number(5.))]),
                    ),
                    // Source bounds during initial layout can reverse a clamp. Retain
                    // exact order instead of silently changing source geometry.
                    (
                        "clampX",
                        obj(vec![("min", V::Number(20.)), ("max", V::Number(10.))]),
                    ),
                ]),
                V::Bool(false),
            ],
        }
    }

    #[test]
    fn original_customizer_cursor_attaches_without_a_scene_selector() {
        let mut request = packet();
        request.args[1] = V::Object(BTreeMap::from([
            ("displayObject".into(), V::Avm2Handle(11)),
            ("attachPoint".into(), V::String("MOUSE".into())),
        ]));
        assert_eq!(
            parse(&request).unwrap().mouse_attachment().unwrap(),
            Some(MouseAttachment::Follow)
        );

        let V::Object(fields) = &mut request.args[1] else { unreachable!() };
        fields.insert("lockX".into(), V::Bool(true));
        fields.insert("lockY".into(), V::Bool(true));
        assert_eq!(
            parse(&request).unwrap().mouse_attachment().unwrap(),
            Some(MouseAttachment::Locked)
        );

        let V::Object(fields) = &mut request.args[1] else { unreachable!() };
        fields.insert("objectId".into(), V::String("1".into()));
        assert!(parse(&request).unwrap().mouse_attachment().is_err());
        let V::Object(fields) = &mut request.args[1] else { unreachable!() };
        fields.remove("objectId");
        fields.remove("lockY");
        assert!(parse(&request).unwrap().mouse_attachment().is_err());
    }

    #[test]
    fn source_vectors_handles_and_clamp_order_are_preserved_without_visibility() {
        let request = packet();
        assert_eq!(
            parse(&request).unwrap(),
            DisplayBindingOperation::Bind {
                display_object: 11,
                object_id: None,
                attach_point: None,
                world_offset: [1., 2., 3.],
                view_offset: [0.; 3],
                screen_offset: [-4., 5., 0.],
                clamp_x: Some(AxisClamp {
                    minimum: Some(20.),
                    maximum: Some(10.)
                }),
                clamp_y: None,
                clamp_z: None,
                lock_x: false,
                lock_y: false,
                lock_z: false,
                lock_visibility: false,
            }
        );
        let mut unbind = request;
        unbind.name = "UnbindDisplayObject".into();
        unbind.args[1] = V::Object(BTreeMap::from([(
            "displayObject".into(),
            V::Avm2Handle(11),
        )]));
        assert_eq!(
            parse(&unbind).unwrap(),
            DisplayBindingOperation::Unbind { display_object: 11 }
        );
    }
    #[test]
    fn malformed_or_unqualified_attachment_fields_do_not_partially_bind() {
        let mut request = packet();
        let V::Object(fields) = &mut request.args[1] else {
            unreachable!()
        };
        fields.insert("unknownFuture".into(), V::String("37".into()));
        assert!(parse(&request).unwrap_err().contains("unknownFuture"));
        let V::Object(fields) = &mut request.args[1] else {
            unreachable!()
        };
        fields.remove("unknownFuture");
        fields.insert("displayObject".into(), V::Number(11.));
        assert!(parse(&request).is_err());
        let mut request = packet();
        let V::Object(fields) = &mut request.args[1] else {
            unreachable!()
        };
        let Some(V::Object(vector)) = fields.get_mut("worldOffset") else {
            unreachable!()
        };
        vector.insert("x".into(), V::Number(f64::NAN));
        assert!(parse(&request).is_err());
    }
    #[test]
    fn actual_cas_partial_axes_scene_bone_locks_and_one_sided_clamp_are_typed() {
        let mut request = packet();
        let V::Object(fields) = &mut request.args[1] else {
            unreachable!()
        };
        fields.remove("worldOffset");
        fields.insert("objectId".into(), V::String("37".into()));
        fields.insert("attachPoint".into(), V::String("own-root-bone".into()));
        fields.insert(
            "viewOffset".into(),
            V::Object(BTreeMap::from([("x".into(), V::Number(0.15))])),
        );
        fields.insert(
            "screenOffset".into(),
            V::Object(BTreeMap::from([("x".into(), V::Number(70.))])),
        );
        fields.insert(
            "clampX".into(),
            V::Object(BTreeMap::from([("max".into(), V::Number(1340.))])),
        );
        fields.insert("lockY".into(), V::Bool(true));
        let DisplayBindingOperation::Bind {
            object_id,
            attach_point,
            world_offset,
            view_offset,
            screen_offset,
            clamp_x,
            lock_y,
            ..
        } = parse(&request).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(object_id.as_deref(), Some("37"));
        assert_eq!(attach_point.as_deref(), Some("own-root-bone"));
        assert_eq!(world_offset, [0.; 3]);
        assert_eq!(view_offset, [f64::from(0.15f32), 0., 0.]);
        assert_eq!(screen_offset, [70., 0., 0.]);
        assert!(lock_y);
        assert_eq!(
            clamp_x,
            Some(AxisClamp {
                minimum: None,
                maximum: Some(1340.)
            })
        );
        assert_eq!(clamp_x.unwrap().apply(1400.), 1340.);
        assert_eq!(
            AxisClamp {
                minimum: Some(20.),
                maximum: Some(10.)
            }
            .apply(-5.),
            10.
        );
    }
    fn admitted(id: u64, revision: u64, unbind: bool) -> DisplayBindingRequest {
        let original = packet();
        DisplayBindingRequest {
            snapshot_revision: revision,
            request_id: id,
            operation: if unbind {
                DisplayBindingOperation::Unbind { display_object: 11 }
            } else {
                parse(&original).unwrap()
            },
            original,
        }
    }
    fn projected(id: u64, revision: u64) -> BindingPlacement {
        BindingPlacement {
            request_id: id,
            snapshot_revision: revision,
            display_object: 11,
            viewport_fraction: [0.5, 0.5],
        }
    }
    #[test]
    fn registry_batch_rejects_stale_reflow_unbind_duplicates_and_changed_snapshot() {
        let mut registry = BindingRegistry::default();
        registry.admit(admitted(37, 7, false)).unwrap();
        let (selected, status) = registry.prepare(vec![projected(37, 7)], 7, 7, true);
        assert_eq!(selected.len(), 1);
        assert_eq!(status.active, 1);
        // A binding persists across accepted app revisions, while a projection
        // must be recomputed for the current frame's exact revision.
        assert_eq!(
            registry.prepare(vec![projected(37, 8)], 8, 8, true).0.len(),
            1
        );
        assert!(
            registry
                .prepare(vec![projected(37, 7)], 8, 8, true)
                .0
                .is_empty()
        );
        assert!(
            registry
                .prepare(vec![projected(37, 7)], 7, 8, true)
                .0
                .is_empty()
        );
        assert!(
            registry
                .prepare(vec![projected(37, 7)], 7, 7, false)
                .0
                .is_empty()
        );
        let (_, duplicates) =
            registry.prepare(vec![projected(37, 7), projected(37, 7)], 7, 7, true);
        assert_eq!(duplicates.rejected.len(), 2);
        registry.admit(admitted(38, 7, false)).unwrap();
        assert!(
            registry
                .prepare(vec![projected(37, 7)], 7, 7, true)
                .0
                .is_empty()
        );
        registry.admit(admitted(39, 7, true)).unwrap();
        assert!(
            registry
                .prepare(vec![projected(38, 7)], 7, 7, true)
                .0
                .is_empty()
        );
        assert!(registry.admit(admitted(37, 7, false)).is_err());
        assert_eq!(registry.prepare(vec![], 7, 7, true).1.active, 0);
    }
    #[test]
    fn rejected_metadata_leaves_previous_binding_intact() {
        let mut registry = BindingRegistry::default();
        registry.admit(admitted(37, 7, false)).unwrap();
        let bytes = registry.bytes;
        let mut excessive = admitted(38, 7, false);
        excessive
            .original
            .args
            .push(V::String("x".repeat(BINDING_BYTES + 1)));
        assert!(registry.admit(excessive).is_err());
        assert_eq!(registry.bytes, bytes);
        assert_eq!(
            registry.prepare(vec![projected(37, 7)], 7, 7, true).0.len(),
            1
        );
        let mut nonfinite = projected(37, 7);
        nonfinite.viewport_fraction[0] = f64::NAN;
        assert!(registry.prepare(vec![nonfinite], 7, 7, true).0.is_empty());
    }
}
