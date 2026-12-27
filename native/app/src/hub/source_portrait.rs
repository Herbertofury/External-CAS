//! Original CAS portrait delivery from the editor's existing isolated GPU pass.
//! Only worker-completed frames are accepted. An old SQLite thumbnail, a
//! household cover or a catalog image cannot stand in for the current Sim.
use super::portrait_cache::VerifiedSimFrame;
use crate::{character_view::Identity, library::SourcePin as InputPin};
use external_cas_fidelity::installed::SourcePin;
use external_cas_source_ui::{PortraitLayer, PortraitLease, PortraitRequest, ResolvedStaticImage};
use image::{ImageBuffer, ImageEncoder, Rgba, codecs::png::PngEncoder};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

pub(crate) struct Portrait {
    pub(crate) identity: Identity,
    digest: [u8; 32],
    images: [Arc<ResolvedStaticImage>; 3],
}

fn scale(pixels: &image::RgbaImage, side: u32) -> Result<Arc<[u8]>, String> {
    // Resample in premultiplied linear light so the clear background never
    // bleeds black pixels into the silhouette.
    let source = ImageBuffer::from_fn(pixels.width(), pixels.height(), |x, y| {
        let p = pixels.get_pixel(x, y);
        let alpha = f32::from(p[3]) / 255.;
        let linear = |v| super::portrait_cache::srgb_to_linear(v) * alpha;
        Rgba([linear(p[0]), linear(p[1]), linear(p[2]), alpha])
    });
    let scaled =
        image::imageops::resize(&source, side, side, image::imageops::FilterType::Triangle);
    let mut data = Vec::with_capacity(side as usize * side as usize * 4);
    for pixel in scaled.pixels() {
        let alpha = pixel[3].clamp(0., 1.);
        if alpha <= 0. {
            data.extend([0u8; 4]);
            continue;
        }
        data.extend(
            pixel.0[..3]
                .iter()
                .map(|c| super::portrait_cache::linear_to_srgb((*c / alpha).clamp(0., 1.))),
        );
        data.push((alpha * 255.).round() as u8);
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&data, side, side, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(png.into())
}

impl Portrait {
    pub(crate) fn from_render(
        frame: &VerifiedSimFrame,
        identity: Identity,
        pins: Vec<InputPin>,
    ) -> Result<Self, String> {
        let (digest, png) = frame.verified_image(&identity)?;
        if pins.is_empty() || pins.len() > 4096 {
            return Err("Missing or oversized portrait source list".into());
        }
        let pins = pins
            .into_iter()
            .map(|pin| {
                Ok(SourcePin {
                    key: pin
                        .key
                        .parse()
                        .map_err(|_| "Malformed portrait resource key")?,
                    provider_path: pin.provider_path,
                    ordinal: pin.ordinal,
                    index_sha256: pin.index_sha256,
                    payload_sha256: pin.payload_sha256,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let rgba = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?
            .to_rgba8();
        if rgba.dimensions() != (256, 256) {
            return Err("Unexpected portrait resolution".into());
        }
        let item = |encoded_png| {
            Arc::new(ResolvedStaticImage {
                encoded_png,
                pins: pins.clone(),
            })
        };
        let images = [
            item(scale(&rgba, 64)?),
            item(scale(&rgba, 128)?),
            item(Arc::from(png)),
        ];
        Ok(Self {
            identity,
            digest,
            images,
        })
    }
}

struct Active {
    portrait: Arc<Portrait>,
    revision: u64,
    obsolete: Arc<AtomicBool>,
}
impl Drop for Active {
    fn drop(&mut self) {
        self.obsolete.store(true, Ordering::Release);
    }
}
#[derive(Default)]
pub(crate) struct Provider(RwLock<Option<Active>>);
impl Provider {
    pub(crate) fn clear(&self) {
        self.0
            .write()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
    }
    pub(crate) fn bind(&self, portrait: Arc<Portrait>, revision: u64) -> Result<(), String> {
        if revision == 0 {
            return Err("A verified editor revision is required".into());
        }
        let mut slot = self.0.write().map_err(|_| "Portrait scope unavailable")?;
        *slot = Some(Active {
            portrait,
            revision,
            obsolete: Arc::new(AtomicBool::new(false)),
        });
        Ok(())
    }
    pub(crate) fn current(&self) -> Option<u64> {
        self.0.read().ok()?.as_ref().map(|entry| entry.revision)
    }
    pub(crate) fn lease(&self, request: PortraitRequest) -> Result<PortraitLease, String> {
        let locked = self.0.read().map_err(|_| "Portrait scope unavailable")?;
        let bound = locked
            .as_ref()
            .ok_or("Current portrait has not finished rendering")?;
        let source = &bound.portrait;
        if request.sim_id != source.identity.sim_id
            || request.layer != PortraitLayer::Base
            || source.identity.preview_color.is_some()
            || source.identity.form.is_some()
        {
            return Err("The portrait request does not match the presented form".into());
        }
        let index = match request.side() {
            Some(64) => 0,
            Some(128) => 1,
            Some(256) => 2,
            _ => return Err("Requested portrait size exceeds the rendered source".into()),
        };
        Ok(PortraitLease {
            request,
            revision: bound.revision,
            native_sha256: source.digest,
            obsolete: bound.obsolete.clone(),
            image: source.images[index].clone(),
        })
    }
}
