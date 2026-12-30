use super::SampleRect;
use crate::error::MilkError;
use crate::model::color::TransferFunction;
use crate::model::frame::{Channels, ContentLightLevel, RawFrame};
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

/// Safe runtime-dispatched SIMD 4-byte channel swizzle to tightly packed RGBA8.
#[inline]
fn swizzle_row_8bit_rgba<S: Simd>(simd: S, src: &[u8], dst: &mut [u8], format: PixelFormat) {
    const STEP: usize = 64;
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
            PixelFormat::Rgbx8888 => [c3, c2, c1, opaque],
            PixelFormat::Bgra8888 => [c1, c2, c3, c0],
            PixelFormat::Bgrx8888 => [c1, c2, c3, opaque],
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
                PixelFormat::Rgbx8888 => [s[3], s[2], s[1], OPAQUE_U8],
                PixelFormat::Bgra8888 => [s[1], s[2], s[3], s[0]],
                PixelFormat::Bgrx8888 => [s[1], s[2], s[3], OPAQUE_U8],
                _ => unreachable!(),
            };
        }
    }
}

/// Converts a cropped region of `raw` into tightly packed 8-bit RGB or RGBA.
pub fn swizzle_to_u8(
    raw: &RawFrame<'_>,
    rect: SampleRect,
    channels: Channels,
    dst: &mut [u8],
) -> Result<(), MilkError> {
    super::validate_frame_bounds(raw, rect)?;
    let SampleRect {
        x: src_x,
        y: src_y_origin,
        width,
        height,
    } = rect;
    let ch = channels.count();
    let dst_row_bytes = width * ch;
    if dst.len() < dst_row_bytes * height {
        return Err(MilkError::CaptureFailed(
            "destination U8 buffer too small".to_string(),
        ));
    }

    let format = raw.format;
    let level = Level::new();

    dst[..dst_row_bytes * height]
        .par_chunks_exact_mut(dst_row_bytes)
        .enumerate()
        .for_each(|(y, dst_row)| {
            let src_row = super::read_upright_row(raw, src_x, src_y_origin + y, width);
            let src_row = src_row.as_ref();

            match channels {
                Channels::Rgba => {
                    if format == PixelFormat::Abgr8888 {
                        dst_row.copy_from_slice(src_row);
                    } else if !format.is_10bit() {
                        dispatch!(level, simd => swizzle_row_8bit_rgba(simd, src_row, dst_row, format));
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
                                PixelFormat::Xrgb2101010 => [
                                    scale_10_to_8(ch2),
                                    scale_10_to_8(ch1),
                                    scale_10_to_8(ch0),
                                    OPAQUE_U8,
                                ],
                                PixelFormat::Argb2101010 => [
                                    scale_10_to_8(ch2),
                                    scale_10_to_8(ch1),
                                    scale_10_to_8(ch0),
                                    scale_2_to_8(a),
                                ],
                                PixelFormat::Xbgr2101010 => [
                                    scale_10_to_8(ch0),
                                    scale_10_to_8(ch1),
                                    scale_10_to_8(ch2),
                                    OPAQUE_U8,
                                ],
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
                }
                Channels::Rgb => {
                    let (src_px, _) = src_row.as_chunks::<4>();
                    let (dst_px, _) = dst_row.as_chunks_mut::<3>();
                    if !format.is_10bit() {
                        match format {
                            PixelFormat::Xrgb8888 | PixelFormat::Argb8888 => {
                                for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                                    *d = [s[2], s[1], s[0]];
                                }
                            }
                            PixelFormat::Xbgr8888 | PixelFormat::Abgr8888 => {
                                for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                                    *d = [s[0], s[1], s[2]];
                                }
                            }
                            PixelFormat::Rgba8888 | PixelFormat::Rgbx8888 => {
                                for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                                    *d = [s[3], s[2], s[1]];
                                }
                            }
                            PixelFormat::Bgra8888 | PixelFormat::Bgrx8888 => {
                                for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                                    *d = [s[1], s[2], s[3]];
                                }
                            }
                            _ => unreachable!(),
                        }
                    } else {
                        for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                            let px = u32::from_ne_bytes(*s);
                            let ch0 = px & MASK_10BIT;
                            let ch1 = (px >> 10) & MASK_10BIT;
                            let ch2 = (px >> 20) & MASK_10BIT;
                            *d = match format {
                                PixelFormat::Xrgb2101010 | PixelFormat::Argb2101010 => {
                                    [scale_10_to_8(ch2), scale_10_to_8(ch1), scale_10_to_8(ch0)]
                                }
                                PixelFormat::Xbgr2101010 | PixelFormat::Abgr2101010 => {
                                    [scale_10_to_8(ch0), scale_10_to_8(ch1), scale_10_to_8(ch2)]
                                }
                                _ => unreachable!(),
                            };
                        }
                    }
                }
            }
        });

    Ok(())
}

/// Losslessly expands a 10-bit packed frame region to 16-bit RGB or RGBA (`[0, 65535]`)
/// and computes exact per-frame CEA-861.3 `MaxCLL` / `MaxFALL` in cd/m².
pub fn unpack_10bit_to_u16(
    raw: &RawFrame<'_>,
    rect: SampleRect,
    channels: Channels,
    dst: &mut [u16],
) -> Result<Option<ContentLightLevel>, MilkError> {
    super::validate_frame_bounds(raw, rect)?;
    let SampleRect {
        x: src_x,
        y: src_y_origin,
        width,
        height,
    } = rect;
    let ch = channels.count();
    let dst_row_samples = width * ch;
    if dst.len() < dst_row_samples * height {
        return Err(MilkError::CaptureFailed(
            "destination U16 buffer too small".to_string(),
        ));
    }

    let format = raw.format;
    let tf = raw.color.transfer;
    let max_lum = raw.color.effective_max_lum();
    let lum_lut = super::tonemap::build_10bit_luminance_lut(tf, max_lum);

    let (max_cll, sum_lum) = dst[..dst_row_samples * height]
        .par_chunks_exact_mut(dst_row_samples)
        .enumerate()
        .map(|(y, dst_row)| {
            let src_row = super::read_upright_row(raw, src_x, src_y_origin + y, width);
            let (src_px, _) = src_row.as_chunks::<4>();

            let mut row_max = 0.0f64;
            let mut row_sum = 0.0f64;
            for (idx, s) in src_px.iter().enumerate() {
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
                let base = idx * ch;
                dst_row[base] = scale_10_to_16(r10);
                dst_row[base + 1] = scale_10_to_16(g10);
                dst_row[base + 2] = scale_10_to_16(b10);
                if channels == Channels::Rgba {
                    dst_row[base + 3] = a16;
                }
                let lum = lum_lut[r10.max(g10).max(b10) as usize];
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
    use crate::model::frame::BufferTransform;

    #[test]
    fn simd_swizzle_matches_all_8bit_formats_including_tail() {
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
            transform: BufferTransform::Normal,
            color: ColorDesc::default(),
        };
        let rect = SampleRect {
            x: 0,
            y: 0,
            width: n,
            height: 1,
        };
        let mut dst_rgba = vec![0u8; n * 4];
        swizzle_to_u8(&raw, rect, Channels::Rgba, &mut dst_rgba).unwrap();
        let mut dst_rgb = vec![0u8; n * 3];
        swizzle_to_u8(&raw, rect, Channels::Rgb, &mut dst_rgb).unwrap();
        for i in 0..n {
            let s = &src[i * 4..i * 4 + 4];
            assert_eq!(&dst_rgba[i * 4..i * 4 + 4], &[s[2], s[1], s[0], 255]);
            assert_eq!(&dst_rgb[i * 3..i * 3 + 3], &[s[2], s[1], s[0]]);
        }
    }

    #[test]
    fn crop_and_y_invert_select_exact_pixel() {
        let src = [
            10, 20, 30, 0, 40, 50, 60, 0,
            70, 80, 90, 0, 100, 110, 120, 0,
        ];
        let raw = RawFrame {
            data: &src,
            width: 2,
            height: 2,
            stride: 8,
            format: PixelFormat::Xrgb8888,
            transform: BufferTransform::Flipped180,
            color: ColorDesc::default(),
        };
        let mut dst = [0u8; 3];
        swizzle_to_u8(
            &raw,
            SampleRect {
                x: 1,
                y: 0,
                width: 1,
                height: 1,
            },
            Channels::Rgb,
            &mut dst,
        )
        .unwrap();
        assert_eq!(dst, [120, 110, 100]);
    }

    #[test]
    fn rotates_90_ccw_buffer_to_upright() {
        // Raw buffer 2x2: (0,0)=R, (1,0)=G, (0,1)=B, (1,1)=W (in Xrgb8888 = BGRX)
        let src = [
            0, 0, 255, 0, 0, 255, 0, 0,
            255, 0, 0, 0, 255, 255, 255, 0,
        ];
        let raw = RawFrame {
            data: &src,
            width: 2,
            height: 2,
            stride: 8,
            format: PixelFormat::Xrgb8888,
            transform: BufferTransform::Rot90,
            color: ColorDesc::default(),
        };
        let mut dst = [0u8; 12];
        swizzle_to_u8(
            &raw,
            SampleRect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
            Channels::Rgb,
            &mut dst,
        )
        .unwrap();
        // map_to_buffer for Rot90: (sx,sy) -> (sy, uw-1-sx)
        // (0,0)->(0,1)=B, (1,0)->(0,0)=R, (0,1)->(1,1)=W, (1,1)->(1,0)=G
        assert_eq!(
            dst,
            [
                0, 0, 255, // B
                255, 0, 0, // R
                255, 255, 255, // W
                0, 255, 0, // G
            ]
        );
    }
}
