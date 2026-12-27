// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit read-only source observation. Output contains private resource pins
//! and original labels; callers should redirect only to ignored local evidence.
use external_cas_assets::PackageIndex;
use external_cas_fidelity::localization::StringBank;
use external_cas_source_ui::{HostValue, static_data::StaticDataKind, tags::*};
use std::{path::Path, sync::atomic::AtomicBool};
fn json(v: HostValue) -> serde_json::Value {
    match v {
        HostValue::Null | HostValue::Undefined => serde_json::Value::Null,
        HostValue::Bool(v) => v.into(),
        HostValue::Number(v) => serde_json::json!(v),
        HostValue::String(v) => v.into(),
        HostValue::List(v) => v.into_iter().map(json).collect(),
        HostValue::Object(v) => v.into_iter().map(|(k, v)| (k, json(v))).collect(),
        HostValue::Avm2Handle(_) => panic!("VM handle is not static data"),
    }
}
fn main() -> Result<(), String> {
    let a = std::env::args().skip(1).collect::<Vec<_>>();
    if a.len() != 4 {
        return Err("tags_data explicitGenderProvider explicitOutfitProvider explicitMetadataProvider explicitStringsProvider".into());
    }
    let cancel = AtomicBool::new(false);
    let genders = TagSnapshot::load(StaticDataKind::GenderTags, Path::new(&a[0]), &cancel)?;
    let outfits = TagSnapshot::load(StaticDataKind::OutfitTags, Path::new(&a[1]), &cancel)?;
    let metadata = TagMetadataSnapshot::load(Path::new(&a[2]), &cancel)?;
    let strings = StringBank::load(
        &PackageIndex::open(&a[3]).map_err(|e| e.to_string())?,
        &cancel,
    )?;
    let mut gender_packets = Vec::new();
    for (selector, tag) in genders.entries() {
        gender_packets.push(serde_json::json!({"selector":selector,"source_tag":tag,"name_hash":metadata.name_hash(*tag)?,"value":json(gender_reply(&genders,&metadata,&strings,Some(&HostValue::Number(f64::from(*selector))))?)}));
    }
    let mut outfit_packets = Vec::new();
    for selector in outfits.entries().keys() {
        outfit_packets.push(serde_json::json!({"selector":selector,"value":json(outfit_reply(&outfits,Some(&HostValue::Number(f64::from(*selector))))?)}));
    }
    let pins = vec![
        genders.resource.pin.clone(),
        outfits.resource.pin.clone(),
        metadata.resource.pin.clone(),
    ];
    println!("{}",serde_json::to_string_pretty(&serde_json::json!({"private":true,"pins":pins,"gender_packets":gender_packets,"outfit_packets":outfit_packets,"missing_outfit_selector":-999,"missing_outfit_value":json(outfit_reply(&outfits,Some(&HostValue::Number(-999.)))?)})).map_err(|e|e.to_string())?);
    Ok(())
}
