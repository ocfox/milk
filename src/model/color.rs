/// Known color primaries matching `wp_color_manager_v1::primaries` and CICP values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Primaries {
    #[default]
    Srgb,
    Bt2020,
    DisplayP3,
    Unknown(u32),
}

impl Primaries {
    pub fn from_wp_named(val: u32) -> Self {
        match val {
            1 => Self::Srgb,
            4 => Self::DisplayP3,
            5 => Self::Bt2020,
            other => Self::Unknown(other),
        }
    }

    /// ITU-T H.273 CICP colour primaries code point.
    pub fn cicp(self) -> u8 {
        match self {
            Self::Srgb => 1,
            Self::Bt2020 => 9,
            Self::DisplayP3 => 12,
            Self::Unknown(_) => 2,
        }
    }
}

/// Known transfer functions matching `wp_color_manager_v1::transfer_function`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransferFunction {
    #[default]
    Gamma22,
    Bt1886,
    Srgb,
    ExtLinear,
    St2084Pq,
    Hlg,
    Unknown(u32),
}

impl TransferFunction {
    pub fn from_wp_named(val: u32) -> Self {
        match val {
            1 => Self::Bt1886,
            2 => Self::Gamma22,
            7 => Self::ExtLinear,
            9 => Self::Srgb,
            11 => Self::St2084Pq,
            12 => Self::Hlg,
            other => Self::Unknown(other),
        }
    }

    /// ITU-T H.273 CICP transfer characteristics code point.
    pub fn cicp(self) -> u8 {
        match self {
            Self::Bt1886 => 1,
            Self::Gamma22 => 4,
            Self::ExtLinear => 8,
            Self::Srgb => 13,
            Self::St2084Pq => 16,
            Self::Hlg => 18,
            Self::Unknown(_) => 2,
        }
    }

    pub fn is_hdr(self) -> bool {
        matches!(self, Self::St2084Pq | Self::Hlg | Self::ExtLinear)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSource {
    WaylandColorManager,
    #[default]
    AssumedSrgb,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorDesc {
    pub primaries: Primaries,
    pub transfer: TransferFunction,
    pub min_lum: f64,
    pub max_lum: f64,
    pub reference_lum: f64,
    pub source: ColorSource,
}

impl Default for ColorDesc {
    fn default() -> Self {
        Self {
            primaries: Primaries::Srgb,
            transfer: TransferFunction::Gamma22,
            min_lum: 0.2,
            max_lum: 80.0,
            reference_lum: 80.0,
            source: ColorSource::AssumedSrgb,
        }
    }
}

impl ColorDesc {
    pub fn is_hdr(&self) -> bool {
        self.transfer.is_hdr()
    }

    pub fn effective_reference_lum(&self) -> f64 {
        if self.reference_lum > 0.0 {
            self.reference_lum
        } else {
            203.0
        }
    }

    pub fn effective_max_lum(&self) -> f64 {
        if self.max_lum > self.effective_reference_lum() {
            self.max_lum
        } else {
            1000.0
        }
    }
}
