// SPDX-License-Identifier: GPL-3.0-or-later
//! Verify a policy from an explicit private app observation. Source bytes and
//! matching payload pins are rechecked; no game file or application is written.
use external_cas_assets::ResourceKey;
use external_cas_fidelity::installed::SourcePin;
use external_cas_source_ui::static_data::ClothingPreferencePolicy;
use std::sync::atomic::AtomicBool;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("explicit private app report required")?;
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let profile = &report["native_character"]["body_profile"];
    let selected = &profile["selected_pin"];
    let key = selected["key"]
        .as_str()
        .ok_or("selected key absent")?
        .split(':')
        .collect::<Vec<_>>();
    if key.len() != 3 {
        return Err("selected full TGI differs".into());
    }
    let pin = SourcePin {
        provider_path: selected["provider_path"]
            .as_str()
            .ok_or("provider absent")?
            .into(),
        key: ResourceKey::new(
            u32::from_str_radix(key[0], 16)?,
            u32::from_str_radix(key[1], 16)?,
            u64::from_str_radix(key[2], 16)?,
        ),
        ordinal: u32::try_from(selected["ordinal"].as_u64().ok_or("ordinal absent")?)?,
        index_sha256: selected["index_sha256"]
            .as_str()
            .ok_or("index digest absent")?
            .into(),
        payload_sha256: selected["payload_sha256"]
            .as_str()
            .ok_or("payload digest absent")?
            .into(),
    };
    let bytes = profile["original_bytes"]
        .as_array()
        .ok_or("retained original bytes absent")?
        .iter()
        .map(|b| u8::try_from(b.as_u64().ok_or("source byte absent")?).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let policy = ClothingPreferencePolicy::from_pinned_bytes(
        &bytes,
        profile["selected_instance_name"]
            .as_str()
            .ok_or("selected instance absent")?,
        pin,
        &AtomicBool::new(false),
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(
            &serde_json::json!({"private":true,"instance":policy.instance_name,"pin":policy.source_pin,"female_trait":policy.female_trait.to_string(),"male_trait":policy.male_trait.to_string(),"original_bytes":bytes.len()})
        )?
    );
    Ok(())
}
