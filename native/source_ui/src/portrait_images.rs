// SPDX-License-Identifier: GPL-3.0-or-later
//! Only a previously rendered portrait of this editor selection can be served.
//! Never use a Sim ID as a filesystem name, network location, or DDS key.
use crate::{ResolvedStaticImage, StaticImageRequest};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PortraitLayer {
    Base,
    Alternate,
    Baby,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PortraitSize {
    Small,
    Medium,
    Large,
    ExtraLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PortraitRequest {
    pub sim_id: u64,
    pub layer: PortraitLayer,
    pub size: PortraitSize,
    pub request_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImageRequest {
    Static(StaticImageRequest),
    Portrait(PortraitRequest),
}

fn decimal(value: &str) -> Result<u64, String> {
    if value.is_empty()
        || value.len() > 20
        || (value.len() > 1 && value.starts_with('0'))
        || !value.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Noncanonical portrait identifier".into());
    }
    value
        .parse()
        .map_err(|_| "Portrait identifier exceeds UInt64".into())
}
impl PortraitRequest {
    pub fn parse(raw: &str) -> Result<Self, String> {
        // ImageUtils.CreateSimImageUrl, LoadSimThumbnail and CreateBabyImageUrl.
        // CAS uses the default pose (signed -1 selects 0), current outfit and
        // an optional alternate layer. Other thumbnail families stay distinct.
        let (route, id) = raw
            .split_once("?rid=")
            .ok_or("A portrait needs its asset loader correlation")?;
        let (item, layer) = if let Some(baby) = route.strip_prefix("img://thumbs/babies/") {
            (baby, PortraitLayer::Baby)
        } else {
            let item = route
                .strip_prefix("img://thumbs/sims/p_")
                .ok_or("Unknown portrait family")?;
            if let Some(base) = item.strip_suffix("_0_c_o") {
                (base, PortraitLayer::Alternate)
            } else {
                (
                    item.strip_suffix("_0_c")
                        .ok_or("Unqualified portrait pose or outfit")?,
                    PortraitLayer::Base,
                )
            }
        };
        let (sim, size) = item.split_once('_').ok_or("Missing portrait size")?;
        let size = match size {
            "s" => PortraitSize::Small,
            "m" => PortraitSize::Medium,
            "l" => PortraitSize::Large,
            "x" => PortraitSize::ExtraLarge,
            _ => return Err("Unknown portrait size".into()),
        };
        let sim_id = decimal(sim)?;
        if sim_id == 0 {
            return Err("A portrait requires an actual Sim".into());
        }
        Ok(Self {
            sim_id,
            layer,
            size,
            request_id: decimal(id)?,
        })
    }
    pub fn side(&self) -> Option<u32> {
        use PortraitSize::*;
        // ImageUtils.BuildSimThumbnailSizeMaps defines three widths per family.
        match (self.layer, self.size) {
            (_, ExtraLarge) => None,
            (PortraitLayer::Baby, Small) => Some(32),
            (PortraitLayer::Baby, Medium) => Some(64),
            (PortraitLayer::Baby, Large) => Some(78),
            (_, Small) => Some(64),
            (_, Medium) => Some(128),
            (_, Large) => Some(256),
        }
    }
}
impl ImageRequest {
    pub fn parse(url: &str) -> Result<Self, String> {
        if url.starts_with("img://thumbs/") {
            PortraitRequest::parse(url).map(Self::Portrait)
        } else {
            StaticImageRequest::parse(url).map(Self::Static)
        }
    }
    pub fn correlated(&self) -> bool {
        !matches!(self,Self::Static(req) if req.request_id.is_none())
    }
}

pub struct PortraitLease {
    pub request: PortraitRequest,
    pub revision: u64,
    pub native_sha256: [u8; 32],
    pub obsolete: Arc<AtomicBool>,
    pub image: Arc<ResolvedStaticImage>,
}
impl PortraitLease {
    pub(crate) fn validate(&self, request: PortraitRequest) -> Result<(), String> {
        if self.obsolete.load(Ordering::Acquire)
            || request != self.request
            || self.revision == 0
            || self.native_sha256 == [0; 32]
        {
            return Err("The portrait belongs to another editor selection".into());
        }
        self.image.validate()?;
        let size = request
            .side()
            .ok_or("No qualified image size for this portrait")?
            .to_be_bytes();
        if self.image.encoded_png[16..20] != size || self.image.encoded_png[20..24] != size {
            return Err("Portrait resolution differs from the requested size".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correlate_by_family_sim_layer_and_size_without_rounding() {
        let mut seen = std::collections::BTreeSet::new();
        for (prefix, suffix, layer, sides) in [
            ("sims/p_", "_0_c", PortraitLayer::Base, [64, 128, 256]),
            (
                "sims/p_",
                "_0_c_o",
                PortraitLayer::Alternate,
                [64, 128, 256],
            ),
            ("babies/", "", PortraitLayer::Baby, [32, 64, 78]),
        ] {
            for (token, side) in ["s", "m", "l"].into_iter().zip(sides) {
                let uri = format!("img://thumbs/{prefix}{}_{token}{suffix}?rid=2", u64::MAX);
                let req = PortraitRequest::parse(&uri).unwrap();
                assert_eq!(
                    (req.sim_id, req.layer, req.side()),
                    (u64::MAX, layer, Some(side))
                );
                assert!(seen.insert(ImageRequest::parse(&uri).unwrap()));
                assert!(StaticImageRequest::parse(&uri).is_err());
            }
        }
        assert!(seen.insert(ImageRequest::parse("img://18446744073709551615?rid=2").unwrap()));
    }
    #[test]
    fn no_unknown_poses_traversal_duplicate_correlations_or_implicit_casts() {
        for tail in [
            "0_s_0_c?rid=1",
            "1_x_255_c?rid=1",
            "18446744073709551616_l_0_c?rid=0",
            "01_s_0_c?rid=1",
            "9_m_0_e?rid=1",
            "8_s_0_c",
            "1_s_0_c?rid=1&rid=2",
            "%31_s_0_c?rid=2",
            "../p_1_s_0_c?rid=2",
            "1_s_0_c?rid=+1",
            "1_l_0_c?rid=1#x",
        ] {
            assert!(
                ImageRequest::parse(&format!("img://thumbs/sims/p_{tail}")).is_err(),
                "{tail}"
            );
        }
    }
}
