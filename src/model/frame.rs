use crate::model::color::ColorDesc;
use crate::model::pixel::{Geometry, PixelFormat};
use crate::wayland::shm::ShmBuffer;

/// Borrowed raw pixel view from a captured compositor buffer.
pub struct RawFrame<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub y_invert: bool,
    pub color: ColorDesc,
}

/// Output frame backed directly by its captured `memfd` SHM buffer (zero copy).
pub struct CapturedOutput {
    pub logical_rect: Geometry,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub y_invert: bool,
    pub color: ColorDesc,
    pub shm: ShmBuffer,
}

impl CapturedOutput {
    pub fn as_raw(&self) -> RawFrame<'_> {
        RawFrame {
            data: self.shm.as_slice(),
            width: self.width,
            height: self.height,
            stride: self.stride,
            format: self.format,
            y_invert: self.y_invert,
            color: self.color,
        }
    }
}

/// Per-frame HDR content light level measured from actual pixel values (CEA-861.3 / PNG 3.0 `cLLI`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ContentLightLevel {
    /// Maximum single-pixel `max(R, G, B)` luminance in cd/m².
    pub max_cll: f64,
    /// Mean across the frame of per-pixel `max(R, G, B)` luminance in cd/m².
    pub max_fall: f64,
}

/// Tightly packed RGBA output buffer ready for encoding.
pub enum PixelBuffer {
    Rgba8 {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    Rgba16 {
        width: u32,
        height: u32,
        data: Vec<u16>,
        color: ColorDesc,
        clli: Option<ContentLightLevel>,
    },
}

impl PixelBuffer {
    pub fn new_rgba8(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .expect("Rgba8 buffer size overflow");
        Self::Rgba8 {
            width,
            height,
            data: vec![0u8; len],
        }
    }

    pub fn new_rgba16(width: u32, height: u32, color: ColorDesc) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .expect("Rgba16 buffer size overflow");
        Self::Rgba16 {
            width,
            height,
            data: vec![0u16; len],
            color,
            clli: None,
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgba8 { width, height, .. } | Self::Rgba16 { width, height, .. } => {
                (*width, *height)
            }
        }
    }
}
