pub mod crop;
pub mod simd;
pub mod tonemap;

use crate::cli::ToneMapAlgo;
use crate::error::MilkError;
use crate::model::color::ColorDesc;
use crate::model::frame::{CapturedOutput, PixelBuffer, RawFrame};
use crate::model::pixel::Geometry;

pub(crate) fn validate_frame_bounds(
    raw: &RawFrame<'_>,
    src_x: usize,
    src_y: usize,
    w: usize,
    h: usize,
) -> Result<(), MilkError> {
    let end_x = src_x
        .checked_add(w)
        .ok_or_else(|| MilkError::CaptureFailed("crop x overflow".to_string()))?;
    let end_y = src_y
        .checked_add(h)
        .ok_or_else(|| MilkError::CaptureFailed("crop y overflow".to_string()))?;
    if end_x > raw.width as usize || end_y > raw.height as usize {
        return Err(MilkError::CaptureFailed(format!(
            "crop ({src_x},{src_y} {w}x{h}) exceeds frame {}x{}",
            raw.width, raw.height
        )));
    }
    let row_bytes = (raw.width as usize)
        .checked_mul(4)
        .ok_or_else(|| MilkError::CaptureFailed("row bytes overflow".to_string()))?;
    let stride = raw.stride as usize;
    if stride < row_bytes {
        return Err(MilkError::CaptureFailed(format!(
            "stride {stride} smaller than row bytes {row_bytes}"
        )));
    }
    if raw.height > 0 {
        let min_len = (raw.height as usize - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(row_bytes))
            .ok_or_else(|| MilkError::CaptureFailed("buffer size overflow".to_string()))?;
        if raw.data.len() < min_len {
            return Err(MilkError::CaptureFailed(format!(
                "source buffer too small: got {}, expected at least {min_len}",
                raw.data.len()
            )));
        }
    }
    Ok(())
}

/// Transforms captured outputs into the final pixel buffer for encoding.
///
/// When `hdr` is true and the source frame is 10-bit HDR, preserves 10-bit data
/// promoted to 16-bit RGBA (`[0, 65535]`) with its original `ColorDesc`.
/// Otherwise, produces tightly packed 8-bit sRGB RGBA with the chosen tone mapper.
pub fn process_outputs(
    outputs: &[CapturedOutput],
    crop_region: Option<Geometry>,
    hdr: bool,
    tonemap: ToneMapAlgo,
) -> Result<PixelBuffer, MilkError> {
    if outputs.is_empty() {
        return Err(MilkError::CaptureFailed("no captured outputs".to_string()));
    }

    if outputs.len() == 1 {
        let out = &outputs[0];
        let raw = out.as_raw();
        let (sx, sy, cw, ch) = crop::resolve_single_crop(out, crop_region)?;
        if hdr && raw.color.is_hdr() && raw.format.is_10bit() {
            let mut buf = PixelBuffer::new_rgba16(cw, ch, raw.color);
            if let PixelBuffer::Rgba16 { data, clli, .. } = &mut buf {
                *clli = simd::unpack_10bit_to_rgba16(&raw, sx, sy, cw as usize, ch as usize, data)?;
            }
            return Ok(buf);
        }

        let mut buf = PixelBuffer::new_rgba8(cw, ch);
        if let PixelBuffer::Rgba8 { data, .. } = &mut buf {
            if raw.color.is_hdr() {
                tonemap::tonemap_to_rgba8(&raw, sx, sy, cw as usize, ch as usize, data, tonemap)?;
            } else {
                simd::swizzle_to_rgba8(&raw, sx, sy, cw as usize, ch as usize, data)?;
            }
        }
        return Ok(buf);
    }

    // Multi-output compositing into a unified canvas.
    let plan = crop::plan_composite(outputs, crop_region)?;
    let primary_color: ColorDesc = outputs[0].color;
    let mut canvas = PixelBuffer::new_rgba8(plan.canvas_width, plan.canvas_height);
    let PixelBuffer::Rgba8 {
        data: canvas_data, ..
    } = &mut canvas
    else {
        unreachable!();
    };
    let canvas_stride = plan.canvas_width as usize * 4;

    for slice in &plan.slices {
        let out = &outputs[slice.output_index];
        let raw = out.as_raw();
        let w = slice.width as usize;
        let h = slice.height as usize;
        let mut temp = vec![0u8; w * h * 4];
        if raw.color.is_hdr() {
            tonemap::tonemap_to_rgba8(&raw, slice.src_x, slice.src_y, w, h, &mut temp, tonemap)?;
        } else {
            simd::swizzle_to_rgba8(&raw, slice.src_x, slice.src_y, w, h, &mut temp)?;
        }
        for row in 0..h {
            let src_off = row * w * 4;
            let dst_off = (slice.dst_y + row) * canvas_stride + slice.dst_x * 4;
            canvas_data[dst_off..dst_off + w * 4]
                .copy_from_slice(&temp[src_off..src_off + w * 4]);
        }
    }

    let _ = (hdr, primary_color);
    Ok(canvas)
}
