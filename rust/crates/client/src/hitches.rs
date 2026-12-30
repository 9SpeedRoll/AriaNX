//! Names and colors for late pictures, shared by the live graphs and the
//! benchmark charts, and one row of labels above either.
use artemis_benchmark::Cause;

#[cfg(test)]
pub(crate) mod scene;

type Color = [u8; 4];

/// On the dark graphs of the stream panel and the dark themes.
pub(crate) fn color(cause: Cause) -> Color {
    match cause {
        Cause::Processing => [255, 167, 204, 255],
        Cause::Waiting => [130, 200, 255, 255],
        Cause::Network => [186, 156, 255, 255],
        Cause::Host => [255, 220, 105, 255],
        Cause::Loss => [255, 92, 92, 255],
        Cause::Unknown => [222, 220, 232, 255],
    }
}

/// The same hues, dark enough for text on a light theme.
#[cfg(any(test, target_os = "horizon"))]
pub(crate) fn dark_color(cause: Cause) -> Color {
    match cause {
        Cause::Processing => [184, 24, 106, 255],
        Cause::Waiting => [0, 92, 170, 255],
        Cause::Network => [112, 56, 196, 255],
        Cause::Host => [128, 88, 0, 255],
        Cause::Loss => [180, 20, 20, 255],
        Cause::Unknown => [84, 84, 92, 255],
    }
}

/// Such as "Waiting for video · 1.0 s".
pub(crate) fn timed(cause: Cause, us: u64) -> String {
    if us >= 999_500 {
        format!("{} · {:.1} s", cause.name(), us as f64 / 1e6)
    } else {
        format!("{} · {:.0} ms", cause.name(), us as f64 / 1000.)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mark {
    pub x: usize,
    /// Where the pointer ends.
    pub tip: usize,
    pub us: u64,
    pub cause: Cause,
}

pub(crate) struct Label {
    pub mark: Mark,
    /// False for a name that only explains its color, with no room to point.
    pub points: bool,
    pub x: usize,
    pub width: usize,
    pub text: String,
}

/// Space between two labels.
const SPACE: usize = 12;
/// How far inside its label a pointer must stay.
const INSET: usize = 8;
/// More than fit on a row. Bounds the work during a long run of hitches.
const TRIED: usize = 40;

/// Pick labels for one row. The longest hitch of each cause comes first, then
/// the next longest. A cause with no room above its hitch is still named in its
/// color if any part of the row is free. Other hitches keep only their color.
pub(crate) fn arrange(
    marks: &mut [Mark],
    [left, right]: [usize; 2],
    text: impl Fn(&Mark) -> String,
    mut width: impl FnMut(&str) -> usize,
) -> Vec<Label> {
    marks.sort_unstable_by_key(|m| (std::cmp::Reverse(m.us), m.x));
    let mut first = [None; Cause::ALL.len()];
    for (i, m) in marks.iter().enumerate() {
        first[m.cause as usize].get_or_insert(i);
    }
    first.sort_unstable_by_key(|i| i.unwrap_or(usize::MAX));
    let rest = (0..marks.len()).filter(|i| !first.contains(&Some(*i)));
    let mut labels: Vec<Label> = Vec::new();
    let mut tried = Vec::with_capacity(TRIED);
    for i in first.iter().flatten().copied().chain(rest) {
        let mark = marks[i];
        // A neighbor of one already tried fares no better. Skip the text work.
        if tried.iter().any(|x| mark.x.abs_diff(*x) < SPACE) {
            continue;
        }
        if tried.len() == TRIED {
            break;
        }
        tried.push(mark.x);
        let text = text(&mark);
        let width = width(&text);
        if width > right - left {
            continue;
        }
        let at = labels.partition_point(|l| l.mark.x <= mark.x);
        let label = Label {
            mark,
            points: true,
            x: left,
            width,
            text,
        };
        labels.insert(at, label);
        if !spread(&mut labels, [left, right]) {
            labels.remove(at);
        }
    }
    spread(&mut labels, [left, right]);
    for mark in first.iter().flatten().map(|i| marks[*i]) {
        if labels.iter().any(|l| l.mark.cause == mark.cause) {
            continue;
        }
        let text = text(&mark);
        let width = width(&text);
        let free = |x: &usize| {
            *x >= left
                && x + width <= right
                && labels
                    .iter()
                    .all(|l| *x >= l.x + l.width + SPACE || l.x >= x + width + SPACE)
        };
        let beside = labels
            .iter()
            .flat_map(|l| [l.x.checked_sub(SPACE + width), Some(l.x + l.width + SPACE)]);
        let near = |x: &usize| (x + width / 2).abs_diff(mark.x);
        if let Some(x) = beside.flatten().filter(free).min_by_key(near) {
            labels.push(Label {
                mark,
                points: false,
                x,
                width,
                text,
            });
        }
    }
    labels
}

/// Center every label over its pointer, or as near as the others allow. False
/// if one would lose its pointer.
fn spread(labels: &mut [Label], [left, right]: [usize; 2]) -> bool {
    let range = |l: &Label| {
        let end = right - l.width;
        let first = (l.mark.x + INSET).saturating_sub(l.width).clamp(left, end);
        [first, l.mark.x.saturating_sub(INSET).clamp(first, end)]
    };
    let mut from = left;
    for l in &mut *labels {
        let [first, last] = range(l);
        l.x = first.max(from);
        if l.x > last {
            return false;
        }
        from = l.x + l.width + SPACE;
    }
    // Now each is as far left as it can be. Move right from the last one on.
    let mut until = right + SPACE;
    for l in labels.iter_mut().rev() {
        let centered = l.mark.x.saturating_sub(l.width / 2);
        let last = range(l)[1].min(until - SPACE - l.width);
        l.x = centered.clamp(l.x, last);
        until = l.x;
    }
    true
}

/// The pointer from a label down to its hitch, as filled rectangles.
pub(crate) fn pointer(mark: &Mark, top: usize) -> impl Iterator<Item = [usize; 4]> {
    let (x, tip) = (mark.x, mark.tip);
    let stem = [x.saturating_sub(1), top, 2, tip.saturating_sub(top)];
    // No room for a point where the bar reaches the top.
    let point = tip >= top + 8;
    std::iter::once(stem).chain(
        [(3, 4), (2, 2)]
            .into_iter()
            .filter(move |_| point)
            .map(move |(half, up)| [x.saturating_sub(half), tip - up, 2 * half, 2]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(marks: &[(usize, u64, Cause)]) -> Vec<(usize, usize, u64)> {
        let mut marks: Vec<_> = marks
            .iter()
            .map(|&(x, us, cause)| Mark {
                x,
                tip: 100,
                us,
                cause,
            })
            .collect();
        let labels = arrange(
            &mut marks,
            [100, 700],
            |m| timed(m.cause, m.us),
            |t| t.len() * 8,
        );
        for (i, l) in labels.iter().enumerate() {
            assert!(l.x >= 100 && l.x + l.width <= 700);
            // Under its own label, but for the few pixels at either end.
            let inside = l.mark.x.clamp(100 + INSET, 700 - INSET);
            let over = (l.x + INSET..=l.x + l.width - INSET).contains(&inside);
            assert!(over || !l.points);
            for other in &labels[..i] {
                assert!(l.x + l.width + SPACE <= other.x || other.x + other.width + SPACE <= l.x);
            }
        }
        labels.iter().map(|l| (l.x, l.width, l.mark.us)).collect()
    }

    #[test]
    fn close_hitches_slide_apart_and_the_longest_wins() {
        use Cause::*;
        let us = |placed: &[(usize, usize, u64)]| placed.iter().map(|p| p.2).collect::<Vec<_>>();
        // Both fit side by side with their pointers under their own label.
        let placed = place(&[(400, 40_000, Processing), (430, 1_000_000, Waiting)]);
        assert_eq!(us(&placed), [40_000, 1_000_000]);
        // Too close to both be named.
        let placed = place(&[
            (400, 40_000, Waiting),
            (402, 50_000, Waiting),
            (404, 45_000, Waiting),
        ]);
        assert_eq!(us(&placed), [50_000]);
        // One short network delay is named before a second long wait.
        let placed = place(&[
            (380, 900_000, Waiting),
            (400, 800_000, Waiting),
            (420, 30_000, Network),
        ]);
        assert_eq!(us(&placed), [900_000, 30_000]);
        // Two causes in one place are both named. Only one can point there.
        let placed = place(&[(400, 40_000, Loss), (404, 50_000, Host)]);
        assert_eq!(us(&placed), [50_000, 40_000]);
        // Both ends stay inside the graph.
        assert_eq!(place(&[(100, 40_000, Loss), (699, 40_000, Host)]).len(), 2);
        assert!(place(&[]).is_empty());
    }

    #[test]
    fn a_long_run_of_hitches_stays_bounded() {
        let marks: Vec<_> = (0..600)
            .map(|i| (100 + i, 33_000 + i as u64, Cause::ALL[i % 6]))
            .collect();
        let placed = place(&marks);
        assert!((2..=6).contains(&placed.len()));
    }

    /// Text contrast of at least 4.5 on the background it is drawn over.
    #[test]
    fn every_cause_is_readable_on_dark_and_light() {
        let light = |c: Color| {
            let part = |v: u8| {
                let v = f64::from(v) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(c[0]) + 0.7152 * part(c[1]) + 0.0722 * part(c[2])
        };
        let contrast = |a, b| {
            let (a, b) = (light(a), light(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        use artemis_display::Theme;
        for cause in Cause::ALL {
            assert!(
                contrast(color(cause), [30, 29, 43, 255]) >= 4.5,
                "{cause:?}"
            );
            for theme in [
                Theme::AriaDark,
                Theme::AriaLight,
                Theme::Pink,
                Theme::BorealisGrey,
                Theme::SwitchDark,
            ] {
                let surface = artemis_display::theme_colors(theme)[0];
                let ink = if matches!(theme, Theme::AriaDark | Theme::SwitchDark) {
                    color(cause)
                } else {
                    dark_color(cause)
                };
                let ratio = contrast(ink, surface);
                assert!(ratio >= 4.5, "{cause:?} on {theme:?}: {ratio:.2}");
            }
        }
    }
}
