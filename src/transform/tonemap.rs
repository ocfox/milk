use super::SampleRect;
use crate::cli::ToneMapAlgo;
use crate::error::MilkError;
use crate::model::color::{Primaries, TransferFunction};
use crate::model::frame::{Channels, RawFrame};
use crate::model::pixel::PixelFormat;
use rayon::prelude::*;

// SMPTE ST 2084 (PQ) exact rational constants
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;
const ST2084_PEAK_LUMINANCE: f64 = 10000.0;

// ITU-R BT.2100 HLG constants
const HLG_A: f64 = 0.17883277;
const HLG_B: f64 = 1.0 - 4.0 * HLG_A;
const HLG_C: f64 = 0.55991073;

// Standard CIE 1931 xy chromaticities
const D65: (f64, f64) = (0.3127, 0.3290);
const SRGB_XY: [(f64, f64); 3] = [(0.6400, 0.3300), (0.3000, 0.6000), (0.1500, 0.0600)];
const BT2020_XY: [(f64, f64); 3] = [(0.7080, 0.2920), (0.1700, 0.7970), (0.1310, 0.0460)];
const P3_XY: [(f64, f64); 3] = [(0.6800, 0.3200), (0.2650, 0.6900), (0.1500, 0.0600)];

// Troy Sobotka's AgX inset/outset matrices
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

const DECODE_LUT_SIZE: usize = 1024;
const ENCODE_LUT_SIZE: usize = 4096;
const BT2390_LUT_SIZE: usize = 8192;
const MASK_10BIT: u32 = 0x3ff;
const OPAQUE_U8: u8 = 255;

type Mat3 = [[f64; 3]; 3];

#[inline]
fn mul3(m: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn mat3_inv(m: &Mat3) -> Mat3 {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);
    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    let inv = 1.0 / det;
    [
        [c00 * inv, c10 * inv, c20 * inv],
        [c01 * inv, c11 * inv, c21 * inv],
        [c02 * inv, c12 * inv, c22 * inv],
    ]
}

/// Derives the exact `f64` RGB→XYZ matrix from standard CIE 1931 xy primaries and white point.
fn rgb_to_xyz(primaries: [(f64, f64); 3], white: (f64, f64)) -> Mat3 {
    let mut m = [[0.0; 3]; 3];
    for (i, &(x, y)) in primaries.iter().enumerate() {
        m[0][i] = x / y;
        m[1][i] = 1.0;
        m[2][i] = (1.0 - x - y) / y;
    }
    let w_xyz = [white.0 / white.1, 1.0, (1.0 - white.0 - white.1) / white.1];
    let s = mul3(&mat3_inv(&m), w_xyz);
    for row in &mut m {
        for (cell, &scale) in row.iter_mut().zip(&s) {
            *cell *= scale;
        }
    }
    m
}

pub fn primaries_to_srgb_matrix(primaries: Primaries) -> Option<Mat3> {
    let src_xy = match primaries {
        Primaries::Bt2020 => BT2020_XY,
        Primaries::DisplayP3 => P3_XY,
        Primaries::Srgb | Primaries::Unknown(_) => return None,
    };
    let xyz_to_srgb = mat3_inv(&rgb_to_xyz(SRGB_XY, D65));
    let src_to_xyz = rgb_to_xyz(src_xy, D65);
    Some(mat3_mul(&xyz_to_srgb, &src_to_xyz))
}

#[inline]
pub fn pq_to_luminance(e: f64) -> f64 {
    let ep = e.powf(1.0 / PQ_M2);
    let num = (ep - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * ep).max(1e-12);
    ST2084_PEAK_LUMINANCE * (num / den).powf(1.0 / PQ_M1)
}

#[inline]
fn luminance_to_pq(lum: f64) -> f64 {
    let y = (lum / ST2084_PEAK_LUMINANCE).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

#[inline]
pub fn hlg_to_linear(e: f64) -> f64 {
    if e <= 0.5 {
        (e * e) / 3.0
    } else {
        (((e - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

/// Exact IEC 61966-2-1 piecewise sRGB opto-electronic transfer function (linear → encoded).
#[inline]
pub fn srgb_oetf(linear: f64) -> f64 {
    let v = linear.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Builds a 10-bit code value → absolute luminance (cd/m²) LUT for CEA-861.3 `cLLI` measurement.
pub fn build_10bit_luminance_lut(tf: TransferFunction, peak_lum: f64) -> [f64; DECODE_LUT_SIZE] {
    let mut lut = [0.0f64; DECODE_LUT_SIZE];
    for (i, slot) in lut.iter_mut().enumerate() {
        let e = i as f64 / (DECODE_LUT_SIZE - 1) as f64;
        *slot = match tf {
            TransferFunction::St2084Pq => pq_to_luminance(e),
            TransferFunction::Hlg => hlg_to_linear(e) * peak_lum,
            TransferFunction::ExtLinear => e * peak_lum,
            _ => e.powf(2.2) * peak_lum,
        };
    }
    lut
}

/// Full ITU-R BT.2390-9 EETF in PQ space including mastering black-level lift (`b * (1 - E2)^4`).
#[inline]
pub fn bt2390_eetf(
    linear_rel: f64,
    ref_lum: f64,
    src_min: f64,
    src_max: f64,
    dst_min: f64,
    dst_max: f64,
) -> f64 {
    let abs_lum = (linear_rel * ref_lum).max(0.0);
    if abs_lum <= dst_min {
        return 0.0;
    }
    let pq_src_min = luminance_to_pq(src_min.max(0.0));
    let pq_src_max = luminance_to_pq(src_max.max(dst_max));
    let span = pq_src_max - pq_src_min;
    if span <= 1e-12 {
        return linear_rel.clamp(0.0, 1.0);
    }

    let e1 = ((luminance_to_pq(abs_lum) - pq_src_min) / span).clamp(0.0, 1.0);
    let min_lum = ((luminance_to_pq(dst_min.max(0.0)) - pq_src_min) / span).clamp(0.0, 1.0);
    let max_lum = ((luminance_to_pq(dst_max) - pq_src_min) / span).clamp(0.0, 1.0);

    let ks = (1.5 * max_lum - 0.5).clamp(0.0, 1.0);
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

    let inv = 1.0 - e2;
    let e3 = (e2 + min_lum * inv * inv * inv * inv).clamp(0.0, 1.0);
    let mapped_pq = e3 * span + pq_src_min;
    (pq_to_luminance(mapped_pq) / ref_lum).clamp(0.0, 1.0)
}

#[inline]
fn agx_contrast(x: f64) -> f64 {
    let x2 = x * x;
    let x4 = x2 * x2;
    15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
        - 0.00232
}

#[inline]
fn apply_agx(rgb: [f64; 3]) -> [f64; 3] {
    const MIN_EV: f64 = -12.47393;
    const MAX_EV: f64 = 4.026069;

    let mut v = mul3(&AGX_INSET, [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)]);
    for ch in &mut v {
        let norm = ((ch.max(1e-10).log2() - MIN_EV) / (MAX_EV - MIN_EV)).clamp(0.0, 1.0);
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
            _ => e.powf(2.2),
        };
    }
    lut
}

fn build_srgb_encode_lut() -> [u8; ENCODE_LUT_SIZE] {
    let mut lut = [0u8; ENCODE_LUT_SIZE];
    for (i, slot) in lut.iter_mut().enumerate() {
        let v = srgb_oetf(i as f64 / (ENCODE_LUT_SIZE - 1) as f64);
        *slot = (v * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut
}

/// Precomputed `sqrt(linear_rel / max_linear) -> IEC 61966-2-1 sRGB u8` LUT for BT.2390-9.
fn build_bt2390_lut(ref_lum: f64, src_min: f64, src_peak: f64) -> ([u8; BT2390_LUT_SIZE], f64) {
    let max_linear = (src_peak / ref_lum).max(1.0);
    let mut lut = [0u8; BT2390_LUT_SIZE];
    for (i, slot) in lut.iter_mut().enumerate() {
        let u = i as f64 / (BT2390_LUT_SIZE - 1) as f64;
        let lin = u * u * max_linear;
        let mapped = bt2390_eetf(lin, ref_lum, src_min, src_peak, 0.0, ref_lum);
        *slot = (srgb_oetf(mapped) * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    (lut, max_linear.sqrt())
}

pub fn tonemap_to_u8(
    raw: &RawFrame<'_>,
    rect: SampleRect,
    channels: Channels,
    dst: &mut [u8],
    algo: ToneMapAlgo,
) -> Result<(), MilkError> {
    super::validate_frame_bounds(raw, rect)?;
    let SampleRect {
        x: src_x,
        y: src_y_origin,
        width,
        height,
    } = rect;
    let ch = channels.count();
    let src_row_bytes = width * 4;
    let dst_row_bytes = width * ch;
    if dst.len() < dst_row_bytes * height {
        return Err(MilkError::CaptureFailed(
            "destination U8 buffer too small".to_string(),
        ));
    }

    let ref_lum = raw.color.effective_reference_lum();
    let src_peak = raw.color.effective_max_lum();
    let src_min = raw.color.min_lum.max(0.0);
    let decode = build_decode_lut(raw.color.transfer, ref_lum, src_peak);
    let encode = build_srgb_encode_lut();
    let (bt2390_lut, bt2390_max_sqrt) = if algo == ToneMapAlgo::Bt2390 {
        build_bt2390_lut(ref_lum, src_min, src_peak)
    } else {
        ([0u8; BT2390_LUT_SIZE], 1.0)
    };
    let bt2390_scale = (BT2390_LUT_SIZE - 1) as f64 / bt2390_max_sqrt;
    let gamut_matrix = primaries_to_srgb_matrix(raw.color.primaries);

    let is_xbgr = matches!(
        raw.format,
        PixelFormat::Xbgr2101010
            | PixelFormat::Abgr2101010
            | PixelFormat::Xbgr8888
            | PixelFormat::Abgr8888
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
            let src_row = &raw.data[off..off + src_row_bytes];
            let (src_px, _) = src_row.as_chunks::<4>();

            for (idx, s) in src_px.iter().enumerate() {
                let d = &mut dst_row[idx * ch..(idx + 1) * ch];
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

                if let Some(ref m) = gamut_matrix {
                    rgb = mul3(m, rgb);
                }

                match algo {
                    ToneMapAlgo::Clip => {
                        for (c, &v) in rgb.iter().enumerate() {
                            let idx = (v.clamp(0.0, 1.0) * (ENCODE_LUT_SIZE - 1) as f64).round()
                                as usize;
                            d[c] = encode[idx];
                        }
                    }
                    ToneMapAlgo::Bt2390 => {
                        for (c, &v) in rgb.iter().enumerate() {
                            let idx = (v.max(0.0).sqrt() * bt2390_scale).round() as usize;
                            d[c] = bt2390_lut[idx.min(BT2390_LUT_SIZE - 1)];
                        }
                    }
                    ToneMapAlgo::Agx => {
                        let mapped = apply_agx(rgb);
                        for (c, &v) in mapped.iter().enumerate() {
                            let idx = (v * (ENCODE_LUT_SIZE - 1) as f64).round() as usize;
                            d[c] = encode[idx.min(ENCODE_LUT_SIZE - 1)];
                        }
                    }
                }
                if channels == Channels::Rgba {
                    d[3] = OPAQUE_U8;
                }
            }
        });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamut_matrices_preserve_d65_white() {
        for p in [Primaries::Bt2020, Primaries::DisplayP3] {
            let m = primaries_to_srgb_matrix(p).unwrap();
            let w = mul3(&m, [1.0, 1.0, 1.0]);
            for ch in w {
                assert!((ch - 1.0).abs() < 1e-12, "white drift for {p:?}: {w:?}");
            }
        }
    }

    #[test]
    fn srgb_oetf_matches_spec_breakpoints() {
        assert!((srgb_oetf(0.0)).abs() < 1e-12);
        assert!((srgb_oetf(0.003_130_8) - 12.92 * 0.003_130_8).abs() < 1e-12);
        assert!((srgb_oetf(1.0) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn bt2390_preserves_black_and_bounds_highlights() {
        assert_eq!(bt2390_eetf(0.0, 203.0, 0.005, 1000.0, 0.0, 203.0), 0.0);
        let mid = bt2390_eetf(0.5, 203.0, 0.005, 1000.0, 0.0, 203.0);
        let hi = bt2390_eetf(4.0, 203.0, 0.005, 1000.0, 0.0, 203.0);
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
