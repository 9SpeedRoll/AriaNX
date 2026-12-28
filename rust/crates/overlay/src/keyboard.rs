//! Shared key geometry for the 1280x720 touch panel and the 720p/1080p
//! presentation layer. Layout, locale legends and physical codes come from
//! artemis-locale. The stream input owner tracks successfully queued keys.
use ab_glyph::{point, Font, FontRef, ScaleFont};
use artemis_locale::{vertical_focus, Action, Button, Key, Keyboard, Layout, KEYBOARD_LOCALES};

pub type Position = (usize, usize);

#[derive(Clone, Copy)]
pub struct Cap {
    pub button: Button,
    /// x, y, width, height in touch coordinates.
    pub rect: [usize; 4],
}
pub struct Grid {
    pub keyboard: Keyboard,
    pub rows: Vec<Vec<Cap>>,
    pub focus: Position,
    pub locked: Vec<Key>,
}

impl Grid {
    pub fn new(layout: i32, locale: i32) -> Self {
        let mut grid = Self {
            keyboard: Keyboard::new(layout, locale),
            rows: vec![],
            focus: (0, 0),
            locked: vec![],
        };
        grid.rebuild();
        grid
    }
    fn rebuild(&mut self) {
        let rows = self.keyboard.rows();
        let step = rows[0][0].height as usize + 8;
        let top = 710 - step * rows.len();
        self.rows = rows
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let w: f32 = row
                    .iter()
                    .map(|b| b.margin_left + b.width + b.margin_right)
                    .sum();
                let mut x = (1280. - w) * 0.5;
                row.into_iter()
                    .map(|button| {
                        x += button.margin_left;
                        let rect = [
                            x.round() as usize,
                            top + i * step,
                            button.width.round() as usize,
                            button.height as usize,
                        ];
                        x += button.width + button.margin_right;
                        Cap { button, rect }
                    })
                    .collect()
            })
            .collect();
        self.focus.1 = self.focus.1.min(self.rows[self.focus.0].len() - 1);
    }
    pub fn set_locale(&mut self, locale: usize) {
        let focused = self.button(self.focus).action;
        self.keyboard.set_locale(locale as i32);
        self.rebuild();
        // Compact+ inserts or removes the ISO key before Z. Keep focus on
        // the same physical key, even if its legend or column has changed.
        if let Some(column) = self.rows[self.focus.0]
            .iter()
            .position(|cap| cap.button.action == focused)
        {
            self.focus.1 = column;
        }
    }
    pub fn switch_page(&mut self) {
        if self.keyboard.switch_page() {
            self.rebuild();
        }
    }
    pub fn move_focus(&mut self, dx: isize, dy: isize) {
        let (row, col) = self.focus;
        let next = row.saturating_add_signed(dy).min(self.rows.len() - 1);
        self.focus = (
            next,
            if row == next {
                col.saturating_add_signed(dx).min(self.rows[row].len() - 1)
            } else {
                vertical_focus(col, self.rows[row].len(), self.rows[next].len()).unwrap_or(0)
            },
        );
    }
    pub fn hit(&self, x: usize, y: usize) -> Option<Position> {
        self.rows.iter().enumerate().find_map(|(i, row)| {
            row.iter()
                .position(|cap| {
                    let [l, t, w, h] = cap.rect;
                    (l..l + w).contains(&x) && (t..t + h).contains(&y)
                })
                .map(|j| (i, j))
        })
    }
    pub fn button(&self, (i, j): Position) -> Button {
        self.rows[i][j].button
    }
    pub fn label(&self, button: Button) -> &'static str {
        if button.action == Action::SelectLocale {
            "Lang"
        } else {
            button.label(&self.keyboard)
        }
    }
    pub fn held(&self) -> impl Iterator<Item = u16> + '_ {
        Key::ALL
            .into_iter()
            .filter(|&key| self.keyboard.is_down(key))
            .map(|key| key.code() as u16)
    }
    pub fn title(&self) -> String {
        self.title_with_locale(locale_name)
    }
    pub fn title_with_locale(&self, name: impl FnOnce(usize) -> &'static str) -> String {
        let layout = match self.keyboard.layout() {
            Layout::Full => "Full",
            Layout::Compact => "Compact",
            Layout::CompactPlus => "Compact+",
            Layout::Numpad => "Numpad",
        };
        let locale = if matches!(self.keyboard.layout(), Layout::Compact | Layout::Numpad) {
            0
        } else {
            self.keyboard.locale()
        };
        format!("{layout}  /  {}", name(locale))
    }
    /// Text fallback and layer comparison, including focused and latched keys.
    pub fn lines(&self) -> Vec<String> {
        self.rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let mut line = String::with_capacity(row.len() * 6);
                for (j, c) in row.iter().enumerate() {
                    if j != 0 {
                        line.push(' ');
                    }
                    let focused = (i, j) == self.focus;
                    if focused {
                        line.push('[');
                    }
                    if matches!(c.button.action, Action::Key(k) if self.keyboard.is_down(k)) {
                        line.push(
                            if matches!(c.button.action,Action::Key(k) if self.locked.contains(&k))
                            {
                                '#'
                            } else {
                                '*'
                            },
                        );
                    }
                    line.push_str(self.label(c.button));
                    if focused {
                        line.push(']');
                    }
                }
                line
            })
            .collect()
    }

    /// Draw only on state or output size changes. The caller owns the reusable
    /// RGBA buffer. Transparent space above the keyboard keeps gameplay visible.
    pub fn draw(&self, pixels: &mut [u8], width: usize, footer: &str) -> bool {
        self.paint(pixels, width, Some(footer), true).is_some()
    }

    /// Paint keycaps and background only. Return the logical header Y so
    /// callers with a shared-font renderer can paint both captions.
    pub fn draw_keys(&self, pixels: &mut [u8], width: usize) -> Option<usize> {
        self.paint(pixels, width, None, true)
    }

    /// Keep all keycaps and touch targets in place when captions expire.
    pub fn draw_without_header(&self, pixels: &mut [u8], width: usize) -> Option<()> {
        self.paint(pixels, width, None, false).map(|_| ())
    }

    fn paint(
        &self,
        pixels: &mut [u8],
        width: usize,
        footer: Option<&str>,
        header: bool,
    ) -> Option<usize> {
        if !matches!(width, 1280 | 1920) || pixels.len() != width * width * 9 / 16 * 4 {
            return None;
        }
        let font =
            FontRef::try_from_slice(include_bytes!("../../../../resources/font/switch_font.ttf"))
                .ok()?;
        let mut canvas = Canvas {
            pixels,
            width,
            font,
        };
        canvas.pixels.fill(0);
        let top = self.rows[0][0].rect[1];
        let y = top - if header { 54 } else { 4 };
        canvas.fill([0, y, 1280, 720 - y], [42, 29, 39, 236]);
        canvas.fill([1160, top - 54, 120, 50], [42, 29, 39, 245]);
        canvas.text([1160, top - 54, 120, 50], "Hide", 24, [255; 4]);
        if let Some(footer) = footer {
            canvas.text(
                [12, top - 53, 388, 48],
                &self.title(),
                25,
                [255, 220, 233, 255],
            );
            canvas.text([408, top - 53, 860, 48], footer, 23, [255; 4]);
        }
        for (i, row) in self.rows.iter().enumerate() {
            for (j, cap) in row.iter().enumerate() {
                let down =
                    matches!(cap.button.action,Action::Key(key) if self.keyboard.is_down(key));
                let focused = self.focus == (i, j);
                let [x, y, w, h] = cap.rect;
                let bg = if down {
                    [241, 127, 173, 255]
                } else if focused {
                    [255; 4]
                } else if cap.button.toggle || !matches!(cap.button.action, Action::Key(_)) {
                    [249, 184, 210, 255]
                } else {
                    [255, 218, 233, 255]
                };
                canvas.fill(cap.rect, bg);
                if focused {
                    canvas.fill([x + 2, y + 2, w - 4, h - 4], [27, 17, 26, 255]);
                    canvas.fill([x + 5, y + 5, w - 10, h - 10], bg);
                }
                if matches!(cap.button.action,Action::Key(k) if self.locked.contains(&k)) {
                    let ink = [32, 19, 29, 255];
                    canvas.fill([x + w - 21, y + 11, 10, 10], ink);
                    canvas.fill([x + w - 19, y + 8, 6, 3], ink);
                }
                canvas.text(
                    cap.rect,
                    self.label(cap.button),
                    cap.button.font_size as usize + 3,
                    [32, 19, 29, 255],
                );
            }
        }
        Some(top - 53)
    }
}

/// Romanized fallback for callers without access to a Hangul font.
pub fn locale_name(index: usize) -> &'static str {
    if index == 5 {
        "Korean (Dubeolsik)"
    } else {
        KEYBOARD_LOCALES.get(index).copied().unwrap_or("English")
    }
}

// Each row is a five-bit stroke mask. The five tense consonants repeat
// their base shape, with a single blank column between components.
fn jamo(label: &str) -> Option<([u8; 7], usize)> {
    let rows = match label {
        "ㄱ" | "ㄲ" => [31, 1, 1, 1, 1, 1, 1],
        "ㄴ" => [16, 16, 16, 16, 16, 16, 31],
        "ㄷ" | "ㄸ" => [31, 16, 16, 16, 16, 16, 31],
        "ㄹ" => [31, 1, 1, 31, 16, 16, 31],
        "ㅁ" => [31, 17, 17, 17, 17, 17, 31],
        "ㅂ" | "ㅃ" => [17, 17, 17, 31, 17, 17, 31],
        "ㅅ" | "ㅆ" => [4, 4, 4, 4, 10, 10, 17],
        "ㅇ" => [14, 17, 17, 17, 17, 17, 14],
        "ㅈ" | "ㅉ" => [31, 4, 4, 4, 10, 10, 17],
        "ㅊ" => [4, 31, 4, 4, 10, 10, 17],
        "ㅋ" => [31, 1, 1, 31, 1, 1, 1],
        "ㅌ" => [31, 16, 16, 31, 16, 16, 31],
        "ㅍ" => [31, 10, 10, 10, 10, 10, 31],
        "ㅎ" => [4, 31, 0, 14, 17, 17, 14],
        "ㅏ" => [8, 8, 8, 15, 8, 8, 8],
        "ㅑ" => [8, 8, 15, 8, 15, 8, 8],
        "ㅓ" => [2, 2, 2, 30, 2, 2, 2],
        "ㅕ" => [2, 2, 30, 2, 30, 2, 2],
        "ㅐ" => [17, 17, 17, 31, 17, 17, 17],
        "ㅒ" => [17, 17, 31, 17, 31, 17, 17],
        "ㅔ" => [5, 5, 5, 29, 5, 5, 5],
        "ㅖ" => [5, 5, 29, 5, 29, 5, 5],
        "ㅗ" => [0, 4, 4, 4, 4, 31, 0],
        "ㅛ" => [0, 10, 10, 10, 10, 31, 0],
        "ㅜ" => [0, 31, 4, 4, 4, 4, 0],
        "ㅠ" => [0, 31, 10, 10, 10, 10, 0],
        "ㅡ" => [0, 0, 0, 31, 0, 0, 0],
        "ㅣ" => [4, 4, 4, 4, 4, 4, 4],
        _ => return None,
    };
    let copies = if matches!(label, "ㄲ" | "ㄸ" | "ㅃ" | "ㅆ" | "ㅉ") {
        2
    } else {
        1
    };
    Some((rows, copies))
}

#[test]
fn every_dubeolsik_letter_has_a_fallback() {
    let mut kb = Keyboard::new(1, 5);
    for _ in 0..2 {
        for key in Key::ALL
            .into_iter()
            .filter(|k| k.code().is_ascii_uppercase())
        {
            assert!(jamo(kb.label(key)).is_some());
        }
        kb.toggle(Key::LeftShift);
    }
}

struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: usize,
    font: FontRef<'static>,
}
impl Canvas<'_> {
    fn scaled(&self, n: usize) -> usize {
        n * self.width / 1280
    }
    fn fill(&mut self, [x, y, w, h]: [usize; 4], rgba: [u8; 4]) {
        let left = self.scaled(x);
        let right = self.scaled(x + w);
        for line in self.scaled(y)..self.scaled(y + h) {
            let start = line * self.width;
            self.pixels.as_chunks_mut::<4>().0[start + left..start + right].fill(rgba);
        }
    }
    fn text(&mut self, rect: [usize; 4], text: &str, px: usize, color: [u8; 4]) {
        if let Some((rows, copies)) = jamo(text) {
            let [x, y, w, h] = rect;
            let cell = (px / 9).max(1);
            let left = x + (w - (6 * copies - 1) * cell) / 2;
            let top = y + (h - 7 * cell) / 2;
            for i in 0..copies {
                for (dy, mask) in rows.iter().enumerate() {
                    for dx in 0..5 {
                        if mask & (16 >> dx) != 0 {
                            self.fill(
                                [left + (6 * i + dx) * cell, top + dy * cell, cell, cell],
                                color,
                            );
                        }
                    }
                }
            }
            return;
        }
        let [x, y, w, h] = rect.map(|n| self.scaled(n));
        let mut font = self.font.as_scaled(self.scaled(px) as f32);
        let glyphs = text
            .chars()
            .map(|c| {
                let id = font.glyph_id(c);
                if id.0 == 0 {
                    font.glyph_id('?')
                } else {
                    id
                }
            })
            .collect::<Vec<_>>();
        let advance: f32 = glyphs.iter().map(|&id| font.h_advance(id)).sum();
        let factor = ((w as f32 - 12.) / advance.max(1.)).min(1.);
        font = self.font.as_scaled(font.height() * factor);
        let mut cursor = point(
            x as f32 + (w as f32 - advance * factor) * 0.5,
            y as f32 + (h as f32 - font.height()) * 0.5 + font.ascent(),
        );
        for id in glyphs {
            if let Some(outline) =
                font.outline_glyph(id.with_scale_and_position(font.scale(), cursor))
            {
                let b = outline.px_bounds();
                outline.draw(|dx, dy, a| {
                    let col = (b.min.x as i32 + dx as i32) as usize;
                    let line = (b.min.y as i32 + dy as i32) as usize;
                    if (x..x + w).contains(&col) && (y..y + h).contains(&line) {
                        let offset = (line * self.width + col) * 4;
                        for (dst, src) in self.pixels[offset..offset + 4].iter_mut().zip(color) {
                            *dst = (*dst as f32 * (1. - a) + src as f32 * a).round() as u8;
                        }
                    }
                });
            }
            cursor.x += font.h_advance(id);
        }
    }
}
