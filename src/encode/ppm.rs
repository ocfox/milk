use crate::error::MilkError;
use crate::model::frame::PixelBuffer;

/// Encodes `buf` as Netpbm binary PPM (`P6`).
///
/// Emits `maxval = 255` for 8-bit buffers and big-endian `maxval = 65535`
/// for 16-bit HDR buffers. Any alpha channel is dropped as PPM only holds RGB.
pub fn encode_ppm(buf: &PixelBuffer) -> Result<Vec<u8>, MilkError> {
    match buf {
        PixelBuffer::U8 {
            width,
            height,
            channels,
            data,
            ..
        } => {
            let header = format!("P6\n{width} {height}\n255\n");
            let px_count = (*width as usize)
                .checked_mul(*height as usize)
                .ok_or_else(|| MilkError::Encode("PPM dimensions overflow".to_string()))?;
            let rgb_bytes = px_count
                .checked_mul(3)
                .ok_or_else(|| MilkError::Encode("PPM size overflow".to_string()))?;
            let mut out = Vec::with_capacity(header.len() + rgb_bytes);
            out.extend_from_slice(header.as_bytes());
            if channels.count() == 3 {
                out.extend_from_slice(data);
            } else {
                for px in data.as_chunks::<4>().0 {
                    out.extend_from_slice(&[px[0], px[1], px[2]]);
                }
            }
            Ok(out)
        }
        PixelBuffer::U16 {
            width,
            height,
            channels,
            data,
            ..
        } => {
            let header = format!("P6\n{width} {height}\n65535\n");
            let px_count = (*width as usize)
                .checked_mul(*height as usize)
                .ok_or_else(|| MilkError::Encode("PPM dimensions overflow".to_string()))?;
            let rgb_bytes = px_count
                .checked_mul(6)
                .ok_or_else(|| MilkError::Encode("PPM size overflow".to_string()))?;
            let mut out = Vec::with_capacity(header.len() + rgb_bytes);
            out.extend_from_slice(header.as_bytes());
            let ch = channels.count();
            for chunk in data.chunks_exact(ch) {
                out.extend_from_slice(&chunk[0].to_be_bytes());
                out.extend_from_slice(&chunk[1].to_be_bytes());
                out.extend_from_slice(&chunk[2].to_be_bytes());
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::color::ColorDesc;
    use crate::model::frame::Channels;

    #[test]
    fn encodes_u8_rgb_and_rgba_ppm() {
        let mut rgb = PixelBuffer::new_u8(2, 1, Channels::Rgb);
        if let PixelBuffer::U8 { data, .. } = &mut rgb {
            data.copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        }
        assert_eq!(encode_ppm(&rgb).unwrap(), b"P6\n2 1\n255\n\x01\x02\x03\x04\x05\x06");

        let mut rgba = PixelBuffer::new_u8(1, 1, Channels::Rgba);
        if let PixelBuffer::U8 { data, .. } = &mut rgba {
            data.copy_from_slice(&[10, 20, 30, 128]);
        }
        assert_eq!(encode_ppm(&rgba).unwrap(), b"P6\n1 1\n255\n\x0a\x14\x1e");
    }

    #[test]
    fn encodes_u16_big_endian_ppm() {
        let mut buf = PixelBuffer::new_u16(1, 1, Channels::Rgb, ColorDesc::default());
        if let PixelBuffer::U16 { data, .. } = &mut buf {
            data.copy_from_slice(&[0x0102, 0x0304, 0x0506]);
        }
        assert_eq!(
            encode_ppm(&buf).unwrap(),
            b"P6\n1 1\n65535\n\x01\x02\x03\x04\x05\x06"
        );
    }
}
