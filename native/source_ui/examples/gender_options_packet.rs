// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only explicit selected-profile inspection; output can contain private
//! paths and source metadata. Redirect it only to an ignored local directory.
use external_cas_assets::{PackageIndex, ReadLimits, ResourceKey};
use external_cas_source_ui::{HostValue as V, gender_options};
use sha2::{Digest, Sha256};
use std::sync::atomic::AtomicBool;
fn json(v: V) -> Result<serde_json::Value, String> {
    Ok(match v {
        V::Undefined | V::Null => serde_json::Value::Null,
        V::Bool(v) => v.into(),
        V::Number(v) => v.into(),
        V::String(v) => v.into(),
        V::List(v) => serde_json::Value::Array(v.into_iter().map(json).collect::<Result<_, _>>()?),
        V::Object(v) => serde_json::Value::Object(
            v.into_iter()
                .map(|(k, v)| Ok((k, json(v)?)))
                .collect::<Result<_, String>>()?,
        ),
        V::Avm2Handle(_) => {
            return Err("Static gender projection unexpectedly retained a VM value".into());
        }
    })
}
fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let provider = args.next().ok_or("Explicit selected provider required")?;
    let key = args
        .next()
        .ok_or("Explicit full selected-profile TGI required")?
        .parse::<ResourceKey>()
        .map_err(|e| e.to_string())?;
    let index = PackageIndex::open(provider).map_err(|e| e.to_string())?;
    let rows = index
        .matching(key)
        .filter(|row| !row.deleted())
        .collect::<Vec<_>>();
    if rows.len() != 1 {
        return Err("Selected profile key absent or ambiguous".into());
    }
    let raw = index
        .read_resource(
            rows[0],
            ReadLimits {
                max_resource_bytes: 16 * 1024 * 1024,
            },
        )
        .map_err(|e| e.to_string())?;
    let doc = external_cas_room::parse_simdata(&raw, &AtomicBool::new(false))?;
    let value = gender_options::project(&doc)?;
    println!("{}",serde_json::to_string_pretty(&serde_json::json!({"private":true,"source_key":key.to_string(),
        "payload_sha256":format!("{:x}",Sha256::digest(&raw)),"payload":json(value)?,"game_contacted":false})).map_err(|e|e.to_string())?);
    Ok(())
}
