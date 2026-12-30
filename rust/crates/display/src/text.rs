use crate::{canvas::Color, layout::Rect, Frame};
use ab_glyph::{Font, FontRef, ScaleFont};
use std::collections::HashMap;

pub(crate) struct Glyph {
    missing: bool,
    advance: usize,
    x: i32,
    y: i32,
    width: usize,
    alpha: Vec<u8>,
}

pub(crate) fn raster(font: &FontRef<'_>, c: char, px: usize) -> Option<Glyph> {
    let scaled = font.as_scaled(px as f32);
    let g = scaled.scaled_glyph(c);
    if g.id.0 == 0 {
        return None;
    }
    let mut glyph = Glyph {
        missing: false,
        advance: scaled.h_advance(g.id).round() as usize,
        x: 0,
        y: 0,
        width: 0,
        alpha: vec![],
    };
    if let Some(outline) = font.outline_glyph(g) {
        let b = outline.px_bounds();
        glyph.x = b.min.x as i32;
        glyph.y = (b.min.y + scaled.ascent()).round() as i32;
        glyph.width = b.width() as usize;
        glyph.alpha = vec![0; glyph.width * b.height() as usize];
        outline.draw(|x, y, a| {
            glyph.alpha[y as usize * glyph.width + x as usize] = (a * 255.).round() as u8
        });
    }
    Some(glyph)
}

pub(crate) struct Text {
    font: FontRef<'static>,
    icons: FontRef<'static>,
    cache: HashMap<(char, usize), Glyph>,
    #[cfg(any(switch, test))]
    fonts: Option<crate::switch::Fonts>,
}
impl Default for Text {
    fn default() -> Self {
        Self {
            font: FontRef::try_from_slice(include_bytes!(
                "../../../../resources/font/switch_font.ttf"
            ))
            .unwrap(),
            icons: FontRef::try_from_slice(include_bytes!(
                "../../../../resources/font/switch_icons.ttf"
            ))
            .unwrap(),
            cache: HashMap::new(),
            #[cfg(any(switch, test))]
            fonts: crate::switch::Fonts::open(),
        }
    }
}

impl Text {
    // Preserve full metric values and units in the narrow in-stream panel.
    // Reserve the same ellipsis allowance as draw when testing the width.
    pub(crate) fn detail_size(&mut self, frame: &Frame, width: usize, text: &str) -> usize {
        self.fit(frame, width, text, &[24, 21, 19])
    }

    pub(crate) fn fit(
        &mut self,
        frame: &Frame,
        width: usize,
        text: &str,
        sizes: &[usize],
    ) -> usize {
        let width = frame.mode.scale(width);
        for &size in sizes {
            let px = frame.mode.scale(size);
            let dots = self.glyph('.', px).advance * 3;
            let advance: usize = text
                .chars()
                .take(512)
                .map(|ch| self.glyph(ch, px).advance)
                .sum();
            if advance + dots <= width {
                return size;
            }
        }
        17
    }

    fn glyph(&mut self, c: char, px: usize) -> &Glyph {
        if self.cache.len() >= 1024 {
            self.cache.clear()
        }
        self.cache.entry((c, px)).or_insert_with(|| {
            let glyph = raster(&self.font, c, px).or_else(|| {
                // Nintendo button legends in every locale use the private-use area.
                if matches!(c as u32, 0xe000..=0xf8ff) {
                    raster(&self.icons, c, px)
                } else {
                    None
                }
            });
            #[cfg(any(switch, test))]
            let glyph = glyph.or_else(|| self.fonts.as_ref()?.raster(c, px));
            glyph.unwrap_or_else(|| {
                let mut replacement = raster(&self.font, '?', px).unwrap();
                replacement.missing = true;
                replacement
            })
        })
    }

    // Compute breaks once when opening a full-width list. Keep navigation
    // indices stable when the Switch is docked while reading the prompt.
    fn message_line(&mut self, text: &str, width: usize) -> usize {
        let mut widths = [0; 2];
        let mut space = None;
        for (n, (i, ch)) in text.char_indices().enumerate() {
            if ch.is_whitespace() {
                space = Some(i);
            }
            for (index, mode) in [crate::Mode::Handheld, crate::Mode::Docked]
                .into_iter()
                .enumerate()
            {
                let px = mode.scale(crate::render::ITEM);
                widths[index] += self.glyph(ch, px).advance;
                let dots = self.glyph('.', px).advance * 3;
                if n >= 512 || widths[index] + dots > mode.scale(width) {
                    return space.unwrap_or(i);
                }
            }
        }
        text.len()
    }
    /// Footer geometry is computed in physical pixels. Measure exactly the
    /// glyph advances that will be painted, including the 1.5x docked scale.
    pub(crate) fn run_width(&mut self, text: &str, px: usize) -> usize {
        text.chars()
            .filter(|c| !c.is_control())
            .take(512)
            .map(|c| self.glyph(c, px).advance)
            .sum()
    }

    /// Sizes for draw_run use physical pixels and reserve ellipsis space
    /// only when the smallest size still overflows.
    pub(crate) fn run_size(
        &mut self,
        frame: &Frame,
        width: usize,
        text: &str,
        sizes: &[usize],
    ) -> usize {
        sizes
            .iter()
            .map(|&size| frame.mode.scale(size))
            .find(|&px| self.run_width(text, px) <= width)
            .unwrap_or_else(|| frame.mode.scale(17))
    }

    pub(crate) fn draw_run(
        &mut self,
        frame: &mut Frame,
        bounds: Rect,
        text: &str,
        px: usize,
        color: Color,
    ) {
        let Rect(left, top, width, height) = bounds;
        let y = top + height.saturating_sub(px) / 2;
        let mut x = left;
        let cut = self.run_width(text, px) > width;
        let dots = if cut {
            3 * self.glyph('.', px).advance
        } else {
            0
        };
        for ch in text.chars().filter(|c| !c.is_control()).take(512) {
            let glyph = self.glyph(ch, px);
            if x + glyph.advance + dots > left + width {
                break;
            }
            glyph.paint(frame, x, y, color, bounds);
            x += glyph.advance;
        }
        if cut {
            for _ in 0..3 {
                let glyph = self.glyph('.', px);
                glyph.paint(frame, x, y, color, bounds);
                x += glyph.advance;
            }
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, r: Rect, text: &str, size: usize, color: Color) {
        let Rect(x, y, w, h) = frame.physical(r);
        let px = frame.mode.scale(size);
        let top = y + (h - px) / 2;
        let mut cursor = x;
        let mut chars = text
            .chars()
            .filter(|c| !c.is_control())
            .take(512)
            .peekable();
        let dots = self.glyph('.', px).advance * 3;
        while let Some(c) = chars.next() {
            let g = self.glyph(c, px);
            if cursor + g.advance + if chars.peek().is_some() { dots } else { 0 } > x + w {
                for _ in 0..3 {
                    let dot = self.glyph('.', px);
                    dot.paint(frame, cursor, top, color, Rect(x, y, w, h));
                    cursor += dot.advance;
                }
                break;
            }
            g.paint(frame, cursor, top, color, Rect(x, y, w, h));
            cursor += g.advance;
        }
    }
}
impl crate::Row {
    /// Full-width, inert paragraphs. Two lines share one 69-unit list slot,
    /// and longer paragraphs continue in the next slot.
    pub fn message_rows(text: &str) -> Vec<Self> {
        Self::wrap(text, crate::render::MESSAGE_WIDTH)
    }

    /// The same for pages with a sidebar.
    pub fn tab_message_rows(text: &str) -> Vec<Self> {
        Self::wrap(text, crate::render::TAB_MESSAGE_WIDTH)
    }

    fn wrap(text: &str, width: usize) -> Vec<Self> {
        let mut font = Text::default();
        let mut rows = Vec::new();
        for paragraph in text.lines() {
            let clean: String = paragraph.chars().filter(|c| !c.is_control()).collect();
            let mut rest = clean.trim();
            while !rest.is_empty() {
                let mut label = String::new();
                for _ in 0..2 {
                    let (line, tail) = rest.split_at(font.message_line(rest, width));
                    if !label.is_empty() {
                        label.push('\n');
                    }
                    label.push_str(line.trim_end());
                    rest = tail.trim_start();
                    if rest.is_empty() {
                        break;
                    }
                }
                rows.push(Self {
                    disabled: true,
                    continued: !rest.is_empty(),
                    ..Self::new(label)
                });
            }
        }
        rows
    }
}

impl Glyph {
    fn paint(&self, frame: &mut Frame, x: usize, y: usize, color: Color, Rect(l, t, w, h): Rect) {
        if self.width == 0 {
            return;
        }
        // Text dominates repeated dashboard paints. Compute the row once,
        // avoiding a variable division for each covered glyph pixel.
        let left = x as i32 + self.x;
        for (row, coverage) in self.alpha.chunks_exact(self.width).enumerate() {
            let dy = ((y + row) as i32 + self.y) as usize;
            if dy < t || dy >= t + h {
                continue;
            }
            for (col, &a) in coverage.iter().enumerate() {
                let dx = (left + col as i32) as usize;
                if a == 0 || dx < l || dx >= l + w {
                    continue;
                }
                let mut pixel = color;
                pixel[3] = ((u16::from(color[3]) * u16::from(a) + 127) / 255) as u8;
                frame.blend(dx, dy, pixel);
            }
        }
    }
}

/// Cached single-line text for transparent overlays. Bounds use the same
/// 1280 x 720 logical coordinates as menus, with a top-left origin.
#[derive(Default)]
pub struct Labels(Text);

impl Labels {
    /// Check coverage with the same glyph cache as the following draw.
    pub fn supports(&mut self, text: &str, size: usize) -> bool {
        (1..=128).contains(&size) && text.chars().all(|c| !self.0.glyph(c, size).missing)
    }

    /// Center a keyboard caption, shrinking to fit before clipping.
    pub fn centered(
        &mut self,
        frame: &mut Frame,
        [x, y, w, h]: [usize; 4],
        text: &str,
        size: usize,
        color: [u8; 4],
    ) {
        if x >= 1280 || y >= 720 || w == 0 || h == 0 || !(1..=128).contains(&size) {
            return;
        }
        let bounds = Rect(x, y, w.min(1280 - x), h.min(720 - y));
        self.0.centered(frame, bounds, text, size, color);
    }
}

impl Text {
    pub(crate) fn centered(
        &mut self,
        frame: &mut Frame,
        r: Rect,
        text: &str,
        size: usize,
        color: Color,
    ) {
        let bounds = frame.physical(r);
        let Rect(left, top, width, height) = bounds;
        let chars = text.chars().filter(|c| !c.is_control()).take(512);
        let mut measure = |px| {
            chars
                .clone()
                .map(|c| self.glyph(c, px).advance)
                .sum::<usize>()
        };
        let mut px = frame.mode.scale(size).min(height);
        let mut advance = measure(px);
        while advance > width && px > 1 {
            px = (px * width / advance).max(1);
            advance = measure(px);
        }
        let mut cursor = left + width.saturating_sub(advance) / 2;
        for c in chars {
            let glyph = self.glyph(c, px);
            if cursor + glyph.advance > left + width {
                break;
            }
            glyph.paint(frame, cursor, top + (height - px) / 2, color, bounds);
            cursor += glyph.advance;
        }
    }
}

impl Labels {
    /// Width of a line in 1280-wide units, rounded up.
    pub fn width(&mut self, frame: &Frame, text: &str, size: usize) -> usize {
        let px = frame.mode.scale(size);
        let advance: usize = text.chars().map(|c| self.0.glyph(c, px).advance).sum();
        (advance * 1280).div_ceil(frame.mode().dimensions().0)
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        [x, y, width]: [usize; 3],
        text: &str,
        size: usize,
        color: [u8; 4],
        right: bool,
    ) {
        self.draw_line(frame, [x, y, width, size], text, size, color, right);
    }

    /// Top-aligned overlay text with an explicit clip height for descenders.
    /// Use draw for tight rows whose partial refresh clears only the font size.
    pub fn draw_line(
        &mut self,
        frame: &mut Frame,
        [x, y, width, height]: [usize; 4],
        text: &str,
        size: usize,
        color: [u8; 4],
        right: bool,
    ) {
        if x >= 1280 || y >= 720 || width == 0 || height == 0 || !(1..=128).contains(&size) {
            return;
        }
        let bounds = frame.physical(Rect(x, y, width.min(1280 - x), height.min(720 - y)));
        let Rect(left, top, w, _) = bounds;
        let px = frame.mode.scale(size);
        let chars = text.chars().filter(|c| !c.is_control()).take(512);
        let mut cursor = left;
        if right {
            let advance: usize = chars.clone().map(|c| self.0.glyph(c, px).advance).sum();
            cursor += w.saturating_sub(advance);
        }
        for ch in chars {
            let glyph = self.0.glyph(ch, px);
            if cursor + glyph.advance > left + w {
                break;
            }
            glyph.paint(frame, cursor, top, color, bounds);
            cursor += glyph.advance;
        }
    }
}

#[cfg(all(test, not(switch)))]
mod tests {
    use super::*;

    #[test]
    fn missing_primary_glyph_uses_the_shared_face_and_keeps_only_pixels() {
        let mut labels = Labels::default();
        // The mock shared face is the bundled text font. Use the icon face
        // as primary to force an actual glyph miss without external fixtures.
        labels.0.font = labels.0.icons.clone();
        assert_eq!(labels.0.font.glyph_id('猫').0, 0);
        assert!(labels.supports("猫", 24));
        labels.0.fonts = None;
        assert!(labels.supports("猫", 24));
        assert!(!labels.0.cache.contains_key(&('猫', 25)));
        let mut frame = Frame::new(crate::Mode::Handheld);
        labels.centered(&mut frame, [4, 4, 88, 48], "猫", 24, [255; 4]);
        assert!(frame.rgba().as_chunks::<4>().0.iter().any(|p| p[0] > 0));
    }

    #[test]
    fn overlay_label_shrinks_only_for_long_text_at_both_resolutions() {
        let mut text = Text::default();
        for mode in [crate::Mode::Handheld, crate::Mode::Docked] {
            let frame = Frame::new(mode);
            let sizes = [27, 24, 21, 19];
            let px = mode.scale(27);
            let width = text.run_width("Mouse", px);
            assert_eq!(text.run_size(&frame, width, "Mouse", &sizes), px);
            assert!(text.run_size(&frame, width - 1, "Mouse", &sizes) < px);
            assert!(
                text.run_size(
                    &frame,
                    mode.scale(220),
                    "Langue du clavier et de la souris",
                    &sizes
                ) < px
            );
        }
    }
}
