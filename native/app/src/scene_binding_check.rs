//! Resolve exact source binding targets before accessing the scene's rig.
use eframe::egui::{Pos2, Rect};
use external_cas_source_ui::display_bindings::{DisplayBindingOperation, MouseAttachment};

pub(crate) const SCENE_ID_MISMATCH: &str = "Binding does not name this actual rendered scene";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BindingAnchor<'a> {
    Scene {
        attach_point: Option<&'a str>,
        view_offset: [f64; 3],
    },
    Mouse {
        attachment: MouseAttachment,
        viewport_fraction: Option<[f64; 2]>,
    },
}

/// Coordinates are fractions of the actual local source render rectangle.
/// Outside or absent pointer input remains absent, including headless frames.
pub(crate) fn pointer_fraction(rect: Rect, position: Option<Pos2>) -> Option<[f64; 2]> {
    let p = position?;
    if !rect.is_positive()
        || ![rect.width(), rect.height(), p.x, p.y]
            .into_iter()
            .all(f32::is_finite)
        || !rect.contains(p)
    {
        return None;
    }
    Some([
        f64::from(p.x - rect.left()) / f64::from(rect.width()),
        f64::from(p.y - rect.top()) / f64::from(rect.height()),
    ])
}

pub(crate) fn resolve_binding_anchor<'a>(
    operation: &'a DisplayBindingOperation,
    current_scene_id: Option<&str>,
    pointer: Option<[f64; 2]>,
) -> Result<BindingAnchor<'a>, String> {
    if let Some(attachment) = operation.mouse_attachment()? {
        let viewport_fraction = pointer.filter(|p| p.iter().all(|v| (0.0..=1.0).contains(v)));
        return Ok(BindingAnchor::Mouse {
            attachment,
            viewport_fraction,
        });
    }
    let DisplayBindingOperation::Bind {
        object_id,
        attach_point,
        world_offset,
        view_offset,
        ..
    } = operation
    else {
        return Err("Unbound source object has no projection".into());
    };
    if current_scene_id.is_none() || object_id.as_deref() != current_scene_id {
        return Err(SCENE_ID_MISMATCH.into());
    }
    if *world_offset != [0.; 3] {
        return Err("Nonzero original binding world offset is not qualified yet".into());
    }
    Ok(BindingAnchor::Scene {
        attach_point: attach_point.as_deref(),
        view_offset: *view_offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn bind(id: Option<&str>, point: &str, locked: bool) -> DisplayBindingOperation {
        DisplayBindingOperation::Bind {
            display_object: 17,
            object_id: id.map(str::to_owned),
            attach_point: Some(point.into()),
            world_offset: [0.; 3],
            view_offset: [0.; 3],
            screen_offset: [0.; 3],
            clamp_x: None,
            clamp_y: None,
            clamp_z: None,
            lock_x: locked,
            lock_y: locked,
            lock_z: false,
            lock_visibility: false,
        }
    }

    #[test]
    fn exact_cursor_uses_in_viewport_pointer_and_preserves_explicit_absence() {
        let rect = Rect::from_min_max(pos2(100., 80.), pos2(900., 480.));
        let pointer = pointer_fraction(rect, Some(pos2(300., 380.)));
        assert_eq!(pointer, Some([0.25, 0.75]));
        let mouse = bind(None, "MOUSE", false);
        assert_eq!(
            resolve_binding_anchor(&mouse, None, pointer).unwrap(),
            BindingAnchor::Mouse {
                attachment: MouseAttachment::Follow,
                viewport_fraction: pointer,
            }
        );
        for absent in [
            None,
            pointer_fraction(rect, Some(pos2(50., 380.))),
            Some([f64::NAN, 0.]),
        ] {
            assert_eq!(
                resolve_binding_anchor(&mouse, Some("1"), absent).unwrap(),
                BindingAnchor::Mouse {
                    attachment: MouseAttachment::Follow,
                    viewport_fraction: None,
                }
            );
        }
        let locked = bind(None, "MOUSE", true);
        assert_eq!(
            resolve_binding_anchor(&locked, Some("1"), None).unwrap(),
            BindingAnchor::Mouse {
                attachment: MouseAttachment::Locked,
                viewport_fraction: None,
            }
        );
    }

    #[test]
    fn cursor_handling_never_binds_an_omitted_or_foreign_scene_selector() {
        assert!(
            resolve_binding_anchor(&bind(None, "b__ROOT__", false), Some("1"), Some([0.5, 0.5]))
                .is_err()
        );
        assert!(
            resolve_binding_anchor(&bind(Some("2"), "b__ROOT__", false), Some("1"), None).is_err()
        );
        assert!(resolve_binding_anchor(&bind(Some("1"), "MOUSE", false), Some("1"), None).is_err());
        let current = bind(Some("1"), "b__ROOT__", false);
        assert_eq!(
            resolve_binding_anchor(&current, Some("1"), None).unwrap(),
            BindingAnchor::Scene {
                attach_point: Some("b__ROOT__"),
                view_offset: [0.; 3],
            }
        );
    }
}
