use crate::error::MilkError;
use crate::model::pixel::Geometry;
use argh::FromArgs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jxl,
    Jpeg,
    Uhdr,
}

impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jxl => "image/jxl",
            Self::Jpeg | Self::Uhdr => "image/jpeg",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jxl => "JXL",
            Self::Jpeg => "JPEG",
            Self::Uhdr => "UHDR",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMapAlgo {
    Clip,
    Bt2390,
    Agx,
}

impl ToneMapAlgo {
    fn parse(s: &str) -> Result<Self, MilkError> {
        match s {
            "clip" => Ok(Self::Clip),
            "bt2390" => Ok(Self::Bt2390),
            "agx" => Ok(Self::Agx),
            other => Err(MilkError::InvalidArgument(format!(
                "unknown tonemap algorithm '{other}' (expected clip, bt2390, or agx)"
            ))),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub cursor: bool,
    pub select: bool,
    pub geometry: Option<Geometry>,
    pub output: Option<String>,
    pub format: ImageFormat,
    pub hdr: bool,
    pub tonemap: ToneMapAlgo,
    pub png_level: u8,
    pub jxl_speed: u32,
    pub jxl_lossy: bool,
    pub jxl_quality: f32,
    pub delay: f64,
    pub copy: bool,
    pub stdout: bool,
    pub verbose: bool,
    pub target: Option<String>,
}

/// Sway-focused Wayland HDR screenshot utility.
#[derive(FromArgs, Debug)]
struct RawArgs {
    /// composite cursor onto the screenshot
    #[argh(switch, short = 'c')]
    cursor: bool,

    /// interactive freeze-frame region selector (built-in zwlr_layer_shell_v1 overlay)
    #[argh(switch, short = 's')]
    select: bool,

    /// capture a specific geometry (e.g. "X,Y WxH" from slurp)
    #[argh(option, short = 'g')]
    geometry: Option<String>,

    /// capture a specific Wayland output (e.g. "DP-1")
    #[argh(option, short = 'o')]
    output: Option<String>,

    /// output image type: "png", "jxl", "jpg", or "uhdr" (default: inferred from extension, else png)
    #[argh(option, short = 't')]
    format: Option<String>,

    /// preserve native 10/16-bit HDR data (PNG 3.0 cICP/mDCV/cLLI or JXL Rec.2100)
    #[argh(switch)]
    hdr: bool,

    /// HDR-to-SDR tone mapping algorithm: "bt2390" (default), "clip", or "agx"
    #[argh(option, default = "String::from(\"bt2390\")")]
    tonemap: String,

    /// PNG compression level (0=ultra-fast fdeflate, 1-9=zlib-rs)
    #[argh(option, short = 'l', default = "0")]
    level: u8,

    /// JXL encoding speed (1=Lightning fastest .. 10=Glacier slowest)
    #[argh(option, default = "1")]
    jxl_speed: u32,

    /// enable lossy VarDCT compression for JXL (default: lossless)
    #[argh(switch)]
    jxl_lossy: bool,

    /// butteraugli distance for lossy JXL (default: 1.0, lower = better)
    #[argh(option, default = "1.0")]
    jxl_quality: f32,

    /// delay capture by N seconds (useful for menus and tooltips)
    #[argh(option, default = "0.0")]
    delay: f64,

    /// copy encoded image to Wayland clipboard via ext-data-control-v1 (runs in background)
    #[argh(switch, short = 'C')]
    copy: bool,

    /// write raw image bytes directly to stdout
    #[argh(switch, long = "stdout")]
    stdout: bool,

    /// print capture/transform/encode timings to stderr
    #[argh(switch, short = 'v')]
    verbose: bool,

    /// output file path (or '-' for stdout)
    #[argh(positional)]
    target: Option<String>,
}

pub fn parse_config() -> Result<Option<Config>, MilkError> {
    let mut raw_args: Vec<String> = std::env::args().collect();
    for arg in raw_args.iter_mut().skip(1) {
        if arg == "-" {
            *arg = "--stdout".to_string();
        } else if arg == "-h" {
            *arg = "--help".to_string();
        }
    }

    let cmd = raw_args.first().map_or("milk", String::as_str);
    let refs: Vec<&str> = raw_args.iter().skip(1).map(String::as_str).collect();

    let parsed = match RawArgs::from_args(&[cmd], &refs) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("{}", err.output);
            if err.status.is_ok() {
                return Ok(None);
            }
            std::process::exit(1);
        }
    };

    if parsed.target.is_none() && !parsed.stdout && !parsed.copy {
        return Err(MilkError::NoOutputSpecified);
    }

    if parsed.select && parsed.geometry.is_some() {
        return Err(MilkError::InvalidArgument(
            "--select (-s) and --geometry (-g) are mutually exclusive".to_string(),
        ));
    }

    let geometry = parsed
        .geometry
        .as_deref()
        .map(str::parse::<Geometry>)
        .transpose()?;

    if parsed.delay < 0.0 || !parsed.delay.is_finite() {
        return Err(MilkError::InvalidArgument(
            "--delay must be a finite non-negative number".to_string(),
        ));
    }

    let format = match parsed.format.as_deref() {
        Some("png") => ImageFormat::Png,
        Some("jxl") => ImageFormat::Jxl,
        Some("jpg") | Some("jpeg") => {
            if parsed.hdr {
                ImageFormat::Uhdr
            } else {
                ImageFormat::Jpeg
            }
        }
        Some("uhdr") => ImageFormat::Uhdr,
        Some(other) => {
            return Err(MilkError::InvalidArgument(format!(
                "unsupported format '{other}' (expected png, jxl, jpg, or uhdr)"
            )));
        }
        None => {
            let target = parsed.target.as_deref().unwrap_or("");
            if target.ends_with(".jxl") {
                ImageFormat::Jxl
            } else if target.ends_with(".jpg") || target.ends_with(".jpeg") {
                if parsed.hdr {
                    ImageFormat::Uhdr
                } else {
                    ImageFormat::Jpeg
                }
            } else {
                ImageFormat::Png
            }
        }
    };

    let tonemap = ToneMapAlgo::parse(&parsed.tonemap)?;

    Ok(Some(Config {
        cursor: parsed.cursor,
        select: parsed.select,
        geometry,
        output: parsed.output,
        format,
        hdr: parsed.hdr,
        tonemap,
        png_level: parsed.level,
        jxl_speed: parsed.jxl_speed,
        jxl_lossy: parsed.jxl_lossy,
        jxl_quality: parsed.jxl_quality,
        delay: parsed.delay,
        copy: parsed.copy,
        stdout: parsed.stdout,
        verbose: parsed.verbose,
        target: parsed.target,
    }))
}
