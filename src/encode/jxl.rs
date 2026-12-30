use crate::cli::Config;
use crate::error::MilkError;
use crate::model::color::{ColorDesc, Primaries, TransferFunction};
use crate::model::frame::PixelBuffer;
use jpegxl_rs::encode::{ColorEncoding, EncoderFrame, EncoderSpeed, ImageInfo};
use jpegxl_rs::{ThreadsRunner, encoder_builder};
use jpegxl_sys::color::color_encoding::{
    JxlColorEncoding, JxlColorSpace, JxlPrimaries, JxlRenderingIntent, JxlTransferFunction,
    JxlWhitePoint,
};

pub fn map_speed(speed: u32) -> EncoderSpeed {
    match speed {
        1 => EncoderSpeed::Lightning,
        2 => EncoderSpeed::Thunder,
        3 => EncoderSpeed::Falcon,
        4 => EncoderSpeed::Cheetah,
        5 => EncoderSpeed::Hare,
        6 => EncoderSpeed::Wombat,
        7 => EncoderSpeed::Squirrel,
        8 => EncoderSpeed::Kitten,
        9 => EncoderSpeed::Tortoise,
        _ => EncoderSpeed::Glacier,
    }
}

fn jxl_color_encoding(color: &ColorDesc) -> ColorEncoding {
    let primaries = match color.primaries {
        Primaries::Bt2020 => JxlPrimaries::Rec2100,
        Primaries::DisplayP3 => JxlPrimaries::P3,
        Primaries::Srgb | Primaries::Unknown(_) => JxlPrimaries::SRgb,
    };
    let transfer_function = match color.transfer {
        TransferFunction::St2084Pq => JxlTransferFunction::PQ,
        TransferFunction::Hlg => JxlTransferFunction::HLG,
        TransferFunction::ExtLinear => JxlTransferFunction::Linear,
        TransferFunction::Gamma22 => JxlTransferFunction::Gamma,
        TransferFunction::Bt1886 => JxlTransferFunction::BT709,
        TransferFunction::Srgb | TransferFunction::Unknown(_) => JxlTransferFunction::SRGB,
    };
    let gamma = if color.transfer == TransferFunction::Gamma22 {
        1.0 / 2.2
    } else {
        0.0
    };

    ColorEncoding::Custom(JxlColorEncoding {
        color_space: JxlColorSpace::Rgb,
        white_point: JxlWhitePoint::D65,
        white_point_xy: [0.3127, 0.3290],
        primaries,
        primaries_red_xy: [0.0, 0.0],
        primaries_green_xy: [0.0, 0.0],
        primaries_blue_xy: [0.0, 0.0],
        transfer_function,
        gamma,
        rendering_intent: JxlRenderingIntent::Perceptual,
    })
}

/// Encodes `buf` via `jpegxl-rs 0.17` / `libjxl 0.13` with native 16-bit HDR metadata support.
pub fn encode_jxl(buf: &PixelBuffer, config: &Config) -> Result<Vec<u8>, MilkError> {
    let runner = ThreadsRunner::default();
    let lossless = !config.jxl_lossy;
    let speed = map_speed(config.jxl_speed);

    match buf {
        PixelBuffer::U8 {
            width,
            height,
            channels,
            data,
            ..
        } => {
            let mut encoder = encoder_builder()
                .parallel_runner(&runner)
                .has_alpha(channels.has_alpha())
                .speed(speed)
                .lossless(lossless)
                .quality(if lossless { 0.0 } else { config.jxl_quality })
                .uses_original_profile(lossless)
                .build()
                .map_err(|e| MilkError::Encode(e.to_string()))?;
            let frame = EncoderFrame::new(data).num_channels(channels.count() as u32);
            encoder
                .encode_frame(&frame, *width, *height)
                .map_err(|e| MilkError::Encode(e.to_string()))
        }
        PixelBuffer::U16 {
            width,
            height,
            channels,
            data,
            color,
            ..
        } => {
            let encoding = jxl_color_encoding(color);
            // Per ISO/IEC 18181-1, ST.2084 PQ is absolute with a 10,000 cd/m² ceiling.
            let target_intensity = if color.transfer == TransferFunction::St2084Pq {
                10000.0
            } else {
                color.effective_max_lum() as f32
            };
            let mut encoder = encoder_builder()
                .parallel_runner(&runner)
                .has_alpha(channels.has_alpha())
                .speed(speed)
                .lossless(lossless)
                .quality(if lossless { 0.0 } else { config.jxl_quality })
                .uses_original_profile(true)
                .color_encoding(encoding)
                .target_intensity(target_intensity)
                .build()
                .map_err(|e| MilkError::Encode(e.to_string()))?;
            let info = ImageInfo::builder()
                .width(*width)
                .height(*height)
                .bits_per_sample(16)
                .has_alpha(channels.has_alpha())
                .build();
            let mut session = encoder
                .session(&info)
                .map_err(|e| MilkError::Encode(e.to_string()))?;
            let frame = EncoderFrame::new(data).num_channels(channels.count() as u32);
            session
                .add_frame(&frame)
                .map_err(|e| MilkError::Encode(e.to_string()))?;
            session.finish().map_err(|e| MilkError::Encode(e.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ImageFormat, ToneMapAlgo};
    use crate::model::color::ColorSource;
    use crate::model::frame::Channels;

    fn test_config() -> Config {
        Config {
            cursor: false,
            select: false,
            geometry: None,
            output: None,
            toplevel: None,
            format: ImageFormat::Jxl,
            hdr: false,
            tonemap: ToneMapAlgo::Bt2390,
            png_level: 0,
            jpeg_quality: 92,
            jxl_speed: 1,
            jxl_lossy: false,
            jxl_quality: 1.0,
            delay: 0.0,
            copy: false,
            stdout: false,
            verbose: false,
            target: None,
        }
    }

    #[test]
    fn encodes_sdr_and_hdr16_jxl() {
        let mut sdr = PixelBuffer::new_u8(4, 4, Channels::Rgb);
        if let PixelBuffer::U8 { data, .. } = &mut sdr {
            data.fill(200);
        }
        assert!(!encode_jxl(&sdr, &test_config()).unwrap().is_empty());

        let hdr_color = ColorDesc {
            primaries: Primaries::Bt2020,
            transfer: TransferFunction::St2084Pq,
            min_lum: 0.005,
            max_lum: 1000.0,
            reference_lum: 203.0,
            source: ColorSource::WaylandColorManager,
        };
        let hdr = PixelBuffer::new_u16(4, 4, Channels::Rgb, hdr_color);
        assert!(!encode_jxl(&hdr, &test_config()).unwrap().is_empty());
    }
}
