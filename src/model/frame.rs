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

/// Channel layout for tightly packed output buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channels {
    Rgb,
    Rgba,
}

impl Channels {
    #[inline]
    pub fn count(self) -> usize {
        match self {
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    #[inline]
    pub fn has_alpha(self) -> bool {
        matches!(self, Self::Rgba)
    }
}

/// Tightly packed RGB or RGBA output buffer ready for encoding.
pub enum PixelBuffer {
    U8 {
        width: u32,
        height: u32,
        channels: Channels,
        data: Vec<u8>,
    },
    U16 {
        width: u32,
        height: u32,
        channels: Channels,
        data: Vec<u16>,
        color: ColorDesc,
        clli: Option<ContentLightLevel>,
    },
}

impl PixelBuffer {
    pub fn new_u8(width: u32, height: u32, channels: Channels) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(channels.count()))
            .expect("U8 buffer size overflow");
        Self::U8 {
            width,
            height,
            channels,
            data: vec![0u8; len],
        }
    }

    pub fn new_u16(width: u32, height: u32, channels: Channels, color: ColorDesc) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(channels.count()))
            .expect("U16 buffer size overflow");
        Self::U16 {
            width,
            height,
            channels,
            data: vec![0u16; len],
            color,
            clli: None,
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::U8 { width, height, .. } | Self::U16 { width, height, .. } => (*width, *height),
        }
    }
}
