use crate::cli::ToneMapAlgo;
use crate::error::MilkError;
use crate::model::color::TransferFunction;
use crate::model::frame::PixelBuffer;
use crate::transform::tonemap::{
    apply_agx, bt2390_eetf, hlg_to_linear, pq_to_luminance, primaries_to_srgb_matrix, srgb_oetf,
};
use jpeg_encoder::{ColorType as JpegColor, Encoder as JpegEncoder};
use rayon::prelude::*;
use ultrahdr_rs::gainmap::compute::compute_gainmap;
use ultrahdr_rs::{
    ColorGamut, ColorTransfer, GainMapConfig, PixelFormat as UhdrFormat, RawImage, Unstoppable,
};

const GAINMAP_JPEG_QUALITY: u8 = 85;
const GAINMAP_SCALE_FACTOR: u8 = 4;

fn encode_jpeg(
    data: &[u8],
    width: u32,
    height: u32,
    color: JpegColor,
    quality: u8,
) -> Result<Vec<u8>, MilkError> {
    if width > u16::MAX as u32 || height > u16::MAX as u32 {
        return Err(MilkError::Encode(format!(
            "JPEG dimensions {width}x{height} exceed format maximum 65535x65535"
        )));
    }
    let mut out = Vec::with_capacity((width as usize * height as usize / 4).max(4096));
    let encoder = JpegEncoder::new(&mut out, quality);
    encoder
        .encode(data, width as u16, height as u16, color)
        .map_err(|e| MilkError::Encode(e.to_string()))?;
    Ok(out)
}

/// Encodes a standard 8-bit sRGB JPEG (or strips alpha if present).
pub fn encode_plain_jpeg(buf: &PixelBuffer, quality: u8) -> Result<Vec<u8>, MilkError> {
    match buf {
        PixelBuffer::U8 {
            width,
            height,
            channels,
            data,
            ..
        } => {
            let rgb: Vec<u8> = if channels.count() == 3 {
                data.clone()
            } else {
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect()
            };
            encode_jpeg(&rgb, *width, *height, JpegColor::Rgb, quality)
        }
        PixelBuffer::U16 { .. } => Err(MilkError::Encode(
            "plain JPEG requires 8-bit SDR buffer; use -t uhdr or --hdr for Gain Map JPEG"
                .to_string(),
        )),
    }
}

/// Encodes an Ultra HDR JPEG (ISO 21496-1 + Adobe XMP hdrgm + MPF) from a 16-bit HDR buffer,
/// or a plain IEC 61966-2-1 sRGB JPEG when the source buffer is already 8-bit SDR.
pub fn encode_uhdr(
    buf: &PixelBuffer,
    algo: ToneMapAlgo,
    quality: u8,
) -> Result<Vec<u8>, MilkError> {
    match buf {
        PixelBuffer::U8 { .. } => encode_plain_jpeg(buf, quality),
        PixelBuffer::U16 {
            width,
            height,
            channels,
            data,
            color,
            clli,
            ..
        } => {
            let w = *width as usize;
            let h = *height as usize;
            let ch = channels.count();
            let ref_lum = color.effective_reference_lum();
            let src_min = color.min_lum.max(0.0);
            let src_max = color.effective_max_lum();
            let gamut_mat = primaries_to_srgb_matrix(color.primaries);

            let mut hdr_f32_bytes = vec![0u8; w * h * 16];
            let mut sdr_rgb = vec![0u8; w * h * 3];

            hdr_f32_bytes
                .par_chunks_exact_mut(w * 16)
                .zip(sdr_rgb.par_chunks_exact_mut(w * 3))
                .zip(data.par_chunks_exact(w * ch))
                .for_each(|((hdr_row, sdr_row), src_row)| {
                    for x in 0..w {
                        let s_off = x * ch;
                        let mut rgb = [0.0f64; 3];
                        for (c, slot) in rgb.iter_mut().enumerate() {
                            let e = src_row[s_off + c] as f64 / 65535.0;
                            *slot = match color.transfer {
                                TransferFunction::St2084Pq => pq_to_luminance(e) / ref_lum,
                                TransferFunction::Hlg => hlg_to_linear(e) * (src_max / ref_lum),
                                TransferFunction::ExtLinear => e * (src_max / ref_lum),
                                _ => e.powf(2.2),
                            };
                        }
                        if let Some(m) = gamut_mat {
                            rgb = [
                                m[0][0] * rgb[0] + m[0][1] * rgb[1] + m[0][2] * rgb[2],
                                m[1][0] * rgb[0] + m[1][1] * rgb[1] + m[1][2] * rgb[2],
                                m[2][0] * rgb[0] + m[2][1] * rgb[1] + m[2][2] * rgb[2],
                            ];
                        }

                        let h_off = x * 16;
                        hdr_row[h_off..h_off + 4]
                            .copy_from_slice(&(rgb[0].max(0.0) as f32).to_le_bytes());
                        hdr_row[h_off + 4..h_off + 8]
                            .copy_from_slice(&(rgb[1].max(0.0) as f32).to_le_bytes());
                        hdr_row[h_off + 8..h_off + 12]
                            .copy_from_slice(&(rgb[2].max(0.0) as f32).to_le_bytes());
                        hdr_row[h_off + 12..h_off + 16].copy_from_slice(&1.0f32.to_le_bytes());

                        let d_off = x * 3;
                        let mapped_rgb = match algo {
                            ToneMapAlgo::Clip => [
                                rgb[0].clamp(0.0, 1.0),
                                rgb[1].clamp(0.0, 1.0),
                                rgb[2].clamp(0.0, 1.0),
                            ],
                            ToneMapAlgo::Bt2390 => [
                                bt2390_eetf(rgb[0], ref_lum, src_min, src_max, 0.0, ref_lum),
                                bt2390_eetf(rgb[1], ref_lum, src_min, src_max, 0.0, ref_lum),
                                bt2390_eetf(rgb[2], ref_lum, src_min, src_max, 0.0, ref_lum),
                            ],
                            ToneMapAlgo::Agx => apply_agx(rgb),
                        };
                        for (c, v) in mapped_rgb.into_iter().enumerate() {
                            sdr_row[d_off + c] =
                                (srgb_oetf(v) * 255.0).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                });

            let peak_lum = clli
                .map(|c| c.max_cll)
                .filter(|&v| v > ref_lum)
                .unwrap_or(src_max);
            let max_boost = (peak_lum / ref_lum).clamp(1.0, 64.0) as f32;

            let hdr_img = RawImage {
                width: *width,
                height: *height,
                format: UhdrFormat::Rgba32F,
                gamut: ColorGamut::Bt709,
                transfer: ColorTransfer::Linear,
                data: hdr_f32_bytes,
                stride: *width * 16,
            };
            let sdr_img = RawImage {
                width: *width,
                height: *height,
                format: UhdrFormat::Rgb8,
                gamut: ColorGamut::Bt709,
                transfer: ColorTransfer::Srgb,
                data: sdr_rgb.clone(),
                stride: *width * 3,
            };

            let gm_cfg = GainMapConfig {
                scale_factor: GAINMAP_SCALE_FACTOR,
                min_boost: 1.0,
                max_boost,
                alternate_hdr_headroom: max_boost,
                ..GainMapConfig::default()
            };

            let (gainmap, metadata) = compute_gainmap(&hdr_img, &sdr_img, &gm_cfg, Unstoppable)
                .map_err(|e| MilkError::Encode(e.to_string()))?;

            let sdr_jpeg = encode_jpeg(&sdr_rgb, *width, *height, JpegColor::Rgb, quality)?;
            let gm_jpeg = encode_jpeg(
                &gainmap.data,
                gainmap.width,
                gainmap.height,
                JpegColor::Luma,
                GAINMAP_JPEG_QUALITY,
            )?;

            ultrahdr_rs::encode_ultrahdr(&sdr_jpeg, &gm_jpeg, &metadata, ColorGamut::Bt709)
                .map_err(|e| MilkError::Encode(e.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::color::{ColorDesc, ColorSource, Primaries};
    use crate::model::frame::{Channels, ContentLightLevel};

    #[test]
    fn encodes_plain_jpeg() {
        let mut buf = PixelBuffer::new_u8(16, 16, Channels::Rgb);
        if let PixelBuffer::U8 { data, .. } = &mut buf {
            data.fill(128);
        }
        let bytes = encode_plain_jpeg(&buf, 92).unwrap();
        assert_eq!(&bytes[0..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn encodes_valid_ultrahdr_jpeg() {
        let color = ColorDesc {
            primaries: Primaries::Bt2020,
            transfer: TransferFunction::St2084Pq,
            min_lum: 0.0,
            max_lum: 1000.0,
            reference_lum: 203.0,
            source: ColorSource::WaylandColorManager,
        };
        let mut buf = PixelBuffer::new_u16(16, 16, Channels::Rgb, color);
        if let PixelBuffer::U16 { data, clli, .. } = &mut buf {
            data.fill(45000);
            *clli = Some(ContentLightLevel {
                max_cll: 1000.0,
                max_fall: 500.0,
            });
        }
        let bytes = encode_uhdr(&buf, ToneMapAlgo::Bt2390, 92).unwrap();
        assert_eq!(&bytes[0..2], &[0xFF, 0xD8]);
        assert!(bytes.windows(5).any(|w| w == b"hdrgm"));
    }
}
