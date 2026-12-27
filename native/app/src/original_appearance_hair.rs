//! Head-hair swatch from the selected stored CASP and its exact source bytes.
//!
//! The retained QA14 CASP 034AEECB:00000000:000000000000C5C1 has one
//! unmodified swatch and no nonempty swatch reference. The original
//! ColorSwatchPanel compares the returned uint against the same row color
//! it uses for an authored head-hair selection.

use crate::library::SourcePin;
use external_cas_assets::{Catalog, ResourceKey, casp::CasPart};
use external_cas_character::{CharacterPlan, ResourceObservation};
use external_cas_scene::FormSelection;
use external_cas_tray::{
    OutfitAppearance, OutfitPartAppearance, SimAppearance, saves::SaveFormSelector, sha256,
};

const HAIR: u32 = 2;
const CASP: u32 = 0x034a_eecb;
const NEUTRAL_COLOR: u64 = 0x4000_0000_0000_0000;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeadHairColor {
    pub(super) sim_id: u64,
    pub(super) sim_revision: String,
    pub(super) form_revision: String,
    pub(super) form_index: Option<usize>,
    pub(super) outfit_id: u64,
    pub(super) outfit_index: usize,
    pub(super) outfit_revision: String,
    pub(super) part_id: u64,
    pub(super) argb: u32,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct HeadHairSource {
    pub(crate) color: HeadHairColor,
    pub(crate) pin: SourcePin,
    #[serde(skip)]
    pub(crate) original_bytes: std::sync::Arc<[u8]>,
}

impl HeadHairSource {
    pub(crate) fn from_retained(
        color: HeadHairColor,
        pin: SourcePin,
        original_bytes: std::sync::Arc<[u8]>,
    ) -> Result<Self, String> {
        let key: ResourceKey = pin
            .key
            .parse()
            .map_err(|_| "Invalid head-hair resource key.")?;
        if color.sim_id == 0
            || color.outfit_id == 0
            || color.part_id == 0
            || key.type_id != CASP
            || key.instance_id != color.part_id
            || sha256(&original_bytes) != pin.payload_sha256
            || source_argb(&original_bytes)? != color.argb
        {
            return Err("The retained head-hair source or swatch differs.".into());
        }
        Ok(Self {
            color,
            pin,
            original_bytes,
        })
    }

    pub(crate) fn verify_receipt(
        &self,
        receipt: &crate::character_view::Receipt,
    ) -> Result<(), String> {
        let identity = &receipt.identity;
        let selected = receipt
            .selected_form
            .as_ref()
            .ok_or("Prepared head-hair form is absent.")?;
        let color = &self.color;
        if color.sim_id != identity.sim_id
            || color.sim_revision != identity.native_sha256
            || color.form_index != selected.occult_form_index
            || selected.alternate != color.form_index.is_some()
            || identity
                .form
                .is_some_and(|index| color.form_index != Some(index))
            || identity
                .outfit_index
                .is_some_and(|index| color.outfit_index != index)
            || (color.form_index.is_none() && color.form_revision != color.sim_revision)
            || !is_digest(&color.form_revision)
            || !is_digest(&color.outfit_revision)
        {
            return Err(
                "The retained head-hair swatch belongs to a different Sim, form or outfit.".into(),
            );
        }
        let same_pin = |pin: &&SourcePin| {
            pin.key == self.pin.key
                && pin.ordinal == self.pin.ordinal
                && crate::same_provider_path(&pin.provider_path, &self.pin.provider_path)
                && pin.index_sha256 == self.pin.index_sha256
                && pin.payload_sha256 == self.pin.payload_sha256
        };
        if receipt.source_pins.iter().filter(same_pin).count() != 1
            || receipt
                .sim_info_ui
                .source_pins
                .iter()
                .filter(same_pin)
                .count()
                != 1
        {
            return Err("The retained head-hair CASP has no exact receipt source pin.".into());
        }
        Ok(())
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn native_head_hair(outfit: &OutfitAppearance) -> Result<&OutfitPartAppearance, String> {
    let mut hair = outfit
        .parts
        .iter()
        .filter(|part| part.body_type == HAIR && part.cas_part_id != 0);
    let selected = hair
        .next()
        .ok_or("No selected native head-hair part was observed.")?;
    if hair.next().is_some() {
        return Err("The selected outfit has multiple native head-hair parts.".into());
    }
    if selected
        .color_shift
        .is_some_and(|shift| shift != NEUTRAL_COLOR)
    {
        return Err("The stored head-hair swatch has an unqualified color shift.".into());
    }
    Ok(selected)
}

pub(crate) fn project_head_hair_source(
    plan: &CharacterPlan,
    catalog: &Catalog,
) -> Result<HeadHairSource, String> {
    let (color, source) = project_head_hair_color(plan)?;
    let provider = source
        .selected
        .ok_or("The selected head-hair CASP source is absent.")?;
    let (package, entry) = catalog
        .provider(provider)
        .ok_or("The selected head-hair CASP provider changed.")?;
    if entry.key != source.key || entry.deleted() {
        return Err("The selected head-hair CASP provider changed.".into());
    }
    let digest = source
        .payload_sha256
        .ok_or("The selected head-hair CASP digest is absent.")?;
    let pin = SourcePin {
        key: source.key.to_string(),
        provider_path: package.path.clone(),
        ordinal: entry.ordinal,
        index_sha256: crate::hash_string(&package.index_sha256),
        payload_sha256: crate::hash_string(&digest),
    };
    let bytes = source
        .bytes
        .clone()
        .ok_or("The selected head-hair CASP bytes are absent.")?;
    Ok(HeadHairSource {
        color,
        pin,
        original_bytes: bytes,
    })
}

/// Run on the existing native character worker, where the winning retained
/// catalog bytes are available. A substituted or unverified CASP supplies no
/// original selected swatch for this query.
fn project_head_hair_color(
    plan: &CharacterPlan,
) -> Result<(HeadHairColor, &ResourceObservation), String> {
    let selector = match plan.scene.resolved_form {
        Some(FormSelection::Base) => SaveFormSelector::Base,
        Some(FormSelection::OccultIndex(index)) => SaveFormSelector::Occult {
            index,
            occult_type: plan
                .native
                .occult_forms
                .get(index)
                .ok_or("Selected head-hair form is absent.")?
                .occult_type,
        },
        _ => return Err("The selected head-hair form is unresolved.".into()),
    };
    let index = plan
        .scene
        .outfit_index
        .ok_or("The selected head-hair outfit is unresolved.")?;
    let (form_revision, outfit, slot) = selected_slot(&plan.native, &selector, index)?;
    if plan.scene.outfit_id != Some(outfit.outfit_id)
        || plan.scene.native_sim_sha256 != plan.native.base.native.sha256
    {
        return Err(
            "The rendered outfit or Sim differs from the selected head-hair record.".into(),
        );
    }
    let mut parts = plan
        .parts
        .iter()
        .filter(|part| part.native_slot.part_index == slot.part_index);
    let part = parts
        .next()
        .filter(|part| {
            part.native_slot.cas_part_id == slot.cas_part_id
                && part.native_slot.body_type == slot.body_type
                && part.native_slot.color_shift == slot.color_shift
                && part.substitution.is_none()
                && !part.substitution_unresolved
        })
        .ok_or("The selected head-hair part has no exact rendered CASP.")?;
    if parts.next().is_some() {
        return Err("The selected head-hair part is ambiguous.".into());
    }
    let source = part
        .original_source
        .as_ref()
        .filter(|source| {
            source.selected.is_some()
                && source.error.is_none()
                && part.casp_candidates.contains(&source.key)
                && part
                    .source
                    .as_ref()
                    .is_some_and(|active| std::sync::Arc::ptr_eq(active, source))
        })
        .ok_or("The selected head-hair CASP provider is unqualified.")?;
    let bytes = source
        .bytes
        .as_deref()
        .ok_or("The selected head-hair CASP bytes are absent.")?;
    let digest = source
        .payload_sha256
        .ok_or("The selected head-hair CASP digest is absent.")?;
    let expected = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let color = qualified_color(
        &plan.native,
        match selector {
            SaveFormSelector::Base => None,
            SaveFormSelector::Occult { index, .. } => Some(index),
        },
        form_revision,
        outfit,
        slot,
        source.key,
        bytes,
        &expected,
    )?;
    Ok((color, source))
}

fn selected_slot<'a>(
    native: &'a SimAppearance,
    selector: &SaveFormSelector,
    index: usize,
) -> Result<(&'a str, &'a OutfitAppearance, &'a OutfitPartAppearance), String> {
    if native.sim_id == 0 || sha256(&native.base.native.bytes) != native.base.native.sha256 {
        return Err("The head-hair Sim revision changed.".into());
    }
    let form = match *selector {
        SaveFormSelector::Base => &native.base,
        SaveFormSelector::Occult { index, occult_type } => native
            .occult_forms
            .get(index)
            .filter(|form| form.occult_form_index == Some(index) && form.occult_type == occult_type)
            .ok_or("The selected head-hair form changed.")?,
    };
    if sha256(&form.native.bytes) != form.native.sha256 {
        return Err("The selected head-hair form revision changed.".into());
    }
    let outfit = form
        .outfits
        .get(index)
        .filter(|outfit| {
            outfit.outfit_index == index && sha256(&outfit.native.bytes) == outfit.native.sha256
        })
        .ok_or("The selected head-hair outfit changed.")?;
    let selected = native_head_hair(outfit)?;
    Ok((&form.native.sha256, outfit, selected))
}

fn qualified_color(
    native: &SimAppearance,
    form_index: Option<usize>,
    form_revision: &str,
    outfit: &OutfitAppearance,
    slot: &OutfitPartAppearance,
    key: ResourceKey,
    raw: &[u8],
    expected_sha256: &str,
) -> Result<HeadHairColor, String> {
    if key.type_id != CASP || key.instance_id != slot.cas_part_id || sha256(raw) != expected_sha256
    {
        return Err("The exact selected head-hair CASP source changed.".into());
    }
    if slot.color_shift.is_some_and(|shift| shift != NEUTRAL_COLOR) {
        return Err("The stored head-hair swatch has unqualified modifiers or references.".into());
    }
    Ok(HeadHairColor {
        sim_id: native.sim_id,
        sim_revision: native.base.native.sha256.clone(),
        form_revision: form_revision.to_owned(),
        form_index,
        outfit_id: outfit.outfit_id,
        outfit_index: outfit.outfit_index,
        outfit_revision: outfit.native.sha256.clone(),
        part_id: slot.cas_part_id,
        argb: source_argb(raw)?,
    })
}

fn source_argb(raw: &[u8]) -> Result<u32, String> {
    let casp = CasPart::parse(raw).map_err(|error| error.to_string())?;
    if casp.body_type != HAIR
        || casp.roles.iter().any(|reference| {
            matches!(reference.role, "swatch" | "hair-color") && !reference.key.is_empty()
        })
    {
        return Err("The stored head-hair swatch has unqualified modifiers or references.".into());
    }
    let [argb] = casp.colors.as_slice() else {
        return Err("The source head hair does not identify a single swatch color.".into());
    };
    if *argb == 0 {
        return Err("The source head-hair color is empty.".into());
    }
    // ColorSwatchPanel.RefreshHeadHairColor consumes an unsigned numeric
    // swatch color. The panel compares this directly with its row's color.
    Ok(*argb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::original_appearance::{
        HEAD_HAIR_COLOR, SNAPSHOT_KEY, attach_head_hair_color, project, reply,
    };
    use external_cas_assets::{PackageIndex, ReadLimits};
    use external_cas_source_ui::{
        HostBridge, HostReply, HostRequest, HostValue,
        actor::{EditorSnapshot, ObservedSimInfo},
    };
    use external_cas_tray::live_draft::open_live_draft;
    use std::{collections::BTreeMap, env, fs, path::PathBuf};

    #[test]
    #[ignore = "reads the pinned retained draft and authorized installed CASP"]
    fn resolves_hair_swatch_from_the_same_native_qa14_outfit() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .to_owned();
        let draft_path =
            root.join(".local/live-draft-qualification/native-capture-1544-1/accepted.casdraft");
        let receipt_path = root.join(".local/evidence/qa14-source-startup-01/report.json");
        let retained_pkg =
            PathBuf::from(env::var_os("EXTERNAL_CAS_ORIGINAL_HAIR_PACKAGE").unwrap())
                .canonicalize()
                .unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(receipt_path).unwrap()).unwrap();
        let played = &report["native_character"];
        let draft = open_live_draft(&draft_path).unwrap();
        let native = draft.appearance().unwrap().remove(0);
        assert_eq!(
            played["identity"]["native_sha256"].as_str(),
            Some(native.base.native.sha256.as_str())
        );
        assert!(played["identity"]["form"].is_null());
        let index = played["identity"]["outfit_index"].as_u64().unwrap() as usize;
        let (form_revision, outfit, slot) =
            selected_slot(&native, &SaveFormSelector::Base, index).unwrap();
        let pins = played["source_pins"].as_array().unwrap();
        let suffix = format!(":{:016X}", slot.cas_part_id);
        let candidates: Vec<_> = pins
            .iter()
            .filter(|pin| {
                pin["key"]
                    .as_str()
                    .is_some_and(|key| key.starts_with("034AEECB:") && key.ends_with(&suffix))
            })
            .collect();
        let [pin] = candidates.as_slice() else {
            panic!("The retained head hair must have one qualified source pin")
        };
        assert_eq!(
            PathBuf::from(pin["provider_path"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            retained_pkg
        );
        let package = PackageIndex::open(&retained_pkg).unwrap();
        let ordinal = pin["ordinal"].as_u64().unwrap() as u32;
        let entry = package
            .entries
            .iter()
            .find(|row| row.ordinal == ordinal)
            .unwrap();
        assert_eq!(entry.key.to_string(), pin["key"].as_str().unwrap());
        let index_hash: String = package
            .index_sha256
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(pin["index_sha256"].as_str(), Some(index_hash.as_str()));
        let bytes = package.read_resource(entry, ReadLimits::default()).unwrap();
        let digest = pin["payload_sha256"].as_str().unwrap();
        let hair = qualified_color(
            &native,
            None,
            form_revision,
            outfit,
            slot,
            entry.key,
            &bytes,
            digest,
        )
        .unwrap();
        assert_eq!(hair.argb, 0xff11_1111);
        use external_cas_character::{CharacterPart, PartSelection, ResourceObservation};
        use external_cas_scene::ScenePlan;
        let provider = external_cas_assets::scan::Provider {
            package_index: 0,
            entry_index: ordinal as usize,
        };
        let hash: [u8; 32] = std::array::from_fn(|index| {
            u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16).unwrap()
        });
        let source = std::sync::Arc::new(ResourceObservation {
            key: entry.key,
            candidates: Vec::new(),
            selected: Some(provider),
            selection: "Independently verified retained source pin".into(),
            effective_policy: None,
            payload_sha256: Some(hash),
            bytes: Some(bytes.clone().into()),
            error: None,
        });
        let mut plan = CharacterPlan {
            native: native.clone(),
            scene: ScenePlan {
                native_sim_sha256: native.base.native.sha256.clone(),
                resolved_form: Some(FormSelection::Base),
                outfit_index: Some(index),
                outfit_id: Some(outfit.outfit_id),
                rig: None,
                rig_name: None,
                outfit: Vec::new(),
                tone: None,
                rig_payload: None,
                morphs: Vec::new(),
                failures: Vec::new(),
                complete_sim: false,
                catalog_issue_count: 0,
            },
            morph: None,
            rig: None,
            parts: vec![CharacterPart {
                native_slot: slot.clone(),
                casp_candidates: vec![entry.key],
                source: Some(source.clone()),
                original_source: Some(source),
                substitution: None,
                substitution_unresolved: false,
                reference_selection: PartSelection::Unqualified,
                selected_lod: None,
                casp: None,
                meshes: Vec::new(),
                materials: Vec::new(),
                region_source: None,
                region_map: None,
                issues: Vec::new(),
            }],
            genetic_parts: Vec::new(),
            skin_materials: Vec::new(),
            tuning: Vec::new(),
            gates: Vec::new(),
            steps: Vec::new(),
            scope_coverage: None,
            observed_game_version: None,
            resource_bytes: 0,
            inspection_vertices: 0,
            complete: false,
        };
        assert_eq!(project_head_hair_color(&plan).unwrap().0.argb, hair.argb);
        let catalog = Catalog::scan_roots(
            &[retained_pkg],
            &std::sync::atomic::AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let retained = project_head_hair_source(&plan, &catalog).unwrap();
        assert_eq!(retained.color, hair);
        assert_eq!(retained.pin.key, pin["key"].as_str().unwrap());
        assert_eq!(retained.pin.payload_sha256, digest);
        let identity = serde_json::from_value(played["identity"].clone()).unwrap();
        let cached = crate::prepared_disk::check_head_hair_roundtrip(retained.clone(), identity);
        let mut corrupted = retained.color.clone();
        corrupted.argb ^= 1;
        assert!(
            HeadHairSource::from_retained(corrupted, retained.pin, retained.original_bytes)
                .is_err()
        );
        plan.parts[0].substitution_unresolved = true;
        assert!(project_head_hair_color(&plan).is_err());

        let mut wrong = hair.clone();
        wrong.outfit_id ^= 1;
        let mut packet = project(&native, &SaveFormSelector::Base, Some(index), None).unwrap();
        assert!(attach_head_hair_color(&mut packet, &wrong).is_err());
        attach_head_hair_color(&mut packet, &cached.color).unwrap();
        let snapshot = EditorSnapshot {
            ready: true,
            sim: Some(ObservedSimInfo {
                sim_id: native.sim_id,
                first_name: String::new(),
                last_name: String::new(),
                age: native.age,
                gender: native.gender,
                species_type: native.extended_species,
                observed_fields: BTreeMap::new(),
            }),
            service_replies: BTreeMap::from([(SNAPSHOT_KEY.into(), packet)]),
            ..EditorSnapshot::default()
        };
        let mut request = HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: HEAD_HAIR_COLOR.into(),
            args: vec![
                HostValue::String(HEAD_HAIR_COLOR.into()),
                HostValue::Null,
                HostValue::Bool(true),
            ],
        };
        assert!(
            matches!(reply(&snapshot, &request), Some(HostReply::Value(HostValue::Number(value))) if value == f64::from(hair.argb))
        );
        request.args[1] = HostValue::Number(0.);
        assert!(matches!(
            reply(&snapshot, &request),
            Some(HostReply::Unavailable(_))
        ));
        let mut changed = slot.clone();
        changed.color_shift = Some(NEUTRAL_COLOR ^ 1);
        assert!(
            qualified_color(
                &native,
                None,
                form_revision,
                outfit,
                &changed,
                entry.key,
                &bytes,
                digest
            )
            .is_err()
        );
        assert!(
            qualified_color(
                &native,
                None,
                form_revision,
                outfit,
                slot,
                entry.key,
                &bytes,
                ""
            )
            .is_err()
        );
    }
}
