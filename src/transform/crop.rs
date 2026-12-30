use crate::error::MilkError;
use crate::model::frame::CapturedOutput;
use crate::model::pixel::Geometry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlitSlice {
    pub output_index: usize,
    pub src_x: usize,
    pub src_y: usize,
    pub src_w: u32,
    pub src_h: u32,
    pub dst_x: usize,
    pub dst_y: usize,
    pub dst_w: u32,
    pub dst_h: u32,
}

#[derive(Debug, Clone)]
pub struct CompositePlan {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub canvas_scale: f64,
    pub slices: Vec<BlitSlice>,
}

/// Maps a logical crop rectangle onto upright physical buffer pixels for a single output.
pub fn resolve_single_crop_dims(
    logical_rect: Geometry,
    upright_w: u32,
    upright_h: u32,
    region: Option<Geometry>,
) -> Result<(usize, usize, u32, u32), MilkError> {
    let Some(req) = region else {
        return Ok((0, 0, upright_w, upright_h));
    };

    let clipped = req.intersect(logical_rect).ok_or_else(|| {
        MilkError::InvalidGeometry("requested geometry does not intersect output".to_string())
    })?;

    let scale_x = upright_w as f64 / logical_rect.width.max(1) as f64;
    let scale_y = upright_h as f64 / logical_rect.height.max(1) as f64;

    let sx = (((clipped.x - logical_rect.x) as f64 * scale_x).round() as i64)
        .clamp(0, upright_w as i64) as usize;
    let sy = (((clipped.y - logical_rect.y) as f64 * scale_y).round() as i64)
        .clamp(0, upright_h as i64) as usize;
    let sw = ((clipped.width as f64 * scale_x).round() as u32)
        .max(1)
        .min(upright_w.saturating_sub(sx as u32));
    let sh = ((clipped.height as f64 * scale_y).round() as u32)
        .max(1)
        .min(upright_h.saturating_sub(sy as u32));

    Ok((sx, sy, sw, sh))
}

pub fn resolve_single_crop(
    out: &CapturedOutput,
    region: Option<Geometry>,
) -> Result<(usize, usize, u32, u32), MilkError> {
    let (uw, uh) = out.upright_size();
    resolve_single_crop_dims(out.logical_rect, uw, uh, region)
}

/// Plans multi-output compositing in a unified coordinate space scaled to the
/// highest-density intersecting output so no monitor is downsampled.
pub fn plan_composite_dims(
    outputs: &[(Geometry, u32, u32)],
    region: Option<Geometry>,
) -> Result<CompositePlan, MilkError> {
    let target = match region {
        Some(r) => r,
        None => {
            let min_x = outputs.iter().map(|(r, _, _)| r.x).min().unwrap_or(0);
            let min_y = outputs.iter().map(|(r, _, _)| r.y).min().unwrap_or(0);
            let max_x = outputs.iter().map(|(r, _, _)| r.right()).max().unwrap_or(0);
            let max_y = outputs.iter().map(|(r, _, _)| r.bottom()).max().unwrap_or(0);
            Geometry {
                x: min_x,
                y: min_y,
                width: (max_x - min_x).max(1) as u32,
                height: (max_y - min_y).max(1) as u32,
            }
        }
    };

    let mut target_scale = 0.0f64;
    let mut hits = Vec::new();
    for (idx, &(logical_rect, upright_w, upright_h)) in outputs.iter().enumerate() {
        let Some(clipped) = target.intersect(logical_rect) else {
            continue;
        };
        let sx = upright_w as f64 / logical_rect.width.max(1) as f64;
        let sy = upright_h as f64 / logical_rect.height.max(1) as f64;
        target_scale = target_scale.max(sx).max(sy);
        hits.push((idx, logical_rect, upright_w, upright_h, clipped, sx, sy));
    }

    if hits.is_empty() {
        return Err(MilkError::InvalidGeometry(
            "requested geometry does not intersect any output".to_string(),
        ));
    }

    let mut slices = Vec::with_capacity(hits.len());
    let mut canvas_w = 0u32;
    let mut canvas_h = 0u32;

    for (idx, logical_rect, upright_w, upright_h, clipped, scale_x, scale_y) in hits {
        let src_x = (((clipped.x - logical_rect.x) as f64 * scale_x).round() as i64)
            .clamp(0, upright_w as i64) as usize;
        let src_y = (((clipped.y - logical_rect.y) as f64 * scale_y).round() as i64)
            .clamp(0, upright_h as i64) as usize;
        let src_w = ((clipped.width as f64 * scale_x).round() as u32)
            .max(1)
            .min(upright_w.saturating_sub(src_x as u32));
        let src_h = ((clipped.height as f64 * scale_y).round() as u32)
            .max(1)
            .min(upright_h.saturating_sub(src_y as u32));

        let dst_x0 = ((clipped.x - target.x) as f64 * target_scale)
            .round()
            .max(0.0) as usize;
        let dst_y0 = ((clipped.y - target.y) as f64 * target_scale)
            .round()
            .max(0.0) as usize;

        // Avoid 1px bilinear blur caused by fractional-scale rounding mismatch
        // (`round(x1*s) - round(x0*s) != round(w*sx)` or slight `sx != sy` from
        // integer `xdg_output` logical sizes) when an output matches `target_scale`.
        let same_scale_x = (target_scale - scale_x).abs() < 1e-3;
        let same_scale_y = (target_scale - scale_y).abs() < 1e-3;
        let dst_w = if same_scale_x {
            src_w
        } else {
            ((clipped.width as f64 * target_scale).round() as u32).max(1)
        };
        let dst_h = if same_scale_y {
            src_h
        } else {
            ((clipped.height as f64 * target_scale).round() as u32).max(1)
        };

        canvas_w = canvas_w.max(dst_x0 as u32 + dst_w);
        canvas_h = canvas_h.max(dst_y0 as u32 + dst_h);

        slices.push(BlitSlice {
            output_index: idx,
            src_x,
            src_y,
            src_w,
            src_h,
            dst_x: dst_x0,
            dst_y: dst_y0,
            dst_w,
            dst_h,
        });
    }

    Ok(CompositePlan {
        canvas_width: canvas_w,
        canvas_height: canvas_h,
        canvas_scale: target_scale,
        slices,
    })
}

pub fn plan_composite(
    outputs: &[CapturedOutput],
    region: Option<Geometry>,
) -> Result<CompositePlan, MilkError> {
    let dims: Vec<(Geometry, u32, u32)> = outputs
        .iter()
        .map(|o| {
            let (uw, uh) = o.upright_size();
            (o.logical_rect, uw, uh)
        })
        .collect();
    plan_composite_dims(&dims, region)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: u32, h: u32) -> Geometry {
        Geometry {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn maps_logical_crop_on_hidpi_output() {
        assert_eq!(
            resolve_single_crop_dims(
                rect(0, 0, 1920, 1080),
                3840,
                2160,
                Some(rect(100, 50, 200, 100))
            )
            .unwrap(),
            (200, 100, 400, 200)
        );
    }

    #[test]
    fn plans_cross_monitor_slice() {
        let outputs = vec![
            (rect(0, 0, 1920, 1080), 1920, 1080),
            (rect(1920, 0, 1920, 1080), 1920, 1080),
        ];
        let plan = plan_composite_dims(&outputs, Some(rect(1820, 100, 200, 50))).unwrap();
        assert_eq!(plan.canvas_width, 200);
        assert_eq!(plan.canvas_height, 50);
        assert_eq!(plan.slices.len(), 2);
        assert_eq!(plan.slices[0].src_x, 1820);
        assert_eq!(plan.slices[0].dst_x, 0);
        assert_eq!(plan.slices[0].src_w, 100);
        assert_eq!(plan.slices[0].dst_w, 100);
        assert_eq!(plan.slices[1].src_x, 0);
        assert_eq!(plan.slices[1].dst_x, 100);
        assert_eq!(plan.slices[1].src_w, 100);
        assert_eq!(plan.slices[1].dst_w, 100);
    }

    #[test]
    fn plans_mixed_scale_outputs_without_downsampling() {
        // DP-1: 3840x2160 at scale 2 (logical 1920x1080)
        // HDMI-A-1: 3840x2160 at scale 3 (logical 1280x720)
        let outputs = vec![
            (rect(0, 0, 1920, 1080), 3840, 2160),
            (rect(1920, 0, 1280, 720), 3840, 2160),
        ];
        let plan = plan_composite_dims(&outputs, Some(rect(1820, 100, 200, 50))).unwrap();
        assert_eq!(plan.canvas_width, 600);
        assert_eq!(plan.canvas_height, 150);
        assert_eq!(plan.slices[0].src_w, 200);
        assert_eq!(plan.slices[0].dst_x, 0);
        assert_eq!(plan.slices[0].dst_w, 300);
        assert_eq!(plan.slices[1].src_w, 300);
        assert_eq!(plan.slices[1].dst_x, 300);
        assert_eq!(plan.slices[1].dst_w, 300);
    }

    #[test]
    fn fractional_same_scale_preserves_exact_1to1_dimensions() {
        // Two 3840x2160 monitors at scale 1.7 -> xdg_output logical 2259x1271 (sx != sy).
        let outputs = vec![
            (rect(0, 0, 2259, 1271), 3840, 2160),
            (rect(2259, 0, 2259, 1271), 3840, 2160),
        ];
        let plan = plan_composite_dims(&outputs, Some(rect(100, 0, 1000, 1271))).unwrap();
        assert_eq!(plan.slices.len(), 1);
        assert_eq!(plan.slices[0].src_w, plan.slices[0].dst_w);
        assert_eq!(plan.slices[0].src_h, plan.slices[0].dst_h);
    }
}
