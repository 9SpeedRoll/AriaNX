use crate::{canvas::Color, layout::Rect, Frame};
use ab_glyph::{Font, FontRef, ScaleFont};
use std::collections::HashMap;

pub(crate) struct Glyph {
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
    cache: HashMap<(char, usize), Glyph>,
    pub fallback: Option<fn(char, usize) -> Option<Glyph>>,
}
impl Default for Text {
    fn default() -> Self {
        Self {
            font: FontRef::try_from_slice(include_bytes!(
                "../../../../resources/font/switch_font.ttf"
            ))
            .unwrap(),
            cache: HashMap::new(),
            fallback: None,
        }
    }
}

impl Text {
    // Preserve full metric values and units in the narrow in-stream panel.
    // Reserve the same ellipsis allowance as draw when testing the width.
    pub(crate) fn detail_size(&mut self, frame: &Frame, width: usize, text: &str) -> usize {
        let width = frame.mode.scale(width);
        for size in [24, 21, 19] {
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
            raster(&self.font, c, px)
                .or_else(|| self.fallback.and_then(|f| f(c, px)))
                .unwrap_or_else(|| raster(&self.font, '?', px).unwrap())
        })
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
impl Glyph {
    fn paint(&self, frame: &mut Frame, x: usize, y: usize, color: Color, Rect(l, t, w, h): Rect) {
        for (n, &a) in self.alpha.iter().enumerate() {
            if a == 0 {
                continue;
            }
            let dx = ((x + n % self.width) as i32 + self.x) as usize;
            let dy = ((y + n / self.width) as i32 + self.y) as usize;
            if dx >= l && dx < l + w && dy >= t && dy < t + h {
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
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        [x, y, width]: [usize; 3],
        text: &str,
        size: usize,
        color: [u8; 4],
        right: bool,
    ) {
        if x >= 1280 || y >= 720 || width == 0 || !(1..=128).contains(&size) {
            return;
        }
        let bounds = frame.physical(Rect(x, y, width.min(1280 - x), size.min(720 - y)));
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
