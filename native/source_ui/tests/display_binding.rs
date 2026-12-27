// SPDX-License-Identifier: GPL-3.0-or-later
//! Own movie/scene only; exercises real retained VM objects and stage matrices.
use external_cas_source_ui::display_bindings::{self, AxisClamp, DisplayBindingOperation};
use ruffle_core::{
    Player, PlayerBuilder, StageAlign, StageScaleMode,
    focus_tracker::{TDisplayObject, TDisplayObjectContainer},
    limits::ExecutionLimit,
    tag_utils::SwfMovieData,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
fn own(
    size: [u32; 2],
    dpi: f64,
    parent: ruffle_render::matrix::Matrix,
) -> (Arc<Mutex<Player>>, u64) {
    let movie = SwfMovieData::from_data(
        include_bytes!("fixtures/class-only-placement.swf"),
        "https://source-ui.invalid/own-transform.swf".into(),
        None,
        None,
    )
    .unwrap();
    let p = PlayerBuilder::new()
        .with_movie(movie)
        .with_autoplay(true)
        .with_viewport_dimensions(size[0], size[1], dpi)
        .with_align(StageAlign::TOP | StageAlign::LEFT, true)
        .with_scale_mode(StageScaleMode::NoScale, true)
        .build();
    let id = {
        let mut p = p.lock().unwrap();
        for _ in 0..3 {
            p.preload(&mut ExecutionLimit::with_max_ops_and_time(
                10000,
                Duration::from_millis(20),
            ));
            p.run_frame();
        }
        p.mutate_with_update_context(|ctx| {
            let root = ctx.stage.root_clip().unwrap();
            let child = root.as_container().unwrap().child_by_index(0).unwrap();
            root.set_matrix(parent);
            child.set_y(swf::Twips::from_pixels(17.));
            ctx.external_interface
                .retain_avm2_value(child.object2_or_null())
        })
    };
    (p, id)
}
fn bind(id: u64, lock_y: bool) -> DisplayBindingOperation {
    DisplayBindingOperation::Bind {
        display_object: id,
        object_id: None,
        attach_point: None,
        world_offset: [0.; 3],
        view_offset: [0.; 3],
        screen_offset: [70., 0., 0.],
        clamp_x: Some(AxisClamp {
            minimum: None,
            maximum: Some(450.),
        }),
        clamp_y: None,
        clamp_z: None,
        lock_x: false,
        lock_y,
        lock_z: false,
        lock_visibility: true,
    }
}
fn close(a: f64, b: f64) {
    assert!((a - b).abs() <= 0.051, "{a} != {b}");
}
#[test]
fn no_scale_dpi_parent_transform_and_one_sided_clamp_are_applied_to_real_object() {
    for (size, dpi) in [([800, 600], 1.), ([1600, 1200], 2.)] {
        let parent = ruffle_render::matrix::Matrix::translate(
            swf::Twips::from_pixels(40.),
            swf::Twips::from_pixels(50.),
        ) * ruffle_render::matrix::Matrix::scale(2., 3.);
        let (p, id) = own(size, dpi, parent);
        let placement = display_bindings::apply_projection(
            &mut p.lock().unwrap(),
            size,
            &bind(id, false),
            [0.5, 0.5],
        )
        .unwrap();
        close(placement.stage_position[0], 450.);
        close(placement.stage_position[1], 300.);
        close(placement.local_position[0], 205.);
        close(placement.local_position[1], 250. / 3.);
    }
}
#[test]
fn rotated_parent_lock_y_and_foreign_handle_do_not_guess_coordinates_or_visibility() {
    let size = [800, 600];
    let parent = ruffle_render::matrix::Matrix {
        a: 0.,
        b: 2.,
        c: -3.,
        d: 0.,
        tx: swf::Twips::from_pixels(40.),
        ty: swf::Twips::from_pixels(50.),
    };
    let (p, id) = own(size, 1., parent);
    p.lock().unwrap().mutate_with_update_context(|ctx| {
        let child = ctx
            .external_interface
            .retained_avm2_value(id)
            .unwrap()
            .as_object()
            .unwrap()
            .as_display_object()
            .unwrap();
        child.set_visible(ctx, false);
    });
    let placement = display_bindings::apply_projection(
        &mut p.lock().unwrap(),
        size,
        &bind(id, true),
        [0.5, 0.5],
    )
    .unwrap();
    close(placement.local_position[0], 125.);
    close(placement.local_position[1], 17.);
    assert!(!p.lock().unwrap().mutate_with_update_context(|ctx| {
        ctx.external_interface
            .retained_avm2_value(id)
            .unwrap()
            .as_object()
            .unwrap()
            .as_display_object()
            .unwrap()
            .visible()
    }));
    let (other, _) = own(size, 1., ruffle_render::matrix::Matrix::IDENTITY);
    assert!(
        display_bindings::apply_projection(
            &mut other.lock().unwrap(),
            size,
            &bind(id, false),
            [0.5, 0.5]
        )
        .is_err()
    );
}
#[test]
fn singular_parent_and_nonfinite_projection_are_refused() {
    let size = [800, 600];
    let (p, id) = own(size, 1., ruffle_render::matrix::Matrix::scale(0., 1.));
    let mut p = p.lock().unwrap();
    assert!(
        display_bindings::apply_projection(&mut p, size, &bind(id, false), [0.5, 0.5]).is_err()
    );
    assert!(
        display_bindings::apply_projection(&mut p, size, &bind(id, false), [f64::NAN, 0.5])
            .is_err()
    );
}
