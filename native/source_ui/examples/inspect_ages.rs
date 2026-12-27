// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit source read only; report contains private pins and source labels.
use external_cas_source_ui::{HostValue as V, static_data::AgesSnapshot};
use std::sync::atomic::AtomicBool;
fn json(v: V) -> serde_json::Value {
    match v {
        V::Undefined => panic!("unsupported Undefined"),
        V::Null => serde_json::Value::Null,
        V::Bool(v) => v.into(),
        V::Number(v) => serde_json::json!(v),
        V::String(v) => v.into(),
        V::List(v) => serde_json::Value::Array(v.into_iter().map(json).collect()),
        V::Object(v) => {
            serde_json::Value::Object(v.into_iter().map(|(k, v)| (k, json(v))).collect())
        }
        V::Avm2Handle(_) => panic!("persistent VM identity refused"),
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let p = std::env::args()
        .nth(1)
        .ok_or("usage: inspect_ages explicit-provider")?;
    let data = AgesSnapshot::load(std::path::Path::new(&p), &AtomicBool::new(false))?;
    let mut packets = Vec::new();
    for species in [1, 2, 3, 4, 5, 6] {
        match data.get(species, 0) {
            Ok(v) => packets.push(serde_json::json!({"species":species,"all_ages":json(v)})),
            Err(e) => packets.push(serde_json::json!({"species":species,"unavailable":e})),
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &serde_json::json!({"private":true,"pin":data.resource.pin,"packets":packets,"document":data.resource.document})
        )?
    );
    Ok(())
}
