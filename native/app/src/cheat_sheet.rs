// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only original GetCheatSheetTuning projection. Keyboard legends come
//! from the effective installed UiTuning resource, never authored substitutes.
use crate::library::SourcePin;
use external_cas_assets::{Catalog, ReadLimits, ResourceKey};
use external_cas_room::{DataDocument, DataValue as D};
use external_cas_scene::ScopePolicy;
use external_cas_source_ui::HostValue as V;
use std::{collections::BTreeMap, sync::atomic::{AtomicBool, Ordering}};

pub const SOURCE_KEY: ResourceKey=ResourceKey::new(0x545ac67a,0x006ca304,0x4ad169dbec547aea);
#[derive(Clone,serde::Serialize,Default)]
pub struct CheatSheetSnapshot {
    #[serde(skip)] pub packet: Option<V>,
    pub packet_json: serde_json::Value,
    pub source_pins: Vec<SourcePin>,
    pub original_bytes: Option<Vec<u8>>,
    pub document: Option<DataDocument>,
    pub issues: Vec<String>,
}
fn check(cancel:&AtomicBool)->Result<(),String>{if cancel.load(Ordering::Relaxed){Err("Keyboard legend loading cancelled".into())}else{Ok(())}}
fn u32at(raw:&[u8],at:usize)->Result<u32,String>{Ok(u32::from_le_bytes(raw.get(at..at.checked_add(4).ok_or("Legend extent overflow")?).ok_or("Legend truncated cell")?.try_into().unwrap()))}
fn relative(raw:&[u8],at:usize)->Result<usize,String>{let offset=u32at(raw,at)?as i32;if offset==i32::MIN{return Err("Legend null source pointer".into())}usize::try_from((at as i64).checked_add(offset as i64).ok_or("Legend pointer overflow")?).map_err(|_|"Legend negative source pointer".into())}
fn string(raw:&[u8],at:usize,end:usize)->Result<String,String>{let bytes=raw.get(at..end.min(at.saturating_add(4097))).ok_or("Legend string extent")?;let len=bytes.iter().position(|byte|*byte==0).ok_or("Legend unterminated source string")?;String::from_utf8(bytes[..len].to_vec()).map_err(|_|"Legend source string encoding".into())}
fn field<'a>(object:&'a D,name:&str)->Result<&'a D,String>{object.field(name)?.ok_or_else(||format!("Legend source field {name} absent"))}
fn vector(value:&D)->Result<&[D],String>{if let D::Vector(values)=value{Ok(values)}else{Err("Legend source vector differs".into())}}
fn loc(value:&D)->Result<V,String>{if let D::Unsigned32(hash)=value{Ok(V::Object(BTreeMap::from([("hash".into(),V::Number(*hash as f64))])))}else{Err("Legend localization key differs".into())}}
fn schema(document:&DataDocument,name:&str,size:usize,columns:&[(&str,usize,u16)])->Result<(),String>{
    let matches=document.schemas.iter().filter(|schema|schema.name==name).collect::<Vec<_>>();let [schema]=matches.as_slice()else{return Err(format!("Legend source schema {name} absent or ambiguous"))};
    if schema.size!=size{return Err(format!("Legend source schema {name} extent differs from native registration"))}
    for &(name,offset,typ) in columns{let matches=schema.columns.iter().filter(|column|column.name==name).collect::<Vec<_>>();if matches.len()!=1||matches[0].offset!=offset||matches[0].data_type!=typ{return Err(format!("Legend source column {name} differs from native registration"))}}
    Ok(())
}
struct Row { start:usize, end:usize, stride:usize, typ:u32, schema:Option<String> }
fn rows(raw:&[u8])->Result<Vec<Row>,String>{
    let start=relative(raw,8)?;let count=u32at(raw,12)?as usize;if count>4096{return Err("Legend table budget".into())}
    let mut rows=Vec::new();for i in 0..count{let at=start.checked_add(i.checked_mul(28).ok_or("Legend table overflow")?).ok_or("Legend table overflow")?;let data=relative(raw,at+20)?;let stride=u32at(raw,at+16)?as usize;let count=u32at(raw,at+24)?as usize;let end=data.checked_add(stride.checked_mul(count).ok_or("Legend table overflow")?).ok_or("Legend table overflow")?;if end>raw.len()||stride==0{return Err("Legend table extent".into())}
        let schema=if u32at(raw,at+8)?as i32==i32::MIN{None}else{let at=relative(raw,at+8)?;Some(string(raw,relative(raw,at)?,raw.len())?)};
        rows.push(Row{start:data,end,stride,typ:u32at(raw,at+12)?,schema});
    }Ok(rows)
}
fn declared<'a>(rows:&'a [Row],at:usize,typ:u32,stride:usize,schema:Option<&str>)->Result<&'a Row,String>{
    let mut found=rows.iter().filter(|row|row.typ==typ&&row.stride==stride&&row.schema.as_deref()==schema&&at>=row.start&&at<row.end&&(at-row.start)%stride==0);
    let row=found.next().ok_or("Legend variant/string target is not a declared matching source row")?;if found.next().is_some(){return Err("Legend overlapping source rows".into())}Ok(row)
}
fn element(raw:&[u8],rows:&[Row],value:&D)->Result<V,String>{
    let D::Opaque{data_type:21,source_offset,bytes}=value else{return Err("Legend element is not a retained variant".into())};let at=*source_offset;
    if bytes.len()!=8||raw.get(at..at.checked_add(8).ok_or("Legend variant extent")?)!=Some(bytes.as_slice()){return Err("Legend retained variant bytes changed".into())}
    declared(rows,at,21,8,None)?;let target=relative(raw,at)?;
    match u32at(raw,at+4)?{
        // Original CC2F0 tests these variant IDs, independent of the DATA
        // schema layout hash. The declared target schema is checked as well.
        0x94acf3a0=>{declared(rows,target,13,4,Some("CheatSheetElementControlStringTuning"))?;Ok(V::Object(BTreeMap::from([("cheat_sheet_element_type".into(),V::Number(1.)),("localized_string".into(),V::Object(BTreeMap::from([("hash".into(),V::Number(u32at(raw,target)?as f64))])))])))},
        0xd09950d3=>{declared(rows,target,13,4,Some("CheatSheetElementKeyframeTuning"))?;let text=relative(raw,target)?;let table=declared(rows,text,1,1,None)?;Ok(V::Object(BTreeMap::from([("cheat_sheet_element_type".into(),V::Number(0.)),("keyframe_string".into(),V::String(string(raw,text,table.end)?))])))},
        other=>Err(format!("Legend variant {other:08X} is unsupported; original source retained")),
    }
}
pub(crate) fn project(raw:&[u8],document:&DataDocument,cancel:&AtomicBool)->Result<V,String>{
    check(cancel)?;
    schema(document,"ui.ui_tuning.UiTuning",152,&[("CHEAT_SHEET_TUNING",32,14)])?;
    schema(document,"CheatSheetItemTuning",20,&[("conditions",0,14),("control_elements",8,14),("item_description",16,20)])?;
    schema(document,"CheatSheetElementKeyframeTuning",4,&[("keyframe_string",0,11)])?;
    schema(document,"CheatSheetElementControlStringTuning",4,&[("localized_string",0,20)])?;
    let roots=document.instances.iter().filter(|(name,value)|name=="ui.ui_tuning.UiTuning"&&matches!(value,D::Object{schema,..}if schema==name)).collect::<Vec<_>>();let [(_,root)]=roots.as_slice()else{return Err("Legend UiTuning instance absent or ambiguous".into())};
    let tables=rows(raw)?;let controls=vector(field(root,"CHEAT_SHEET_TUNING")?)?;if controls.is_empty()||controls.len()>4096{return Err("Legend source control count is unavailable or exceeds budget".into())}
    let mut output=Vec::new();for control in controls{check(cancel)?;if !matches!(control,D::Object{schema,..}if schema=="CheatSheetItemTuning"){return Err("Legend control schema differs".into())}
        let conditions=vector(field(control,"conditions")?)?.iter().map(|value|match value{D::Signed64(value)=>Ok(V::String(value.to_string())),_=>Err("Legend condition enum is not Signed64".into())}).collect::<Result<Vec<_>,String>>()?;
        let elements=vector(field(control,"control_elements")?)?.iter().map(|value|element(raw,&tables,value)).collect::<Result<Vec<_>,String>>()?;
        output.push(V::Object(BTreeMap::from([("description".into(),loc(field(control,"item_description")?)?),("conditions".into(),V::List(conditions)),("elements".into(),V::List(elements))])));
    }Ok(V::List(output))
}
pub(crate) fn build<'a>(catalog:&'a Catalog,policy:&ScopePolicy<'a>,cancel:&AtomicBool)->Result<CheatSheetSnapshot,String>{
    check(cancel)?;let mut output=CheatSheetSnapshot::default();
    let result=(||->Result<(),String>{
        if !policy.coverage.unindexed_paths.is_empty()||policy.coverage.unqualified_config_directives!=0{return Err("Configured game inventory is incomplete; keyboard legend source withheld".into())}
        let resolution=policy.resolve_key(SOURCE_KEY);let provider=resolution.selected.ok_or_else(||format!("Keyboard legend source unresolved: {:?}",resolution.state))?;
        let(index,entry)=catalog.provider(provider).ok_or("Keyboard legend source disappeared")?;if entry.key!=SOURCE_KEY||entry.deleted(){return Err("Keyboard legend source identity changed".into())}
        let raw=index.reader_cancellable(cancel).map_err(|e|e.to_string())?.read_resource_cancellable(entry,ReadLimits{max_resource_bytes:16*1024*1024},cancel).map_err(|e|e.to_string())?;
        output.source_pins.push(SourcePin{key:SOURCE_KEY.to_string(),provider_path:index.path.clone(),ordinal:entry.ordinal,index_sha256:crate::hash_string(&index.index_sha256),payload_sha256:external_cas_tray::sha256(&raw)});
        output.original_bytes=Some(raw);let raw=output.original_bytes.as_ref().unwrap();output.document=Some(external_cas_room::parse_simdata(raw,cancel)?);
        let packet=project(raw,output.document.as_ref().unwrap(),cancel)?;output.packet_json=crate::sim_info_ui::json(&packet);output.packet=Some(packet);Ok(())
    })();if let Err(issue)=result{check(cancel)?;output.issues.push(issue)}check(cancel)?;Ok(output)
}

#[cfg(test)]mod tests{
    use super::*;
    #[test]fn variant_refuses_changed_bytes_unknown_type_and_undeclared_targets(){
        let mut raw=8i32.to_le_bytes().to_vec();raw.extend(0xd09950d3u32.to_le_bytes());raw.extend(4i32.to_le_bytes());raw.extend(b"own\0");
        let mut tables=vec![Row{start:0,end:8,stride:8,typ:21,schema:None},Row{start:8,end:12,stride:4,typ:13,schema:Some("CheatSheetElementKeyframeTuning".into())},Row{start:12,end:16,stride:1,typ:1,schema:None}];
        let value=D::Opaque{data_type:21,source_offset:0,bytes:raw[..8].to_vec()};assert!(element(&raw,&tables,&value).is_ok());
        raw[4]^=1;assert!(element(&raw,&tables,&value).is_err());let value=D::Opaque{data_type:21,source_offset:0,bytes:raw[..8].to_vec()};assert!(element(&raw,&tables,&value).is_err());raw[4]^=1;let value=D::Opaque{data_type:21,source_offset:0,bytes:raw[..8].to_vec()};tables.pop();assert!(element(&raw,&tables,&value).is_err());
    }
    #[test]#[ignore="requires explicitly selected private installed UiTuning bytes"]
    fn actual_installed_keyboard_legend_has_source_controls_and_no_authored_labels(){
        let input=std::env::var_os("EXTERNAL_CAS_TEST_CHEAT_SHEET_SOURCE").expect("select private UiTuning payload");let raw=std::fs::read(input).unwrap();let cancel=AtomicBool::new(false);let document=external_cas_room::parse_simdata(&raw,&cancel).unwrap();let packet=project(&raw,&document,&cancel).unwrap();let V::List(controls)=&packet else{panic!()};assert!(!controls.is_empty());
        if let Some(output)=std::env::var_os("EXTERNAL_CAS_TEST_CHEAT_SHEET_OUTPUT"){std::fs::write(output,serde_json::to_vec_pretty(&crate::sim_info_ui::json(&packet)).unwrap()).unwrap()}
        assert!(project(&raw,&document,&AtomicBool::new(true)).is_err());
    }
}
