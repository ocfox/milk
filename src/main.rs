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

    let start = Instant::now();
    let outputs = wayland::capture::capture_outputs(
        config.output.as_deref(),
        if config.select {
            None
        } else {
            config.geometry
        },
        config.cursor,
        config.hdr,
    )?;
    let cap_ms = start.elapsed().as_secs_f64() * MS_PER_SEC;

    let geometry = if config.select {
        match wayland::overlay::select_region(&outputs, config.tonemap)? {
            Some(rect) => Some(rect),
            None => return Ok(()),
        }
    } else {
        config.geometry
    };

    let t_xform = Instant::now();
    let pixels = transform::process_outputs(&outputs, geometry, config.hdr, config.tonemap)?;
    let xform_ms = t_xform.elapsed().as_secs_f64() * MS_PER_SEC;

    let (w, h) = pixels.dimensions();
    let t_enc = Instant::now();
    let encoded = encode::encode(&pixels, &config)?;
    let enc_ms = t_enc.elapsed().as_secs_f64() * MS_PER_SEC;
    let total_ms = cap_ms + xform_ms + enc_ms;

    if config.stdout {
        output::write_to_stdout(&encoded)?;
    }

    if let Some(ref target) = config.target {
        output::save_to_file(target, &encoded)?;
        eprintln!(
            "milk: saved {w}x{h} {} ({:.2} MB) to '{target}' in {total_ms:.1}ms (cap: {cap_ms:.1}ms, xform: {xform_ms:.1}ms, enc: {enc_ms:.1}ms)",
            config.format.name(),
            encoded.len() as f64 / BYTES_PER_MIB,
        );
    }

    if config.copy {
        eprintln!(
            "milk: serving {w}x{h} {} ({:.2} MB) on clipboard (total: {total_ms:.1}ms)",
            config.format.name(),
            encoded.len() as f64 / BYTES_PER_MIB,
        );
        wayland::clipboard::copy_to_clipboard(encoded, config.format.mime_type())?;
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("milk error: {err}");
        std::process::exit(1);
    }
}
