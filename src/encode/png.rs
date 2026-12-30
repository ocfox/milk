use crate::error::MilkError;
use crate::model::color::ColorDesc;
use crate::model::frame::{ContentLightLevel, PixelBuffer};
use png::chunk::ChunkType;
use png::{BitDepth, ColorType, Compression, DeflateCompression, Encoder, Filter};

const CHUNK_CICP: ChunkType = ChunkType(*b"cICP");
const CHUNK_MDCV: ChunkType = ChunkType(*b"mDCV");
const CHUNK_CLLI: ChunkType = ChunkType(*b"cLLI");
const CHUNK_PHYS: ChunkType = ChunkType(*b"pHYs");

fn write_phys_chunk<W: std::io::Write>(
    writer: &mut png::Writer<W>,
    ppm: Option<(u32, u32)>,
) -> Result<(), MilkError> {
    if let Some((px_x, px_y)) = ppm
        && px_x > 0
        && px_y > 0
    {
        let mut phys = [0u8; 9];
        phys[0..4].copy_from_slice(&px_x.to_be_bytes());
        phys[4..8].copy_from_slice(&px_y.to_be_bytes());
        phys[8] = 1; // unit specifier: meter
        writer
            .write_chunk(CHUNK_PHYS, &phys)
            .map_err(|e| MilkError::Encode(e.to_string()))?;
    }
    Ok(())
}

fn write_hdr_chunks<W: std::io::Write>(
    writer: &mut png::Writer<W>,
    color: &ColorDesc,
    clli: Option<ContentLightLevel>,
) -> Result<(), MilkError> {
    // PNG 3.0 cICP chunk (4 bytes): primaries, transfer, matrix (0=RGB), full_range (1)
    let cicp = [color.primaries.cicp(), color.transfer.cicp(), 0u8, 1u8];
    writer
        .write_chunk(CHUNK_CICP, &cicp)
        .map_err(|e| MilkError::Encode(e.to_string()))?;

    // PNG 3.0 mDCV chunk (24 bytes): standard chromaticities (0.00002 units) + max/min lum (0.0001 cd/m²)
    let (rx, ry, gx, gy, bx, by) = match color.primaries {
        crate::model::color::Primaries::Bt2020 => (35400u16, 14600u16, 8500u16, 39850u16, 6550u16, 2300u16),
        crate::model::color::Primaries::DisplayP3 => (34000, 16000, 13250, 34500, 7500, 3000),
        _ => (32000, 16500, 15000, 30000, 7500, 3000),
    };
    let (wx, wy) = (15635u16, 16450u16); // CIE D65
    let max_lum = (color.effective_max_lum() * 10000.0).round() as u32;
    let min_lum = (color.min_lum.max(0.0) * 10000.0).round() as u32;

    let mut mdcv = [0u8; 24];
    mdcv[0..2].copy_from_slice(&rx.to_be_bytes());
    mdcv[2..4].copy_from_slice(&ry.to_be_bytes());
    mdcv[4..6].copy_from_slice(&gx.to_be_bytes());
    mdcv[6..8].copy_from_slice(&gy.to_be_bytes());
    mdcv[8..10].copy_from_slice(&bx.to_be_bytes());
    mdcv[10..12].copy_from_slice(&by.to_be_bytes());
    mdcv[12..14].copy_from_slice(&wx.to_be_bytes());
    mdcv[14..16].copy_from_slice(&wy.to_be_bytes());
    mdcv[16..20].copy_from_slice(&max_lum.to_be_bytes());
    mdcv[20..24].copy_from_slice(&min_lum.to_be_bytes());
    writer
        .write_chunk(CHUNK_MDCV, &mdcv)
        .map_err(|e| MilkError::Encode(e.to_string()))?;

    // PNG 3.0 cLLI chunk (8 bytes): real measured MaxCLL and MaxFALL (0.0001 cd/m²).
    if let Some(level) = clli {
        let cll = (level.max_cll.max(0.0) * 10000.0).round() as u32;
        let fall = (level.max_fall.max(0.0) * 10000.0).round() as u32;
        let mut bytes = [0u8; 8];
        bytes[0..4].copy_from_slice(&cll.to_be_bytes());
        bytes[4..8].copy_from_slice(&fall.to_be_bytes());
        writer
            .write_chunk(CHUNK_CLLI, &bytes)
            .map_err(|e| MilkError::Encode(e.to_string()))?;
    }

    Ok(())
}

    /// Encodes `buf` using pure-Rust `png 0.18` (`fdeflate` + `Filter::Up` for level 0,
    /// `flate2`/`zlib-rs` + `Filter::Adaptive` for 1-8, `Filter::MinEntropy` for 9).
    pub fn encode_png(buf: &PixelBuffer, level: u8) -> Result<Vec<u8>, MilkError> {
        let (width, height) = buf.dimensions();
        let mut out = Vec::with_capacity((width as usize * height as usize).min(16 * 1024 * 1024));
        {
            let mut encoder = Encoder::new(&mut out, width, height);

            match level {
                0 => {
                    encoder.set_deflate_compression(DeflateCompression::FdeflateUltraFast);
                    encoder.set_filter(Filter::Up);
                }
                1..=8 => {
                    encoder.set_deflate_compression(DeflateCompression::Level(level));
                    encoder.set_filter(Filter::Adaptive);
                }
                9 => {
                    encoder.set_deflate_compression(DeflateCompression::Level(9));
                    encoder.set_filter(Filter::MinEntropy);
                }
                _ => {
                    encoder.set_compression(Compression::High);
                    encoder.set_filter(Filter::Adaptive);
                }
            }

        match buf {
            PixelBuffer::U8 {
                channels,
                ppm,
                data,
                ..
            } => {
                encoder.set_color(if channels.has_alpha() {
                    ColorType::Rgba
                } else {
                    ColorType::Rgb
                });
                encoder.set_depth(BitDepth::Eight);
                encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| MilkError::Encode(e.to_string()))?;
                write_phys_chunk(&mut writer, *ppm)?;
                // Tag IEC 61966-2-1 sRGB explicitly via PNG 3.0 cICP as well.
                writer
                    .write_chunk(CHUNK_CICP, &[1u8, 13u8, 0u8, 1u8])
                    .map_err(|e| MilkError::Encode(e.to_string()))?;
                writer
                    .write_image_data(data)
                    .map_err(|e| MilkError::Encode(e.to_string()))?;
            }
            PixelBuffer::U16 {
                channels,
                ppm,
                data,
                color,
                clli,
                ..
            } => {
                encoder.set_color(if channels.has_alpha() {
                    ColorType::Rgba
                } else {
                    ColorType::Rgb
                });
                encoder.set_depth(BitDepth::Sixteen);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| MilkError::Encode(e.to_string()))?;
                write_phys_chunk(&mut writer, *ppm)?;
                write_hdr_chunks(&mut writer, color, *clli)?;
                // PNG 16-bit samples are big-endian.
                let mut be = Vec::with_capacity(data.len() * 2);
                for &sample in data {
                    be.extend_from_slice(&sample.to_be_bytes());
                }
                writer
                    .write_image_data(&be)
                    .map_err(|e| MilkError::Encode(e.to_string()))?;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::color::{ColorSource, Primaries, TransferFunction};
    use crate::model::frame::Channels;

    #[test]
    fn writes_valid_sdr_png() {
        let mut buf = PixelBuffer::new_u8(2, 2, Channels::Rgb);
        buf.set_ppm(Some((6400, 6400)));
        if let PixelBuffer::U8 { data, .. } = &mut buf {
            data.fill(180);
        }
        let bytes = encode_png(&buf, 0).unwrap();
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        // IHDR color type byte at offset 25 should be 2 (RGB, no alpha).
        assert_eq!(bytes[25], 2);
        let pos = bytes.windows(4).position(|w| w == b"pHYs").unwrap() + 4;
        assert_eq!(
            u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()),
            6400
        );
        assert_eq!(
            u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()),
            6400
        );
        assert_eq!(bytes[pos + 8], 1);
    }

    #[test]
    fn writes_hdr_png3_cicp_mdcv_clli_chunks() {
        let color = ColorDesc {
            primaries: Primaries::Bt2020,
            transfer: TransferFunction::St2084Pq,
            min_lum: 0.005,
            max_lum: 1000.0,
            reference_lum: 203.0,
            source: ColorSource::WaylandColorManager,
        };
        let mut buf = PixelBuffer::new_u16(2, 2, Channels::Rgb, color);
        if let PixelBuffer::U16 { clli, .. } = &mut buf {
            *clli = Some(ContentLightLevel {
                max_cll: 513.0,
                max_fall: 299.0,
            });
        }
        let bytes = encode_png(&buf, 0).unwrap();
        assert_eq!(bytes[25], 2); // RGB, no alpha
        assert!(bytes.windows(4).any(|w| w == b"cICP"));
        assert!(bytes.windows(4).any(|w| w == b"mDCV"));
        assert!(bytes.windows(4).any(|w| w == b"cLLI"));
        let pos = bytes.windows(4).position(|w| w == b"cLLI").unwrap() + 4;
        assert_eq!(
            u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()),
            5_130_000
        );
        assert_eq!(
            u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()),
            2_990_000
        );
    }
}
