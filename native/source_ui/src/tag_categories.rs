// SPDX-License-Identifier: GPL-3.0-or-later
//! Actual category enum plus explicit source tag/category bindings. The native
//! manager learns membership from content pairs; name prefixes are not a join.
use crate::{HostValue as V,hashes,static_data::{self,StaticDataKind,TropesResource}};
use external_cas_assets::{CasPart,PackageIndex,ResourceKey};
use external_cas_fidelity::installed::SourcePin;
use external_cas_room::{DataDocument,DataValue as D};
use sha2::{Digest,Sha256};
use std::{collections::{BTreeMap,BTreeSet},path::Path,sync::atomic::{AtomicBool,Ordering}};

pub const CATEGORY_ENUM_KEY:ResourceKey=ResourceKey::new(0x545ac67a,0x006ca304,0xce94b9dca5881969);
pub const CATEGORY_FOR_TAG_BRIDGE:&str="ExternalCAS.GetTagCategoryForTag";
pub const NATIVE_CACHE_MISS:u16=u16::MAX;
#[derive(Clone,Debug)]
pub struct CategoryDefinition {pub name:String,pub raw_value:i64,pub value:u16,pub name_hash:u32}
#[derive(Clone,Debug)]
pub struct CategoryBinding {pub tag:u32,pub category:u16,pub pin:SourcePin}
pub struct TagCategoriesSnapshot {
    pub resource:TropesResource,
    pub rows:Vec<CategoryDefinition>,
    pub bindings:Vec<CategoryBinding>,
    pub pins:Vec<SourcePin>,
    by_tag:BTreeMap<u32,BTreeSet<u16>>,
    by_category:BTreeMap<u16,usize>,
}
fn check(cancel:&AtomicBool)->Result<(),String>{if cancel.load(Ordering::Relaxed){Err("Tag category operation cancelled".into())}else{Ok(())}}
fn u32at(raw:&[u8],at:usize)->Result<u32,String>{Ok(u32::from_le_bytes(raw.get(at..at.checked_add(4).ok_or("Tag category offset overflow")?).ok_or("Truncated tag category bytes")?.try_into().unwrap()))}
fn relative(raw:&[u8],at:usize)->Result<usize,String>{
    let offset=u32at(raw,at)? as i32;if offset==i32::MIN{return Err("Null category string/table reference".into());}
    usize::try_from(at as i64+i64::from(offset)).map_err(|_|"Category reference precedes data".into())
}
fn field<'a>(row:&'a D,name:&str)->Result<&'a D,String>{row.field(name)?.ok_or_else(||format!("Category source field {name} absent"))}
fn vector(value:&D)->Result<&[D],String>{if let D::Vector(values)=value{Ok(values)}else{Err("Category source vector type differs".into())}}
fn signed(value:&D)->Result<i64,String>{if let D::Signed64(value)=value{Ok(*value)}else{Err("Category enum field is not Int64".into())}}
fn schema(document:&DataDocument,row:&D,columns:&[(&str,u16,usize)],size:usize)->Result<(),String>{
    let D::Object{schema,..}=row else{return Err("Category source row is not an object".into());};
    let mut matching=document.schemas.iter().filter(|candidate|&candidate.name==schema);
    let found=matching.next().ok_or("Category source schema absent")?;
    if matching.next().is_some()||found.size!=size{return Err("Category source schema is ambiguous/wrong size".into());}
    for (name,typ,offset) in columns {
        let mut fields=found.columns.iter().filter(|column|column.name==*name);let column=fields.next().ok_or("Category source column absent")?;
        if fields.next().is_some()||column.data_type!=*typ||column.offset!=*offset{return Err(format!("Category source column {name} layout differs"));}
    }Ok(())
}
fn string_regions(raw:&[u8])->Result<Vec<std::ops::Range<usize>>,String>{
    let start=relative(raw,8)?;let count=u32at(raw,12)? as usize;if count>65536{return Err("Category table count exceeds budget".into());}
    let mut regions=Vec::new();for index in 0..count {
        let at=start.checked_add(index.checked_mul(28).ok_or("Category table offset overflow")?).ok_or("Category table offset overflow")?;
        if u32at(raw,at+12)?==1&&u32at(raw,at+16)?==1 {
            let start=relative(raw,at+20)?;let end=start.checked_add(u32at(raw,at+24)? as usize).ok_or("Category char extent overflow")?;
            if end>raw.len(){return Err("Category char table exceeds data".into());}regions.push(start..end);
        }
    }Ok(regions)
}
fn source_name(resource:&TropesResource,value:&D,regions:&[std::ops::Range<usize>])->Result<String,String>{
    let D::Opaque{data_type:11,source_offset,bytes}=value else{return Err("Category name is not retained CString".into());};
    if bytes.len()!=4||resource.original_bytes.get(*source_offset..source_offset.checked_add(4).ok_or("Category name offset overflow")?)!=Some(bytes.as_slice()) {return Err("Category CString cell differs from original bytes".into());}
    let target=relative(&resource.original_bytes,*source_offset)?;let mut regions=regions.iter().filter(|region|region.contains(&target));
    let region=regions.next().ok_or("Category name is outside char table")?;if regions.next().is_some(){return Err("Category char tables overlap".into());}
    let tail=&resource.original_bytes[target..region.end.min(target.saturating_add(1025))];let end=tail.iter().position(|byte|*byte==0).ok_or("Category name terminator/budget")?;
    std::str::from_utf8(&tail[..end]).map(str::to_owned).map_err(|_|"Category name is not UTF8".into())
}
impl TagCategoriesSnapshot {
    pub fn load(provider:&Path,cancel:&AtomicBool)->Result<Self,String>{
        let index=PackageIndex::open_cancellable(provider,cancel).map_err(|e|e.to_string())?;
        Self::from_resource(static_data::read(&index,CATEGORY_ENUM_KEY,cancel)?,cancel)
    }
    pub fn from_resource(resource:TropesResource,cancel:&AtomicBool)->Result<Self,String>{
        check(cancel)?;if resource.pin.key!=CATEGORY_ENUM_KEY{return Err("Wrong full source category enum key".into());}
        let mut roots=resource.document.instances.iter().filter_map(|(_,row)|row.field("EnumNameValuePairs").ok().flatten().map(|_|row));
        let root=roots.next().ok_or("Category enum root absent")?;if roots.next().is_some(){return Err("Category enum root ambiguous".into());}
        schema(&resource.document,root,&[("_elements",14,0),("EnumNameValuePairs",14,8)],16)?;
        let values=vector(field(root,"EnumNameValuePairs")?)?;if values.len()>65536{return Err("Category enum row budget".into());}
        let regions=string_regions(&resource.original_bytes)?;let mut rows=Vec::new();let mut by_category=BTreeMap::new();
        for row in values {
            check(cancel)?;schema(&resource.document,row,&[("Name",11,0),("Value",8,8)],16)?;
            let name=source_name(&resource,field(row,"Name")?,&regions)?;let raw_value=signed(field(row,"Value")?)?;
            // Original loader39DE66 reads exactly the low16 bits, retaining
            // source aliases and the original Int64 rather than repairing it.
            let value=raw_value as u16;by_category.insert(value,rows.len());
            rows.push(CategoryDefinition{name_hash:hashes::generate_hash32(&name),name,raw_value,value});
        }
        Ok(Self {pins:vec![resource.pin.clone()],resource,rows,bindings:Vec::new(),by_tag:BTreeMap::new(),by_category})
    }
    fn add_pairs(&mut self,pin:&SourcePin,pairs:impl IntoIterator<Item=(u16,u32)>,cancel:&AtomicBool)->Result<usize,String>{
        let pairs=pairs.into_iter().collect::<Vec<_>>();if self.bindings.len().saturating_add(pairs.len())>1_000_000{return Err("Observed category binding budget".into());}
        check(cancel)?;
        for (category,tag) in &pairs {self.by_tag.entry(*tag).or_default().insert(*category);self.bindings.push(CategoryBinding {tag:*tag,category:*category,pin:pin.clone()});}
        if !self.pins.contains(pin){self.pins.push(pin.clone());}Ok(pairs.len())
    }
    /// Exact category/tag source fields, not a join on display-name prefixes.
    pub fn observe_mapping(&mut self,resource:&TropesResource,cancel:&AtomicBool)->Result<usize,String>{
        check(cancel)?;
        let (name,list,selector)=if resource.pin.key==StaticDataKind::GenderTags.resource_key(){("TagGenderMapping","Genders","Gender")}
            else{return Err("Source does not declare a tag/category binding; outfit-type mapping alone is not evidence".into());};
        let mut roots=resource.document.instances.iter().filter_map(|(_,row)|matches!(row,D::Object{schema,..}if schema==name).then_some(row));
        let root=roots.next().ok_or("Category mapping root absent")?;if roots.next().is_some(){return Err("Category mapping root ambiguous".into());}
        schema(&resource.document,root,&[(list,14,0)],8)?;
        let mut pairs=Vec::new();for row in vector(field(root,list)?)? {
            check(cancel)?;schema(&resource.document,row,&[(selector,8,0),("Tag",8,8),("TagCategory",8,16)],24)?;
            let tag=u32::try_from(signed(field(row,"Tag")?)?).map_err(|_|"Source mapped tag exceeds UInt32")?;
            let category=u16::try_from(signed(field(row,"TagCategory")?)?).map_err(|_|"Source mapped category exceeds UInt16")?;
            pairs.push((category,tag));
        }self.add_pairs(&resource.pin,pairs,cancel)
    }
    /// Native part-loader38F730 consumes the same category/tag pairs retained
    /// by our qualified CASP parser. Verify bytes against their actual source pin.
    pub fn observe_casp(&mut self,pin:&SourcePin,raw:&[u8],cancel:&AtomicBool)->Result<usize,String>{
        check(cancel)?;if pin.key.type_id!=external_cas_assets::dbpf::CASP{return Err("Category membership source is not a CASP".into());}
        if format!("{:x}",Sha256::digest(raw))!=pin.payload_sha256{return Err("Category CASP source pin changed".into());}
        let part=CasPart::parse(raw).map_err(|e|e.to_string())?;self.add_pairs(pin,part.tags,cancel)
    }
    pub fn category_name(&self,category:u16)->Option<&str>{self.by_category.get(&category).map(|index|self.rows[*index].name.as_str())}
    pub fn category_for_tag(&self,tag:u32)->Result<u16,String>{
        match self.by_tag.get(&tag) {
            None=>Ok(NATIVE_CACHE_MISS),Some(categories)if categories.len()==1=>Ok(*categories.first().unwrap()),
            Some(categories)=>Err(format!("Source tag {tag} has conflicting category bindings {categories:?}; native first-loaded population order is not qualified")),
        }
    }
    pub fn reply(&self,bridge:&str,args:&[V])->Result<V,String>{
        if bridge!=CATEGORY_FOR_TAG_BRIDGE{return Err("Unknown source tag category Function bridge".into());}
        let [V::Number(tag)]=args else{return Err("Source tag category Function requires one native Int/UInt argument".into());};
        if !tag.is_finite()||tag.fract()!=0.||*tag<i32::MIN as f64||*tag>u32::MAX as f64{return Err("Source tag category argument exceeds native Int/UInt domain".into());}
        let tag=if *tag<0.{*tag as i32 as u32}else{*tag as u32};
        Ok(V::Number(f64::from(self.category_for_tag(tag)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_room::{DataColumn,DataSchema};
    fn pin(key:ResourceKey)->SourcePin {SourcePin {provider_path:"own category fixture".into(),key,ordinal:0,index_sha256:"a".repeat(64),payload_sha256:"b".repeat(64)}}
    fn fixture()->TropesResource {
        let mut raw=vec![0u8;640];raw[8..12].copy_from_slice(&24i32.to_le_bytes());raw[12..16].copy_from_slice(&1u32.to_le_bytes());
        raw[44..48].copy_from_slice(&1u32.to_le_bytes());raw[48..52].copy_from_slice(&1u32.to_le_bytes());raw[52..56].copy_from_slice(&460i32.to_le_bytes());raw[56..60].copy_from_slice(&128u32.to_le_bytes());
        let mut at=512;let mut values=Vec::new();for (index,(name,value)) in [("GenderAppropriate",111i64),("Alias",111),("NegativeRaw",-1)].into_iter().enumerate(){
            let source_offset=128+index*16;let bytes=((at-source_offset)as i32).to_le_bytes();raw[source_offset..source_offset+4].copy_from_slice(&bytes);raw[at..at+name.len()].copy_from_slice(name.as_bytes());at+=name.len()+1;
            values.push(D::Object {schema:"OwnPair".into(),schema_hash:0,fields:vec![("Name".into(),D::Opaque {data_type:11,source_offset,bytes:bytes.to_vec()}),("Value".into(),D::Signed64(value))]});
        }
        let column=|name:&str,data_type,offset|DataColumn {name:name.into(),data_type,flags:0,offset};
        TropesResource {pin:pin(CATEGORY_ENUM_KEY),original_bytes:raw,document:DataDocument {version:257,schemas:vec![
            DataSchema {name:"OwnEnum".into(),hash:0,size:16,columns:vec![column("_elements",14,0),column("EnumNameValuePairs",14,8)]},
            DataSchema {name:"OwnPair".into(),hash:0,size:16,columns:vec![column("Name",11,0),column("Value",8,8)]}],
            instances:vec![("own".into(),D::Object {schema:"OwnEnum".into(),schema_hash:0,fields:vec![("_elements".into(),D::Vector(vec![])),("EnumNameValuePairs".into(),D::Vector(values))]})],issues:vec![]}}
    }
    #[test]
    fn enum_aliases_raw_values_and_native_misses_are_distinct_from_zero() {
        let cancel=AtomicBool::new(false);let mut snapshot=TagCategoriesSnapshot::from_resource(fixture(),&cancel).unwrap();
        assert_eq!(snapshot.rows.len(),3);assert_eq!(snapshot.category_name(111),Some("Alias"));assert_eq!(snapshot.rows[2].raw_value,-1);assert_eq!(snapshot.rows[2].value,65535);
        assert_eq!(snapshot.category_for_tag(1529).unwrap(),65535);
        let source=pin(StaticDataKind::GenderTags.resource_key());snapshot.add_pairs(&source,[(111,1529),(111,1530),(0,0)],&cancel).unwrap();
        assert_eq!(snapshot.category_for_tag(1529).unwrap(),111);assert_eq!(snapshot.category_for_tag(0).unwrap(),0);assert_eq!(snapshot.category_for_tag(u32::MAX).unwrap(),65535);
        assert!(matches!(snapshot.reply(CATEGORY_FOR_TAG_BRIDGE,&[V::Number(-1.)]).unwrap(),V::Number(65535.)));
        assert!(matches!(snapshot.reply(CATEGORY_FOR_TAG_BRIDGE,&[V::Number(0.)]).unwrap(),V::Number(0.)));
        assert!(snapshot.reply(CATEGORY_FOR_TAG_BRIDGE,&[V::Null]).is_err());assert!(snapshot.reply(CATEGORY_FOR_TAG_BRIDGE,&[V::Number(f64::NAN)]).is_err());
    }
    #[test]
    fn conflicting_population_order_bad_layout_and_cancelled_input_are_gates() {
        let cancel=AtomicBool::new(false);let mut snapshot=TagCategoriesSnapshot::from_resource(fixture(),&cancel).unwrap();let source=pin(StaticDataKind::GenderTags.resource_key());
        snapshot.add_pairs(&source,[(111,1529),(123,1529)],&cancel).unwrap();assert_eq!(snapshot.bindings.len(),2);assert!(snapshot.category_for_tag(1529).is_err());
        let previous=snapshot.bindings.len();assert!(snapshot.add_pairs(&source,[(111,1530)],&AtomicBool::new(true)).is_err());assert_eq!(snapshot.bindings.len(),previous);
        let mut bad=fixture();bad.document.schemas[1].columns[1].offset=4;assert!(TagCategoriesSnapshot::from_resource(bad,&cancel).is_err());
        let mut bad=fixture();bad.original_bytes[128]^=1;assert!(TagCategoriesSnapshot::from_resource(bad,&cancel).is_err());
        assert!(TagCategoriesSnapshot::from_resource(fixture(),&AtomicBool::new(true)).is_err());
    }
    #[test]
    #[ignore="requires explicit authorized private provider and exclusive output directory"]
    fn installed_categories_and_source_mapping_are_preserved() {
        let provider=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TAG_CATEGORY_PROVIDER").expect("explicit provider"));
        let output=std::path::PathBuf::from(std::env::var_os("EXTERNAL_CAS_TAG_CATEGORY_OUTPUT").expect("private exclusive output"));std::fs::create_dir(&output).unwrap();
        let cancel=AtomicBool::new(false);let index=PackageIndex::open_cancellable(&provider,&cancel).unwrap();
        let mut snapshot=TagCategoriesSnapshot::from_resource(static_data::read(&index,CATEGORY_ENUM_KEY,&cancel).unwrap(),&cancel).unwrap();assert_eq!(snapshot.rows.len(),74);
        let resource=static_data::read(&index,StaticDataKind::GenderTags.resource_key(),&cancel).unwrap();snapshot.observe_mapping(&resource,&cancel).unwrap();
        let mut casps=0;
        if let Some(receipt)=std::env::var_os("EXTERNAL_CAS_TAG_CASP_RECEIPT") {
            let receipt:serde_json::Value=serde_json::from_slice(&std::fs::read(receipt).unwrap()).unwrap();
            let mut providers=BTreeMap::<std::path::PathBuf,Vec<SourcePin>>::new();
            for row in receipt["native_character"]["source_pins"].as_array().unwrap() {
                let key:ResourceKey=row["key"].as_str().unwrap().parse().unwrap();if key.type_id!=external_cas_assets::dbpf::CASP{continue;}
                let pin=SourcePin {key,provider_path:row["provider_path"].as_str().unwrap().into(),ordinal:row["ordinal"].as_u64().unwrap() as u32,index_sha256:row["index_sha256"].as_str().unwrap().into(),payload_sha256:row["payload_sha256"].as_str().unwrap().into()};
                providers.entry(pin.provider_path.clone()).or_default().push(pin);
            }
            for (path,pins) in providers {
                let index=PackageIndex::open(path).unwrap();let mut reader=index.reader().unwrap();
                for pin in pins {
                    assert_eq!(64,pin.payload_sha256.len());
                    assert_eq!(index.index_sha256.iter().map(|b|format!("{b:02x}")).collect::<String>(),pin.index_sha256);
                    let expected=std::array::from_fn(|i|u8::from_str_radix(&pin.payload_sha256[i*2..i*2+2],16).unwrap());
                    let entry=&index.entries[pin.ordinal as usize];assert_eq!(entry.key,pin.key);
                    let raw=reader.read_pinned_resource(entry,expected,external_cas_assets::ReadLimits{max_resource_bytes:4*1024*1024},&cancel).unwrap();
                    snapshot.observe_casp(&pin,&raw,&cancel).unwrap();casps+=1;
                }
            }
        }
        assert_eq!(snapshot.category_for_tag(1529).unwrap(),111);assert_eq!(snapshot.category_for_tag(1530).unwrap(),111);assert_eq!(snapshot.category_for_tag(u32::MAX).unwrap(),65535);
        let definitions=crate::tag_definitions::TagDefinitionsSnapshot::load(&provider,&cancel).unwrap();
        let lookup_results=definitions.rows.iter().map(|row|serde_json::json!({"name":row.name,"tag":row.value,"category":snapshot.category_for_tag(row.value).unwrap()})).collect::<Vec<_>>();
        let report=serde_json::json!({"private":true,"rows":snapshot.rows.iter().map(|row|serde_json::json!({"name":row.name,"raw_value":row.raw_value,"value":row.value,"name_hash":row.name_hash})).collect::<Vec<_>>(),
            "bindings":snapshot.bindings.iter().map(|binding|serde_json::json!({"tag":binding.tag,"category":binding.category,"pin":binding.pin})).collect::<Vec<_>>(),"pins":snapshot.pins,"casp_sources":casps,"lookup_results":lookup_results,"scope":"explicit source declarations; no inferred tag-name prefix join or claim of complete live game cache","native_cache_miss":65535,"game_contacted":false});
        std::fs::write(output.join("receipt.json"),serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        // Retain the independently parsed small metadata resource for source ABI
        // analysis; the packet above never invents its meaning.
        let metadata=static_data::read(&index,ResourceKey::new(0x545ac67a,0x00057d11,0x789342920a45d3ef),&cancel).unwrap();
        std::fs::write(output.join("category-metadata.json"),serde_json::to_vec_pretty(&serde_json::json!({"pin":metadata.pin,"document":metadata.document})).unwrap()).unwrap();
    }
}
