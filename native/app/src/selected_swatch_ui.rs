// SPDX-License-Identifier: GPL-3.0-or-later
//! Selected skin swatch read packet. Native 42E080's swatch-zero branch calls
//! 43A1B0 with the selected TONE instance and native form brightness shift.
use crate::library::SourcePin;
use external_cas_assets::{Catalog, ResourceKey};
use external_cas_character::CharacterPlan;
use external_cas_scene::{FormSelection, Tone};
use external_cas_source_ui::HostValue as V;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

pub const SERVICE_NAME: &str = "CasGetSwatchColorSelectedWithModifier";

#[derive(Clone, Serialize)]
pub struct SelectedSkinSwatch {
    pub sim_id: u64,
    pub native_form_sha256: String,
    pub pin: SourcePin,
    pub original_bytes: Vec<u8>,
    pub tone_version: u32,
    pub category: u16,
    pub value_range_modifier_bits: u32,
    pub value_range_bits: [u32; 3],
    #[serde(skip)]
    pub payload: V,
    pub payload_json: serde_json::Value,
    pub issues: Vec<String>,
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Selected skin swatch projection cancelled".into())
    } else {
        Ok(())
    }
}
fn project(instance: u64, shift: f32, tone: &Tone, cancel: &AtomicBool) -> Result<V, String> {
    check(cancel)?;
    if !shift.is_finite() {
        return Err("Selected skin brightness shift is not finite".into());
    }
    let category = tone
        .panel
        .ok_or("Historical TONE has no qualified skin category; original bytes retained")?;
    let ranges = tone
        .slider
        .ok_or("Historical TONE has no qualified skin slider ranges; original bytes retained")?;
    if ranges.iter().any(|value| !value.is_finite()) {
        return Err("Skin slider source contains a nonfinite range".into());
    }
    // Native 43A219..43A354 explicitly emits these values for SKINTONE.
    // They describe this native service, not the External CAS all-item slider policy.
    let mut fields = BTreeMap::from([("dataID".into(), V::String(instance.to_string()))]);
    for (axis, modifier) in [("opacity", 1.), ("hue", 0.), ("saturation", 0.)] {
        for (suffix, value) in [
            ("modifier", modifier),
            ("min", 0.),
            ("max", 0.),
            ("step", 0.),
        ] {
            fields.insert(format!("{axis}_range_{suffix}"), V::Number(value));
        }
    }
    fields.insert("category".into(), V::Number(f64::from(category)));
    for (suffix, value) in [
        ("modifier", shift),
        ("min", ranges[0]),
        ("max", ranges[1]),
        ("step", ranges[2]),
    ] {
        fields.insert(format!("value_range_{suffix}"), V::Number(f64::from(value)));
    }
    check(cancel)?;
    Ok(V::Object(fields))
}
impl SelectedSkinSwatch {
    /// Consumes an authenticated selected TONE and an observed selected native
    /// form value. Absence is not converted to a neutral modifier.
    pub fn from_source(
        sim_id: u64,
        native_form_sha256: String,
        tone_pin: SourcePin,
        original_tone_bytes: Vec<u8>,
        observed_shift: Option<f32>,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        check(cancel)?;
        let key: ResourceKey = tone_pin
            .key
            .parse()
            .map_err(|e: external_cas_assets::Error| e.to_string())?;
        if key.type_id != external_cas_scene::TONE || key.group_id != 0 {
            return Err("Selected skin swatch source is not a full TONE identity".into());
        }
        if external_cas_tray::sha256(&original_tone_bytes) != tone_pin.payload_sha256 {
            return Err("Selected skin swatch source differs from its payload pin".into());
        }
        let shift = observed_shift
            .ok_or("Selected native skin brightness shift is unobserved; source retained")?;
        let tone = Tone::parse(&original_tone_bytes)
            .map_err(|error| format!("Selected skin swatch TONE decode: {error}"))?;
        let payload = project(key.instance_id, shift, &tone, cancel)?;
        let payload_json = crate::sim_info_ui::json(&payload);
        check(cancel)?;
        Ok(Self {
            sim_id,
            native_form_sha256,
            pin: tone_pin,
            original_bytes: original_tone_bytes,
            tone_version: tone.version,
            category: tone.panel.unwrap(),
            value_range_modifier_bits: shift.to_bits(),
            value_range_bits: tone.slider.unwrap().map(f32::to_bits),
            payload,
            payload_json,
            issues: Vec::new(),
        })
    }
    pub fn reply(&self, swatch_type: i32, cancel: &AtomicBool) -> Result<V, String> {
        check(cancel)?;
        if swatch_type != 0 {
            return Err(format!(
                "Selected skin swatch packet does not qualify native swatch type {swatch_type}"
            ));
        }
        Ok(self.payload.clone())
    }
}
/// Reuses selected, authenticated preparation data. No new catalogue scan or
/// source reads; its TONE pin still requires the final worker validation.
pub(crate) fn build(
    plan: &CharacterPlan,
    catalog: &Catalog,
    cancel: &AtomicBool,
) -> Result<SelectedSkinSwatch, String> {
    check(cancel)?;
    let form = match plan.scene.resolved_form.as_ref() {
        Some(FormSelection::Base) => &plan.native.base,
        Some(FormSelection::OccultIndex(index)) => plan
            .native
            .occult_forms
            .get(*index)
            .ok_or("Selected skin swatch native form is absent")?,
        _ => return Err("Selected skin swatch native form is unresolved".into()),
    };
    if external_cas_tray::sha256(&form.native.bytes) != form.native.sha256 {
        return Err("Selected skin swatch native form bytes changed".into());
    }
    let id = form
        .skin_tone
        .ok_or("Selected native form has no skin TONE instance")?;
    let tone = plan
        .scene
        .tone
        .as_ref()
        .ok_or("Selected skin swatch TONE is absent")?;
    if tone.value_shift.map(f32::to_bits) != form.skin_tone_value_shift.map(f32::to_bits) {
        return Err("Selected skin swatch modifier belongs to another native form".into());
    }
    let selected = tone
        .resource
        .selected
        .as_ref()
        .ok_or("Selected skin swatch TONE provider is unresolved")?;
    let key = ResourceKey::new(external_cas_scene::TONE, 0, id);
    if selected.key != key || selected.deleted || !selected.valid {
        return Err("Selected skin swatch TONE identity differs from native form".into());
    }
    let (index, entry) = catalog
        .provider(selected.provider)
        .ok_or("Selected skin swatch provider disappeared")?;
    if entry.key != key || entry.deleted() {
        return Err("Selected skin swatch provider changed/deleted".into());
    }
    let raw = tone
        .raw
        .as_ref()
        .ok_or("Selected skin swatch raw TONE is absent")?;
    let hash = external_cas_tray::sha256(raw);
    if !tone
        .resource
        .provider_payload_hashes
        .iter()
        .any(|(provider, expected)| *provider == selected.provider && *expected == hash)
    {
        return Err(
            "Selected skin swatch bytes lack the selected provider payload observation".into(),
        );
    }
    let pin = SourcePin {
        key: key.to_string(),
        provider_path: index.path.clone(),
        ordinal: entry.ordinal,
        index_sha256: crate::hash_string(&index.index_sha256),
        payload_sha256: hash,
    };
    SelectedSkinSwatch::from_source(
        plan.native.sim_id,
        form.native.sha256.clone(),
        pin,
        raw.clone(),
        form.skin_tone_value_shift,
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (SourcePin, Vec<u8>) {
        let mut raw = 11u32.to_le_bytes().to_vec();
        raw.push(0); // skin sets
        raw.extend(0u32.to_le_bytes()); // overlays
        raw.extend([0; 8]); // saturation/hue/opacity
        raw.extend(0u32.to_le_bytes()); // tags
        raw.push(0); // colors
        raw.extend(0f32.to_le_bytes()); // sort
        raw.extend(0u64.to_le_bytes()); // tuning
        raw.extend(u16::MAX.to_le_bytes());
        for value in [-0.25f32, 0.75, 0.001] {
            raw.extend(value.to_le_bytes());
        }
        raw.extend([0x12, 0x34, 0x56]); // future bytes retained
        let pin = SourcePin {
            key: ResourceKey::new(external_cas_scene::TONE, 0, u64::MAX).to_string(),
            provider_path: "own-TONE-fixture.package".into(),
            ordinal: 0,
            index_sha256: "11".repeat(32),
            payload_sha256: external_cas_tray::sha256(&raw),
        };
        (pin, raw)
    }
    #[test]
    fn exact_skin_packet_preserves_id_floats_ranges_and_suffix() {
        let (pin, raw) = fixture();
        let result = SelectedSkinSwatch::from_source(
            7,
            "own-native-form".into(),
            pin,
            raw.clone(),
            Some(-0.0),
            &AtomicBool::new(false),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.original_bytes, raw);
        assert_eq!(result.value_range_modifier_bits, (-0.0f32).to_bits());
        assert_eq!(result.payload_json["dataID"], u64::MAX.to_string());
        assert_eq!(
            result.payload_json["category"].as_f64(),
            Some(u16::MAX as f64)
        );
        assert_eq!(
            result.payload_json["opacity_range_modifier"].as_f64(),
            Some(1.)
        );
        assert_eq!(result.payload_json["value_range_min"].as_f64(), Some(-0.25));
        assert_eq!(
            result.payload_json["value_range_step"].as_f64(),
            Some(f64::from(0.001f32))
        );
        assert_eq!(result.payload_json.as_object().unwrap().len(), 18);
        assert!(result.reply(0, &AtomicBool::new(false)).is_ok());
        for swatch in [-1, 1, 2, 6, 16] {
            assert!(result.reply(swatch, &AtomicBool::new(false)).is_err());
        }
        assert!(result.reply(0, &AtomicBool::new(true)).is_err());
    }
    #[test]
    fn missing_changed_and_unsupported_source_is_refused() {
        let (pin, raw) = fixture();
        let call = |pin, raw, shift, cancel| {
            SelectedSkinSwatch::from_source(
                7,
                "own-native".into(),
                pin,
                raw,
                shift,
                &AtomicBool::new(cancel),
            )
            .is_err()
        };
        assert!(call(pin.clone(), raw.clone(), None, false));
        assert!(call(pin.clone(), raw.clone(), Some(f32::NAN), false));
        assert!(call(pin.clone(), raw.clone(), Some(0.), true));
        let mut changed = raw.clone();
        changed[5] ^= 1;
        assert!(call(pin.clone(), changed, Some(0.), false));
        let mut wrong = pin.clone();
        wrong.key = ResourceKey::new(external_cas_scene::TONE, 1, u64::MAX).to_string();
        assert!(call(wrong, raw.clone(), Some(0.), false));
        let mut old = raw;
        old[..4].copy_from_slice(&10u32.to_le_bytes());
        let mut old_pin = pin;
        old_pin.payload_sha256 = external_cas_tray::sha256(&old);
        assert!(call(old_pin, old, Some(0.), false));
    }
    #[test]
    #[ignore = "Requires explicit private real-Sim appearance and source receipt"]
    fn private_actual_selected_skin_swatch() {
        let app: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                std::env::var_os("EXTERNAL_CAS_PRIVATE_SKIN_APP").expect("private app receipt"),
            )
            .unwrap(),
        )
        .unwrap();
        let appearance: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                std::env::var_os("EXTERNAL_CAS_PRIVATE_SKIN_APPEARANCE")
                    .expect("private appearance receipt"),
            )
            .unwrap(),
        )
        .unwrap();
        let sim_id = app["native_character"]["identity"]["sim_id"]
            .as_u64()
            .unwrap();
        let native: external_cas_tray::SimAppearance = serde_json::from_value(
            appearance["appearance"]
                .as_array()
                .unwrap()
                .iter()
                .find(|sim| sim["sim_id"].as_u64() == Some(sim_id))
                .unwrap()
                .clone(),
        )
        .unwrap();
        let key = ResourceKey::new(external_cas_scene::TONE, 0, native.base.skin_tone.unwrap());
        let pin: SourcePin = serde_json::from_value(
            app["native_character"]["source_pins"]
                .as_array()
                .unwrap()
                .iter()
                .find(|pin| pin["key"] == key.to_string())
                .unwrap()
                .clone(),
        )
        .unwrap();
        let index = external_cas_assets::PackageIndex::open(&pin.provider_path).unwrap();
        assert_eq!(crate::hash_string(&index.index_sha256), pin.index_sha256);
        let entry = index
            .matching(key)
            .find(|entry| entry.ordinal == pin.ordinal)
            .unwrap();
        let raw = index
            .reader_cancellable(&AtomicBool::new(false))
            .unwrap()
            .read_resource_cancellable(
                entry,
                external_cas_assets::ReadLimits::default(),
                &AtomicBool::new(false),
            )
            .unwrap();
        let result = SelectedSkinSwatch::from_source(
            sim_id,
            native.base.native.sha256,
            pin,
            raw,
            native.base.skin_tone_value_shift,
            &AtomicBool::new(false),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.payload_json["dataID"], "191995");
        std::fs::write(
            std::env::var_os("EXTERNAL_CAS_PRIVATE_SKIN_SWATCH_RECEIPT").expect("private output"),
            serde_json::to_vec_pretty(&result).unwrap(),
        )
        .unwrap();
    }
}
