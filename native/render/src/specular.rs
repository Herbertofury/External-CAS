// SPDX-License-Identifier: GPL-3.0-or-later
//! Source-backed candidate selection from explicit native feature lists.
use external_cas_shader::{
    FeatureInputs, FeatureLimits, Pass, PixelBindings, ShaderCode, ShaderLibrary, Stage,
    VertexBindings,
};
use std::sync::atomic::AtomicBool;

const PRECOMP_SHA256: &str = "62ffab0f85c3af8ace5a375c968216d1ada2b1c9c2d18f32aa4b25d250a0b101";
pub(crate) const VERTEX_SHA256: &str =
    "b71b3fb76adcae370667f73c6886cc5dc43b4a0b9022e87d5dd3bf09c518c8c4";
pub(crate) const PIXEL_SHA256: &str =
    "0a3cf947bb9f9cd0485443b6a1a29cedccc5f1697808e5b0579aff74d51de26e";
const SIM_SKIN_CAS: u32 = 0xdf0863b8;
const SPECULAR_MASK: u32 = 0x390;

pub struct SpecularCasCandidate {
    pub pass: Pass,
    pub vertex: ShaderCode,
    pub pixel: ShaderCode,
    pub vertex_bindings: VertexBindings,
    pub pixel_bindings: PixelBindings,
}

/// Runs the installed feature program, then returns the verified paired
/// color candidate only for its exact skinning, normal, specular and cubemap mask.
/// The caller supplies native renderer/material lists and actual stage-4 and
/// cubemap bindings. A different mask leaves this selector inapplicable.
pub fn select_cas_specular_candidate(
    library: &ShaderLibrary,
    features: FeatureInputs<'_>,
    cancel: &AtomicBool,
) -> Result<Option<SpecularCasCandidate>, String> {
    if library.pin.sha256 != PRECOMP_SHA256 {
        return Err("SimSkinCAS specular candidate requires the verified PRECOMP revision".into());
    }
    let named = library.named_set(155, cancel)?;
    if named.name_hash != SIM_SKIN_CAS || named.name != "SimSkinCAS" {
        return Err("Verified SimSkinCAS named shader set absent".into());
    }
    let outcome = named
        .feature_program(FeatureLimits::default(), cancel)?
        .evaluate(features, cancel)?;
    if outcome.mask != SPECULAR_MASK {
        return Ok(None);
    }
    let effect = library.effect(68962)?;
    if effect.shader_hash != SIM_SKIN_CAS
        || effect.raw_words[1] != outcome.mask
        || effect.raw_words[4] != 0x301
    {
        return Err("Verified SimSkinCAS specular effect differs from the source receipt".into());
    }
    let techniques = library.techniques(&effect, cancel)?;
    // The effect also has a vertex-only technique. Keep it distinct from the
    // source color technique; this selector owns no depth or render mode.
    let mut colors = techniques
        .iter()
        .filter(|technique| technique.raw_words[0] == 1203231173);
    let technique = colors
        .next()
        .ok_or("Verified SimSkinCAS color technique absent")?;
    if colors.next().is_some() {
        return Err("Verified SimSkinCAS color technique is ambiguous".into());
    }
    let [pass] = technique.passes.as_slice() else {
        return Err("Verified SimSkinCAS specular pass is ambiguous".into());
    };
    if pass.vertex_ref != 978 || pass.pixel_ref != 3073 || pass.compute_ref != 0 {
        return Err("Verified SimSkinCAS specular stage references differ".into());
    }
    let vertex = library.shader(Stage::Vertex, pass.vertex_ref, cancel)?;
    let pixel = library.shader(Stage::Pixel, pass.pixel_ref, cancel)?;
    if vertex.sha256 != VERTEX_SHA256 || pixel.sha256 != PIXEL_SHA256 {
        return Err("Verified SimSkinCAS specular stage bytes differ".into());
    }
    let vertex_bindings = library.vertex_bindings(pass.vertex_ref, cancel)?;
    if vertex_bindings.inputs != library.vertex_bindings(924, cancel)?.inputs {
        return Err("Verified SimSkinCAS specular vertex declaration differs from the normal skinning packet".into());
    }
    let pixel_bindings = library.pixel_bindings(pass.pixel_ref, cancel)?;
    let expected_textures = [
        0x4dc0c8bc, 0x5e2cc5b9, 0x69edec9e, 0x3c410f96, 0x6e56548a, 0xad528a60, 0xc094259f,
        0xe02df0f4,
    ];
    if !pixel_bindings
        .textures
        .iter()
        .map(|v| (v.slot, v.parameter.hash))
        .eq(expected_textures
            .into_iter()
            .enumerate()
            .map(|(slot, key)| (slot as u16, key)))
        || !pixel_bindings
            .sampler_references()
            .map(|v| (v.slot, v.state_ordinal))
            .eq([11, 11, 11, 20, 7, 7, 9, 10]
                .into_iter()
                .enumerate()
                .map(|(slot, key)| (slot as u16, key)))
    {
        return Err("Verified SimSkinCAS specular texture/sampler slots differ".into());
    }
    Ok(Some(SpecularCasCandidate {
        pass: pass.clone(),
        vertex,
        pixel,
        vertex_bindings,
        pixel_bindings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires authorized installed DX11 PRECOMP"]
    fn installed_feature_program_requires_both_specular_and_cube_bindings() {
        let cancel = AtomicBool::new(false);
        let path = std::path::PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_SHADER_SOURCE").expect("explicit installed PRECOMP"),
        );
        let library =
            ShaderLibrary::open(&path, external_cas_shader::Limits::default(), &cancel).unwrap();
        let select = |material_hashes| {
            select_cas_specular_candidate(
                &library,
                FeatureInputs {
                    renderer_ids: &[0, 1, 2, 3, 4, 5, 6],
                    material_hashes,
                    renderer_wildcard_if_empty: false,
                },
                &cancel,
            )
            .unwrap()
        };
        let candidate = select(&[0x6e56548a, 0xad528a60, 0xc094259f, 0xdd3d121e]).unwrap();
        assert_eq!(
            (candidate.pass.vertex_ref, candidate.pass.pixel_ref),
            (978, 3073)
        );
        assert!(select(&[0x6e56548a, 0xad528a60, 0xdd3d121e]).is_none());
        assert!(select(&[0x6e56548a, 0xc094259f, 0xdd3d121e]).is_none());
        assert!(select(&[0xad528a60, 0xc094259f, 0xdd3d121e]).is_none());
    }
}
