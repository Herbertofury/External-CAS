// SPDX-License-Identifier: GPL-3.0-or-later
//! Native-input atlas layers in encoded RGB. Source-over precision is an
//! explicit renderer boundary; it is not silently called the game shader.
use crate::{Pixels,Error,Result,check,color::{PackedColorShift,shift_reference_rgb}};
use std::sync::atomic::AtomicBool;
pub fn over_in_place(base:&mut Pixels,layer:&Pixels,opacity:f32,shift:PackedColorShift,cancel:&AtomicBool)->Result<()>{
    if base.width!=layer.width||base.height!=layer.height||base.rgba.len()!=layer.rgba.len(){return Err(Error::Unsupported("Atlas layer sizes differ; native placement/resampling is required"));}
    if !opacity.is_finite()||!(0.0..=1.0).contains(&opacity)||!shift.preview_supported(){return Err(Error::Unsupported("Native atlas opacity/color domain is unqualified"));}
    let transform=shift.value(crate::color::Axis::Hue)!=0.||shift.value(crate::color::Axis::Saturation)!=0.||shift.value(crate::color::Axis::Brightness)!=0.;
    let copy_opaque=!transform&&opacity==1.;
    for(i,(dest,source))in base.rgba.chunks_exact_mut(4).zip(layer.rgba.chunks_exact(4)).enumerate(){
        if i%4096==0{check(cancel)?;}if source[3]==0{continue;}
        // With an opaque, unmodified source, source-over is exactly the source
        // bytes, including alpha. Transparent RGB still follows the skip above.
        if copy_opaque&&source[3]==255{dest.copy_from_slice(source);continue;}
        let alpha=source[3]as f64/255.*opacity as f64;let dest_alpha=dest[3]as f64/255.;let out_alpha=alpha+dest_alpha*(1.-alpha);if out_alpha==0.{continue;}
        let rgb=if transform{shift_reference_rgb([source[0],source[1],source[2]],shift)?}else{[source[0],source[1],source[2]]};
        for channel in 0..3{dest[channel]=((rgb[channel]as f64*alpha+dest[channel]as f64*dest_alpha*(1.-alpha))/out_alpha).clamp(0.,255.).round_ties_even()as u8;}
        dest[3]=(out_alpha*255.).clamp(0.,255.).round_ties_even()as u8;
    }
    check(cancel)
}
#[cfg(test)]
mod tests {
    use super::*;
    // Retained scalar source-over defines the byte contract for the shortcut.
    fn scalar(base:&mut Pixels,layer:&Pixels,opacity:f32,shift:PackedColorShift){
        for (dest,source) in base.rgba.chunks_exact_mut(4).zip(layer.rgba.chunks_exact(4)) {
            if source[3]==0{continue;}
            let alpha=source[3]as f64/255.*opacity as f64;
            let dest_alpha=dest[3]as f64/255.;
            let out_alpha=alpha+dest_alpha*(1.-alpha);
            if out_alpha==0.{continue;}
            let rgb=shift_reference_rgb([source[0],source[1],source[2]],shift).unwrap();
            for channel in 0..3{dest[channel]=((rgb[channel]as f64*alpha+dest[channel]as f64*dest_alpha*(1.-alpha))/out_alpha).clamp(0.,255.).round_ties_even()as u8;}
            dest[3]=(out_alpha*255.).clamp(0.,255.).round_ties_even()as u8;
        }
    }
    #[test]
    fn optimized_source_over_preserves_scalar_bytes_for_all_alpha_pairs(){
        let mut base=Vec::new();let mut layer=Vec::new();
        for dest_alpha in 0..=255u8{for source_alpha in 0..=255u8{
            base.extend([dest_alpha,source_alpha,source_alpha.wrapping_mul(73),dest_alpha]);
            layer.extend([source_alpha.wrapping_mul(31),dest_alpha.wrapping_mul(79),source_alpha.wrapping_add(dest_alpha),source_alpha]);
        }}
        let base=Pixels::new(256,256,base,1024*1024).unwrap();
        let layer=Pixels::new(256,256,layer,1024*1024).unwrap();
        for shift in [PackedColorShift::NEUTRAL,PackedColorShift::NEUTRAL.replace_lane(crate::color::Axis::Hue,2048)]{
            for opacity in [0.,0.2,0.5,f32::from_bits(1f32.to_bits()-1),1.]{
                let mut expected=base.clone();scalar(&mut expected,&layer,opacity,shift);
                let mut actual=base.clone();over_in_place(&mut actual,&layer,opacity,shift,&AtomicBool::new(false)).unwrap();
                assert_eq!(actual.rgba,expected.rgba,"opacity {opacity}, shift {shift:?}");
            }
        }
    }
    #[test]
    fn opaque_shortcut_keeps_cancellation_and_validation(){
        let mut base=Pixels::new(1,1,vec![7,8,9,0],4).unwrap();
        let layer=Pixels::new(1,1,vec![2,3,4,255],4).unwrap();
        assert_eq!(over_in_place(&mut base,&layer,1.,PackedColorShift::NEUTRAL,&AtomicBool::new(true)),Err(Error::Cancelled));
        assert_eq!(base.rgba,[7,8,9,0]);
        assert!(over_in_place(&mut base,&layer,f32::NAN,PackedColorShift::NEUTRAL,&AtomicBool::new(false)).is_err());
        assert_eq!(base.rgba,[7,8,9,0]);
    }
}
