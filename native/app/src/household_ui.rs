//! Observed household service data. Tray identities, native household identities,
//! and metadata portrait Sim identities remain separate; no game is contacted.
#[path = "original_household.rs"]
mod original_household;
pub(crate) use original_household::{
    original_household_replies,
    saved_member_metadata, standalone_portrait_refresh, working_household_refresh, working_member_slot, working_save_count,
};

use crate::{library::SourcePin, trait_metadata::TraitSnapshot};
use external_cas_assets::Catalog;
use external_cas_scene::ScopePolicy;
use external_cas_source_ui::HostValue as V;
use external_cas_tray::{DocumentSummary, HouseholdSummary, MetadataSummary, ProjectDraft, SimAppearance, TrayKind, TrayName};
use serde::Serialize;
use std::{collections::{BTreeMap, BTreeSet}, sync::atomic::{AtomicBool, Ordering}};

#[derive(Clone, Debug, Serialize)]
pub struct RawDocument {
    pub filename: String,
    pub sha256: String,
    pub bytes: Vec<u8>,
}
#[derive(Clone, Debug, Serialize)]
pub struct ObservedHousehold {
    pub summary: HouseholdSummary,
    pub members: Vec<SimAppearance>,
    pub metadata: Vec<(String, MetadataSummary)>,
    pub household_filename: String,
    pub raw_documents: Vec<RawDocument>,
}
impl ObservedHousehold {
    pub fn from_draft(draft: &ProjectDraft, members: Vec<SimAppearance>) -> Result<Self, String> {
        let households = draft.documents().iter().filter_map(|document| match &document.summary {
            DocumentSummary::Household(summary) => Some((document.filename.clone(), summary.clone())), _ => None,
        }).collect::<Vec<_>>();
        let [(filename, summary)] = households.as_slice() else { return Err("Household UI requires exactly one observed native household".into()); };
        let metadata = draft.documents().iter().filter_map(|document| match &document.summary {
            DocumentSummary::Metadata(summary) => Some((document.filename.clone(), summary.clone())), _ => None,
        }).collect();
        let raw_documents = draft.documents().iter().map(|document| RawDocument {
            filename: document.filename.clone(), sha256: document.sha256.clone(), bytes: document.bytes().to_vec(),
        }).collect();
        Ok(Self { summary: summary.clone(), members, metadata, household_filename: filename.clone(), raw_documents })
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct MemberTraits {
    pub sim_id: u64,
    pub native_sha256: String,
    pub traits: TraitSnapshot,
}
#[derive(Clone, Debug, Serialize)]
pub struct HouseholdSnapshot {
    #[serde(serialize_with = "serialize_packet")]
    pub packet: Option<V>,
    pub issues: Vec<String>,
    pub summary: Option<HouseholdSummary>,
    pub family_binding: Option<FamilyBinding>,
    pub member_traits: Vec<MemberTraits>,
    pub source_pins: Vec<SourcePin>,
    pub raw_documents: Vec<RawDocument>,
}
#[derive(Clone, Debug, Serialize)]
pub struct FamilyBinding {
    /// Explicit imported-editor identity, independently observed from each
    /// member's stored parent ID. Native marshallers expose independent fields.
    pub imported_current_family_id: u64,
    pub tray_template_family_id: Option<u64>,
    pub tray_instance_id: u64,
    pub policy: String,
    pub namespace_note: String,
}
impl HouseholdSnapshot {
    pub fn unobserved() -> Self {
        Self { packet: None, issues: vec!["Native household source is unobserved".into()], summary: None, family_binding: None,
            member_traits: Vec::new(), source_pins: Vec::new(), raw_documents: Vec::new() }
    }
}
fn serialize_packet<S: serde::Serializer>(value: &Option<V>, serializer: S) -> Result<S::Ok, S::Error> {
    fn json(value: &V) -> serde_json::Value {
        match value {
            V::Undefined | V::Null => serde_json::Value::Null,
            V::Bool(value) => (*value).into(),
            V::Number(value) => serde_json::Number::from_f64(*value).map(serde_json::Value::Number).unwrap_or_default(),
            V::String(value) => value.clone().into(),
            V::List(values) => serde_json::Value::Array(values.iter().map(json).collect()),
            V::Object(fields) => serde_json::Value::Object(fields.iter().map(|(key, value)| (key.clone(), json(value))).collect()),
            V::Avm2Handle(_) => serde_json::json!({"unsupported":"VM identity"}),
        }
    }
    value.as_ref().map(json).serialize(serializer)
}
fn validate_identity(input: &ObservedHousehold) -> Result<FamilyBinding, String> {
    let household_name = TrayName::parse(&input.household_filename).map_err(|e| e.to_string())?;
    if household_name.kind != TrayKind::Household { return Err("Household source filename kind differs".into()); }
    if input.metadata.len() > 1 { return Err("Multiple metadata documents make the Tray family association ambiguous".into()); }
    for (filename, metadata) in &input.metadata {
        let name = TrayName::parse(filename).map_err(|e| e.to_string())?;
        if name.kind != TrayKind::Metadata || metadata.tray_id != Some(name.instance) || name.instance != household_name.instance {
            return Err("Metadata Tray identity and household filename association differ; native family ID is not a Tray ID substitute".into());
        }
        if metadata.declared_family_size.is_some_and(|size| size != input.summary.sims.len() as u64) {
            return Err("Metadata family size differs from observed native membership".into());
        }
    }
    if input.summary.sims.len() != input.members.len() { return Err("Household and appearance member counts differ".into()); }
    let mut ids = BTreeSet::new();
    for (index, (metadata, member)) in input.summary.sims.iter().zip(&input.members).enumerate() {
        if member.sim_id == 0 || !ids.insert(member.sim_id) || metadata.sim_id != Some(member.sim_id) || member.sim_index != index {
            return Err("Household native member identity/order is absent or ambiguous".into());
        }
        if metadata.native_sha256 != member.base.native.sha256
            || external_cas_tray::sha256(&member.base.native.bytes) != member.base.native.sha256 {
            return Err("Household appearance belongs to a different native member revision".into());
        }
        if metadata.age != member.age.map(u64::from) || metadata.gender != member.gender.map(u64::from) {
            return Err("Household member age/gender observations conflict".into());
        }
    }
    for document in &input.raw_documents {
        if external_cas_tray::sha256(&document.bytes) != document.sha256 {
            return Err("Household raw document changed after observation".into());
        }
    }
    Ok(FamilyBinding {
        imported_current_family_id: input.summary.family_id.unwrap_or(household_name.instance),
        tray_template_family_id: input.summary.family_id,
        tray_instance_id: household_name.instance,
        policy: "ImportedTrayGroup".into(),
        namespace_note: "Imported editor group identity; native CFamily constructor mapping and live game household identity remain unqualified. Stored member household IDs are retained independently.".into(),
    })
}
fn list(ids: &[u64]) -> V { V::List(ids.iter().map(|id| V::String(id.to_string())).collect()) }
fn packet(input: &ObservedHousehold, traits: &[MemberTraits]) -> Result<V, String> {
    let binding = validate_identity(input)?;
    let mut family_sims = Vec::new();
    if traits.len() != input.members.len() { return Err("Per-member trait classification is incomplete".into()); }
    for ((metadata, member), classified) in input.summary.sims.iter().zip(&input.members).zip(traits) {
        if classified.sim_id != member.sim_id || classified.native_sha256 != member.base.native.sha256 {
            return Err("Household trait classification belongs to a different member revision".into());
        }
        let projection = classified.traits.projection.as_ref().ok_or_else(|| format!("Sim {} personality trait classification is unresolved", member.sim_id))?;
        let mut fields = BTreeMap::from([
            ("id".into(), V::String(member.sim_id.to_string())),
            ("name".into(), V::String(metadata.first_name.clone())),
            ("lastName".into(), V::String(metadata.last_name.clone())),
            ("traitIds".into(), list(&projection.personality_ids)),
            ("preferenceLikeIds".into(), list(&projection.preference_like_ids)),
            ("preferenceDislikeIds".into(), list(&projection.preference_dislike_ids)),
        ]);
        if let Some(id) = metadata.household_id { fields.insert("householdId".into(), V::String(id.to_string())); }
        for (name, value) in [("age", member.age), ("gender", member.gender), ("species", member.extended_species), ("allOccultTypes", member.occult_types)] {
            if let Some(value) = value { fields.insert(name.into(), V::Number(f64::from(value))); }
        }
        if let Some(id) = projection.bonus_trait_ids.first() { fields.insert("bonusTraitId".into(), V::String(id.to_string())); }
        if let Some(id) = projection.ghost_trait_ids.first() { fields.insert("ghostTraitId".into(), V::String(id.to_string())); }
        family_sims.push(V::Object(fields));
    }
    Ok(V::Object(BTreeMap::from([
        ("familyId".into(), V::String(binding.imported_current_family_id.to_string())),
        ("familyName".into(), V::String(input.summary.family_name.clone())),
        ("familySims".into(), V::List(family_sims)),
    ])))
}
/// The caller merges all returned pins into its final source guard before
/// publishing this packet. Native draft bytes remain immutable throughout.
pub(crate) fn build<'a>(
    input: &ObservedHousehold, catalog: &'a Catalog, policy: &ScopePolicy<'a>,
    selected: Option<(&SimAppearance, &TraitSnapshot)>, cancel: &AtomicBool,
) -> Result<HouseholdSnapshot, String> {
    let mut output = HouseholdSnapshot { packet: None, issues: Vec::new(), summary: Some(input.summary.clone()), family_binding: None,
        member_traits: Vec::new(), source_pins: Vec::new(), raw_documents: input.raw_documents.clone() };
    match validate_identity(input) {
        Ok(binding) => output.family_binding = Some(binding),
        Err(issue) => { output.issues.push(issue); return Ok(output); }
    }
    if input.members.len() > 64 { output.issues.push("Household exceeds64-member metadata budget; original membership and bytes retained".into()); return Ok(output); }
    let mut retained_bytes = 0usize;
    for member in &input.members {
        if cancel.load(Ordering::Relaxed) { return Err("Household metadata loading cancelled".into()); }
        let native_traits = match member.native_traits() {
            Ok(observed) => observed,
            Err(issue) => { output.issues.push(format!("Sim {} native traits: {issue}", member.sim_id)); break; }
        };
        let ids = native_traits.as_ref().map(|tracker| tracker.ids.as_slice());
        let reused = selected.filter(|(sim, traits)| sim.sim_id == member.sim_id
            && sim.base.native.sha256 == member.base.native.sha256 && traits.native_ids.as_deref() == ids);
        let traits = if let Some((_, traits)) = reused { traits.clone() }
            else { crate::trait_metadata::classify_scoped(ids, catalog, policy, cancel)? };
        retained_bytes = retained_bytes.saturating_add(traits.resources.iter().map(|resource| resource.original_bytes.len()).sum::<usize>());
        if retained_bytes > 128 * 1024 * 1024 { output.issues.push("Household trait metadata exceeds128MiB budget; full native membership retained, packet withheld".into()); break; }
        for resource in &traits.resources { output.source_pins.push(resource.pin.clone()); }
        for issue in &traits.issues { output.issues.push(format!("Sim {}: {issue}", member.sim_id)); }
        output.member_traits.push(MemberTraits { sim_id: member.sim_id, native_sha256: member.base.native.sha256.clone(), traits });
    }
    match packet(input, &output.member_traits) {
        Ok(value) => output.packet = Some(value),
        Err(issue) => output.issues.push(issue),
    }
    Ok(output)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::trait_metadata::TraitProjection;
    use external_cas_tray::SimMetadata;
    fn vint(mut value: u64) -> Vec<u8> {
        let mut output = Vec::new(); while value >= 128 { output.push(value as u8 | 128); value >>= 7; } output.push(value as u8); output
    }
    fn field(number: u64, value: u64) -> Vec<u8> { let mut output = vint(number << 3); output.extend(vint(value)); output }
    fn blob(number: u64, value: &[u8]) -> Vec<u8> { let mut output = vint(number << 3 | 2); output.extend(vint(value.len() as u64)); output.extend(value); output }
    fn member(index: usize, id: u64, household_id: u64) -> (SimMetadata, SimAppearance, MemberTraits) {
        let mut raw = vec![9]; raw.extend(id.to_le_bytes()); raw.push(33); raw.extend(household_id.to_le_bytes());
        raw.extend(blob(5, b"Observed")); raw.extend(blob(6, b"Member")); raw.extend(field(7, 0x1000)); raw.extend(field(8, 32)); raw.extend(field(60, 1));
        let mut native_traits = field(1, 0x0020_0000_0000_0007); native_traits.extend(field(1, 17)); native_traits.extend(field(1, 0x0020_0000_0000_0007));
        raw.extend(blob(30, &blob(10, &native_traits)));
        let native_sha256 = external_cas_tray::sha256(&raw);
        let metadata = SimMetadata { sim_id: Some(id), household_id: Some(household_id), first_name: "Observed".into(), last_name: "Member".into(), gender: Some(0x1000), age: Some(32), skin_tone: None, native_sha256: native_sha256.clone() };
        let appearance: SimAppearance = serde_json::from_value(serde_json::json!({
            "sim_index":index,"sim_id":id,"gender":0x1000,"age":32,"extended_species":1,
            "base":{"outfits":[],"native":{"bytes":raw,"sha256":native_sha256,"fields":[]}},"occult_forms":[]
        })).unwrap();
        let traits = MemberTraits { sim_id: id, native_sha256: appearance.base.native.sha256.clone(), traits: TraitSnapshot {
            native_ids: Some(vec![0x0020_0000_0000_0007,17,0x0020_0000_0000_0007]), rows: Vec::new(), resources: Vec::new(), issues: Vec::new(),
            projection: Some(TraitProjection { personality_ids: vec![0x0020_0000_0000_0007,0x0020_0000_0000_0007], bonus_trait_ids: vec![17], ..Default::default() }),
        } };
        (metadata, appearance, traits)
    }
    fn fixture() -> (ObservedHousehold, Vec<MemberTraits>) {
        let family_id = 0x0020_0000_0000_0001;
        let (one, a, ta) = member(0, 0x0020_0000_0000_0003, family_id);
        let (two, b, tb) = member(1, 0x0020_0000_0000_0005, family_id);
        (ObservedHousehold {
            summary: HouseholdSummary { version: 1, account_id: 888, family_id: Some(family_id), family_name: "Observed Family".into(), last_played_sim_id: None, sims: vec![one,two], payload_range: 0..0, suffix_range: 0..0, embedded_images: None, warnings: Vec::new() },
            members: vec![a,b], metadata: vec![("0x00000001!0x000000000000004d.trayitem".into(), MetadataSummary {
                header_type: 0, tray_id: Some(77), item_type: None, name: "Gallery title is distinct".into(), declared_family_size: Some(2),
                sims: vec![SimMetadata { sim_id: Some(999), ..Default::default() }], has_household_metadata: true,
            })], household_filename: "0x00000000!0x000000000000004d.householdbinary".into(), raw_documents: Vec::new(),
        }, vec![ta,tb])
    }
    #[test]
    fn full_household_packet_keeps_native_64bit_ids_and_personality_only_duplicates() {
        let (input, traits) = fixture(); let V::Object(family) = packet(&input, &traits).unwrap() else { panic!() };
        assert_eq!(family["familyId"], V::String("9007199254740993".into()));
        assert_eq!(family["familyName"], V::String("Observed Family".into()));
        assert!(!family.contains_key("familyFunds") && !family.contains_key("familyLotId") && !family.contains_key("isNPC"));
        let V::List(members) = &family["familySims"] else { panic!() }; assert_eq!(members.len(), 2);
        let V::Object(first) = &members[0] else { panic!() };
        assert_eq!(first["id"], V::String("9007199254740995".into()));
        assert_eq!(first["householdId"], family["familyId"]);
        assert_eq!(first["age"], V::Number(32.)); assert_eq!(first["species"], V::Number(1.));
        assert_eq!(first["traitIds"], V::List(vec![V::String("9007199254740999".into()),V::String("9007199254740999".into())]));
        assert_eq!(first["bonusTraitId"], V::String("17".into()));
        assert!(!first.contains_key("isPregnant") && !first.contains_key("allOccultTypes"));
    }
    #[test]
    fn unresolved_traits_stale_members_and_ambiguous_tray_associations_are_withheld() {
        let (input, mut traits) = fixture(); traits[1].traits.projection = None; assert!(packet(&input, &traits).is_err());
        let (mut input, traits) = fixture(); input.members[1].base.native.bytes.push(0); assert!(packet(&input, &traits).is_err());
        let (mut input, traits) = fixture(); input.metadata[0].1.tray_id = Some(78); assert!(packet(&input, &traits).is_err());
        let (mut input, traits) = fixture(); input.members[1].sim_id = input.members[0].sim_id; assert!(packet(&input, &traits).is_err());
        let (mut input, traits) = fixture(); input.summary.sims[1].native_sha256 = "00".repeat(32); assert!(packet(&input, &traits).is_err());
    }
    #[test]
    fn imported_group_binding_preserves_independent_stored_parent_ids_and_explicit_zero() {
        let (mut input, traits) = fixture(); input.summary.family_id = Some(777);
        for metadata in &mut input.summary.sims { metadata.household_id = Some(0); }
        let binding = validate_identity(&input).unwrap(); assert_eq!(binding.imported_current_family_id,777); assert_eq!(binding.tray_template_family_id,Some(777)); assert_eq!(binding.policy,"ImportedTrayGroup");
        let V::Object(family) = packet(&input,&traits).unwrap() else { panic!() }; assert_eq!(family["familyId"],V::String("777".into()));
        let V::List(members)=&family["familySims"] else { panic!() }; let V::Object(first)=&members[0] else { panic!() }; assert_eq!(first["householdId"],V::String("0".into()));
        assert_eq!(input.summary.family_id,Some(777));
        input.summary.sims[1].household_id = None;
        let V::Object(family)=packet(&input,&traits).unwrap() else { panic!() }; let V::List(members)=&family["familySims"] else { panic!() }; let V::Object(second)=&members[1] else { panic!() }; assert!(!second.contains_key("householdId"));
    }
    #[test]
    #[ignore = "requires EXTERNAL_CAS_TEST_PROJECT pointing to a disposable private native project"]
    fn actual_household_identity_membership_and_raw_originals_are_consistent() {
        let project = std::env::var_os("EXTERNAL_CAS_TEST_PROJECT").expect("select private project explicitly");
        let project = external_cas_tray::reopen_project(std::path::Path::new(&project)).unwrap();
        let draft = ProjectDraft::from_project(&project).unwrap();
        let input = ObservedHousehold::from_draft(&draft, draft.appearance().unwrap()).unwrap();
        let binding=validate_identity(&input).unwrap();
        assert_eq!(binding.imported_current_family_id,input.summary.family_id.unwrap_or(binding.tray_instance_id));
        assert_eq!(binding.tray_template_family_id,input.summary.family_id);
        assert_eq!(input.raw_documents.len(), draft.documents().len());
        for (raw, original) in input.raw_documents.iter().zip(draft.documents()) {
            assert_eq!(raw.bytes, original.bytes()); assert_eq!(raw.sha256, original.sha256);
        }
    }
}
