use crate::cli::ToneMapAlgo;
use crate::error::MilkError;
use crate::model::color::{Primaries, TransferFunction};
use crate::model::frame::RawFrame;
use crate::model::pixel::PixelFormat;
use rayon::prelude::*;

// SMPTE ST 2084 PQ constants
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;
const ST2084_PEAK_LUMINANCE: f64 = 10000.0;

// Pure 2.2 power curve matches Sway/compositor SDR encoding.
const SDR_GAMMA: f64 = 2.2;
const DECODE_LUT_SIZE: usize = 1024;
const ENCODE_LUT_SIZE: usize = 4096;
const MASK_10BIT: u32 = 0x3ff;
const OPAQUE_U8: u8 = 255;

// Linear gamut matrices to BT.709 / sRGB.
const BT2020_TO_SRGB: [[f64; 3]; 3] = [
    [1.6605, -0.5876, -0.0728],
    [-0.1246, 1.1329, -0.0083],
    [-0.0182, -0.1006, 1.1187],
];

const P3_TO_SRGB: [[f64; 3]; 3] = [
    [1.2249, -0.2247, 0.0],
    [-0.0420, 1.0419, 0.0],
    [-0.0197, -0.0786, 1.0979],
];

// AgX inset/outset matrices (Troy Sobotka's AgX)
const AGX_INSET: [[f64; 3]; 3] = [
    [0.84247906, 0.07843360, 0.07922375],
    [0.04232824, 0.87846864, 0.07916613],
    [0.04237565, 0.07843360, 0.87914297],
];

const AGX_OUTSET: [[f64; 3]; 3] = [
    [1.1968790, -0.09802088, -0.09902975],
    [-0.05289685, 1.1519031, -0.09896118],
    [-0.05297163, -0.09804345, 1.1510737],
];

#[inline]
fn mul3(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

#[inline]
fn pq_to_luminance(e: f64) -> f64 {
    let ep = e.powf(1.0 / PQ_M2);
    let num = (ep - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * ep).max(1e-12);
    ST2084_PEAK_LUMINANCE * (num / den).powf(1.0 / PQ_M1)
}

#[inline]
fn hlg_to_linear(e: f64) -> f64 {
    const A: f64 = 0.17883277;
    const B: f64 = 1.0 - 4.0 * A;
    const C: f64 = 0.55991073;
    if e <= 0.5 {
        (e * e) / 3.0
    } else {
        (((e - C) / A).exp() + B) / 12.0
    }
}

#[inline]
fn luminance_to_pq(lum: f64) -> f64 {
    let y = (lum / ST2084_PEAK_LUMINANCE).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

/// ITU-R BT.2390-9 EETF roll-off curve in PQ space.
#[inline]
fn bt2390_eetf(linear_rel: f64, ref_lum: f64, src_peak: f64) -> f64 {
    let abs_lum = (linear_rel * ref_lum).max(0.0);
    if abs_lum <= 0.0 {
        return 0.0;
    }
    let e_max_src = luminance_to_pq(src_peak.max(ref_lum));
    let e_max_dst = luminance_to_pq(ref_lum);
    if e_max_src <= e_max_dst {
        return linear_rel.clamp(0.0, 1.0);
    }
    let e1 = (luminance_to_pq(abs_lum) / e_max_src).clamp(0.0, 1.0);
    let max_lum = e_max_dst / e_max_src;
    let ks = 1.5 * max_lum - 0.5;
    let e2 = if e1 < ks || ks >= 1.0 {
        e1
    } else {
        let t = (e1 - ks) / (1.0 - ks);
        let t2 = t * t;
        let t3 = t2 * t;
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    let mapped_pq = e2 * e_max_src;
    (pq_to_luminance(mapped_pq) / ref_lum).clamp(0.0, 1.0)
}

/// Polynomial approximation of the AgX default contrast sigmoid.
#[inline]
fn agx_contrast(x: f64) -> f64 {
    let x2 = x * x;
    let x4 = x2 * x2;
    15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
        - 0.00232
}

/// AgX tone mapping: naturally desaturates clipped HDR highlights without hue shifts.
#[inline]
fn apply_agx(rgb: [f64; 3]) -> [f64; 3] {
    const MIN_EV: f64 = -12.47393;
    const MAX_EV: f64 = 4.026069;

    let mut v = mul3(&AGX_INSET, [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)]);
    for ch in &mut v {
        let log_v = ch.max(1e-10).log2();
        let norm = ((log_v - MIN_EV) / (MAX_EV - MIN_EV)).clamp(0.0, 1.0);
        *ch = agx_contrast(norm).max(0.0);
    }
    let out = mul3(&AGX_OUTSET, v);
    [
        out[0].clamp(0.0, 1.0),
        out[1].clamp(0.0, 1.0),
        out[2].clamp(0.0, 1.0),
    ]
}

fn build_decode_lut(tf: TransferFunction, ref_lum: f64, src_peak: f64) -> [f64; DECODE_LUT_SIZE] {
    let mut lut = [0.0f64; DECODE_LUT_SIZE];
    for (i, slot) in lut.iter_mut().enumerate() {
        let e = i as f64 / (DECODE_LUT_SIZE - 1) as f64;
        *slot = match tf {
            TransferFunction::St2084Pq => pq_to_luminance(e) / ref_lum,
            TransferFunction::Hlg => hlg_to_linear(e) * (src_peak / ref_lum),
            TransferFunction::ExtLinear => e * (src_peak / ref_lum),
            _ => e.powf(SDR_GAMMA),
        };
    }
    lut
}

fn build_encode_lut() -> [u8; ENCODE_LUT_SIZE] {
    let mut lut = [0u8; ENCODE_LUT_SIZE];
    for (i, slot) in lut.iter_mut().enumerate() {
        let v = (i as f64 / (ENCODE_LUT_SIZE - 1) as f64).powf(1.0 / SDR_GAMMA);
        *slot = (v * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut
}

pub fn tonemap_to_rgba8(
    raw: &RawFrame<'_>,
    src_x: usize,
    src_y_origin: usize,
    width: usize,
    height: usize,
    dst: &mut [u8],
    algo: ToneMapAlgo,
) -> Result<(), MilkError> {
    super::validate_frame_bounds(raw, src_x, src_y_origin, width, height)?;
    let dst_row_bytes = width * 4;
    if dst.len() < dst_row_bytes * height {
        return Err(MilkError::CaptureFailed(
            "destination RGBA8 buffer too small".to_string(),
        ));
    }

    let ref_lum = raw.color.effective_reference_lum();
    let src_peak = raw.color.effective_max_lum();
    let decode = build_decode_lut(raw.color.transfer, ref_lum, src_peak);
    let encode = build_encode_lut();

    let gamut_matrix = match raw.color.primaries {
        Primaries::Bt2020 => Some(&BT2020_TO_SRGB),
        Primaries::DisplayP3 => Some(&P3_TO_SRGB),
        Primaries::Srgb | Primaries::Unknown(_) => None,
    };

    let is_xbgr = matches!(
        raw.format,
        PixelFormat::Xbgr2101010 | PixelFormat::Abgr2101010 | PixelFormat::Xbgr8888 | PixelFormat::Abgr8888
    );
    let is_10bit = raw.format.is_10bit();
    let stride = raw.stride as usize;
    let total_h = raw.height as usize;
    let y_invert = raw.y_invert;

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
            let (src_px, _) = src_row.as_chunks::<4>();
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();

            for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                let mut rgb = if is_10bit {
                    let px = u32::from_ne_bytes(*s);
                    let (r_i, g_i, b_i) = if is_xbgr {
                        (
                            px & MASK_10BIT,
                            (px >> 10) & MASK_10BIT,
                            (px >> 20) & MASK_10BIT,
                        )
                    } else {
                        (
                            (px >> 20) & MASK_10BIT,
                            (px >> 10) & MASK_10BIT,
                            px & MASK_10BIT,
                        )
                    };
                    [
                        decode[r_i as usize],
                        decode[g_i as usize],
                        decode[b_i as usize],
                    ]
                } else {
                    let (r_b, g_b, b_b) = if is_xbgr {
                        (s[0], s[1], s[2])
                    } else {
                        (s[2], s[1], s[0])
                    };
                    [
                        decode[(r_b as usize * (DECODE_LUT_SIZE - 1)) / 255],
                        decode[(g_b as usize * (DECODE_LUT_SIZE - 1)) / 255],
                        decode[(b_b as usize * (DECODE_LUT_SIZE - 1)) / 255],
                    ]
                };

                if let Some(m) = gamut_matrix {
                    rgb = mul3(m, rgb);
                }

                let mapped = match algo {
                    ToneMapAlgo::Clip => [
                        rgb[0].clamp(0.0, 1.0),
                        rgb[1].clamp(0.0, 1.0),
                        rgb[2].clamp(0.0, 1.0),
                    ],
                    ToneMapAlgo::Bt2390 => [
                        bt2390_eetf(rgb[0], ref_lum, src_peak),
                        bt2390_eetf(rgb[1], ref_lum, src_peak),
                        bt2390_eetf(rgb[2], ref_lum, src_peak),
                    ],
                    ToneMapAlgo::Agx => apply_agx(rgb),
                };

                for (c, &v) in mapped.iter().enumerate() {
                    let idx = (v * (ENCODE_LUT_SIZE - 1) as f64).round() as usize;
                    d[c] = encode[idx.min(ENCODE_LUT_SIZE - 1)];
                }
                d[3] = OPAQUE_U8;
            }
        });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bt2390_preserves_black_and_bounds_highlights() {
        assert_eq!(bt2390_eetf(0.0, 203.0, 1000.0), 0.0);
        let mid = bt2390_eetf(0.5, 203.0, 1000.0);
        let hi = bt2390_eetf(4.0, 203.0, 1000.0);
        assert!(mid > 0.0 && mid < hi && hi <= 1.0);
    }

    #[test]
    fn agx_is_finite_and_monotonic_for_hdr_inputs() {
        let low = apply_agx([0.1, 0.1, 0.1]);
        let white = apply_agx([1.0, 1.0, 1.0]);
        let bright = apply_agx([10.0, 10.0, 10.0]);
        assert!(low[0] < white[0] && white[0] < bright[0]);
        assert!(bright[0] <= 1.0 && bright[0].is_finite());
    }
}
