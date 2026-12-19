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
    fn paint(
        &self,
        frame: &mut Frame,
        x: usize,
        y: usize,
        mut color: Color,
        Rect(l, t, w, h): Rect,
    ) {
        for (n, &a) in self.alpha.iter().enumerate() {
            if a == 0 {
                continue;
            }
            let dx = (x as i32 + self.x) as usize;
            let dy = (y as i32 + self.y) as usize;
            let (dx, dy) = (dx + n % self.width, dy + n / self.width);
            if dx >= l && dx < l + w && dy >= t && dy < t + h {
                color[3] = a;
                frame.blend(dx, dy, color);
            }
        }
    }
}
