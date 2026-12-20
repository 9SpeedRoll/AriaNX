use crate::{
    canvas::{Color, BLACK, WHITE},
    layout::*,
    text::Text,
    Art, Frame, Layout, Page, Row,
};
use qrcodegen::QrCode;

// app/src/main.cpp, applyAriaTheme.
const PINK: Color = [255, 209, 226, 255];
const SIDE: Color = [250, 188, 212, 255];
const FOCUS: Color = [255, 228, 238, 255];
const BUTTON: Color = [244, 152, 188, 255];
const MUTED: Color = [72, 48, 60, 255];

pub struct Renderer {
    pub(crate) text: Text,
    logo: Art,
    star: Art,
    play: Art,
}

impl Default for Renderer {
    fn default() -> Self {
        Self {
            text: Text::default(),
            #[cfg(feature = "box-art")]
            logo: crate::box_art::jpeg(include_bytes!("../../../switch/assets/arianx-rust.jpg"))
                .unwrap(),
            #[cfg(not(feature = "box-art"))]
            logo: Art::png(include_bytes!("../../../../resources/img/moonlight_96.png")).unwrap(),
            star: Art::png(include_bytes!("../../../../resources/img/star.png")).unwrap(),
            play: Art::png(include_bytes!("../../../../resources/img/play.png")).unwrap(),
        }
    }
}

fn panel(f: &mut Frame, r: Rect, fill: Color, edge: usize) {
    f.fill(r, BLACK);
    f.fill(r.inset(edge), fill)
}

impl Renderer {
    /// Lists and grids clear the target. Overlays dim the supplied opaque
    /// background in place, so a video owner can composite without a window.
    pub fn draw(&mut self, f: &mut Frame, page: &Page) {
        self.draw_with_header(f, page, 0);
    }

    /// Reserve the right side of the title bar without moving any hitboxes.
    pub(crate) fn draw_with_header(&mut self, f: &mut Frame, page: &Page, reserve: usize) {
        let overlay = page.layout == Layout::Overlay;
        if overlay {
            f.dim();
            panel(f, PANEL, PINK, 3);
            let title_size = self
                .text
                .fit(f, 460, &page.title, &[36, 30, 27, 24, 21, 19]);
            self.text
                .draw(f, Rect(62, 48, 460, 60), &page.title, title_size, BLACK);
            let size = self.text.detail_size(f, 460, &page.footer);
            self.text
                .draw(f, Rect(62, 615, 460, 60), &page.footer, size, BLACK);
        } else {
            f.fill(Rect(0, 0, 1280, 720), PINK);
            f.image(Rect(44, 16, 60, 60), &self.logo);
            self.text.draw(
                f,
                Rect(124, 8, 1106 - reserve.min(1105), 74),
                &page.title,
                38,
                BLACK,
            );
            f.fill(Rect(40, 88, 1200, 2), BLACK);
            f.fill(Rect(40, 646, 1200, 2), BLACK);
            let size = self.text.fit(f, 1184, &page.footer, &[26, 24, 21, 19, 17]);
            self.text
                .draw(f, Rect(48, 650, 1184, 66), &page.footer, size, BLACK);
            if page.tabs_visible() {
                f.fill(Rect(0, 90, 316, 556), SIDE);
                for (i, r) in page.tab_boxes() {
                    if page.current_tab() == i {
                        f.fill(r, FOCUS);
                        f.fill(Rect(r.0, r.1, 6, r.3), BLACK);
                    }
                    self.text.draw(f, r.inset(14), &page.tabs[i], 26, BLACK);
                }
            }
            if page.layout == Layout::List {
                if let Some(code) = &page.qr {
                    qr(f, code)
                }
            }
        }

        for (i, r) in page.boxes() {
            let row = &page.rows[i];
            let focused = page.selected() == Some(i);
            let line = page.line(i);
            let kind = page.library.get(line).map(|&(_, kind)| kind);
            if page.layout == Layout::Grid && kind != Some(Line::Bar) {
                let favorite = matches!(kind, Some(Line::Host | Line::Continuation));
                if favorite
                    && i == page.start(line)
                    && (kind == Some(Line::Host) || line == page.first_line())
                {
                    let header = Rect(r.0, r.1 - 36, 1232 - r.0, 34);
                    let size = self.text.fit(f, header.2, &row.detail, &[25, 22, 19]);
                    self.text.draw(f, header, &row.detail, size, BLACK);
                }
                self.tile(f, r, row, focused, favorite);
            } else {
                self.line(f, r, row, focused, page.is_slider(i));
            }
        }
        let lines = page.visible_lines();
        let total = page.total_lines();
        if total > lines {
            let first = page.first_line();
            let (x, h) = if overlay { (534, 486) } else { (1244, 520) };
            let thumb = (h * lines / total).max(12);
            f.fill(Rect(x, 112, 5, h), SIDE);
            f.fill(
                Rect(x, 112 + first * (h - thumb) / (total - lines), 5, thumb),
                BLACK,
            );
        }
        if let Some(dialog) = &page.confirmation {
            f.dim();
            panel(f, Rect(302, 213, 676, 292), PINK, 3);
            for (i, line) in dialog.message.lines().take(3).enumerate() {
                self.text
                    .draw(f, Rect(332, 242 + i * 46, 616, 46), line, 30, BLACK);
            }
            for (r, label, bg) in [
                (CANCEL, &dialog.cancel, FOCUS),
                (ACCEPT, &dialog.accept, BUTTON),
            ] {
                panel(f, r, bg, 2);
                self.text.draw(f, r.inset(14), label, 26, BLACK);
            }
        }
    }
    fn line(&mut self, f: &mut Frame, r: Rect, row: &Row, focused: bool, slider: bool) {
        let Rect(x, y, w, h) = r;
        if focused {
            panel(f, r, FOCUS, 4)
        } else {
            f.fill(Rect(x + 6, y + h - 1, w - 12, 1), MUTED)
        }
        let color = if row.disabled { MUTED } else { BLACK };
        let mut left = x + 18;
        if let Some(art) = &row.art {
            f.image(Rect(left, y + 8, 56, h - 16), art);
            left += 68;
        }
        let end = x + w - 18;
        let split = if row.detail.is_empty() {
            end
        } else {
            end - (end - left) * 45 / 100
        };
        let width = split - left - 8;
        let size = if w <= PANEL.2 {
            self.text.fit(f, width, &row.label, &[27, 24, 21, 19])
        } else {
            27
        };
        self.text
            .draw(f, Rect(left, y + 4, width, h - 8), &row.label, size, color);
        if !row.detail.is_empty() {
            let size = if w <= PANEL.2 {
                self.text.detail_size(f, end - split, &row.detail)
            } else {
                24
            };
            self.text.draw(
                f,
                Rect(split, y + 4, end - split, h - 8),
                &row.detail,
                size,
                color,
            );
        }
        if let Some(percent) = row.percent {
            let mut track = r.track(row.art.is_some());
            f.fill(track, SIDE);
            track.2 = track.2 * usize::from(percent.min(100)) / 100;
            f.fill(track, BLACK);
            if slider {
                f.fill(Rect(track.0 + track.2 - 6, track.1 - 4, 12, 12), BLACK);
            }
        }
    }
    fn tile(&mut self, f: &mut Frame, r: Rect, row: &Row, focused: bool, section: bool) {
        let Rect(x, y, w, h) = r;
        panel(
            f,
            r,
            if focused { FOCUS } else { SIDE },
            if focused { 5 } else { 1 },
        );
        let detail_h = if section || row.detail.is_empty() {
            0
        } else {
            32
        };
        f.image(
            Rect(x + 10, y + 10, w - 20, h - 64 - detail_h),
            row.art.as_ref().unwrap_or(&self.logo),
        );
        if row.disabled {
            f.shade(r.inset(6), [74, 74, 74, 160]);
        }
        if !row.hide_star {
            let badge = star(r);
            if row.favorite {
                f.image(badge.inset(4), &self.star);
            } else {
                f.fill(badge.inset(6), FOCUS);
                self.text.draw(f, badge.inset(9), "☆", 32, MUTED);
            }
        }
        if row.running {
            f.image(Rect(x + 10, y + 12, 44, 44), &self.play)
        }
        f.shade(
            Rect(x + 6, y + h - 54 - detail_h, w - 12, 48 + detail_h),
            [0, 0, 0, 160],
        );
        if detail_h != 0 {
            let size = self.text.detail_size(f, w - 28, &row.detail).min(20);
            self.text.draw(
                f,
                Rect(x + 14, y + h - 41, w - 28, 32),
                &row.detail,
                size,
                MUTED,
            );
        }
        let size = self.text.fit(f, w - 28, &row.label, &[26, 23, 20, 18]);
        self.text.draw(
            f,
            Rect(x + 14, y + h - 52 - detail_h, w - 28, 44),
            &row.label,
            size,
            if row.disabled { PINK } else { WHITE },
        );
    }
}

fn qr(f: &mut Frame, code: &QrCode) {
    let Rect(x, y, w, _) = f.physical(QR);
    let n = code.size() as usize;
    let pitch = w / (n + 8);
    let margin = (w - pitch * n) / 2;
    f.fill(QR, WHITE);
    for j in 0..n {
        for i in 0..n {
            if code.get_module(i as i32, j as i32) {
                f.fill_px(
                    Rect(x + margin + i * pitch, y + margin + j * pitch, pitch, pitch),
                    BLACK,
                )
            }
        }
    }
}
