//! The optional one-line overlay. Whole numbers only, so an unchanged
//! reading never costs an upload.
use super::*;

const HEIGHT: usize = 28;
/// The status dot. Even sizes keep the 1080p crop on whole pixels.
const LEAD: usize = 26;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Badge {
    pub fps: u32,
    pub delay_ms: Option<u32>,
    /// Only while pictures are held up before the screen.
    pub display_ms: Option<u32>,
    /// Tenths of a percent, only while loss is high.
    pub lost: Option<u32>,
    pub ok: bool,
}

impl Hud {
    pub(super) fn badge_reading(&self) -> Badge {
        let delay = self.delay();
        Badge {
            fps: self.sample.snapshot.render.rendered_fps.round() as u32,
            delay_ms: delay.total.map(|ms| ms.round() as u32),
            display_ms: delay
                .display
                .filter(|_| self.display_slow())
                .map(|ms| ms.round() as u32),
            lost: self
                .loss
                .video()
                .filter(|_| self.loss.high())
                .map(|[lost, _, sent]| (lost * 1000).div_ceil(sent) as u32)
                .filter(|&tenths| tenths > 0),
            ok: self.verdict().ok,
        }
    }
}

impl Badge {
    // Fixed columns keep the strip still while its digits change.
    fn parts(self) -> [(Option<String>, usize); 4] {
        [
            (Some(format!("{} FPS", self.fps)), 78),
            (
                Some(
                    self.delay_ms
                        .map_or_else(|| "– ms".into(), |ms| format!("{} ms", ms.min(999))),
                ),
                64,
            ),
            (
                self.display_ms
                    .map(|ms| format!("Display {} ms", ms.min(999))),
                132,
            ),
            (
                self.lost.map(|v| format!("{}.{}% lost", v / 10, v % 10)),
                94,
            ),
        ]
    }

    pub fn width(self) -> usize {
        LEAD + self
            .parts()
            .iter()
            .filter_map(|(text, width)| text.as_ref().map(|_| *width))
            .sum::<usize>()
    }

    pub fn bounds(self, position: u8) -> [usize; 4] {
        let (index, width) = (usize::from(position), self.width());
        [
            [12, (1280 - width) / 2, 1268 - width][index % 3],
            [12, 346, 680][index / 3],
            width,
            HEIGHT,
        ]
    }

    pub fn draw(self, frame: &mut Frame, labels: &mut Labels, position: u8) {
        let bounds = self.bounds(position);
        let [mut x, y, ..] = bounds;
        frame.fill_rect(bounds, [22, 19, 33, 220]);
        frame.fill_rect([x + 9, y + 10, 8, 8], if self.ok { GREEN } else { PINK });
        x += LEAD;
        for (text, width) in self.parts() {
            if let Some(text) = text {
                labels.draw_line(frame, [x, y + 4, width, 22], &text, 16, WHITE, false);
                x += width;
            }
        }
    }
}
