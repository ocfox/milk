pub mod jxl;
pub mod png;

use crate::cli::{Config, ImageFormat};
use crate::error::MilkError;
use crate::model::frame::PixelBuffer;

pub fn encode(buf: &PixelBuffer, config: &Config) -> Result<Vec<u8>, MilkError> {
    match config.format {
        ImageFormat::Png => png::encode_png(buf, config.png_level),
        ImageFormat::Jxl => jxl::encode_jxl(buf, config),
    }
}
