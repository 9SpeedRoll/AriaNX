//! CPU rasterization into the existing opaque dashboard surface.
use super::{fresh, Color, Frame, Hud, RULE};
use crate::hitches;
use artemis_benchmark::Cause;

pub(super) const WELL: Color = [20, 19, 32, 255];
pub(super) const STEADY: Color = [142, 139, 163, 255];
pub(super) const LEFT: usize = 616;
pub(super) const HEIGHT: usize = 60;
pub(super) const GAPS_Y: usize = 193;
const GAPS_H: usize = 52;
pub(super) const PIPE_Y: usize = 349;
pub(super) const GPU_Y: usize = 462;
pub(super) const GPU_H: usize = 42;

// Widen isolated peaks underneath the measured columns, never across
// missing readings. Only for hitches, which have one color and a pointer.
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

/// One column per frame, stacked in path order up to the present return.
pub(super) fn pipeline(frame: &mut Frame, history: &fresh::History, ceiling: u64) {
    frame.fill_rect([LEFT, PIPE_Y, fresh::WINDOW, HEIGHT], WELL);
    frame.fill_rect([LEFT, PIPE_Y + HEIGHT / 2, fresh::WINDOW, 1], RULE);
    let scale = HEIGHT as f64 / (ceiling as f64 * 1000.);
    let y = |us: u64| PIPE_Y + HEIGHT - (us as f64 * scale).round() as usize;
    let samples = history.pipeline_samples();
    let start = LEFT + fresh::WINDOW - samples.len();
    for (i, sample) in samples.enumerate() {
        let Some((total, parts)) = sample else {
            continue;
        };
        // Three groups at most. More colors are hard to tell apart in columns
        // one pixel wide. The breakdown below keeps every stage.
        let groups = match *parts {
            [queue, decode, wait, render, present] => [
                (u64::from(queue) + u64::from(decode), Hud::STAGES[4].1),
                (u64::from(wait), Hud::STAGES[5].1),
                (u64::from(render) + u64::from(present), Hud::STAGES[6].1),
            ],
            _ => [(total, STEADY), (0, STEADY), (0, STEADY)],
        };
        // A measured frame always leaves a mark, unlike a missing one.
        let top = y(total).min(PIPE_Y + HEIGHT - 1);
        let mut bottom = PIPE_Y + HEIGHT;
        let mut sum = 0u64;
        // The longest group colors a column too short to split.
        let mut color = groups.iter().max_by_key(|g| g.0).map_or(STEADY, |g| g.1);
        for (us, next) in groups {
            sum += us;
            // Rounding must not give a group under half a pixel its own
            // speck. The next visible group covers it and the total stays.
            if us as f64 * scale < 0.5 {
                continue;
            }
            color = next;
            let edge = y(sum).max(top);
            if edge < bottom {
                frame.fill_rect([start + i, edge, 1, bottom - edge], color);
                bottom = edge;
            }
        }
        if top < bottom {
            frame.fill_rect([start + i, top, 1, bottom - top], color);
        }
    }
}

pub(super) fn gpu_y(us: u64, top: u64) -> usize {
    GPU_Y + GPU_H - ((us.min(top) * GPU_H as u64 + top / 2) / top) as usize
}

/// GPU wait on its own scale, under the frame that was sampled. It overlaps
/// Render and Present, so it never joins the stack above. Most frames have no
/// sample. Leave those empty instead of joining or repeating their neighbors.
pub(super) fn gpu_waits(frame: &mut Frame, history: &fresh::History, top: u64, refresh: u64) {
    frame.fill_rect([LEFT, GPU_Y, fresh::WINDOW, GPU_H], WELL);
    // One and two display refreshes, not stream frames.
    for line in [refresh, 2 * refresh] {
        if line > 0 && line < top {
            for x in (0..fresh::WINDOW).step_by(8) {
                frame.fill_rect([LEFT + x, gpu_y(line, top), 4, 1], RULE);
            }
        }
    }
    let start = LEFT + fresh::WINDOW - history.gpu_waits().len();
    let mut samples = history
        .gpu_waits()
        .enumerate()
        .filter_map(|(i, us)| Some((start + i, us?)))
        .peekable();
    let mut last = 0;
    while let Some((x, us)) = samples.next() {
        // Three pixels are easier to see. Use one if a neighbor was sampled
        // too, so no bar covers another frame's reading.
        let alone = x - last > 2 && samples.peek().is_none_or(|next| next.0 - x > 2);
        let (left, right) = if alone {
            ((x - 1).max(LEFT), (x + 2).min(LEFT + fresh::WINDOW))
        } else {
            (x, x + 1)
        };
        // A real zero stays visible on the baseline.
        let y = gpu_y(us, top).min(GPU_Y + GPU_H - 2);
        let bar = [left, y, right - left, GPU_Y + GPU_H - y];
        frame.fill_rect(bar, Hud::STAGES[8].1);
        last = x;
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

    fn us(v: u64) -> Duration {
        Duration::from_micros(v)
    }

    /// Frames of one total, split into queue, decode, wait, render, present.
    fn show(hud: &mut Hud, number: i32, at: u64, parts: [u64; 5]) {
        let [queue, decode, wait, render, present] = parts;
        let submitted = at - parts.iter().sum::<u64>();
        hud.shown(
            us(at),
            Some(Transport {
                number,
                submitted: us(submitted),
                ..Default::default()
            }),
            None,
            [0, 0, present],
            [
                us(submitted + queue),
                us(submitted + queue + decode),
                us(at - present - render),
            ],
            Some(artemis_benchmark::Origin::Ready),
        );
        assert_eq!(submitted + queue + decode + wait + render + present, at);
    }

    fn pixel(f: &Frame, x: usize, y: usize) -> Color {
        let w = f.mode().dimensions().0;
        f.rgba().as_chunks::<4>().0[(y * w / 1280) * w + (x * w).div_ceil(1280)]
    }

    #[test]
    fn a_spike_stays_in_its_own_column_of_the_stack_at_both_scales() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut h = Hud {
                target_fps: 60,
                ..Default::default()
            };
            let mut f = Frame::new(mode);
            for (n, (at, age)) in [
                (100_000, 5000),
                (116_000, 5000),
                (316_000, 40_000),
                (332_000, 5000),
            ]
            .into_iter()
            .enumerate()
            {
                show(&mut h, n as i32, at, [0, age / 2, age / 2, 0, 0]);
            }
            intervals(&mut f, &h.fresh, 25_000, 100_000);
            pipeline(&mut f, &h.fresh, 40);
            // A hitch marker is three pixels wide, with an overflow cut.
            for x in 1213..1216 {
                assert_eq!(pixel(&f, x, GAPS_Y + 1), super::super::PINK);
                assert_eq!(pixel(&f, x, GAPS_Y + 9), WELL);
            }
            // The stage stack never lends one frame's time to another.
            for (row, color) in [(10, Hud::STAGES[5].1), (40, Hud::STAGES[4].1)] {
                assert_eq!(pixel(&f, 1213, PIPE_Y + row), WELL);
                assert_eq!(pixel(&f, 1214, PIPE_Y + row), color);
                assert_eq!(pixel(&f, 1215, PIPE_Y + row), WELL);
            }
        }
    }

    #[test]
    fn rounding_never_paints_specks_for_stages_too_short_to_see() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut h = Hud::default();
            let mut f = Frame::new(mode);
            let mut totals = vec![];
            for n in 0..fresh::WINDOW as u64 {
                // Step the total through every rounding position.
                let parts = [100, 4800, 10_000 + n * 37, 300, 70];
                totals.push(parts.iter().sum::<u64>());
                show(&mut h, n as i32, 1_000_000 + n * 16_667, parts);
            }
            pipeline(&mut f, &h.fresh, 45);
            for (i, total) in totals.iter().enumerate() {
                let x = LEFT + i;
                let height = (*total as f64 * HEIGHT as f64 / 45_000.).round() as usize;
                let top = PIPE_Y + HEIGHT - height;
                assert!([WELL, RULE].contains(&pixel(&f, x, top - 1)));
                assert_eq!(pixel(&f, x, top), Hud::STAGES[5].1);
                assert_eq!(pixel(&f, x, PIPE_Y + HEIGHT - 1), Hud::STAGES[4].1);
            }
            // A long present call is a real cap and keeps its color.
            show(&mut h, 9000, 20_000_000, [100, 4800, 10_000, 300, 4000]);
            pipeline(&mut f, &h.fresh, 45);
            let top = PIPE_Y + HEIGHT - (19_200. * HEIGHT as f64 / 45_000.).round() as usize;
            assert_eq!(pixel(&f, 1215, top), Hud::STAGES[6].1);
            // Even a total far below one pixel differs from a missing frame.
            show(&mut h, 9001, 20_016_667, [1, 2, 3, 1, 1]);
            h.fresh(us(20_033_334), None, None, [0; 3], [us(0); 3]);
            pipeline(&mut f, &h.fresh, 45);
            assert_eq!(pixel(&f, 1214, PIPE_Y + HEIGHT - 1), Hud::STAGES[5].1);
            assert_eq!(pixel(&f, 1215, PIPE_Y + HEIGHT - 1), WELL);
        }
    }

    #[test]
    fn background_history_only_accepts_watchdog_samples() {
        use crate::presentation_delay::{tests::row, PresentationDelay};
        let mut hud = Hud::default();
        let mut delay = PresentationDelay::new(60, 6000);
        for n in 0..6 {
            let at = 1_000_000 + n as u64 * 100_000;
            show(&mut hud, n, at, [100, 3000, 3000, 300, 70]);
            delay.submitted(n, at, at + 1000, at - 7500);
            let mut r = row(n, at, 0, 32_000);
            match n {
                0 => r[2] = 8,  // retained redraw
                1 => r[19] = 1, // dropped trace rows
                2 => r[17] = 0, // invalid calibration
                3 => r[1] = 80, // unmatched frame
                _ => (),
            }
            hud.gpu_row((n != 4).then_some(&mut delay), false, &r);
        }
        assert_eq!(hud.fresh.gpu_summary(), "1 sample, 32.0 ms");
        assert!(hud.gpu_latest.is_none());
        hud.diagnostic_boundary();
        assert_eq!(hud.fresh.gpu_summary(), "No samples");
    }

    #[test]
    fn gpu_waits_stay_under_their_own_frame_and_leave_gaps_empty() {
        let ink = Hud::STAGES[8].1;
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut h = Hud::default();
            let mut f = Frame::new(mode);
            let mut delay = crate::presentation_delay::PresentationDelay::new(60, 6000);
            let waits = [300, 16_000, 32_000, 0];
            for n in 0..fresh::WINDOW as i32 {
                let at = 1_000_000 + n as u64 * 16_667;
                show(&mut h, n, at, [100, 3000, 3000, 300, 70]);
                delay.submitted(n, at, at + 1000, at - 7500);
                // One sample in six, retired two frames late. None arrive in
                // the middle, as when the renderer has no valid clock.
                let frame = n - 2;
                if frame >= 0 && frame % 6 == 0 && !(240..360).contains(&frame) {
                    let wait = waits[frame as usize / 6 % 4];
                    let row =
                        crate::presentation_delay::tests::row(frame, at - 2 * 16_667, 0, wait);
                    let dashboard = n >= 540;
                    h.gpu_row(Some(&mut delay), dashboard, &row);
                    if !dashboard {
                        assert!(h.gpu_latest.is_none());
                    }
                }
            }
            // Unknown and long gone frames never land on a neighbor.
            h.fresh.gpu_sample(-1, 99_000);
            h.fresh.gpu_sample(3, 99_000);
            assert_eq!(h.fresh.gpu_ceiling(), 40);
            assert_eq!(h.fresh.gpu_summary(), "80 samples, 0.0 to 32.0 ms");
            gpu_waits(&mut f, &h.fresh, 40_000, 16_667);
            for n in 0..fresh::WINDOW {
                let (x, base) = (LEFT + n, GPU_Y + GPU_H - 1);
                let near = [n.wrapping_sub(1), n, n + 1]
                    .into_iter()
                    .find(|i| i % 6 == 0 && *i < 598 && !(240..360).contains(i));
                let Some(sample) = near else {
                    assert_eq!(pixel(&f, x, base), WELL, "frame {n}");
                    continue;
                };
                let us = waits[sample / 6 % 4];
                let top = gpu_y(us, 40_000).min(base - 1);
                assert_eq!(pixel(&f, x, base), ink, "frame {n}");
                assert_eq!(pixel(&f, x, top), ink, "frame {n}");
                assert_ne!(pixel(&f, x, top - 1), ink, "frame {n}");
            }
            // The three levels of an oscillation are far apart.
            let level = |us| gpu_y(us, 40_000);
            assert!(level(300) - level(16_000) >= 8 && level(16_000) - level(32_000) >= 8);
        }
    }

    #[test]
    fn neighboring_gpu_samples_keep_one_column_each() {
        let mut h = Hud::default();
        let mut f = Frame::new(Mode::Handheld);
        for n in 0..4 {
            show(
                &mut h,
                n,
                1_000_000 + n as u64 * 100_000,
                [0, 1000, 1000, 0, 0],
            );
            h.fresh
                .gpu_sample(i64::from(n), [0, 32_000, 0, 32_000][n as usize]);
        }
        gpu_waits(&mut f, &h.fresh, 40_000, 16_667);
        let y = gpu_y(32_000, 40_000);
        let ink = Hud::STAGES[8].1;
        let row = [1212, 1213, 1214, 1215].map(|x| pixel(&f, x, y) == ink);
        assert_eq!(row, [false, true, false, true]);
    }
}
