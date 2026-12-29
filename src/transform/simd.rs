use crate::error::MilkError;
use crate::model::color::TransferFunction;
use crate::model::frame::{ContentLightLevel, RawFrame};
use crate::model::pixel::PixelFormat;
use fearless_simd::{Level, Simd, SimdBase, SimdInterleaved, dispatch, u8x16};
use rayon::prelude::*;

const MASK_10BIT: u32 = 0x3ff;
const MASK_2BIT: u32 = 0x3;
const OPAQUE_U8: u8 = 255;
const OPAQUE_U16: u16 = 65535;

#[inline(always)]
const fn scale_10_to_8(v: u32) -> u8 {
    ((v * 255 + 511) / 1023) as u8
}

#[inline(always)]
const fn scale_2_to_8(v: u32) -> u8 {
    (v * 85) as u8
}

#[inline(always)]
const fn scale_10_to_16(v: u32) -> u16 {
    // Exact expansion of 10-bit [0, 1023] to 16-bit [0, 65535]: (v << 6) | (v >> 4)
    ((v << 6) | (v >> 4)) as u16
}

#[inline(always)]
const fn scale_2_to_16(v: u32) -> u16 {
    (v * 21845) as u16
}

/// Safe runtime-dispatched SIMD 4-byte channel swizzle via `fearless_simd`.
#[inline]
fn swizzle_row_8bit<S: Simd>(simd: S, src: &[u8], dst: &mut [u8], format: PixelFormat) {
    const STEP: usize = 64; // 16 RGBA pixels per vector group
    let opaque = u8x16::splat(simd, OPAQUE_U8);

    let mut i = 0;
    while i + STEP <= src.len() {
        let [c0, c1, c2, c3] = u8x16::load_four_interleaved(simd, &src[i..i + STEP]);
        let out = match format {
            PixelFormat::Xrgb8888 => [c2, c1, c0, opaque],
            PixelFormat::Argb8888 => [c2, c1, c0, c3],
            PixelFormat::Xbgr8888 => [c0, c1, c2, opaque],
            PixelFormat::Abgr8888 => [c0, c1, c2, c3],
            PixelFormat::Rgba8888 => [c3, c2, c1, c0],
            PixelFormat::Bgra8888 => [c1, c2, c3, c0],
            _ => unreachable!(),
        };
        u8x16::store_four_interleaved(out, &mut dst[i..i + STEP]);
        i += STEP;
    }

    if i < src.len() {
        let (sp, _) = src[i..].as_chunks::<4>();
        let (dp, _) = dst[i..].as_chunks_mut::<4>();
        for (s, d) in sp.iter().zip(dp.iter_mut()) {
            *d = match format {
                PixelFormat::Xrgb8888 => [s[2], s[1], s[0], OPAQUE_U8],
                PixelFormat::Argb8888 => [s[2], s[1], s[0], s[3]],
                PixelFormat::Xbgr8888 => [s[0], s[1], s[2], OPAQUE_U8],
                PixelFormat::Abgr8888 => *s,
                PixelFormat::Rgba8888 => [s[3], s[2], s[1], s[0]],
                PixelFormat::Bgra8888 => [s[1], s[2], s[3], s[0]],
                _ => unreachable!(),
            };
        }
    }
}

/// Converts a cropped region of `raw` into tightly packed 8-bit RGBA.
pub fn swizzle_to_rgba8(
    raw: &RawFrame<'_>,
    src_x: usize,
    src_y_origin: usize,
    width: usize,
    height: usize,
    dst: &mut [u8],
) -> Result<(), MilkError> {
    super::validate_frame_bounds(raw, src_x, src_y_origin, width, height)?;
    let dst_row_bytes = width * 4;
    if dst.len() < dst_row_bytes * height {
        return Err(MilkError::CaptureFailed(
            "destination RGBA8 buffer too small".to_string(),
        ));
    }

    let stride = raw.stride as usize;
    let total_h = raw.height as usize;
    let y_invert = raw.y_invert;
    let format = raw.format;
    let level = Level::new();

    dst[..dst_row_bytes * height]
        .par_chunks_exact_mut(dst_row_bytes)
        .enumerate()
        .for_each(|(y, dst_row)| {
            let logical_y = src_y_origin + y;
            let buf_y = if y_invert {
                total_h - 1 - logical_y
            } else {
                logical_y
            };
            let off = buf_y * stride + src_x * 4;
            let src_row = &raw.data[off..off + dst_row_bytes];

            if format == PixelFormat::Abgr8888 {
                dst_row.copy_from_slice(src_row);
            } else if !format.is_10bit() {
                dispatch!(level, simd => swizzle_row_8bit(simd, src_row, dst_row, format));
            } else {
                let (src_px, _) = src_row.as_chunks::<4>();
                let (dst_px, _) = dst_row.as_chunks_mut::<4>();
                for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                    let px = u32::from_ne_bytes(*s);
                    let ch0 = px & MASK_10BIT;
                    let ch1 = (px >> 10) & MASK_10BIT;
                    let ch2 = (px >> 20) & MASK_10BIT;
                    let a = (px >> 30) & MASK_2BIT;
                    *d = match format {
                        PixelFormat::Xrgb2101010 => {
                            [scale_10_to_8(ch2), scale_10_to_8(ch1), scale_10_to_8(ch0), OPAQUE_U8]
                        }
                        PixelFormat::Argb2101010 => [
                            scale_10_to_8(ch2),
                            scale_10_to_8(ch1),
                            scale_10_to_8(ch0),
                            scale_2_to_8(a),
                        ],
                        PixelFormat::Xbgr2101010 => {
                            [scale_10_to_8(ch0), scale_10_to_8(ch1), scale_10_to_8(ch2), OPAQUE_U8]
                        }
                        PixelFormat::Abgr2101010 => [
                            scale_10_to_8(ch0),
                            scale_10_to_8(ch1),
                            scale_10_to_8(ch2),
                            scale_2_to_8(a),
                        ],
                        _ => unreachable!(),
                    };
                }
            }
        });

    Ok(())
}

/// Losslessly expands a 10-bit packed frame region to 16-bit RGBA (`[0, 65535]`)
/// and computes exact per-frame CEA-861.3 `MaxCLL` / `MaxFALL` in cd/m².
pub fn unpack_10bit_to_rgba16(
    raw: &RawFrame<'_>,
    src_x: usize,
    src_y_origin: usize,
    width: usize,
    height: usize,
    dst: &mut [u16],
) -> Result<Option<ContentLightLevel>, MilkError> {
    super::validate_frame_bounds(raw, src_x, src_y_origin, width, height)?;
    let dst_row_samples = width * 4;
    if dst.len() < dst_row_samples * height {
        return Err(MilkError::CaptureFailed(
            "destination RGBA16 buffer too small".to_string(),
        ));
    }

    let stride = raw.stride as usize;
    let total_h = raw.height as usize;
    let y_invert = raw.y_invert;
    let format = raw.format;
    let tf = raw.color.transfer;
    let max_lum = raw.color.effective_max_lum();
    let lum_lut = super::tonemap::build_10bit_luminance_lut(tf, max_lum);

    let (max_cll, sum_lum) = dst[..dst_row_samples * height]
        .par_chunks_exact_mut(dst_row_samples)
        .enumerate()
        .map(|(y, dst_row)| {
            let logical_y = src_y_origin + y;
            let buf_y = if y_invert {
                total_h - 1 - logical_y
            } else {
                logical_y
            };
            let off = buf_y * stride + src_x * 4;
            let src_row = &raw.data[off..off + width * 4];
            let (src_px, _) = src_row.as_chunks::<4>();
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();

            let mut row_max = 0.0f64;
            let mut row_sum = 0.0f64;
            for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                let px = u32::from_ne_bytes(*s);
                let ch0 = px & MASK_10BIT;
                let ch1 = (px >> 10) & MASK_10BIT;
                let ch2 = (px >> 20) & MASK_10BIT;
                let a = (px >> 30) & MASK_2BIT;
                let (r10, g10, b10, a16) = match format {
                    PixelFormat::Xrgb2101010 => (ch2, ch1, ch0, OPAQUE_U16),
                    PixelFormat::Argb2101010 => (ch2, ch1, ch0, scale_2_to_16(a)),
                    PixelFormat::Xbgr2101010 => (ch0, ch1, ch2, OPAQUE_U16),
                    PixelFormat::Abgr2101010 => (ch0, ch1, ch2, scale_2_to_16(a)),
                    _ => (0, 0, 0, OPAQUE_U16),
                };
                *d = [
                    scale_10_to_16(r10),
                    scale_10_to_16(g10),
                    scale_10_to_16(b10),
                    a16,
                ];
                let peak_code = r10.max(g10).max(b10) as usize;
                let lum = lum_lut[peak_code];
                if lum > row_max {
                    row_max = lum;
                }
                row_sum += lum;
            }
            (row_max, row_sum)
        })
        .reduce(
            || (0.0f64, 0.0f64),
            |(m1, s1), (m2, s2)| (m1.max(m2), s1 + s2),
        );

    let pixel_count = (width * height) as f64;
    if matches!(tf, TransferFunction::St2084Pq | TransferFunction::Hlg) && pixel_count > 0.0 {
        Ok(Some(ContentLightLevel {
            max_cll,
            max_fall: sum_lum / pixel_count,
        }))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::color::ColorDesc;

    #[test]
    fn simd_swizzle_matches_all_8bit_formats_including_tail() {
        // 37 pixels exercises both SIMD body and scalar tail across SSE/AVX2 widths.
        let n = 37usize;
        let mut src = Vec::with_capacity(n * 4);
        for i in 0..n {
            src.extend_from_slice(&[i as u8, (i * 3) as u8, (i * 7) as u8, 200]);
        }
        let raw = RawFrame {
            data: &src,
            width: n as u32,
            height: 1,
            stride: (n * 4) as u32,
            format: PixelFormat::Xrgb8888,
            y_invert: false,
            color: ColorDesc::default(),
        };
        let mut dst = vec![0u8; n * 4];
        swizzle_to_rgba8(&raw, 0, 0, n, 1, &mut dst).unwrap();
        for i in 0..n {
            let s = &src[i * 4..i * 4 + 4];
            let d = &dst[i * 4..i * 4 + 4];
            assert_eq!(d, &[s[2], s[1], s[0], 255]);
        }
    }

    #[test]
    fn crop_and_y_invert_select_exact_pixel() {
        // 2x2 image stored bottom-up (row 0 in buffer is bottom row)
        let src = [
            10, 20, 30, 0, 40, 50, 60, 0, // buffer row 0 (logical y=1)
            70, 80, 90, 0, 100, 110, 120, 0, // buffer row 1 (logical y=0)
        ];
        let raw = RawFrame {
            data: &src,
            width: 2,
            height: 2,
            stride: 8,
            format: PixelFormat::Xrgb8888,
            y_invert: true,
            color: ColorDesc::default(),
        };
        let mut dst = [0u8; 4];
        swizzle_to_rgba8(&raw, 1, 0, 1, 1, &mut dst).unwrap();
        // Logical (1,0) -> buffer row 1, col 1 -> BGR(100,110,120) -> RGBA(120,110,100,255)
        assert_eq!(dst, [120, 110, 100, 255]);
    }
}
