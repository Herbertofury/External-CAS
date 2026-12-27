// SPDX-License-Identifier: GPL-3.0-or-later
//! Packed material cubemap observed in the installed client. Runtime
//! CubeMapTex selection still requires an observed scene/material binding.
use external_cas_assets::{Catalog, ReadLimits, ResourceKey};
use external_cas_character::{ResourceObservation, ResourceResolver};
use external_cas_scene::ScopePolicy;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Lowercase FNV1 of the installed client literal `TmpSimCubeMap_c`.
pub const SIM_CUBE_KEY: ResourceKey = ResourceKey::new(0x00b2d882, 0, 0xfbfa2299b8a3b92e);

#[derive(Clone, Debug)]
pub struct SpecularCubeSource {
    source: Arc<ResourceObservation>,
    edge: u32,
    bytes_per_face: usize,
}

impl SpecularCubeSource {
    pub fn source(&self) -> &Arc<ResourceObservation> {
        &self.source
    }

    pub fn edge(&self) -> u32 {
        self.edge
    }

    /// Original compressed storage in DDS face order (+X, -X, +Y, -Y, +Z, -Z).
    pub fn bc1_faces(&self) -> Result<[&[u8]; 6], String> {
        let raw = self
            .source
            .bytes
            .as_deref()
            .ok_or("Specular cube source unavailable")?;
        let (edge, bytes_per_face) = bc1_cube_layout(raw)?;
        if edge != self.edge || bytes_per_face != self.bytes_per_face {
            return Err("Specular cube source extent differs from its observation".into());
        }
        Ok(std::array::from_fn(|face| {
            let start = 128 + face * bytes_per_face;
            &raw[start..start + bytes_per_face]
        }))
    }
}

fn bc1_cube_layout(raw: &[u8]) -> Result<(u32, usize), String> {
    const DDS_HEADER_BYTES: usize = 128;
    const ALL_CUBE_FACES: u32 = 0x0000_fe00;
    const TEXTURE_CAP: u32 = 0x0000_1000;
    if raw.get(..4) != Some(b"DDS ") || raw.len() < DDS_HEADER_BYTES {
        return Err("Specular cube requires a complete legacy DDS header".into());
    }
    let word = |at| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
    let width = word(16);
    let height = word(12);
    if word(4) != 124
        || word(76) != 32
        || word(80) != 4
        || raw.get(84..88) != Some(b"DXT1")
        || word(108) & TEXTURE_CAP == 0
        || word(112) != ALL_CUBE_FACES
        || word(24) > 1
        || word(28) > 1
        || width != height
        || !(4..=4096).contains(&width)
        || !width.is_power_of_two()
    {
        return Err("Specular cube requires six square single-mip BC1 faces".into());
    }
    let blocks = (width / 4) as usize;
    let bytes_per_face = blocks * blocks * 8;
    if raw.len() != DDS_HEADER_BYTES + 6 * bytes_per_face {
        return Err("Specular cube DDS does not contain exact face extents".into());
    }
    Ok((width, bytes_per_face))
}

/// Resolves the authored cubemap TGI in the caller's existing source scope.
/// This does not choose it for a runtime scene or assign an SRV color space.
pub fn resolve_sim_cube_source<'a>(
    catalog: &'a Catalog,
    policy: Option<&ScopePolicy<'a>>,
    cancel: &AtomicBool,
) -> Result<SpecularCubeSource, String> {
    resolve_sim_cube_source_with_budget(catalog, policy, 16 * 1024 * 1024, cancel)
}

pub(crate) fn resolve_sim_cube_source_with_budget<'a>(
    catalog: &'a Catalog,
    policy: Option<&ScopePolicy<'a>>,
    source_budget: u64,
    cancel: &AtomicBool,
) -> Result<SpecularCubeSource, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Specular cube resolution cancelled".into());
    }
    let choices = BTreeMap::new();
    let budget = source_budget.min(16 * 1024 * 1024);
    let mut resolver = ResourceResolver::new(
        catalog,
        policy,
        &choices,
        ReadLimits {
            max_resource_bytes: budget,
        },
        budget,
        cancel,
    );
    let source = resolver.get(SIM_CUBE_KEY);
    let raw = source.bytes.as_deref().ok_or_else(|| {
        source
            .error
            .clone()
            .unwrap_or_else(|| "Installed specular cube unresolved".into())
    })?;
    let (edge, bytes_per_face) = bc1_cube_layout(raw)?;
    Ok(SpecularCubeSource {
        source,
        edge,
        bytes_per_face,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_assets::PackageIndex;
    use sha2::{Digest, Sha256};

    #[test]
    fn cube_layout_requires_all_faces_and_exact_extent() {
        let mut raw = vec![0; 128 + 6 * 8];
        raw[..4].copy_from_slice(b"DDS ");
        for (at, word) in [
            (4, 124u32),
            (12, 4),
            (16, 4),
            (76, 32),
            (80, 4),
            (108, 0x1000),
            (112, 0xfe00),
        ] {
            raw[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        raw[84..88].copy_from_slice(b"DXT1");
        assert_eq!(bc1_cube_layout(&raw).unwrap(), (4, 8));
        for length in 0..raw.len() {
            assert!(bc1_cube_layout(&raw[..length]).is_err());
        }
        raw[112..116].copy_from_slice(&0x7e00u32.to_le_bytes());
        assert!(bc1_cube_layout(&raw).is_err());
    }

    #[test]
    #[ignore = "requires the authorized installed base-client sources"]
    fn installed_sim_cube_has_six_pinned_bc1_faces() {
        let root = std::path::PathBuf::from(
            std::env::var_os("CAS_QA17_GAME_ROOT").expect("authorized game root"),
        );
        let path = root.join("Data/Client/ClientFullBuild7.package");
        let cancel = AtomicBool::new(false);
        let catalog = Catalog::scan_roots(&[path.clone()], &cancel, |_| {}).unwrap();
        let cube = resolve_sim_cube_source(&catalog, None, &cancel).unwrap();
        let payload = cube.source().bytes.as_deref().unwrap();
        assert_eq!(cube.edge(), 128);
        let faces = cube.bc1_faces().unwrap();
        assert_eq!(faces.map(|face| face.len()), [8192; 6]);
        assert_eq!(
            format!("{:x}", Sha256::digest(payload)),
            "839d390f674befb5279a1e94572bc0831a0a040e7e88d323a083e8d06b4f067e"
        );
        let unique: std::collections::BTreeSet<_> =
            faces.iter().map(|face| Sha256::digest(face)).collect();
        assert_eq!(unique.len(), 6);
        PackageIndex::open(&path)
            .unwrap()
            .revalidate(&cancel)
            .unwrap();
        eprintln!("{SIM_CUBE_KEY}: six distinct BC1 faces, each 8192 bytes");
    }
}
