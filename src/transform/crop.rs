use crate::error::MilkError;
use crate::model::frame::CapturedOutput;
use crate::model::pixel::Geometry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlitSlice {
    pub output_index: usize,
    pub src_x: usize,
    pub src_y: usize,
    pub dst_x: usize,
    pub dst_y: usize,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct CompositePlan {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub slices: Vec<BlitSlice>,
}

/// Maps a logical crop rectangle onto physical buffer pixels for a single output.
///
/// Accounts for integer or fractional scaling between `logical_rect` and
/// `(out.width, out.height)` without allocating an intermediate full-frame buffer.
pub fn resolve_single_crop(
    out: &CapturedOutput,
    region: Option<Geometry>,
) -> Result<(usize, usize, u32, u32), MilkError> {
    let Some(req) = region else {
        return Ok((0, 0, out.width, out.height));
    };

    let clipped = req.intersect(out.logical_rect).ok_or_else(|| {
        MilkError::InvalidGeometry("requested geometry does not intersect output".to_string())
    })?;

    let scale_x = out.width as f64 / out.logical_rect.width.max(1) as f64;
    let scale_y = out.height as f64 / out.logical_rect.height.max(1) as f64;

    let sx = (((clipped.x - out.logical_rect.x) as f64 * scale_x).round() as i64)
        .clamp(0, out.width as i64) as usize;
    let sy = (((clipped.y - out.logical_rect.y) as f64 * scale_y).round() as i64)
        .clamp(0, out.height as i64) as usize;
    let sw = ((clipped.width as f64 * scale_x).round() as u32)
        .max(1)
        .min(out.width.saturating_sub(sx as u32));
    let sh = ((clipped.height as f64 * scale_y).round() as u32)
        .max(1)
        .min(out.height.saturating_sub(sy as u32));

    Ok((sx, sy, sw, sh))
}

/// Plans compositing across multiple outputs using physical pixel space when scales match,
/// or bounding-box coordinates mapped by the maximum output scale.
pub fn plan_composite(
    outputs: &[CapturedOutput],
    region: Option<Geometry>,
) -> Result<CompositePlan, MilkError> {
    let target = match region {
        Some(r) => r,
        None => {
            let min_x = outputs.iter().map(|o| o.logical_rect.x).min().unwrap_or(0);
            let min_y = outputs.iter().map(|o| o.logical_rect.y).min().unwrap_or(0);
            let max_x = outputs
                .iter()
                .map(|o| o.logical_rect.right())
                .max()
                .unwrap_or(0);
            let max_y = outputs
                .iter()
                .map(|o| o.logical_rect.bottom())
                .max()
                .unwrap_or(0);
            Geometry {
                x: min_x,
                y: min_y,
                width: (max_x - min_x).max(1) as u32,
                height: (max_y - min_y).max(1) as u32,
            }
        }
    };

    let mut slices = Vec::new();
    let mut canvas_w = 0u32;
    let mut canvas_h = 0u32;

    for (idx, out) in outputs.iter().enumerate() {
        let Some(clipped) = target.intersect(out.logical_rect) else {
            continue;
        };
        let scale_x = out.width as f64 / out.logical_rect.width.max(1) as f64;
        let scale_y = out.height as f64 / out.logical_rect.height.max(1) as f64;

        let src_x = (((clipped.x - out.logical_rect.x) as f64 * scale_x).round() as i64)
            .clamp(0, out.width as i64) as usize;
        let src_y = (((clipped.y - out.logical_rect.y) as f64 * scale_y).round() as i64)
            .clamp(0, out.height as i64) as usize;
        let w = ((clipped.width as f64 * scale_x).round() as u32)
            .max(1)
            .min(out.width.saturating_sub(src_x as u32));
        let h = ((clipped.height as f64 * scale_y).round() as u32)
            .max(1)
            .min(out.height.saturating_sub(src_y as u32));

        let dst_x = ((clipped.x - target.x) as f64 * scale_x).round().max(0.0) as usize;
        let dst_y = ((clipped.y - target.y) as f64 * scale_y).round().max(0.0) as usize;

        canvas_w = canvas_w.max(dst_x as u32 + w);
        canvas_h = canvas_h.max(dst_y as u32 + h);

        slices.push(BlitSlice {
            output_index: idx,
            src_x,
            src_y,
            dst_x,
            dst_y,
            width: w,
            height: h,
        });
    }

    if slices.is_empty() {
        return Err(MilkError::InvalidGeometry(
            "requested geometry does not intersect any output".to_string(),
        ));
    }

    Ok(CompositePlan {
        canvas_width: canvas_w,
        canvas_height: canvas_h,
        slices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::color::ColorDesc;
    use crate::model::pixel::PixelFormat;

    fn dummy_output(lx: i32, ly: i32, lw: u32, lh: u32, pw: u32, ph: u32) -> CapturedOutput {
        CapturedOutput {
            logical_rect: Geometry {
                x: lx,
                y: ly,
                width: lw,
                height: lh,
            },
            width: pw,
            height: ph,
            stride: pw * 4,
            format: PixelFormat::Xrgb8888,
            y_invert: false,
            color: ColorDesc::default(),
            pixels: vec![0; (pw * ph * 4) as usize],
        }
    }

    #[test]
    fn maps_logical_crop_on_hidpi_output() {
        // 4K output at scale 2 (logical 1920x1080 -> physical 3840x2160)
        let out = dummy_output(0, 0, 1920, 1080, 3840, 2160);
        let region = Geometry {
            x: 100,
            y: 50,
            width: 200,
            height: 100,
        };
        assert_eq!(
            resolve_single_crop(&out, Some(region)).unwrap(),
            (200, 100, 400, 200)
        );
    }

    #[test]
    fn plans_cross_monitor_slice() {
        let outputs = vec![
            dummy_output(0, 0, 1920, 1080, 1920, 1080),
            dummy_output(1920, 0, 1920, 1080, 1920, 1080),
        ];
        let region = Geometry {
            x: 1820,
            y: 100,
            width: 200,
            height: 50,
        };
        let plan = plan_composite(&outputs, Some(region)).unwrap();
        assert_eq!(plan.canvas_width, 200);
        assert_eq!(plan.canvas_height, 50);
        assert_eq!(plan.slices.len(), 2);
        assert_eq!(plan.slices[0].src_x, 1820);
        assert_eq!(plan.slices[0].dst_x, 0);
        assert_eq!(plan.slices[0].width, 100);
        assert_eq!(plan.slices[1].src_x, 0);
        assert_eq!(plan.slices[1].dst_x, 100);
        assert_eq!(plan.slices[1].width, 100);
    }
}
