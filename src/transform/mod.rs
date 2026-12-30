pub mod crop;
pub mod simd;
pub mod tonemap;

use crate::cli::ToneMapAlgo;
use crate::error::MilkError;
use crate::model::frame::{BufferTransform, CapturedOutput, Channels, PixelBuffer, RawFrame};
use crate::model::pixel::Geometry;
use std::borrow::Cow;

/// Physical pixel rectangle inside an upright-oriented `RawFrame`.
#[derive(Debug, Clone, Copy)]
pub struct SampleRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Fetches one upright-oriented row slice from `raw`, borrowing directly for
/// `Normal` / `Flipped180` and remapping pixels for rotated/flipped transforms.
#[inline]
pub(crate) fn read_upright_row<'a>(
    raw: &'a RawFrame<'_>,
    src_x: usize,
    logical_y: usize,
    width: usize,
) -> Cow<'a, [u8]> {
    let stride = raw.stride as usize;
    let row_bytes = width * 4;
    let (uw, uh) = raw.upright_size();
    let uw = uw as usize;
    let uh = uh as usize;
    match raw.transform {
        BufferTransform::Normal => {
            let off = logical_y * stride + src_x * 4;
            Cow::Borrowed(&raw.data[off..off + row_bytes])
        }
        BufferTransform::Flipped180 => {
            let off = (uh - 1 - logical_y) * stride + src_x * 4;
            Cow::Borrowed(&raw.data[off..off + row_bytes])
        }
        other => {
            let mut tmp = vec![0u8; row_bytes];
            for x in 0..width {
                let (bx, by) = other.map_to_buffer(src_x + x, logical_y, uw, uh);
                let off = by * stride + bx * 4;
                tmp[x * 4..x * 4 + 4].copy_from_slice(&raw.data[off..off + 4]);
            }
            Cow::Owned(tmp)
        }
    }
}

pub(crate) fn validate_frame_bounds(raw: &RawFrame<'_>, rect: SampleRect) -> Result<(), MilkError> {
    let (upright_w, upright_h) = raw.upright_size();
    let end_x = rect
        .x
        .checked_add(rect.width)
        .ok_or_else(|| MilkError::CaptureFailed("crop x overflow".to_string()))?;
    let end_y = rect
        .y
        .checked_add(rect.height)
        .ok_or_else(|| MilkError::CaptureFailed("crop y overflow".to_string()))?;
    if end_x > upright_w as usize || end_y > upright_h as usize {
        return Err(MilkError::CaptureFailed(format!(
            "crop ({},{} {}x{}) exceeds upright frame {}x{}",
            rect.x, rect.y, rect.width, rect.height, upright_w, upright_h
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

/// Bilinearly resamples an 8-bit tightly packed `src` image into `slice`'s destination rect.
fn blit_bilinear(
    src: &[u8],
    canvas: &mut [u8],
    canvas_stride: usize,
    slice: &crop::BlitSlice,
    ch: usize,
) {
    let src_w = slice.src_w as usize;
    let src_h = slice.src_h as usize;
    let dst_w = slice.dst_w as usize;
    let dst_h = slice.dst_h as usize;
    let dst_x = slice.dst_x;
    let dst_y = slice.dst_y;
    let sx_scale = src_w as f64 / dst_w as f64;
    let sy_scale = src_h as f64 / dst_h as f64;
    let max_sx = src_w.saturating_sub(1);
    let max_sy = src_h.saturating_sub(1);

    for dy in 0..dst_h {
        let fy = ((dy as f64 + 0.5) * sy_scale - 0.5).clamp(0.0, max_sy as f64);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(max_sy);
        let wy = fy - y0 as f64;
        let wy0 = 1.0 - wy;

        let dst_row_off = (dst_y + dy) * canvas_stride + dst_x * ch;
        let src_row0 = y0 * src_w * ch;
        let src_row1 = y1 * src_w * ch;

        for dx in 0..dst_w {
            let fx = ((dx as f64 + 0.5) * sx_scale - 0.5).clamp(0.0, max_sx as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(max_sx);
            let wx = fx - x0 as f64;
            let wx0 = 1.0 - wx;

            let p00 = src_row0 + x0 * ch;
            let p10 = src_row0 + x1 * ch;
            let p01 = src_row1 + x0 * ch;
            let p11 = src_row1 + x1 * ch;

            let w00 = wx0 * wy0;
            let w10 = wx * wy0;
            let w01 = wx0 * wy;
            let w11 = wx * wy;

            let dst_off = dst_row_off + dx * ch;
            for c in 0..ch {
                let v = src[p00 + c] as f64 * w00
                    + src[p10 + c] as f64 * w10
                    + src[p01 + c] as f64 * w01
                    + src[p11 + c] as f64 * w11;
                canvas[dst_off + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[inline]
fn lanczos2(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-12 {
        1.0
    } else if ax >= 2.0 {
        0.0
    } else {
        let px = std::f64::consts::PI * ax;
        (px.sin() / px) * ((px * 0.5).sin() / (px * 0.5))
    }
}

/// Separable 2-lobe Lanczos resampling for downscaling below 0.75x (matches `grim/render.c`).
fn blit_lanczos2(
    src: &[u8],
    canvas: &mut [u8],
    canvas_stride: usize,
    slice: &crop::BlitSlice,
    ch: usize,
) {
    let src_w = slice.src_w as usize;
    let src_h = slice.src_h as usize;
    let dst_w = slice.dst_w as usize;
    let dst_h = slice.dst_h as usize;
    let sx_scale = src_w as f64 / dst_w as f64;
    let sy_scale = src_h as f64 / dst_h as f64;
    let rx = sx_scale.max(1.0);
    let ry = sy_scale.max(1.0);
    let wx_half = 2.0 * rx;
    let wy_half = 2.0 * ry;

    // Horizontal pass into an intermediate f32 buffer of size dst_w x src_h.
    let mut horiz = vec![0.0f32; src_h * dst_w * ch];
    for sy in 0..src_h {
        let src_row = sy * src_w * ch;
        let tmp_row = sy * dst_w * ch;
        for dx in 0..dst_w {
            let cx = (dx as f64 + 0.5) * sx_scale - 0.5;
            let x0 = (cx - wx_half).floor().max(0.0) as usize;
            let x1 = (cx + wx_half).ceil().min(src_w.saturating_sub(1) as f64) as usize;
            let mut acc = [0.0f64; 4];
            let mut wsum = 0.0f64;
            for sx in x0..=x1 {
                let w = lanczos2((sx as f64 - cx) / rx);
                wsum += w;
                let off = src_row + sx * ch;
                for c in 0..ch {
                    acc[c] += src[off + c] as f64 * w;
                }
            }
            let inv = if wsum.abs() > 1e-12 { 1.0 / wsum } else { 0.0 };
            let out_off = tmp_row + dx * ch;
            for c in 0..ch {
                horiz[out_off + c] = (acc[c] * inv) as f32;
            }
        }
    }

    // Vertical pass into the destination canvas.
    for dy in 0..dst_h {
        let cy = (dy as f64 + 0.5) * sy_scale - 0.5;
        let y0 = (cy - wy_half).floor().max(0.0) as usize;
        let y1 = (cy + wy_half).ceil().min(src_h.saturating_sub(1) as f64) as usize;
        let dst_row = (slice.dst_y + dy) * canvas_stride + slice.dst_x * ch;
        for dx in 0..dst_w {
            let mut acc = [0.0f64; 4];
            let mut wsum = 0.0f64;
            for sy in y0..=y1 {
                let w = lanczos2((sy as f64 - cy) / ry);
                wsum += w;
                let off = (sy * dst_w + dx) * ch;
                for c in 0..ch {
                    acc[c] += horiz[off + c] as f64 * w;
                }
            }
            let inv = if wsum.abs() > 1e-12 { 1.0 / wsum } else { 0.0 };
            let out_off = dst_row + dx * ch;
            for c in 0..ch {
                canvas[out_off + c] = (acc[c] * inv).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn process_single_output(
    out: &CapturedOutput,
    crop_region: Option<Geometry>,
    hdr: bool,
    tonemap: ToneMapAlgo,
) -> Result<PixelBuffer, MilkError> {
    let raw = out.as_raw();
    let (sx, sy, cw, ch) = crop::resolve_single_crop(out, crop_region)?;
    let rect = SampleRect {
        x: sx,
        y: sy,
        width: cw as usize,
        height: ch as usize,
    };
    let channels = if raw.format.has_alpha() {
        Channels::Rgba
    } else {
        Channels::Rgb
    };

    if hdr && raw.color.is_hdr() && raw.format.is_10bit() {
        let mut buf = PixelBuffer::new_u16(cw, ch, channels, raw.color);
        buf.set_ppm(out.ppm);
        if let PixelBuffer::U16 { data, clli, .. } = &mut buf {
            *clli = simd::unpack_10bit_to_u16(&raw, rect, channels, data)?;
        }
        return Ok(buf);
    }

    let mut buf = PixelBuffer::new_u8(cw, ch, channels);
    buf.set_ppm(out.ppm);
    if let PixelBuffer::U8 { data, .. } = &mut buf {
        if raw.color.is_hdr() {
            tonemap::tonemap_to_u8(&raw, rect, channels, data, tonemap)?;
        } else {
            simd::swizzle_to_u8(&raw, rect, channels, data)?;
        }
    }
    Ok(buf)
}

/// Transforms captured outputs into the final pixel buffer for encoding.
///
/// When `hdr` is true and the single intersecting source frame is 10-bit HDR,
/// preserves 10-bit data promoted to 16-bit RGB/RGBA (`[0, 65535]`) with its
/// original `ColorDesc`. Otherwise, produces tightly packed 8-bit sRGB RGB/RGBA
/// with the chosen tone mapper.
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
        return process_single_output(&outputs[0], crop_region, hdr, tonemap);
    }

    // Multi-output compositing into a unified canvas.
    let plan = crop::plan_composite(outputs, crop_region)?;

    // If a selection on a multi-monitor setup only hits one monitor (e.g. `milk -s`),
    // take the exact 1:1 single-output fast path to preserve HDR and avoid resampling.
    if plan.slices.len() == 1 {
        let out = &outputs[plan.slices[0].output_index];
        return process_single_output(out, crop_region, hdr, tonemap);
    }

    let any_alpha = plan
        .slices
        .iter()
        .any(|s| outputs[s.output_index].format.has_alpha());
    let channels = if any_alpha {
        Channels::Rgba
    } else {
        Channels::Rgb
    };
    let ch_count = channels.count();
    let ppm_val = (plan.canvas_scale.max(1.0) * (96.0 / 0.0254)).round() as u32;
    let mut canvas = PixelBuffer::new_u8(plan.canvas_width, plan.canvas_height, channels);
    canvas.set_ppm(Some((ppm_val, ppm_val)));
    let PixelBuffer::U8 {
        data: canvas_data, ..
    } = &mut canvas
    else {
        unreachable!();
    };
    let canvas_stride = plan.canvas_width as usize * ch_count;

    // Overlapping/alpha-blended multi-monitor compositing is intentionally omitted:
    // physical output layouts are disjoint rectangles, so direct slice writes suffice.
    for slice in &plan.slices {
        let out = &outputs[slice.output_index];
        let raw = out.as_raw();
        let sw = slice.src_w as usize;
        let sh = slice.src_h as usize;
        let dw = slice.dst_w as usize;
        let dh = slice.dst_h as usize;
        let rect = SampleRect {
            x: slice.src_x,
            y: slice.src_y,
            width: sw,
            height: sh,
        };
        let mut temp = vec![0u8; sw * sh * ch_count];
        if raw.color.is_hdr() {
            tonemap::tonemap_to_u8(&raw, rect, channels, &mut temp, tonemap)?;
        } else {
            simd::swizzle_to_u8(&raw, rect, channels, &mut temp)?;
        }
        if sw == dw && sh == dh {
            let row_bytes = sw * ch_count;
            for row in 0..sh {
                let src_off = row * row_bytes;
                let dst_off = (slice.dst_y + row) * canvas_stride + slice.dst_x * ch_count;
                canvas_data[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&temp[src_off..src_off + row_bytes]);
            }
        } else if dw * 4 < sw * 3 || dh * 4 < sh * 3 {
            blit_lanczos2(&temp, canvas_data, canvas_stride, slice, ch_count);
        } else {
            blit_bilinear(&temp, canvas_data, canvas_stride, slice, ch_count);
        }
    }

    Ok(canvas)
}
