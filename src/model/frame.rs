use crate::model::color::ColorDesc;
use crate::model::pixel::{Geometry, PixelFormat};
use crate::wayland::shm::ShmBuffer;

/// Wayland `wl_output::Transform` applied by the compositor to captured buffer contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BufferTransform {
    #[default]
    Normal,
    Rot90,
    Rot180,
    Rot270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl BufferTransform {
    /// Returns true when the buffer axes are swapped relative to the upright logical image.
    #[inline]
    pub const fn is_swapped(self) -> bool {
        matches!(
            self,
            Self::Rot90 | Self::Rot270 | Self::Flipped90 | Self::Flipped270
        )
    }

    /// Returns the upright image dimensions `(width, height)` for a raw buffer of `(buf_w, buf_h)`.
    #[inline]
    pub const fn upright_size(self, buf_w: u32, buf_h: u32) -> (u32, u32) {
        if self.is_swapped() {
            (buf_h, buf_w)
        } else {
            (buf_w, buf_h)
        }
    }

    /// Maps an upright logical pixel `(sx, sy)` inside `(uw, uh)` to raw buffer coordinates `(bx, by)`.
    #[inline]
    pub const fn map_to_buffer(self, sx: usize, sy: usize, uw: usize, uh: usize) -> (usize, usize) {
        match self {
            Self::Normal => (sx, sy),
            Self::Rot90 => (sy, uw - 1 - sx),
            Self::Rot180 => (uw - 1 - sx, uh - 1 - sy),
            Self::Rot270 => (uh - 1 - sy, sx),
            Self::Flipped => (uw - 1 - sx, sy),
            Self::Flipped90 => (sy, sx),
            Self::Flipped180 => (sx, uh - 1 - sy),
            Self::Flipped270 => (uh - 1 - sy, uw - 1 - sx),
        }
    }
}

/// Borrowed raw pixel view from a captured compositor buffer.
pub struct RawFrame<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub transform: BufferTransform,
    pub color: ColorDesc,
}

impl RawFrame<'_> {
    #[inline]
    pub const fn upright_size(&self) -> (u32, u32) {
        self.transform.upright_size(self.width, self.height)
    }
}

/// Output frame backed directly by its captured `memfd` SHM buffer (zero copy).
pub struct CapturedOutput {
    pub logical_rect: Geometry,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub transform: BufferTransform,
    pub color: ColorDesc,
    /// Physical pixel density as `(pixels_per_meter_x, pixels_per_meter_y)` for PNG `pHYs`.
    pub ppm: Option<(u32, u32)>,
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
            transform: self.transform,
            color: self.color,
        }
    }

    #[inline]
    pub const fn upright_size(&self) -> (u32, u32) {
        self.transform.upright_size(self.width, self.height)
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
        ppm: Option<(u32, u32)>,
        data: Vec<u8>,
    },
    U16 {
        width: u32,
        height: u32,
        channels: Channels,
        ppm: Option<(u32, u32)>,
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
            ppm: None,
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
            ppm: None,
            data: vec![0u16; len],
            color,
            clli: None,
        }
    }

    pub fn set_ppm(&mut self, ppm: Option<(u32, u32)>) {
        match self {
            Self::U8 { ppm: dst, .. } | Self::U16 { ppm: dst, .. } => *dst = ppm,
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::U8 { width, height, .. } | Self::U16 { width, height, .. } => (*width, *height),
        }
    }
}
