// SPDX-License-Identifier: GPL-3.0-or-later
//! Own-source fixtures only. No installed movie or proprietary font/art bytes.
use ruffle_core::{
    Player, PlayerBuilder,
    backend::log::LogBackend,
    context::UpdateContext,
    external::{ExternalInterfaceProvider, Value},
    limits::ExecutionLimit,
    tag_utils::SwfMovieData,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);
impl LogBackend for Log {
    fn avm_trace(&self, s: &str) {
        self.0.lock().unwrap().push(s.into());
    }
    fn avm_warning(&self, s: &str) {
        self.0.lock().unwrap().push(format!("warning:{s}"));
    }
    fn avm_error(&self, s: &str) {
        self.0.lock().unwrap().push(format!("error:{s}"));
    }
}
#[derive(Clone, Default)]
struct Host(Arc<Mutex<Vec<Value>>>);
impl ExternalInterfaceProvider for Host {
    fn call_method(&self, _: &mut UpdateContext<'_>, name: &str, args: &[Value]) -> Value {
        self.0.lock().unwrap().extend_from_slice(args);
        if name == "FixtureNative" {
            if let Some(Value::Object(input)) = args.first() {
                if let Some(Value::Number(hash)) = input.get("hash") {
                    return Value::Number(hash + 7.);
                }
            }
        }
        Value::Undefined
    }
    fn on_callback_available(&self, _: &str) {}
    fn get_id(&self) -> Option<String> {
        None
    }
}
fn run(bytes: &[u8]) -> (Arc<Mutex<Player>>, Log, Host) {
    run_mode(bytes, false)
}
fn run_mode(bytes: &[u8], early_publication: bool) -> (Arc<Mutex<Player>>, Log, Host) {
    run_modes(bytes, early_publication, false)
}
fn run_modes(
    bytes: &[u8],
    early_publication: bool,
    soft_reads: bool,
) -> (Arc<Mutex<Player>>, Log, Host) {
    run_all_modes(bytes, early_publication, soft_reads, false)
}
fn run_all_modes(
    bytes: &[u8],
    early_publication: bool,
    soft_reads: bool,
    excess: bool,
) -> (Arc<Mutex<Player>>, Log, Host) {
    let log = Log::default();
    let host = Host::default();
    let m = SwfMovieData::from_data(
        bytes,
        "https://source-ui.invalid/own-fixture.swf".into(),
        None,
        None,
    )
    .unwrap();
    let p = PlayerBuilder::new()
        .with_movie(m)
        .with_log(log.clone())
        .with_external_interface(Box::new(host.clone()))
        .with_autoplay(true)
        .build();
    p.lock()
        .unwrap()
        .set_source_gfx_early_class_publication(early_publication);
    p.lock()
        .unwrap()
        .set_source_gfx_soft_public_reads(soft_reads);
    p.lock()
        .unwrap()
        .set_source_gfx_drop_excess_as3_args(excess);
    for _ in 0..3 {
        let mut p = p.lock().unwrap();
        p.preload(&mut ExecutionLimit::with_max_ops_and_time(
            10000,
            Duration::from_millis(20),
        ));
        p.run_frame();
    }
    (p, log, host)
}
#[test]
fn original_class_only_placement_uses_symbol_parent_and_name_once() {
    let (_, log, _) = run(include_bytes!("fixtures/class-only-placement.swf"));
    assert_eq!(
        *log.0.lock().unwrap(),
        [
            "class-only-child namedChild true",
            "class-only-root true namedChild"
        ]
    );
}
#[test]
fn instance_class_override_preserves_source_symbol_and_does_not_leak_to_other_instances() {
    let (_, log, _) = run(include_bytes!("fixtures/instance-class-override.swf"));
    let lines = log.0.lock().unwrap();
    assert_eq!(
        *lines,
        [
            "class-only-child namedChild true",
            "instance-override true",
            "class-only-child namedBase true",
            "override-root true false"
        ]
    );
}
#[test]
fn source_function_roundtrips_as_rooted_callback_and_cross_runtime_handle_is_refused() {
    let bytes = include_bytes!("fixtures/HostCallbackFixture.swf");
    let (a, _, ha) = run(bytes);
    let (b, _, hb) = run(bytes);
    let first = ha.0.lock().unwrap()[0].clone();
    let second = hb.0.lock().unwrap()[0].clone();
    let Value::Avm2Handle(id) = first else {
        panic!("original VM callback was lost instead of rooted")
    };
    assert_ne!(first, second, "VM handles must not alias between runtimes");
    assert_eq!(
        a.lock()
            .unwrap()
            .call_retained_avm2_function(id, vec![Value::Number(35.)])
            .unwrap(),
        Value::Number(42.)
    );
    assert!(
        b.lock()
            .unwrap()
            .call_retained_avm2_function(id, vec![])
            .is_err()
    );
}

#[test]
fn original_function_slot_invokes_native_host_with_unchanged_argument_object() {
    use std::collections::BTreeMap;
    let (p, log, host) = run(include_bytes!("fixtures/native-function-slot.swf"));
    let mut p = p.lock().unwrap();
    p.bind_avm2_static_host_function("NativeBindingTarget", "nativeSlot", "FixtureNative")
        .unwrap();
    let input = Value::Object(BTreeMap::from([("hash".into(), Value::Number(35.))]));
    assert_eq!(
        p.call_internal_interface("InvokeNative", [input.clone()]),
        Value::Number(42.)
    );
    assert_eq!(host.0.lock().unwrap().last(), Some(&input));
    let Value::Avm2Handle(root) = p.retain_avm2_root_object().unwrap() else {
        panic!("root identity lost")
    };
    assert_eq!(
        p.call_retained_avm2_method(root, "invokeNative", vec![input.clone()])
            .unwrap(),
        Value::Number(42.)
    );
    let Value::Avm2Handle(callback) = p.get_retained_avm2_property(root, "invokeNative").unwrap()
    else {
        panic!("source method identity lost")
    };
    assert_eq!(
        p.call_retained_avm2_function(callback, vec![input])
            .unwrap(),
        Value::Number(42.)
    );
    assert!(matches!(
        p.construct_avm2_script_class("NativeBindingTarget", vec![])
            .unwrap(),
        Value::Avm2Handle(_)
    ));
    assert!(
        p.call_retained_avm2_method(root, "missing", vec![])
            .is_err()
    );

    assert!(
        p.bind_avm2_static_host_function("NativeBindingTarget", "nativeSlot", "OtherBridge")
            .is_err()
    );
    assert!(
        p.bind_avm2_static_host_function("NativeBindingTarget", "missing", "FixtureNative")
            .is_err()
    );
    assert!(
        log.0
            .lock()
            .unwrap()
            .iter()
            .all(|v| !v.starts_with("error:")),
        "{:?}",
        log.0.lock().unwrap()
    );
}

#[test]
fn native_argument_projection_reads_declared_source_slots_without_vm_reentry() {
    use std::collections::BTreeMap;
    let (p, log, host) = run(include_bytes!("fixtures/NativeProjectionFixture.swf"));
    let mut p = p.lock().unwrap();
    p.bind_avm2_static_host_function_projected(
        "NativeProjectionFixture",
        "nativeSlot",
        "FixtureNative",
        &["hash", "tokens", "flags"],
    )
    .unwrap();
    assert_eq!(
        p.call_internal_interface("InvokeNativeProjection", []),
        Value::Number(42.)
    );
    assert_eq!(
        host.0.lock().unwrap().last(),
        Some(&Value::Object(BTreeMap::from([
            ("hash".into(), Value::Number(35.)),
            ("tokens".into(), Value::Null),
            ("flags".into(), Value::Number(0.))
        ])))
    );
    let errors = log.0.lock().unwrap().clone();
    assert!(
        errors.iter().all(|v| !v.starts_with("error:")),
        "{errors:?}"
    );
}

#[test]
fn source_gfx_early_publication_is_opt_in_and_uses_the_actual_reentrant_class() {
    let bytes = include_bytes!("fixtures/separate-class-init.swf");
    let (_, strict, _) = run_mode(bytes, false);
    assert!(
        strict
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("Error #1009"))
    );
    let (_, gfx, _) = run_mode(bytes, true);
    let lines = gfx.0.lock().unwrap().clone();
    assert!(lines.iter().any(|s| s == "reentrant-call 37"), "{lines:?}");
    assert!(lines.iter().all(|s| !s.starts_with("error:")), "{lines:?}");
}

#[test]
fn source_gfx_absent_public_reads_preserve_getter_errors_and_sealed_writes() {
    let bytes = include_bytes!("fixtures/MissingReadFixture.swf");
    let (_, strict, _) = run_modes(bytes, false, false);
    assert_eq!(
        *strict.0.lock().unwrap(),
        [
            "optional-error 1069",
            "getter-error original getter",
            "write-error 1056"
        ]
    );
    let (_, gfx, _) = run_modes(bytes, false, true);
    assert_eq!(
        *gfx.0.lock().unwrap(),
        [
            "optional-result true",
            "getter-error original getter",
            "write-error 1056"
        ]
    );
}

#[test]
fn source_gfx_excess_as3_args_keep_missing_type_native_and_rest_contracts() {
    let bytes = include_bytes!("fixtures/ExcessArgsFixture.swf");
    let (_, strict, _) = run_all_modes(bytes, false, false, false);
    let strict = strict.0.lock().unwrap().clone();
    assert!(strict.iter().any(|v| v == "extra-error 1063"), "{strict:?}");
    assert!(
        strict.iter().any(|v| v.contains("Argument count mismatch")),
        "{strict:?}"
    );
    assert!(
        !strict.iter().any(|v| v == "event-listener-ran"),
        "{strict:?}"
    );
    let (_, gfx, _) = run_all_modes(bytes, false, false, true);
    let gfx = gfx.0.lock().unwrap().clone();
    assert_eq!(
        gfx,
        [
            "extra-result 37",
            "missing-error 1063",
            "variadic-result 3:2",
            "native-extra-error 1063",
            "type-error 1034",
            "event-listener-ran"
        ]
    );
    for exact in [
        "missing-error 1063",
        "variadic-result 3:2",
        "native-extra-error 1063",
        "type-error 1034",
    ] {
        assert!(strict.iter().any(|v| v == exact), "{strict:?}");
    }
}

#[test]
fn source_profile_depth_budget_raises_1023_and_unwinds_without_poisoning_the_host() {
    let bytes = include_bytes!("fixtures/FiniteDepthFixture.swf");
    let (strict, _, _) = run(bytes);
    assert_eq!(
        strict
            .lock()
            .unwrap()
            .call_internal_interface("Nested", vec![]),
        Value::Number(37.)
    );
    let (p, log, _) = run(bytes);
    {
        let mut p = p.lock().unwrap();
        assert!(p.set_source_gfx_max_call_depth(Some(0)).is_err());
        assert!(p.set_source_gfx_max_call_depth(Some(257)).is_err());
        p.set_source_gfx_max_call_depth(Some(128)).unwrap();
        assert_eq!(
            p.call_internal_interface("Nested", vec![]),
            Value::Number(37.)
        );
        assert_eq!(
            p.call_internal_interface("Overflow", vec![]),
            Value::Number(1023.)
        );
        assert_eq!(
            p.call_internal_interface("After", vec![]),
            Value::Number(37.)
        );
        p.call_internal_interface("Uncaught", vec![]);
        assert_eq!(
            p.call_internal_interface("After", vec![]),
            Value::Number(37.)
        );
        p.mutate_with_update_context(|c| assert_eq!(c.avm2.source_gfx_call_depth.get(), 0));
        p.set_source_gfx_max_call_depth(None).unwrap();
        assert_eq!(
            p.call_internal_interface("Nested", vec![]),
            Value::Number(37.)
        );
    }
    assert!(
        log.0.lock().unwrap().iter().any(|s| s.contains("1023")),
        "{:?}",
        log.0.lock().unwrap()
    );
    assert_eq!(
        strict
            .lock()
            .unwrap()
            .call_internal_interface("After", vec![]),
        Value::Number(37.)
    );
}

#[test]
fn source_gfx_missing_nested_label_without_scene_continues_with_explicit_frame_policy() {
    let bytes = include_bytes!("fixtures/MissingLabelFixture.swf");
    let (strict, strict_log, _) = run(bytes);
    let strict_result = strict
        .lock()
        .unwrap()
        .call_internal_interface("Probe", vec![]);
    let row = |values: &[Value]| Value::List(values.to_vec());
    let s = |v: &str| Value::String(v.into());
    let n = |v: f64| Value::Number(v);
    let unchanged = vec![row(&[s("valid"), n(2.)]), row(&[s("numeric"), n(1.)])];
    let Value::List(strict_rows) = strict_result else {
        panic!(
            "strict fixture result {strict_result:?}, logs {:?}",
            strict_log.0.lock().unwrap()
        );
    };
    assert_eq!(
        strict_rows,
        vec![
            unchanged[0].clone(),
            row(&[s("missing-error"), n(2109.), n(2.)]),
            unchanged[1].clone(),
            row(&[s("explicit-scene-error"), n(2109.)]),
            row(&[s("object-error"), n(2109.)]),
            row(&[s("dynamic-error"), n(2109.)]),
            row(&[s("play-error"), n(2109.)])
        ]
    );
    assert_eq!(
        strict
            .lock()
            .unwrap()
            .call_internal_interface("UncaughtMissing", vec![]),
        Value::Null
    );
    let (p, log, _) = run(bytes);
    p.lock()
        .unwrap()
        .set_source_gfx_missing_label_no_scene(true);
    let result = p.lock().unwrap().call_internal_interface("Probe", vec![]);
    assert_eq!(
        result,
        Value::List(vec![
            unchanged[0].clone(),
            row(&[s("continued"), n(2.)]),
            unchanged[1].clone(),
            row(&[s("explicit-scene-error"), n(2109.)]),
            row(&[s("object-error"), n(2109.)]),
            row(&[s("dynamic-error"), n(2109.)]),
            row(&[s("play-continued"), n(1.), Value::Bool(true)])
        ])
    );
    assert_eq!(
        log.0
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v.contains("SOURCE_GFX_UNQUALIFIED_MISSING_LABEL_FRAME_POLICY"))
            .count(),
        2
    );
    assert_eq!(
        p.lock()
            .unwrap()
            .call_internal_interface("UncaughtMissing", vec![]),
        Value::Number(37.)
    );
    assert_eq!(
        log.0
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v.contains("SOURCE_GFX_UNQUALIFIED_MISSING_LABEL_FRAME_POLICY"))
            .count(),
        3
    );
    assert!(
        !strict_log
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.contains("SOURCE_GFX_UNQUALIFIED_MISSING_LABEL_FRAME_POLICY"))
    );
    p.lock()
        .unwrap()
        .set_source_gfx_missing_label_no_scene(false);
    let result = p.lock().unwrap().call_internal_interface("Probe", vec![]);
    assert_eq!(result, Value::List(strict_rows));
}

#[test]
fn source_missing_visibility_retains_placement_for_authored_visibility_assignment() {
    let bytes = include_bytes!("fixtures/OwnMissingVisibilityFixture.swf");
    for enabled in [false, true] {
        let log = Log::default();
        let movie = SwfMovieData::from_data(
            bytes,
            "https://source-ui.invalid/own-visibility.swf".into(),
            None,
            None,
        )
        .unwrap();
        let player = PlayerBuilder::new()
            .with_movie(movie)
            .with_log(log.clone())
            .with_autoplay(true)
            .build();
        player
            .lock()
            .unwrap()
            .set_source_gfx_missing_initial_visibility(enabled);
        for _ in 0..3 {
            let mut player = player.lock().unwrap();
            player.preload(&mut ExecutionLimit::with_max_ops_and_time(
                10_000,
                Duration::from_millis(20),
            ));
            player.run_frame();
        }
        let lines = log.0.lock().unwrap();
        if enabled {
            assert!(lines.iter().any(|s| s == "own-marker-present true"));
            assert!(lines.iter().any(|s| s == "own-marker-source-visible false"));
            assert!(!lines.iter().any(|s| s.starts_with("error:")), "{lines:?}");
            // Both initial parsing and queued replay retain the bounded tag.
            assert_eq!(
                lines
                    .iter()
                    .filter(|s| s.starts_with("warning:SOURCE_GFX_UNQUALIFIED_INITIAL_VISIBILITY "))
                    .count(),
                2
            );
        } else {
            assert!(lines.iter().any(|s| s == "own-marker-present false"));
            assert!(lines.iter().any(|s| s.contains("Error #1009")));
            assert!(
                !lines
                    .iter()
                    .any(|s| s.starts_with("warning:SOURCE_GFX_UNQUALIFIED_INITIAL_VISIBILITY "))
            );
        }
    }
}
