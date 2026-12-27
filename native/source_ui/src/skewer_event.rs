// SPDX-License-Identifier: GPL-3.0-or-later
//! Revision-bound delivery of the original base-form Sim selector message.
use crate::{HostValue as V, actor::EditorSnapshot};
use external_cas_fidelity::installed::SourcePin;
use std::collections::BTreeSet;
#[path = "reviewed_cas_provider.rs"]
pub(crate) mod reviewed_cas_provider;
use reviewed_cas_provider::ReviewedCasProvider;

pub const MESSAGE: &str = "CASRefreshSimIcons";
const SIM_SELECTOR: (u64, &str) = (
    0x26df_5b0a_7b97_963e,
    "9c47d530cc8d548c8e9e78ad6e44ae33a8e24645eaf54af9d42dbeb684780a21",
);

pub struct SkewerRefresh {
    pub revision: u64,
    pub packet: V,
    pub scope: SkewerScope,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SkewerScope {
    VerifiedHousehold,
    WorkingHousehold,
    StandaloneExistingSim,
}

impl SkewerRefresh {
    pub(crate) fn validate_for(&self, snapshot: &EditorSnapshot) -> Result<(), String> {
        let sim = snapshot.sim.as_ref().filter(|_| snapshot.ready && snapshot.revision == self.revision)
            .ok_or("Original selector refresh is stale or the editor is unready")?;
        let V::Object(packet) = &self.packet else {
            return Err("Original selector refresh requires a SkewerData constructor object".into());
        };
        let (Some(V::List(rows)), Some(V::List(alternates)), Some(V::Number(selected))) =
            (packet.get("sim_data"), packet.get("sim_occult_data"), packet.get("selected_sim"))
        else {
            return Err("Original selector refresh is missing its roster or selection".into());
        };
        if packet.len() != 4 || rows.is_empty() || rows.len() > i32::MAX as usize
            || !alternates.is_empty() || packet.get("selected_layer") != Some(&V::Number(0.0))
            || sim.observed_fields.get("occultLayer") != Some(&V::Number(0.0))
            || !signed_int(Some(&V::Number(*selected))) || *selected < 0.0 || *selected >= rows.len() as f64
        {
            return Err("Original selector refresh requires a complete base-form roster and selection".into());
        }
        let standalone = self.scope == SkewerScope::StandaloneExistingSim;
        let working = self.scope == SkewerScope::WorkingHousehold;
        if standalone && (rows.len() != 1 || [
            "CASGetNumSimsInFamily", "CASGetMaxSimsInFamily", "GetFamilyInfo",
        ].iter().any(|name| snapshot.service_replies.contains_key(*name))) {
            return Err("Standalone selector must describe only the working document".into());
        }
        let selected = *selected as usize;
        let mut seen = BTreeSet::new();
        for (index, row) in rows.iter().enumerate() {
            let V::Object(row) = row else {
                return Err("Original selector layer row must be an Object".into());
            };
            let Some(V::String(id)) = row.get("simId") else {
                return Err("Original selector row requires a decimal Sim ID".into());
            };
            if !id.parse::<u64>().is_ok_and(|id_num| id_num != 0 && id_num.to_string() == *id)
                || !seen.insert(id)
                || row.len() != if standalone || working { 12 } else { 17 }
                || row.get("index") != Some(&V::Number(index as f64))
                || row.get("occultLayer") != Some(&V::Number(0.0))
                || row.get("selected") != Some(&V::Bool(index == selected))
                || if working {
                    row.get("loadIcon") != Some(&V::Bool(false))
                } else {
                    row.get("loadIcon") != Some(&V::Bool(true))
                }
                || ["firstName", "lastName"].iter()
                    .any(|name| !matches!(row.get(*name), Some(V::String(_))))
                || !matches!(row.get("isNew"), Some(V::Bool(_)))
                || ["age", "speciesType", "occultType", "allOccultTypes"].iter()
                    .any(|name| !signed_int(row.get(*name)))
            {
                return Err("Original selector layer row differs from the installed base-form shape".into());
            }
            if (standalone || working) && row.get("isNew") != Some(&V::Bool(false)) {
                return Err("Standalone working document requires an existing native Sim".into());
            }
            if !standalone && !working && (
                ["breedName", "tropeId"].iter().any(|name| !matches!(row.get(*name), Some(V::String(_))))
                || ["hasBrokenRelationships", "isPregnant"].iter()
                    .any(|name| !matches!(row.get(*name), Some(V::Bool(_))))
                || !signed_int(row.get("relationshipId"))
            ) {
                return Err("Complete household selector row lacks its observed household metadata".into());
            }
            if index == selected && (*id != sim.sim_id.to_string()
                || row.get("firstName") != Some(&V::String(sim.first_name.clone()))
                || row.get("lastName") != Some(&V::String(sim.last_name.clone()))
                || row.get("age") != sim.age.map(|v| V::Number(f64::from(v))).as_ref()
                || row.get("speciesType") != sim.species_type.map(|v| V::Number(f64::from(v))).as_ref())
            {
                return Err("Original selector row does not match the verified active Sim".into());
            }
        }
        Ok(())
    }
}

/// Keep the executable movie separate from provenance-only inputs. A
/// reviewed override and its original intentionally share a resource key.
pub(crate) fn executing_providers(bundle:&crate::PreparedUiBundle)->Vec<SourcePin>{
    ["caslibrary","cassimselector","cascustomizer","classlibrarygamedata","uicontainer","casnamefield"]
        .into_iter().filter_map(|name|{
        let gfx=bundle.resources.get(&format!("{name}.gfx"))?;
        let swf=bundle.resources.get(&format!("{name}.swf"))?;
        let provider=gfx.movie_provider.as_ref()?;
        if swf.movie_provider.as_ref()!=Some(provider) || !std::sync::Arc::ptr_eq(&gfx.runtime_bytes,&swf.runtime_bytes)
            || !bundle.source_pins.contains(provider){return None}
        Some(provider.clone())
    }).collect()
}

pub(crate) fn deliver(
    refresh: SkewerRefresh,
    snapshot: &EditorSnapshot,
    pins: &[SourcePin],
    send: impl FnOnce(&str, V) -> Result<V, String>,
) -> Result<V, String> {
    refresh.validate_for(snapshot)?;
    if !matches!(reviewed_cas_provider::classify(pins), Some(ReviewedCasProvider::Expansion | ReviewedCasProvider::PalettePair))
        || !reviewed_cas_provider::pinned(pins, SIM_SELECTOR.0, SIM_SELECTOR.1)
    {
        return Err("Original selector constructor or listener has an unqualified movie provider".into());
    }
    // The selected CommunicationManager.SendUIMessage constructs SkewerData
    // from this object via the class registered by the selector's listener.
    // Reuse native dispatch and its typed construction without rooting a
    // second AVM2 instance for each refresh.
    match send(MESSAGE, refresh.packet)? {
        V::Bool(true) => Ok(V::Bool(true)),
        _ => Err("Original selector refresh was not acknowledged by the source movie".into()),
    }
}

fn signed_int(value: Option<&V>) -> bool {
    matches!(value, Some(V::Number(n)) if n.fract() == 0.0
        && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::ObservedSimInfo;
    use external_cas_assets::ResourceKey;

    const ID: u64 = 9_007_199_254_740_993;

    fn object<const N: usize>(entries: [(&str, V); N]) -> V {
        V::Object(entries.into_iter().map(|(key, value)| (key.into(), value)).collect())
    }

    fn snapshot() -> EditorSnapshot {
        EditorSnapshot {
            ready: true,
            revision: 7,
            sim: Some(ObservedSimInfo {
                sim_id: ID,
                first_name: "Test".into(),
                last_name: "Sim".into(),
                age: Some(32),
                gender: Some(4096),
                species_type: Some(1),
                observed_fields: [("occultLayer".into(), V::Number(0.0))].into(),
            }),
            ..Default::default()
        }
    }

    fn refresh(revision: u64) -> SkewerRefresh {
        let row = object([
            ("index", V::Number(0.0)),
            ("simId", V::String(ID.to_string())),
            ("firstName", V::String("Test".into())),
            ("lastName", V::String("Sim".into())),
            ("breedName", V::String(String::new())),
            ("age", V::Number(32.0)),
            ("speciesType", V::Number(1.0)),
            ("isNew", V::Bool(false)),
            ("hasBrokenRelationships", V::Bool(false)),
            ("relationshipId", V::Number(0.0)),
            ("tropeId", V::String("0".into())),
            ("isPregnant", V::Bool(false)),
            ("occultType", V::Number(0.0)),
            ("allOccultTypes", V::Number(1.0)),
            ("occultLayer", V::Number(0.0)),
            ("selected", V::Bool(true)),
            ("loadIcon", V::Bool(true)),
        ]);
        SkewerRefresh {
            revision,
            scope: SkewerScope::VerifiedHousehold,
            packet: object([
                ("sim_data", V::List(vec![row])),
                ("sim_occult_data", V::List(Vec::new())),
                ("selected_sim", V::Number(0.0)),
                ("selected_layer", V::Number(0.0)),
            ]),
        }
    }

    fn pins() -> [SourcePin; 3] {
        [
            (reviewed_cas_provider::LIBRARY, reviewed_cas_provider::EXPANSION_LIBRARY),
            SIM_SELECTOR,
            (reviewed_cas_provider::MAIN, reviewed_cas_provider::EXPANSION_MAIN),
        ].map(|(instance, digest)| SourcePin {
            provider_path: "observed.package".into(),
            key: ResourceKey::new(external_cas_fidelity::installed::GFX_TYPE, 0, instance),
            ordinal: 0,
            index_sha256: "a".repeat(64),
            payload_sha256: digest.into(),
        })
    }

    #[test]
    fn reviewed_override_must_be_the_executing_movie_and_not_just_a_retained_dependency(){
        let selected=pins();
        let mut original=selected[0].clone();
        original.provider_path="native.package".into();
        original.payload_sha256="f".repeat(64);
        let mut bundle=crate::PreparedUiBundle{
            root:"root".into(),resources:Default::default(),source_pins:vec![original.clone(),selected[0].clone(),selected[1].clone()],
            device_fonts:vec![],preparation:vec![]
        };
        for (name,provider) in ["caslibrary","cassimselector"].into_iter().zip(&selected){
            let mut resource=crate::PreparedResource::new(vec![1,2,3]);
            resource.movie_provider=Some(provider.clone());
            bundle.resources.insert(format!("{name}.gfx"),resource.clone());
            bundle.resources.insert(format!("{name}.swf"),resource);
        }
        assert_eq!(executing_providers(&bundle),selected[..2]);
        bundle.source_pins.reverse();
        assert_eq!(executing_providers(&bundle),selected[..2]);
        bundle.resources.get_mut("caslibrary.gfx").unwrap().movie_provider=Some(original.clone());
        assert_eq!(executing_providers(&bundle).len(),1);
        bundle.resources.get_mut("caslibrary.swf").unwrap().movie_provider=Some(original);
        assert!(deliver(refresh(7),&snapshot(),&executing_providers(&bundle),|_,_|panic!("wrong movie")).is_err());
    }

    #[test]
    #[ignore = "requires the reviewed private paired pins and the installed UI source package"]
    fn reviewed_private_pair_qualifies_all_existing_host_routes() {
        use crate::{HostBridge, HostReply, HostRequest, text_input_focus::TextInputFocus};
        use external_cas_assets::PackageIndex;
        use external_cas_fidelity::installed::{load_movie, load_pinned_movie};
        use std::sync::atomic::AtomicBool;

        let path = std::env::var_os("EXTERNAL_CAS_REVIEWED_PAIR_PINS").expect("select the reviewed pin manifest");
        let overrides: Vec<SourcePin> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let base = std::env::var_os("EXTERNAL_CAS_FOCUS_UI_PACKAGE").expect("select the installed UI package");
        let base = PackageIndex::open(base).unwrap();
        // Revalidate the exact private resources. Full bundle preparation is
        // a separate gate because the pair also references the installed
        // SimMattically atlas retained outside this package.
        let mut executing = Vec::new();
        for selector in &overrides {
            let index = PackageIndex::open(&selector.provider_path).unwrap();
            executing.push(load_pinned_movie(&index, selector, &AtomicBool::new(false)).unwrap().pin);
        }
        for name in ["UIContainer", "CASSimSelector", "CASNameField"] {
            executing.push(load_movie(&base, name).unwrap().pin);
        }
        assert_eq!(reviewed_cas_provider::classify(&executing), Some(ReviewedCasProvider::PalettePair));
        let mut provenance_only = executing.clone();
        provenance_only.push(load_movie(&base, "CASLibrary").unwrap().pin);
        assert!(reviewed_cas_provider::classify(&provenance_only).is_none());
        assert_eq!(deliver(refresh(7), &snapshot(), &executing, |name, _| {
            assert_eq!(name, MESSAGE);
            Ok(V::Bool(true))
        }), Ok(V::Bool(true)));
        assert!(crate::occults::qualified_cas_library(&executing));
        let focus = TextInputFocus::for_movies(&executing);
        let request = HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: "SetTextFieldInput".into(),
            args: vec![V::String("SetTextFieldInput".into()), V::Bool(true), V::Bool(false)],
        };
        assert!(matches!(focus.reply(&request), Some(HostReply::Value(V::Undefined))));
        let name_request = HostRequest {
            request_id: 2,
            bridge: HostBridge::CallGameService,
            name: "CASTextFieldFocusChange".into(),
            args: vec![
                V::String("CASTextFieldFocusChange".into()),
                object([("hasFocus", V::Bool(true))]),
                V::Bool(false),
            ],
        };
        assert!(matches!(focus.reply(&name_request), Some(HostReply::Value(V::Undefined))));

        let missing_product: Vec<_> = executing.iter().filter(|pin| pin.key.instance_id != 0x1227_2e1a_c0c1_f8e2).cloned().collect();
        assert!(reviewed_cas_provider::classify(&missing_product).is_none());
        let mut split = executing.clone();
        split.iter_mut().find(|pin| pin.key.instance_id == reviewed_cas_provider::MAIN)
            .unwrap().provider_path = "different-provider.package".into();
        assert!(reviewed_cas_provider::classify(&split).is_none());
        let mut wrong_index = executing.clone();
        wrong_index.iter_mut().find(|pin| pin.key.instance_id == reviewed_cas_provider::MAIN)
            .unwrap().index_sha256.clear();
        assert!(reviewed_cas_provider::classify(&wrong_index).is_none());
        let mut mixed = executing;
        mixed.iter_mut().find(|pin| pin.key.instance_id == reviewed_cas_provider::MAIN)
            .unwrap().payload_sha256 = reviewed_cas_provider::EXPANSION_MAIN.into();
        assert!(reviewed_cas_provider::classify(&mixed).is_none());
        assert!(!crate::occults::qualified_cas_library(&mixed));
        assert!(matches!(TextInputFocus::for_movies(&mixed).reply(&request), Some(HostReply::Unavailable(_))));
        assert!(deliver(refresh(7), &snapshot(), &mixed, |_, _| panic!("mixed pair dispatched")).is_err());
    }

    #[test]
    fn standalone_delivery_cannot_claim_household_state() {
        let mut standalone = refresh(7);
        standalone.scope = SkewerScope::StandaloneExistingSim;
        let V::Object(packet) = &mut standalone.packet else { panic!("fixture packet") };
        let V::List(rows) = packet.get_mut("sim_data").unwrap() else { panic!("fixture roster") };
        let V::Object(row) = &mut rows[0] else { panic!("fixture row") };
        for key in ["breedName", "hasBrokenRelationships", "relationshipId", "tropeId", "isPregnant"] {
            row.remove(key);
        }
        let current = snapshot();
        assert!(standalone.validate_for(&current).is_ok());
        let mut family = current.clone();
        family.service_replies.insert("CASGetNumSimsInFamily".into(), V::Number(1.0));
        assert!(standalone.validate_for(&family).is_err());
        standalone.scope = SkewerScope::VerifiedHousehold;
        assert!(standalone.validate_for(&current).is_err());
        standalone.scope = SkewerScope::StandaloneExistingSim;
        let V::Object(packet) = &mut standalone.packet else { panic!("fixture packet") };
        let V::List(rows) = packet.get_mut("sim_data").unwrap() else { panic!("fixture roster") };
        let V::Object(row) = &mut rows[0] else { panic!("fixture row") };
        row.insert("isPregnant".into(), V::Bool(false));
        assert!(standalone.validate_for(&current).is_err());
    }

    #[test]
    fn delivery_routes_only_verified_packets_and_requires_native_acknowledgment() {
        let selected = snapshot();
        let mut movies = pins();
        assert_eq!(deliver(refresh(7), &selected, &movies, |name, packet| {
            assert_eq!(name, "CASRefreshSimIcons");
            assert_eq!(packet, refresh(7).packet);
            Ok(V::Bool(true))
        }), Ok(V::Bool(true)));
        assert!(deliver(refresh(7), &selected, &movies, |_, _| Ok(V::Bool(false))).is_err());
        assert!(deliver(refresh(6), &selected, &movies, |_, _| panic!("stale event dispatched")).is_err());
        let mut switched = snapshot();
        switched.sim.as_mut().unwrap().sim_id += 1;
        assert!(deliver(refresh(7), &switched, &movies, |_, _| panic!("wrong Sim dispatched")).is_err());
        movies[0].payload_sha256.clear();
        assert!(deliver(refresh(7), &selected, &movies, |_, _| panic!("wrong provider dispatched")).is_err());
    }
}
