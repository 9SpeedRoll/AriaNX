//! CPU rasterization into the existing opaque dashboard surface.
use super::{fresh, Color, Frame, Hud, RULE};
use crate::hitches;
use artemis_benchmark::Cause;

pub(super) const WELL: Color = [20, 19, 32, 255];
const STEADY: Color = [142, 139, 163, 255];
pub(super) const LEFT: usize = 616;
const HEIGHT: usize = 62;
pub(super) const GAPS_Y: usize = 201;
const GAPS_H: usize = 52;
pub(super) const PIPE_Y: usize = 365;

// Widen isolated peaks underneath the measured columns, never across
// missing readings. Use the same stage colors and overflow cut at both widths.
fn columns<T: Copy>(
    samples: impl ExactSizeIterator<Item = Option<T>> + Clone,
    high: impl Fn(T) -> bool,
    mut paint: impl FnMut(usize, usize, T),
) {
    let start = LEFT + fresh::WINDOW - samples.len();
    let (mut previous, mut current) = (None, None);
    for (i, next) in samples.clone().enumerate() {
        if let (Some(left), Some(peak), Some(right)) = (previous, current, next) {
            if high(peak) && !high(left) && !high(right) {
                paint(start + i - 2, 3, peak);
            }
        }
        (previous, current) = (current, next);
    }
    for (i, sample) in samples.enumerate() {
        if let Some(value) = sample {
            paint(start + i, 1, value);
        }
    }
}

// Both plots use one logical pixel per fresh return, right-aligned from
// startup. Missing observations leave their own column empty.
pub(super) fn intervals(frame: &mut Frame, history: &fresh::History, limit: u64, top: u64) {
    frame.fill_rect([LEFT, GAPS_Y, fresh::WINDOW, GAPS_H], WELL);
    for x in (0..fresh::WINDOW).step_by(8) {
        frame.fill_rect([LEFT + x, gap_y(limit, top), 4, 1], [112, 108, 136, 255]);
    }
    columns(
        history
            .gaps()
            .zip(history.causes())
            .map(|(gap, cause)| Some((gap?, cause))),
        |(gap, _)| gap > limit,
        |x, width, (gap, cause)| {
            let y = gap_y(gap, top);
            let color = if gap > limit {
                hitches::color(cause.unwrap_or(Cause::Unknown))
            } else {
                STEADY
            };
            frame.fill_rect([x, y, width, GAPS_Y + GAPS_H - y], color);
            if gap > top {
                frame.fill_rect([x, GAPS_Y + 7, width, 5], WELL);
            }
        },
    );
}

pub(super) fn gap_y(us: u64, top: u64) -> usize {
    GAPS_Y + GAPS_H - ((us.min(top) * GAPS_H as u64 + top / 2) / top) as usize
}

pub(super) fn pipeline(frame: &mut Frame, history: &fresh::History, ceiling: u64, fps: i32) {
    frame.fill_rect([LEFT, PIPE_Y, fresh::WINDOW, HEIGHT], WELL);
    frame.fill_rect([LEFT, PIPE_Y + HEIGHT / 2, fresh::WINDOW, 1], RULE);
    let scale = HEIGHT as f64 / (ceiling as f64 * 1000.);
    let y = |us: u64| PIPE_Y + HEIGHT - (us as f64 * scale).round() as usize;
    let refresh = fresh::hitch_limit(fps) * 2 / 3;
    columns(
        history.pipeline_samples(),
        |(total, _)| total > refresh,
        |x, width, (total, parts)| {
            let mut bottom = PIPE_Y + HEIGHT;
            let mut sum = 0u64;
            let mut add = |us, color| {
                sum += us;
                let edge = y(sum);
                if edge < bottom {
                    frame.fill_rect([x, edge, width, bottom - edge], color);
                    bottom = edge;
                }
            };
            if parts.is_empty() {
                add(total, STEADY);
            }
            for (&us, &(_, color)) in parts.iter().zip(&Hud::STAGES[3..]) {
                add(u64::from(us), color);
            }
        },
    );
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

/// Leave a little headroom, because short windows can read above the target.
pub(super) fn strip_y([_, y, _, h]: [usize; 4], level: f32) -> f32 {
    y as f32 + 8. + (h - 12) as f32 * (1. - level.clamp(0., 1.1))
}

/// Unavailable readings break the series. A real zero remains visible.
pub(super) fn strip(
    frame: &mut Frame,
    [x, y, w, h]: [usize; 4],
    radius: f32,
    color: Color,
    levels: impl ExactSizeIterator<Item = Option<f32>>,
) {
    let scale = frame.mode().dimensions().0 as f32 / 1280.;
    let step = (w - 10) as f32 / (super::POINTS - 1) as f32;
    let start = super::POINTS - levels.len();
    let mut last = None;
    for (i, level) in levels.enumerate() {
        let Some(level) = level else {
            last = None;
            continue;
        };
        let next = [
            (x as f32 + 5. + (start + i) as f32 * step) * scale,
            strip_y([x, y, w, h], level) * scale,
        ];
        // A lone reading after a gap needs a solid center even when
        // its coordinates straddle four physical pixels.
        let r = if last.is_none() {
            radius.max(1.25)
        } else {
            radius
        };
        stroke(frame, last.unwrap_or(next), next, r * scale, color);
        last = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_display::Mode;
    use artemis_playback::telemetry::Transport;
    use std::time::Duration;

    #[test]
    fn isolated_spikes_align_and_keep_all_three_columns_at_both_scales() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut h = Hud {
                target_fps: 60,
                ..Default::default()
            };
            let mut f = Frame::new(mode);
            let us = Duration::from_micros;
            for (at, age) in [
                (100_000, 5000),
                (116_000, 5000),
                (316_000, 40_000),
                (332_000, 5000),
            ] {
                let unit = Transport {
                    submitted: us(at - age),
                    ..Default::default()
                };
                // The tall column is equally split between decode and wait.
                h.shown(
                    us(at),
                    Some(unit),
                    None,
                    [0; 3],
                    [unit.submitted, us(at - age / 2), us(at)],
                    Some(artemis_benchmark::Origin::Ready),
                );
            }
            intervals(&mut f, &h.fresh, 25_000, 100_000);
            pipeline(&mut f, &h.fresh, 40, 60);
            let w = mode.dimensions().0;
            let scale = |x| x * w / 1280;
            for (row, color) in [
                (GAPS_Y + 1, super::super::PINK),
                (GAPS_Y + 9, WELL),
                (PIPE_Y + 10, Hud::STAGES[5].1),
                (PIPE_Y + 40, Hud::STAGES[4].1),
            ] {
                let base = scale(row) * w;
                let pixels = f.rgba().as_chunks::<4>().0;
                assert_eq!(pixels[base + scale(1213) - 1], WELL);
                for x in scale(1213)..scale(1216) {
                    assert_eq!(pixels[base + x], color);
                }
            }
        }
    }
}
