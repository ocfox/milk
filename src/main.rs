mod cli;
mod encode;
mod error;
mod model;
mod output;
mod transform;
mod wayland;

use error::MilkError;
use std::time::Instant;

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const MS_PER_SEC: f64 = 1000.0;

fn run() -> Result<(), MilkError> {
    let Some(config) = cli::parse_config()? else {
        return Ok(());
    };

    if config.delay > 0.0 {
        std::thread::sleep(std::time::Duration::from_secs_f64(config.delay));
    }

    let keep_hdr = config.hdr || config.format == cli::ImageFormat::Uhdr;
    let start = Instant::now();
    let (outputs, geometry, cap_ms) = if let Some(ref id) = config.toplevel {
        let cap = wayland::capture::capture_toplevel(id, config.cursor, keep_hdr)?;
        (vec![cap], None, start.elapsed().as_secs_f64() * MS_PER_SEC)
    } else {
        let outputs = wayland::capture::capture_outputs(
            config.output.as_deref(),
            if config.select {
                None
            } else {
                config.geometry
            },
            config.cursor,
            keep_hdr,
        )?;
        let cap_ms = start.elapsed().as_secs_f64() * MS_PER_SEC;
        if config.select {
            let windows = wayland::sway::query_visible_windows();
            match wayland::overlay::select_region(&outputs, windows, config.tonemap)? {
                Some(rect) => {
                    // Always crop the already-captured freeze-frame (full HiDPI physical
                    // resolution + exact WYSIWYG rect). Sway's toplevel capture source
                    // currently returns 1x logical buffer sizes with CSD shadows.
                    (outputs, Some(rect), cap_ms)
                }
                None => return Err(MilkError::Cancelled),
            }
        } else {
            (outputs, config.geometry, cap_ms)
        }
    };
    encode_and_emit(&outputs, geometry, keep_hdr, &config, cap_ms)
}

fn encode_and_emit(
    outputs: &[model::frame::CapturedOutput],
    geometry: Option<model::pixel::Geometry>,
    keep_hdr: bool,
    config: &cli::Config,
    cap_ms: f64,
) -> Result<(), MilkError> {
    let t_xform = Instant::now();
    let pixels = transform::process_outputs(outputs, geometry, keep_hdr, config.tonemap)?;
    let xform_ms = t_xform.elapsed().as_secs_f64() * MS_PER_SEC;

    let (w, h) = pixels.dimensions();
    let t_enc = Instant::now();
    let encoded = encode::encode(&pixels, config)?;
    let enc_ms = t_enc.elapsed().as_secs_f64() * MS_PER_SEC;
    let total_ms = cap_ms + xform_ms + enc_ms;

    if config.stdout {
        output::write_to_stdout(&encoded)?;
    }

    if let Some(ref target) = config.target {
        output::save_to_file(target, &encoded)?;
        if config.verbose {
            eprintln!(
                "milk: saved {w}x{h} {} ({:.2} MB) to '{target}' in {total_ms:.1}ms (cap: {cap_ms:.1}ms, xform: {xform_ms:.1}ms, enc: {enc_ms:.1}ms)",
                config.format.name(),
                encoded.len() as f64 / BYTES_PER_MIB,
            );
        }
    }

    if config.copy {
        if config.verbose {
            eprintln!(
                "milk: copied {w}x{h} {} ({:.2} MB) to clipboard (total: {total_ms:.1}ms)",
                config.format.name(),
                encoded.len() as f64 / BYTES_PER_MIB,
            );
        }
        wayland::clipboard::spawn_clipboard_server(&encoded, config.format.mime_type())?;
    }

    Ok(())
}

fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some(wayland::clipboard::SERVE_FLAG) {
        let Some(mime) = args.next() else {
            std::process::exit(1);
        };
        if let Err(err) = wayland::clipboard::serve_from_stdin(&mime) {
            eprintln!("milk error: {err}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(err) = run() {
        if !matches!(err, MilkError::Cancelled) {
            eprintln!("milk error: {err}");
        }
        std::process::exit(1);
    }
}
