//! WifiPerformanceGraph geometry in the dashboard's logical 354 × 44 slots.
use super::{Color, Frame, POINTS, RULE};

pub(super) fn draw(
    frame: &mut Frame,
    y: usize,
    color: Color,
    levels: impl ExactSizeIterator<Item = f32>,
) {
    frame.fill_rect([726, y, 354, 44], [20, 19, 32, 255]);
    // Inset by 12 × 10 and divide the remaining height into thirds.
    for offset in [18, 26] {
        frame.fill_rect([738, y + offset, 330, 1], RULE);
    }

    let scale = frame.mode().dimensions().0 as f32 / 1280.;
    let step = 330. / (POINTS - 1) as f32;
    let start = POINTS - levels.len();
    let mut last = None;
    for (i, level) in levels.enumerate() {
        let x = 738. + (start + i) as f32 * step;
        let y = y as f32 + 10. + 24. * (1. - level);
        let next = [x * scale, y * scale];
        if let Some(prev) = last {
            stroke(frame, prev, next, 1.5 * scale, color);
        }
        last = Some(next);
    }
    if let Some(dot) = last {
        stroke(frame, dot, dot, 4.5 * scale, color);
    }
}

// Distance to a finite segment gives round joins and caps. A zero-length
// segment draws the latest-sample dot. Only visit pixels inside its bounds.
fn stroke(frame: &mut Frame, [ax, ay]: [f32; 2], [bx, by]: [f32; 2], radius: f32, color: Color) {
    let (width, height) = frame.mode().dimensions();
    let pixels = frame.rgba_mut();
    let dx = bx - ax;
    let dy = by - ay;
    let length_sq = dx * dx + dy * dy;
    let outer = radius + 0.5;
    let right = ((ax.max(bx) + outer).ceil() as usize).min(width);
    let bottom = ((ay.max(by) + outer).ceil() as usize).min(height);
    for y in (ay.min(by) - outer) as usize..bottom {
        let py = y as f32 + 0.5 - ay;
        for x in (ax.min(bx) - outer) as usize..right {
            let px = x as f32 + 0.5 - ax;
            let t = if length_sq > 0. {
                ((dx * px + dy * py) / length_sq).clamp(0., 1.)
            } else {
                0.
            };
            let u = px - t * dx;
            let v = py - t * dy;
            let d2 = u * u + v * v;
            if d2 >= outer * outer {
                continue;
            }
            let at = (y * width + x) * 4;
            let dst = &mut pixels[at..at + 4];
            if d2 <= (radius - 0.5) * (radius - 0.5) {
                dst.copy_from_slice(&color);
            } else {
                // Smooth the edge over the opaque plot background.
                let coverage = outer - d2.sqrt();
                for (old, new) in dst[..3].iter_mut().zip(color) {
                    *old = (*old as f32 + coverage * (new as f32 - *old as f32)).round() as u8;
                }
            }
        }
    }
}
