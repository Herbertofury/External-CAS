use crate::{CaptureSettings, Dimensions, FrameRate, Motion, Result};
use external_cas_tray::CaptureKind;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSample {
    pub yaw_turns: f64,
    pub time_seconds: f64,
    /// 0 is full body; 1 is the renderer's upper-body portrait composition.
    pub portrait_amount: f32,
    pub animate: bool,
}

pub fn still_sample(kind: CaptureKind) -> Result<FrameSample> {
    let (yaw, portrait) = match kind {
        CaptureKind::Hero => (0.06, 0.),
        CaptureKind::Front | CaptureKind::Transparent => (0., 0.),
        CaptureKind::ThreeQuarter => (0.125, 0.),
        CaptureKind::Side => (0.25, 0.),
        CaptureKind::Back => (0.5, 0.),
        CaptureKind::Portrait => (0.02, 1.),
        _ => return Err("A motion output is not a still camera".into()),
    };
    Ok(FrameSample {
        yaw_turns: yaw,
        time_seconds: 0.,
        portrait_amount: portrait,
        animate: false,
    })
}

/// Orbit excludes the duplicate 360-degree endpoint; pan includes its end framing.
pub fn motion_sample(
    motion: Motion,
    index: u32,
    count: u32,
    rate: FrameRate,
    settings: &CaptureSettings,
) -> Result<FrameSample> {
    rate.validate()?;
    if count < 2 || index >= count {
        return Err("Invalid integer motion frame".into());
    }
    let seconds = rate.seconds(index.into());
    let phase = f64::from(index) / f64::from(count);
    let pan = f64::from(index) / f64::from(count - 1);
    let eased = pan * pan * (3. - 2. * pan);
    let (yaw_turns, portrait_amount, animate) = match motion {
        Motion::Standing => (0.06, 0., settings.animate_standing),
        Motion::Turntable => (phase, 0., settings.animate_turntable),
        Motion::Cinematic => (
            -0.10 + 0.20 * eased,
            (1. - eased) as f32,
            settings.animate_cinematic,
        ),
    };
    Ok(FrameSample {
        yaw_turns,
        time_seconds: if animate { seconds } else { 0. },
        portrait_amount,
        animate,
    })
}

pub fn resize_rgba(bytes: &[u8], from: Dimensions, to: Dimensions) -> Result<Vec<u8>> {
    if bytes.len() != from.rgba_len()? {
        return Err("Renderer returned a truncated RGBA frame".into());
    }
    if from == to {
        return Ok(bytes.to_vec());
    }
    to.rgba_len()?;
    let image = image::RgbaImage::from_raw(from.width, from.height, bytes.to_vec())
        .ok_or("Invalid RGBA extent")?;
    Ok(image::imageops::resize(
        &image,
        to.width,
        to.height,
        image::imageops::FilterType::Lanczos3,
    )
    .into_raw())
}

/// Dissolve in linear light; gamma-space interpolation visibly darkens transitions.
pub fn dissolve_rgba(left: &[u8], right: &[u8], alpha: f32) -> Result<Vec<u8>> {
    if left.len() != right.len()
        || left.len() % 4 != 0
        || !alpha.is_finite()
        || !(0. ..=1.).contains(&alpha)
    {
        return Err("Invalid dissolve inputs".into());
    }
    let linear = |v: u8| {
        let s = f32::from(v) / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    let srgb = |v: f32| {
        let s = if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        };
        (s * 255.).round().clamp(0., 255.) as u8
    };
    Ok(left
        .iter()
        .zip(right)
        .enumerate()
        .map(|(i, (&a, &b))| {
            if i % 4 == 3 {
                (f32::from(a) * (1. - alpha) + f32::from(b) * alpha).round() as u8
            } else {
                srgb(linear(a) * (1. - alpha) + linear(b) * alpha)
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orbit_is_exactly_one_loop_and_pan_reaches_both_ends() {
        let options = CaptureSettings::default();
        let n = options.frame_count(Motion::Turntable).unwrap();
        assert_eq!(n, 480);
        let first = motion_sample(Motion::Turntable, 0, n, options.fps, &options).unwrap();
        let last = motion_sample(Motion::Turntable, n - 1, n, options.fps, &options).unwrap();
        assert_eq!(first.yaw_turns, 0.);
        assert!(last.yaw_turns < 1.);
        assert!((last.yaw_turns + 1. / f64::from(n) - 1.).abs() < 1e-12);
        assert!(!last.animate);
        assert_eq!(
            motion_sample(Motion::Cinematic, 0, n, options.fps, &options)
                .unwrap()
                .portrait_amount,
            1.
        );
        assert_eq!(
            motion_sample(Motion::Cinematic, n - 1, n, options.fps, &options)
                .unwrap()
                .portrait_amount,
            0.
        );
        assert!(motion_sample(Motion::Turntable, n, n, options.fps, &options).is_err());
    }
    #[test]
    fn dissolve_has_correct_gamma_and_endpoints() {
        let a = [0, 0, 0, 255];
        let b = [255, 255, 255, 255];
        assert_eq!(dissolve_rgba(&a, &b, 0.).unwrap(), a);
        assert_eq!(dissolve_rgba(&a, &b, 1.).unwrap(), b);
        assert_eq!(dissolve_rgba(&a, &b, 0.5).unwrap(), [188, 188, 188, 255]);
    }
}
