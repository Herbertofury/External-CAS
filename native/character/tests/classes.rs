use external_cas_character::{inspect_combined_classes, CharacterError};
use std::sync::atomic::AtomicBool;
#[test]
fn generic_class_fields_remain_uninterpreted_and_shared_aliases_preserve_target_names() {
    let raw=br#"<combined><g><U x="1"><T n="unknown_float">NaN</T><L n="vector"><T>1</T><T>2</T></L></U><E x="2" n="NativeTargetName">unknown-native-token</E></g><R n="camera"><I c="Client_CASCameraTuning" s="42" private_flag="1"><r x="1" n="Camera"/><r x="2" n="Alias"/></I><I c="OtherClass" s="43"><T>skip</T></I></R></combined>"#;
    let out = inspect_combined_classes(raw, &["Client_CASCameraTuning"], &AtomicBool::new(false))
        .unwrap();
    assert!(out.issues.is_empty());
    assert_eq!(out.records.len(), 1);
    let r = &out.records[0];
    assert_eq!(r.instance, 42);
    assert_eq!(r.resource_namespace, "camera");
    assert_eq!(r.root.attrs["private_flag"], "1");
    assert_eq!(r.root.children[0].attrs["n"], "Camera");
    assert_eq!(r.root.children[0].children[0].text, "NaN");
    assert_eq!(r.root.children[1].attrs["n"], "NativeTargetName");
    assert_eq!(r.root.children[1].text, "unknown-native-token");
    assert!(
        inspect_combined_classes(raw, &["OtherClass"], &AtomicBool::new(false))
            .unwrap()
            .records
            .len()
            == 1
    );
}
#[test]
fn generic_selector_uses_proven_packed_schema_and_reports_ambiguous_shared_records() {
    let out = inspect_combined_classes(
        include_bytes!("fixtures/packed-normal.bin"),
        &["Client_CASModifierTuning"],
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(out.records.len(), 2);
    assert_eq!(out.records[0].root.children[0].children[0].text, "TEEN");
    let out = inspect_combined_classes(
        include_bytes!("fixtures/packed-duplicate.bin"),
        &["Client_CASModifierTuning"],
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(out.records.len(), 1);
    assert!(!out.issues.is_empty());
    assert!(inspect_combined_classes(b"<combined/>", &[], &AtomicBool::new(false)).is_err());
    assert!(matches!(
        inspect_combined_classes(b"<combined/>", &["C"], &AtomicBool::new(true)),
        Err(CharacterError::Cancelled)
    ));
}
#[test]
fn standalone_native_tuning_mod_is_retained_without_fake_wrapper_or_defaults() {
    use external_cas_character::inspect_tuning_classes;
    let raw=br#"<?xml version="1.0"?><I c="Client_CASCameraTuning" i="cas_camera" m="opaque_module" n="NativeMod" s="100"><T n="Pitch">-0.25</T><T n="UnknownNative">unchanged</T></I>"#;
    assert!(inspect_combined_classes(raw,&["Client_CASCameraTuning"],&AtomicBool::new(false)).is_err());
    let out=inspect_tuning_classes(raw,&["Client_CASCameraTuning"],&AtomicBool::new(false)).unwrap();
    assert!(out.issues.is_empty());assert_eq!(out.records.len(),1);let r=&out.records[0];
    assert_eq!(r.resource_namespace,"cas_camera");assert_eq!(r.root.tag,"I");assert_eq!(r.root.attrs["m"],"opaque_module");assert_eq!(r.root.children[1].text,"unchanged");
    assert!(inspect_tuning_classes(raw,&["Other"],&AtomicBool::new(false)).unwrap().records.is_empty());
    for n in 0..raw.len(){assert!(inspect_tuning_classes(&raw[..n],&["Client_CASCameraTuning"],&AtomicBool::new(false)).is_err(),"prefix {n}");}
}
#[test]
fn budgeted_xml_and_packed_inspection_preserve_exact_records_and_fail_before_partial_results(){
    use external_cas_character::{inspect_combined_classes_with_budget,inspect_tuning_classes,inspect_tuning_classes_with_budget};
    let cancel=AtomicBool::new(false);
    for(raw,classes)in [(include_bytes!("fixtures/packed-normal.bin").as_slice(),vec!["Client_CASModifierTuning"]),(br#"<combined><g><T x="1">unknown</T></g><R n="original"><I c="C" s="42" preserved="true"><r x="1" n="future"/></I></R></combined>"#.as_slice(),vec!["C"]) ]{
        let expected=inspect_combined_classes(raw,&classes,&cancel).unwrap();let(actual,used)=inspect_combined_classes_with_budget(raw,&classes,&cancel,8*1024*1024).unwrap();assert!(used>1024);assert_eq!(serde_json::to_value(&expected).unwrap(),serde_json::to_value(&actual).unwrap());
        assert!(inspect_combined_classes_with_budget(raw,&classes,&cancel,used-1).unwrap_err().to_string().contains("heap budget"));assert!(inspect_combined_classes_with_budget(raw,&classes,&cancel,0).is_err());
        assert!(matches!(inspect_combined_classes_with_budget(raw,&classes,&AtomicBool::new(true),8*1024*1024),Err(CharacterError::Cancelled)));
    }
    let raw=br#"<I c="C" i="original" s="7"><T n="unrecognized">NaN</T></I>"#;let expected=inspect_tuning_classes(raw,&["C"],&cancel).unwrap();let(actual,_)=inspect_tuning_classes_with_budget(raw,&["C"],&cancel,1024*1024).unwrap();assert_eq!(serde_json::to_value(expected).unwrap(),serde_json::to_value(actual).unwrap());
}
#[test]
fn shared_reference_expansion_is_charged_for_every_output_copy(){
    use external_cas_character::inspect_combined_classes_with_budget;
    let cancel=AtomicBool::new(false);let make=|count:usize|format!("<combined><g><T x=\"1\">{}</T></g><R n=\"original\"><I c=\"C\" s=\"7\">{}</I></R></combined>","x".repeat(8192),"<r x=\"1\"/>".repeat(count));
    let one=make(1);inspect_combined_classes_with_budget(one.as_bytes(),&["C"],&cancel,512*1024).unwrap();
    let many=make(128);assert!(many.len()<16384);assert!(inspect_combined_classes_with_budget(many.as_bytes(),&["C"],&cancel,512*1024).unwrap_err().to_string().contains("heap budget"));
    let(actual,used)=inspect_combined_classes_with_budget(many.as_bytes(),&["C"],&cancel,8*1024*1024).unwrap();assert!(used>1024*1024);assert_eq!(actual.records[0].root.children.len(),128);let expected=inspect_combined_classes(many.as_bytes(),&["C"],&cancel).unwrap();assert_eq!(serde_json::to_value(actual).unwrap(),serde_json::to_value(expected).unwrap());
}
#[test]
fn budgeted_selector_releases_unselected_record_scratch_but_keeps_output_charged(){
    use external_cas_character::inspect_combined_classes_with_budget;
    let cancel=AtomicBool::new(false);let ignored=format!("<I c=\"Other\" s=\"1\" unrecognized=\"{}\"/>","z".repeat(512));let raw=format!("<combined><g/><R n=\"original\">{}</R></combined>",ignored.repeat(5000));assert!(raw.len()>2*1024*1024);
    let(actual,peak)=inspect_combined_classes_with_budget(raw.as_bytes(),&["C"],&cancel,128*1024).unwrap();assert!(peak<128*1024);assert!(actual.records.is_empty());let expected=inspect_combined_classes(raw.as_bytes(),&["C"],&cancel).unwrap();assert_eq!(serde_json::to_value(actual).unwrap(),serde_json::to_value(expected).unwrap());
    let selected=raw.replace("c=\"Other\"","c=\"C\"");assert!(inspect_combined_classes_with_budget(selected.as_bytes(),&["C"],&cancel,128*1024).unwrap_err().to_string().contains("heap budget"));
}
