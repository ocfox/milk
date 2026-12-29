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
pub fn resolve_single_crop_dims(
    logical_rect: Geometry,
    phys_w: u32,
    phys_h: u32,
    region: Option<Geometry>,
) -> Result<(usize, usize, u32, u32), MilkError> {
    let Some(req) = region else {
        return Ok((0, 0, phys_w, phys_h));
    };

    let clipped = req.intersect(logical_rect).ok_or_else(|| {
        MilkError::InvalidGeometry("requested geometry does not intersect output".to_string())
    })?;

    let scale_x = phys_w as f64 / logical_rect.width.max(1) as f64;
    let scale_y = phys_h as f64 / logical_rect.height.max(1) as f64;

    let sx = (((clipped.x - logical_rect.x) as f64 * scale_x).round() as i64)
        .clamp(0, phys_w as i64) as usize;
    let sy = (((clipped.y - logical_rect.y) as f64 * scale_y).round() as i64)
        .clamp(0, phys_h as i64) as usize;
    let sw = ((clipped.width as f64 * scale_x).round() as u32)
        .max(1)
        .min(phys_w.saturating_sub(sx as u32));
    let sh = ((clipped.height as f64 * scale_y).round() as u32)
        .max(1)
        .min(phys_h.saturating_sub(sy as u32));

    Ok((sx, sy, sw, sh))
}

pub fn resolve_single_crop(
    out: &CapturedOutput,
    region: Option<Geometry>,
) -> Result<(usize, usize, u32, u32), MilkError> {
    resolve_single_crop_dims(out.logical_rect, out.width, out.height, region)
}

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

    let mut slices = Vec::new();
    let mut canvas_w = 0u32;
    let mut canvas_h = 0u32;

    for (idx, &(logical_rect, phys_w, phys_h)) in outputs.iter().enumerate() {
        let Some(clipped) = target.intersect(logical_rect) else {
            continue;
        };
        let scale_x = phys_w as f64 / logical_rect.width.max(1) as f64;
        let scale_y = phys_h as f64 / logical_rect.height.max(1) as f64;

        let src_x = (((clipped.x - logical_rect.x) as f64 * scale_x).round() as i64)
            .clamp(0, phys_w as i64) as usize;
        let src_y = (((clipped.y - logical_rect.y) as f64 * scale_y).round() as i64)
            .clamp(0, phys_h as i64) as usize;
        let w = ((clipped.width as f64 * scale_x).round() as u32)
            .max(1)
            .min(phys_w.saturating_sub(src_x as u32));
        let h = ((clipped.height as f64 * scale_y).round() as u32)
            .max(1)
            .min(phys_h.saturating_sub(src_y as u32));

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

pub fn plan_composite(
    outputs: &[CapturedOutput],
    region: Option<Geometry>,
) -> Result<CompositePlan, MilkError> {
    let dims: Vec<(Geometry, u32, u32)> = outputs
        .iter()
        .map(|o| (o.logical_rect, o.width, o.height))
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
            resolve_single_crop_dims(rect(0, 0, 1920, 1080), 3840, 2160, Some(rect(100, 50, 200, 100)))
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
        assert_eq!(plan.slices[0].width, 100);
        assert_eq!(plan.slices[1].src_x, 0);
        assert_eq!(plan.slices[1].dst_x, 100);
        assert_eq!(plan.slices[1].width, 100);
    }
}
