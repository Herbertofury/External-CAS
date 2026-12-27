//! Qualified replies for the installed PC CAS household readers. The editor
//! owns its selected native Sim. Membership comes from a complete Tray
//! household or a verified household import from a native save.

use external_cas_source_ui::{
    HostBridge, HostRequest, HostValue,
    actor::{EditorSnapshot, ObservedSimInfo},
    skewer_event::{SkewerRefresh, SkewerScope},
};
use external_cas_tray::{DocumentSummary, HouseholdSummary, ProjectDraft, SimAppearance};
use std::collections::{BTreeMap, BTreeSet};

type Replies = BTreeMap<String, HostValue>;

/// Values observed for one original selector row and an independently verified
/// portrait source. The portrait producer must establish the matching URI,
/// family, form, outfit and image content before supplying this observation.
pub(crate) struct ObservedPortraitRow<'a> {
    pub(crate) sim_id: u64,
    pub(crate) native_sha256: &'a str,
    pub(crate) portrait_appearance_sha256: &'a str,
    pub(crate) first_name: &'a str,
    pub(crate) last_name: &'a str,
    pub(crate) breed_name: &'a str,
    pub(crate) is_new: bool,
    pub(crate) has_broken_relationships: bool,
    pub(crate) relationship_id: i32,
    pub(crate) trope_id: &'a str,
    pub(crate) is_pregnant: bool,
    pub(crate) occult_type: i32,
}

/// Prepare an inbound selector notification. The source movie constructs
/// `SkewerData` from its registered constructor when the actor dispatches it.
/// Other forms need their own observed alternate-row data.
pub(crate) fn base_portrait_refresh(
    editor: &EditorSnapshot,
    draft: &ProjectDraft,
    observed_revision: u64,
    human_occult_type: i32,
    rows: &[ObservedPortraitRow<'_>],
) -> Result<SkewerRefresh, String> {
    let members = draft.appearance().map_err(|e| e.to_string())?;
    let observed_sim = editor.sim.as_ref().ok_or("Original selector has no selected Sim")?;
    let selected = members.iter().find(|member| member.sim_id == observed_sim.sim_id)
        .ok_or("The selected Sim is absent from the original selector roster")?;
    let replies = original_household_replies(editor, draft, selected)?;
    if replies.get("CASGetNumSimsInFamily") != Some(&count_reply(
        u32::try_from(members.len()).map_err(|_| "Original selector roster is too large")?,
    )) {
        return Err("A complete verified household is required for the original selector".into());
    }
    let packet = project_base_portrait_rows(
        editor, selected, &members, observed_revision, human_occult_type, rows,
    )?;
    Ok(SkewerRefresh { revision: observed_revision, packet, scope: SkewerScope::VerifiedHousehold })
}

/// Project the one existing Sim owned by a standalone working document.
/// The host must already have qualified the portrait for the current file
/// contents. The captured record does not establish game household state.
pub(crate) fn standalone_portrait_refresh(
    editor: &EditorSnapshot,
    draft: &ProjectDraft,
    observed_revision: u64,
    human_occult_type: i32,
    portrait_appearance_sha256: &str,
) -> Result<SkewerRefresh, String> {
    use HostValue as V;
    let (sim_id, original_hash) = match (draft.live_source(), draft.snapshot_source()) {
        (Some(source), None) => (source.sim_id.0, &source.native_sha256),
        (None, Some(source)) if !draft.is_changed() => (source.sim_id.0, &source.native_sha256),
        _ => return Err("Standalone selector requires one verified native capture".into()),
    };
    let metadata = draft.standalone_metadata().map_err(|e| e.to_string())?
        .ok_or("Standalone native Sim metadata is missing")?;
    let mut appearances = draft.appearance().map_err(|e| e.to_string())?;
    if appearances.len() != 1 {
        return Err("Standalone selector requires exactly one native record".into());
    }
    let native = appearances.remove(0);
    let sim = editor.sim.as_ref().filter(|_| editor.ready && editor.revision == observed_revision)
        .ok_or("The standalone selector is stale or the editor is unready")?;
    if verified_active_id(sim, &native)? != Some(sim_id)
        || native.sim_index != 0
        || metadata.sim_id != Some(sim_id)
        || &metadata.native_sha256 != original_hash
        || metadata.first_name != sim.first_name || metadata.last_name != sim.last_name
        || native.base.native.sha256 != portrait_appearance_sha256
        || human_occult_type <= 0
        || native.occult_types != Some(human_occult_type as u32)
        || native.current_occult_types != Some(human_occult_type as u32)
        || native.occult_form_available == Some(true) || !native.occult_forms.is_empty()
        || sim.observed_fields.get("occultLayer") != Some(&V::Number(0.0))
    {
        return Err("Standalone selector requires the matching existing base Sim and portrait revision".into());
    }
    let age = native.age.and_then(|age| i32::try_from(age).ok())
        .ok_or("Standalone selector requires the stored native age")?;
    let species = native.extended_species.and_then(|species| i32::try_from(species).ok())
        .filter(|species| *species > 0)
        .ok_or("Standalone selector requires stored extended species")?;
    let occult_type = native.current_occult_types.and_then(|kind| i32::try_from(kind).ok())
        .ok_or("Standalone selector requires the stored active occult type")?;
    let row = host_object([
        ("index", V::Number(0.0)),
        ("simId", V::String(sim_id.to_string())),
        ("firstName", V::String(metadata.first_name)),
        ("lastName", V::String(metadata.last_name)),
        ("age", V::Number(f64::from(age))),
        ("speciesType", V::Number(f64::from(species))),
        ("isNew", V::Bool(false)),
        ("occultType", V::Number(f64::from(occult_type))),
        ("allOccultTypes", V::Number(f64::from(human_occult_type))),
        ("occultLayer", V::Number(0.0)),
        ("selected", V::Bool(true)),
        ("loadIcon", V::Bool(true)),
    ]);
    Ok(SkewerRefresh {
        revision: observed_revision,
        packet: host_object([
            ("sim_data", V::List(vec![row])),
            ("sim_occult_data", V::List(Vec::new())),
            ("selected_sim", V::Number(0.0)),
            ("selected_layer", V::Number(0.0)),
        ]),
        scope: SkewerScope::StandaloneExistingSim,
    })
}

fn project_base_portrait_rows(
    editor: &EditorSnapshot,
    selected: &SimAppearance,
    members: &[SimAppearance],
    observed_revision: u64,
    human_occult_type: i32,
    rows: &[ObservedPortraitRow<'_>],
) -> Result<HostValue, String> {
    use HostValue as V;
    let sim = editor.sim.as_ref().filter(|_| editor.ready)
        .ok_or("The original selector is waiting for the verified Sim")?;
    if editor.revision != observed_revision
        || verified_active_id(sim, selected)? != Some(selected.sim_id)
        || sim.observed_fields.get("occultLayer") != Some(&V::Number(0.0))
        || selected.sim_index >= members.len()
        || rows.len() != members.len()
        || human_occult_type <= 0
    {
        return Err("Original selector revision, active layer or roster is unqualified".into());
    }
    let active = i32::try_from(selected.sim_index).map_err(|_| "Selector index exceeds int32")?;
    let mut seen = BTreeSet::new();
    let mut sim_data = Vec::with_capacity(rows.len());
    for (index, (member, row)) in members.iter().zip(rows).enumerate() {
        let selected_row = index == selected.sim_index;
        if member.sim_index != index || member.sim_id == 0
            || !seen.insert(member.sim_id) || member.sim_id != row.sim_id
            || member.occult_types != Some(human_occult_type as u32)
            || (row.occult_type != 0 && row.occult_type != human_occult_type)
            || member.occult_form_available == Some(true) || !member.occult_forms.is_empty()
            || member.base.native.bytes.is_empty()
            || member.base.native.sha256 != row.native_sha256
            || member.base.native.sha256 != row.portrait_appearance_sha256
            || external_cas_tray::sha256(&member.base.native.bytes) != member.base.native.sha256
            || (selected_row && (row.sim_id != selected.sim_id
                || row.native_sha256 != selected.base.native.sha256
                || row.first_name != sim.first_name || row.last_name != sim.last_name))
        {
            return Err("Original selector row, form or portrait source differs from native identity".into());
        }
        let age = member.age.and_then(|age| i32::try_from(age).ok())
            .ok_or("The original selector requires the observed native age")?;
        let species = member.extended_species.and_then(|species| i32::try_from(species).ok())
            .ok_or("The original selector requires the observed native species")?;
        let index = i32::try_from(index).map_err(|_| "Selector index exceeds int32")?;
        sim_data.push(host_object([
            ("index", V::Number(f64::from(index))),
            ("simId", V::String(row.sim_id.to_string())),
            ("firstName", V::String(row.first_name.into())),
            ("lastName", V::String(row.last_name.into())),
            ("breedName", V::String(row.breed_name.into())),
            ("age", V::Number(f64::from(age))),
            ("speciesType", V::Number(f64::from(species))),
            ("isNew", V::Bool(row.is_new)),
            ("hasBrokenRelationships", V::Bool(row.has_broken_relationships)),
            ("relationshipId", V::Number(f64::from(row.relationship_id))),
            ("tropeId", V::String(row.trope_id.into())),
            ("isPregnant", V::Bool(row.is_pregnant)),
            ("occultType", V::Number(f64::from(row.occult_type))),
            ("allOccultTypes", V::Number(f64::from(human_occult_type))),
            ("occultLayer", V::Number(0.0)),
            ("selected", V::Bool(selected_row)),
            ("loadIcon", V::Bool(true)),
        ]));
    }
    Ok(host_object([
        ("sim_data", V::List(sim_data)),
        ("sim_occult_data", V::List(Vec::new())),
        ("selected_sim", V::Number(f64::from(active))),
        ("selected_layer", V::Number(0.0)),
    ]))
}

fn host_object<const N: usize>(fields: [(&str, HostValue); N]) -> HostValue {
    HostValue::Object(fields.into_iter().map(|(name, value)| (name.into(), value)).collect())
}

/// Build the source selector from the complete working household. It can
/// display the observed names and select a document without a portrait lease.
pub(crate) fn working_household_refresh(
    editor: &EditorSnapshot,
    draft: &ProjectDraft,
    save_roster: Option<&ProjectDraft>,
) -> Result<SkewerRefresh, String> {
    use HostValue as V;
    let sim = editor.sim.as_ref().filter(|_| editor.ready).ok_or("The active editor Sim is unobserved")?;
    let roster = save_roster.unwrap_or(draft);
    let members = roster.appearance().map_err(|err| err.to_string())?;
    let current = members.iter().find(|row| row.sim_id == sim.sim_id).ok_or("The household does not own the active Sim")?;
    let size = u32::try_from(members.len()).map_err(|_| "The household has too many selector rows")?;
    let working;
    let active = if let Some(save_roster) = save_roster {
        working = draft.appearance().map_err(|err| err.to_string())?.into_iter()
            .find(|member| member.sim_id == sim.sim_id).ok_or("The native Save tab does not own the active Sim")?;
        if working_save_count(save_roster, draft, &working)?.0 != size
            || verified_active_id(sim, &working)? != Some(current.sim_id)
        {
            return Err("The active Save tab does not match the verified household roster".into());
        }
        &working
    } else {
        let replies = original_household_replies(editor, draft, current)?;
        if replies.get("CASGetNumSimsInFamily") != Some(&count_reply(size)) {
            return Err("The current working document does not prove a complete multi-member household".into());
        }
        current
    };
    if size < 2 {
        return Err("The current working document does not prove a complete multi-member household".into());
    }
    let mut rows = Vec::with_capacity(members.len());
    let mut ids = BTreeSet::new();
    for (index, row) in members.iter().enumerate() {
        let selected = row.sim_id == current.sim_id;
        let (member, source) = if selected { (active, draft) } else { (row, roster) };
        if index != row.sim_index || member.sim_id == 0 || !ids.insert(member.sim_id)
            || member.extended_species != Some(1) || member.occult_types != Some(1)
            || member.current_occult_types.is_some_and(|kind| kind != 1)
            || !member.occult_forms.is_empty() || member.occult_form_available == Some(true)
            || external_cas_tray::sha256(&member.base.native.bytes) != member.base.native.sha256
            || verified_base_slot(source, member).is_err()
        {
            return Err("The working roster requires exact Human base records with verified outfit slots".into());
        }
        let first = stored_name(member, 5)?;
        let last = stored_name(member, 6)?;
        if selected && (first != sim.first_name || last != sim.last_name) {
            return Err("The selected roster member name differs from verified SimInfo".into());
        }
        let age = member.age.and_then(|age| i32::try_from(age).ok()).ok_or("Native roster age is unobserved")?;
        let index = i32::try_from(index).map_err(|_| "Native roster index exceeds int32")?;
        rows.push(host_object([
            ("index", V::Number(f64::from(index))),
            ("simId", V::String(member.sim_id.to_string())),
            ("firstName", V::String(first.into())),
            ("lastName", V::String(last.into())),
            ("age", V::Number(f64::from(age))),
            ("speciesType", V::Number(1.0)),
            ("isNew", V::Bool(false)),
            ("occultType", V::Number(1.0)),
            ("allOccultTypes", V::Number(1.0)),
            ("occultLayer", V::Number(0.0)),
            ("selected", V::Bool(selected)),
            ("loadIcon", V::Bool(false)),
        ]));
    }
    Ok(SkewerRefresh {
        revision: editor.revision,
        packet: host_object([
            ("sim_data", V::List(rows)),
            ("sim_occult_data", V::List(Vec::new())),
            ("selected_sim", V::Number(f64::from(i32::try_from(current.sim_index).map_err(|_| "Selector index exceeds int32")?))),
            ("selected_layer", V::Number(0.0)),
        ]),
        scope: SkewerScope::WorkingHousehold,
    })
}

/// The full saved roster is read-only. Each Hub tab retains its own editable
/// Sim draft, so applying the roster cannot replace that tab's changed bytes.
pub(crate) fn working_save_count(
    roster: &ProjectDraft, draft: &ProjectDraft, member: &SimAppearance,
) -> Result<(u32, HostValue), String> {
    let roster_source = roster.save_source().ok_or("The household roster has no native Save source")?;
    let source = draft.save_source().ok_or("The working Sim has no native Save source")?;
    let metadata = saved_member_metadata(draft, member)?;
    if source.path != roster_source.path || source.revision != roster_source.revision
        || source.household_id.is_some() || source.sim_ids.len() != 1
        || roster_source.household_id.is_none()
        || metadata.household_id != roster_source.household_id.map(|id| id.0)
    {
        return Err("The working Sim and saved household disagree on source identity".into());
    }
    let rows = roster.appearance().map_err(|err| err.to_string())?;
    let row = rows.iter().find(|row| row.sim_id == member.sim_id).ok_or("The saved household has no matching Sim")?;
    let count = roster.verified_save_household_count(row.sim_index, row.sim_id, &row.base.native.bytes)
        .filter(|count| *count as usize == rows.len())
        .ok_or("The native Save roster is incomplete")?;
    Ok((count, count_reply(count)))
}

fn stored_name(member: &SimAppearance, number: u32) -> Result<&str, String> {
    let native = &member.base.native;
    let mut fields = native.fields.iter().filter(|field| field.number == number);
    let field = fields.next().ok_or("A native roster name is absent")?;
    if field.wire != 2 || fields.next().is_some() {
        return Err("A native roster name is ambiguous".into());
    }
    Ok(std::str::from_utf8(native.bytes.get(field.payload_range.clone())
        .ok_or("A native roster name lies outside the record")?).map_err(|_| "A native roster name is not UTF-8")?)
}

/// The Save parser already read and pinned this member's SimData. Reuse its
/// exact current bytes and ordered selection without reopening the save.
pub(crate) fn saved_member_metadata(draft: &ProjectDraft, member: &SimAppearance) -> Result<external_cas_tray::SimMetadata, String> {
    let source = draft.save_source().ok_or("The working draft was not read from a native save")?;
    let native = &member.base.native;
    if member.sim_id == 0 || source.sim_ids.get(member.sim_index).map(|id| id.0) != Some(member.sim_id)
        || external_cas_tray::sha256(&native.bytes) != native.sha256
    {
        return Err("The native Save member does not match the verified selection".into());
    }
    let mut ids = native.fields.iter().filter(|field| field.number == 4);
    let household_id = match ids.next() {
        Some(field) if field.wire == 1 && ids.next().is_none() => {
            let bytes = native.bytes.get(field.payload_range.clone())
                .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok()).ok_or("Save member household ID has invalid wire extent")?;
            Some(u64::from_le_bytes(bytes))
        }
        Some(_) => return Err("Save member household ID is ambiguous".into()),
        None => None,
    };
    if source.household_id.is_some_and(|id| Some(id.0) != household_id) {
        return Err("The Save member belongs to a different household".into());
    }
    Ok(external_cas_tray::SimMetadata {
        sim_id: Some(member.sim_id),
        household_id,
        first_name: stored_name(member, 5)?.into(),
        last_name: stored_name(member, 6)?.into(),
        gender: member.gender.map(u64::from),
        age: member.age.map(u64::from),
        skin_tone: member.base.skin_tone,
        native_sha256: native.sha256.clone(),
    })
}

/// Rebind view selection only. Numeric source row indices never select an
/// arbitrary outfit, form, or document.
pub(crate) fn working_member_slot(draft: &ProjectDraft, sim_id: u64) -> Result<usize, String> {
    let members = draft.appearance().map_err(|err| err.to_string())?;
    let mut matched = members.iter().filter(|member| member.sim_id == sim_id && sim_id != 0);
    let member = matched.next().ok_or("The requested Sim is not a member of the working household")?;
    if matched.next().is_some() {
        return Err("The requested working household Sim is ambiguous".into());
    }
    let count = u32::try_from(members.len()).map_err(|_| "The working roster exceeds its slot budget")?;
    let mut tray_households = draft.documents().iter().filter_map(|document| match &document.summary {
        DocumentSummary::Household(summary) => Some(summary),
        _ => None,
    });
    let verified = if let Some(family) = tray_households.next() {
        tray_households.next().is_none() && family_count(family, member).ok() == Some(count_reply(count))
    } else {
        draft.verified_save_household_count(member.sim_index, sim_id, &member.base.native.bytes) == Some(count)
    };
    if count < 2 || !verified {
        return Err("The current working draft no longer proves the selected household".into());
    }
    verified_base_slot(draft, member)
}

fn verified_base_slot(draft: &ProjectDraft, member: &SimAppearance) -> Result<usize, String> {
    let mut slots = draft.slot_view().enumerate().filter(|(_, slot)| {
        slot.sim_id == member.sim_id && slot.sim_index == member.sim_index && slot.occult_form_index.is_none()
            && slot.native_sim_sha256 == member.base.native.sha256
    });
    let first = slots.next().ok_or("The requested Sim has no verified base outfit slot")?;
    if let Some(outfit) = member.base.current_outfit_match {
        if first.1.outfit_index == outfit {
            return Ok(first.0);
        }
        if let Some((slot, _)) = slots.find(|(_, row)| row.outfit_index == outfit) {
            return Ok(slot);
        }
    }
    Ok(first.0)
}

/// Bind reads to the same ready editor context that qualifies CASGetSimInfo.
/// The Snapshot revision and the native draft identity are checked by the
/// publisher before it calls this function. No provider has yet supplied the
/// native capacity or the complete original HouseholdData object.
pub(crate) fn original_household_replies(
    editor: &EditorSnapshot,
    draft: &ProjectDraft,
    native: &SimAppearance,
) -> Result<Replies, String> {
    let Some(sim) = editor.sim.as_ref().filter(|_| editor.ready) else {
        return Ok(BTreeMap::new());
    };
    let mut replies = active_sim_reply(sim, native)?;
    if replies.is_empty() {
        return Ok(replies);
    }
    if native.sim_index == 0 && match (draft.live_source(), draft.snapshot_source()) {
        (Some(source), None) => source.sim_id.0 == native.sim_id,
        (None, Some(source)) => source.sim_id.0 == native.sim_id && !draft.is_changed(),
        _ => false,
    } {
        replies.insert(
            external_cas_source_ui::actor::STANDALONE_DOCUMENT_KEY.into(),
            HostValue::String(native.sim_id.to_string()),
        );
        return Ok(replies);
    }
    let mut households = draft
        .documents()
        .iter()
        .filter_map(|doc| match &doc.summary {
            DocumentSummary::Household(family) => Some(family),
            _ => None,
        });
    if let Some(family) = households.next() {
        if households.next().is_some() {
            return Err(
                "Multiple native household documents make the CAS family count ambiguous".into(),
            );
        }
        replies.insert(
            "CASGetNumSimsInFamily".into(),
            family_count(family, native)?,
        );
    } else if let Some(count) = draft.verified_save_household_count(
        native.sim_index, native.sim_id, &native.base.native.bytes,
    ) {
        replies.insert("CASGetNumSimsInFamily".into(), count_reply(count));
    }
    Ok(replies)
}

fn active_sim_reply(sim: &ObservedSimInfo, native: &SimAppearance) -> Result<Replies, String> {
    // GameplayStateData.ActiveSimId expects a String; decimal preserves all
    // identifier bits through AVM2.
    Ok(verified_active_id(sim, native)?
        .map(|id| BTreeMap::from([("GetActiveSim".into(), HostValue::String(id.to_string()))]))
        .unwrap_or_default())
}

fn verified_active_id(
    sim: &ObservedSimInfo,
    native: &SimAppearance,
) -> Result<Option<u64>, String> {
    if sim.sim_id == 0 || sim.sim_id != native.sim_id {
        return Err("The original active Sim does not match the verified native selection".into());
    }
    let (Some(age), Some(gender), Some(species)) = (sim.age, sim.gender, sim.species_type) else {
        return Ok(None);
    };
    if (Some(age), Some(gender), Some(species))
        != (native.age, native.gender, native.extended_species)
        || native.base.native.bytes.is_empty()
        || external_cas_tray::sha256(&native.base.native.bytes) != native.base.native.sha256
    {
        return Err("The original active Sim context conflicts with the native record".into());
    }
    Ok(Some(sim.sim_id))
}

/// A selected row and layer observed in the original selector's data feed
/// after it consumed the matching CASRefreshSimIcons update.
pub(crate) struct MirroredSimSelectorRow<'a> {
    pub revision: u64,
    pub row_index: i32,
    pub selected_layer: i32,
    pub sim_id: u64,
    pub native_sha256: &'a str,
}

/// Acknowledge only a request for the already mirrored active row. The index
/// belongs to CASSimSelectorMain's data feed. The movie requests an occult
/// form separately. This function never changes either selection.
pub(crate) fn acknowledge_active_cas_select_sim(
    request: &HostRequest,
    editor: &EditorSnapshot,
    native: &SimAppearance,
    mirrored: Option<&MirroredSimSelectorRow<'_>>,
) -> Result<bool, String> {
    let [
        HostValue::String(service),
        HostValue::Number(index),
        HostValue::Bool(false),
    ] = request.args.as_slice()
    else {
        return Err("CasSelectSim requires an exact signed row number and a false flag".into());
    };
    if request.bridge != HostBridge::CallGameService
        || request.name != "CasSelectSim"
        || service != "CasSelectSim"
        || !index.is_finite()
        || index.fract() != 0.0
        || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(index)
    {
        return Err("CasSelectSim request does not match the installed synchronous ABI".into());
    }

    let (Some(sim), Some(row)) = (editor.sim.as_ref(), mirrored) else {
        return Ok(false);
    };
    if !editor.ready
        || *index < 0.0
        || row.revision != editor.revision
        || row.row_index != *index as i32
        || row.selected_layer < 0
        || sim.observed_fields.get("occultLayer")
            != Some(&HostValue::Number(f64::from(row.selected_layer)))
        || row.native_sha256 != native.base.native.sha256
    {
        return Ok(false);
    }
    Ok(verified_active_id(sim, native)? == Some(row.sim_id))
}

fn family_count(family: &HouseholdSummary, native: &SimAppearance) -> Result<HostValue, String> {
    let mut ids = BTreeSet::new();
    let mut selected = false;
    for sim in &family.sims {
        let id = sim
            .sim_id
            .filter(|id| *id != 0)
            .ok_or("The native household includes a member without an observed Sim ID")?;
        if !ids.insert(id) {
            return Err("The native household includes a duplicate Sim ID".into());
        }
        if id == native.sim_id {
            if sim.native_sha256 != native.base.native.sha256 {
                return Err(
                    "The observed household owns another revision of the selected Sim".into(),
                );
            }
            selected = true;
        }
    }
    if !selected {
        return Err("The current native Sim is absent from the observed household".into());
    }
    let count = u32::try_from(ids.len())
        .map_err(|_| "Observed household count exceeds the uint32 range")?;
    // Both the relationship button and the Gallery CAS detail consumer read
    // numSims on an Object. Neither consumer requests a household capacity.
    Ok(count_reply(count))
}

fn count_reply(count: u32) -> HostValue {
    HostValue::Object(BTreeMap::from([(
        "numSims".into(),
        HostValue::Number(f64::from(count)),
    )]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::SimMetadata;

    const ID: u64 = 0x0020_0000_0000_0007;

    fn fixture() -> (ObservedSimInfo, SimAppearance) {
        let mut raw = vec![9];
        raw.extend_from_slice(&ID.to_le_bytes());
        let digest = external_cas_tray::sha256(&raw);
        let native = serde_json::from_value(serde_json::json!({
            "sim_index": 0, "sim_id": ID, "age": 32, "gender": 4096, "extended_species": 1,
            "base": {"outfits": [], "native": {"bytes": raw, "sha256": digest, "fields": []}},
            "occult_forms": []
        }))
        .unwrap();
        let visible = ObservedSimInfo {
            sim_id: ID,
            first_name: "Observed".into(),
            last_name: "Sim".into(),
            age: Some(32),
            gender: Some(4096),
            species_type: Some(1),
            observed_fields: BTreeMap::new(),
        };
        (visible, native)
    }

    fn select_request(selector: HostValue, flag: bool) -> HostRequest {
        HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: "CasSelectSim".into(),
            args: vec![
                HostValue::String("CasSelectSim".into()),
                selector,
                HostValue::Bool(flag),
            ],
        }
    }

    #[test]
    #[ignore = "requires the reviewed retained native Live capture"]
    fn retained_live_capture_projects_only_its_existing_sim() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use external_cas_tray::live_draft::LiveDraftSource;
        let path = std::env::var_os("EXTERNAL_CAS_RETAINED_LIVE_CAPTURE")
            .expect("select the reviewed native capture");
        let document: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let result = &document["result"];
        assert_eq!(result["native_message_type"], "EA.Sims4.Persistence.SimData");
        assert_eq!(result["native_serializer_called"], true);
        let source: LiveDraftSource = serde_json::from_value(serde_json::json!({
            "sim_id": result["sim_id"],
            "save_guid": result["save_guid"],
            "history_lane": result["history_lane"],
            "history_node": result["history_node"],
            "native_sha256": result["native_sha256"],
        })).unwrap();
        let raw = STANDARD.decode(result["native_base64"].as_str().unwrap()).unwrap();
        let draft = ProjectDraft::from_live(source, raw).unwrap();
        let native = draft.appearance().unwrap().remove(0);
        let metadata = draft.live_sim_metadata().unwrap().unwrap();
        let mut editor = EditorSnapshot {
            revision: 11,
            ready: true,
            sim: Some(ObservedSimInfo {
                sim_id: native.sim_id,
                first_name: metadata.first_name,
                last_name: metadata.last_name,
                age: native.age,
                gender: native.gender,
                species_type: native.extended_species,
                observed_fields: [("occultLayer".into(), HostValue::Number(0.0))].into(),
            }),
            ..Default::default()
        };
        let exact = &native.base.native.sha256;
        let refresh = standalone_portrait_refresh(&editor, &draft, 11, 1, exact).unwrap();
        assert!(refresh.scope == SkewerScope::StandaloneExistingSim);
        let HostValue::Object(packet) = refresh.packet else { panic!("expected selector packet") };
        let HostValue::List(rows) = &packet["sim_data"] else { panic!("expected roster list") };
        let [HostValue::Object(row)] = rows.as_slice() else { panic!("expected one standalone row") };
        assert_eq!(row["simId"], HostValue::String(native.sim_id.to_string()));
        assert_eq!(row["speciesType"], HostValue::Number(1.0));
        assert_eq!(row["isNew"], HostValue::Bool(false));
        for field in ["breedName", "hasBrokenRelationships", "relationshipId", "tropeId", "isPregnant"] {
            assert!(!row.contains_key(field));
        }
        assert_eq!(
            original_household_replies(&editor, &draft, &native).unwrap().keys().collect::<Vec<_>>(),
            vec![external_cas_source_ui::actor::STANDALONE_DOCUMENT_KEY, "GetActiveSim"],
        );
        assert!(standalone_portrait_refresh(&editor, &draft, 10, 1, exact).is_err());
        assert!(standalone_portrait_refresh(&editor, &draft, 11, 1, "stale portrait").is_err());

        let (slot, replacement) = draft.slot_view().find_map(|slot| {
            draft.slot_view().find(|other| other.body_type == slot.body_type && other.part_id != slot.part_id)
                .map(|other| (slot.clone(), other.part_id))
        }).expect("retained Sim has interchangeable slots of the same native body type");
        let mut edited = draft.clone();
        edited.apply_slot(edited.revision(), &slot, replacement, slot.body_type).unwrap();
        let edited_native = edited.appearance().unwrap().remove(0);
        assert_eq!(edited.live_source().unwrap().native_sha256, *exact);
        assert_ne!(edited_native.base.native.sha256, *exact);
        editor.revision = 12;
        assert!(standalone_portrait_refresh(&editor, &edited, 12, 1, exact).is_err());
        assert!(standalone_portrait_refresh(&editor, &edited, 12, 1, &edited_native.base.native.sha256).is_ok());
        editor.sim.as_mut().unwrap().species_type = None;
        assert!(standalone_portrait_refresh(&editor, &edited, 12, 1, &edited_native.base.native.sha256).is_err());
    }

    #[test]
    fn original_portrait_packet_requires_current_complete_base_roster() {
        use HostValue as V;

        let (mut sim, mut native) = fixture();
        native.occult_types = Some(1);
        sim.observed_fields.insert("occultLayer".into(), V::Number(0.0));
        let editor = EditorSnapshot {
            revision: 9,
            ready: true,
            sim: Some(sim),
            ..Default::default()
        };
        let hash = native.base.native.sha256.as_str();
        let mut row = ObservedPortraitRow {
            sim_id: ID,
            native_sha256: hash,
            portrait_appearance_sha256: hash,
            first_name: "Observed",
            last_name: "Sim",
            breed_name: "",
            is_new: false,
            has_broken_relationships: true,
            relationship_id: -1,
            trope_id: "0",
            is_pregnant: true,
            occult_type: 0,
        };
        let project = |rev, occult_type, rows: &[ObservedPortraitRow<'_>]| {
            project_base_portrait_rows(&editor, &native, std::slice::from_ref(&native), rev, occult_type, rows)
        };
        let V::Object(packet) = project(9, 1, std::slice::from_ref(&row)).unwrap() else {
            panic!("expected constructor object");
        };
        assert_eq!(packet["selected_sim"], V::Number(0.0));
        assert_eq!(packet["selected_layer"], V::Number(0.0));
        assert_eq!(packet["sim_occult_data"], V::List(Vec::new()));
        let V::List(data) = &packet["sim_data"] else { panic!("expected roster array") };
        let V::Object(item) = &data[0] else { panic!("expected selector row") };
        assert_eq!(item["simId"], V::String(ID.to_string()));
        assert_eq!(item["loadIcon"], V::Bool(true));
        assert_eq!(item["isPregnant"], V::Bool(true));
        assert_eq!(item["hasBrokenRelationships"], V::Bool(true));
        assert_eq!(item["relationshipId"], V::Number(-1.0));
        assert_eq!(item["occultType"], V::Number(0.0));
        assert_eq!(item["allOccultTypes"], V::Number(1.0));
        assert!(!item.contains_key("isBaby")); // The native class derives it from age.
        assert!(project(8, 1, std::slice::from_ref(&row)).is_err());
        assert!(project(9, 2, std::slice::from_ref(&row)).is_err());
        assert!(project(9, 1, &[]).is_err());
        row.portrait_appearance_sha256 = "stale";
        assert!(project(9, 1, &[row]).is_err());
    }

    #[test]
    fn cas_select_only_acknowledges_the_confirmed_active_row() {
        let (mut sim, native) = fixture();
        sim.observed_fields
            .insert("occultLayer".into(), HostValue::Number(1.0));
        let mut editor = EditorSnapshot {
            revision: 7,
            ready: true,
            sim: Some(sim),
            ..Default::default()
        };
        let mut mirror = MirroredSimSelectorRow {
            revision: 7,
            row_index: 3,
            selected_layer: 1,
            sim_id: ID,
            native_sha256: &native.base.native.sha256,
        };
        let select = |index| select_request(HostValue::Number(index), false);
        assert!(
            acknowledge_active_cas_select_sim(&select(3.0), &editor, &native, Some(&mirror))
                .unwrap()
        );
        // The active draft member ordinal and the active occult layer are
        // separate from the original selector's row position.
        for index in [-1.0, native.sim_index as f64, 1.0, 4.0] {
            assert!(
                !acknowledge_active_cas_select_sim(&select(index), &editor, &native, Some(&mirror))
                    .unwrap()
            );
        }
        assert!(!acknowledge_active_cas_select_sim(&select(3.0), &editor, &native, None).unwrap());
        mirror.sim_id = ID + 1;
        assert!(
            !acknowledge_active_cas_select_sim(&select(3.0), &editor, &native, Some(&mirror))
                .unwrap()
        );
        mirror.sim_id = ID;
        mirror.selected_layer = 0;
        assert!(
            !acknowledge_active_cas_select_sim(&select(3.0), &editor, &native, Some(&mirror))
                .unwrap()
        );
        mirror.selected_layer = 1;
        editor.revision += 1;
        assert!(
            !acknowledge_active_cas_select_sim(&select(3.0), &editor, &native, Some(&mirror))
                .unwrap()
        );
    }

    #[test]
    fn cas_select_requires_the_original_signed_synchronous_arguments() {
        let (_, native) = fixture();
        let editor = EditorSnapshot::default();
        for argument in [
            HostValue::String("0".into()),
            HostValue::Number(0.5),
            HostValue::Number(f64::NAN),
            HostValue::Number(f64::from(i32::MAX) + 1.0),
        ] {
            assert!(
                acknowledge_active_cas_select_sim(
                    &select_request(argument, false),
                    &editor,
                    &native,
                    None
                )
                .is_err()
            );
        }
        assert!(
            acknowledge_active_cas_select_sim(
                &select_request(HostValue::Number(0.0), true),
                &editor,
                &native,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn active_identity_requires_full_native_context_and_preserves_all_bits() {
        let (mut sim, mut native) = fixture();
        let result = active_sim_reply(&sim, &native).unwrap();
        assert_eq!(
            result,
            BTreeMap::from([("GetActiveSim".into(), HostValue::String(ID.to_string()))])
        );
        sim.species_type = None;
        assert!(active_sim_reply(&sim, &native).unwrap().is_empty());
        sim.species_type = Some(1);
        native.base.native.bytes.push(0);
        assert!(active_sim_reply(&sim, &native).is_err());
    }

    #[test]
    fn count_uses_exact_native_membership_without_supplied_capacity() {
        let (_, native) = fixture();
        let selected = SimMetadata {
            sim_id: Some(ID),
            native_sha256: native.base.native.sha256.clone(),
            ..Default::default()
        };
        let other = SimMetadata {
            sim_id: Some(ID + 2),
            ..Default::default()
        };
        let mut summary = HouseholdSummary {
            version: 1,
            account_id: 0,
            family_id: Some(23),
            family_name: String::new(),
            last_played_sim_id: None,
            sims: vec![selected.clone(), other],
            payload_range: 0..0,
            suffix_range: 0..0,
            embedded_images: None,
            warnings: vec![],
        };
        let expected =
            HostValue::Object(BTreeMap::from([("numSims".into(), HostValue::Number(2.0))]));
        assert_eq!(family_count(&summary, &native).unwrap(), expected);
        summary.family_id = None;
        assert_eq!(family_count(&summary, &native).unwrap(), expected);
        summary.sims.push(selected);
        assert!(family_count(&summary, &native).is_err());
        summary.sims.pop();
        summary.sims[0].native_sha256.clear();
        assert!(family_count(&summary, &native).is_err());
    }

    #[test]
    #[ignore = "requires a reviewed local save with an ordinary complete household"]
    fn retained_save_working_roster_selects_a_second_native_owner_without_replacing_the_draft() {
        use external_cas_tray::saves::{SaveDocument, SaveSelection};
        let path = std::env::var_os("EXTERNAL_CAS_HOUSEHOLD_SAVE").expect("select reviewed native save");
        let save = SaveDocument::open(path).unwrap();
        let snapshot = |draft: &ProjectDraft, member: &SimAppearance, revision| {
            let metadata = saved_member_metadata(draft, member).unwrap();
            let stored = save.summary().sims.iter().find(|row| row.id.0 == member.sim_id).unwrap();
            assert_eq!((&metadata.first_name, &metadata.last_name), (&stored.first_name, &stored.last_name));
            EditorSnapshot {
                revision,
                ready: true,
                sim: Some(ObservedSimInfo {
                    sim_id: member.sim_id,
                    first_name: metadata.first_name,
                    last_name: metadata.last_name,
                    age: member.age, gender: member.gender, species_type: member.extended_species,
                    observed_fields: [("occultLayer".into(), HostValue::Number(0.0))].into(),
                }),
                ..Default::default()
            }
        };
        let (draft, first, second, initial) = save.summary().households.iter().filter(|row| row.sim_ids.len() >= 2)
            .find_map(|household| {
                let draft = save.import_draft(SaveSelection::Household(household.id)).ok()?;
                let mut members = draft.appearance().ok()?.into_iter();
                let first = members.next()?;
                let second = members.next()?;
                let initial = working_household_refresh(&snapshot(&draft, &first, 7), &draft, None).ok()?;
                Some((draft, first, second, initial))
            }).expect("retained save contains a complete ordinary household");
        let before = draft.native_sims().unwrap();
        let revision = draft.revision();
        assert!(initial.scope == SkewerScope::WorkingHousehold);
        let slot = working_member_slot(&draft, second.sim_id).unwrap();
        let selected = draft.slot_at(slot).unwrap();
        assert_ne!(selected.sim_id, first.sim_id);
        assert_eq!(selected.sim_id, second.sim_id);
        assert_eq!(selected.native_sim_sha256, second.base.native.sha256);
        let confirm = working_household_refresh(&snapshot(&draft, &second, 8), &draft, None).unwrap();
        let HostValue::Object(packet) = confirm.packet else { panic!("expected source packet") };
        assert_eq!(packet["selected_sim"], HostValue::Number(second.sim_index as f64));
        let HostValue::List(rows) = &packet["sim_data"] else { panic!("expected source roster") };
        let HostValue::Object(selected) = &rows[second.sim_index] else { panic!("expected source row") };
        assert_eq!(selected["simId"], HostValue::String(second.sim_id.to_string()));
        assert_eq!(selected["loadIcon"], HostValue::Bool(false));
        assert_eq!(draft.revision(), revision);
        assert_eq!(draft.native_sims().unwrap(), before);

        // Stage a real local part change on the first member and confirm that
        // choosing the second member does not roll back or copy that edit.
        let (slot, replacement) = draft.slot_view().filter(|slot| slot.sim_id == first.sim_id)
            .find_map(|slot| draft.slot_view()
                .find(|other| other.body_type == slot.body_type && other.part_id != slot.part_id)
                .map(|other| (slot.clone(), other.part_id)))
            .expect("the retained household has another observed part of the same body type");
        let mut edited = draft.clone();
        edited.apply_slot(revision, &slot, replacement, slot.body_type).unwrap();
        let edited_revision = edited.revision();
        let edited_before = edited.native_sims().unwrap();
        assert_ne!(edited_before[first.sim_index], before[first.sim_index]);
        assert_eq!(edited_before[second.sim_index], before[second.sim_index]);
        let peer_slot = working_member_slot(&edited, second.sim_id).unwrap();
        assert_eq!(edited.slot_at(peer_slot).unwrap().sim_id, second.sim_id);
        assert!(working_household_refresh(&snapshot(&edited, &second, 9), &edited, None).is_ok());
        assert_eq!(edited.revision(), edited_revision);
        assert_eq!(edited.native_sims().unwrap(), edited_before);

        // The Hub keeps separate editable Save tabs. Neither selecting the
        // peer nor constructing its source selector uses a mutable roster.
        use external_cas_tray::saves::SaveId;
        let mut independent = save.import_draft(SaveSelection::Sim(SaveId(first.sim_id))).unwrap();
        let single_slot = independent.slot_view().find(|single| *single == &slot).unwrap().clone();
        independent.apply_slot(0, &single_slot, replacement, single_slot.body_type).unwrap();
        let old_tab = independent.appearance().unwrap().remove(0);
        let old_bytes = independent.native_sims().unwrap();
        let old_roster = working_household_refresh(&snapshot(&independent, &old_tab, 10), &independent, Some(&draft)).unwrap();
        assert!(old_roster.scope == SkewerScope::WorkingHousehold);
        let peer_tab = save.import_draft(SaveSelection::Sim(SaveId(second.sim_id))).unwrap();
        let new_tab = peer_tab.appearance().unwrap().remove(0);
        assert_eq!(new_tab.sim_index, 0);
        let new_roster = working_household_refresh(&snapshot(&peer_tab, &new_tab, 11), &peer_tab, Some(&draft)).unwrap();
        let HostValue::Object(packet) = new_roster.packet else { panic!("expected source packet") };
        assert_eq!(packet["selected_sim"], HostValue::Number(second.sim_index as f64));
        assert_eq!(peer_tab.native_sims().unwrap(), vec![before[second.sim_index]]);
        assert_eq!(independent.native_sims().unwrap(), old_bytes);
        assert_eq!(draft.native_sims().unwrap(), before);
    }

    #[test]
    #[ignore = "requires a reviewed local save copy with a complete household"]
    fn retained_save_reply_requires_an_exact_complete_household_import() {
        use external_cas_tray::saves::{SaveDocument, SaveSelection};

        let path = std::env::var_os("EXTERNAL_CAS_HOUSEHOLD_SAVE")
            .expect("select a reviewed local save copy");
        let save = SaveDocument::open(path).unwrap();
        let (household, draft, peer) = save.summary().households.iter().find_map(|household| {
            let draft = save.import_draft(SaveSelection::Household(household.id)).ok()?;
            let mut rows = draft.appearance().ok()?.into_iter();
            let native = rows.next()?;
            let eligible = |sim: &SimAppearance| {
                sim.age.is_some() && sim.gender.is_some() && sim.extended_species.is_some()
                    && draft.verified_save_household_count(sim.sim_index, sim.sim_id, &sim.base.native.bytes).is_some()
            };
            if !eligible(&native) { return None; }
            let peer = rows.find(eligible)?;
            Some((household, draft, peer))
        }).expect("reviewed save must contain a complete native household with at least two members");
        let native = draft.appearance().unwrap().remove(0);
        let editor = EditorSnapshot {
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
            ..Default::default()
        };
        let replies = original_household_replies(&editor, &draft, &native).unwrap();
        let count = u32::try_from(household.sim_ids.len()).unwrap();
        assert_eq!(replies.get("CASGetNumSimsInFamily"), Some(&count_reply(count)));
        assert_eq!(replies.len(), 2);
        assert!(draft.verified_save_household_count(1, native.sim_id, &native.base.native.bytes).is_none());
        assert!(draft.verified_save_household_count(0, native.sim_id, &[]).is_none());
        let mut peer_editor = editor.clone();
        let peer_sim = peer_editor.sim.as_mut().unwrap();
        peer_sim.sim_id = peer.sim_id;
        peer_sim.age = peer.age;
        peer_sim.gender = peer.gender;
        peer_sim.species_type = peer.extended_species;
        let peer_replies = original_household_replies(&peer_editor, &draft, &peer).unwrap();
        assert_eq!(peer_replies.get("CASGetNumSimsInFamily"), Some(&count_reply(count)));
        assert_eq!(peer_replies.get("GetActiveSim"), Some(&HostValue::String(peer.sim_id.to_string())));
        assert!(original_household_replies(&editor, &draft, &peer).is_err());

        let partial = save.import_draft(SaveSelection::Sim(household.sim_ids[0])).unwrap();
        let partial_sim = partial.appearance().unwrap().remove(0);
        let exact = draft.save_source().unwrap().clone();
        let mut claimed_household = partial.save_source().unwrap().clone();
        claimed_household.household_id = exact.household_id;
        let retained_record = partial_sim.base.native.bytes.clone();
        let recovered = ProjectDraft::recover_save_revision(
            claimed_household, vec![retained_record.clone()], vec![retained_record], 0,
        ).unwrap();
        for candidate in [&partial, &recovered] {
            let replies = original_household_replies(&editor, candidate, &partial_sim).unwrap();
            assert_eq!(replies.len(), 1);
            assert!(replies.contains_key("GetActiveSim"));
        }
        let records = draft.native_sims().unwrap().into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>();
        let recovered = ProjectDraft::recover_save_revision(exact, records.clone(), records, 0).unwrap();
        assert_eq!(original_household_replies(&editor, &recovered, &native).unwrap().len(), 1);
    }
}
