use crate::error::MilkError;
use crate::model::pixel::Geometry;
use argh::FromArgs;
use std::io::BufRead;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Ppm,
    Jxl,
    Jpeg,
    Uhdr,
}

impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Ppm => "image/x-portable-pixmap",
            Self::Jxl => "image/jxl",
            Self::Jpeg | Self::Uhdr => "image/jpeg",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Ppm => "PPM",
            Self::Jxl => "JXL",
            Self::Jpeg => "JPEG",
            Self::Uhdr => "UHDR",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Ppm => "ppm",
            Self::Jxl => "jxl",
            Self::Jpeg | Self::Uhdr => "jpg",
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
    pub toplevel: Option<String>,
    pub format: ImageFormat,
    pub hdr: bool,
    pub tonemap: ToneMapAlgo,
    pub png_level: u8,
    pub jpeg_quality: u8,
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

    /// interactive freeze-frame selector (hover/click window or drag region)
    #[argh(switch, short = 's')]
    select: bool,

    /// capture a specific geometry (e.g. "X,Y WxH" or '-' to read from stdin)
    #[argh(option, short = 'g')]
    geometry: Option<String>,

    /// capture a specific Wayland output (e.g. "DP-1")
    #[argh(option, short = 'o')]
    output: Option<String>,

    /// capture a specific foreign toplevel handle identifier
    #[argh(option, short = 'T')]
    toplevel: Option<String>,

    /// output image type: "png", "ppm", "jxl", "jpg", or "uhdr" (default: from extension, else png)
    #[argh(option, short = 't')]
    format: Option<String>,

    /// preserve native 10/16-bit HDR data (PNG 3.0 cICP/mDCV/cLLI, JXL Rec.2100, or 16-bit PPM)
    #[argh(switch)]
    hdr: bool,

    /// HDR-to-SDR tone mapping algorithm: "bt2390" (default), "clip", or "agx"
    #[argh(option, default = "String::from(\"bt2390\")")]
    tonemap: String,

    /// PNG compression level (0=ultra-fast fdeflate, 1-9=flate2/zlib-rs)
    #[argh(option, short = 'l', default = "0")]
    level: u8,

    /// JPEG / UltraHDR base quality (1-100, default: 92; >=90 uses 4:4:4 sampling)
    #[argh(option, short = 'q', default = "92")]
    quality: u8,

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

    /// output file path (or '-' for stdout; default: $MILK_DEFAULT_DIR / $XDG_PICTURES_DIR / '.')
    #[argh(positional)]
    target: Option<String>,
}

fn dir_exists(path: &str) -> bool {
    !path.is_empty() && Path::new(path).is_dir()
}

fn get_xdg_pictures_dir() -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let cfg_path = if let Ok(xdg_cfg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg_cfg.is_empty()
    {
        format!("{xdg_cfg}/user-dirs.dirs")
    } else {
        format!("{home}/.config/user-dirs.dirs")
    };
    let content = std::fs::read_to_string(cfg_path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("XDG_PICTURES_DIR=") {
            let unquoted = rest.trim().trim_matches('"');
            let expanded = unquoted
                .replace("${HOME}", &home)
                .replace("$HOME", &home);
            if dir_exists(&expanded) {
                return Some(expanded);
            }
        }
    }
    None
}

fn default_output_dir() -> String {
    if let Ok(dir) = std::env::var("MILK_DEFAULT_DIR")
        && dir_exists(&dir)
    {
        return dir;
    }
    if let Some(dir) = get_xdg_pictures_dir() {
        return dir;
    }
    ".".to_string()
}

fn format_local_timestamp() -> String {
    if let Ok(out) = Command::new("date").arg("+%Y%m%d_%Hh%Mm%Ss").output()
        && out.status.success()
        && let Ok(s) = String::from_utf8(out.stdout)
    {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs}")
}

fn default_output_path(format: ImageFormat) -> String {
    let dir = default_output_dir();
    let ts = format_local_timestamp();
    let ext = format.extension();
    if dir.ends_with('/') {
        format!("{dir}{ts}_milk.{ext}")
    } else {
        format!("{dir}/{ts}_milk.{ext}")
    }
}

pub fn parse_config() -> Result<Option<Config>, MilkError> {
    let mut raw_args: Vec<String> = std::env::args().collect();
    let mut skip_next = false;
    for arg in raw_args.iter_mut().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "-g" || arg == "--geometry" {
            skip_next = true;
            continue;
        }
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

    if parsed.select && parsed.geometry.is_some() {
        return Err(MilkError::InvalidArgument(
            "--select (-s) and --geometry (-g) are mutually exclusive".to_string(),
        ));
    }

    if parsed.toplevel.is_some()
        && (parsed.output.is_some() || parsed.geometry.is_some() || parsed.select)
    {
        return Err(MilkError::InvalidArgument(
            "--toplevel (-T) is mutually exclusive with -o, -g, and -s".to_string(),
        ));
    }

    if !(1..=100).contains(&parsed.quality) {
        return Err(MilkError::InvalidArgument(
            "--quality (-q) must be between 1 and 100".to_string(),
        ));
    }

    let geometry = match parsed.geometry.as_deref() {
        Some("--stdout") | Some("-") => {
            let mut line = String::new();
            let n = std::io::stdin().lock().read_line(&mut line)?;
            if n == 0 {
                return Err(MilkError::InvalidGeometry(
                    "empty geometry on stdin".to_string(),
                ));
            }
            Some(line.trim().parse::<Geometry>()?)
        }
        Some(s) => Some(s.parse::<Geometry>()?),
        None => None,
    };

    if parsed.delay < 0.0 || !parsed.delay.is_finite() {
        return Err(MilkError::InvalidArgument(
            "--delay must be a finite non-negative number".to_string(),
        ));
    }

    let format = match parsed.format.as_deref() {
        Some("png") => ImageFormat::Png,
        Some("ppm") => ImageFormat::Ppm,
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
                "unsupported format '{other}' (expected png, ppm, jxl, jpg, or uhdr)"
            )));
        }
        None => {
            let target = parsed.target.as_deref().unwrap_or("");
            if target.ends_with(".jxl") {
                ImageFormat::Jxl
            } else if target.ends_with(".ppm") {
                ImageFormat::Ppm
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

    let target = if parsed.target.is_none() && !parsed.stdout && !parsed.copy {
        Some(default_output_path(format))
    } else {
        parsed.target
    };

    let tonemap = ToneMapAlgo::parse(&parsed.tonemap)?;

    Ok(Some(Config {
        cursor: parsed.cursor,
        select: parsed.select,
        geometry,
        output: parsed.output,
        toplevel: parsed.toplevel,
        format,
        hdr: parsed.hdr,
        tonemap,
        png_level: parsed.level,
        jpeg_quality: parsed.quality,
        jxl_speed: parsed.jxl_speed,
        jxl_lossy: parsed.jxl_lossy,
        jxl_quality: parsed.jxl_quality,
        delay: parsed.delay,
        copy: parsed.copy,
        stdout: parsed.stdout,
        verbose: parsed.verbose,
        target,
    }))
}
