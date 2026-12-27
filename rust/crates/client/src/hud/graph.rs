//! WifiPerformanceGraph geometry in the dashboard's logical 354 × 44 slots.
use super::{Color, Frame, RULE};

/// The panel and its two grid lines, at thirds of the plot height.
pub(super) fn panel(frame: &mut Frame, y: usize, height: usize) {
    frame.fill_rect([726, y, 354, height], [20, 19, 32, 255]);
    // Inset by 12 × 10 at the top. Zero is the bottom edge.
    let plot = height - 12;
    for offset in [10 + plot / 3, 10 + plot * 2 / 3] {
        frame.fill_rect([738, y + offset, 330, 1], RULE);
    }
}

/// One series across a panel that holds `slots` samples, newest at the right.
pub(super) fn line(
    frame: &mut Frame,
    y: usize,
    height: usize,
    slots: usize,
    color: Color,
    levels: impl ExactSizeIterator<Item = f32>,
) {
    let scale = frame.mode().dimensions().0 as f32 / 1280.;
    let step = 330. / (slots - 1) as f32;
    let start = slots - levels.len();
    let plot = (height - 12) as f32;
    let mut last: Option<([f32; 2], bool)> = None;
    for (i, level) in levels.enumerate() {
        let x = 738. + (start + i) as f32 * step;
        let y = y as f32 + 10. + plot * (1. - level);
        let next = [x * scale, y * scale];
        let zero = level <= 0.;
        if let Some((prev, was_zero)) = last {
            // A fall to zero still shows. A run of zeros draws nothing.
            if !(zero && was_zero) {
                stroke(frame, prev, next, 1.5 * scale, color);
            }
        }
        last = Some((next, zero));
    }
    if let Some((dot, false)) = last {
        stroke(frame, dot, dot, 4.5 * scale, color);
    }
}

/// Each column is one newly presented picture. Preserve the total when
/// stage marks are missing and break the line if the total is also missing.
pub(super) fn pipeline(
    frame: &mut Frame,
    history: &super::fresh::History,
    ceiling: u64,
    colors: &[(&str, Color)],
) {
    use super::fresh::WINDOW;
    const LEFT: usize = 640;
    const WIDTH: usize = 576;
    const BASE: usize = 649;
    const HEIGHT: usize = 100;
    let scale = frame.mode().dimensions().0 as f32 / 1280.;
    frame.fill_rect([LEFT, BASE - HEIGHT, WIDTH, HEIGHT], [20, 19, 32, 255]);
    for y in [BASE - HEIGHT, BASE - HEIGHT / 2, BASE] {
        frame.fill_rect([LEFT, y, WIDTH, 1], RULE);
    }
    let frames = history.pipeline_samples();
    let start = WINDOW - frames.len();
    let mut previous = None;
    let top = ceiling as f32 * 1000.;
    for (index, sample) in frames.enumerate() {
        let Some((total, parts)) = sample else {
            previous = None;
            continue;
        };
        let x = LEFT + (start + index) * WIDTH / WINDOW;
        let end = LEFT + (start + index + 1) * WIDTH / WINDOW;
        let y = |us: u64| BASE as f32 - HEIGHT as f32 * (us as f32 / top).min(1.);
        let mut sum = 0;
        let mut bottom = BASE;
        for (&us, &(_, color)) in parts.iter().zip(&colors[3..]) {
            sum += u64::from(us);
            let edge = y(sum).round() as usize;
            if edge < bottom {
                frame.fill_rect([x, edge, end - x, bottom - edge], color);
                bottom = edge;
            }
        }
        let point = [(x + end) as f32 * 0.5 * scale, y(total) * scale];
        stroke(
            frame,
            previous.unwrap_or(point),
            point,
            0.65 * scale,
            super::WHITE,
        );
        previous = Some(point);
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
