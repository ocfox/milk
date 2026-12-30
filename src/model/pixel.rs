use crate::error::MilkError;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Xrgb8888,
    Argb8888,
    Xbgr8888,
    Abgr8888,
    Rgba8888,
    Rgbx8888,
    Bgra8888,
    Bgrx8888,

    Xrgb2101010,
    Argb2101010,
    Xbgr2101010,
    Abgr2101010,

    Unsupported(u32),
}

const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b > 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

impl PixelFormat {
    pub const DRM_FORMAT_ARGB8888: u32 = 0x34325241; // 'AR24'
    pub const DRM_FORMAT_XRGB8888: u32 = 0x34325258; // 'XR24'
    pub const DRM_FORMAT_ABGR8888: u32 = 0x34324241; // 'AB24'
    pub const DRM_FORMAT_XBGR8888: u32 = 0x34324258; // 'XB24'
    pub const DRM_FORMAT_RGBA8888: u32 = 0x34324152; // 'RA24'
    pub const DRM_FORMAT_RGBX8888: u32 = 0x34325852; // 'RX24'
    pub const DRM_FORMAT_BGRA8888: u32 = 0x34324142; // 'BA24'
    pub const DRM_FORMAT_BGRX8888: u32 = 0x34325842; // 'BX24'

    pub const DRM_FORMAT_ARGB2101010: u32 = 0x30335241; // 'AR30'
    pub const DRM_FORMAT_XRGB2101010: u32 = 0x30335258; // 'XR30'
    pub const DRM_FORMAT_ABGR2101010: u32 = 0x30334241; // 'AB30'
    pub const DRM_FORMAT_XBGR2101010: u32 = 0x30334258; // 'XB30'

    pub fn from_fourcc(fourcc: u32) -> Self {
        match fourcc {
            0 => Self::Argb8888,
            1 => Self::Xrgb8888,
            Self::DRM_FORMAT_ARGB8888 => Self::Argb8888,
            Self::DRM_FORMAT_XRGB8888 => Self::Xrgb8888,
            Self::DRM_FORMAT_ABGR8888 => Self::Abgr8888,
            Self::DRM_FORMAT_XBGR8888 => Self::Xbgr8888,
            Self::DRM_FORMAT_RGBA8888 => Self::Rgba8888,
            Self::DRM_FORMAT_RGBX8888 => Self::Rgbx8888,
            Self::DRM_FORMAT_BGRA8888 => Self::Bgra8888,
            Self::DRM_FORMAT_BGRX8888 => Self::Bgrx8888,
            Self::DRM_FORMAT_ARGB2101010 => Self::Argb2101010,
            Self::DRM_FORMAT_XRGB2101010 => Self::Xrgb2101010,
            Self::DRM_FORMAT_ABGR2101010 => Self::Abgr2101010,
            Self::DRM_FORMAT_XBGR2101010 => Self::Xbgr2101010,
            other => Self::Unsupported(other),
        }
    }

    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        4
    }

    /// Computes a stride aligned to `lcm(4, bytes_per_pixel)` matching Pixman/compositor
    /// alignment requirements (e.g. for future non-32bpp formats).
    pub fn aligned_stride(self, width: u32) -> Option<u32> {
        let bpp = self.bytes_per_pixel();
        let lcm = 4 * bpp / gcd(4, bpp);
        let raw = width.checked_mul(bpp)?;
        let rem = raw % lcm;
        if rem == 0 {
            Some(raw)
        } else {
            raw.checked_add(lcm - rem)
        }
    }

    #[inline]
    pub fn is_10bit(self) -> bool {
        matches!(
            self,
            Self::Xrgb2101010 | Self::Argb2101010 | Self::Xbgr2101010 | Self::Abgr2101010
        )
    }

    /// Returns `true` only when the source format actually carries an alpha channel.
    /// `Xrgb*` / `Xbgr*` formats have padding bytes, not alpha.
    #[inline]
    pub fn has_alpha(self) -> bool {
        matches!(
            self,
            Self::Argb8888
                | Self::Abgr8888
                | Self::Rgba8888
                | Self::Bgra8888
                | Self::Argb2101010
                | Self::Abgr2101010
        )
    }

    /// Lower score is preferred when negotiating SHM formats.
    /// Desktop outputs are opaque, so `X*` formats beat `A*` formats (emitting
    /// strict 3-channel RGB and enabling zero-copy `Xrgb8888` overlay preview).
    pub fn priority(self, prefer_10bit: bool) -> Option<u8> {
        match (self, prefer_10bit) {
            (Self::Xbgr2101010, true) => Some(0),
            (Self::Xrgb2101010, true) => Some(1),
            (Self::Abgr2101010, true) => Some(2),
            (Self::Argb2101010, true) => Some(3),
            (Self::Xrgb8888, _) => Some(10),
            (Self::Xbgr8888, _) => Some(11),
            (Self::Rgbx8888, _) => Some(12),
            (Self::Bgrx8888, _) => Some(13),
            (Self::Abgr8888, _) => Some(14),
            (Self::Argb8888, _) => Some(15),
            (Self::Rgba8888, _) => Some(16),
            (Self::Bgra8888, _) => Some(17),
            (Self::Xbgr2101010, false) => Some(20),
            (Self::Xrgb2101010, false) => Some(21),
            (Self::Abgr2101010, false) => Some(22),
            (Self::Argb2101010, false) => Some(23),
            (Self::Unsupported(_), _) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Geometry {
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.width as i32)
    }

    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.height as i32)
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Self {
                x: x0,
                y: y0,
                width: (x1 - x0) as u32,
                height: (y1 - y0) as u32,
            })
        } else {
            None
        }
    }
}

impl FromStr for Geometry {
    type Err = MilkError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut words = s.split_whitespace();
        let pos_part = words
            .next()
            .ok_or_else(|| MilkError::InvalidGeometry(s.to_string()))?;
        let size_part = words
            .next()
            .ok_or_else(|| MilkError::InvalidGeometry(s.to_string()))?;

        let (x_str, y_str) = pos_part
            .split_once(',')
            .ok_or_else(|| MilkError::InvalidGeometry(s.to_string()))?;
        let (w_str, h_str) = size_part
            .split_once('x')
            .ok_or_else(|| MilkError::InvalidGeometry(s.to_string()))?;

        let x = x_str
            .parse::<i32>()
            .map_err(|_| MilkError::InvalidGeometry(s.to_string()))?;
        let y = y_str
            .parse::<i32>()
            .map_err(|_| MilkError::InvalidGeometry(s.to_string()))?;
        let width = w_str
            .parse::<u32>()
            .map_err(|_| MilkError::InvalidGeometry(s.to_string()))?;
        let height = h_str
            .parse::<u32>()
            .map_err(|_| MilkError::InvalidGeometry(s.to_string()))?;

        if width == 0 || height == 0 {
            return Err(MilkError::InvalidGeometry(
                "width and height must be > 0".to_string(),
            ));
        }

        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_geometry_with_optional_output_suffix() {
        let g: Geometry = "100,200 300x400".parse().unwrap();
        assert_eq!(
            g,
            Geometry {
                x: 100,
                y: 200,
                width: 300,
                height: 400
            }
        );
        let g2: Geometry = "0,0 3840x2160 DP-1".parse().unwrap();
        assert_eq!(g2.width, 3840);
        assert!("0,0 0x100".parse::<Geometry>().is_err());
    }

    #[test]
    fn intersects_rects_cleanly() {
        let a = Geometry {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let b = Geometry {
            x: 1800,
            y: 100,
            width: 500,
            height: 200,
        };
        assert_eq!(
            a.intersect(b),
            Some(Geometry {
                x: 1800,
                y: 100,
                width: 120,
                height: 200
            })
        );
        let c = Geometry {
            x: 2000,
            y: 0,
            width: 100,
            height: 100,
        };
        assert_eq!(a.intersect(c), None);
    }
}
