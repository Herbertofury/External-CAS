//! Qualified current-Sim read packets and original Trait static DTOs. Source
//! localization keys and resource identities are preserved without authored text.
use crate::{household_ui::HouseholdSnapshot, library::SourcePin, trait_metadata::{TraitResource, TraitSnapshot}};
use external_cas_assets::ResourceKey;
use external_cas_character::CharacterPlan;
use external_cas_room::{DataDocument, DataValue as D};
use external_cas_source_ui::HostValue as V;
use serde::Serialize;
use std::{collections::{BTreeMap, BTreeSet}, sync::atomic::{AtomicBool, Ordering}};

#[derive(Clone, Serialize)]
pub struct UiSourceResource {
    pub pin: SourcePin,
    pub original_bytes: Vec<u8>,
    pub document: DataDocument,
}

#[derive(Clone, Serialize)]
pub struct SimInfoSnapshot {
    pub sim_id: u64,
    pub native_sha256: String,
    #[serde(skip)]
    pub additional_fields: BTreeMap<String, V>,
    pub additional_fields_json: serde_json::Value,
    #[serde(skip)]
    pub trait_records: BTreeMap<String, V>,
    pub trait_records_json: serde_json::Value,
    pub source_pins: Vec<SourcePin>,
    pub supporting_resources: Vec<UiSourceResource>,
    pub selected_skin_swatch: Option<crate::selected_swatch_ui::SelectedSkinSwatch>,
    pub(crate) head_hair_source: Option<crate::original_appearance::HeadHairSource>,
    pub issues: Vec<String>,
    pub unqualified_fields: Vec<String>,
}
pub(crate) fn json(value: &V) -> serde_json::Value {
    match value {
        V::Undefined => serde_json::json!({"unqualified":"undefined"}),
        V::Null => serde_json::Value::Null,
        V::Bool(value) => (*value).into(),
        V::Number(value) => serde_json::Number::from_f64(*value).map(serde_json::Value::Number).unwrap_or_default(),
        V::String(value) => value.clone().into(),
        V::List(values) => serde_json::Value::Array(values.iter().map(json).collect()),
        V::Object(fields) => serde_json::Value::Object(fields.iter().map(|(key, value)| (key.clone(), json(value))).collect()),
        V::Avm2Handle(_) => serde_json::json!({"unqualified":"VM identity"}),
    }
}
fn required<'a>(object: &'a D, name: &str) -> Result<&'a D, String> { object.field(name)?.ok_or_else(|| format!("Trait source field {name} absent")) }
fn vector(value: &D) -> Result<&[D], String> { if let D::Vector(values)=value { Ok(values) } else { Err("Trait source vector type differs".into()) } }
fn loc(value: &D) -> Result<V, String> {
    match value { D::Unsigned32(hash) => Ok(V::Object(BTreeMap::from([("hash".into(),V::Number(f64::from(*hash)))]))), _ => Err("Trait localization key is not UInt32".into()) }
}
fn retained<'a>(resource: &'a TraitResource, value: &D, data_type: u16, size: usize) -> Result<(&'a [u8], usize), String> {
    let D::Opaque { data_type: actual, source_offset, bytes }=value else { return Err("Trait source cell representation differs".into()) };
    let end=source_offset.checked_add(size).ok_or("Trait source cell extent overflow")?;
    let raw=resource.original_bytes.get(*source_offset..end).ok_or("Trait source cell is outside retained bytes")?;
    if *actual!=data_type || bytes.len()!=size || raw!=bytes { return Err("Trait source cell type/bytes differ".into()); }
    Ok((raw,*source_offset))
}
fn key(resource: &TraitResource, value: &D) -> Result<V,String> {
    let (raw,_)=retained(resource,value,19,16)?;
    Ok(V::Object(BTreeMap::from([
        ("instance".into(),V::String(u64::from_le_bytes(raw[..8].try_into().unwrap()).to_string())),
        ("type".into(),V::Number(u32::from_le_bytes(raw[8..12].try_into().unwrap())as f64)),
        ("group".into(),V::Number(u32::from_le_bytes(raw[12..16].try_into().unwrap())as f64)),
    ])))
}
fn ids(value: &D) -> Result<V,String> {
    Ok(V::List(vector(value)?.iter().map(|value| match value {
        D::Unsigned64(id) => Ok(V::String(id.to_string())),
        D::Signed64(id) if *id>=0 => Ok(V::String(id.to_string())),
        _ => Err("Trait source ID/tag is not a qualified nonnegative64-bit value".into()),
    }).collect::<Result<_,String>>()?))
}
fn category(resource: &TraitResource, value: &D) -> Result<V,String> {
    let (raw,at)=retained(resource,value,21,8)?;
    let offset=i32::from_le_bytes(raw[..4].try_into().unwrap());
    // Native D2703..D2745 accepts this exact referenced schema hash; a null or
    // differently typed category follows its explicit numeric-zero branch.
    let id=if offset==i32::MIN || u32::from_le_bytes(raw[4..8].try_into().unwrap())!=0x603eaa6c { 0 }
    else {
        let target=(at as i64).checked_add(offset as i64).filter(|n|*n>=0).ok_or("Trait category pointer extent")?as usize;
        let bytes=resource.original_bytes.get(target..target.checked_add(8).ok_or("Trait category extent overflow")?).ok_or("Trait category target truncated")?;
        u64::from_le_bytes(bytes.try_into().unwrap())
    };
    Ok(V::String(id.to_string()))
}
fn trait_schema(document: &DataDocument) -> Result<&D,String> {
    let [(_,root)]=document.instances.as_slice()else{return Err("Trait DTO instance absent or ambiguous".into())};
    let name=crate::preference_items::trait_layout(document,root)?;
    let schemas=document.schemas.iter().filter(|schema|schema.name==name).collect::<Vec<_>>();
    let [schema]=schemas.as_slice()else{return Err("Trait DTO source schema is ambiguous".into())};
    if schema.size!=192{return Err("Trait DTO schema extent differs from native161FCC0".into())}
    for (name,offset,typ) in [("display_name",92,20),("display_name_gender_neutral",96,20),("trait_description",168,20),("trait_origin_description",172,20),("icon",120,19),("cas_selected_icon",56,19),("trait_type",176,8),("conflicting_traits",84,14),("refresh_sim_thumbnail",144,0),("display_overrides",100,14),("ui_category",184,21),("tags",156,14),("bb_filter_tags",16,14),("bb_filter_styles",8,14)] {
        let columns=schema.columns.iter().filter(|column|column.name==name).collect::<Vec<_>>();
        if columns.len()!=1||columns[0].offset!=offset||columns[0].data_type!=typ{return Err(format!("Trait DTO field {name} schema differs from native registration"))}
    }
    Ok(root)
}
pub(crate) fn trait_record(id: u64, resource: &TraitResource, cancel: &AtomicBool) -> Result<V,String> {
    trait_record_with_registry(id,resource,cancel,&BTreeSet::new(),&BTreeMap::new())
}
pub(crate) fn trait_record_with_registry(id:u64, resource:&TraitResource, cancel:&AtomicBool,
                                        known:&BTreeSet<u64>,styles_by_id:&BTreeMap<u64,Option<ResourceKey>>)->Result<V,String>{
    let source_key:ResourceKey=resource.pin.key.parse().map_err(|e:external_cas_assets::Error|e.to_string())?;
    if source_key!=ResourceKey::new(0x545ac67a,0x005fdd0c,id){return Err("Trait DTO identity differs from exact pinned resource".into())}
    if external_cas_tray::sha256(&resource.original_bytes)!=resource.pin.payload_sha256{return Err("Trait DTO retained source bytes changed".into())}
    let document=external_cas_room::parse_simdata(&resource.original_bytes,cancel)?;
    let root=trait_schema(&document)?;
    let display_overrides=vector(required(root,"display_overrides")?)?;
    let mut fields=BTreeMap::from([("id".into(),V::String(id.to_string()))]);
    for (output,input) in [("title","display_name"),("neutral_title","display_name_gender_neutral"),("description","trait_description"),("trait_origin_description","trait_origin_description")] { fields.insert(output.into(),loc(required(root,input)?)?); }
    for name in ["icon","cas_selected_icon"] { fields.insert(name.into(),key(resource,required(root,name)?)?); }
    let D::Signed64(typ)=required(root,"trait_type")?else{return Err("Trait type is not Signed64".into())};
    fields.insert("type".into(),V::String(typ.to_string()));
    fields.insert("ui_category".into(),category(resource,required(root,"ui_category")?)?);
    fields.insert("refresh_sim_thumbnail".into(),V::Bool(required(root,"refresh_sim_thumbnail")?.bool_value()?));
    fields.insert("conflictingTraitIds".into(),ids(required(root,"conflicting_traits")?)?);
    for name in ["tags","bb_filter_tags"] {
        if !vector(required(root,name)?)?.is_empty(){fields.insert(name.into(),ids(required(root,name)?)?);}
    }
    let styles=vector(required(root,"bb_filter_styles")?)?;
    if !styles.is_empty(){
        // The movie constructs one ResourceKey per resolved style instance.
        let projected=if matches!(root,D::Object{schema,..} if schema=="Preference") {
            styles.iter().map(|v|match v {
                D::Unsigned32(id)=>{
                    let k=styles_by_id.get(&u64::from(*id)).copied().flatten()
                        .filter(|key|key.type_id==0x9f5cff10 && key.instance_id==u64::from(*id))
                        .ok_or_else(||format!("Missing or ambiguous installed Style resource {id}"))?;
                    Ok(V::Object(BTreeMap::from([
                        ("instance".into(),V::String(k.instance_id.to_string())),
                        ("type".into(),V::Number(f64::from(k.type_id))),
                        ("group".into(),V::Number(f64::from(k.group_id)))
                    ])))
                },
                _=>Err("Preference style ID is not an observed UInt32".to_string())
            }).collect::<Result<_,_>>()?
        }else{
            styles.iter().map(|value|key(resource,value)).collect::<Result<_,_>>()?
        };
        fields.insert("bb_filter_styles".into(),V::List(projected));
    }
    if !display_overrides.is_empty(){
        // Reuse the installed-source Trait override projection and require a
        // one-for-one result. Its exact age/occult criteria are typed; a
        // trait-ID criterion remains withheld until a complete registry is
        // available to this Sim DTO, rather than silently dropping an override.
        // The list helper's computed group argument is not used by the
        // display_overrides projection and its groupId output is discarded;
        // no group value is emitted by this static Trait DTO.
        let view=external_cas_source_ui::trait_records::TraitView{
            id,original_bytes:&resource.original_bytes,document:&document,
        };
        let V::Object(projected)=external_cas_source_ui::trait_records::project_record(
            &view,0,known)? else {return Err("Trait override projection is not an Object".into())};
        let Some(V::List(overrides))=projected.get("display_overrides") else {
            return Err("Trait display overrides are unqualified or incomplete".into());
        };
        if overrides.len()!=display_overrides.len(){
            return Err("Trait display override projection omitted a source entry".into());
        }
        fields.insert("display_overrides".into(),V::List(overrides.clone()));
    }
    Ok(V::Object(fields))
}
fn physique_values(species:u32,weights:[f32;9],max:[f32;4])->Result<[f32;2],String>{
    if weights.iter().chain(max.iter()).any(|value|!value.is_finite()){return Err("Native body slider inputs are nonfinite".into())}
    // Native3330A0 reads Heavy/Fit/Lean/Bony from the first four native CSV
    // axes, with source MaxHeavy/MaxLean/MaxFit/MaxBony. It emits TWO values.
    let values=if species==1 {[
        if weights[0]>0. {(weights[0]*max[0]+1.)*0.5}else{(1.-weights[2]*max[1])*0.5},
        if weights[1]>0. {(weights[1]*max[2]+1.)*0.5}else{(1.-weights[3]*max[3])*0.5},
    ]}else{[weights[0]*max[0],weights[1]*max[2]]};
    // MAXSS/MINSS chooses its positive zero operand on equal signed zeros.
    Ok(values.map(|value|if value<=0. {0.}else if value>=1. {1.}else{value}))
}
#[derive(Debug,PartialEq)]
struct NativeVoice {actor:Option<u32>,pitch:Option<f32>}
fn voice_fields(native:&external_cas_tray::NativeMessage)->Result<NativeVoice,String>{
    // Pinned FileSerialization.proto: SimData9 optional float voice_pitch,
    // SimData11 optional uint32 voice_actor. Validate the retained ranges
    // against the complete wire stream; do not trust mutable field metadata.
    if native.bytes.len()>external_cas_tray::MAX_FILE_BYTES as usize||external_cas_tray::sha256(&native.bytes)!=native.sha256{return Err("Native voice source bytes changed".into())}
    fn varint(raw:&[u8],at:&mut usize)->Result<u64,String>{let mut value=0u64;for i in 0..10{let byte=*raw.get(*at).ok_or("Native voice wire varint truncated")?;*at+=1;if i==9&&byte>1{return Err("Native voice wire varint overflow".into())}value|=u64::from(byte&127)<<(i*7);if byte&128==0{return Ok(value)}}Err("Native voice wire varint overflow".into())}
    let mut at=0usize;let mut count=0usize;let mut actor=None;let mut pitch=None;
    while at<native.bytes.len(){
        if count>=1_000_000{return Err("Native voice wire field budget".into())}let start=at;let tag=varint(&native.bytes,&mut at)?;let number=u32::try_from(tag>>3).map_err(|_|"Native voice wire field number overflow")?;let wire=(tag&7)as u8;if number==0||number>0x1fff_ffff{return Err("Native voice wire field number differs".into())}
        let payload_start;let mut integer=None;
        match wire{0=>{payload_start=at;integer=Some(varint(&native.bytes,&mut at)?);},1|5=>{payload_start=at;at=at.checked_add(if wire==1{8}else{4}).ok_or("Native voice scalar extent overflow")?;},2=>{let size=usize::try_from(varint(&native.bytes,&mut at)?).map_err(|_|"Native voice message extent overflow")?;payload_start=at;at=at.checked_add(size).ok_or("Native voice message extent overflow")?;},_=>return Err("Native voice source has unsupported protobuf wire".into())}
        if at>native.bytes.len(){return Err("Native voice source truncated".into())}
        let field=native.fields.get(count).ok_or("Native voice retained field table incomplete")?;if field.number!=number||field.wire!=wire||field.encoded_range!=(start..at)||field.payload_range!=(payload_start..at){return Err("Native voice retained field identity differs".into())}count+=1;
        match number{9=>{if wire!=5||pitch.is_some(){return Err("Native voice pitch duplicated or wrong wire; source preserved".into())}let value=f32::from_le_bytes(native.bytes[payload_start..at].try_into().unwrap());if !value.is_finite(){return Err("Native voice pitch is nonfinite; source preserved".into())}pitch=Some(value);},11=>{if wire!=0||actor.is_some(){return Err("Native voice actor duplicated or wrong wire; source preserved".into())}actor=Some(u32::try_from(integer.unwrap()).map_err(|_|"Native voice actor exceeds uint32")?);},_=>{}}
    }
    if count!=native.fields.len(){return Err("Native voice retained field table has extra entries".into())}Ok(NativeVoice{actor,pitch})
}
fn add_voice_fields(plan:&CharacterPlan,output:&mut SimInfoSnapshot){
    if !matches!(plan.scene.resolved_form,Some(external_cas_scene::FormSelection::Base)){output.issues.push("Selected alternate/unresolved form voice inheritance is unqualified; original native fields retained".into());return}
    match voice_fields(&plan.native.base.native){
        Ok(voice)=>{
            if let Some(pitch)=voice.pitch{output.additional_fields.insert("voicePitch".into(),V::Number(f64::from(pitch)));output.unqualified_fields.retain(|field|field!="voicePitch");}
            if let Some(actor)=voice.actor{
                if let Some((species,(age,gender)))=plan.native.extended_species.zip(plan.native.age.zip(plan.native.gender)){
                    match external_cas_source_ui::voices::selection(species,age|gender,actor){
                        Ok(selected)=>{output.additional_fields.insert("voiceActor".into(),V::Number(f64::from(selected.ui_actor)));output.unqualified_fields.retain(|field|field!="voiceActor");if !selected.index_recognized{output.issues.push(format!("Stored voice actor {actor:#010x} resolves to unrecognized native actor {:#010x}; original native index fallback is {} and source bytes remain retained",selected.resolved_actor,selected.ui_actor));}},
                        Err(issue)=>output.issues.push(issue),
                    }
                }else{output.issues.push("Native voice actor requires observed age, gender and species; no defaults applied".into());}
            }
        },
        Err(issue)=>output.issues.push(issue),
    }
}
fn age_max_traits(snapshot:&external_cas_source_ui::static_data::AgesSnapshot,species:u32,age:u32)->Result<V,String>{
    let document=&snapshot.resource.document;
    for (name,size,columns) in [
        ("sims.aging.aging_tuning.AgingTuning",8,&[("AGING_DATA",0,14)][..]),
        ("AgingDataMapping",8,&[("key",0,7),("value",4,13)][..]),
        ("TunableAgingData",8,&[("ages",0,14)][..]),
        ("AvailableAgeDataMapping",8,&[("key",0,7),("value",4,13)][..]),
        ("AvailableAgeDataTuple",48,&[("personality_trait_count",44,6)][..]),
    ] {
        let matches=document.schemas.iter().filter(|schema|schema.name==name).collect::<Vec<_>>();let [schema]=matches.as_slice()else{return Err(format!("Personality age schema {name} absent or ambiguous"))};if schema.size!=size{return Err(format!("Personality age schema {name} extent differs"))}
        for &(name,offset,typ) in columns{let matches=schema.columns.iter().filter(|column|column.name==name).collect::<Vec<_>>();if matches.len()!=1||matches[0].offset!=offset||matches[0].data_type!=typ{return Err(format!("Personality age field {name} differs from native layout"))}}
    }
    let [(_,D::Object{schema,..})]=document.instances.as_slice()else{return Err("Personality age instance absent or ambiguous".into())};if schema!="sims.aging.aging_tuning.AgingTuning"{return Err("Personality age root schema differs".into())}
    // Native344810 aliases SmallDog to Dog in the aging table lookup only.
    let result=snapshot.get(if species==4{2}else{species},age)?;let V::List(rows)=result else{return Err("Personality trait limit age result differs".into())};let [V::Object(row)]=rows.as_slice()else{return Err("Personality trait limit age result absent or ambiguous".into())};
    let Some(V::Number(count))=row.get("personality_traits_count")else{return Err("Personality trait limit count absent".into())};if !count.is_finite()||count.fract()!=0.||*count<0.||*count>i32::MAX as f64{return Err("Personality trait limit count outside source int32 extent".into())}Ok(V::Number(*count))
}
fn max_traits_resource<'a>(catalog:&'a external_cas_assets::Catalog,policy:&external_cas_scene::ScopePolicy<'a>,species:u32,age:u32,cancel:&AtomicBool)->Result<(V,UiSourceResource),String>{
    if !policy.coverage.unindexed_paths.is_empty()||policy.coverage.unqualified_config_directives!=0{return Err("Configured game inventory is incomplete; personality trait limit withheld".into())}
    let key=external_cas_source_ui::static_data::StaticDataKind::Ages.resource_key();let resolution=policy.resolve_key(key);let provider=resolution.selected.ok_or_else(||format!("Personality trait age tuning unresolved: {:?}",resolution.state))?;
    let(index,entry)=catalog.provider(provider).ok_or("Personality trait age source disappeared")?;if entry.key!=key||entry.deleted(){return Err("Personality trait age source identity changed".into())}
    let raw=index.reader_cancellable(cancel).map_err(|e|e.to_string())?.read_resource_cancellable(entry,external_cas_assets::ReadLimits{max_resource_bytes:16*1024*1024},cancel).map_err(|e|e.to_string())?;
    let pin=SourcePin{key:key.to_string(),provider_path:index.path.clone(),ordinal:entry.ordinal,index_sha256:crate::hash_string(&index.index_sha256),payload_sha256:external_cas_tray::sha256(&raw)};
    let document=external_cas_room::parse_simdata(&raw,cancel)?;
    let snapshot=external_cas_source_ui::static_data::AgesSnapshot{resource:external_cas_source_ui::static_data::TropesResource{
        pin:external_cas_fidelity::installed::SourcePin{key,provider_path:pin.provider_path.clone(),ordinal:pin.ordinal,index_sha256:pin.index_sha256.clone(),payload_sha256:pin.payload_sha256.clone()},original_bytes:raw,document,
    }};
    let value=age_max_traits(&snapshot,species,age)?;
    Ok((value,UiSourceResource{pin,original_bytes:snapshot.resource.original_bytes,document:snapshot.resource.document}))
}
pub(crate) fn build<'a>(plan: &CharacterPlan, traits: &TraitSnapshot, household: &HouseholdSnapshot, body_profile:&crate::character_view::BodyProfileSummary,catalog:&'a external_cas_assets::Catalog,policy:&external_cas_scene::ScopePolicy<'a>,cancel: &AtomicBool) -> Result<SimInfoSnapshot,String> {
    let mut additional_fields=BTreeMap::from([("updateType".into(),V::Number(0.)),("randomizeFlags".into(),V::Number(0.))]);
    if let Some(all)=plan.native.occult_types {
        if all&4!=0 {additional_fields.insert("occultType".into(),V::Number(4.));}
        else if let Some(external_cas_scene::FormSelection::OccultIndex(index))=&plan.scene.resolved_form {
            if let Some(typ)=plan.native.occult_forms.get(*index).and_then(|form|form.occult_type){additional_fields.insert("occultType".into(),V::Number(typ as f64));}
        } else if plan.native.current_occult_types==Some(1) {additional_fields.insert("occultType".into(),V::Number(1.));}
    }
    let mut output=SimInfoSnapshot{sim_id:plan.native.sim_id,native_sha256:plan.native.base.native.sha256.clone(),additional_fields_json:json(&V::Object(additional_fields.clone())),additional_fields,
        trait_records:BTreeMap::new(),trait_records_json:serde_json::json!({}),source_pins:Vec::new(),supporting_resources:Vec::new(),selected_skin_swatch:None,head_hair_source:None,issues:Vec::new(),
        unqualified_fields:["physiqueValues","bodyShapePreset","voicePitch","voiceActor","maxTraits","pronouns","isNew","isPregnant","isGhost","isRobot","isUnicorn","relationships","aspiration","geneticSourceType","geneticSource1","geneticSource2","geneticSourceIsPreset1","geneticSourceIsPreset2","creatorRemoteId","creatorId","creatorName","originalFirstName","originalLastName","isCASStories","isCASReincarnating"].into_iter().map(str::to_owned).collect()};
    let mut seen=BTreeMap::<u64,SourcePin>::new();let mut blocked=BTreeSet::new();
    for snapshot in std::iter::once(traits).chain(household.member_traits.iter().map(|member|&member.traits)) {
        for row in &snapshot.rows {
            if cancel.load(Ordering::Relaxed){return Err("Current Sim UI projection cancelled".into())}
            if blocked.contains(&row.id){continue}
            let Some(resource)=row.resource_index.and_then(|index|snapshot.resources.get(index))else{output.issues.push(format!("Trait {} has no source metadata DTO",row.id));continue};
            if let Some(previous)=seen.get(&row.id){
                if previous.key!=resource.pin.key||!crate::same_provider_path(&previous.provider_path,&resource.pin.provider_path)||previous.ordinal!=resource.pin.ordinal||previous.index_sha256!=resource.pin.index_sha256||previous.payload_sha256!=resource.pin.payload_sha256 {
                    output.trait_records.remove(&row.id.to_string());blocked.insert(row.id);output.issues.push(format!("Trait {} has conflicting source epochs",row.id));
                }
                continue
            }
            seen.insert(row.id,resource.pin.clone());
            match trait_record(row.id,resource,cancel){
                Ok(record)=>{output.trait_records.insert(row.id.to_string(),record);output.source_pins.push(resource.pin.clone());}
                Err(issue)=>output.issues.push(format!("Trait {} DTO: {issue}",row.id)),
            }
        }
    }
    if let Some(species)=plan.native.extended_species.filter(|species|*species!=0){
        if let Some((weights,max))=body_profile.native_physique_weights.zip(body_profile.physique_max_weights){
            match physique_values(species,weights,max){Ok(values)=>{output.additional_fields.insert("physiqueValues".into(),V::List(values.into_iter().map(|value|V::Number(value as f64)).collect()));output.unqualified_fields.retain(|field|field!="physiqueValues");},Err(issue)=>output.issues.push(issue)}
        }
        if let Some(age)=plan.native.age.filter(|age|*age!=0){
            match max_traits_resource(catalog,policy,species,age,cancel){Ok((value,resource))=>{output.additional_fields.insert("maxTraits".into(),value);output.unqualified_fields.retain(|field|field!="maxTraits");output.source_pins.push(resource.pin.clone());output.supporting_resources.push(resource);},Err(issue)=>{if cancel.load(Ordering::Relaxed){return Err(issue)}output.issues.push(issue)} }
        }
    }
    match crate::trait_groups_ui::load(catalog,policy,cancel) {
        Ok(resource)=>{output.source_pins.push(resource.pin.clone());output.supporting_resources.push(resource);},
        Err(issue)=>{if cancel.load(Ordering::Relaxed){return Err(issue)}output.issues.push(format!("Original trait groups: {issue}"));}
    }
    add_voice_fields(plan,&mut output);
    match crate::selected_swatch_ui::build(plan,catalog,cancel){Ok(swatch)=>{output.source_pins.push(swatch.pin.clone());output.selected_skin_swatch=Some(swatch);},Err(issue)=>{if cancel.load(Ordering::Relaxed){return Err(issue)}output.issues.push(format!("Selected skin swatch: {issue}"));}}
    match crate::original_appearance::project_head_hair_source(plan, catalog) {
        Ok(hair) => {
            output.source_pins.push(hair.pin.clone());
            output.head_hair_source = Some(hair);
        }
        Err(issue) => output.issues.push(format!("Selected head-hair color: {issue}")),
    }
    output.additional_fields_json=json(&V::Object(output.additional_fields.clone()));
    output.trait_records_json=json(&V::Object(output.trait_records.clone()));
    Ok(output)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn own_voice_message(fields:Vec<(u32,u8,Vec<u8>)>)->external_cas_tray::NativeMessage{
        fn varint(mut v:u64)->Vec<u8>{let mut raw=Vec::new();while v>=128{raw.push(v as u8|128);v>>=7;}raw.push(v as u8);raw}
        let mut bytes=Vec::new();let mut observed=Vec::new();for(number,wire,payload)in fields{let start=bytes.len();bytes.extend(varint(u64::from(number)*8+u64::from(wire)));if wire==2{bytes.extend(varint(payload.len()as u64));}let payload_start=bytes.len();bytes.extend(payload);observed.push(external_cas_tray::NativeField{number,wire,encoded_range:start..bytes.len(),payload_range:payload_start..bytes.len()});}external_cas_tray::NativeMessage{sha256:external_cas_tray::sha256(&bytes),bytes,fields:observed}
    }
    #[test]
    fn voice_scalars_keep_presence_float_bits_unknown_fields_and_full_uint32(){
        // Independent protobuf varint of the real observed raw actor64771A15.
        let native=own_voice_message(vec![(99,2,b"own unsupported data".to_vec()),(9,5,0xbf23_d70au32.to_le_bytes().to_vec()),(11,0,vec![0x95,0xb4,0xdc,0xa3,0x06])]);let before=native.bytes.clone();let value=voice_fields(&native).unwrap();assert_eq!(value.actor,Some(0x6477_1a15));assert_eq!(value.pitch.unwrap().to_bits(),0xbf23_d70a);assert_eq!(external_cas_source_ui::voices::selection(1,0x1010,value.actor.unwrap()).unwrap().ui_actor,6);assert_eq!(native.bytes,before);
        let zero=voice_fields(&own_voice_message(vec![(9,5,(-0f32).to_le_bytes().to_vec()),(11,0,vec![0])])).unwrap();assert_eq!(zero.actor,Some(0));assert_eq!(zero.pitch.unwrap().to_bits(),(-0f32).to_bits());assert_eq!(voice_fields(&own_voice_message(vec![])).unwrap(),NativeVoice{actor:None,pitch:None});let full=voice_fields(&own_voice_message(vec![(11,0,vec![255,255,255,255,15])])).unwrap();assert_eq!(full.actor,Some(u32::MAX));
    }
    #[test]
    fn voice_source_refuses_duplicate_wrong_wire_nonfinite_overflow_and_forged_ranges(){
        let invalid=vec![vec![(9,0,vec![0])],vec![(11,5,vec![0;4])],vec![(9,5,vec![0;4]),(9,5,vec![0;4])],vec![(11,0,vec![1]),(11,0,vec![2])],vec![(9,5,f32::NAN.to_le_bytes().to_vec())],vec![(11,0,vec![255,255,255,255,31])]];for fields in invalid{assert!(voice_fields(&own_voice_message(fields)).is_err())}
        let mut native=own_voice_message(vec![(11,0,vec![1])]);native.fields[0].number=12;assert!(voice_fields(&native).is_err());native=own_voice_message(vec![(11,0,vec![1])]);native.fields[0].payload_range=0..1;assert!(voice_fields(&native).is_err());native=own_voice_message(vec![(11,0,vec![1])]);native.fields.clear();assert!(voice_fields(&native).is_err());native=own_voice_message(vec![(11,0,vec![1])]);native.bytes[1]=2;assert!(voice_fields(&native).is_err());
    }
    #[test]
    fn physique_ui_values_keep_two_native_axes_and_refuse_nonfinite_input(){
        assert_eq!(physique_values(1,[0.;9],[0.75;4]).unwrap(),[0.5,0.5]);
        assert_eq!(physique_values(1,[1.,0.,0.,1.,0.,0.,0.,0.,0.],[0.75;4]).unwrap(),[0.875,0.125]);
        assert_eq!(physique_values(2,[-1.,2.,0.,0.,0.,0.,0.,0.,0.],[1.;4]).unwrap(),[0.,1.]);
        assert!(physique_values(1,[f32::NAN;9],[1.;4]).is_err());
    }
    #[test]
    #[ignore="requires explicit private original3330A0 numeric observation"]
    fn physique_ui_values_match_original_instruction_observations(){
        let input=std::env::var_os("EXTERNAL_CAS_TEST_PHYSIQUE_UI_ORACLE").expect("select private original-code numeric report");let report:serde_json::Value=serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();
        for case in report["cases"].as_array().unwrap(){
            let weights:Vec<f32>=case["weight_bits"].as_array().unwrap().iter().map(|value|f32::from_bits(value.as_u64().unwrap()as u32)).collect();let max:Vec<f32>=case["max_bits"].as_array().unwrap().iter().map(|value|f32::from_bits(value.as_u64().unwrap()as u32)).collect();
            let result=physique_values(case["species"].as_u64().unwrap()as u32,weights.try_into().unwrap(),max.try_into().unwrap()).unwrap();let expected:Vec<u32>=case["expected_bits"].as_array().unwrap().iter().map(|value|value.as_u64().unwrap()as u32).collect();assert_eq!(result.map(f32::to_bits).as_slice(),expected.as_slice());
        }
    }
    #[test]
    #[ignore="requires explicit private installed age tuning and original344810 observation"]
    fn personality_limit_matches_original_age_lookup_and_refuses_changed_schema(){
        let input=std::env::var_os("EXTERNAL_CAS_TEST_AGING_SOURCE").expect("select private AgingTuning bytes");let raw=std::fs::read(input).unwrap();
        let input=std::env::var_os("EXTERNAL_CAS_TEST_MAX_TRAITS_ORACLE").expect("select private original344810 report");let report:serde_json::Value=serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();assert_eq!(external_cas_tray::sha256(&raw),report["source_payload_sha256"].as_str().unwrap());
        let key=external_cas_source_ui::static_data::StaticDataKind::Ages.resource_key();let document=external_cas_room::parse_simdata(&raw,&AtomicBool::new(false)).unwrap();let mut snapshot=external_cas_source_ui::static_data::AgesSnapshot{resource:external_cas_source_ui::static_data::TropesResource{pin:external_cas_fidelity::installed::SourcePin{key,provider_path:"private.explicit.age.bytes".into(),ordinal:0,index_sha256:"unobserved by component fixture".into(),payload_sha256:external_cas_tray::sha256(&raw)},original_bytes:raw,document}};
        for case in report["cases"].as_array().unwrap(){assert_eq!(age_max_traits(&snapshot,case["species"].as_u64().unwrap()as u32,case["age"].as_u64().unwrap()as u32).unwrap(),V::Number(case["native_max_traits"].as_i64().unwrap()as f64))}
        snapshot.resource.document.schemas.iter_mut().find(|schema|schema.name=="AvailableAgeDataTuple").unwrap().columns.iter_mut().find(|column|column.name=="personality_trait_count").unwrap().offset=40;assert!(age_max_traits(&snapshot,1,32).is_err());
    }
    fn resource(bytes: Vec<u8>) -> TraitResource {
        TraitResource { pin: SourcePin { key: ResourceKey::new(0x545ac67a,0x005fdd0c,1).to_string(),provider_path: "own.numeric.package".into(),ordinal:0,index_sha256:"00".repeat(32),payload_sha256:external_cas_tray::sha256(&bytes) },original_bytes:bytes,document:None,trait_type:Some(0),issue:None }
    }
    #[test]
    fn native_resource_keys_keep_full_64bit_identity_and_refuse_changed_cell_bytes() {
        let mut raw=u64::MAX.to_le_bytes().to_vec();raw.extend(0x00b2d882u32.to_le_bytes());raw.extend(7u32.to_le_bytes());
        let value=D::Opaque{data_type:19,source_offset:0,bytes:raw.clone()};let source=resource(raw);
        let V::Object(key)=key(&source,&value).unwrap()else{panic!()};assert_eq!(key["instance"],V::String(u64::MAX.to_string()));assert_eq!(key["type"],V::Number(0x00b2d882 as f64));
        let altered=D::Opaque{data_type:19,source_offset:0,bytes:vec![0;16]};assert!(super::key(&source,&altered).is_err());
    }
    #[test]
    fn native_category_reference_and_explicit_null_branch_are_preserved() {
        let mut raw=8i32.to_le_bytes().to_vec();raw.extend(0x603eaa6cu32.to_le_bytes());raw.extend(23u64.to_le_bytes());
        let source=resource(raw.clone());let value=D::Opaque{data_type:21,source_offset:0,bytes:raw[..8].to_vec()};assert_eq!(category(&source,&value).unwrap(),V::String("23".into()));
        raw[..4].copy_from_slice(&i32::MIN.to_le_bytes());let value=D::Opaque{data_type:21,source_offset:0,bytes:raw[..8].to_vec()};assert_eq!(category(&resource(raw),&value).unwrap(),V::String("0".into()));
        let mut bad=9000i32.to_le_bytes().to_vec();bad.extend(0x603eaa6cu32.to_le_bytes());let value=D::Opaque{data_type:21,source_offset:0,bytes:bad.clone()};assert!(category(&resource(bad),&value).is_err());
    }
    #[test]
    #[ignore="requires explicit EXTERNAL_CAS_TEST_SIM_REPORT from a private actual app run"]
    fn actual_observed_trait_records_project_without_authored_labels() {
        let report=std::env::var_os("EXTERNAL_CAS_TEST_SIM_REPORT").expect("select actual private app report");
        let report:serde_json::Value=serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();let snapshot=&report["native_character"]["traits"];let mut records=serde_json::Map::new();
        for row in snapshot["rows"].as_array().unwrap(){
            let id=row["id"].as_u64().unwrap();let source=&snapshot["resources"][row["resource_index"].as_u64().unwrap()as usize];
            let source=TraitResource{pin:serde_json::from_value(source["pin"].clone()).unwrap(),original_bytes:serde_json::from_value(source["original_bytes"].clone()).unwrap(),document:None,trait_type:row["trait_type"].as_i64(),issue:None};
            let value=trait_record(id,&source,&AtomicBool::new(false)).unwrap();let V::Object(fields)=&value else{panic!()};assert_eq!(fields["id"],V::String(id.to_string()));assert!(matches!(&fields["title"],V::Object(loc)if matches!(loc.get("hash"),Some(V::Number(_)))));
            records.insert(id.to_string(),json(&value));
        }
        assert!(!records.is_empty());
        let target=records.get("373825").expect("installed trait 373825 has a source DTO");
        let overrides=target.get("display_overrides").and_then(serde_json::Value::as_array)
            .expect("trait 373825 retains its installed display override");
        assert_eq!(overrides.len(),1);
        assert_eq!(overrides[0]["match_all"][0]["age"],serde_json::json!(["8"]));
        if let Some(path)=std::env::var_os("EXTERNAL_CAS_TEST_TRAIT_DTO_OUTPUT"){std::fs::write(path,serde_json::to_vec_pretty(&records).unwrap()).unwrap();}
    }
}
