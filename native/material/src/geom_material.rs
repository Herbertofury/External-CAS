// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded GEOM MTNF observations. Framing follows pinned s4pi ShaderData.
//! Normal/emission indices follow SimRipper GEOM.MTNF; the specular index is
//! observed in the installed SimSkin GEOM records.
use external_cas_assets::{CasPart, Geometry, ResourceKey};

#[derive(Clone, Copy, Debug)]
pub struct NormalBinding {
    pub key: ResourceKey,
    pub uv_transform: [f32; 4],
    pub scale: f32,
}

/// The preview uses the SimSkin sample convention only where the CASP and
/// GEOM declare the same normal map. An absent or conflicting declaration
/// does not select a different source plane.
pub fn preview_normal_binding(
    geom: &Geometry,
    casp: &CasPart,
    species: Option<u32>,
) -> Result<Option<NormalBinding>, String> {
    use crate::shader::{SIMSKIN_CAS, cas_family_alias_for_source, normal_uv_default_for_source_context};
    let Some(key) = casp.normal.filter(|key| !key.is_empty()) else { return Ok(None) };
    if cas_family_alias_for_source(geom.shader) != Some(SIMSKIN_CAS) || geom.material.is_empty() {
        return Ok(None);
    }
    let material = GeomMaterial::parse(&geom.material)?;
    let Some(mesh_key) = material.reference_texture_key(0x6e56548a, &geom.references)? else {
        return Ok(None);
    };
    if mesh_key != key {
        return Err("GEOM and CASP normal declarations disagree".into());
    }
    let Some(scale) = material.float_values(0x3c45e334)? else {
        return Err("NormalMapScale missing from GEOM material".into());
    };
    let [scale] = scale.as_slice() else {
        return Err("NormalMapScale is not scalar".into());
    };
    let uv_transform = if let Some(values) = material.float_values(0x5844e532)? {
        values.try_into().map_err(|_| "NormalMapTransformOverride must have four components")?
    } else {
        let species = species.ok_or("Normal map UV context lacks native species")?;
        let shared_uv = casp.effective_shared_uv_body_type().ok_or("Normal map UV context lacks SharedUVSpace")?;
        let body_type = i32::try_from(casp.body_type).map_err(|_| "Normal map BodyType is outside the source domain")?;
        normal_uv_default_for_source_context(species, body_type, shared_uv)
            .unwrap_or([0., 0., 1., 1.])
    };
    Ok(Some(NormalBinding { key, uv_transform, scale: *scale }))
}

/// First mip, with the original encoded blue/alpha values preserved.
pub fn decode_preview_normal(
    source: std::sync::Arc<external_cas_character::ResourceObservation>,
    remaining_bytes: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<crate::Pixels, String> {
    let raw = source.bytes.as_deref().ok_or("Normal map payload unavailable")?;
    if raw.get(..4) != Some(b"DDS ") || !matches!(raw.get(84..88), Some(b"DST5" | b"DXT5")) {
        return Err("Normal map encoding outside the qualified DDS BC3 path".into());
    }
    let decoded = crate::character_inputs::decode_source(source, remaining_bytes, cancel)?;
    Ok(decoded.pixels)
}
#[derive(Clone,Debug)]
pub struct GeomMaterialParameter {pub hash:u32,pub data_type:u32,pub count:u32,pub offset:u32,pub words:Vec<u32>}
#[derive(Clone,Debug)]
pub struct GeomMaterial {pub magic:[u8;4],pub marker:u32,pub declared_data_length:u32,pub parameters:Vec<GeomMaterialParameter>,pub original:Vec<u8>,pub issues:Vec<String>}
impl GeomMaterial {
    pub fn parse(bytes:&[u8])->Result<Self,String>{
        if bytes.len()<16||bytes.len()>1024*1024{return Err("Bounded MTNF input extent".into())}
        let word=|at:usize|->Result<u32,String>{Ok(u32::from_le_bytes(bytes.get(at..at+4).ok_or("Truncated MTNF word")?.try_into().unwrap()))};
        let magic=bytes[..4].try_into().unwrap();if !matches!(&magic,b"MTNF"|b"MTRL"){return Err("Unsupported GEOM material magic".into())}
        let marker=word(4)?;let declared_data_length=word(8)?;let count=word(12)?as usize;
        if count>1024{return Err("MTNF parameter-count budget".into())}
        let start=16+count*16;let end=start.checked_add(declared_data_length as usize).ok_or("MTNF data extent overflow")?;if end>bytes.len(){return Err("Truncated MTNF declared data".into())}
        let mut parameters=vec![];let mut issues=vec![];let mut declared_words=0usize;
        for index in 0..count {
            let at=16+index*16;let hash=word(at)?;let data_type=word(at+4)?;let count=word(at+8)?;let offset=word(at+12)?;
            let length=(count as usize).checked_mul(4).ok_or("MTNF parameter extent overflow")?;let to=(offset as usize).checked_add(length).ok_or("MTNF parameter offset overflow")?;
            if (offset as usize)<start||to>end{return Err("MTNF parameter pointer outside declared data".into())}
            let words=bytes[offset as usize..to].chunks_exact(4).map(|b|u32::from_le_bytes(b.try_into().unwrap())).collect();declared_words=declared_words.checked_add(count as usize).ok_or("MTNF parameter count overflow")?;
            if !matches!(data_type,1|2|4|0x10004){issues.push(format!("Parameter {hash:08X} has opaque type {data_type:08X}"))}
            parameters.push(GeomMaterialParameter{hash,data_type,count,offset,words});
        }
        if declared_words.checked_mul(4)!=Some(declared_data_length as usize){issues.push("Declared data length differs from sum of parameter words; all original framing retained".into())}
        if end!=bytes.len(){issues.push("Trailing material bytes retained".into())}
        let mut seen=std::collections::BTreeSet::new();for parameter in &parameters{if !seen.insert(parameter.hash){issues.push(format!("Duplicate parameter {:08X} retained; typed lookup is ambiguous",parameter.hash))}}
        Ok(Self{magic,marker,declared_data_length,parameters,original:bytes.to_vec(),issues})
    }
    pub fn unique_parameter(&self,hash:u32)->Result<Option<&GeomMaterialParameter>,String>{let mut matching=self.parameters.iter().filter(|p|p.hash==hash);let value=matching.next();if matching.next().is_some(){return Err(format!("Duplicate material parameter {hash:08X}"))}Ok(value)}
    /// Stored float values only. Missing parameters stay None; no shader
    /// default, UV transform or color-space conversion is synthesized.
    pub fn float_values(&self,hash:u32)->Result<Option<Vec<f32>>,String>{
        let Some(parameter)=self.unique_parameter(hash)? else{return Ok(None)};
        if parameter.data_type!=1||!(1..=4).contains(&parameter.count){return Err(format!("Parameter {hash:08X} does not have qualified float framing"))}
        let values=parameter.words.iter().copied().map(f32::from_bits).collect::<Vec<_>>();if values.iter().any(|v|!v.is_finite()){return Err(format!("Parameter {hash:08X} contains nonfinite float data; raw bits retained"))}Ok(Some(values))
    }
    /// The known GEOM texture parameters carry indexed TGI references. The
    /// specular field is an authored GEOM observation, separate from the CASP
    /// image and the completed native stage-4 sampler binding.
    pub fn reference_texture_key(&self,hash:u32,references:&[ResourceKey])->Result<Option<ResourceKey>,String>{
        if ![0x6e56548a,0xf303d152,0xad528a60].contains(&hash){return Err("No proven GEOM indexed texture field for requested parameter".into())}
        let Some(parameter)=self.unique_parameter(hash)? else{return Ok(None)};
        let indexed_type = parameter.data_type == 0x10004 || (hash != 0xad528a60 && parameter.data_type == 4);
        if !indexed_type||parameter.count!=4||parameter.words[1..].iter().any(|v|*v!=0){return Err("GEOM texture-index framing is unqualified".into())}
        let index=parameter.words[0]as usize;let key=*references.get(index).ok_or("GEOM source-tool texture index outside TGI list")?;if key.is_empty(){return Ok(None)}Ok(Some(key))
    }
}
#[cfg(test)]mod tests{
    use super::*;
    fn fixture()->Vec<u8>{let mut bytes=Vec::from(*b"MTNF");for v in [0u32,20,2,0x6e56548a,0x10004,4,48,0x3c45e334,1,1,64,1,0,0,0,0x3f800000]{bytes.extend(v.to_le_bytes())}bytes}
    #[test]fn material_offsets_raw_bits_unknowns_and_all_prefixes(){
        let bytes=fixture();let material=GeomMaterial::parse(&bytes).unwrap();assert_eq!(material.original,bytes);assert_eq!(material.float_values(0x3c45e334).unwrap(),Some(vec![1.]));let keys=[ResourceKey::new(1,0,1),ResourceKey::new(2,0,2)];assert_eq!(material.reference_texture_key(0x6e56548a,&keys).unwrap(),Some(keys[1]));
        for prefix in 0..bytes.len(){assert!(GeomMaterial::parse(&bytes[..prefix]).is_err(),"prefix{prefix}")}
        let mut bad=bytes.clone();bad[28..32].copy_from_slice(&4u32.to_le_bytes());assert!(GeomMaterial::parse(&bad).is_err());
        let mut nan=bytes.clone();nan[64..68].copy_from_slice(&0x7fc01234u32.to_le_bytes());let material=GeomMaterial::parse(&nan).unwrap();assert_eq!(material.original,nan);assert!(material.float_values(0x3c45e334).is_err());
        let mut unknown=bytes;unknown[20..24].copy_from_slice(&0xdeadbeefu32.to_le_bytes());let material=GeomMaterial::parse(&unknown).unwrap();assert!(!material.issues.is_empty());assert!(material.reference_texture_key(0x6e56548a,&keys).is_err());
    }
    #[test]fn duplicate_hashes_and_inline_key_ambiguity_are_not_arbitrarily_resolved(){
        let mut bytes=fixture();bytes[32..36].copy_from_slice(&0x6e56548au32.to_le_bytes());let material=GeomMaterial::parse(&bytes).unwrap();assert!(material.unique_parameter(0x6e56548a).is_err());assert_eq!(material.parameters.len(),2);
        let mut bytes=fixture();bytes[52..56].copy_from_slice(&123u32.to_le_bytes());let material=GeomMaterial::parse(&bytes).unwrap();assert!(material.reference_texture_key(0x6e56548a,&[ResourceKey::new(1,2,3),ResourceKey::new(4,5,6)]).is_err());
    }

    #[test]
    #[ignore = "requires the authorized installed QA17 CAS sources"]
    fn installed_qa17_shirt_normal_matches_casp_geom_and_source_basis() {
        use external_cas_assets::{PackageIndex, ReadLimits};
        use external_cas_character::ResourceObservation;
        use sha2::{Digest, Sha256};
        use std::{path::PathBuf, sync::{Arc, atomic::AtomicBool}};

        let root = PathBuf::from(std::env::var_os("CAS_QA17_GAME_ROOT").expect("authorized game root"));
        let casp_provider = PackageIndex::open(root.join("Data/Simulation/SimulationPreload.package")).unwrap();
        let geom_provider = PackageIndex::open(root.join("Data/Client/ClientDeltaBuild0.package")).unwrap();
        let normal_provider = PackageIndex::open(root.join("Data/Client/ClientFullBuild6.package")).unwrap();
        let read = |provider: &PackageIndex, key| {
            let entries = provider.matching(key).collect::<Vec<_>>();
            assert_eq!(entries.len(), 1, "{key}");
            provider.read_resource(entries[0], ReadLimits::default()).unwrap()
        };
        let casp = CasPart::parse(&read(&casp_provider, ResourceKey::new(0x034aeecb, 0, 0x5dba))).unwrap();
        let expected = ResourceKey::new(0x00b2d882, 0, 0xce1a9dc301aac2ce);
        assert_eq!(casp.normal, Some(expected));
        let specular_casp = ResourceKey::new(0xba856c78, 0, 0xce1a9dc301aac2d3);
        let specular_geom = ResourceKey::new(0x00b2d882, 0, 0xce1a9dc301aac2d3);
        assert_eq!(casp.specular, Some(specular_casp));
        let mut tangent_count = 0;
        for key in &casp.lod0_meshes {
            let geom = Geometry::parse(&read(&geom_provider, *key)).unwrap();
            assert!(geom.vertices.iter().all(|v| v.tangent.is_some()));
            tangent_count += geom.vertices.len();
            let binding = preview_normal_binding(&geom, &casp, Some(1)).unwrap().unwrap();
            assert_eq!(binding.key, expected);
            assert_eq!(binding.uv_transform, [0., 0.5, 1., 2.]);
            assert_eq!(binding.scale, 1.);
            let material = GeomMaterial::parse(&geom.material).unwrap();
            assert_eq!(material.reference_texture_key(0xad528a60, &geom.references).unwrap(), Some(specular_geom));
        }
        assert_eq!((casp.lod0_meshes.len(), tangent_count), (3, 2028));
        let raw = read(&normal_provider, expected);
        let hash = Sha256::digest(&raw);
        assert_eq!(format!("{hash:x}"), "ec838607aca14a464968634d417de527679d75ea0bd8d7d80743161f05101763");
        let source = Arc::new(ResourceObservation {
            key: expected, candidates: vec![], selected: None, selection: "explicit installed test".into(),
            effective_policy: None, payload_sha256: Some(hash.into()), bytes: Some(raw.into()), error: None,
        });
        let cancel = AtomicBool::new(false);
        let bytes = 1024 * 1024 * 4;
        assert!(decode_preview_normal(source.clone(), bytes - 1, &cancel).is_err());
        let pixels = decode_preview_normal(source, bytes, &cancel).unwrap();
        assert_eq!((pixels.width, pixels.height), (1024, 1024));
        assert!(pixels.rgba.chunks_exact(4).any(|texel| {
            let encoded = std::array::from_fn(|i| f32::from(texel[i]) / 255.);
            let mapped = crate::shader::simskin_candidate_normal(encoded, [0., 0., 1.], [1., 0., 0.], -1., 1.).unwrap();
            mapped[2] < 0.95
        }));
        let specular = read(&normal_provider, specular_casp);
        assert_eq!(format!("{:x}", Sha256::digest(&specular)), "eedc8cb1ae950181ad55460362b7900434fa163dfad2598f26e090b3581875c6");
        assert_eq!(&specular[..8], b"DXT5RLES");
        let (specular_plane, layout) = crate::texture::decode_rles_input(&specular, 1024 * 1024).unwrap();
        assert_eq!((specular_plane.width, specular_plane.height), (512, 1024));
        let direct_specular_sample = (516 * 512 + 268) * 4;
        assert_eq!(&specular_plane.rgba[direct_specular_sample..direct_specular_sample + 4], &[0, 0, 2, 2]);
        assert_eq!(
            layout.iter().flat_map(|mip| &mip.auxiliary_runs).map(|run| run.block_count).sum::<u32>(),
            1150,
        );
        for provider in [casp_provider, geom_provider, normal_provider] {
            provider.revalidate(&cancel).unwrap();
        }
        eprintln!("{expected}: 3 bindings, {tangent_count} tangents, 1024x1024 BC3 mip, rgba SHA256 {:x}", Sha256::digest(&pixels.rgba));
    }
}
