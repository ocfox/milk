pub mod jxl;
pub mod png;
pub mod ppm;
pub mod uhdr;

use crate::cli::{Config, ImageFormat};
use crate::error::MilkError;
use crate::model::frame::PixelBuffer;

pub fn encode(buf: &PixelBuffer, config: &Config) -> Result<Vec<u8>, MilkError> {
    match config.format {
        ImageFormat::Png => png::encode_png(buf, config.png_level),
        ImageFormat::Ppm => ppm::encode_ppm(buf),
        ImageFormat::Jxl => jxl::encode_jxl(buf, config),
        ImageFormat::Jpeg => uhdr::encode_plain_jpeg(buf, config.jpeg_quality),
        ImageFormat::Uhdr => uhdr::encode_uhdr(buf, config.tonemap, config.jpeg_quality),
    }
}
